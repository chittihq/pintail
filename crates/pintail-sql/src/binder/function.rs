//! Binding for window and scalar function calls, including CAST and
//! CONVERT targets, interval arithmetic and result-type coercion.

use pintail_types::{DataType, Value};
use sqlparser::ast::{
    DataType as SqlDataType, DateTimeField, Expr, Function, FunctionArg, FunctionArgExpr,
    FunctionArguments, Value as SqlValue, WindowType,
};

use super::{
    BindError, MAX_DECIMAL_PRECISION, SubqueryResolver, aggregate_function_name,
    aggregate_result_type, bind_expr_inner, bind_modulo, bind_window_frame, comparable,
    exact_numeric_digits, is_mysql_scalar, is_truth_value, object_name_parts,
};
use crate::bound::{
    AggregateFunction, BinaryOp, BoundAggregate, BoundExpr, BoundExprKind, BoundTable, BoundWindow,
    BoundWindowOrderKey, DatePart, IntervalUnit, ScalarFunction, UnaryOp, WindowFunction,
};

/// A signed integer constant as represented by the bound tree. SQL parses
/// `-2` as unary minus over the literal `2`, so matching `Literal(Int64)`
/// alone silently classifies negative ROUND/TRUNCATE digit counts as dynamic.
fn signed_integer_constant(expression: &BoundExpr) -> Option<i64> {
    match &expression.kind {
        BoundExprKind::Literal(Value::Int64(value)) => Some(*value),
        BoundExprKind::Literal(Value::UInt64(value)) => i64::try_from(*value).ok(),
        BoundExprKind::Unary {
            op: UnaryOp::Plus,
            expr,
        } => signed_integer_constant(expr),
        BoundExprKind::Unary {
            op: UnaryOp::Minus,
            expr,
        } => signed_integer_constant(expr)?.checked_neg(),
        _ => None,
    }
}

/// The integer `MySQL` reads from a constant that is not one, where it wants
/// a count: an exact decimal rounds half away from zero, a double rounds to
/// nearest with ties to even, and a string gives its leading integer.
/// `None` for an integer constant, which needs nothing, and for anything
/// that is not a constant.
fn constant_as_count(expression: &BoundExpr) -> Option<i64> {
    let (negative, literal) = match &expression.kind {
        BoundExprKind::Unary {
            op: UnaryOp::Minus,
            expr,
        } => (true, expr.as_ref()),
        BoundExprKind::Unary {
            op: UnaryOp::Plus,
            expr,
        } => (false, expr.as_ref()),
        _ => (false, expression),
    };
    let magnitude = match (&literal.kind, literal.data_type) {
        (BoundExprKind::Literal(Value::Float64(number)), _) => {
            let rounded = if negative {
                -number.get()
            } else {
                number.get()
            }
            .round_ties_even();
            // Past the range every such count behaves like the extreme.
            #[allow(clippy::cast_possible_truncation)] // clamped to the range first
            return Some(rounded.clamp(-1.0e18, 1.0e18) as i64);
        }
        (BoundExprKind::Literal(Value::Utf8(text)), Some(DataType::Decimal { .. })) => {
            let unsigned = text.trim_start_matches(['-', '+']);
            let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
            let whole = whole.parse::<i64>().unwrap_or(i64::MAX / 2);
            let up = fraction.bytes().next().is_some_and(|digit| digit >= b'5');
            let magnitude = whole.saturating_add(i64::from(up));
            if text.starts_with('-') {
                -magnitude
            } else {
                magnitude
            }
        }
        (BoundExprKind::Literal(Value::Utf8(text)), Some(DataType::Utf8)) => {
            let text = text.trim_start();
            let unsigned = text.trim_start_matches(['-', '+']);
            let digits = unsigned.bytes().take_while(u8::is_ascii_digit).count();
            let magnitude = unsigned[..digits].parse::<i64>().unwrap_or(if digits == 0 {
                0
            } else {
                i64::MAX / 2
            });
            if text.starts_with('-') {
                -magnitude
            } else {
                magnitude
            }
        }
        _ => return None,
    };
    Some(if negative { -magnitude } else { magnitude })
}

pub(super) fn typed_temporal_precision(text: &str, time: bool) -> Option<u64> {
    let (prefix, fraction) = text.trim().rsplit_once('.')?;
    let groups = prefix
        .split(|character: char| !character.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .count();
    let compact = prefix.trim_start_matches(['-', '+']);
    let complete_clock = if time {
        groups >= 2 || compact.bytes().all(|byte| byte.is_ascii_digit())
    } else {
        groups >= 6
            || (matches!(compact.len(), 12 | 14)
                && compact.bytes().all(|byte| byte.is_ascii_digit()))
    };
    if !complete_clock {
        return None;
    }
    let digits = fraction
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count()
        .min(6);
    (digits > 0).then(|| u64::try_from(digits).ok()).flatten()
}

fn temporal_argument_precision(argument: &BoundExpr) -> u8 {
    // A temporal literal's precision is the fraction its own text carries,
    // and bytes spell that text just as well: `_binary'2001-01-02 00:00:00'`
    // and the same value written as a hex literal are the instant the quoted
    // form is. Reading only Utf8 sent every binary-typed literal to the
    // fallback, which answers six for bytes - so TIMEDIFF of two
    // whole-second datetimes declared TIME(6) and rendered 24:00:00.000000
    // where MySQL renders 24:00:00. It reached ordinary statements because
    // under `SET NAMES binary` every unprefixed literal is binary too.
    if matches!(argument.data_type, Some(DataType::Utf8 | DataType::Binary))
        && let Some(value) = crate::text_charset::literal_value(argument)
        && let Some(text) = literal_text(value.as_ref())
    {
        return text.rsplit_once('.').map_or(0, |(_, fraction)| {
            u8::try_from(
                fraction
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .count()
                    .min(6),
            )
            .unwrap_or(6)
        });
    }
    unix_argument_precision(argument, false)
}

/// The text a string literal spells, whether it was declared as characters or
/// as bytes. Every site that reads a literal to decide a result type wants
/// both: `SET NAMES binary` makes each unprefixed literal binary, so the same
/// statement arrives one way on one connection and the other way on the next,
/// and a declaration that differs between them is a parity bug. Bytes that are
/// not valid UTF-8 spell neither a temporal literal nor a format, so they
/// answer None and leave the caller on its own default.
fn literal_text(value: &Value) -> Option<&str> {
    match value {
        Value::Utf8(text) => Some(text.as_str()),
        Value::Binary(bytes) => std::str::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Whether `name` is a function the scalar match binds by its argument
/// count. The names are read from the match itself - every arm of the form
/// `"NAME" if ...` - so a function added there is known here.
fn takes_counted_arguments(name: &str) -> bool {
    static NAMES: std::sync::LazyLock<std::collections::BTreeSet<&'static str>> =
        std::sync::LazyLock::new(|| {
            include_str!("function.rs")
                .lines()
                .filter_map(|line| {
                    let (name, guard) = line.trim_start().strip_prefix('"')?.split_once('"')?;
                    guard.starts_with(" if ").then_some(name)
                })
                .collect()
        });
    NAMES.contains(name)
}

/// The fractional digits of a text literal that spells a TIME rather than a
/// date or datetime, or None when the argument is anything else.
pub(super) fn time_literal_precision(argument: &BoundExpr) -> Option<u8> {
    let value = crate::text_charset::literal_value(argument)?;
    let text = literal_text(value.as_ref())?.trim();
    if super::TemporalLiteral::parse(text).is_some()
        || pintail_types::parse_time_micros(text).is_none()
    {
        return None;
    }
    Some(text.rsplit_once('.').map_or(0, |(_, fraction)| {
        u8::try_from(
            fraction
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count()
                .min(6),
        )
        .unwrap_or(6)
    }))
}

// Strip the offset only for result precision inference. Value conversion
// still resolves it against the connection zone in the execution plan.
fn literal_datetime_without_offset(text: &str) -> &str {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() >= 25
        && matches!(bytes[bytes.len() - 6], b'+' | b'-')
        && bytes[bytes.len() - 3] == b':'
    {
        &text[..text.len() - 6]
    } else {
        text
    }
}

/// The date and time a literal begins with when other text follows it, as
/// execution reads it: `2024-01-05T10:11:12Z` is its first nineteen
/// characters. Text with nothing after its date is returned whole.
fn leading_datetime_text(text: &str) -> &str {
    let end = text
        .bytes()
        .position(|byte| {
            !(byte.is_ascii_digit() || byte.is_ascii_punctuation() || byte == b' ' || byte == b'T')
        })
        .unwrap_or(text.len());
    if end == text.len() {
        return text;
    }
    let leading = text[..end].trim_end_matches(|ch: char| !ch.is_ascii_digit());
    if leading.bytes().all(|byte| byte.is_ascii_digit()) {
        text
    } else {
        leading
    }
}

fn unix_argument_precision(argument: &BoundExpr, parses_datetime: bool) -> u8 {
    match argument.data_type {
        Some(DataType::Decimal { scale, .. }) => scale.min(6),
        Some(DataType::DateTime64 { fsp } | DataType::Time64 { fsp }) => fsp,
        // Bytes carry a datetime's fraction exactly as characters do, so they
        // read here rather than taking the six-digit default for unknown text.
        // Answering six for `UNIX_TIMESTAMP(_binary'2001-01-01 00:00:00')`
        // appended `.000000` to a whole-second instant MySQL renders bare.
        Some(DataType::Utf8 | DataType::Binary) => {
            if parses_datetime
                && let Some(value) = crate::text_charset::literal_value(argument)
                && let Some(text) = literal_text(value.as_ref())
            {
                let text = leading_datetime_text(literal_datetime_without_offset(text));
                if super::TemporalLiteral::parse(text).is_some() {
                    return text.rsplit_once('.').map_or(0, |(_, fraction)| {
                        u8::try_from(fraction.len().min(6)).unwrap_or(6)
                    });
                }
            }
            6
        }
        Some(DataType::Float32 | DataType::Float64) => 6,
        _ => 0,
    }
}

/// `PERCENT_RANK()` and `CUME_DIST()` as the ratios they are defined to be,
/// over the windows that already exist: a row's rank less one against the
/// other rows of its partition, and the rows up to and including its peers
/// against the whole partition. Both are floats, and a partition of one row
/// answers 0 and 1. A frame written on either is not used, as in `MySQL`.
pub(super) fn distribution_window(function: &Function) -> Option<Expr> {
    use sqlparser::ast::{BinaryOperator, FunctionArgumentList, Ident, ObjectName};
    let name = function.name.to_string().to_ascii_uppercase();
    let percent_rank = match name.as_str() {
        "PERCENT_RANK" => true,
        "CUME_DIST" => false,
        _ => return None,
    };
    let FunctionArguments::List(arguments) = &function.args else {
        return None;
    };
    if !arguments.args.is_empty() || !arguments.clauses.is_empty() {
        return None;
    }
    let Some(WindowType::WindowSpec(spec)) = &function.over else {
        return None;
    };
    if spec.window_name.is_some() {
        return None;
    }
    let call = |name: &str, args: Vec<FunctionArg>, over: Option<WindowType>| {
        let mut call = function.clone();
        call.name = ObjectName::from(vec![Ident::new(name)]);
        call.args = FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args,
            clauses: Vec::new(),
        });
        call.over = over;
        Expr::Function(call)
    };
    let mut ordered = spec.clone();
    ordered.window_frame = None;
    let mut partition = ordered.clone();
    partition.order_by = Vec::new();
    let count = |spec: sqlparser::ast::WindowSpec| {
        call(
            "COUNT",
            vec![FunctionArg::Unnamed(FunctionArgExpr::Wildcard)],
            Some(WindowType::WindowSpec(spec)),
        )
    };
    let float =
        |digits: &str| Expr::Value(SqlValue::Number(digits.to_owned(), false).with_empty_span());
    let binary = |left: Expr, op: BinaryOperator, right: Expr| {
        Expr::Nested(Box::new(Expr::BinaryOp {
            left: Box::new(left),
            op,
            right: Box::new(right),
        }))
    };
    Some(if percent_rank {
        let rank = call("RANK", Vec::new(), Some(WindowType::WindowSpec(ordered)));
        let others = call(
            "GREATEST",
            vec![
                FunctionArg::Unnamed(FunctionArgExpr::Expr(binary(
                    count(partition),
                    BinaryOperator::Minus,
                    float("1e0"),
                ))),
                FunctionArg::Unnamed(FunctionArgExpr::Expr(float("1e0"))),
            ],
            None,
        );
        binary(
            binary(rank, BinaryOperator::Minus, float("1")),
            BinaryOperator::Divide,
            others,
        )
    } else {
        binary(
            count(ordered),
            BinaryOperator::Divide,
            binary(count(partition), BinaryOperator::Plus, float("0e0")),
        )
    })
}

/// A top-level `function(...) OVER (...)` projection item.
#[allow(clippy::too_many_lines)]
pub(super) fn bind_window_function(
    function: &Function,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    if function.uses_odbc_syntax
        || !matches!(function.parameters, FunctionArguments::None)
        || function.filter.is_some()
        || !function.within_group.is_empty()
    {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    }
    // RESPECT NULLS is what the value functions do unasked, and `MySQL`
    // accepts it written on them alone; IGNORE NULLS it refuses.
    match &function.null_treatment {
        None => {}
        Some(sqlparser::ast::NullTreatment::RespectNulls)
            if matches!(
                function.name.to_string().to_ascii_uppercase().as_str(),
                "LEAD" | "LAG" | "FIRST_VALUE" | "LAST_VALUE" | "NTH_VALUE"
            ) => {}
        Some(_) => return Err(BindError::UnsupportedExpression(function.to_string())),
    }
    let Some(WindowType::WindowSpec(spec)) = &function.over else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    // A name surviving to here means substitution did not resolve it —
    // the WINDOW clause was absent, so the reference is unresolvable.
    if spec.window_name.is_some() {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    }
    let name_parts = object_name_parts(&function.name)?;
    let [name] = name_parts.as_slice() else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    let FunctionArguments::List(arguments) = &function.args else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    if arguments.duplicate_treatment.is_some() || !arguments.clauses.is_empty() {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    }
    let upper = name.to_ascii_uppercase();
    let ranking = match upper.as_str() {
        "ROW_NUMBER" => Some(WindowFunction::RowNumber),
        "RANK" => Some(WindowFunction::Rank),
        "DENSE_RANK" => Some(WindowFunction::DenseRank),
        _ => None,
    };
    let (window_function, data_type, nullable) = if let Some(window_function) = ranking {
        if !arguments.args.is_empty() {
            return Err(BindError::UnsupportedExpression(function.to_string()));
        }
        (window_function, Some(DataType::UInt64), false)
    } else if matches!(upper.as_str(), "LAG" | "LEAD") {
        // MySQL takes (expr), (expr, offset) or (expr, offset, default), and
        // requires the offset to be a constant non-negative integer.
        if arguments.args.is_empty() || arguments.args.len() > 3 {
            return Err(BindError::UnsupportedExpression(function.to_string()));
        }
        let mut bound = Vec::new();
        for argument in &arguments.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = argument else {
                return Err(BindError::UnsupportedExpression(function.to_string()));
            };
            bound.push(bind_expr_inner(
                expr, tables, aggregates, &mut None, subqueries,
            )?);
        }
        let offset = match bound.get(1) {
            None => 1,
            Some(BoundExpr {
                kind: BoundExprKind::Literal(Value::Int64(count)),
                ..
            }) if *count >= 0 => u64::try_from(*count).unwrap_or(1),
            Some(BoundExpr {
                kind: BoundExprKind::Literal(Value::UInt64(count)),
                ..
            }) => *count,
            Some(_) => return Err(BindError::UnsupportedExpression(function.to_string())),
        };
        if bound.len() == 3 {
            // The offset is a number, and no value of the column.
            let count = bound.remove(1);
            bound = bits_beside_text(ScalarFunction::Coalesce, bound);
            bound.insert(1, count);
        }
        let value_type = if let Some(default) = bound.get(2) {
            conditional_result_type(&[bound[0].clone(), default.clone()])?
        } else {
            bound[0].data_type
        };
        // Both the offset value and its default share one result domain.
        // A text default widens numeric values instead of becoming numeric zero.
        if let Some(target) = value_type
            && bound[0].data_type != Some(target)
        {
            bound[0] = bind_scalar(ScalarFunction::Cast(target), vec![bound[0].clone()])?;
        }
        let default = match (bound.get(2).cloned(), value_type) {
            (Some(expr), Some(target)) if expr.data_type != Some(target) => {
                Some(bind_scalar(ScalarFunction::Cast(target), vec![expr])?)
            }
            (other, _) => other,
        };
        (
            WindowFunction::Offset {
                lead: upper == "LEAD",
                expr: Box::new(bound[0].clone()),
                offset,
                default: default.map(Box::new),
            },
            value_type,
            // A default only removes the edge NULL when it is itself
            // non-NULL, and the value expression may be NULL regardless.
            true,
        )
    } else if upper == "NTILE" {
        let [FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))] = arguments.args.as_slice() else {
            return Err(BindError::UnsupportedExpression(function.to_string()));
        };
        let bound = bind_expr_inner(expr, tables, aggregates, &mut None, subqueries)?;
        let buckets = match &bound.kind {
            BoundExprKind::Literal(Value::Int64(count)) if *count > 0 => {
                u64::try_from(*count).unwrap_or(1)
            }
            BoundExprKind::Literal(Value::UInt64(count)) if *count > 0 => *count,
            _ => return Err(BindError::UnsupportedExpression(function.to_string())),
        };
        (
            WindowFunction::NTile(buckets),
            Some(DataType::UInt64),
            false,
        )
    } else if matches!(upper.as_str(), "FIRST_VALUE" | "LAST_VALUE" | "NTH_VALUE") {
        // NTH_VALUE takes the row's position as a constant positive integer.
        let positional = upper == "NTH_VALUE";
        let (expr, nth) = match arguments.args.as_slice() {
            [FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))] if !positional => (expr, 1),
            [
                FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)),
                FunctionArg::Unnamed(FunctionArgExpr::Expr(position)),
            ] if positional => {
                let position = bind_expr_inner(position, tables, &mut None, &mut None, subqueries)?;
                match position.kind {
                    BoundExprKind::Literal(Value::Int64(nth)) if nth > 0 => {
                        (expr, nth.unsigned_abs())
                    }
                    BoundExprKind::Literal(Value::UInt64(nth)) if nth > 0 => (expr, nth),
                    _ => return Err(BindError::UnsupportedExpression(function.to_string())),
                }
            }
            _ => return Err(BindError::UnsupportedExpression(function.to_string())),
        };
        let bound = bind_expr_inner(expr, tables, aggregates, &mut None, subqueries)?;
        let value_type = bound.data_type;
        (
            WindowFunction::Extreme {
                last: upper == "LAST_VALUE",
                nth,
                expr: Box::new(bound),
            },
            value_type,
            true,
        )
    } else {
        {
            let aggregate_function = aggregate_function_name(function)
                .ok_or_else(|| BindError::UnsupportedExpression(function.to_string()))?;
            if arguments.args.len() != 1 {
                return Err(BindError::UnsupportedAggregate(function.to_string()));
            }
            let expr = match &arguments.args[0] {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(bind_expr_inner(
                    expr, tables, aggregates, &mut None, subqueries,
                )?),
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard)
                    if aggregate_function == AggregateFunction::Count =>
                {
                    None
                }
                _ => return Err(BindError::UnsupportedAggregate(function.to_string())),
            };
            let expr = super::numeric_aggregate_input(aggregate_function, expr);
            let expr = super::bit_aggregate_input(aggregate_function, expr, arguments.args.first());
            let (data_type, nullable) = aggregate_result_type(aggregate_function, expr.as_ref())?;
            (
                WindowFunction::Aggregate(BoundAggregate {
                    output_column: None,
                    declared: true,
                    function: aggregate_function,
                    expr,
                    distinct: false,
                    data_type,
                    nullable,
                    separator: None,
                    order_within: Vec::new(),
                }),
                data_type,
                nullable,
            )
        }
    };
    let partition_by = spec
        .partition_by
        .iter()
        .map(|expr| bind_expr_inner(expr, tables, aggregates, &mut None, subqueries))
        .collect::<Result<Vec<_>, _>>()?;
    let order_by = spec
        .order_by
        .iter()
        .map(|order| {
            if order.with_fill.is_some() {
                return Err(BindError::InvalidOrderBy(order.to_string()));
            }
            let ascending = order.options.asc.unwrap_or(true);
            Ok(BoundWindowOrderKey {
                expr: bind_expr_inner(&order.expr, tables, aggregates, &mut None, subqueries)?,
                ascending,
                nulls_first: order.options.nulls_first.unwrap_or(ascending),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    // JSON keys partition by the JSON ladder: equal documents share a sort
    // key whatever their member order.
    let partition_by = partition_by
        .into_iter()
        .map(|expression| {
            if expression.data_type == Some(DataType::Json) {
                super::json_sort_key_expr(expression)
            } else {
                expression
            }
        })
        .collect::<Vec<_>>();
    // A JSON key orders by the JSON ladder too, as a query's own ORDER BY
    // over it does: numbers by value whatever their spelling, then strings,
    // objects, arrays and booleans. Equal documents are peers.
    let order_by = order_by
        .into_iter()
        .map(|mut key| {
            if key.expr.data_type == Some(DataType::Json) {
                key.expr = super::json_sort_key_expr(key.expr);
            }
            key
        })
        .collect::<Vec<_>>();
    let frame = bind_window_frame(spec, function, &order_by)?;
    // FIRST_VALUE, LAST_VALUE and NTH_VALUE read the frame by definition —
    // LAST_VALUE's whole reputation for surprise comes from the default
    // frame — so a frame on them is meaningful. The ranking and offset
    // functions answer over the whole partition: `MySQL` accepts a frame
    // written on one and does not use it, so it is checked and set aside.
    let frame = frame.filter(|_| {
        matches!(
            window_function,
            WindowFunction::Aggregate(_) | WindowFunction::Extreme { .. }
        )
    });
    let window = BoundWindow {
        function: window_function,
        partition_by: partition_by
            .into_iter()
            .map(BoundExpr::instant_key)
            .collect(),
        order_by: order_by
            .into_iter()
            .map(|key| crate::BoundWindowOrderKey {
                expr: key.expr.instant_key(),
                ..key
            })
            .collect(),
        frame,
        data_type,
        nullable,
    };
    let window_list = windows
        .as_deref_mut()
        .ok_or_else(|| BindError::UnsupportedExpression(function.to_string()))?;
    let index = window_list
        .iter()
        .position(|existing| existing == &window)
        .unwrap_or_else(|| {
            let index = window_list.len();
            window_list.push(window.clone());
            index
        });
    let result = BoundExpr {
        kind: BoundExprKind::Window(index),
        data_type,
        nullable,
    };
    // A window function's value read from an ENUM is a string in `MySQL`.
    let label = match &window.function {
        WindowFunction::Offset { expr, .. } | WindowFunction::Extreme { expr, .. } => {
            super::is_declared_column(expr)
        }
        WindowFunction::Aggregate(aggregate) => aggregate
            .expr
            .as_ref()
            .is_some_and(super::is_declared_column),
        _ => false,
    };
    Ok(if label {
        super::plain_text(result)
    } else {
        result
    })
}

#[allow(clippy::too_many_lines)] // a flat name-dispatch table reads best unsplit
pub(super) fn bind_scalar_function(
    function: &Function,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    if function.uses_odbc_syntax
        || !matches!(function.parameters, FunctionArguments::None)
        || function.filter.is_some()
        || function.null_treatment.is_some()
        || function.over.is_some()
        || !function.within_group.is_empty()
    {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    }
    let name = object_name_parts(&function.name)?;
    let [name] = name.as_slice() else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    let function_name = name.to_ascii_uppercase();
    // The SQL-standard clock names are written without parentheses as
    // often as with them; bare, they are the same zero-argument call.
    let no_arguments;
    let arguments = match &function.args {
        FunctionArguments::List(arguments) => arguments,
        FunctionArguments::None
            if matches!(
                function_name.as_str(),
                "CURRENT_TIMESTAMP"
                    | "CURRENT_DATE"
                    | "CURRENT_TIME"
                    | "LOCALTIME"
                    | "LOCALTIMESTAMP"
                    | "UTC_TIMESTAMP"
                    | "UTC_DATE"
                    | "UTC_TIME"
            ) =>
        {
            no_arguments = sqlparser::ast::FunctionArgumentList {
                duplicate_treatment: None,
                args: Vec::new(),
                clauses: Vec::new(),
            };
            &no_arguments
        }
        _ => return Err(BindError::UnsupportedExpression(function.to_string())),
    };
    // JSON_VALUE owns a RETURNING clause; it lowers to a CAST around the
    // extraction below, so the function itself stays a plain extractor.
    let mut json_value_returning = None;
    for clause in &arguments.clauses {
        match clause {
            sqlparser::ast::FunctionArgumentClause::JsonReturningClause(returning)
                if function_name == "JSON_VALUE" =>
            {
                json_value_returning =
                    Some(cast_data_type(&returning.data_type).ok_or_else(|| {
                        BindError::InvalidScalarFunction(format!(
                            "JSON_VALUE RETURNING {}",
                            returning.data_type
                        ))
                    })?);
            }
            _ => return Err(BindError::UnsupportedExpression(function.to_string())),
        }
    }
    if arguments.duplicate_treatment.is_some() {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    }
    // One line each: the callable-surface count reads these names.
    let adds = matches!(function_name.as_str(), "DATE_ADD" | "ADDDATE");
    let subtracts = matches!(function_name.as_str(), "DATE_SUB" | "SUBDATE");
    if adds || subtracts {
        return bind_date_interval(
            function, arguments, subtracts, tables, aggregates, windows, subqueries,
        );
    }
    if function_name == "COLLATION" || function_name == "CHARSET" || function_name == "COERCIBILITY"
    {
        return bind_collation_report(&function_name, function, arguments, tables, subqueries);
    }
    if function_name == "GET_FORMAT" {
        return bind_get_format(function, arguments);
    }
    if function_name == "WEIGHT_STRING"
        || function_name == crate::call_forms::WEIGHT_STRING_CHAR
        || function_name == crate::call_forms::WEIGHT_STRING_BINARY
    {
        return bind_weight_string(&function_name, function, arguments, tables, subqueries);
    }
    if function_name == "TIMESTAMPDIFF" {
        return bind_timestamp_diff(function, arguments, tables, aggregates, windows, subqueries);
    }
    if function_name == "TIMESTAMPADD" {
        return bind_timestamp_add(function, arguments, tables, aggregates, windows, subqueries);
    }
    if let Some(respelled) =
        respelled_call(&function_name, function, arguments, tables, subqueries)?
    {
        return bind_expr_inner(&respelled, tables, aggregates, windows, subqueries);
    }
    // A hex or bit literal handed to a function of numbers is the number
    // its bytes spell, read as a DOUBLE; as bytes it read as text, and
    // `ABS(0xFF)` was 0.
    let of_numbers = matches!(
        function_name.as_str(),
        "ABS"
            | "ROUND"
            | "CEIL"
            | "CEILING"
            | "FLOOR"
            | "SIGN"
            | "POW"
            | "POWER"
            | "SQRT"
            | "EXP"
            | "LN"
            | "LOG"
            | "LOG2"
            | "LOG10"
            | "TRUNCATE"
            | "MOD"
    );
    let mut args = Vec::with_capacity(arguments.args.len());
    for argument in &arguments.args {
        let FunctionArg::Unnamed(FunctionArgExpr::Expr(expression)) = argument else {
            return Err(BindError::UnsupportedExpression(function.to_string()));
        };
        let bound = bind_expr_inner(expression, tables, aggregates, windows, subqueries)?;
        args.push(
            if of_numbers && super::unintroduced_bit_literal(expression) {
                super::bit_literal_double(bound)
            } else if function_name == "CHAR" && super::unintroduced_bit_literal(expression) {
                // A hex or bit literal names a character by its number,
                // as every other argument of CHAR does.
                super::numeric_bit_input(bound, expression)?
            } else {
                bound
            },
        );
    }
    let scalar = match function_name.as_str() {
        "CONCAT" if !args.is_empty() => ScalarFunction::Concat,
        "SUBSTRING" | "SUBSTR" if matches!(args.len(), 2 | 3) => ScalarFunction::Substring,
        #[allow(clippy::match_same_arms)]
        "MID" if matches!(args.len(), 2 | 3) => ScalarFunction::Substring,
        "LOWER" | "LCASE" if args.len() == 1 => ScalarFunction::Lower,
        "UPPER" | "UCASE" if args.len() == 1 => ScalarFunction::Upper,
        "SOUNDEX" if args.len() == 1 => ScalarFunction::Soundex,
        "SIN" if args.len() == 1 => ScalarFunction::Sin,
        "COS" if args.len() == 1 => ScalarFunction::Cos,
        "TAN" if args.len() == 1 => ScalarFunction::Tan,
        "COT" if args.len() == 1 => ScalarFunction::Cot,
        "ASIN" if args.len() == 1 => ScalarFunction::Asin,
        "ACOS" if args.len() == 1 => ScalarFunction::Acos,
        "ATAN" if args.len() == 1 => ScalarFunction::Atan,
        "ATAN" | "ATAN2" if args.len() == 2 => ScalarFunction::Atan2,
        "DEGREES" if args.len() == 1 => ScalarFunction::Degrees,
        "RADIANS" if args.len() == 1 => ScalarFunction::Radians,
        "TRIM" if args.len() == 1 => ScalarFunction::Trim,
        "LTRIM" if args.len() == 1 => {
            args.push(space_literal());
            ScalarFunction::TrimPattern {
                leading: true,
                trailing: false,
            }
        }
        "RTRIM" if args.len() == 1 => {
            args.push(space_literal());
            ScalarFunction::TrimPattern {
                leading: false,
                trailing: true,
            }
        }
        "LENGTH" if args.len() == 1 => ScalarFunction::Length,
        // A second arm rather than a longer first one, as for the clock names.
        #[allow(clippy::match_same_arms)]
        "OCTET_LENGTH" if args.len() == 1 => ScalarFunction::Length,
        "CHAR_LENGTH" | "CHARACTER_LENGTH" if args.len() == 1 => ScalarFunction::CharLength,
        "REPLACE" if args.len() == 3 => ScalarFunction::Replace,
        "LEFT" if args.len() == 2 => ScalarFunction::Left,
        "RIGHT" if args.len() == 2 => ScalarFunction::Right,
        "LOCATE" if matches!(args.len(), 2 | 3) => ScalarFunction::Locate,
        "IF" if args.len() == 3 => ScalarFunction::If,
        "IFNULL" if args.len() == 2 => ScalarFunction::Coalesce,
        "COALESCE" if !args.is_empty() => ScalarFunction::Coalesce,
        "NULLIF" if args.len() == 2 => ScalarFunction::NullIf,
        "ROUND" if matches!(args.len(), 1 | 2) => ScalarFunction::Round { decimal: false },
        "CEIL" | "CEILING" if args.len() == 1 => ScalarFunction::Ceil { decimal: false },
        "FLOOR" if args.len() == 1 => ScalarFunction::Floor { decimal: false },
        "ABS" if args.len() == 1 => ScalarFunction::Abs {
            decimal: matches!(args[0].data_type, Some(DataType::Decimal { .. })),
        },
        "SIGN" if args.len() == 1 => ScalarFunction::Sign,
        "POW" | "POWER" if args.len() == 2 => ScalarFunction::Power,
        "SQRT" if args.len() == 1 => ScalarFunction::Sqrt,
        "EXP" if args.len() == 1 => ScalarFunction::Exp,
        "LN" | "LOG" if args.len() == 1 => ScalarFunction::Ln,
        "LOG" if args.len() == 2 => ScalarFunction::LogBase,
        "LOG2" if args.len() == 1 => ScalarFunction::Log2,
        "LOG10" if args.len() == 1 => ScalarFunction::Log10,
        "TRUNCATE" if args.len() == 2 => ScalarFunction::Truncate { decimal: false },
        "CONCAT_WS" if args.len() >= 2 => ScalarFunction::ConcatWs,
        "REVERSE" if args.len() == 1 => ScalarFunction::Reverse,
        "REPEAT" if args.len() == 2 => ScalarFunction::Repeat,
        "INSERT" if args.len() == 4 => ScalarFunction::Insert,
        "SPACE" if args.len() == 1 => ScalarFunction::Space,
        "LPAD" if args.len() == 3 => ScalarFunction::Lpad,
        "RPAD" if args.len() == 3 => ScalarFunction::Rpad,
        "INSTR" if args.len() == 2 => ScalarFunction::Instr,
        "FIND_IN_SET" if args.len() == 2 => ScalarFunction::FindInSet,
        "ASCII" if args.len() == 1 => ScalarFunction::Ascii,
        "ORD" if args.len() == 1 => ScalarFunction::Ord,
        "HEX" if args.len() == 1 => ScalarFunction::Hex,
        "MD5" if args.len() == 1 => ScalarFunction::Md5,
        "SHA1" | "SHA" if args.len() == 1 => ScalarFunction::Sha1,
        "SHA2" if args.len() == 2 => ScalarFunction::Sha2,
        "CRC32" if args.len() == 1 => ScalarFunction::Crc32,
        "BIT_COUNT" if args.len() == 1 => ScalarFunction::BitCount,
        "UUID" if args.is_empty() => ScalarFunction::Uuid,
        "UUID_SHORT" if args.is_empty() => ScalarFunction::UuidShort,
        "BIN" if args.len() == 1 => ScalarFunction::Bin,
        "OCT" if args.len() == 1 => ScalarFunction::Oct,
        "INET_ATON" if args.len() == 1 => ScalarFunction::InetAton,
        "INET_NTOA" if args.len() == 1 => ScalarFunction::InetNtoa,
        "INET6_ATON" if args.len() == 1 => ScalarFunction::Inet6Aton,
        "INET6_NTOA" if args.len() == 1 => ScalarFunction::Inet6Ntoa,
        "IS_IPV4" if args.len() == 1 => ScalarFunction::IsIpv4,
        "IS_IPV6" if args.len() == 1 => ScalarFunction::IsIpv6,
        "IS_IPV4_COMPAT" if args.len() == 1 => ScalarFunction::IsIpv4Compat,
        "IS_IPV4_MAPPED" if args.len() == 1 => ScalarFunction::IsIpv4Mapped,
        "UNHEX" if args.len() == 1 => ScalarFunction::Unhex,
        "IS_UUID" if args.len() == 1 => ScalarFunction::IsUuid,
        "UUID_TO_BIN" if args.len() == 1 => ScalarFunction::UuidToBin,
        "BIN_TO_UUID" if args.len() == 1 => ScalarFunction::BinToUuid,
        // A NULL swap flag is no swap, not a NULL result.
        "UUID_TO_BIN" | "BIN_TO_UUID" if args.len() == 2 => {
            let swap = args.pop().expect("two arguments");
            args.push(bind_scalar(
                ScalarFunction::Coalesce,
                vec![
                    swap,
                    BoundExpr {
                        kind: BoundExprKind::Literal(Value::Int64(0)),
                        data_type: Some(DataType::Int64),
                        nullable: false,
                    },
                ],
            )?);
            if function_name == "UUID_TO_BIN" {
                ScalarFunction::UuidToBin
            } else {
                ScalarFunction::BinToUuid
            }
        }
        "ELT" if args.len() >= 2 => ScalarFunction::Elt,
        "FIELD" if args.len() >= 2 => ScalarFunction::Field,
        "FORMAT" if args.len() == 2 => ScalarFunction::Format,
        // The third argument names the locale whose separators the number
        // takes; a NULL one is `en_US`.
        "FORMAT" if args.len() == 3 => {
            let locale = args.pop().expect("three arguments");
            args.push(if locale.nullable || locale.data_type.is_none() {
                bind_scalar(
                    ScalarFunction::Coalesce,
                    vec![
                        locale,
                        BoundExpr {
                            kind: BoundExprKind::Literal(Value::Utf8("en_US".into())),
                            data_type: Some(DataType::Utf8),
                            nullable: false,
                        },
                    ],
                )?
            } else {
                locale
            });
            ScalarFunction::Format
        }
        "TO_BASE64" if args.len() == 1 => ScalarFunction::ToBase64,
        "FROM_BASE64" if args.len() == 1 => ScalarFunction::FromBase64,
        "QUARTER" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Quarter),
        "DAYOFWEEK" if args.len() == 1 => ScalarFunction::DatePart(DatePart::DayOfWeek),
        "WEEKDAY" if args.len() == 1 => ScalarFunction::DatePart(DatePart::WeekDay),
        "DAYOFYEAR" if args.len() == 1 => ScalarFunction::DatePart(DatePart::DayOfYear),
        "WEEK" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Week),
        "WEEK" if args.len() == 2 => {
            let mode = match &args[1].kind {
                BoundExprKind::Literal(Value::Int64(mode @ 0..=7)) => {
                    u8::try_from(*mode).expect("WEEK mode is bounded")
                }
                BoundExprKind::Literal(Value::UInt64(mode @ 0..=7)) => {
                    u8::try_from(*mode).expect("WEEK mode is bounded")
                }
                _ => return Err(BindError::UnsupportedExpression(function.to_string())),
            };
            args.truncate(1);
            ScalarFunction::DatePart(DatePart::WeekMode(mode))
        }
        "WEEKOFYEAR" if args.len() == 1 => ScalarFunction::DatePart(DatePart::IsoWeek),
        "DAYNAME" if args.len() == 1 => ScalarFunction::DayName,
        "MONTHNAME" if args.len() == 1 => ScalarFunction::MonthName,
        "LAST_DAY" if args.len() == 1 => ScalarFunction::LastDay,
        "TO_DAYS" if args.len() == 1 => ScalarFunction::ToDays,
        "TO_SECONDS" if args.len() == 1 => ScalarFunction::ToSeconds,
        "FROM_DAYS" if args.len() == 1 => ScalarFunction::FromDays,
        "YEARWEEK" if args.len() == 1 => ScalarFunction::YearWeek,
        // A written mode stays an argument; only a constant one is taken.
        "YEARWEEK"
            if args.len() == 2
                && matches!(
                    args[1].kind,
                    BoundExprKind::Literal(Value::Int64(0..=7) | Value::UInt64(0..=7))
                ) =>
        {
            ScalarFunction::YearWeek
        }
        "TIME_TO_SEC" if args.len() == 1 => ScalarFunction::TimeToSec,
        "PERIOD_ADD" if args.len() == 2 => ScalarFunction::PeriodAdd,
        "PERIOD_DIFF" if args.len() == 2 => ScalarFunction::PeriodDiff,
        "SEC_TO_TIME" if args.len() == 1 => ScalarFunction::SecToTime,
        "ADDTIME" if args.len() == 2 => ScalarFunction::AddTime,
        "SUBTIME" if args.len() == 2 => ScalarFunction::SubTime,
        "TIMEDIFF" if args.len() == 2 => ScalarFunction::TimeDiff,
        "MAKEDATE" if args.len() == 2 => ScalarFunction::MakeDate,
        "CURTIME" | "CURRENT_TIME" if args.is_empty() => ScalarFunction::Curtime,
        "STR_TO_DATE" if args.len() == 2 => ScalarFunction::StrToDate,
        "CONVERT_TZ" if args.len() == 3 => ScalarFunction::ConvertTz,
        "CHAR" if !args.is_empty() => ScalarFunction::Char,
        "RAND" if args.is_empty() => ScalarFunction::Rand,
        "RAND" if args.len() == 1 => ScalarFunction::RandSeeded,
        "PI" if args.is_empty() => ScalarFunction::Pi,
        "REGEXP_LIKE" if matches!(args.len(), 2 | 3) => {
            ScalarFunction::RegexpLike { negated: false }
        }
        "REGEXP_SUBSTR" if (2..=5).contains(&args.len()) => ScalarFunction::RegexpSubstr,
        "REGEXP_INSTR" if (2..=6).contains(&args.len()) => ScalarFunction::RegexpInstr,
        "REGEXP_REPLACE" if (3..=6).contains(&args.len()) => ScalarFunction::RegexpReplace,
        "JSON_EXTRACT" if args.len() >= 2 => ScalarFunction::JsonExtract { unquote: false },
        "JSON_UNQUOTE" if args.len() == 1 => ScalarFunction::JsonUnquote,
        "SUBSTRING_INDEX" if args.len() == 3 => ScalarFunction::SubstringIndex,
        "CONV" if args.len() == 3 => ScalarFunction::Conv,
        "MAKETIME" if args.len() == 3 => ScalarFunction::MakeTime,
        "JSON_VALID" if args.len() == 1 => ScalarFunction::JsonValid,
        "JSON_SEARCH" if matches!(args.len(), 3 | 4) => ScalarFunction::JsonSearch,
        "JSON_VALUE" if args.len() == 2 => ScalarFunction::JsonValue,
        "JSON_TYPE" if args.len() == 1 => ScalarFunction::JsonType,
        "JSON_LENGTH" if matches!(args.len(), 1 | 2) => ScalarFunction::JsonLength,
        "JSON_KEYS" if matches!(args.len(), 1 | 2) => ScalarFunction::JsonKeys,
        "JSON_CONTAINS" if matches!(args.len(), 2 | 3) => ScalarFunction::JsonContains,
        "JSON_CONTAINS_PATH" if args.len() >= 3 => ScalarFunction::JsonContainsPath,
        "JSON_SET" if args.len() >= 3 && args.len() % 2 == 1 => {
            wrap_json_modify_values(&mut args);
            ScalarFunction::JsonModify {
                insert: true,
                replace: true,
            }
        }
        "JSON_INSERT" if args.len() >= 3 && args.len() % 2 == 1 => {
            wrap_json_modify_values(&mut args);
            ScalarFunction::JsonModify {
                insert: true,
                replace: false,
            }
        }
        "JSON_REPLACE" if args.len() >= 3 && args.len() % 2 == 1 => {
            wrap_json_modify_values(&mut args);
            ScalarFunction::JsonModify {
                insert: false,
                replace: true,
            }
        }
        "JSON_ARRAY_APPEND" if args.len() >= 3 && args.len() % 2 == 1 => {
            wrap_json_modify_values(&mut args);
            ScalarFunction::JsonArrayModify { insert: false }
        }
        "JSON_ARRAY_INSERT" if args.len() >= 3 && args.len() % 2 == 1 => {
            wrap_json_modify_values(&mut args);
            ScalarFunction::JsonArrayModify { insert: true }
        }
        "JSON_MERGE_PRESERVE" if args.len() >= 2 => ScalarFunction::JsonMergePreserve,
        // The older name of the same merge; its own arm, as for the clock names.
        #[allow(clippy::match_same_arms)]
        "JSON_MERGE" if args.len() >= 2 => ScalarFunction::JsonMergePreserve,
        "JSON_REMOVE" if args.len() >= 2 => ScalarFunction::JsonRemove,
        "JSON_MERGE_PATCH" if args.len() >= 2 => ScalarFunction::JsonMergePatch,
        "JSON_DEPTH" if args.len() == 1 => ScalarFunction::JsonDepth,
        "JSON_QUOTE" if args.len() == 1 => ScalarFunction::JsonQuote,
        "JSON_PRETTY" if args.len() == 1 => ScalarFunction::JsonPretty,
        "JSON_OVERLAPS" if args.len() == 2 => ScalarFunction::JsonOverlaps,
        "JSON_OBJECT" if args.len() % 2 == 0 => ScalarFunction::JsonObject,
        "JSON_ARRAY" => ScalarFunction::JsonArray,
        "GREATEST" if args.len() >= 2 => ScalarFunction::Greatest {
            decimal: matches!(extremum_result_type(&args)?, Some(DataType::Decimal { .. })),
        },
        "LEAST" if args.len() >= 2 => ScalarFunction::Least {
            decimal: matches!(extremum_result_type(&args)?, Some(DataType::Decimal { .. })),
        },
        // MOD(a, b) is the % operator spelled as a function.
        "MOD" if args.len() == 2 => return Ok(bind_modulo(args)),
        "NOW" | "CURRENT_TIMESTAMP" | "SYSDATE" if args.is_empty() => ScalarFunction::Now,
        // A second arm rather than a longer first one: each spelling stays on a
        // line that dispatches, which is where the parity count reads it.
        #[allow(clippy::match_same_arms)]
        "LOCALTIME" | "LOCALTIMESTAMP" if args.is_empty() => ScalarFunction::Now,
        "CURDATE" | "CURRENT_DATE" if args.is_empty() => ScalarFunction::CurrentDate,
        "UTC_TIMESTAMP" if args.is_empty() => ScalarFunction::UtcTimestamp,
        "UTC_DATE" if args.is_empty() => ScalarFunction::UtcDate,
        "UTC_TIME" if args.is_empty() => ScalarFunction::UtcTime,
        // TIMESTAMP(expr) is its argument as a DATETIME; TIMESTAMP(expr, time)
        // adds the time to that DATETIME, so a DATE and a TIME column
        // combine into the instant they name.
        "TIMESTAMP" if matches!(args.len(), 1 | 2) => {
            let first = args.remove(0);
            let target = DataType::DateTime64 {
                fsp: temporal_argument_precision(&first),
            };
            // Text that is no date is NULL, as in a cast that is written.
            let text = matches!(first.data_type, Some(DataType::Utf8));
            let function = if text {
                ScalarFunction::DeclaredCast {
                    target,
                    characters: None,
                }
            } else {
                ScalarFunction::Cast(target)
            };
            if text && args.is_empty() {
                return bind_scalar(function, vec![first]);
            }
            let mut operands = vec![first];
            if text {
                // A time is added to a date with a zero month or day in
                // every mode, and to 30 February in one only.
                let mode = crate::session_parse_mode();
                let policy = (u64::from(mode.allow_invalid_dates) << 2)
                    | (u64::from(mode.time_truncate_fractional) << 3);
                operands.push(BoundExpr {
                    data_type: Some(DataType::UInt64),
                    nullable: false,
                    kind: BoundExprKind::Literal(Value::UInt64(policy)),
                });
            }
            let datetime = BoundExpr {
                data_type: Some(target),
                nullable: true,
                kind: BoundExprKind::Scalar {
                    function,
                    args: operands,
                },
            };
            if args.is_empty() {
                return Ok(datetime);
            }
            args.insert(0, datetime);
            ScalarFunction::AddTime
        }
        "DATE" if args.len() == 1 => ScalarFunction::Date,
        "TIME" if args.len() == 1 => ScalarFunction::Time,
        "YEAR" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Year),
        "MONTH" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Month),
        "DAY" | "DAYOFMONTH" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Day),
        "HOUR" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Hour),
        "MINUTE" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Minute),
        "SECOND" if args.len() == 1 => ScalarFunction::DatePart(DatePart::Second),
        "MICROSECOND" if args.len() == 1 => ScalarFunction::ExtractMicros {
            leading: None,
            signed: false,
        },
        "DATE_FORMAT" if args.len() == 2 => ScalarFunction::DateFormat,
        "TIME_FORMAT" if args.len() == 2 => ScalarFunction::TimeFormat,
        "DATEDIFF" if args.len() == 2 => ScalarFunction::DateDiff,
        "UNIX_TIMESTAMP" if args.len() <= 1 => ScalarFunction::UnixTimestamp,
        "FROM_UNIXTIME" if args.len() == 1 => ScalarFunction::FromUnixTime,
        // The quantity of a compound interval written as an expression; the
        // parser wraps it (see `interval`).
        name if crate::SpatialFunction::from_name(name, args.len()).is_some() => {
            ScalarFunction::Spatial(
                crate::SpatialFunction::from_name(name, args.len())
                    .ok_or_else(|| BindError::UnsupportedExpression(function.to_string()))?,
            )
        }
        name if args.len() == 1 && crate::CompoundUnit::from_function_name(name).is_some() => {
            ScalarFunction::IntervalQuantity(
                crate::CompoundUnit::from_function_name(name)
                    .ok_or_else(|| BindError::UnsupportedExpression(function.to_string()))?,
            )
        }
        // Bound before this match as another expression; a call that reaches
        // here has a number of arguments that spelling does not take.
        "ISNULL" | "BIT_LENGTH" | "STRCMP" | "QUOTE" | "MAKE_SET" | "EXPORT_SET" => {
            return Err(BindError::ParameterCount(function_name));
        }
        // A function this match knows, called with a number of arguments
        // none of its arms takes.
        name if takes_counted_arguments(name) => {
            return Err(BindError::ParameterCount(name.to_owned()));
        }
        _ => return Err(BindError::UnsupportedExpression(function.to_string())),
    };
    if matches!(
        scalar,
        ScalarFunction::JsonArray | ScalarFunction::JsonObject
    ) {
        let values_at_odd = scalar == ScalarFunction::JsonObject;
        args = args
            .into_iter()
            .enumerate()
            .map(|(index, arg)| {
                if !values_at_odd || index % 2 == 1 {
                    json_member_value(arg)
                } else {
                    Ok(arg)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
    }
    // A number converts as the DATETIME its digits spell.
    if scalar == ScalarFunction::ConvertTz
        && (super::exact_numeric_type(args[0].data_type)
            || matches!(
                args[0].data_type,
                Some(DataType::Float32 | DataType::Float64)
            ))
    {
        let fsp = temporal_argument_precision(&args[0]);
        let number = args.remove(0);
        args.insert(
            0,
            bind_scalar(
                ScalarFunction::Cast(DataType::DateTime64 { fsp }),
                vec![number],
            )?,
        );
    }
    if scalar == ScalarFunction::NullIf && args.len() == 2 {
        let second = args.remove(1);
        let first = args.remove(0);
        let second = super::year_constant_operand(&first, second);
        let first = super::year_constant_operand(&second, first);
        args.push(first);
        args.push(second);
    }
    let json = |arg: &BoundExpr| arg.data_type == Some(DataType::Json);
    if args.iter().any(json) {
        let written = |index: usize| match arguments.args.get(index) {
            Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(written))) => Some(written),
            _ => None,
        };
        match scalar {
            // NULLIF compares by MySQL's JSON comparison, as `=` does.
            ScalarFunction::NullIf if args.len() == 2 => {
                if let (Some(left), Some(right)) = (written(0), written(1)) {
                    return super::json_null_if(std::mem::take(&mut args), left, right, tables);
                }
            }
            // Measured against MySQL 8.4: with a JSON argument, GREATEST and
            // LEAST compare every argument as text - a JSON value as its JSON
            // text, a number as its digits - under utf8mb4_bin, the JSON
            // text's own implicit collation, or under a collation an
            // argument names explicitly; and answer that text
            // (`GREATEST(json '"b"', 'a')` is `a`). Beside a date or time a
            // JSON value that holds none is the smallest date: GREATEST
            // answers the date, LEAST the JSON value, both as text.
            ScalarFunction::Greatest { .. } | ScalarFunction::Least { .. } => {
                if args.iter().any(super::temporal) {
                    return json_beside_date_extreme(
                        std::mem::take(&mut args),
                        matches!(scalar, ScalarFunction::Greatest { .. }),
                        &function_name,
                    );
                }
                args = std::mem::take(&mut args)
                    .into_iter()
                    .map(|arg| {
                        if arg.data_type == Some(DataType::Json) {
                            let nullable = arg.nullable;
                            return BoundExpr {
                                data_type: Some(DataType::Utf8),
                                nullable,
                                kind: BoundExprKind::Scalar {
                                    function: ScalarFunction::JsonText,
                                    args: vec![arg],
                                },
                            };
                        }
                        let arg = if arg.data_type == Some(DataType::Boolean) {
                            super::cast_to(arg, DataType::Int64)
                        } else {
                            arg
                        };
                        if arg.data_type == Some(DataType::Utf8) {
                            return arg;
                        }
                        // A number is compared as its digits, under the
                        // JSON text's collation as the JSON value is.
                        let text = super::cast_to(arg, DataType::Utf8);
                        let nullable = text.nullable;
                        BoundExpr {
                            data_type: Some(DataType::Utf8),
                            nullable,
                            kind: BoundExprKind::Scalar {
                                function: ScalarFunction::JsonText,
                                args: vec![text],
                            },
                        }
                    })
                    .collect();
            }
            _ => {}
        }
    }
    if scalar == ScalarFunction::BitCount
        && let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(written))) = arguments.args.first()
    {
        let arg = args.remove(0);
        args.push(
            if arg.data_type == Some(DataType::Binary) && !super::unintroduced_bit_literal(written)
            {
                arg
            } else {
                super::numeric_bit_input(arg, written)?
            },
        );
    }
    // `CHAR` reads an unintroduced hex or bit literal as the number its
    // bytes spell, not as text: `CHAR(0x41)` is `A`.
    if scalar == ScalarFunction::Char {
        let bound = std::mem::take(&mut args);
        for (index, arg) in bound.into_iter().enumerate() {
            let written = match arguments.args.get(index) {
                Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(written)))
                    if super::unintroduced_bit_literal(written) =>
                {
                    Some(written)
                }
                _ => None,
            };
            args.push(match written {
                Some(written) => super::numeric_bit_input(arg, written)?,
                None => arg,
            });
        }
    }
    let bound = bind_scalar(scalar, args)?;
    // RETURNING is a cast over the extracted member, which keeps JSON_VALUE
    // itself a single job and reuses the CAST target table wholesale.
    match json_value_returning {
        Some(target) => bind_scalar(ScalarFunction::Cast(target), vec![bound]),
        None => Ok(bound),
    }
}

/// Whether an expression is a truth value rather than a number that
/// happens to be 0 or 1: the TRUE and FALSE literals, a comparison, a
/// logical operator, or a predicate. A JSON constructor writes such a
/// value as `true` or `false`; a BOOLEAN column, and a truth value that
/// passed through IF, CASE or COALESCE, is the number.
fn writes_json_boolean(expr: &BoundExpr) -> bool {
    if expr.data_type != Some(DataType::Boolean) {
        return false;
    }
    match &expr.kind {
        BoundExprKind::Literal(Value::Boolean(_))
        | BoundExprKind::Binary { .. }
        | BoundExprKind::Unary { .. }
        | BoundExprKind::IsNull { .. } => true,
        BoundExprKind::Scalar { function, args } => match function {
            ScalarFunction::InList { .. }
            | ScalarFunction::Between { .. }
            | ScalarFunction::Like { .. } => true,
            // `a <=> b` is bound as COALESCE(both NULL OR a = b, FALSE).
            ScalarFunction::Coalesce => matches!(
                args.as_slice(),
                [
                    BoundExpr {
                        kind: BoundExprKind::Binary {
                            op: BinaryOp::Or,
                            ..
                        },
                        ..
                    },
                    BoundExpr {
                        kind: BoundExprKind::Literal(Value::Boolean(false)),
                        ..
                    },
                ]
            ),
            _ => false,
        },
        _ => false,
    }
}

/// A value on its way into a JSON document: a truth value as the literal
/// `true` or `false`, anything else as it is.
pub(super) fn json_member_value(value: BoundExpr) -> Result<BoundExpr, BindError> {
    if writes_json_boolean(&value) {
        json_boolean(value)
    } else {
        Ok(value)
    }
}

/// A truth value as the JSON literal a constructor writes it as; unknown
/// stays NULL.
fn json_boolean(truth: BoundExpr) -> Result<BoundExpr, BindError> {
    let json = |value: Value, nullable: bool| BoundExpr {
        kind: BoundExprKind::Literal(value),
        data_type: Some(DataType::Json),
        nullable,
    };
    let negated = BoundExpr {
        nullable: truth.nullable,
        data_type: Some(DataType::Boolean),
        kind: BoundExprKind::Unary {
            op: crate::bound::UnaryOp::Not,
            expr: Box::new(truth.clone()),
        },
    };
    let unknown = bind_scalar(
        ScalarFunction::If,
        vec![
            negated,
            json(Value::Utf8("false".to_owned()), false),
            json(Value::Null, true),
        ],
    )?;
    bind_scalar(
        ScalarFunction::If,
        vec![truth, json(Value::Utf8("true".to_owned()), false), unknown],
    )
}

/// `COLLATION(x)`, `CHARSET(x)` and `COERCIBILITY(x)`: a constant read off
/// the expression as written, never off its value.
fn bind_collation_report(
    name: &str,
    function: &Function,
    arguments: &sqlparser::ast::FunctionArgumentList,
    tables: &[BoundTable],
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let [FunctionArg::Unnamed(FunctionArgExpr::Expr(operand))] = arguments.args.as_slice() else {
        return Err(if arguments.args.len() == 1 {
            BindError::UnsupportedExpression(function.to_string())
        } else {
            BindError::ParameterCount(name.to_owned())
        });
    };
    let identity = super::collation_identity::identity(name, operand, tables, subqueries)?;
    Ok(match name {
        "COERCIBILITY" => BoundExpr {
            kind: BoundExprKind::Literal(Value::Int64(i64::from(identity.coercibility))),
            data_type: Some(DataType::Int64),
            nullable: false,
        },
        "CHARSET" => text_constant(identity.charset()),
        _ => text_constant(&identity.collation),
    })
}

/// `WEIGHT_STRING(str)`, `WEIGHT_STRING(str AS CHAR(N))` and
/// `WEIGHT_STRING(str AS BINARY(N))`.
///
/// The weights belong to the collation the string resolves to, so the
/// answer is given only where that collation is known and its weights are
/// `MySQL`'s byte for byte; any other string is refused by collation name.
#[allow(clippy::too_many_lines)]
fn bind_weight_string(
    name: &str,
    function: &Function,
    arguments: &sqlparser::ast::FunctionArgumentList,
    tables: &[BoundTable],
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    const SHOWN: &str = "WEIGHT_STRING";
    // A refusal names the call as the statement wrote it, not the internal
    // name its length clause is parsed under.
    let written = match arguments.args.as_slice() {
        [value, length] if name == crate::call_forms::WEIGHT_STRING_CHAR => {
            format!("{SHOWN}({value} AS CHAR({length}))")
        }
        [value, length] if name == crate::call_forms::WEIGHT_STRING_BINARY => {
            format!("{SHOWN}({value} AS BINARY({length}))")
        }
        _ => function.to_string(),
    };
    let refuse =
        |reason: &str| BindError::UnsupportedExpression(format!("{SHOWN}: {reason} in {written}"));
    let operands = arguments
        .args
        .iter()
        .map(|argument| match argument {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expression)) => Some(expression),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| BindError::UnsupportedExpression(written.clone()))?;
    // A whole number written as a literal, in digits or in hex.
    let number = |expression: &Expr| match expression {
        Expr::Value(value) => match &value.value {
            SqlValue::Number(digits, _) => digits.parse::<u32>().ok(),
            SqlValue::HexStringLiteral(digits) => u32::from_str_radix(digits, 16).ok(),
            _ => None,
        },
        _ => None,
    };
    let within = |length: Option<u32>| {
        length
            .filter(|length| *length <= 1 << 20)
            .and_then(std::num::NonZeroU32::new)
    };
    let mut bytes = None;
    let mut fill = false;
    let (operand, length) = match (name, operands.as_slice()) {
        (SHOWN, [operand]) => (*operand, None),
        // The form the server's own tests write: the weights of the first
        // `count` characters, cut to `width` bytes, and with flag 0x80
        // made exactly that wide. Flag 0x40 changes nothing; any other
        // flag, and a zero that means "no limit", is refused.
        (SHOWN, [operand, width, count, flags]) => {
            let (Some(width), Some(count)) = (within(number(width)), within(number(count))) else {
                return Err(refuse("a width or count outside 1 to 1048576"));
            };
            let Some(flags) = number(flags).filter(|flags| flags & !0xc0 == 0) else {
                return Err(refuse("flags other than 0x40 and 0x80"));
            };
            bytes = Some(width);
            fill = flags & 0x80 != 0;
            (*operand, Some(count))
        }
        (SHOWN, _) => return Err(BindError::ParameterCount(SHOWN.to_owned())),
        (_, [operand, length]) => {
            let length =
                within(number(length)).ok_or_else(|| refuse("a length outside 1 to 1048576"))?;
            (*operand, Some(length))
        }
        _ => return Err(BindError::UnsupportedExpression(written.clone())),
    };
    let identity = super::collation_identity::identity(SHOWN, operand, tables, subqueries)?;
    if identity.is_null() {
        return bind_expr_inner(operand, tables, &mut None, &mut None, subqueries);
    }
    if !identity.is_string() {
        return Err(refuse("the weights of a value that is not a string"));
    }
    if name == crate::call_forms::WEIGHT_STRING_BINARY {
        // The string cast to that many bytes, which weigh themselves.
        let cast = Expr::Cast {
            kind: sqlparser::ast::CastKind::Cast,
            expr: Box::new(operand.clone()),
            data_type: SqlDataType::Binary(length.map(|length| u64::from(length.get()))),
            array: false,
            format: None,
        };
        return bind_expr_inner(&cast, tables, &mut None, &mut None, subqueries);
    }
    let bound = bind_expr_inner(operand, tables, &mut None, &mut None, subqueries)?;
    // An ENUM or SET column weighs as the number it stores.
    if let BoundExprKind::Column(column) = &bound.kind
        && (column.enum_labels.is_some() || column.declared_set)
    {
        return Err(refuse("the weights of an ENUM or SET column"));
    }
    let mut narrow = false;
    let collation = match (identity.collation.as_str(), bound.data_type) {
        ("binary", Some(DataType::Binary)) => None,
        (
            "utf8mb4_0900_ai_ci" | "utf8mb4_general_ci" | "utf8mb4_unicode_ci" | "utf8mb4_bin",
            Some(DataType::Utf8),
        ) if crate::text_charset::character_set(&bound) == pintail_types::CharacterSet::Utf8Mb4 => {
            crate::bound::NamedCollation::from_name(&identity.collation)
        }
        // utf8mb3 holds the basic plane alone, where these weigh every
        // character as their utf8mb4 namesakes do; the binary one writes
        // two bytes a character.
        ("utf8mb3_general_ci" | "utf8mb3_unicode_ci" | "utf8mb3_bin", Some(DataType::Utf8))
            if crate::text_charset::character_set(&bound)
                == pintail_types::CharacterSet::Utf8Mb3 =>
        {
            narrow = true;
            crate::bound::NamedCollation::from_name(&identity.collation)
        }
        (collation, _) => {
            return Err(refuse(&format!(
                "weights under {collation} are not implemented"
            )));
        }
    };
    bind_scalar(
        ScalarFunction::WeightString {
            collation,
            characters: length,
            bytes,
            fill,
            narrow,
        },
        vec![bound],
    )
}

/// `GET_FORMAT(DATE | TIME | DATETIME | TIMESTAMP, 'name')`: the format
/// string a region writes that type in, NULL for a name that is not one of
/// the five. The name is matched whole, ASCII case aside.
fn bind_get_format(
    function: &Function,
    arguments: &sqlparser::ast::FunctionArgumentList,
) -> Result<BoundExpr, BindError> {
    const FORMATS: [(&str, [&str; 3]); 5] = [
        ("EUR", ["%d.%m.%Y", "%H.%i.%s", "%Y-%m-%d %H.%i.%s"]),
        ("USA", ["%m.%d.%Y", "%h:%i:%s %p", "%Y-%m-%d %H.%i.%s"]),
        ("JIS", ["%Y-%m-%d", "%H:%i:%s", "%Y-%m-%d %H:%i:%s"]),
        ("ISO", ["%Y-%m-%d", "%H:%i:%s", "%Y-%m-%d %H:%i:%s"]),
        ("INTERNAL", ["%Y%m%d", "%H%i%s", "%Y%m%d%H%i%s"]),
    ];
    let unsupported = || BindError::UnsupportedExpression(function.to_string());
    let [
        FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(kind))),
        FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Value(region))),
    ] = arguments.args.as_slice()
    else {
        return Err(if arguments.args.len() == 2 {
            unsupported()
        } else {
            BindError::ParameterCount("GET_FORMAT".to_owned())
        });
    };
    // Lower case, so the callable count does not read a type as a function.
    let named = |name: &str| kind.quote_style.is_none() && kind.value.eq_ignore_ascii_case(name);
    let kind = if named("date") {
        0
    } else if named("time") {
        1
    } else if named("datetime") || named("timestamp") {
        2
    } else {
        return Err(unsupported());
    };
    let found = match &region.value {
        SqlValue::SingleQuotedString(name) | SqlValue::DoubleQuotedString(name) => FORMATS
            .iter()
            .find(|(region, _)| region.eq_ignore_ascii_case(name))
            .map(|(_, formats)| formats[kind]),
        SqlValue::Null => None,
        _ => return Err(unsupported()),
    };
    match found {
        Some(format) => super::bind_literal(&SqlValue::SingleQuotedString(format.to_owned())),
        None => Ok(BoundExpr {
            kind: BoundExprKind::Literal(Value::Null),
            data_type: Some(DataType::Utf8),
            nullable: true,
        }),
    }
}

fn text_constant(text: &str) -> BoundExpr {
    BoundExpr {
        kind: BoundExprKind::Literal(Value::Utf8(text.to_owned())),
        data_type: Some(DataType::Utf8),
        nullable: false,
    }
}

/// `TIMESTAMPADD(unit, amount, datetime)` is `DATE_ADD` with reordered
/// arguments.
/// The one space `LTRIM` and `RTRIM` strip, as `TRIM(LEADING ' ' FROM x)`
/// writes it.
fn space_literal() -> BoundExpr {
    BoundExpr {
        kind: BoundExprKind::Literal(Value::Utf8(" ".into())),
        data_type: Some(DataType::Utf8),
        nullable: false,
    }
}

/// A function that is another expression under its own name, as the
/// expression it stands for: `ISNULL(x)` is `x IS NULL`, `BIT_LENGTH(x)` is
/// `LENGTH(x) * 8`, and `STRCMP(a, b)` is `(a > b) - (a < b)` over both
/// arguments read as text, which is NULL when either is and otherwise the
/// sign of the comparison under the collation the pair resolves to. A date
/// or time argument is refused: `MySQL`'s answer over a temporal column does
/// not follow the text the value prints as.
fn respelled_call(
    name: &str,
    function: &Function,
    arguments: &sqlparser::ast::FunctionArgumentList,
    tables: &[BoundTable],
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<Option<Expr>, BindError> {
    use sqlparser::ast::{BinaryOperator, CastKind, Ident, ObjectName};
    // Every scalar call passes through here; only these go further.
    let composed = name == crate::interval::RANGE_FUNCTION;
    if !composed
        && !matches!(
            name,
            "ISNULL" | "BIT_LENGTH" | "STRCMP" | "QUOTE" | "MAKE_SET" | "EXPORT_SET"
        )
    {
        return Ok(None);
    }
    let Some(operands) = arguments
        .args
        .iter()
        .map(|argument| match argument {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expression)) => Some(expression),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let nested = |operand: &Expr| Expr::Nested(Box::new(operand.clone()));
    if composed {
        return Ok(range_index(&operands));
    }
    Ok(match (name, operands.as_slice()) {
        ("QUOTE", [operand]) => Some(quoted(function, operand)),
        ("MAKE_SET", [bits, members @ ..]) if !members.is_empty() => {
            Some(made_set(function, bits, members))
        }
        ("EXPORT_SET", [bits, on, off, rest @ ..]) if rest.len() <= 2 => {
            Some(exported_set(function, bits, on, off, rest)?)
        }
        ("ISNULL", [operand]) => Some(Expr::IsNull(Box::new(nested(operand)))),
        ("BIT_LENGTH", [_]) => {
            let mut length = function.clone();
            length.name = ObjectName::from(vec![Ident::new("LENGTH")]);
            Some(Expr::BinaryOp {
                left: Box::new(Expr::Function(length)),
                op: BinaryOperator::Multiply,
                right: Box::new(Expr::Value(
                    SqlValue::Number("8".to_owned(), false).with_empty_span(),
                )),
            })
        }
        ("STRCMP", [left, right]) => {
            // A number or a date compares by its text here, never by value:
            // STRCMP(9, 10) is 1.
            let bound = |operand: &Expr| {
                bind_expr_inner(operand, tables, &mut None, &mut None, subqueries).ok()
            };
            let (bound_left, bound_right) = (bound(left), bound(right));
            let text = |operand: &Expr, own: Option<&BoundExpr>, other: Option<&BoundExpr>| {
                let refused = || {
                    BindError::InvalidScalarFunction(
                        "STRCMP over a date, time or JSON value".to_owned(),
                    )
                };
                let as_text = || Expr::Cast {
                    kind: CastKind::Cast,
                    expr: Box::new(operand.clone()),
                    data_type: SqlDataType::Char(None),
                    array: false,
                    format: None,
                };
                match own.and_then(|own| own.data_type) {
                    None | Some(DataType::Utf8 | DataType::Binary) => Ok(nested(operand)),
                    Some(
                        DataType::Date32
                        | DataType::DateTime64 { .. }
                        | DataType::Time64 { .. }
                        | DataType::Year,
                    ) => match (own, other) {
                        (Some(own), Some(other)) if temporal_column_reads_as_text(own, other)? => {
                            Ok(as_text())
                        }
                        _ => Err(refused()),
                    },
                    Some(DataType::Json) => Err(refused()),
                    // A number beside a date or time is not its text either.
                    Some(_) if other.is_some_and(is_temporal) => Err(refused()),
                    Some(_) => Ok(as_text()),
                }
            };
            let (left, right) = (
                text(left, bound_left.as_ref(), bound_right.as_ref())?,
                text(right, bound_right.as_ref(), bound_left.as_ref())?,
            );
            let side = |op| {
                Expr::Nested(Box::new(Expr::BinaryOp {
                    left: Box::new(left.clone()),
                    op,
                    right: Box::new(right.clone()),
                }))
            };
            Some(Expr::BinaryOp {
                left: Box::new(side(BinaryOperator::Gt)),
                op: BinaryOperator::Minus,
                right: Box::new(side(BinaryOperator::Lt)),
            })
        }
        _ => None,
    })
}

fn is_temporal(expr: &BoundExpr) -> bool {
    matches!(
        expr.data_type,
        Some(
            DataType::Date32
                | DataType::DateTime64 { .. }
                | DataType::Time64 { .. }
                | DataType::Year
        )
    )
}

/// Whether `STRCMP` compares the date or time `temporal` with `other` by the
/// text it prints as. `MySQL` does over a column in three cases, each
/// measured: against a text column, against another date or time column of
/// its own kind, and - for a DATE, DATETIME, TIMESTAMP or YEAR column -
/// against a string constant, which for the first three has to read as a
/// date. Everywhere else its answer does not follow the text: a TIME column
/// against any constant, and any of them against a number, compare the text
/// with the constant's internal form.
///
/// # Errors
///
/// A string constant that is not a date, against a DATE, DATETIME or
/// TIMESTAMP column, which `MySQL` refuses too.
fn temporal_column_reads_as_text(
    temporal: &BoundExpr,
    other: &BoundExpr,
) -> Result<bool, BindError> {
    let column = |expr: &BoundExpr| {
        matches!(expr.kind, BoundExprKind::Column(_))
            || expr
                .session_timestamp_source()
                .is_some_and(|source| matches!(source.kind, BoundExprKind::Column(_)))
    };
    if !column(temporal) {
        return Ok(false);
    }
    let clock = matches!(temporal.data_type, Some(DataType::Time64 { .. }));
    if column(other) {
        return Ok(match other.data_type {
            Some(DataType::Utf8) => true,
            Some(DataType::Time64 { .. }) => clock,
            Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Year) => !clock,
            _ => false,
        });
    }
    let literal = crate::text_charset::literal_value(other);
    let Some(Value::Utf8(written)) = literal.as_deref() else {
        return Ok(false);
    };
    match temporal.data_type {
        Some(DataType::Year) => Ok(true),
        Some(DataType::Date32 | DataType::DateTime64 { .. }) => {
            if super::TemporalLiteral::parse(written).is_some_and(|date| date.is_valid()) {
                Ok(true)
            } else {
                Err(BindError::UnsupportedExpression(format!(
                    "incorrect {} value: '{written}'",
                    if temporal.data_type == Some(DataType::Date32) {
                        "DATE"
                    } else {
                        "DATETIME"
                    }
                )))
            }
        }
        _ => Ok(false),
    }
}

fn number(text: impl Into<String>) -> Expr {
    Expr::Value(SqlValue::Number(text.into(), false).with_empty_span())
}

fn text(value: &str) -> Expr {
    Expr::Value(SqlValue::SingleQuotedString(value.to_owned()).with_empty_span())
}

fn null() -> Expr {
    Expr::Value(SqlValue::Null.with_empty_span())
}

fn operation(left: Expr, op: sqlparser::ast::BinaryOperator, right: Expr) -> Expr {
    // Rewrites write an operand once for each of many parts, all of which
    // come through here or through the two functions below.
    crate::planning::check();
    Expr::Nested(Box::new(Expr::BinaryOp {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }))
}

/// `CASE WHEN c1 THEN r1 ... [ELSE e] END`.
fn searched_case(branches: Vec<(Expr, Expr)>, otherwise: Option<Expr>) -> Expr {
    crate::planning::check();
    Expr::Case {
        case_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
        end_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
        operand: None,
        conditions: branches
            .into_iter()
            .map(|(condition, result)| sqlparser::ast::CaseWhen { condition, result })
            .collect(),
        else_result: otherwise.map(Box::new),
    }
}

/// A call of `name` over `arguments`, written where `function` was.
fn call_of(function: &Function, name: &str, arguments: Vec<Expr>) -> Expr {
    crate::planning::check();
    let mut call = function.clone();
    call.name = sqlparser::ast::ObjectName::from(vec![sqlparser::ast::Ident::new(name)]);
    call.args = FunctionArguments::List(sqlparser::ast::FunctionArgumentList {
        duplicate_treatment: None,
        args: arguments
            .into_iter()
            .map(|argument| FunctionArg::Unnamed(FunctionArgExpr::Expr(argument)))
            .collect(),
        clauses: Vec::new(),
    });
    Expr::Function(call)
}

/// `INTERVAL(N, N1, N2, ...)`: the position of the first listed value above
/// `N`, counting from zero, or the number of values when none is; -1 for a
/// NULL `N`. Every argument is read as a number, and a NULL listed value is
/// passed over, which a comparison that is not true does by itself.
///
/// `MySQL` searches a list of more than eight constants by halving; over a
/// list in ascending order, which is what the function is defined for, that
/// finds the same position.
fn range_index(operands: &[&Expr]) -> Option<Expr> {
    use sqlparser::ast::BinaryOperator;
    let [subject, values @ ..] = operands else {
        return None;
    };
    if values.is_empty() {
        return None;
    }
    let numeric = |operand: &Expr| operation(operand.clone(), BinaryOperator::Plus, number("0"));
    let mut branches = vec![(
        Expr::IsNull(Box::new(Expr::Nested(Box::new((*subject).clone())))),
        Expr::UnaryOp {
            op: sqlparser::ast::UnaryOperator::Minus,
            expr: Box::new(number("1")),
        },
    )];
    for (index, value) in values.iter().enumerate() {
        branches.push((
            operation(numeric(value), BinaryOperator::Gt, numeric(subject)),
            number(index.to_string()),
        ));
    }
    Some(searched_case(
        branches,
        Some(number(values.len().to_string())),
    ))
}

/// `QUOTE(str)`: the text as a string literal that reads back as itself -
/// in single quotes, with a backslash before each backslash and single
/// quote, and the NUL and Control-Z bytes written `\0` and `\Z`. A NULL is
/// the unquoted word `NULL`.
fn quoted(function: &Function, operand: &Expr) -> Expr {
    let mut escaped = Expr::Nested(Box::new(operand.clone()));
    for (from, to) in [
        ("\\", "\\\\"),
        ("'", "\\'"),
        ("\0", "\\0"),
        ("\u{1a}", "\\Z"),
    ] {
        escaped = call_of(function, "REPLACE", vec![escaped, text(from), text(to)]);
    }
    searched_case(
        vec![(
            Expr::IsNull(Box::new(Expr::Nested(Box::new(operand.clone())))),
            text("NULL"),
        )],
        Some(call_of(
            function,
            "CONCAT",
            vec![text("'"), escaped, text("'")],
        )),
    )
}

/// The value `1 << bit` as a literal.
fn bit_mask(bit: usize) -> Expr {
    number((1_u64 << bit).to_string())
}

/// Whether `bits` has `bit` set; never true past the sixty-fourth.
fn bit_set(bits: &Expr, bit: usize) -> Expr {
    use sqlparser::ast::BinaryOperator;
    if bit >= 64 {
        return operation(number("0"), BinaryOperator::NotEq, number("0"));
    }
    operation(
        operation(bits.clone(), BinaryOperator::BitwiseAnd, bit_mask(bit)),
        BinaryOperator::NotEq,
        number("0"),
    )
}

/// `MAKE_SET(bits, str1, str2, ...)`: the strings whose bit is set, joined
/// by commas. A NULL string is left out, and NULL `bits` is NULL.
fn made_set(function: &Function, bits: &Expr, members: &[&Expr]) -> Expr {
    let bits = Expr::Nested(Box::new(bits.clone()));
    let mut arguments = vec![text(",")];
    for (bit, member) in members.iter().enumerate() {
        arguments.push(searched_case(
            vec![(bit_set(&bits, bit), (*member).clone())],
            None,
        ));
    }
    searched_case(
        vec![(Expr::IsNull(Box::new(bits)), null())],
        Some(call_of(function, "CONCAT_WS", arguments)),
    )
}

/// `EXPORT_SET(bits, on, off[, separator[, count]])`: `on` or `off` for
/// each of the low `count` bits, lowest first, joined by the separator - a
/// comma and sixty-four bits unless given. Any NULL argument is NULL. A
/// count that is not between zero and sixty-four is sixty-four. A count
/// written as a whole number decides how many bits are spelled; any other
/// count is read as an integer row by row, and each bit past the first is
/// spelled only where the count reaches it.
fn exported_set(
    function: &Function,
    bits: &Expr,
    on: &Expr,
    off: &Expr,
    rest: &[&Expr],
) -> Result<Expr, BindError> {
    use sqlparser::ast::BinaryOperator;
    let unsupported = || BindError::UnsupportedExpression(function.to_string());
    let whole = |count: &Expr| match count {
        Expr::Value(value) => match &value.value {
            SqlValue::Number(digits, _) => digits.parse::<usize>().ok(),
            _ => None,
        },
        _ => None,
    };
    let count = match rest.get(1).copied() {
        None => 64,
        Some(Expr::Value(value)) if matches!(value.value, SqlValue::Null) => return Ok(null()),
        Some(count) if whole(count).is_some() => whole(count).unwrap_or(64).min(64),
        Some(Expr::UnaryOp {
            op: sqlparser::ast::UnaryOperator::Minus,
            expr,
        }) if matches!(expr.as_ref(), Expr::Value(value)
            if matches!(&value.value, SqlValue::Number(digits, _) if digits.parse::<u64>().is_ok())) =>
        {
            64
        }
        Some(count) => {
            let Some(separator) = rest.first().copied() else {
                return Err(unsupported());
            };
            return Ok(counted_export(function, bits, on, off, separator, count));
        }
    };
    let nested = |operand: &Expr| Expr::Nested(Box::new(operand.clone()));
    let (bits, on, off) = (nested(bits), nested(on), nested(off));
    let separator = rest
        .first()
        .map_or_else(|| text(","), |separator| nested(separator));
    let missing = [&bits, &on, &off, &separator]
        .into_iter()
        .map(|operand| Expr::IsNull(Box::new(operand.clone())))
        .reduce(|left, right| operation(left, BinaryOperator::Or, right))
        .ok_or_else(unsupported)?;
    let joined = if count == 0 {
        text("")
    } else {
        let mut arguments = vec![separator];
        for bit in 0..count {
            arguments.push(searched_case(
                vec![(bit_set(&bits, bit), on.clone())],
                Some(off.clone()),
            ));
        }
        call_of(function, "CONCAT_WS", arguments)
    };
    Ok(searched_case(vec![(missing, null())], Some(joined)))
}

/// `EXPORT_SET` whose count is an expression. The count is read as an
/// integer the way a cast to SIGNED reads it; NULL is NULL, zero is the
/// empty string, and a count below zero or past sixty-four is sixty-four.
fn counted_export(
    function: &Function,
    bits: &Expr,
    on: &Expr,
    off: &Expr,
    separator: &Expr,
    count: &Expr,
) -> Expr {
    use sqlparser::ast::BinaryOperator;
    let nested = |operand: &Expr| Expr::Nested(Box::new(operand.clone()));
    let (bits, on, off, separator) = (nested(bits), nested(on), nested(off), nested(separator));
    let count = Expr::Nested(Box::new(Expr::Cast {
        kind: sqlparser::ast::CastKind::Cast,
        expr: Box::new(nested(count)),
        data_type: SqlDataType::Signed,
        array: false,
        format: None,
    }));
    let missing = [&bits, &on, &off, &separator, &count]
        .into_iter()
        .map(|operand| Expr::IsNull(Box::new(operand.clone())))
        .reduce(|left, right| operation(left, BinaryOperator::Or, right))
        .unwrap_or_else(null);
    let spelled =
        |bit: usize| searched_case(vec![(bit_set(&bits, bit), on.clone())], Some(off.clone()));
    let mut pieces = vec![spelled(0)];
    for bit in 1..64 {
        let reached = operation(
            operation(count.clone(), BinaryOperator::Gt, number(bit.to_string())),
            BinaryOperator::Or,
            operation(count.clone(), BinaryOperator::Lt, number("0")),
        );
        pieces.push(searched_case(
            vec![(
                reached,
                call_of(function, "CONCAT", vec![separator.clone(), spelled(bit)]),
            )],
            Some(text("")),
        ));
    }
    searched_case(
        vec![
            (missing, null()),
            (operation(count, BinaryOperator::Eq, number("0")), text("")),
        ],
        Some(call_of(function, "CONCAT", pieces)),
    )
}

fn bind_timestamp_add(
    function: &Function,
    arguments: &sqlparser::ast::FunctionArgumentList,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let [
        FunctionArg::Unnamed(FunctionArgExpr::Expr(unit)),
        FunctionArg::Unnamed(FunctionArgExpr::Expr(amount)),
        FunctionArg::Unnamed(FunctionArgExpr::Expr(datetime)),
    ] = arguments.args.as_slice()
    else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    let Expr::Identifier(unit) = unit else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    if unit.value.eq_ignore_ascii_case("MICROSECOND") {
        let datetime = bind_expr_inner(datetime, tables, aggregates, windows, subqueries)?;
        let amount = bind_expr_inner(amount, tables, aggregates, windows, subqueries)?;
        return bind_scalar(
            ScalarFunction::DateInterval {
                unit: IntervalUnit::Second,
                subtract: false,
            },
            vec![datetime, microsecond_amount(amount)?],
        );
    }
    let Some((unit, factor)) = interval_unit_named(&unit.value) else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    let datetime = bind_expr_inner(datetime, tables, aggregates, windows, subqueries)?;
    let amount = whole_amount(
        scaled_amount(
            bind_expr_inner(amount, tables, aggregates, windows, subqueries)?,
            factor,
        )?,
        unit,
    )?;
    bind_scalar(
        ScalarFunction::DateInterval {
            unit,
            subtract: false,
        },
        vec![datetime, amount],
    )
}

fn bind_date_interval(
    function: &Function,
    arguments: &sqlparser::ast::FunctionArgumentList,
    subtract: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    // ADDDATE(date, n) and SUBDATE(date, n) count n in days.
    let days;
    let (date, interval) = match arguments.args.as_slice() {
        [
            FunctionArg::Unnamed(FunctionArgExpr::Expr(date)),
            FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Interval(interval))),
        ] => (date, interval),
        [
            FunctionArg::Unnamed(FunctionArgExpr::Expr(date)),
            FunctionArg::Unnamed(FunctionArgExpr::Expr(amount)),
        ] if function
            .name
            .to_string()
            .to_ascii_uppercase()
            .ends_with("DATE") =>
        {
            days = sqlparser::ast::Interval {
                value: Box::new(amount.clone()),
                leading_field: Some(DateTimeField::Day),
                leading_precision: None,
                last_field: None,
                fractional_seconds_precision: None,
            };
            (date, &days)
        }
        _ => return Err(BindError::UnsupportedExpression(function.to_string())),
    };
    bind_interval_arithmetic(
        date, interval, subtract, tables, aggregates, windows, subqueries,
    )
    .map_err(|_| BindError::UnsupportedExpression(function.to_string()))
}

/// Shared by `DATE_ADD`/`DATE_SUB` and `MySQL`'s inline operator form
/// (`expr +- INTERVAL n unit`): both are the same `DateInterval` scalar.
#[allow(clippy::too_many_arguments)]
pub(super) fn bind_interval_arithmetic(
    date: &Expr,
    interval: &sqlparser::ast::Interval,
    subtract: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    if interval.leading_precision.is_some()
        || interval.last_field.is_some()
        || interval.fractional_seconds_precision.is_some()
    {
        return Err(BindError::UnsupportedExpression(interval.to_string()));
    }
    if matches!(interval.leading_field, Some(DateTimeField::Microsecond)) {
        let amount = bind_expr_inner(&interval.value, tables, aggregates, windows, subqueries)?;
        return bind_scalar(
            ScalarFunction::DateInterval {
                unit: IntervalUnit::Second,
                subtract,
            },
            vec![
                bind_expr_inner(date, tables, aggregates, windows, subqueries)?,
                microsecond_amount(amount)?,
            ],
        );
    }
    let Some((unit, factor)) = interval_unit_of(interval.leading_field.as_ref()) else {
        return Err(BindError::UnsupportedExpression(interval.to_string()));
    };
    let amount = bind_expr_inner(&interval.value, tables, aggregates, windows, subqueries)?;
    bind_scalar(
        ScalarFunction::DateInterval { unit, subtract },
        vec![
            bind_expr_inner(date, tables, aggregates, windows, subqueries)?,
            whole_amount(scaled_amount(amount, factor)?, unit)?,
        ],
    )
}

/// An amount of microseconds as the seconds it is, written with six
/// fractional digits. `MySQL` reads the amount as a whole number first - an
/// exact fraction rounds, text stops at its leading integer - and the
/// integer cast is that reading.
fn microsecond_amount(amount: BoundExpr) -> Result<BoundExpr, BindError> {
    let count = bind_scalar(ScalarFunction::Cast(DataType::Int64), vec![amount])?;
    bind_scalar(
        ScalarFunction::IntervalQuantity(crate::CompoundUnit::Microsecond),
        vec![count],
    )
}

/// A fractional amount of a unit counted in whole numbers. `MySQL` rounds
/// it to the nearest whole number - an exact decimal half away from zero,
/// so `INTERVAL 1.5 DAY` is two days, and a float half to even - and the
/// integer cast rounds each the same way. Seconds keep their fraction.
fn whole_amount(amount: BoundExpr, unit: IntervalUnit) -> Result<BoundExpr, BindError> {
    if unit == IntervalUnit::Second
        || !matches!(
            amount.data_type,
            Some(DataType::Decimal { .. } | DataType::Float32 | DataType::Float64)
        )
    {
        return Ok(amount);
    }
    bind_scalar(ScalarFunction::Cast(DataType::Int64), vec![amount])
}

/// An interval unit as the unit it counts in and how many of those one of it
/// is: a week is seven days and a quarter three months.
fn interval_unit_of(field: Option<&DateTimeField>) -> Option<(IntervalUnit, i64)> {
    match field? {
        DateTimeField::Year => Some((IntervalUnit::Year, 1)),
        DateTimeField::Quarter => Some((IntervalUnit::Month, 3)),
        DateTimeField::Month => Some((IntervalUnit::Month, 1)),
        DateTimeField::Week(None) => Some((IntervalUnit::Day, 7)),
        DateTimeField::Day => Some((IntervalUnit::Day, 1)),
        DateTimeField::Hour => Some((IntervalUnit::Hour, 1)),
        DateTimeField::Minute => Some((IntervalUnit::Minute, 1)),
        DateTimeField::Second => Some((IntervalUnit::Second, 1)),
        _ => None,
    }
}

/// [`interval_unit_of`] for a unit written as a bare word, as `TIMESTAMPADD`
/// and `TIMESTAMPDIFF` take it.
fn interval_unit_named(name: &str) -> Option<(IntervalUnit, i64)> {
    match name.to_ascii_uppercase().as_str() {
        "YEAR" => Some((IntervalUnit::Year, 1)),
        "QUARTER" => Some((IntervalUnit::Month, 3)),
        "MONTH" => Some((IntervalUnit::Month, 1)),
        "WEEK" => Some((IntervalUnit::Day, 7)),
        "DAY" => Some((IntervalUnit::Day, 1)),
        "HOUR" => Some((IntervalUnit::Hour, 1)),
        "MINUTE" => Some((IntervalUnit::Minute, 1)),
        "SECOND" => Some((IntervalUnit::Second, 1)),
        _ => None,
    }
}

/// An interval amount counted in a smaller unit. `MySQL` reads a week or
/// quarter amount as an integer before it counts, so `INTERVAL 1.5 WEEK` is
/// two weeks, not ten and a half days; the integer cast does that reading.
fn scaled_amount(amount: BoundExpr, factor: i64) -> Result<BoundExpr, BindError> {
    if factor == 1 {
        return Ok(amount);
    }
    if let Some(value) = signed_integer_constant(&amount).and_then(|n| n.checked_mul(factor)) {
        return Ok(BoundExpr {
            kind: BoundExprKind::Literal(Value::Int64(value)),
            data_type: Some(DataType::Int64),
            nullable: false,
        });
    }
    let nullable = amount.nullable;
    let amount = bind_scalar(ScalarFunction::Cast(DataType::Int64), vec![amount])?;
    // Counted as a double: a product past the integer range is an amount no
    // date reaches, which the interval answers with NULL, where an integer
    // product would fail the statement. Every amount a date can move by is
    // far inside the range a double counts exactly.
    #[allow(clippy::cast_precision_loss)]
    let factor = Value::float64(factor as f64);
    Ok(BoundExpr {
        kind: BoundExprKind::Binary {
            op: BinaryOp::Multiply,
            left: Box::new(amount),
            right: Box::new(BoundExpr {
                kind: BoundExprKind::Literal(factor),
                data_type: Some(DataType::Float64),
                nullable: false,
            }),
        },
        data_type: Some(DataType::Float64),
        nullable,
    })
}

/// `TIMESTAMPDIFF(unit, from, to)` — the unit is a bare keyword argument.
fn bind_timestamp_diff(
    function: &Function,
    arguments: &sqlparser::ast::FunctionArgumentList,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let [
        FunctionArg::Unnamed(FunctionArgExpr::Expr(unit)),
        FunctionArg::Unnamed(FunctionArgExpr::Expr(from)),
        FunctionArg::Unnamed(FunctionArgExpr::Expr(to)),
    ] = arguments.args.as_slice()
    else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    let Expr::Identifier(unit) = unit else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    if unit.value.eq_ignore_ascii_case("MICROSECOND") {
        return bind_scalar(
            ScalarFunction::TimestampDiffMicros,
            vec![
                bind_expr_inner(from, tables, aggregates, windows, subqueries)?,
                bind_expr_inner(to, tables, aggregates, windows, subqueries)?,
            ],
        );
    }
    let Some((unit, factor)) = interval_unit_named(&unit.value) else {
        return Err(BindError::UnsupportedExpression(function.to_string()));
    };
    let elapsed = bind_scalar(
        ScalarFunction::TimestampDiff { unit },
        vec![
            bind_expr_inner(from, tables, aggregates, windows, subqueries)?,
            bind_expr_inner(to, tables, aggregates, windows, subqueries)?,
        ],
    )?;
    if factor == 1 {
        return Ok(elapsed);
    }
    // Whole weeks are whole days over seven, and whole quarters whole months
    // over three: truncating twice toward zero truncates once.
    let nullable = elapsed.nullable;
    Ok(BoundExpr {
        kind: BoundExprKind::Binary {
            op: BinaryOp::IntegerDivide,
            left: Box::new(elapsed),
            right: Box::new(BoundExpr {
                kind: BoundExprKind::Literal(Value::Int64(factor)),
                data_type: Some(DataType::Int64),
                nullable: false,
            }),
        },
        data_type: Some(DataType::Int64),
        nullable,
    })
}

/// An `IN` list whose items `MySQL` compares in different domains, rewritten
/// as the list's ordinary items OR'd with each exceptional item compared in
/// its own domain - which is what `IN` means, NULL logic included.
///
/// `MySQL` decides the comparison per item when the items disagree, not once
/// for the list, and Pintail binds one comparison type for a whole list:
///
/// - A numeric column against a list holding both numbers and strings: each
///   number compares exactly, each string as a double. So
///   `id IN (1234, '97716021308405775')` matches the three ids a double cannot
///   tell apart, while `id IN ('1234', 97716021308405775)` matches one.
/// - A `TIME` column against a list of two or more items with a `DATETIME` or
///   `TIMESTAMP` among them: that item compares against the column dated
///   today, so `TIMESTAMP'2001-01-01 10:20:32'` does not match `10:20:32`,
///   while the `TIME` and integer items still compare as times.
///
/// Only a plain column is split, so repeating it cannot repeat work.
fn in_list_by_item(
    expr: &Expr,
    list: &[Expr],
    negated: bool,
    tables: &[BoundTable],
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Option<Expr> {
    use sqlparser::ast::{BinaryOperator, UnaryOperator};
    if !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) || list.len() < 2 {
        return None;
    }
    let subject = bind_expr_inner(expr, tables, &mut None, &mut None, subqueries)
        .ok()?
        .data_type?;
    let domain = ItemDomain::for_list(subject, list)?;
    let ordinary = list
        .iter()
        .filter(|item| !domain.claims(item))
        .cloned()
        .collect::<Vec<_>>();
    let mut alternatives = list
        .iter()
        .filter(|item| domain.claims(item))
        .map(|item| domain.compare(expr, item))
        .collect::<Vec<_>>();
    if !ordinary.is_empty() {
        alternatives.insert(
            0,
            Expr::InList {
                expr: Box::new(expr.clone()),
                list: ordinary,
                negated: false,
            },
        );
    }
    let either = crate::join_all(alternatives, &|left, right| Expr::BinaryOp {
        left: Box::new(left),
        op: BinaryOperator::Or,
        right: Box::new(right),
    })?;
    Some(if negated {
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr: Box::new(Expr::Nested(Box::new(either))),
        }
    } else {
        either
    })
}

/// The items of an `IN` list that compare in a domain of their own, and how.
#[derive(Clone, Copy)]
enum ItemDomain {
    /// String items against a numeric column, compared as doubles.
    Double,
    /// `DATETIME` or `TIMESTAMP` items against a `TIME` column. Beside a
    /// number the whole list compares as numbers - the time as HHMMSS, the
    /// datetime as YYYYMMDDHHMMSS - so such an item never matches; without
    /// one, the column is dated today and compared as a datetime.
    Datetime { numeric: bool },
}

impl ItemDomain {
    fn for_list(subject: DataType, list: &[Expr]) -> Option<Self> {
        let numeric = matches!(
            subject,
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
        );
        if numeric
            && list.iter().any(|item| Self::Double.claims(item))
            && list.iter().any(is_number_literal)
        {
            Some(Self::Double)
        } else if matches!(subject, DataType::Time64 { .. })
            && list
                .iter()
                .any(|item| Self::Datetime { numeric: false }.claims(item))
        {
            Some(Self::Datetime {
                numeric: list.iter().any(is_number_literal),
            })
        } else {
            None
        }
    }

    fn claims(self, item: &Expr) -> bool {
        match self {
            Self::Double => matches!(item, Expr::Value(value)
                if matches!(value.value, SqlValue::SingleQuotedString(_) | SqlValue::DoubleQuotedString(_))),
            Self::Datetime { .. } => matches!(item, Expr::TypedString(typed)
                if matches!(typed.data_type, SqlDataType::Timestamp(..) | SqlDataType::Datetime(..))),
        }
    }

    fn compare(self, subject: &Expr, item: &Expr) -> Expr {
        use sqlparser::ast::{BinaryOperator, CastKind, ExactNumberInfo};
        let cast = |operand: &Expr, data_type: SqlDataType| Expr::Cast {
            kind: CastKind::Cast,
            expr: Box::new(operand.clone()),
            data_type,
            array: false,
            format: None,
        };
        let (left, right) = match self {
            Self::Double => (
                cast(subject, SqlDataType::Float(ExactNumberInfo::Precision(53))),
                cast(item, SqlDataType::Float(ExactNumberInfo::Precision(53))),
            ),
            Self::Datetime { numeric: false } => {
                (cast(subject, SqlDataType::Datetime(None)), item.clone())
            }
            Self::Datetime { numeric: true } => {
                let number = |operand: &Expr| Expr::BinaryOp {
                    left: Box::new(operand.clone()),
                    op: BinaryOperator::Plus,
                    right: Box::new(Expr::Value(SqlValue::Number("0".to_owned(), false).into())),
                };
                (number(subject), number(item))
            }
        };
        Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::Eq,
            right: Box::new(right),
        }
    }
}

fn is_number_literal(item: &Expr) -> bool {
    use sqlparser::ast::UnaryOperator;
    match item {
        Expr::Value(value) => matches!(value.value, SqlValue::Number(..)),
        Expr::UnaryOp {
            op: UnaryOperator::Minus | UnaryOperator::Plus,
            expr,
        } => {
            matches!(expr.as_ref(), Expr::Value(value) if matches!(value.value, SqlValue::Number(..)))
        }
        _ => false,
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn bind_in_list(
    expr: &Expr,
    list: &[Expr],
    negated: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    if list.is_empty() {
        return Err(BindError::UnsupportedExpression(expr.to_string()));
    }
    if let Some(split) = in_list_by_item(expr, list, negated, tables, subqueries) {
        return bind_expr_inner(&split, tables, aggregates, windows, subqueries);
    }
    // A row-constructor subject - `(a, b) IN ((1, 2), (3, 4))` - is exactly
    // the OR over items of the AND of pairwise equalities, including under
    // three-valued NULL logic, so it desugars here rather than teaching the
    // executor about tuples. The natural predicate for composite-key tables
    // (found by a customer addressing one).
    if let Expr::Tuple(subject) = expr {
        let joined = |op: BinaryOp| {
            move |left: BoundExpr, right: BoundExpr| BoundExpr {
                nullable: left.nullable || right.nullable,
                data_type: Some(DataType::Boolean),
                kind: BoundExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            }
        };
        let mut alternatives = Vec::with_capacity(list.len());
        for item in list {
            let Expr::Tuple(values) = item else {
                return Err(BindError::UnsupportedExpression(format!(
                    "IN list item {item} must be a row constructor of {} values",
                    subject.len()
                )));
            };
            if values.len() != subject.len() {
                return Err(BindError::UnsupportedExpression(format!(
                    "IN list item {item} must be a row constructor of {} values",
                    subject.len()
                )));
            }
            let mut equalities = Vec::with_capacity(subject.len());
            for (column, value) in subject.iter().zip(values) {
                let left = bind_expr_inner(column, tables, aggregates, windows, subqueries)?;
                let right = bind_expr_inner(value, tables, aggregates, windows, subqueries)?;
                let (left, right) = if left.data_type == Some(DataType::Json) {
                    (left, super::json_truth_operand(right, value))
                } else if right.data_type == Some(DataType::Json) {
                    (super::json_truth_operand(left, column), right)
                } else {
                    (left, right)
                };
                if !comparable(left.data_type, right.data_type) {
                    return Err(BindError::InvalidScalarFunction("IN".to_owned()));
                }
                let equality = equality_expr_converting(left, right, None)?;
                equalities.push(equality);
            }
            alternatives.push(
                crate::join_all(equalities, &joined(BinaryOp::And))
                    .expect("row constructors are non-empty"),
            );
        }
        let bound =
            crate::join_all(alternatives, &joined(BinaryOp::Or)).expect("IN lists are non-empty");
        if negated {
            return Ok(BoundExpr {
                nullable: bound.nullable,
                data_type: Some(DataType::Boolean),
                kind: BoundExprKind::Unary {
                    op: crate::bound::UnaryOp::Not,
                    expr: Box::new(bound),
                },
            });
        }
        return Ok(bound);
    }
    let mut args = Vec::with_capacity(list.len() + 1);
    args.push(bind_expr_inner(
        expr, tables, aggregates, windows, subqueries,
    )?);
    // Against a numeric subject a hex or bit literal is the number its
    // bytes spell, exactly as in `=`.
    let numeric_subject = super::exact_numeric_type(args[0].data_type)
        || matches!(
            args[0].data_type,
            Some(DataType::Float32 | DataType::Float64)
        );
    for value in list {
        let bound = bind_expr_inner(value, tables, aggregates, windows, subqueries)?;
        args.push(
            if numeric_subject && super::unintroduced_bit_literal(value) {
                super::numeric_bit_input(bound, value)?
            } else {
                bound
            },
        );
    }
    // Beside a JSON value, an item written as a truth value is the JSON
    // boolean.
    let args = if args
        .iter()
        .any(|argument| argument.data_type == Some(DataType::Json))
    {
        args.into_iter()
            .zip(std::iter::once(expr).chain(list))
            .map(|(argument, written)| super::json_truth_operand(argument, written))
            .collect()
    } else {
        args
    };
    in_list_of(args, negated, tables)
}

/// `expr`, or `NOT expr`.
fn not_if(expr: BoundExpr, negated: bool) -> BoundExpr {
    if negated {
        BoundExpr {
            nullable: expr.nullable,
            data_type: Some(DataType::Boolean),
            kind: BoundExprKind::Unary {
                op: crate::bound::UnaryOp::Not,
                expr: Box::new(expr),
            },
        }
    } else {
        expr
    }
}

/// `args[0] IN (args[1..])` over bound operands, compared under the one
/// type `MySQL` settles on for the list. A list written out and a list a
/// constant subquery produces - `x IN ((SELECT 1))` - go through the same
/// settling, so a TIME or text `x` meets a number there the way it meets
/// one written in the list.
pub(super) fn in_list_of(
    args: Vec<BoundExpr>,
    negated: bool,
    tables: &[BoundTable],
) -> Result<BoundExpr, BindError> {
    // One item is the equality, as MySQL rewrites it: a JSON constant
    // beside an integer column is stored into the column's type there too.
    if let [subject, item] = args.as_slice()
        && let Some(equal) = super::json_column_comparison(BinaryOp::Equal, subject, item, tables)
    {
        return Ok(not_if(equal, negated));
    }
    let args = super::unify_temporal_list(args);
    let args = super::unify_time_list(args);
    let subject = args[0].clone();
    // One item is the equality; among several, text that cannot start a
    // date is compared as written.
    let single = args.len() == 2;
    let args = args
        .into_iter()
        .enumerate()
        .map(|(index, argument)| {
            if index == 0 {
                Ok(argument)
            } else if single {
                super::canonical_literal_operand(&subject, argument)
            } else {
                super::canonical_list_operand(&subject, argument)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let args = super::choice_among_numbers(args);
    let args = super::numeric_list_as_double(args);
    let args = super::rewrite_json_comparison_list(args);
    if args[1..]
        .iter()
        .any(|value| !comparable(args[0].data_type, value.data_type))
    {
        return Err(BindError::InvalidScalarFunction("IN".to_owned()));
    }
    bind_scalar(ScalarFunction::InList { negated }, args)
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)] // MySQL's BETWEEN rules over JSON, in order
pub(super) fn bind_between(
    expr: &Expr,
    low: &Expr,
    high: &Expr,
    negated: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let subject = bind_expr_inner(expr, tables, aggregates, windows, subqueries)?;
    // Against a numeric subject a hex or bit literal is the number its
    // bytes spell, as in `=` and `IN`; left as bytes, no number lay
    // between two of them.
    let numeric_subject = super::exact_numeric_type(subject.data_type)
        || matches!(
            subject.data_type,
            Some(DataType::Float32 | DataType::Float64)
        );
    let mut bound = |written: &Expr| {
        let bound = bind_expr_inner(written, tables, aggregates, windows, subqueries)?;
        if numeric_subject && super::unintroduced_bit_literal(written) {
            super::numeric_bit_input(bound, written)
        } else {
            Ok(bound)
        }
    };
    let (written_low, written_high) = (low, high);
    let (low, high) = (bound(low)?, bound(high)?);
    // Measured: beside a NULL bound, integers compare as doubles
    // (`9007199254740992 BETWEEN 9007199254740993 AND NULL` is NULL, not 0).
    let (subject, low, high) = if (low.data_type.is_none() || high.data_type.is_none())
        && [&subject, &low, &high].iter().all(|operand| {
            matches!(
                operand.data_type,
                None | Some(
                    DataType::Int8
                        | DataType::UInt8
                        | DataType::Int16
                        | DataType::UInt16
                        | DataType::Int32
                        | DataType::UInt32
                        | DataType::Int64
                        | DataType::UInt64
                )
            )
        })
        && subject.data_type.is_some()
    {
        let double = |operand: BoundExpr| {
            if operand.data_type.is_none() {
                operand
            } else {
                super::cast_to(operand, DataType::Float64)
            }
        };
        (double(subject), double(low), double(high))
    } else {
        (subject, low, high)
    };
    let json = |operand: &BoundExpr| operand.data_type == Some(DataType::Json);
    // Measured against MySQL 8.4: between two equal JSON bounds BETWEEN is
    // `=` with that bound (`2 BETWEEN json '"2"' AND json '"2"'` is 0, as
    // `2 = json '"2"'` is, where unequal bounds compare as doubles). NOT
    // BETWEEN is not rewritten: it compares as unequal bounds do.
    if !negated && json(&low) && written_low == written_high && super::row_independent(&low) {
        let equal = Expr::BinaryOp {
            left: Box::new(expr.clone()),
            op: sqlparser::ast::BinaryOperator::Eq,
            right: Box::new(written_low.clone()),
        };
        let equal = bind_expr_inner(&equal, tables, aggregates, windows, subqueries)?;
        return Ok(not_if(equal, negated));
    }
    // A BIGINT or YEAR column between two JSON constants: MySQL stores both
    // bounds into the column's type when both convert, else compares all
    // three as doubles - one executor function.
    if let Some(between) = super::json_column_between(&subject, &low, &high, tables) {
        return Ok(not_if(between, negated));
    }
    // Otherwise MySQL's BETWEEN never compares by the JSON ladder: with a
    // JSON bound beside numbers or truth values it compares all three as
    // doubles (`1 BETWEEN json true AND json 2` is 1, a JSON value as the
    // double it converts to). Beside anything else - text, a date - the
    // common type it picks is not followed here, so that mix is refused.
    // JSON bounds around JSON keep the ladder.
    // A derived table's BIGINT column not on the list of stored columns
    // (`converting_field`) keeps rc4's path, the JSON order.
    let derived = |operand: &BoundExpr| {
        matches!(&operand.kind, BoundExprKind::Column(column)
            if column.database_id == pintail_catalog::DatabaseId::new(u64::MAX)
                && matches!(column.data_type, DataType::Int64 | DataType::UInt64))
            && !super::converting_field(operand, tables)
    };
    let (subject, low, high) = if (json(&low) || json(&high))
        && !derived(&subject)
        && [&subject, &low, &high]
            .iter()
            .any(|operand| operand.data_type.is_some() && !json(operand))
    {
        let numeric = |operand: &BoundExpr| {
            operand.data_type.is_none()
                || json(operand)
                || super::compares_as_number(operand)
                || operand.data_type == Some(DataType::Boolean)
        };
        if ![&subject, &low, &high]
            .iter()
            .all(|operand| numeric(operand))
        {
            return Err(BindError::InvalidScalarFunction("BETWEEN".to_owned()));
        }
        // Integers too: 9007199254740993 and ...992 are one double, as in
        // MySQL (`9007199254740993 BETWEEN json 1 AND 9007199254740992` is 1).
        let double = |operand: BoundExpr| {
            if matches!(
                operand.data_type,
                None | Some(DataType::Float64 | DataType::Float32)
            ) {
                operand
            } else if json(&operand) {
                super::json_as_number(operand)
            } else {
                super::cast_to(operand, DataType::Float64)
            }
        };
        (double(subject), double(low), double(high))
    } else {
        (subject, low, high)
    };
    let args = super::unify_temporal_list(vec![subject, low, high]);
    let args = super::unify_time_list(args);
    let [subject, low, high]: [BoundExpr; 3] = args
        .try_into()
        .map_err(|_| BindError::InvalidScalarFunction("BETWEEN".to_owned()))?;
    let low = super::year_constant_operand(&subject, low);
    let high = super::year_constant_operand(&subject, high);
    let low = super::canonical_literal_operand(&subject, low)?;
    let high = super::canonical_literal_operand(&subject, high)?;
    let args = super::choice_among_numbers(vec![subject, low, high]);
    let args = super::json_between_operands(args);
    let args = super::numeric_list_as_double(args);
    let args = super::rewrite_json_comparison_list(args);
    if !comparable(args[0].data_type, args[1].data_type)
        || !comparable(args[0].data_type, args[2].data_type)
    {
        return Err(BindError::InvalidScalarFunction("BETWEEN".to_owned()));
    }
    // A DECIMAL travels as text, and the row-level BETWEEN compared that text
    // with its bounds: -12.50 sorted below -0.01. Written as the two exact
    // comparisons MySQL defines BETWEEN to be, every path - vectorized
    // masks, pruning, the row loop - compares by value.
    if super::is_exact_decimal_comparison(BinaryOp::GreaterOrEqual, &args[0], &args[1])
        && super::is_exact_decimal_comparison(BinaryOp::LessOrEqual, &args[0], &args[2])
    {
        let [value, low, high]: [BoundExpr; 3] = args
            .try_into()
            .map_err(|_| BindError::InvalidScalarFunction("BETWEEN".to_owned()))?;
        let lower =
            super::bind_exact_decimal_comparison(BinaryOp::GreaterOrEqual, value.clone(), low);
        let upper = super::bind_exact_decimal_comparison(BinaryOp::LessOrEqual, value, high);
        let range = BoundExpr {
            nullable: lower.nullable || upper.nullable,
            data_type: Some(DataType::Boolean),
            kind: BoundExprKind::Binary {
                op: BinaryOp::And,
                left: Box::new(lower),
                right: Box::new(upper),
            },
        };
        return Ok(if negated {
            BoundExpr {
                nullable: range.nullable,
                data_type: Some(DataType::Boolean),
                kind: BoundExprKind::Unary {
                    op: crate::bound::UnaryOp::Not,
                    expr: Box::new(range),
                },
            }
        } else {
            range
        });
    }
    bind_scalar(ScalarFunction::Between { negated }, args)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn bind_like(
    expr: &Expr,
    pattern: &Expr,
    negated: bool,
    escape: Option<&sqlparser::ast::ValueWithSpan>,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let escape = match escape {
        // Without backslash escapes, a backslash is an ordinary pattern
        // character. An explicit ESCAPE clause still takes precedence.
        None => (!crate::session_parse_mode().no_backslash_escapes).then_some('\\'),
        Some(escape) => Some(
            match &escape.value {
                SqlValue::SingleQuotedString(value) => {
                    let mut chars = value.chars();
                    let character = chars.next();
                    if chars.next().is_none() {
                        character
                    } else {
                        None
                    }
                }
                _ => None,
            }
            .ok_or_else(|| BindError::InvalidScalarFunction("LIKE ESCAPE".to_owned()))?,
        ),
    };
    let args = vec![
        bind_expr_inner(expr, tables, aggregates, windows, subqueries)?,
        bind_expr_inner(pattern, tables, aggregates, windows, subqueries)?,
    ];
    bind_scalar(ScalarFunction::Like { negated, escape }, args)
}

pub(super) fn bind_case(
    operand: Option<&Expr>,
    conditions: &[sqlparser::ast::CaseWhen],
    else_result: Option<&Expr>,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    if conditions.is_empty() {
        return Err(BindError::InvalidScalarFunction("CASE".to_owned()));
    }
    let _branches = crate::depth::Descent::enter_case(conditions.len())
        .ok_or(BindError::TooManyBranches(crate::depth::MAX_BRANCHES))?;
    let operand = operand
        .map(|expression| bind_expr_inner(expression, tables, aggregates, windows, subqueries))
        .transpose()?;
    let mut result = else_result.map_or_else(
        || {
            Ok(BoundExpr {
                kind: BoundExprKind::Literal(Value::Null),
                data_type: None,
                nullable: true,
            })
        },
        |expression| bind_expr_inner(expression, tables, aggregates, windows, subqueries),
    )?;
    for clause in conditions.iter().rev() {
        let condition =
            bind_expr_inner(&clause.condition, tables, aggregates, windows, subqueries)?;
        let condition = if let Some(operand) = &operand {
            // `CASE x WHEN ...` is not `WHERE x = ...`. A plain equality
            // against a constant converts that constant to the column's own
            // exact type while preparing, so `WHERE id = '97716021308405770'`
            // answers for one row; a simple CASE gets no such conversion and
            // compares an integer against a string as a double, which above
            // 2^53 makes neighbouring ids equal - MySQL answers the FIRST
            // branch for all three of them. Both are MySQL's, measured.
            let (operand, condition) = super::number_and_text_as_double(operand.clone(), condition);
            let (operand, condition) = super::json_case_operands(operand, condition);
            equality_expr(operand, condition)?
        } else {
            if !is_truth_value(condition.data_type) {
                return Err(BindError::ExpectedPredicate {
                    actual: condition.data_type,
                });
            }
            super::time_as_number(condition)
        };
        let value = bind_expr_inner(&clause.result, tables, aggregates, windows, subqueries)?;
        result = bind_scalar(ScalarFunction::If, vec![condition, value, result])?;
    }
    Ok(result)
}

/// Whether `value` is typed as a number.
fn is_number(value: &BoundExpr) -> bool {
    matches!(
        value.data_type,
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
                | DataType::Float32
                | DataType::Float64
                | DataType::Decimal { .. }
        )
    )
}

/// Replaces each BIT branch of an IF's arguments by the bytes it holds.
fn bit_branches_as_bytes(args: &mut [BoundExpr]) {
    for value in args.iter_mut().skip(1) {
        if let Some(width) = value.bit_width() {
            *value = crate::text_charset::wrap(
                value.clone(),
                ScalarFunction::BitBytes(width.div_ceil(8)),
                DataType::Binary,
            );
        }
    }
}

/// The values one of which a function hands on, as it reads them where a
/// BIT is among them. Beside a string, a date or a time the result is a
/// string, and the BIT's part of it is the bytes it holds, not the digits
/// of its number. Beside numbers it is the number.
fn bits_beside_text(function: ScalarFunction, mut args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    let first = usize::from(function == ScalarFunction::If);
    let extreme = matches!(
        function,
        ScalarFunction::Greatest { .. } | ScalarFunction::Least { .. }
    );
    let typed = || {
        args.iter()
            .skip(first)
            .filter(|value| value.data_type.is_some())
    };
    let bits = |value: &BoundExpr| value.bit_width().is_some();
    if !typed().any(bits) || typed().all(|value| bits(value) || is_number(value)) {
        return args;
    }
    // GREATEST beside a date looks for the latest date.
    if matches!(function, ScalarFunction::Greatest { .. })
        && typed().any(|value| {
            matches!(
                value.data_type,
                Some(DataType::Date32 | DataType::DateTime64 { .. })
            )
        })
    {
        return args;
    }
    for value in args.iter_mut().skip(first) {
        if let Some(width) = value.bit_width() {
            *value = crate::text_charset::wrap(
                value.clone(),
                ScalarFunction::BitBytes(width.div_ceil(8)),
                DataType::Binary,
            );
            continue;
        }
        if super::temporal(value) || extreme && is_number(value) {
            *value = super::cast_to(value.clone(), DataType::Utf8);
        }
        // An extreme is found among bytes then.
        if extreme && value.data_type == Some(DataType::Utf8) {
            *value = super::cast_to(value.clone(), DataType::Binary);
        }
    }
    args
}

/// A select item that chooses between a BIT value and a number, as it is
/// printed. The choice is a number to everything that computes with it,
/// but printed, its BIT branch is the bytes the value holds and not the
/// digits of the number - except beside an unsigned integer or a double,
/// where it stays the number.
pub(super) fn bit_choice_as_printed(expr: BoundExpr) -> BoundExpr {
    let BoundExprKind::Scalar {
        function: ScalarFunction::If,
        args,
    } = &expr.kind
    else {
        return expr;
    };
    let bits = |value: &BoundExpr| value.bit_width().is_some();
    let typed = |value: &&BoundExpr| value.data_type.is_some();
    let unsigned = |value: &BoundExpr| {
        matches!(
            value.data_type,
            Some(
                DataType::UInt8
                    | DataType::UInt16
                    | DataType::UInt32
                    | DataType::UInt64
                    | DataType::Year
            )
        )
    };
    let double = matches!(expr.data_type, Some(DataType::Float32 | DataType::Float64));
    if double
        || !(args.iter().skip(1).filter(typed).any(bits)
            && args
                .iter()
                .skip(1)
                .filter(typed)
                .any(|value| !bits(value) && !unsigned(value)))
    {
        return expr;
    }
    let mut args = args.clone();
    bit_branches_as_bytes(&mut args);
    bind_scalar(ScalarFunction::If, args).unwrap_or(expr)
}

pub(super) fn bind_cast(
    expr: &Expr,
    data_type: &SqlDataType,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let target = cast_data_type(data_type)
        .ok_or_else(|| BindError::InvalidScalarFunction(format!("CAST AS {data_type}")))?;

    // MySQL's prefix BINARY operator binds tightest, but sqlparser parses
    // its operand at minimal precedence - `BINARY 'A' = BINARY 'a'` arrives
    // as CAST(('A' = BINARY 'a') AS BINARY), which both answered the wrong
    // comparison and handed the result back as a blob (conformance suite:
    // the 'two bugs at once' case). Reassociate exactly as the JSON arrow
    // operators do: the cast takes the comparison's left operand, and the
    // comparison applies to the cast. The rare explicit
    // CAST(a = b AS BINARY) spelling shares this AST and is reassociated
    // too - MySQL types that as the bytes of '1'/'0', a corner the profile
    // does not preserve.
    if target == DataType::Binary
        && let Expr::BinaryOp {
            left,
            op,
            right: operand,
        } = expr
        && !matches!(
            op,
            sqlparser::ast::BinaryOperator::Arrow | sqlparser::ast::BinaryOperator::LongArrow
        )
    {
        let recast = Expr::Cast {
            kind: sqlparser::ast::CastKind::Cast,
            expr: left.clone(),
            data_type: data_type.clone(),
            array: false,
            format: None,
        };
        return super::bind_binary(
            &recast, op, operand, tables, aggregates, windows, subqueries,
        );
    }
    // The same parser bug swallows LIKE and BETWEEN: BINARY x LIKE p parses
    // as CAST(x LIKE p), where MySQL binds BINARY to the operand and the
    // match runs byte-wise (measured: BINARY 'a' LIKE 'A' is 0).
    if target == DataType::Binary
        && let Expr::Like {
            negated,
            expr: operand,
            pattern,
            escape_char,
            any: false,
        } = expr
    {
        let recast = Expr::Cast {
            kind: sqlparser::ast::CastKind::Cast,
            expr: operand.clone(),
            data_type: data_type.clone(),
            array: false,
            format: None,
        };
        return bind_like(
            &recast,
            pattern,
            *negated,
            escape_char.as_ref(),
            tables,
            aggregates,
            windows,
            subqueries,
        );
    }
    if target == DataType::Binary
        && let Expr::Between {
            expr: operand,
            negated,
            low,
            high,
        } = expr
    {
        let recast = Expr::Cast {
            kind: sqlparser::ast::CastKind::Cast,
            expr: operand.clone(),
            data_type: data_type.clone(),
            array: false,
            format: None,
        };
        return bind_between(
            &recast, low, high, *negated, tables, aggregates, windows, subqueries,
        );
    }
    let mut operand = bind_expr_inner(expr, tables, aggregates, windows, subqueries)?;
    // A hex or bit literal cast to a number is read as the unsigned integer
    // its bytes spell: CAST(0xb3 AS SIGNED) is 179, where the bytes of a
    // binary STRING cast the same way read as text and give 0.
    if matches!(
        target,
        DataType::Int64
            | DataType::UInt64
            | DataType::Float32
            | DataType::Float64
            | DataType::Decimal { .. }
    ) && super::unintroduced_bit_literal(expr)
    {
        operand = super::numeric_bit_input(operand, expr)?;
    }
    // A DECIMAL or DOUBLE cast asks for the number; an integer cast reads
    // the text.
    let operand = cast_operand_as_number(operand, target);
    bind_scalar(
        ScalarFunction::DeclaredCast {
            target,
            characters: declared_characters(data_type),
        },
        vec![operand],
    )
}

pub(super) fn bind_convert(
    conversion: &Expr,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let Expr::Convert {
        is_try,
        expr,
        data_type,
        charset,
        target_before_value,
        styles,
    } = conversion
    else {
        unreachable!("bind_convert is called only for CONVERT expressions");
    };
    if *is_try || *target_before_value || !styles.is_empty() {
        return Err(BindError::UnsupportedExpression(conversion.to_string()));
    }
    if let (None, Some(charset)) = (data_type, charset)
        && let Some(encoding) = pintail_types::CharacterSet::from_name(&charset.to_string())
    {
        let argument = bind_expr_inner(expr, tables, aggregates, windows, subqueries)?;
        return if argument.data_type == Some(DataType::Binary) {
            // Only UTF-8 has byte sequences that are not characters; a
            // single-byte character set reads every byte as one.
            let utf8 = matches!(
                encoding,
                pintail_types::CharacterSet::Utf8Mb4 | pintail_types::CharacterSet::Utf8Mb3
            );
            let argument = if crate::session_parse_mode().strict {
                argument
            } else if utf8 {
                crate::text_charset::wrap(argument, ScalarFunction::Utf8Prefix, DataType::Binary)
            } else if matches!(
                encoding,
                pintail_types::CharacterSet::Utf16
                    | pintail_types::CharacterSet::Utf16Le
                    | pintail_types::CharacterSet::Utf32
            ) {
                // A conversion that is not strict keeps the characters
                // before the first unit that is not one, where a strict
                // one is NULL.
                crate::text_charset::wrap(
                    argument,
                    ScalarFunction::WidePrefix(encoding),
                    DataType::Binary,
                )
            } else {
                argument
            };
            let mut decoded = crate::text_charset::wrap(
                argument,
                ScalarFunction::DecodeText(encoding),
                DataType::Utf8,
            );
            decoded.nullable = true;
            Ok(decoded)
        } else {
            let cast = crate::text_charset::wrap(
                argument,
                ScalarFunction::Cast(DataType::Utf8),
                DataType::Utf8,
            );
            // Always retain an explicit conversion, including conversion back
            // to UTF-8 from a differently encoded expression.
            Ok(crate::text_charset::wrap(
                cast,
                ScalarFunction::TextCharset(
                    encoding,
                    crate::bound::NamedCollation::from_name(encoding.default_collation())
                        .expect("supported encoding collation"),
                ),
                DataType::Utf8,
            ))
        };
    }
    let target = match (data_type, charset) {
        (Some(data_type), _) => cast_data_type(data_type)
            .ok_or_else(|| BindError::InvalidScalarFunction(format!("CONVERT TO {data_type}")))?,
        (None, Some(charset)) => match charset.to_string().to_ascii_lowercase().as_str() {
            "binary" => DataType::Binary,
            // These names all denote Pintail's UTF-8 carrier. Other MySQL
            // character sets require byte-level transcoding and must not be
            // silently relabeled as UTF-8.
            "utf8" | "utf8mb3" | "utf8mb4" => DataType::Utf8,
            unsupported => {
                return Err(BindError::InvalidScalarFunction(format!(
                    "CONVERT USING unsupported character set {unsupported}"
                )));
            }
        },
        (None, None) => {
            return Err(BindError::InvalidScalarFunction(
                "CONVERT requires a target type or character set".to_owned(),
            ));
        }
    };
    let operand = bind_expr_inner(expr, tables, aggregates, windows, subqueries)?;
    bind_scalar(
        ScalarFunction::DeclaredCast {
            target,
            characters: data_type.as_ref().and_then(declared_characters),
        },
        vec![cast_operand_as_number(operand, target)],
    )
}

/// The operand of a cast to DOUBLE or DECIMAL, which asks for the number:
/// the chosen branch's own number through an IF, CASE or NULLIF, and an
/// ENUM or SET column's position or member mask - not the digits of its
/// label - when the target is DECIMAL, as it already is for DOUBLE.
fn cast_operand_as_number(operand: BoundExpr, target: DataType) -> BoundExpr {
    if !matches!(
        target,
        DataType::Float32 | DataType::Float64 | DataType::Decimal { .. }
    ) {
        return operand;
    }
    let operand = super::choice_as_number(operand);
    if matches!(target, DataType::Decimal { .. }) && super::is_declared_column(&operand) {
        super::declared_as_number(&operand)
    } else {
        operand
    }
}

fn declared_characters(data_type: &SqlDataType) -> Option<u32> {
    match data_type {
        SqlDataType::Char(Some(sqlparser::ast::CharacterLength::IntegerLength {
            length, ..
        }))
        | SqlDataType::Character(Some(sqlparser::ast::CharacterLength::IntegerLength {
            length,
            ..
        }))
        // BINARY(n) is a byte count, and the cast pads to it.
        | SqlDataType::Binary(Some(length)) => u32::try_from(*length).ok(),
        SqlDataType::Custom(name, arguments)
            if name.to_string().eq_ignore_ascii_case("nchar") && arguments.len() == 1 => {
                arguments[0].parse().ok()
            }
        _ => None,
    }
}

pub(super) fn cast_data_type(data_type: &SqlDataType) -> Option<DataType> {
    // CAST AS DECIMAL is exact: the executor coerces onto scaled i128
    // units with MySQL's half-away-from-zero rounding.
    if let SqlDataType::Decimal(info) | SqlDataType::Numeric(info) | SqlDataType::Dec(info) =
        data_type
    {
        let (precision, scale) = match info {
            sqlparser::ast::ExactNumberInfo::None => (10, 0),
            sqlparser::ast::ExactNumberInfo::Precision(precision) => (*precision, 0),
            sqlparser::ast::ExactNumberInfo::PrecisionAndScale(precision, scale) => {
                (*precision, *scale)
            }
        };
        let precision = u8::try_from(precision)
            .ok()?
            .clamp(1, MAX_DECIMAL_PRECISION);
        let scale = u8::try_from(scale).ok()?.min(30).min(precision);
        return Some(DataType::Decimal { precision, scale });
    }
    // Temporal and JSON targets, checked before the substring heuristic
    // below: `DATETIME` contains neither `CHAR` nor `INT`, so it used to fall
    // through to `None` and reject. Fractional-second precision rides along
    // where MySQL allows it.
    match data_type {
        SqlDataType::Real => {
            return Some(if crate::session_parse_mode().real_as_float {
                DataType::Float32
            } else {
                DataType::Float64
            });
        }
        SqlDataType::Float(info) => {
            use sqlparser::ast::ExactNumberInfo;
            return match info {
                ExactNumberInfo::None | ExactNumberInfo::Precision(0..=24) => {
                    Some(DataType::Float32)
                }
                ExactNumberInfo::Precision(25..=53) => Some(DataType::Float64),
                _ => None,
            };
        }
        SqlDataType::Date => return Some(DataType::Date32),
        SqlDataType::Datetime(fsp) | SqlDataType::Timestamp(fsp, _) => {
            let fsp = fsp
                .and_then(|digits| u8::try_from(digits).ok())
                .unwrap_or(0);
            return Some(DataType::DateTime64 { fsp: fsp.min(6) });
        }
        SqlDataType::Time(fsp, sqlparser::ast::TimezoneInfo::None) => {
            let fsp = fsp
                .and_then(|digits| u8::try_from(digits).ok())
                .unwrap_or(0);
            return Some(DataType::Time64 { fsp: fsp.min(6) });
        }
        SqlDataType::JSON => return Some(DataType::Json),
        _ => {}
    }
    let name = data_type.to_string().to_ascii_uppercase();
    if name == "YEAR" {
        Some(DataType::Year)
    } else if name.contains("BINARY") || name.contains("BLOB") {
        Some(DataType::Binary)
    } else if name.contains("CHAR") || name.contains("TEXT") {
        Some(DataType::Utf8)
    } else if name.contains("UNSIGNED") {
        Some(DataType::UInt64)
    } else if name.contains("DOUBLE")
        || name.contains("FLOAT")
        || name.contains("REAL")
        || name.contains("DECIMAL")
    {
        Some(DataType::Float64)
    } else if name.contains("INT") || name == "SIGNED" {
        Some(DataType::Int64)
    } else if name.contains("BOOL") {
        Some(DataType::Boolean)
    } else {
        None
    }
}

/// A DATE, DATETIME or TIME handed to a numeric function is the number its
/// digits spell - 20010203040506 for a DATETIME, 40506 for a TIME - and
/// never the leading digits of its text. `MySQL` computes with it as a
/// DOUBLE there; ABS alone keeps the fraction digits it shows.
fn temporal_function_number(expr: BoundExpr, function: ScalarFunction) -> BoundExpr {
    if !matches!(
        expr.data_type,
        Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })
    ) {
        return expr;
    }
    let number = super::temporal_as_number(expr);
    if matches!(function, ScalarFunction::Abs { .. }) {
        return number;
    }
    BoundExpr {
        nullable: number.nullable,
        data_type: Some(DataType::Float64),
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Cast(DataType::Float64),
            args: vec![number],
        },
    }
}

/// Marks the arguments `function` reads as integers that are computed
/// doubles. `MySQL` reads a stored or literal double past the BIGINT range
/// as the end of the range, and refuses one that arithmetic produced:
/// `MAKETIME(1e30, 0, 0)` clamps and `MAKETIME(-1e30, 0, 0)`, a negation,
/// is out of range.
fn integer_reads(function: ScalarFunction, args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    let reads_integer = |index: usize| match function {
        ScalarFunction::MakeTime => index < 2,
        ScalarFunction::MakeDate
        | ScalarFunction::Cast(DataType::Int64 | DataType::UInt64)
        | ScalarFunction::DeclaredCast {
            target: DataType::Int64 | DataType::UInt64,
            ..
        } => true,
        ScalarFunction::Repeat
        | ScalarFunction::Lpad
        | ScalarFunction::Rpad
        | ScalarFunction::Left
        | ScalarFunction::Right => index == 1,
        ScalarFunction::Space | ScalarFunction::Elt => index == 0,
        ScalarFunction::Substring | ScalarFunction::Insert => matches!(index, 1 | 2),
        ScalarFunction::DateInterval { unit, .. } => {
            index == 1 && unit != crate::bound::IntervalUnit::Second
        }
        _ => false,
    };
    args.into_iter()
        .enumerate()
        .map(|(index, argument)| {
            // A week or quarter count the binder scaled is its own
            // product, over an integer already read.
            let scaled = matches!(
                &argument.kind,
                BoundExprKind::Binary { left, .. } if matches!(
                    left.kind,
                    BoundExprKind::Scalar {
                        function: ScalarFunction::Cast(DataType::Int64),
                        ..
                    }
                )
            );
            let computed = argument.data_type == Some(DataType::Float64)
                && !scaled
                && matches!(
                    &argument.kind,
                    BoundExprKind::Unary {
                        op: crate::bound::UnaryOp::Minus,
                        ..
                    } | BoundExprKind::Binary {
                        op: BinaryOp::Add
                            | BinaryOp::Subtract
                            | BinaryOp::Multiply
                            | BinaryOp::Divide,
                        ..
                    }
                );
            if computed && reads_integer(index) {
                BoundExpr {
                    nullable: argument.nullable,
                    data_type: argument.data_type,
                    kind: BoundExprKind::Unary {
                        op: crate::bound::UnaryOp::IntegerRead,
                        expr: Box::new(argument),
                    },
                }
            } else {
                argument
            }
        })
        .collect()
}

pub(super) fn bind_scalar(
    function: ScalarFunction,
    args: Vec<BoundExpr>,
) -> Result<BoundExpr, BindError> {
    let mut bound = typed_scalar(function, args)?;
    // A value alone can make it NULL, whatever its arguments are.
    if let BoundExprKind::Scalar { function, args } = &bound.kind
        && function.answers_null(args)
    {
        bound.nullable = true;
    }
    Ok(bound)
}

#[allow(clippy::too_many_lines)] // a flat type-dispatch table reads best unsplit
fn typed_scalar(function: ScalarFunction, args: Vec<BoundExpr>) -> Result<BoundExpr, BindError> {
    let args = if matches!(
        function,
        ScalarFunction::Abs { .. }
            | ScalarFunction::Ceil { .. }
            | ScalarFunction::Floor { .. }
            | ScalarFunction::Round { .. }
            | ScalarFunction::Truncate { .. }
            | ScalarFunction::Sign
            | ScalarFunction::Sqrt
            | ScalarFunction::Exp
            | ScalarFunction::Ln
            | ScalarFunction::Log2
            | ScalarFunction::Log10
            | ScalarFunction::LogBase
            | ScalarFunction::Power
            | ScalarFunction::Sin
            | ScalarFunction::Cos
            | ScalarFunction::Tan
            | ScalarFunction::Cot
            | ScalarFunction::Asin
            | ScalarFunction::Acos
            | ScalarFunction::Atan
            | ScalarFunction::Atan2
            | ScalarFunction::Degrees
            | ScalarFunction::Radians
    ) {
        args.into_iter()
            .map(super::temporal_extremum_as_number)
            .map(|arg| temporal_function_number(arg, function))
            .map(super::choice_as_number)
            .map(super::json_as_number)
            .collect()
    } else if matches!(
        function,
        ScalarFunction::DatePart(DatePart::Hour | DatePart::Minute | DatePart::Second)
            | ScalarFunction::TimeToSec
    ) && matches!(
        args.first().and_then(|argument| argument.data_type),
        Some(DataType::Decimal { scale, .. }) if scale > 0
    ) {
        // A fractional number is read as a TIME here, so its fraction
        // rounds within the time of day: the last instant of a day is hour
        // 24, not hour 0 of the next.
        let mut args = args;
        let number = args.remove(0);
        args.insert(0, super::cast_to(number, DataType::Time64 { fsp: 6 }));
        args
    } else if function == ScalarFunction::If {
        // The condition is a truth value, which is a number.
        let mut args = args;
        if let Some(condition) = args.first_mut() {
            *condition = super::json_as_number(super::time_as_number(super::choice_as_number(
                condition.clone(),
            )));
        }
        args
    } else {
        args
    };
    // Beside a number an IF's BIT is the integer it holds - what arithmetic,
    // a cast and an aggregate over the choice read. (A select item prints
    // such a choice; see `bit_choice_as_printed`.)
    let args = if matches!(
        function,
        ScalarFunction::If
            | ScalarFunction::Coalesce
            | ScalarFunction::Greatest { .. }
            | ScalarFunction::Least { .. }
    ) {
        bits_beside_text(function, args)
    } else {
        args
    };
    let args = integer_reads(function, args);
    let mut args = float_string_arguments(function, args);
    // A position or a count is an integer, and an exact decimal becomes one
    // by rounding. Its carrier is text, which the evaluator reads the way
    // it reads a string argument - by its leading digits - so the rounding
    // is spelled here, where the type is still known.
    let counts: &[usize] = match function {
        ScalarFunction::Substring | ScalarFunction::Insert => &[1, 2],
        ScalarFunction::Left | ScalarFunction::Right => &[1],
        _ => &[],
    };
    for &index in counts {
        if let Some(argument) = args.get_mut(index)
            && matches!(argument.data_type, Some(DataType::Decimal { .. }))
        {
            *argument = bind_scalar(
                ScalarFunction::Round { decimal: false },
                vec![argument.clone()],
            )?;
        }
    }
    // The digit count of ROUND, TRUNCATE and FORMAT is an integer too, and
    // a constant one decides the result's scale, so it becomes the integer
    // here: ROUND(x, 1.5) rounds to two places and is typed with two.
    if matches!(
        function,
        ScalarFunction::Round { .. } | ScalarFunction::Truncate { .. } | ScalarFunction::Format
    ) && let Some(digits) = args.get_mut(1)
    {
        if let Some(count) = constant_as_count(digits) {
            *digits = BoundExpr {
                kind: BoundExprKind::Literal(Value::Int64(count)),
                data_type: Some(DataType::Int64),
                nullable: false,
            };
        } else if matches!(digits.data_type, Some(DataType::Decimal { .. })) {
            *digits = bind_scalar(
                ScalarFunction::Round { decimal: false },
                vec![digits.clone()],
            )?;
        }
    }
    let subject = match function {
        ScalarFunction::Locate => Some(1),
        ScalarFunction::Instr | ScalarFunction::Field => Some(0),
        _ => None,
    };
    if let Some(index) = subject {
        ensure_supported_text_collation(&[&args[index]])?;
        let collation = if args[index].data_type == Some(DataType::Binary) {
            crate::bound::NamedCollation::Bin
        } else {
            crate::bound::NamedCollation::from_name(
                args[index]
                    .text_collation()
                    .unwrap_or(crate::session_default_collation()),
            )
            .ok_or_else(|| BindError::UnsupportedExpression("string search collation".to_owned()))?
        };
        // Capture the subject's comparison profile, including the session
        // default, before another operand or later session can affect it.
        let argument = args[index].clone();
        args[index] = BoundExpr {
            data_type: argument.data_type,
            nullable: argument.nullable,
            kind: BoundExprKind::Scalar {
                function: ScalarFunction::Collate { collation },
                args: vec![argument],
            },
        };
    }
    if matches!(function, ScalarFunction::Concat | ScalarFunction::ConcatWs) {
        for argument in &mut args {
            if let Some(bits) = argument.bit_width() {
                *argument = crate::text_charset::wrap(
                    argument.clone(),
                    ScalarFunction::BitBytes(bits.div_ceil(8)),
                    DataType::Binary,
                );
            }
        }
    }
    let args = if matches!(function, ScalarFunction::Concat | ScalarFunction::ConcatWs) {
        crate::text_charset::concat_arguments(args)
    } else {
        args
    };
    let args = if matches!(
        function,
        ScalarFunction::Greatest { .. } | ScalarFunction::Least { .. }
    ) {
        extremum_operands(args, matches!(function, ScalarFunction::Greatest { .. }))
    } else {
        args
    };
    // Exact-decimal math flags resolve here, once the operand types are
    // known, so every construction site stays oblivious.
    let arg0_decimal = matches!(
        args.first().and_then(|argument| argument.data_type),
        Some(DataType::Decimal { .. })
    );
    let function = match function {
        ScalarFunction::Ceil { .. } => ScalarFunction::Ceil {
            decimal: arg0_decimal,
        },
        ScalarFunction::Floor { .. } => ScalarFunction::Floor {
            decimal: arg0_decimal,
        },
        ScalarFunction::Round { .. } => ScalarFunction::Round {
            decimal: arg0_decimal,
        },
        ScalarFunction::Truncate { .. } => ScalarFunction::Truncate {
            decimal: arg0_decimal,
        },
        ScalarFunction::Greatest { .. } => ScalarFunction::Greatest {
            decimal: matches!(extremum_result_type(&args)?, Some(DataType::Decimal { .. })),
        },
        ScalarFunction::Least { .. } => ScalarFunction::Least {
            decimal: matches!(extremum_result_type(&args)?, Some(DataType::Decimal { .. })),
        },
        other => other,
    };
    if matches!(
        function,
        ScalarFunction::Like { .. }
            | ScalarFunction::InList { .. }
            | ScalarFunction::Between { .. }
            | ScalarFunction::NullIf
            | ScalarFunction::Greatest { .. }
            | ScalarFunction::Least { .. }
            | ScalarFunction::FindInSet
            | ScalarFunction::RegexpLike { .. }
            | ScalarFunction::RegexpSubstr
            | ScalarFunction::RegexpInstr
            | ScalarFunction::RegexpReplace
    ) {
        ensure_supported_text_collation(&args.iter().collect::<Vec<_>>())?;
    }
    // A binary operand is not a reason to refuse a regular expression:
    // MySQL matches one, and `SET NAMES binary` makes every unprefixed
    // literal binary, so refusing here refused ordinary statements -
    // `SELECT 'a' RLIKE 'a'` among them, which MySQL answers 1. Bytes that
    // are not valid UTF-8 cannot be matched by this engine and are refused
    // where they are read, at evaluation, rather than by turning away every
    // operand that merely has a binary type.
    let (data_type, nullable) = match function {
        // A spatial answer is NULL for a NULL argument, and otherwise only
        // where the function says so (an index past the end, say).
        ScalarFunction::Spatial(spatial) => (Some(spatial.result_type()), true),

        // A session-zone reading keeps its column's type and nullability.
        ScalarFunction::SessionTimestamp | ScalarFunction::NormalizeTimestampOffset => (
            args.first().and_then(|argument| argument.data_type),
            args.first().is_some_and(|argument| argument.nullable),
        ),
        // LOWER/UPPER over a binary argument return it unchanged, so the
        // result stays binary — declaring Utf8 here made the output column
        // reject the value it was handed.
        ScalarFunction::Lower | ScalarFunction::Upper
            if matches!(
                args.first().and_then(|argument| argument.data_type),
                Some(DataType::Binary)
            ) =>
        {
            (
                Some(DataType::Binary),
                args.iter().any(|argument| argument.nullable),
            )
        }
        // Over a binary string these work in bytes and return bytes; declared
        // as text, the output column refused a value that is not UTF-8.
        ScalarFunction::Substring | ScalarFunction::Trim | ScalarFunction::Left | ScalarFunction::Right
            if args.first().and_then(|argument| argument.data_type) == Some(DataType::Binary) =>
        {
            (
                Some(DataType::Binary),
                args.iter().any(|argument| argument.nullable),
            )
        }
        ScalarFunction::Lpad | ScalarFunction::Rpad
            if args[0].data_type == Some(DataType::Binary) =>
        {
            (
                Some(DataType::Binary),
                args.iter().any(|argument| argument.nullable),
            )
        }
        ScalarFunction::Replace
            if args[0].data_type == Some(DataType::Binary) =>
        {
            (Some(DataType::Binary), args.iter().any(|argument| argument.nullable))
        }
        ScalarFunction::Insert
            if args[0].data_type == Some(DataType::Binary) =>
        {
            (Some(DataType::Binary), args.iter().any(|argument| argument.nullable))
        }
        ScalarFunction::Concat
            if args.iter().any(|argument| argument.data_type == Some(DataType::Binary)) =>
        {
            (Some(DataType::Binary), args.iter().any(|argument| argument.nullable))
        }
        ScalarFunction::ConcatWs
            if args
                .iter()
                .any(|argument| argument.data_type == Some(DataType::Binary)) =>
        {
            (Some(DataType::Binary), args[0].nullable)
        }
        ScalarFunction::Concat
        | ScalarFunction::Substring
        | ScalarFunction::Lower
        | ScalarFunction::Upper
        | ScalarFunction::Soundex
        | ScalarFunction::Trim
        | ScalarFunction::Replace
        | ScalarFunction::Left
        | ScalarFunction::Right => (
            Some(DataType::Utf8),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::Length | ScalarFunction::CharLength | ScalarFunction::Locate => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::Like { .. }
        | ScalarFunction::InList { .. }
        | ScalarFunction::Between { .. } => (
            Some(DataType::Boolean),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::If => (
            conditional_result_type(&args[1..])?,
            args[1..].iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::Coalesce => (
            conditional_result_type(&args)?,
            args.iter().all(|argument| argument.nullable),
        ),
        ScalarFunction::NullIf if args[0].data_type == Some(DataType::Year)
            || matches!(args[0].kind, BoundExprKind::Scalar { function: ScalarFunction::DatePart(DatePart::Year), .. }) =>
            (Some(DataType::Utf8), true),
        ScalarFunction::NullIf => (args[0].data_type, true),
        ScalarFunction::Round { decimal: true } => {
            let Some(DataType::Decimal { precision, scale }) = args[0].data_type else {
                return Err(BindError::UnsupportedExpression("ROUND".to_owned()));
            };
            let digits = args.get(1).map_or(0, |argument| {
                signed_integer_constant(argument).unwrap_or(i64::from(scale))
            });
            // Dynamic precision retains the input scale in the result type.
            // MySQL keeps min(input scale, digit count) fraction digits and
            // one extra integer digit for the carry.
            let result_scale = u8::try_from(digits.clamp(0, i64::from(scale))).unwrap_or(scale);
            let result_precision = precision
                .saturating_sub(scale)
                .saturating_add(result_scale)
                .saturating_add(1)
                .min(MAX_DECIMAL_PRECISION);
            (
                Some(DataType::Decimal {
                    precision: result_precision.max(result_scale.saturating_add(1)),
                    scale: result_scale,
                }),
                args.iter().any(|argument| argument.nullable),
            )
        }
        // MySQL's CEIL/FLOOR of an exact numeric is an exact integer value:
        // a BIGINT while the integer part fits one, a scale-zero DECIMAL
        // one digit wider (for the carry) past that.
        ScalarFunction::Ceil { decimal: true } | ScalarFunction::Floor { decimal: true }
            if matches!(args[0].data_type, Some(DataType::Decimal { precision, scale }) if precision - scale > 18) =>
        {
            let Some(DataType::Decimal { precision, scale }) = args[0].data_type else {
                unreachable!("guard matched a decimal argument");
            };
            (
                Some(DataType::Decimal {
                    precision: (precision - scale).saturating_add(1).min(MAX_DECIMAL_PRECISION),
                    scale: 0,
                }),
                args[0].nullable,
            )
        }
        ScalarFunction::EncodedOrd(_)
        | ScalarFunction::Ceil { decimal: true }
        | ScalarFunction::Floor { decimal: true }
        | ScalarFunction::Sign
        | ScalarFunction::JsonDepth | ScalarFunction::ExtractTime { .. } | ScalarFunction::ExtractMicros { .. } | ScalarFunction::PackedDateParts { .. } => (Some(DataType::Int64), args[0].nullable),
        ScalarFunction::Truncate { decimal: true } => {
            let Some(DataType::Decimal { precision, scale }) = args[0].data_type else {
                return Err(BindError::UnsupportedExpression("TRUNCATE".to_owned()));
            };
            let digits = args.get(1).and_then(signed_integer_constant).unwrap_or(i64::from(scale));
            let result_scale = u8::try_from(digits.clamp(0, i64::from(scale))).unwrap_or(scale);
            (
                Some(DataType::Decimal {
                    precision: precision
                        .saturating_sub(scale)
                        .saturating_add(result_scale)
                        .max(result_scale.saturating_add(1))
                        .min(MAX_DECIMAL_PRECISION),
                    scale: result_scale,
                }),
                args[0].nullable,
            )
        }
        ScalarFunction::Round { decimal: false }
        | ScalarFunction::Truncate { decimal: false }
        | ScalarFunction::Ceil { decimal: false }
        | ScalarFunction::Floor { decimal: false } => (
            Some(match args[0].data_type.map(DataType::storage_type) {
                Some(data_type @ (DataType::Int64 | DataType::UInt64)) => data_type,
                _ => DataType::Float64,
            }),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::Abs { .. } => (
            // Exact numerics keep their type; everything else takes the f64
            // carrier like the other math scalars.
            match args[0].data_type.map(DataType::storage_type) {
                Some(DataType::Int64) => Some(DataType::Int64),
                Some(DataType::UInt64) => Some(DataType::UInt64),
                _ if matches!(args[0].data_type, Some(DataType::Decimal { .. })) => {
                    args[0].data_type
                }
                _ => Some(DataType::Float64),
            },
            args[0].nullable,
        ),
        ScalarFunction::Power
        | ScalarFunction::Sin
        | ScalarFunction::Cos
        | ScalarFunction::Tan
        | ScalarFunction::Cot
        | ScalarFunction::Asin
        | ScalarFunction::Acos
        | ScalarFunction::Atan
        | ScalarFunction::Atan2
        | ScalarFunction::Degrees
        | ScalarFunction::Radians
        | ScalarFunction::Sqrt
        | ScalarFunction::Exp
        | ScalarFunction::Ln
        | ScalarFunction::LogBase
        | ScalarFunction::Log2
        | ScalarFunction::Log10 => (
            // MySQL returns NULL outside a function's domain (SQRT of a
            // negative, logs of non-positives), so these stay nullable.
            Some(DataType::Float64),
            true,
        ),
        ScalarFunction::Greatest { .. } | ScalarFunction::Least { .. } => (
            extremum_result_type(&args)?,
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::FloatString | ScalarFunction::FixedFloatString(_) | ScalarFunction::RawText(_, _) | ScalarFunction::TextCharset(_, _) | ScalarFunction::DecodeText(_) | ScalarFunction::CoerceText(_) | ScalarFunction::ConcatWs
        | ScalarFunction::JsonQuote
        | ScalarFunction::CalendarBound { .. }
        | ScalarFunction::JsonPretty
        | ScalarFunction::JsonText => (Some(DataType::Utf8), args[0].nullable),
        ScalarFunction::JsonBoolean | ScalarFunction::JsonColumnValue { .. } => {
            (Some(DataType::Json), args[0].nullable)
        }
        ScalarFunction::Reverse
        | ScalarFunction::Repeat
        | ScalarFunction::Insert
        | ScalarFunction::Space
        | ScalarFunction::Lpad
        | ScalarFunction::Rpad
        | ScalarFunction::Format
        | ScalarFunction::ToBase64
        | ScalarFunction::Hex
        | ScalarFunction::Md5
        | ScalarFunction::Sha1
        | ScalarFunction::Bin
        | ScalarFunction::Oct
        | ScalarFunction::DayName
        | ScalarFunction::MonthName => (
            Some(DataType::Utf8),
            args.iter().any(|argument| argument.nullable),
        ),
        // SEC_TO_TIME stays a string DELIBERATELY: MySQL gives its result a
        // fractional width that follows the input value (SEC_TO_TIME(1.5) is
        // '00:00:01.5'), and the fixed-width temporal carrier truncates to
        // the declared precision - typing it Time64 cost the fraction, which
        // the oracle caught. Same for MAKETIME and CONVERT_TZ below.
        ScalarFunction::Collate { .. } | ScalarFunction::BitNot | ScalarFunction::PlainText => (args[0].data_type, args[0].nullable),
        ScalarFunction::EncodedCase { .. } | ScalarFunction::Utf8Prefix | ScalarFunction::WidePrefix(_) | ScalarFunction::BitBytes(_) | ScalarFunction::EncodeText(_) | ScalarFunction::JsonSortKey | ScalarFunction::WeightString { .. } => (Some(DataType::Binary), args[0].nullable),
        // SHA2's width argument, an invalid IPv4 string, and an
        // out-of-range address number all answer NULL, so these stay
        // nullable regardless of their inputs.
        ScalarFunction::Uuid => (Some(DataType::Utf8), false),
        ScalarFunction::UuidShort => (Some(DataType::UInt64), false),
        ScalarFunction::UserVariableRead => (Some(args[1].data_type.unwrap_or(DataType::Utf8)), true),
        ScalarFunction::UserVariableAssign => (args[1].data_type, args[1].nullable),
        ScalarFunction::JsonOverlaps | ScalarFunction::JsonMemberOf => {
            (Some(DataType::Int64), args.iter().any(|argument| argument.nullable))
        }
        ScalarFunction::TrimPattern { .. } => (
            Some(DataType::Utf8),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::SecToTime => (
            Some(DataType::Time64 { fsp: unix_argument_precision(&args[0], false) }),
            args[0].nullable,
        ),
        ScalarFunction::MakeTime => (
            Some(DataType::Time64 { fsp: unix_argument_precision(&args[2], false) }),
            true,
        ),
        ScalarFunction::TimeDiff => (
            Some(DataType::Time64 { fsp: args.iter().map(temporal_argument_precision).max().unwrap_or(0) }),
            true,
        ),
        ScalarFunction::AddTime | ScalarFunction::SubTime => {
            let fsp = args.iter().map(temporal_argument_precision).max().unwrap_or(0);
            (Some(match args[0].data_type {
                Some(DataType::Time64 { .. }) => DataType::Time64 { fsp },
                Some(DataType::Date32 | DataType::DateTime64 { .. }) => DataType::DateTime64 { fsp },
                _ => DataType::Utf8,
            }), true)
        }
        // Rendered as canonical YYYY-MM-DD text - which is exactly the
        // Date32 carrier - so declaring the real type costs nothing at
        // evaluation and lets the wire advertise MYSQL_TYPE_DATE. Declared
        // as Utf8, drivers decoded these as strings where MySQL hands back
        // Date objects (found via DATE() by a customer's driver-level diff).
        ScalarFunction::LastDay | ScalarFunction::FromDays => (
            Some(DataType::Date32),
            args.iter().any(|argument| argument.nullable),
        ),
        // NULL out of range / on malformed or unmatched input, like MySQL.
        ScalarFunction::MakeDate => (Some(DataType::Date32), true),
        // Dynamic formats have a DATETIME(6) result, including time-only
        // inputs; a known format retains its narrower date/time shape.
        ScalarFunction::StrToDate => (Some(str_to_date_result_type(&args)), true),
        // A DATETIME with the fraction digits of what it converts: a
        // literal's own, a temporal or DECIMAL argument's, six for text.
        ScalarFunction::ConvertTz => (
            Some(DataType::DateTime64 {
                fsp: temporal_argument_precision(&args[0]),
            }),
            true,
        ),
        ScalarFunction::Sha2
        | ScalarFunction::InetNtoa
        | ScalarFunction::Inet6Ntoa
        | ScalarFunction::Elt
        | ScalarFunction::RegexpSubstr
        | ScalarFunction::JsonUnquote
        // JSON_TYPE raises on a non-JSON document; JSON_KEYS answers NULL for
        // a target that is not an object.
        | ScalarFunction::JsonType
        | ScalarFunction::JsonExtract { unquote: true }
        // JSON_SEARCH answers NULL when nothing matches; JSON_VALUE answers
        // NULL for an absent path.
        | ScalarFunction::JsonValue
        // CONV and MAKETIME answer NULL for an unparseable number or an
        // out-of-range minute/second.
        | ScalarFunction::Conv => (Some(DataType::Utf8), true),
        // SUBSTRING_INDEX always returns a string for non-NULL input; an
        // absent delimiter yields the whole subject rather than NULL.
        ScalarFunction::SubstringIndex => (
            Some(DataType::Utf8),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::PadTextBytes(_) | ScalarFunction::Unhex | ScalarFunction::FromBase64 | ScalarFunction::Inet6Aton => (Some(DataType::Binary), true),
        ScalarFunction::IsIpv4
        | ScalarFunction::IsIpv6
        | ScalarFunction::IsIpv4Compat
        | ScalarFunction::IsIpv4Mapped => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::UuidToBin => (
            Some(DataType::Binary),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::BinToUuid => (
            Some(DataType::Utf8),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::IsUuid => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        // NULL arguments are skipped, so the result itself is never NULL.
        ScalarFunction::Char => (Some(DataType::Binary), false),
        ScalarFunction::Rand | ScalarFunction::Pi | ScalarFunction::RandSeeded => {
            (Some(DataType::Float64), false)
        }
        // Never negative, but signed as MySQL types them: a difference of two
        // may be below zero, which it is not of BIGINT UNSIGNED numbers.
        ScalarFunction::Instr
        | ScalarFunction::FindInSet
        | ScalarFunction::Ascii
        | ScalarFunction::Ord
        | ScalarFunction::YearWeek
        | ScalarFunction::RegexpInstr => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        // NULL is in no place of the list, which is 0.
        ScalarFunction::Field => (Some(DataType::Int64), false),
        // Signed, as MySQL types them: a difference of two day counts can
        // be negative.
        ScalarFunction::ToDays | ScalarFunction::ToSeconds => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::RegexpLike { .. } | ScalarFunction::DecimalComparison { .. } | ScalarFunction::JsonColumnCompare { .. } | ScalarFunction::JsonColumnBetween | ScalarFunction::FixedFloatComparison { .. } => (
            Some(DataType::Boolean),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::JsonExtract { unquote: false }
        | ScalarFunction::JsonKeys
        | ScalarFunction::JsonSearch
        | ScalarFunction::JsonModify { .. }
        | ScalarFunction::JsonRemove
        | ScalarFunction::JsonMergePreserve
        | ScalarFunction::JsonArrayModify { .. }
        | ScalarFunction::JsonMergePatch => (Some(DataType::Json), true),
        // NULL arguments become JSON nulls, never a NULL result.
        ScalarFunction::JsonObject | ScalarFunction::JsonArray => (Some(DataType::Json), false),
        // JSON_VALID answers 0/1 for any input, so it is the one predicate
        // here that never yields NULL for a non-NULL argument. MySQL declares
        // JSON_LENGTH a signed integer, so COALESCE with a negative default
        // stays an integer. A compound interval's quantity is NULL when its
        // text has more fields than the qualifier.
        ScalarFunction::IntervalQuantity(unit) if unit.counts_microseconds() => {
            (Some(DataType::Utf8), true)
        }
        ScalarFunction::BitCount
        | ScalarFunction::JsonValid
        | ScalarFunction::JsonLength
        | ScalarFunction::IntervalQuantity(_) => (Some(DataType::Int64), true),
        ScalarFunction::JsonContains | ScalarFunction::JsonContainsPath => {
            (Some(DataType::Int64), true)
        }
        ScalarFunction::Crc32 | ScalarFunction::InetAton => (Some(DataType::UInt64), true),
        ScalarFunction::RegexpReplace => (
            Some(DataType::Utf8),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::TimeToSec | ScalarFunction::PeriodAdd | ScalarFunction::PeriodDiff => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::TimestampDiff { .. } | ScalarFunction::TimestampDiffMicros => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::Cast(target) | ScalarFunction::DeclaredCast { target, .. } => (Some(target), args[0].nullable),
        ScalarFunction::Now | ScalarFunction::UtcTimestamp => {
            (Some(DataType::DateTime64 { fsp: 0 }), false)
        }
        ScalarFunction::CurrentDate | ScalarFunction::UtcDate => (Some(DataType::Date32), false),
        ScalarFunction::Curtime | ScalarFunction::UtcTime => {
            (Some(DataType::Time64 { fsp: 0 }), false)
        }
        ScalarFunction::Date => (
            Some(DataType::Date32),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::Time => (
            Some(DataType::Time64 { fsp: temporal_argument_precision(&args[0]) }),
            true,
        ),
        ScalarFunction::FromUnixTime => (
            Some(DataType::DateTime64 { fsp: unix_argument_precision(&args[0], false) }),
            true,
        ),
        // DATE_FORMAT is a string in MySQL too; only the arithmetic
        // functions carry a temporal type, and theirs depends on the
        // argument. The arms mirror the evaluator's rendering rule exactly:
        // a date input stays a date only under pure-date units, anything
        // temporal otherwise renders as second-precision datetime text, and
        // a string input stays a string - which is also MySQL's own typing.
        ScalarFunction::DateFormat | ScalarFunction::TimeFormat => (
            Some(DataType::Utf8),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::DateInterval { unit, .. } => {
            let amount_fsp = if unit == IntervalUnit::Second { temporal_argument_precision(&args[1]) } else { 0 };
            (Some(match args[0].data_type {
                Some(DataType::Date32)
                    if matches!(
                        unit,
                        IntervalUnit::Year | IntervalUnit::Month | IntervalUnit::Day
                    ) =>
                {
                    DataType::Date32
                }
                // Fractional seconds survive the arithmetic at the input's
                // precision; a DATE moved by a time unit becomes DATETIME.
                Some(DataType::Time64 { fsp })
                    if matches!(unit, IntervalUnit::Hour | IntervalUnit::Minute | IntervalUnit::Second) =>
                {
                    DataType::Time64 { fsp: fsp.max(amount_fsp) }
                }
                Some(DataType::DateTime64 { fsp } | DataType::Time64 { fsp }) => DataType::DateTime64 { fsp: fsp.max(amount_fsp) },
                Some(DataType::Date32) => DataType::DateTime64 { fsp: amount_fsp },
                _ => DataType::Utf8,
            }),
            args.iter().any(|argument| argument.nullable),
        )},
        // MySQL types every date-part extraction as SIGNED - `-WEEKDAY(x)`
        // is a legal expression there, so an unsigned carrier here turned
        // the negation into a spurious overflow (found by the BI corpus).
        ScalarFunction::DatePart(_) => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
        ScalarFunction::UnixTimestamp => {
            let scale = args.first().map_or(0, |argument| unix_argument_precision(argument, true));
            (Some(if scale == 0 { DataType::Int64 } else { DataType::Decimal { precision: 20, scale } }),
                args.iter().any(|argument| argument.nullable))
        }
        ScalarFunction::DateDiff => (
            Some(DataType::Int64),
            args.iter().any(|argument| argument.nullable),
        ),
    };
    let charset = crate::text_charset::scalar_charset(function, &args);
    let mut args = args;
    coerce_decimal_branches(function, data_type, &mut args);
    coerce_temporal_branches(function, data_type, &mut args)?;
    if data_type == Some(DataType::Binary) {
        let branches = match function {
            ScalarFunction::If => &mut args[1..],
            ScalarFunction::Coalesce => &mut args[..],
            _ => &mut [],
        };
        for branch in branches {
            *branch = crate::text_charset::encoded(branch.clone());
        }
    }
    if matches!(
        function,
        ScalarFunction::Date
            | ScalarFunction::Cast(DataType::Date32 | DataType::DateTime64 { .. })
            | ScalarFunction::DeclaredCast {
                target: DataType::Date32 | DataType::DateTime64 { .. },
                ..
            }
    ) && !matches!(args[0].data_type, Some(DataType::Time64 { .. }))
    {
        let mode = crate::session_parse_mode();
        // Bit 4: the argument is a source TIMESTAMP column, whose zero
        // value DATE() refuses under NO_ZERO_DATE where it keeps a zero
        // DATE or DATETIME.
        let timestamp = function == ScalarFunction::Date
            && matches!(
                &args[0].session_timestamp_source().unwrap_or(&args[0]).kind,
                BoundExprKind::Column(column) if column.timestamp
            );
        let policy = u64::from(mode.no_zero_date)
            | (u64::from(mode.no_zero_in_date) << 1)
            | (u64::from(mode.allow_invalid_dates) << 2)
            | (u64::from(mode.time_truncate_fractional) << 3)
            | (u64::from(timestamp) << 4);
        args.push(BoundExpr {
            data_type: Some(DataType::UInt64),
            nullable: false,
            kind: BoundExprKind::Literal(Value::UInt64(policy)),
        });
    }
    if matches!(
        function,
        ScalarFunction::FromUnixTime | ScalarFunction::MakeTime
    ) {
        args.push(BoundExpr {
            data_type: Some(DataType::Boolean),
            nullable: false,
            kind: BoundExprKind::Literal(Value::Boolean(
                crate::session_parse_mode().time_truncate_fractional,
            )),
        });
    }
    if function == ScalarFunction::DateDiff {
        args.push(BoundExpr {
            data_type: Some(DataType::Boolean),
            nullable: false,
            kind: BoundExprKind::Literal(Value::Boolean(
                crate::session_parse_mode().allow_invalid_dates,
            )),
        });
    }
    // DATE_FORMAT of a date written as text reads it under the session's
    // zero-date policy: '0000-00-00' is NULL under NO_ZERO_DATE, and a day
    // past its month's end is a date only under ALLOW_INVALID_DATES. A TIME
    // argument is no date, and takes the statement's date in this place.
    if function == ScalarFunction::DateFormat
        && !matches!(args[0].data_type, Some(DataType::Time64 { .. }))
    {
        let mode = crate::session_parse_mode();
        // Signed, so it is never read as the unsigned calendar locale the
        // planner puts before it.
        args.push(BoundExpr {
            data_type: Some(DataType::Int64),
            nullable: false,
            kind: BoundExprKind::Literal(Value::Int64(
                i64::from(mode.no_zero_date) | (i64::from(mode.allow_invalid_dates) << 2),
            )),
        });
    }
    // The date-part, week, day and month functions read a date written as
    // text under the session's policy: under ALLOW_INVALID_DATES a day past
    // its month's end counts as the day it runs into, as a stored one does,
    // and under NO_ZERO_DATE a zero date is refused. The policy changes an
    // answer only for an argument that is not a stored temporal, so it is
    // appended for nothing else, and a call over a date or datetime column
    // keeps the argument list its column kernels and rewrites read.
    // YEARWEEK's mode stays second.
    // DATE_ADD and DATE_SUB take it third, and only under
    // ALLOW_INVALID_DATES: nothing else changes what they answer.
    let reads_policy = match function {
        ScalarFunction::DatePart(_)
        | ScalarFunction::DayName
        | ScalarFunction::MonthName
        | ScalarFunction::ToDays
        | ScalarFunction::ToSeconds
        | ScalarFunction::YearWeek
        | ScalarFunction::LastDay => {
            crate::session_parse_mode().allow_invalid_dates
                || crate::session_parse_mode().no_zero_date
        }
        ScalarFunction::DateInterval { .. }
        | ScalarFunction::TimestampDiff { .. }
        | ScalarFunction::TimestampDiffMicros => {
            args.len() == 2 && crate::session_parse_mode().allow_invalid_dates
        }
        // TIMEDIFF takes it third when one side is a date or datetime and
        // the other is not: the other side is then read as a datetime, and
        // under NO_ZERO_DATE the zero date is none.
        ScalarFunction::TimeDiff => {
            args.len() == 2
                && crate::session_parse_mode().no_zero_date
                && args.iter().any(|argument| {
                    matches!(
                        argument.data_type,
                        Some(DataType::Date32 | DataType::DateTime64 { .. })
                    )
                })
        }
        // CONVERT_TZ takes it fourth: under ALLOW_INVALID_DATES a day past
        // its month's end is converted as the day it runs into.
        ScalarFunction::ConvertTz => {
            args.len() == 3 && crate::session_parse_mode().allow_invalid_dates
        }
        _ => false,
    };
    let stored = |argument: &BoundExpr| {
        matches!(
            argument.data_type,
            Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })
        )
    };
    // TIMESTAMPDIFF reads a date on both sides.
    let written = reads_policy
        && if matches!(
            function,
            ScalarFunction::TimestampDiff { .. }
                | ScalarFunction::TimestampDiffMicros
                | ScalarFunction::TimeDiff
        ) {
            !args.iter().all(stored)
        } else {
            args.first().is_some_and(|argument| !stored(argument))
        };
    if written {
        let literal = |value| BoundExpr {
            data_type: Some(DataType::Int64),
            nullable: false,
            kind: BoundExprKind::Literal(Value::Int64(value)),
        };
        if function == ScalarFunction::YearWeek && args.len() == 1 {
            args.push(literal(0));
        }
        let mode = crate::session_parse_mode();
        args.push(literal(
            i64::from(mode.no_zero_date) | (i64::from(mode.allow_invalid_dates) << 2),
        ));
    }
    if function == ScalarFunction::StrToDate {
        let mode = crate::session_parse_mode();
        let policy = u64::from(mode.no_zero_date)
            | (u64::from(mode.no_zero_in_date) << 1)
            | (u64::from(mode.allow_invalid_dates) << 2);
        args.push(BoundExpr {
            data_type: Some(DataType::UInt64),
            nullable: false,
            kind: BoundExprKind::Literal(Value::UInt64(policy)),
        });
    }
    let mut function = function;
    crate::text_charset::byte_arguments(&mut function, &mut args);
    Ok(crate::text_charset::annotate(
        BoundExpr {
            kind: BoundExprKind::Scalar { function, args },
            data_type,
            nullable,
        },
        charset,
    ))
}

/// Whether a `STR_TO_DATE` format string carries any of the given specifier
/// letters (scanning `%x` pairs only, so literal text never matches).
fn str_to_date_has_specifier(format: &str, wanted: &[char]) -> bool {
    let mut characters = format.chars();
    while let Some(character) = characters.next() {
        if character == '%'
            && let Some(specifier) = characters.next()
            && wanted.contains(&specifier)
        {
            return true;
        }
    }
    false
}

fn str_to_date_result_type(args: &[BoundExpr]) -> DataType {
    let Some(value) = args.get(1).and_then(crate::text_charset::literal_value) else {
        return DataType::DateTime64 { fsp: 6 };
    };
    // A format spelled in bytes is as known at bind time as one spelled in
    // characters. Reading only Utf8 sent `_binary'%Y-%m-%d'` to the dynamic
    // branch, which declares DATETIME(6) - so a date-only format answered
    // `2001-01-01 00:00:00.000000` where MySQL answers `2001-01-01`.
    let Some(format) = literal_text(value.as_ref()) else {
        return DataType::DateTime64 { fsp: 6 };
    };
    let time = str_to_date_has_specifier(
        format,
        &['H', 'h', 'I', 'k', 'l', 'i', 's', 'S', 'f', 'p', 'r', 'T'],
    );
    let date = str_to_date_has_specifier(
        format,
        &[
            'Y', 'y', 'm', 'c', 'b', 'M', 'j', 'W', 'a', 'w', 'U', 'u', 'V', 'v', 'X', 'x',
        ],
    );
    let fsp = if str_to_date_has_specifier(format, &['f']) {
        6
    } else {
        0
    };
    match (date, time) {
        (true, true) => DataType::DateTime64 { fsp },
        (false, true) => DataType::Time64 { fsp },
        _ => DataType::Date32,
    }
}

fn coerce_temporal_branches(
    function: ScalarFunction,
    data_type: Option<DataType>,
    args: &mut [BoundExpr],
) -> Result<(), BindError> {
    let Some(target @ (DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })) =
        data_type
    else {
        return Ok(());
    };
    let branches = match function {
        ScalarFunction::If => &mut args[1..],
        ScalarFunction::Coalesce
        | ScalarFunction::Greatest { .. }
        | ScalarFunction::Least { .. } => args,
        _ => return Ok(()),
    };
    for branch in branches {
        if branch.data_type.is_some_and(|source| source != target) {
            *branch = bind_scalar(ScalarFunction::Cast(target), vec![branch.clone()])?;
        }
    }
    Ok(())
}

/// A decimal-unified COALESCE/GREATEST/LEAST must also coerce its branch
/// VALUES: integer branches would otherwise reach decimal-typed consumers
/// (SUM, the wire layer) as raw integers and lose the declared scale.
/// IF, and CASE which binds as nested IFs, keeps each branch at its own
/// scale instead: the executor gives a narrower branch its own label.
fn coerce_decimal_branches(
    function: ScalarFunction,
    data_type: Option<DataType>,
    args: &mut [BoundExpr],
) {
    let Some(unified @ DataType::Decimal { .. }) = data_type else {
        return;
    };
    if !matches!(
        function,
        ScalarFunction::Coalesce | ScalarFunction::Greatest { .. } | ScalarFunction::Least { .. }
    ) {
        return;
    }
    for argument in args.iter_mut() {
        if argument.data_type != Some(unified)
            && !matches!(argument.kind, BoundExprKind::Literal(Value::Null))
        {
            let nullable = argument.nullable;
            let inner = std::mem::replace(
                argument,
                BoundExpr {
                    kind: BoundExprKind::Literal(Value::Null),
                    data_type: None,
                    nullable: true,
                },
            );
            *argument = BoundExpr {
                kind: BoundExprKind::Scalar {
                    function: ScalarFunction::Cast(unified),
                    args: vec![inner],
                },
                data_type: Some(unified),
                nullable,
            };
        }
    }
}

/// The result type of GREATEST and LEAST. They pick one argument rather than
/// computing with it, so a mix of signed and unsigned integers - which
/// arithmetic widens to DOUBLE - stays exact here, as `MySQL` keeps it: a
/// DECIMAL wide enough for either sign of BIGINT.
/// GREATEST and LEAST compare every argument in one domain, as `MySQL` does:
/// as dates and times when any argument is a DATE or DATETIME, as strings
/// when a string meets a number, and as numbers otherwise. Each argument is
/// cast into that domain, so `GREATEST('11', 5, 2)` is `'5'` and
/// `LEAST(DATE '2005-05-05', 20010101)` is `2001-01-01`.
/// A number or text GREATEST reads beside a date, as that date. One no
/// date can be read from is the zero date, which GREATEST therefore never
/// answers; NULL stays NULL.
fn greatest_date_operand(written: BoundExpr, target: DataType) -> BoundExpr {
    let zero = super::cast_to(
        BoundExpr {
            kind: BoundExprKind::Literal(Value::Utf8("0000-00-00".to_owned())),
            data_type: Some(DataType::Utf8),
            nullable: false,
        },
        target,
    );
    let read = super::cast_to(written.clone(), target);
    let missing = BoundExpr {
        data_type: Some(DataType::Boolean),
        nullable: false,
        kind: BoundExprKind::IsNull {
            expr: Box::new(written),
            negated: false,
        },
    };
    let null = BoundExpr {
        kind: BoundExprKind::Literal(Value::Null),
        data_type: Some(target),
        nullable: true,
    };
    bind_scalar(ScalarFunction::Coalesce, vec![read.clone(), zero])
        .and_then(|unread| bind_scalar(ScalarFunction::If, vec![missing, null, unread]))
        .unwrap_or(read)
}

fn extremum_operands(args: Vec<BoundExpr>, greatest: bool) -> Vec<BoundExpr> {
    let types = args
        .iter()
        .filter_map(|argument| argument.data_type)
        .collect::<Vec<_>>();
    let fsp = types
        .iter()
        .filter_map(|data_type| match data_type {
            DataType::DateTime64 { fsp } => Some(*fsp),
            _ => None,
        })
        .max();
    let numeric = |data_type: &DataType| {
        matches!(
            data_type.storage_type(),
            DataType::Int64 | DataType::UInt64 | DataType::Float64 | DataType::Decimal { .. }
        )
    };
    // A TIME mixed with other types follows no single domain in MySQL, so
    // those arguments keep the comparison they had.
    let target = if types
        .iter()
        .any(|data_type| matches!(data_type, DataType::Time64 { .. }))
    {
        return args;
    } else if let Some(fsp) = fsp {
        // Text and numbers bring their own fraction digits: six for a
        // column of text, a literal's or a DECIMAL's own.
        DataType::DateTime64 {
            fsp: args
                .iter()
                .filter(|argument| argument.data_type != Some(DataType::Date32))
                .map(temporal_argument_precision)
                .fold(fsp, u8::max),
        }
    } else if types.contains(&DataType::Date32) {
        DataType::Date32
    } else if types.contains(&DataType::Utf8) && types.iter().any(numeric) {
        DataType::Utf8
    } else {
        return args;
    };
    args.into_iter()
        .map(|argument| {
            if argument
                .data_type
                .is_none_or(|data_type| data_type == target)
            {
                argument
            } else if greatest
                && target != DataType::Utf8
                && !matches!(
                    argument.data_type,
                    Some(DataType::Date32 | DataType::DateTime64 { .. })
                )
            {
                greatest_date_operand(argument, target)
            } else {
                super::cast_to(argument, target)
            }
        })
        .collect()
}

fn extremum_result_type(args: &[BoundExpr]) -> Result<Option<DataType>, BindError> {
    let time_count = args
        .iter()
        .filter(|arg| matches!(arg.data_type, Some(DataType::Time64 { .. })))
        .count();
    let temporal = |data_type: Option<DataType>| {
        matches!(
            data_type,
            Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })
        )
    };
    // Temporal values of different kinds meet as DATETIMEs, a TIME on the
    // current date.
    if args
        .iter()
        .all(|arg| arg.data_type.is_none() || temporal(arg.data_type))
        && args.iter().any(|arg| arg.data_type.is_some())
    {
        return conditional_result_type(args);
    }
    if time_count > 0 {
        return Ok(Some(DataType::Utf8));
    }
    // A number or text beside a DATE or DATETIME is read as one: the
    // extremum is found among dates and answered as a date.
    if args.iter().any(|arg| temporal(arg.data_type)) {
        let dates_only = args
            .iter()
            .filter(|arg| temporal(arg.data_type))
            .all(|arg| arg.data_type == Some(DataType::Date32));
        return Ok(Some(if dates_only {
            DataType::Date32
        } else {
            DataType::DateTime64 {
                fsp: args
                    .iter()
                    .map(temporal_argument_precision)
                    .max()
                    .unwrap_or(0),
            }
        }));
    }
    let types = args
        .iter()
        .filter_map(|arg| arg.data_type)
        .collect::<Vec<_>>();
    let integers_only = types
        .iter()
        .all(|data_type| matches!(data_type.storage_type(), DataType::Int64 | DataType::UInt64));
    if integers_only
        && types
            .iter()
            .any(|data_type| data_type.storage_type() == DataType::Int64)
        && types
            .iter()
            .any(|data_type| data_type.storage_type() == DataType::UInt64)
    {
        return Ok(Some(DataType::Decimal {
            precision: 20,
            scale: 0,
        }));
    }
    common_result_type(args)
}

fn conditional_result_type(args: &[BoundExpr]) -> Result<Option<DataType>, BindError> {
    let types: Vec<_> = args.iter().filter_map(|arg| arg.data_type).collect();
    if !types.is_empty()
        && types.iter().all(|kind| {
            matches!(
                kind,
                DataType::Date32 | DataType::Time64 { .. } | DataType::DateTime64 { .. }
            )
        })
    {
        let fsp = types
            .iter()
            .map(|kind| match kind {
                DataType::Time64 { fsp } | DataType::DateTime64 { fsp } => *fsp,
                _ => 0,
            })
            .max()
            .unwrap_or(0);
        return Ok(Some(
            if types.iter().all(|kind| *kind == DataType::Date32) {
                DataType::Date32
            } else if types
                .iter()
                .all(|kind| matches!(kind, DataType::Time64 { .. }))
            {
                DataType::Time64 { fsp }
            } else {
                DataType::DateTime64 { fsp }
            },
        ));
    }
    // A temporal branch beside a number is text as well: the date as it
    // prints or the number as it prints, never the date read as a number.
    let is_temporal = |kind: &DataType| {
        matches!(
            kind,
            DataType::Date32 | DataType::Time64 { .. } | DataType::DateTime64 { .. }
        )
    };
    if types.iter().any(is_temporal)
        && types
            .iter()
            .all(|kind| is_temporal(kind) || is_mysql_scalar(Some(*kind)))
    {
        return Ok(Some(DataType::Utf8));
    }
    // A JSON branch beside a branch of any other type makes the result text:
    // each row answers with the text of the branch it took, the document as
    // written for the JSON one and the number or the date as printed for
    // the other. Taking the numeric ladder below instead read the document
    // as a number, so `IFNULL(document, quantity)` answered 0 for every
    // array and object.
    let json_beside_another =
        types.contains(&DataType::Json) && types.iter().any(|kind| *kind != DataType::Json);
    let common = if json_beside_another {
        Some(DataType::Utf8)
    } else {
        common_result_type(args)?
    };
    // A possible binary result keeps the conditional in the byte domain,
    // even when the branch selected on this row is text.
    Ok(
        if args
            .iter()
            .any(|arg| arg.data_type == Some(DataType::Binary))
        {
            Some(DataType::Binary)
        } else {
            common
        },
    )
}

fn common_result_type(args: &[BoundExpr]) -> Result<Option<DataType>, BindError> {
    let types = args
        .iter()
        .filter_map(|argument| argument.data_type)
        .collect::<Vec<_>>();
    let Some(first) = types.first().copied() else {
        return Ok(None);
    };
    if types.iter().all(|data_type| *data_type == first) {
        return Ok(Some(first));
    }
    if types
        .iter()
        .all(|data_type| is_mysql_scalar(Some(*data_type)))
    {
        if types
            .iter()
            .any(|data_type| matches!(data_type, DataType::Utf8 | DataType::Binary))
        {
            Ok(Some(DataType::Utf8))
        } else if types
            .iter()
            .any(|data_type| matches!(data_type, DataType::Float32 | DataType::Float64))
        {
            // A BIT beside a FLOAT makes it a DOUBLE.
            let single = super::float_stays_single(&types)
                && args.iter().all(|value| value.bit_width().is_none());
            Ok(Some(if single {
                DataType::Float32
            } else {
                DataType::Float64
            }))
        } else if types
            .iter()
            .any(|data_type| matches!(data_type, DataType::Decimal { .. }))
        {
            // MySQL keeps CASE/COALESCE branches exact when decimals mix
            // with integers: unify to a decimal wide enough for every
            // branch. Collapsing to an integer type truncated the fraction
            // (2026-08-03 production-acceptance q01).
            let mut scale: u8 = 0;
            let mut integer_digits: u8 = 0;
            for data_type in &types {
                let (branch_scale, branch_integer) =
                    exact_numeric_digits(*data_type).unwrap_or((0, 20));
                scale = scale.max(branch_scale);
                integer_digits = integer_digits.max(branch_integer);
            }
            Ok(Some(DataType::Decimal {
                precision: integer_digits
                    .saturating_add(scale)
                    .min(MAX_DECIMAL_PRECISION),
                scale,
            }))
        } else if types.contains(&DataType::UInt64)
            && args.iter().any(|argument| {
                matches!(
                    argument.data_type,
                    Some(DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64)
                ) && !matches!(
                    argument.kind,
                    BoundExprKind::Literal(Value::Int64(literal)) if literal >= 0
                )
            })
        {
            // Signed and unsigned BIGINT branches meet in an exact
            // DECIMAL(20,0), as in MySQL: both ranges fit, and nothing is
            // rounded through a double. A non-negative literal is no signed
            // branch: COALESCE(unsigned, 0) stays unsigned.
            Ok(Some(DataType::Decimal {
                precision: 20,
                scale: 0,
            }))
        } else if types.contains(&DataType::UInt64) {
            Ok(Some(DataType::UInt64))
        } else {
            Ok(Some(DataType::Int64))
        }
    } else {
        Err(BindError::InvalidScalarFunction(
            "incompatible result types".to_owned(),
        ))
    }
}

pub(super) fn ensure_supported_text_collation(expressions: &[&BoundExpr]) -> Result<(), BindError> {
    // Coercibility 0 first: one explicit COLLATE dictates the comparison
    // and a source-collation mixture underneath it stops mattering. Two
    // CONFLICTING explicit collations tie at coercibility 0, which MySQL
    // itself refuses.
    let mut explicit = Vec::new();
    for expression in expressions {
        expression.collect_explicit_collations(&mut explicit);
    }
    explicit.sort_unstable();
    explicit.dedup();
    match explicit.as_slice() {
        [] => {}
        [only] if crate::bound::comparison_collation(only).is_some() => {
            return Ok(());
        }
        _ => {
            return Err(BindError::UnsupportedExpression(format!(
                "comparing text across collations {} is unsupported",
                explicit.join(", ")
            )));
        }
    }
    let mut collations = Vec::new();
    for expression in expressions {
        expression.collect_source_collations(&mut collations);
    }
    collations.sort_unstable();
    collations.dedup();
    if collations.is_empty() {
        return Ok(());
    }
    // One supported collation for the whole expression is fine; the executor
    // is told which one and compares accordingly. A MIXTURE resolves only
    // where MySQL's charset-then-binary rule names a winner; two collations
    // it leaves tied (`general_ci` against `0900_ai_ci`) are MySQL's own
    // "illegal mix" error.
    let resolved = match collations.as_slice() {
        [only] => Some(only.clone()),
        _ => crate::bound::aggregate_column_collations(&collations),
    };
    if resolved.is_some_and(|collation| crate::bound::comparison_collation(&collation).is_some()) {
        return Ok(());
    }
    let detail = collations.join(", ");
    let supported = crate::bound::SUPPORTED_TEXT_COLLATIONS.join(", ");
    Err(BindError::UnsupportedExpression(if collations.len() > 1 {
        format!("comparing text across collations {detail} is unsupported")
    } else {
        format!("text collation {detail} is unsupported; supported: {supported}")
    }))
}

/// A modification VALUE argument that is a string stays a STRING in the
/// document; a JSON-typed argument nests as a document. The binder encodes
/// that distinction by wrapping non-JSON text-shaped values in `JSON_QUOTE`,
/// so the evaluator can just parse everything.
fn wrap_json_modify_values(args: &mut [BoundExpr]) {
    for value in args.iter_mut().skip(2).step_by(2) {
        // An exact decimal is written as a JSON number, which its text
        // already spells; quoting it would write a string.
        if !matches!(value.data_type, Some(DataType::Decimal { .. })) {
            wrap_json_scalar(value);
        }
    }
}

pub(super) fn wrap_json_scalar(value: &mut BoundExpr) {
    let wrap = match value.data_type {
        Some(DataType::Json) | None => false,
        Some(data_type) => data_type.storage_type() == DataType::Utf8,
    };
    if wrap {
        let nullable = value.nullable;
        let inner = std::mem::replace(
            value,
            BoundExpr {
                kind: BoundExprKind::Literal(pintail_types::Value::Null),
                data_type: None,
                nullable: true,
            },
        );
        *value = BoundExpr {
            kind: BoundExprKind::Scalar {
                function: ScalarFunction::JsonQuote,
                args: vec![inner],
            },
            data_type: Some(DataType::Utf8),
            nullable,
        };
    }
}

/// Binds `left = right` for the comparisons that are written some other way:
/// `<=>`, a simple `CASE`, a row-constructor `IN`. It must type the pair
/// exactly as a written `=` does. It once skipped the DECIMAL scale
/// unification, so those forms compared `0.0000` with `0.00` as different
/// `GREATEST` or `LEAST` of one date or time and one JSON value that holds
/// none, as `MySQL` answers it (measured): the JSON value is the smallest
/// date, so GREATEST is the date and LEAST the JSON value, as text, and
/// The JSON text of `JSON_EXTRACT('<literal document>', '$.<member>')`, or
/// `None` for any other expression.
fn constant_member(json: &BoundExpr) -> Option<String> {
    let BoundExprKind::Scalar {
        function: ScalarFunction::JsonExtract { unquote: false },
        args,
    } = &json.kind
    else {
        return None;
    };
    let [document, path] = args.as_slice() else {
        return None;
    };
    let (BoundExprKind::Literal(Value::Utf8(document)), BoundExprKind::Literal(Value::Utf8(path))) =
        (&document.kind, &path.kind)
    else {
        return None;
    };
    let member = path.strip_prefix("$.")?;
    if member.is_empty()
        || !member
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let document: serde_json::Value = serde_json::from_str(document).ok()?;
    document.get(member).map(serde_json::Value::to_string)
}

/// NULL where either is. Any other mix beside a date is refused.
fn json_beside_date_extreme(
    args: Vec<BoundExpr>,
    greatest: bool,
    function_name: &str,
) -> Result<BoundExpr, BindError> {
    let refused = || BindError::InvalidScalarFunction(function_name.to_owned());
    let [first, second]: [BoundExpr; 2] = args.try_into().map_err(|_| refused())?;
    let (date, json) = if super::temporal(&first) {
        (first, second)
    } else {
        (second, first)
    };
    let written = match &json.kind {
        BoundExprKind::Scalar {
            function:
                ScalarFunction::Cast(DataType::Json)
                | ScalarFunction::DeclaredCast {
                    target: DataType::Json,
                    ..
                },
            args,
        } => match args.first().map(|arg| &arg.kind) {
            Some(BoundExprKind::Literal(Value::Utf8(text))) => Some(text.trim()),
            _ => None,
        },
        _ => None,
    };
    // Measured: GREATEST answers the date beside a JSON string, object or
    // number; LEAST answers a JSON string. A truth value, and a number or
    // object in LEAST, compare otherwise and are refused.
    // The kind is read from the statement: a JSON literal, or a member of
    // a literal document read by a plain path. Any other JSON value - a
    // column, a cast date - is of a kind not known here, and refused.
    let extracted = constant_member(&json);
    let written = written.or(extracted.as_deref());
    let measured = match written {
        Some(text) if greatest => !text.starts_with(['t', 'f', 'n', '[']),
        Some(text) => text.starts_with('"'),
        None => false,
    };
    if !super::temporal(&date) || json.data_type != Some(DataType::Json) || !measured {
        return Err(refused());
    }
    let is_null = |expr: &BoundExpr| BoundExpr {
        data_type: Some(DataType::Boolean),
        nullable: false,
        kind: BoundExprKind::IsNull {
            expr: Box::new(expr.clone()),
            negated: false,
        },
    };
    let either_null = BoundExpr {
        data_type: Some(DataType::Boolean),
        nullable: false,
        kind: BoundExprKind::Binary {
            op: BinaryOp::Or,
            left: Box::new(is_null(&date)),
            right: Box::new(is_null(&json)),
        },
    };
    let answer = super::cast_to(if greatest { date } else { json }, DataType::Utf8);
    let null = BoundExpr {
        kind: BoundExprKind::Literal(Value::Null),
        data_type: Some(DataType::Utf8),
        nullable: true,
    };
    bind_scalar(ScalarFunction::If, vec![either_null, null, answer])
}

/// text on the row path while `=` called them equal.
pub(super) fn equality_expr(left: BoundExpr, right: BoundExpr) -> Result<BoundExpr, BindError> {
    equality_expr_converting(left, right, None)
}

/// [`equality_expr`], storing a JSON constant into a column's type as
/// `MySQL` does (see `json_column_comparison`) when `tables` are given - the
/// relations a derived column is looked up in. `None` stores nothing, as
/// `MySQL` does for a simple CASE and a row compared as a whole.
pub(super) fn equality_expr_converting(
    left: BoundExpr,
    right: BoundExpr,
    tables: Option<&[BoundTable]>,
) -> Result<BoundExpr, BindError> {
    if let Some(tables) = tables
        && let Some(compared) =
            super::json_column_comparison(BinaryOp::Equal, &left, &right, tables)
    {
        return Ok(compared);
    }
    let (left, right) = super::unify_temporal_operands(left, right);
    let (left, right) = super::unify_time_operands(left, right);
    let right = super::canonical_literal_operand(&left, right)?;
    let left = super::canonical_literal_operand(&right, left)?;
    let (left, right) = super::text_as_number(left, right);
    let (left, right) = crate::text_charset::binary_pair(left, right);
    let (left, right) = super::rewrite_json_comparison(left, right);
    if !comparable(left.data_type, right.data_type) {
        return Err(BindError::InvalidBinaryTypes {
            operation: "=".to_owned(),
            left: left.data_type,
            right: right.data_type,
        });
    }
    super::ensure_comparison_collation("=", &left, &right)?;
    if super::is_exact_decimal_comparison(BinaryOp::Equal, &left, &right) {
        return Ok(super::bind_exact_decimal_comparison(
            BinaryOp::Equal,
            left,
            right,
        ));
    }
    Ok(BoundExpr {
        nullable: left.nullable || right.nullable,
        data_type: Some(DataType::Boolean),
        kind: BoundExprKind::Binary {
            op: BinaryOp::Equal,
            left: Box::new(left),
            right: Box::new(right),
        },
    })
}

/// A floating value retains its binary precision until a string consumer.
pub(super) fn float_string_argument(expression: BoundExpr) -> BoundExpr {
    let function = match expression.data_type {
        Some(DataType::Float32) => ScalarFunction::FloatString,
        Some(DataType::Float64) => match fixed_float_decimals(&expression) {
            Some(decimals) => ScalarFunction::FixedFloatString(decimals),
            None => return expression,
        },
        _ => return expression,
    };
    crate::text_charset::annotate(
        crate::text_charset::wrap(expression, function, DataType::Utf8),
        crate::session_character_set(),
    )
}

/// Fixed display precision follows numeric expressions until an approximate
/// operand or explicit floating cast makes the precision unspecified.
fn fixed_float_decimals(expression: &BoundExpr) -> Option<u8> {
    expression.numeric_decimals(&[])
}

fn float_string_arguments(function: ScalarFunction, args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    use ScalarFunction as F;
    let mixed_text = args
        .iter()
        .any(|argument| argument.data_type == Some(DataType::Utf8));
    args.into_iter()
        .enumerate()
        .map(|(index, argument)| {
            let string = match function {
                F::Concat | F::ConcatWs | F::Replace | F::TrimPattern { .. } | F::FindInSet => true,
                F::If => mixed_text && index > 0,
                F::Coalesce => mixed_text,
                F::Elt => index > 0,
                F::Insert => index == 0 || index == 3,
                F::Lpad | F::Rpad => index == 0 || index == 2,
                F::Locate
                | F::Instr
                | F::SubstringIndex
                | F::RegexpLike { .. }
                | F::RegexpSubstr
                | F::RegexpInstr => index < 2,
                F::RegexpReplace => index < 3,
                F::Cast(DataType::Utf8 | DataType::Binary)
                | F::DeclaredCast {
                    target: DataType::Utf8 | DataType::Binary,
                    ..
                }
                | F::Length
                | F::CharLength
                | F::Lower
                | F::Upper
                | F::Trim
                | F::Left
                | F::Right
                | F::Substring
                | F::Reverse
                | F::Repeat
                | F::Ascii
                | F::Ord
                | F::Md5
                | F::Sha1
                | F::Sha2
                | F::Crc32
                | F::ToBase64
                | F::FromBase64
                | F::Unhex => index == 0,
                _ => false,
            };
            if string {
                float_string_argument(argument)
            } else {
                argument
            }
        })
        .collect()
}
