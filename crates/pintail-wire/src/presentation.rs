//! Result declarations are derived before optimization changes physical carriers.
use std::cell::RefCell;
use std::collections::HashMap;

use pintail_catalog::CatalogSnapshot;
use pintail_protocol::{Column, ColumnFlags, ColumnType};
use pintail_sql::{
    AggregateFunction, BinaryOp, BoundAggregate, BoundColumn, BoundExpr, BoundExprKind,
    BoundJoinKind, BoundQuery, DatePart, ScalarFunction, SourceFacts, SpatialFunction,
    WindowFunction,
};
use pintail_types::{DataType, Value, same_in_any_case};

use crate::engine::QueryField;

/// The source's facts, and what has been worked out from them for one
/// statement.
struct Described<'a> {
    facts: &'a SourceFacts,
    /// The output columns described so far, by where their query is held and
    /// their position in it. A column is asked for once for every mention of
    /// it, and every mention in the query it reads asks again: without this
    /// a chain of queries that each name a column twice takes twice as long
    /// with every step. The statement is borrowed for as long as this lives,
    /// so no query is moved.
    columns: RefCell<HashMap<(*const BoundQuery, usize), Option<Column>>>,
}

impl std::ops::Deref for Described<'_> {
    type Target = SourceFacts;

    fn deref(&self) -> &SourceFacts {
        self.facts
    }
}

pub(crate) fn columns(
    query: &BoundQuery,
    catalog: &CatalogSnapshot,
    facts: &SourceFacts,
) -> Vec<Column> {
    let facts = &Described {
        facts,
        columns: RefCell::default(),
    };
    query
        .projection
        .iter()
        .enumerate()
        .map(|(index, projection)| {
            let mut column = projected(query, index, catalog, facts)
                .unwrap_or_else(|| expression(&projection.expr, query, catalog, facts));
            if let Some(width) = query.output_bit_width(index) {
                column.coltype = ColumnType::MysqlTypeBit;
                column.column_length = u32::from(width);
                column.character_set = 63;
                column.decimals = 0;
                column.colflags |= ColumnFlags::BINARY_FLAG | ColumnFlags::UNSIGNED_FLAG;
            }
            column.column.clone_from(&projection.name);
            // The hidden columns sort the totals after their groups; any
            // other sort key was written.
            if rollup(query)
                && query.order_by.len() > query.hidden_sort_columns
                && rollup_key(&projection.expr, query)
            {
                copied_rollup_key(&mut column);
            }
            if query.recursive.is_some() {
                recursive_column(&mut column);
            }
            if let BoundExprKind::Column(reference) = &projection.expr.kind
                && !united(query)
                && let Some(width) = column_fact(reference, catalog, facts).and_then(display_width)
                && integer(&column)
            {
                column.column_length = width;
            }
            if query.distinct && !column.colflags.contains(ColumnFlags::NOT_NULL_FLAG) {
                column.colflags |= ColumnFlags::from_bits(32768);
            }
            if !query.group_by.is_empty()
                && !ordered_group(query)
                && grouped_scalar(&projection.expr)
            {
                if column.character_set != 63 {
                    column.decimals = 0;
                }
                if column.coltype == ColumnType::MysqlTypeLongBlob {
                    column.coltype = ColumnType::MysqlTypeBlob;
                    column.colflags |= ColumnFlags::from_bits(16);
                }
            }
            if (query.distinct || !query.union_all.is_empty() || !query.set_ops.is_empty())
                && column.character_set != 63
            {
                column.decimals = 0;
            }
            if !query.windows.is_empty() {
                let flags = column.colflags.bits() & !32768;
                set_flags(&mut column, flags);
            }
            column
        })
        .collect()
}

/// Output column `index` of `query` with the branches of its set operations
/// united, the declaration the operation's rows are stored under.
fn projected(
    query: &BoundQuery,
    index: usize,
    catalog: &CatalogSnapshot,
    facts: &Described<'_>,
) -> Option<Column> {
    let key = (std::ptr::from_ref(query), index);
    if let Some(known) = facts.columns.borrow().get(&key) {
        return known.clone();
    }
    let column = project(query, index, catalog, facts);
    facts.columns.borrow_mut().insert(key, column.clone());
    column
}

/// [`projected`], worked out.
fn project(
    query: &BoundQuery,
    index: usize,
    catalog: &CatalogSnapshot,
    facts: &Described<'_>,
) -> Option<Column> {
    pintail_sql::planning::check();
    let projection = query.projection.get(index)?;
    // Uniting the branches typed each integer column with the operation's
    // execution type; its own width is what the declarations unite by.
    let mut column = match &projection.expr.kind {
        BoundExprKind::Column(reference) if projection.expr.data_type == Some(DataType::Int64) => {
            let mut own = projection.expr.clone();
            own.data_type = Some(reference.data_type);
            expression(&own, query, catalog, facts)
        }
        // A YEAR united with a TINYINT, which the binder holds to that range.
        BoundExprKind::Scalar {
            function: ScalarFunction::Least { .. },
            ..
        } if matches!(
            projection.expr.data_type,
            Some(DataType::Int8 | DataType::UInt8)
        ) =>
        {
            base(&projection.expr)
        }
        _ => expression(&projection.expr, query, catalog, facts),
    };
    let mut known = !is_null_literal(&projection.expr);
    let rank = |query: &BoundQuery| {
        query
            .projection
            .get(index)
            .map_or(3, |item| int_rank(&item.expr, query, catalog, facts))
    };
    let mut int = rank(query);
    for branch in query
        .union_all
        .iter()
        .chain(query.set_ops.iter().map(|(_, branch)| branch))
    {
        let Some(other) = branch.projection.get(index) else {
            continue;
        };
        if is_null_literal(&other.expr) {
            // A NULL brings no type of its own.
            column.colflags.set(ColumnFlags::NOT_NULL_FLAG, false);
            continue;
        }
        let Some(right) = projected(branch, index, catalog, facts) else {
            continue;
        };
        // A branch that is a set operation itself is an INT where it says so.
        let other = if united(branch) { 3 } else { rank(branch) };
        if known {
            unite(&mut column, &right, (int, other), projection.expr.data_type);
            int = int.max(other);
        } else {
            int = other;
            column = right;
            column.colflags.set(ColumnFlags::NOT_NULL_FLAG, false);
            known = true;
        }
    }
    Some(column)
}

fn is_null_literal(expr: &BoundExpr) -> bool {
    matches!(expr.kind, BoundExprKind::Literal(Value::Null))
}

/// The column of a recursive CTE: its anchor's, UNSIGNED with it, but
/// neither its key nor its NOT NULL.
fn recursive_column(column: &mut Column) {
    column.column_length = column.column_length.saturating_add(1);
    let flags = column.colflags.bits() & 32;
    set_flags(column, flags);
}

/// Gives the integer `column` the type that holds the integer `right` too.
/// `ints` is the rank of an INT on either side, as [`unite`] takes it.
fn hold_both(column: &mut Column, right: &Column, ints: (u8, u8)) {
    let widest =
        |column: &Column| unsigned(column) && column.coltype == ColumnType::MysqlTypeLonglong;
    let unified = match (unsigned(column), unsigned(right)) {
        (true, true) => DataType::UInt64,
        (left, other) if left && widest(column) || other && widest(right) => DataType::Decimal {
            precision: 20,
            scale: 0,
        },
        _ => DataType::Int64,
    };
    let nullable = !column.colflags.contains(ColumnFlags::NOT_NULL_FLAG);
    unite(column, right, ints, Some(unified));
    column.colflags.set(ColumnFlags::NOT_NULL_FLAG, !nullable);
}

/// Gives `column` the declaration `MySQL` gives a set operation's column
/// that holds both `column` and `right`, whose values were unified to
/// `unified`. The declared type has to agree with it: a prepared statement's
/// rows are encoded by the declaration.
///
/// Measured against `MySQL` 8.4: integers of one sign take the wider type.
/// Of both signs, a signed one wider than the unsigned one holds them, and
/// otherwise the next type above the unsigned one does - SMALLINT for
/// TINYINT beside TINYINT UNSIGNED, DECIMAL past BIGINT UNSIGNED. A DECIMAL
/// has room for the most digits either side has before and after the point.
///
/// `ints` is the rank of an INT on either side: `MySQL` has a MEDIUMINT
/// below it, which is declared INT here.
fn unite(column: &mut Column, right: &Column, ints: (u8, u8), unified: Option<DataType>) {
    let left = column.clone();
    column.column_length = left.column_length.max(right.column_length);
    column.colflags.set(
        ColumnFlags::NOT_NULL_FLAG,
        left.colflags.contains(ColumnFlags::NOT_NULL_FLAG)
            && right.colflags.contains(ColumnFlags::NOT_NULL_FLAG),
    );
    let numeric =
        |column: &Column| integer(column) || column.coltype == ColumnType::MysqlTypeNewdecimal;
    // The values are DECIMAL where one side is a difference, which is computed
    // with a sign, and the other BIGINT UNSIGNED. Neither side has a sign.
    let whole_unsigned = [&left, right]
        .into_iter()
        .all(|side| integer(side) && unsigned(side));
    match unified {
        Some(DataType::Decimal { scale, .. })
            if numeric(&left) && numeric(right) && !whole_unsigned =>
        {
            let whole = |column: &Column| {
                precision(column).saturating_sub(u32::from(column.decimals.min(30)))
            };
            column.coltype = ColumnType::MysqlTypeNewdecimal;
            column.decimals = scale;
            column.column_length =
                whole(&left).max(whole(right)) + u32::from(scale) + 1 + u32::from(scale > 0);
            column.colflags.set(ColumnFlags::UNSIGNED_FLAG, false);
        }
        // A FLOAT beside a number it cannot count is a DOUBLE, and its
        // values are written as one.
        Some(DataType::Float64) if left.coltype == ColumnType::MysqlTypeFloat => {
            column.coltype = ColumnType::MysqlTypeDouble;
            column.column_length = 22;
            column.decimals = 31;
        }
        Some(_) => {
            let ranks = integer_rank(&left, ints.0).zip(integer_rank(right, ints.1));
            let Some((left_rank, right_rank)) = ranks else {
                return;
            };
            let unsigned_result = unsigned(&left) && unsigned(right);
            let rank = match (unsigned(&left), unsigned(right)) {
                (true, false) if left_rank >= right_rank => left_rank + 1,
                (false, true) if right_rank >= left_rank => right_rank + 1,
                _ => left_rank.max(right_rank),
            };
            column.coltype = match rank {
                0 => ColumnType::MysqlTypeTiny,
                1 => ColumnType::MysqlTypeShort,
                2 | 3 => ColumnType::MysqlTypeLong,
                _ => ColumnType::MysqlTypeLonglong,
            };
            column
                .colflags
                .set(ColumnFlags::UNSIGNED_FLAG, unsigned_result);
        }
        None => {}
    }
}

/// The rank of an INT that `expr` is declared as, 2 where it hands on a
/// MEDIUMINT column. The display width does not tell: an INT(8) holds every
/// INT.
fn int_rank(
    expr: &BoundExpr,
    query: &BoundQuery,
    catalog: &CatalogSnapshot,
    facts: &Described<'_>,
) -> u8 {
    match &expr.kind {
        // Beside a value of the other sign the column is converted.
        BoundExprKind::Scalar {
            function: ScalarFunction::Cast(DataType::Int64 | DataType::UInt64),
            args,
        } if args.len() == 1 => int_rank(&args[0], query, catalog, facts),
        BoundExprKind::Aggregate(index) => index
            .checked_sub(query.group_by.len())
            .and_then(|index| query.aggregates.get(index))
            .filter(|value| {
                matches!(
                    value.function,
                    AggregateFunction::Minimum
                        | AggregateFunction::Maximum
                        | AggregateFunction::AnyValue
                )
            })
            .and_then(|value| value.expr.as_ref())
            .map_or(3, |expr| int_rank(expr, query, catalog, facts)),
        BoundExprKind::Column(_) => {
            let read = resolved_expr(expr, query);
            let BoundExprKind::Column(reference) = &read.kind else {
                return 3;
            };
            let medium = column_fact(reference, catalog, facts)
                .is_some_and(|fact| fact.mysql_data_type.as_deref() == Some("mediumint"));
            if medium { 2 } else { 3 }
        }
        _ => 3,
    }
}

/// What the source says of the stored column `reference`.
fn column_fact<'a>(
    reference: &BoundColumn,
    catalog: &CatalogSnapshot,
    facts: &'a SourceFacts,
) -> Option<&'a pintail_sql::ColumnFacts> {
    let database = catalog.database_by_id(reference.database_id)?;
    let table = database.table_by_id(reference.table_id)?;
    facts.columns.iter().find(|fact| {
        fact.database.eq_ignore_ascii_case(database.name())
            && same_in_any_case(&fact.table, table.name())
            && fact.column.eq_ignore_ascii_case(&reference.name)
    })
}

/// An integer declaration's place among `MySQL`'s five widths, an INT's
/// being `int`.
fn integer_rank(column: &Column, int: u8) -> Option<u8> {
    match column.coltype {
        ColumnType::MysqlTypeTiny => Some(0),
        ColumnType::MysqlTypeShort => Some(1),
        ColumnType::MysqlTypeLong => Some(int),
        ColumnType::MysqlTypeLonglong => Some(4),
        _ => None,
    }
}

fn base(expr: &BoundExpr) -> Column {
    let field = QueryField {
        wire_column: None,
        name: String::new(),
        data_type: expr.data_type,
        nullable: expr.nullable,
        collation: None,
        group_concat: false,
        geometry: false,
        timestamp: false,
        wire_hint: None,
    };
    let mut column = crate::server::mysql_column(&field, 1024, "utf8mb4", 224);
    if column.character_set == 63 {
        column.colflags |= ColumnFlags::BINARY_FLAG;
    }
    if expr.data_type == Some(DataType::Json) {
        column.character_set = 224;
        column.column_length = u32::MAX - 3;
        column.decimals = 31;
        set_flags(&mut column, 128);
    }
    if expr.data_type == Some(DataType::Utf8) {
        column.decimals = 31;
    }
    column
}

/// Declares `column` as text where the values it takes one of are text and
/// the bytes of a BIT: they are carried as bytes, and are a string to the
/// client all the same. Beside a BINARY string they are bytes for it too.
fn text_beside_bits(column: &mut Column, values: &[&BoundExpr]) {
    /// Whether `value` holds a BIT's bytes, text, and other bytes.
    fn holds(value: &BoundExpr) -> [bool; 3] {
        pintail_sql::planning::visit();
        let of = |values: &[BoundExpr]| {
            values.iter().map(holds).fold([false; 3], |all, one| {
                [all[0] || one[0], all[1] || one[1], all[2] || one[2]]
            })
        };
        if let BoundExprKind::Scalar { function, args } = &value.kind {
            match function {
                ScalarFunction::BitBytes(_) => return [true, false, false],
                ScalarFunction::If => return of(&args[1..]),
                ScalarFunction::Cast(DataType::Binary)
                | ScalarFunction::Coalesce
                | ScalarFunction::Greatest { .. }
                | ScalarFunction::Least { .. } => return of(args),
                _ => {}
            }
        }
        let is = |data_type| value.data_type == Some(data_type);
        [false, is(DataType::Utf8), is(DataType::Binary)]
    }
    let [bits, text, bytes] = values.iter().fold([false; 3], |all, value| {
        let one = holds(value);
        [all[0] || one[0], all[1] || one[1], all[2] || one[2]]
    });
    if bits && text && !bytes {
        column.coltype = ColumnType::MysqlTypeVarString;
        column.character_set = 224;
        column.decimals = 31;
        let flags = column.colflags.bits() & !(16 | 128);
        set_flags(column, flags);
    }
}

fn set_flags(column: &mut Column, flags: u16) {
    column.colflags = ColumnFlags::from_bits(flags);
}
fn unsigned(column: &Column) -> bool {
    column.colflags.contains(ColumnFlags::UNSIGNED_FLAG)
}
/// Fraction digits this session's division and `AVG` add. Column metadata
/// is built on the statement's own thread, inside the bracket that installs
/// the session's setting, so this is that session's value.
fn division_increment() -> u32 {
    u32::from(pintail_sql::session_div_precision_increment())
}
fn integer(column: &Column) -> bool {
    matches!(
        column.coltype,
        ColumnType::MysqlTypeTiny
            | ColumnType::MysqlTypeShort
            | ColumnType::MysqlTypeLong
            | ColumnType::MysqlTypeLonglong
    )
}

fn extreme_flags(column: &Column, query: &BoundQuery) -> u16 {
    let flags = if !query.group_by.is_empty() && !ordered_group(query) {
        column.colflags.bits() & (32 | 4096)
    } else {
        (column.colflags.bits() & 32) | if column.character_set == 63 { 128 } else { 0 }
    };
    if !query.group_by.is_empty() && column.coltype == ColumnType::MysqlTypeYear {
        flags | 64
    } else {
        flags
    }
}

fn aggregate(
    aggregate: &BoundAggregate,
    query: &BoundQuery,
    catalog: &CatalogSnapshot,
    facts: &Described<'_>,
) -> Column {
    let expr = BoundExpr {
        kind: BoundExprKind::Literal(Value::Null),
        data_type: aggregate.data_type,
        nullable: aggregate.nullable,
    };
    let mut column = base(&expr);
    let input = aggregate
        .expr
        .as_ref()
        .map(|expr| expression(expr, query, catalog, facts));
    match aggregate.function {
        // A written integer SUM is typed DECIMAL. One typed BIGINT adds up
        // the counts of a COUNT the binder took below a join, and is
        // declared as that COUNT.
        AggregateFunction::Count | AggregateFunction::Sum
            if aggregate.function == AggregateFunction::Count
                || aggregate.data_type == Some(DataType::Int64) =>
        {
            column.coltype = ColumnType::MysqlTypeLonglong;
            column.column_length = 21;
            set_flags(&mut column, 129);
        }
        AggregateFunction::Sum | AggregateFunction::Average => {
            if let Some(input) = &input
                && matches!(
                    input.coltype,
                    ColumnType::MysqlTypeFloat | ColumnType::MysqlTypeDouble
                )
                && input.decimals < 31
            {
                let extra = if aggregate.function == AggregateFunction::Average {
                    pintail_sql::session_div_precision_increment()
                } else {
                    0
                };
                column.decimals = input.decimals.saturating_add(extra).min(30);
                column.column_length = input.column_length.saturating_add(9 + u32::from(extra));
            }
            if let Some(input) = input
                && (integer(&input) || input.coltype == ColumnType::MysqlTypeNewdecimal)
            {
                let digits = precision(&input);
                // AVG widens by the session's own increment, not a fixed
                // four: a driver told the default scale after the session
                // raised it reads the answer at the wrong precision.
                let widen = division_increment();
                column.coltype = ColumnType::MysqlTypeNewdecimal;
                column.decimals = input
                    .decimals
                    .saturating_add(if aggregate.function == AggregateFunction::Average {
                        u8::try_from(widen).unwrap_or(u8::MAX)
                    } else {
                        0
                    })
                    .min(30);
                // The declared length is not held to 65 digits: a
                // DECIMAL(65,30) sum declares 89, as MySQL's does.
                let precision = digits
                    + if aggregate.function == AggregateFunction::Average {
                        widen
                    } else {
                        22
                    };
                column.column_length = precision + 1 + u32::from(column.decimals > 0);
                set_flags(&mut column, 128);
            } else if column.coltype == ColumnType::MysqlTypeDouble && column.decimals >= 31 {
                // A double sum or average of no fixed scale declares 23.
                column.column_length = 23;
            }
        }
        AggregateFunction::Minimum | AggregateFunction::Maximum => {
            if let Some(input) = input {
                column = input;
                let flags = extreme_flags(&column, query);
                set_flags(&mut column, flags);
                if column.character_set != 63 {
                    column.decimals = 31;
                }
            }
        }
        AggregateFunction::AnyValue => {
            if let Some(input) = input {
                column = input;
                if aggregate.declared {
                    if column.colflags.bits() & 256 != 0 {
                        column.coltype = ColumnType::MysqlTypeEnum;
                    }
                    // Without UNSIGNED a prepared row could not hold the
                    // upper half of an unsigned column.
                    let flags = column.colflags.bits() & (1 | 32);
                    set_flags(&mut column, flags);
                    column.decimals = 31;
                }
            }
        }
        AggregateFunction::StdDev { .. } | AggregateFunction::Variance { .. } => {
            column.column_length = 23;
        }
        AggregateFunction::BitAnd | AggregateFunction::BitOr | AggregateFunction::BitXor => {
            column.column_length = 21;
        }
        AggregateFunction::GroupConcat => {
            column.coltype = ColumnType::MysqlTypeLongBlob;
            column.column_length = 1024 * if mysql80(facts) { 16 } else { 64 };
            set_flags(&mut column, 0);
        }
        _ => {}
    }
    column
}

/// Whether `query` joins the relation `reference` reads so that a row can
/// lack it: on the right of a LEFT JOIN, which a RIGHT JOIN is written as,
/// by itself or inside a parenthesized join.
fn null_extended(reference: &BoundColumn, query: &BoundQuery) -> bool {
    let reads = |name: &str| name.eq_ignore_ascii_case(&reference.relation_name);
    query
        .from
        .iter()
        .flat_map(|from| &from.joins)
        .filter(|join| matches!(join.kind, BoundJoinKind::Left | BoundJoinKind::Scalar))
        .any(|join| {
            reads(&join.table.relation_name)
                || join
                    .table
                    .columns
                    .iter()
                    .any(|column| reads(&column.relation_name))
        })
}

#[allow(clippy::too_many_lines)]
fn expression(
    expr: &BoundExpr,
    query: &BoundQuery,
    catalog: &CatalogSnapshot,
    facts: &Described<'_>,
) -> Column {
    // A session-zone reading presents as the column it reads.
    if let Some(source) = expr.session_timestamp_source() {
        return expression(source, query, catalog, facts);
    }
    let mut column = base(expr);
    match &expr.kind {
        BoundExprKind::Column(reference) => {
            // Derived references resolve to their original expression, preserving declarations.
            for relation in query.from.iter().flat_map(|from| {
                std::iter::once(&from.base).chain(from.joins.iter().map(|join| &join.table))
            }) {
                if let Some(input) = &relation.input
                    && relation
                        .relation_name
                        .eq_ignore_ascii_case(&reference.relation_name)
                    && let Some(index) = relation
                        .columns
                        .iter()
                        .position(|value| value.column_id == reference.column_id)
                    && let Some(projection) = input.projection.get(index)
                {
                    let mut column = projected(input, index, catalog, facts)
                        .unwrap_or_else(|| expression(&projection.expr, input, catalog, facts));
                    // A text column the derived table groups by or deduplicates is
                    // stored, and a stored VARCHAR carries no decimals.
                    if column.character_set != 63
                        && ((!input.group_by.is_empty()
                            && !ordered_group(input)
                            && grouped_scalar(&projection.expr))
                            || input.distinct
                            || !input.union_all.is_empty()
                            || !input.set_ops.is_empty())
                    {
                        column.decimals = 0;
                    }
                    // A materialized derived table stores a short computed
                    // integer as INT; a merged one keeps the type, and so
                    // does a set operation, whose rows are stored under its
                    // own.
                    if rollup(input) && rollup_key(&projection.expr, input) {
                        copied_rollup_key(&mut column);
                    } else if materialized_derived(input)
                        && !united(input)
                        && !stored_column(&projection.expr, input)
                        && stored_as_int(&column, resolved_expr(&projection.expr, input))
                    {
                        column.coltype = ColumnType::MysqlTypeLong;
                    }
                    if input.recursive.is_some() {
                        recursive_column(&mut column);
                    }
                    // Here, on the reader's own copy: the column as its query
                    // declares it is another reader's too.
                    if null_extended(reference, query) {
                        column.colflags.set(ColumnFlags::NOT_NULL_FLAG, false);
                    }
                    return column;
                }
            }
            if let Some(database) = catalog.database_by_id(reference.database_id)
                && let Some(table) = database.table_by_id(reference.table_id)
                && let Some(fact) = column_fact(reference, catalog, facts)
            {
                database.name().clone_into(&mut column.schema);
                column.table.clone_from(&reference.relation_name);
                table.name().clone_into(&mut column.org_table);
                column.org_column.clone_from(&reference.name);
                source_declaration(&mut column, fact);
                let key = query
                    .from
                    .iter()
                    .flat_map(|from| {
                        std::iter::once(&from.base).chain(from.joins.iter().map(|join| &join.table))
                    })
                    .any(|relation| {
                        relation
                            .relation_name
                            .eq_ignore_ascii_case(&reference.relation_name)
                            && relation.key_column_ids.contains(&reference.column_id)
                    });
                if key {
                    column.colflags |= ColumnFlags::from_bits(2 | 16384);
                }
                if fact.unique_single && !key {
                    column.colflags |= ColumnFlags::from_bits(4 | 16384);
                }
                // A join inside parentheses, or to the left of a LATERAL table,
                // is not among this query's own. What is NOT NULL as it is
                // stored and is not here went through one of them.
                let stored = table
                    .schema()
                    .columns()
                    .iter()
                    .find(|column| column.id() == reference.column_id);
                let extended =
                    reference.nullable && stored.is_some_and(|column| !column.is_nullable());
                if extended || null_extended(reference, query) {
                    column.colflags.set(ColumnFlags::NOT_NULL_FLAG, false);
                }
                let materialized = (!query.group_by.is_empty() && !ordered_group(query))
                    || !query.windows.is_empty()
                    || !query.union_all.is_empty()
                    || !query.set_ops.is_empty()
                    || query.from.iter().any(|from| {
                        from.base.input.is_some()
                            || from.joins.iter().any(|join| {
                                join.table.input.is_some()
                                    && matches!(
                                        join.kind,
                                        BoundJoinKind::Inner | BoundJoinKind::Left
                                    )
                            })
                    });
                if materialized {
                    let flags = column.colflags.bits() & !(2 | 4 | 8 | 512 | 16384);
                    set_flags(&mut column, flags);
                }
            }
            if reference.geometry {
                column.coltype = ColumnType::MysqlTypeGeometry;
                column.character_set = 63;
                column.column_length = u32::MAX;
                column.colflags |= ColumnFlags::from_bits(16 | 128);
            }
            if let Some(width) = reference.bit_width {
                column.colflags |= ColumnFlags::UNSIGNED_FLAG;
                column.column_length = u32::from(width);
            }
        }
        BoundExprKind::GroupKey(index) => {
            if let Some(expr) = query.group_by.get(*index) {
                column = expression(expr, query, catalog, facts);
                if !ordered_group(query) {
                    group_key(&mut column, resolved_expr(expr, query));
                }
            }
        }
        BoundExprKind::Aggregate(index) => {
            if let Some(index) = index.checked_sub(query.group_by.len()) {
                if let Some(value) = query.aggregates.get(index) {
                    column = aggregate(value, query, catalog, facts);
                    if !query.group_by.is_empty()
                        && !ordered_group(query)
                        && matches!(
                            value.function,
                            AggregateFunction::Count
                                | AggregateFunction::Sum
                                | AggregateFunction::Average
                        )
                    {
                        column.colflags.set(ColumnFlags::BINARY_FLAG, false);
                    }
                }
            } else if let Some(expr) = query.group_by.get(*index) {
                column = expression(expr, query, catalog, facts);
                if !ordered_group(query) {
                    group_key(&mut column, resolved_expr(expr, query));
                }
            }
        }
        BoundExprKind::Window(index) => {
            if let Some(window) = query.windows.get(*index) {
                match &window.function {
                    WindowFunction::Aggregate(value) => {
                        column = aggregate(value, query, catalog, facts);
                        column.colflags.set(ColumnFlags::BINARY_FLAG, false);
                        if let (
                            AggregateFunction::Minimum | AggregateFunction::Maximum,
                            Some(expr),
                        ) = (value.function, &value.expr)
                        {
                            stored_integer(&mut column, expr);
                        }
                    }
                    WindowFunction::Offset { expr, .. } | WindowFunction::Extreme { expr, .. } => {
                        let mut given = &**expr;
                        column = expression(expr, query, catalog, facts);
                        let not_null = column.colflags.contains(ColumnFlags::NOT_NULL_FLAG);
                        let flags = column.colflags.bits() & (32 | 128);
                        set_flags(&mut column, flags);
                        if let WindowFunction::Offset {
                            default: Some(default),
                            ..
                        } = &window.function
                        {
                            column
                                .colflags
                                .set(ColumnFlags::NOT_NULL_FLAG, !default.nullable && not_null);
                            // The default is a value of the column too.
                            let other = expression(default, query, catalog, facts);
                            let ints = (
                                int_rank(expr, query, catalog, facts),
                                int_rank(default, query, catalog, facts),
                            );
                            let written = !is_null_literal(default);
                            if written && integer(&column) && integer(&other) {
                                hold_both(&mut column, &other, ints);
                                given = default;
                            } else if written
                                && matches!(expr.data_type, Some(DataType::Decimal { .. }))
                            {
                                let nullable = default.nullable || !not_null;
                                unite(&mut column, &other, ints, expr.data_type);
                                column.colflags.set(ColumnFlags::NOT_NULL_FLAG, !nullable);
                            }
                        }
                        // The rows are stored to answer the window.
                        stored_integer(&mut column, given);
                        if let WindowFunction::Offset {
                            default: Some(default),
                            ..
                        } = &window.function
                        {
                            text_beside_bits(&mut column, &[expr, default]);
                        }
                        if column.coltype == ColumnType::MysqlTypeString {
                            column.coltype = ColumnType::MysqlTypeVarString;
                        }
                    }
                    _ => {
                        column.column_length = 21;
                        set_flags(&mut column, 33);
                    }
                }
            }
        }
        BoundExprKind::Literal(value) => match value {
            Value::Utf8(value) if expr.data_type == Some(DataType::Utf8) => {
                column.column_length = u32::try_from(value.chars().count())
                    .unwrap_or(u32::MAX)
                    .saturating_mul(4);
                column.decimals = 31;
            }
            Value::Int64(value) => {
                column.column_length = u32::try_from(value.to_string().len()).unwrap_or(20);
            }
            Value::UInt64(value) => {
                column.column_length = u32::try_from(value.to_string().len()).unwrap_or(20);
            }
            _ => {}
        },
        // A negated date or time is a double that shows the fraction
        // digits it was read with: -TIME '01:02:03.250' is -10203.250.
        BoundExprKind::Unary {
            op: pintail_sql::UnaryOp::Minus,
            ..
        } if column.coltype == ColumnType::MysqlTypeDouble => {
            if let Some(decimals) = expr.numeric_decimals(&query.aggregates) {
                column.decimals = decimals;
            }
        }
        BoundExprKind::Binary { op, left, right } => {
            let left_column = expression(left, query, catalog, facts);
            let right_column = expression(right, query, catalog, facts);
            let left_precision = expression_precision(left, &left_column);
            let right_precision = expression_precision(right, &right_column);
            let (left_expression, right_expression) = (left, right);
            let left = left_column;
            let right = right_column;
            if integer(&column)
                && matches!(op, BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply)
            {
                // One side without a sign takes it from the result, and a
                // difference is signed under NO_UNSIGNED_SUBTRACTION.
                let signed = *op == BinaryOp::Subtract
                    && pintail_sql::session_parse_mode().no_unsigned_subtraction;
                column.colflags.set(
                    ColumnFlags::UNSIGNED_FLAG,
                    expr.data_type == Some(DataType::UInt64)
                        || !signed && (unsigned(&left) || unsigned(&right)),
                );
                let digits = if *op == BinaryOp::Multiply {
                    left_precision.saturating_add(right_precision)
                } else {
                    left_precision.max(right_precision).saturating_add(1)
                };
                column.column_length = digits.saturating_add(u32::from(!unsigned(&column)));
            }
            if column.coltype == ColumnType::MysqlTypeDouble {
                column.column_length = left.column_length.max(right.column_length).max(23);
                // A DOUBLE sum, difference or product keeps the larger fixed
                // decimal count of its operands when both have one, and prints
                // at it: 1.0 * BIT_AND(bytes) is 0.0, not 0 (measured against
                // MySQL 8.4). An operand without one - a string, a DOUBLE
                // column - leaves the result unfixed.
                if matches!(op, BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply)
                    && let (Some(left_scale), Some(right_scale)) = (
                        fixed_scale(left_expression, &left, query),
                        fixed_scale(right_expression, &right, query),
                    )
                {
                    column.decimals = left_scale.max(right_scale);
                }
            }
            if column.coltype == ColumnType::MysqlTypeNewdecimal {
                let lp = left_precision;
                let rp = right_precision;
                let ls = u32::from(left.decimals.min(30));
                let rs = u32::from(right.decimals.min(30));
                let (precision, scale) = match op {
                    BinaryOp::Add | BinaryOp::Subtract => {
                        ((lp - ls).max(rp - rs) + ls.max(rs) + 1, ls.max(rs))
                    }
                    BinaryOp::Multiply => (lp + rp, ls + rs),
                    BinaryOp::Divide => {
                        let widen = division_increment();
                        (lp + rs + widen, ls + widen)
                    }
                    _ => (precision(&column), u32::from(column.decimals)),
                };
                column.decimals = u8::try_from(scale.min(30)).unwrap_or(30);
                column.column_length = precision.min(65) + 1 + u32::from(column.decimals > 0);
            } else if matches!(
                op,
                BinaryOp::Equal
                    | BinaryOp::NotEqual
                    | BinaryOp::Less
                    | BinaryOp::LessOrEqual
                    | BinaryOp::Greater
                    | BinaryOp::GreaterOrEqual
                    | BinaryOp::And
                    | BinaryOp::Or
            ) {
                column.coltype = ColumnType::MysqlTypeLonglong;
                column.column_length = 1;
            }
            column.colflags.set(
                ColumnFlags::NOT_NULL_FLAG,
                left.colflags.contains(ColumnFlags::NOT_NULL_FLAG)
                    && right.colflags.contains(ColumnFlags::NOT_NULL_FLAG)
                    && !op.answers_null(),
            );
        }
        BoundExprKind::Scalar { function, args } => {
            let inputs: Vec<_> = args
                .iter()
                .map(|arg| expression(arg, query, catalog, facts))
                .collect();
            let first = inputs.first();
            match function {
                ScalarFunction::DeclaredCast {
                    target: DataType::Utf8,
                    characters,
                } => {
                    column.column_length = characters.map_or_else(
                        || first.map_or(1024, |input| input.column_length),
                        |characters| characters.saturating_mul(4),
                    );
                }
                ScalarFunction::Cast(target)
                    if matches!(
                        target,
                        DataType::Int64 | DataType::UInt64 | DataType::Decimal { .. }
                    ) && first.is_some_and(|input| {
                        integer(input) || input.coltype == ColumnType::MysqlTypeNewdecimal
                    }) =>
                {
                    column = first.unwrap().clone();
                }
                // 8.0 casts to a YEAR with a sign.
                ScalarFunction::Cast(DataType::Year)
                | ScalarFunction::DeclaredCast {
                    target: DataType::Year,
                    ..
                } if mysql80(facts) => {
                    column.column_length = 5;
                    column.colflags.set(ColumnFlags::UNSIGNED_FLAG, false);
                }
                ScalarFunction::Collate { .. } => {
                    if let Some(first) = first {
                        column = first.clone();
                    }
                }
                // A column's or a window's value read as plain text keeps
                // its width and character set and is declared as the
                // variable-length string a set operation's column is. An
                // aggregate or a subquery is declared as it was: `MySQL`
                // still announces a grouped ANY_VALUE over an ENUM as one.
                ScalarFunction::PlainText => {
                    if let Some(first) = first {
                        column = first.clone();
                        if matches!(
                            args[0].kind,
                            BoundExprKind::Column(_)
                                | BoundExprKind::GroupKey(_)
                                | BoundExprKind::Window(_)
                        ) {
                            set_flags(&mut column, u16::from(!expr.nullable));
                            column.coltype = ColumnType::MysqlTypeVarString;
                            column.decimals = 0;
                        }
                    }
                }
                // MySQL declares PI() with six decimals and prints it that
                // way; arithmetic over it keeps the full double.
                ScalarFunction::Pi => {
                    column.decimals = 6;
                    column.column_length = 8;
                }
                ScalarFunction::Soundex => {
                    column.column_length = first.map_or(16, |input| input.column_length.max(16));
                }
                ScalarFunction::TextCharset(_, _)
                | ScalarFunction::CoerceText(_)
                | ScalarFunction::Upper
                | ScalarFunction::Lower
                | ScalarFunction::Trim
                | ScalarFunction::Substring
                | ScalarFunction::RegexpSubstr
                | ScalarFunction::SubstringIndex
                | ScalarFunction::Left
                | ScalarFunction::Right
                | ScalarFunction::Reverse
                | ScalarFunction::Cast(DataType::Utf8) => {
                    if let Some(first) = first {
                        column.column_length = first.column_length;
                    }
                }
                ScalarFunction::Concat => {
                    column.column_length = inputs.iter().fold(0u32, |width, input| {
                        width.saturating_add(input.column_length)
                    });
                }
                ScalarFunction::Hex => {
                    if let Some(first) = first {
                        column.column_length = first.column_length.saturating_mul(8);
                        if column.column_length > 65535 {
                            column.coltype = ColumnType::MysqlTypeLongBlob;
                        }
                    }
                }
                ScalarFunction::Md5 => column.column_length = 128,
                ScalarFunction::Sha1 => column.column_length = 160,
                ScalarFunction::Spatial(spatial) => match spatial {
                    SpatialFunction::AsText => {
                        column.coltype = ColumnType::MysqlTypeLongBlob;
                        column.column_length = 256 * 1024 * 1024;
                    }
                    SpatialFunction::GeometryType => column.column_length = 60,
                    // MySQL declares the SRID signed and ten digits wide.
                    SpatialFunction::Srid => {
                        column.column_length = 10;
                        column.colflags.set(ColumnFlags::UNSIGNED_FLAG, false);
                    }
                    _ if spatial.result_type() == DataType::Float64 => column.column_length = 23,
                    _ => {}
                },
                // NULLIF answers its first argument or nothing.
                ScalarFunction::NullIf => {
                    if let Some(first) = first {
                        column.column_length = first.column_length;
                        if column.character_set == 63 && integer(first) {
                            column.coltype = first.coltype;
                            column
                                .colflags
                                .set(ColumnFlags::UNSIGNED_FLAG, unsigned(first));
                        }
                    }
                }
                // Each argument may be the answer, so the type holds them
                // all: `IFNULL(tinyint_col, 300)` is no TINYINT.
                ScalarFunction::Coalesce
                | ScalarFunction::Greatest { .. }
                | ScalarFunction::Least { .. } => {
                    let mut known = args
                        .iter()
                        .zip(&inputs)
                        .filter(|(arg, _)| !is_null_literal(arg));
                    let numbers = column.character_set == 63
                        && known.clone().all(|(_, input)| integer(input));
                    if let Some(widest) = known.clone().map(|(_, input)| input.column_length).max()
                    {
                        column.column_length = widest;
                    }
                    if numbers && let Some((arg, first)) = known.next() {
                        let mut holds = first.clone();
                        let mut int = int_rank(arg, query, catalog, facts);
                        for (arg, input) in known {
                            let other = int_rank(arg, query, catalog, facts);
                            hold_both(&mut holds, input, (int, other));
                            int = int.max(other);
                        }
                        column.coltype = holds.coltype;
                        column.decimals = holds.decimals;
                        column.column_length = holds.column_length;
                        column
                            .colflags
                            .set(ColumnFlags::UNSIGNED_FLAG, unsigned(&holds));
                    }
                }
                ScalarFunction::Round { .. } | ScalarFunction::Truncate { .. } => {
                    if let Some(first) = first {
                        column.colflags.set(
                            ColumnFlags::BINARY_FLAG,
                            first.colflags.contains(ColumnFlags::BINARY_FLAG),
                        );
                        if first.coltype == ColumnType::MysqlTypeDouble {
                            column.column_length = first.column_length;
                        }
                        if integer(first) {
                            column.coltype = ColumnType::MysqlTypeLonglong;
                            column.column_length = first.column_length;
                            column.decimals = 0;
                        }
                        if first.coltype == ColumnType::MysqlTypeNewdecimal {
                            column.coltype = first.coltype;
                            let scale = args
                                .get(1)
                                .and_then(literal_i64)
                                .unwrap_or(0)
                                .clamp(0, i64::from(first.decimals));
                            column.decimals = u8::try_from(scale).unwrap_or(0);
                            column.column_length = first.column_length - u32::from(first.decimals)
                                + u32::from(column.decimals)
                                + u32::from(
                                    column.decimals < first.decimals
                                        && matches!(function, ScalarFunction::Round { .. }),
                                )
                                - u32::from(column.decimals == 0 && first.decimals > 0);
                        }
                    }
                }
                ScalarFunction::PackedDateParts { width } => {
                    column.column_length = u32::from(*width);
                }
                ScalarFunction::DatePart(part) => {
                    column.coltype = ColumnType::MysqlTypeLonglong;
                    column.column_length = match part {
                        DatePart::Year if mysql80(facts) => 5,
                        DatePart::Year | DatePart::Hour => 4,
                        DatePart::Quarter | DatePart::DayOfWeek | DatePart::WeekDay => 2,
                        _ => 3,
                    };
                    column.colflags.set(
                        ColumnFlags::UNSIGNED_FLAG,
                        *part == DatePart::Year && !mysql80(facts),
                    );
                }
                ScalarFunction::DateInterval { .. } => {
                    if let Some(first) = first {
                        column.decimals = if matches!(
                            first.coltype,
                            ColumnType::MysqlTypeVarString | ColumnType::MysqlTypeString
                        ) {
                            6
                        } else {
                            first.decimals
                        };
                        if column.coltype == ColumnType::MysqlTypeDatetime {
                            column.column_length =
                                19 + u32::from(column.decimals > 0) + u32::from(column.decimals);
                        }
                    }
                }
                ScalarFunction::JsonUnquote | ScalarFunction::JsonExtract { unquote: true } => {
                    column.colflags |= ColumnFlags::BINARY_FLAG;
                    column.coltype = ColumnType::MysqlTypeLongBlob;
                    column.column_length = u32::MAX;
                }
                ScalarFunction::RegexpReplace => {
                    column.coltype = ColumnType::MysqlTypeLongBlob;
                    column.column_length = 64 * 1024 * 1024;
                }
                ScalarFunction::Length | ScalarFunction::CharLength => {
                    column.column_length = 10;
                    column.colflags.set(ColumnFlags::UNSIGNED_FLAG, false);
                }
                ScalarFunction::RegexpInstr
                | ScalarFunction::JsonLength
                | ScalarFunction::JsonContainsPath
                | ScalarFunction::TimestampDiff { .. }
                | ScalarFunction::TimestampDiffMicros => {
                    column.column_length = 21;
                    column.colflags.set(ColumnFlags::UNSIGNED_FLAG, false);
                }
                ScalarFunction::Conv => column.column_length = 260,
                ScalarFunction::JsonType => {
                    column.column_length = 68;
                    column.colflags |= ColumnFlags::BINARY_FLAG;
                }
                ScalarFunction::JsonValue => {
                    column.column_length = 2048;
                    column.colflags |= ColumnFlags::BINARY_FLAG;
                }
                ScalarFunction::DayName | ScalarFunction::MonthName => column.column_length = 36,
                ScalarFunction::MakeTime
                | ScalarFunction::SecToTime
                | ScalarFunction::ConvertTz => {
                    column.coltype = if matches!(function, ScalarFunction::ConvertTz) {
                        ColumnType::MysqlTypeDatetime
                    } else {
                        ColumnType::MysqlTypeTime
                    };
                    column.character_set = 63;
                    let precision_input = if matches!(function, ScalarFunction::MakeTime) {
                        inputs.get(2)
                    } else {
                        first
                    };
                    column.decimals = precision_input.map_or(0, |input| input.decimals.min(6));
                    column.column_length = if matches!(function, ScalarFunction::ConvertTz) {
                        19
                    } else {
                        10
                    } + u32::from(column.decimals > 0)
                        + u32::from(column.decimals);
                    set_flags(&mut column, 128);
                }
                ScalarFunction::If => {
                    column.column_length = inputs
                        .iter()
                        .skip(1)
                        .map(|input| input.column_length)
                        .max()
                        .unwrap_or(column.column_length);
                    // A difference of unsigned columns has its values as
                    // signed numbers, and is refused below zero all the same.
                    let mut branches = args
                        .iter()
                        .zip(&inputs)
                        .skip(1)
                        .filter(|(arg, _)| !is_null_literal(arg))
                        .map(|(_, input)| integer(input) && unsigned(input))
                        .peekable();
                    let whole = integer(&column)
                        || column.coltype == ColumnType::MysqlTypeNewdecimal
                            && column.decimals == 0;
                    if whole && branches.peek().is_some() && branches.all(|is| is) {
                        if !integer(&column) {
                            column.coltype = ColumnType::MysqlTypeLonglong;
                        }
                        column.colflags |= ColumnFlags::UNSIGNED_FLAG;
                    }
                }
                ScalarFunction::DateFormat => {
                    if let Some(BoundExpr {
                        kind: BoundExprKind::Literal(Value::Utf8(format)),
                        ..
                    }) = args.get(1)
                    {
                        column.column_length = date_format_width(format).saturating_mul(4);
                    }
                }
                ScalarFunction::RegexpLike { .. } => {
                    column.coltype = ColumnType::MysqlTypeLonglong;
                    column.column_length = 1;
                }
                _ => {}
            }
            if matches!(
                function,
                ScalarFunction::If
                    | ScalarFunction::Coalesce
                    | ScalarFunction::Greatest { .. }
                    | ScalarFunction::Least { .. }
            ) {
                let taken = usize::from(*function == ScalarFunction::If);
                text_beside_bits(&mut column, &args[taken..].iter().collect::<Vec<_>>());
            }
            if *function == ScalarFunction::Field {
                column.colflags.set(ColumnFlags::NOT_NULL_FLAG, true);
            } else if *function == ScalarFunction::If {
                column.colflags.set(
                    ColumnFlags::NOT_NULL_FLAG,
                    inputs[1..]
                        .iter()
                        .all(|input| input.colflags.contains(ColumnFlags::NOT_NULL_FLAG)),
                );
            } else if !matches!(
                function,
                ScalarFunction::Coalesce | ScalarFunction::NullIf | ScalarFunction::If
            ) && (!inputs.is_empty() || declared_nullable(function, args, &inputs))
            {
                column.colflags.set(
                    ColumnFlags::NOT_NULL_FLAG,
                    // The collation two texts are compared by is written
                    // around them and declares nothing.
                    args.iter().zip(&inputs).all(|(arg, input)| {
                        input.colflags.contains(ColumnFlags::NOT_NULL_FLAG)
                            || matches!(&arg.kind, BoundExprKind::Scalar {
                                function: ScalarFunction::Collate { .. },
                                args,
                            } if expression(&args[0], query, catalog, facts)
                                .colflags
                                .contains(ColumnFlags::NOT_NULL_FLAG))
                    }) && !declared_nullable(function, args, &inputs),
                );
            }
        }
        // A scalar subquery that selects one ungrouped SUM or COUNT presents
        // as that aggregate does: SUM over integers is declared DECIMAL
        // although its value travels as an integer, and COUNT is 21 wide.
        BoundExprKind::ScalarSubquery(inner) => {
            if inner.group_by.is_empty()
                && let Some(projection) = inner.projection.first()
                && let BoundExprKind::Aggregate(index) = &projection.expr.kind
                && let Some(value) = inner.aggregates.get(*index)
                && matches!(
                    value.function,
                    AggregateFunction::Sum | AggregateFunction::Count
                )
            {
                let presented = aggregate(value, inner, catalog, facts);
                column.coltype = presented.coltype;
                column.column_length = presented.column_length;
                column.decimals = presented.decimals;
            } else if integer(&column)
                && projected(inner, 0, catalog, facts)
                    .is_some_and(|value| unsigned(&value) && integer(&value))
            {
                column.colflags |= ColumnFlags::UNSIGNED_FLAG;
            }
        }
        _ => {}
    }
    if let BoundExprKind::Unary { expr: operand, .. } = &expr.kind {
        let operand = expression(operand, query, catalog, facts);
        column.colflags.set(
            ColumnFlags::NOT_NULL_FLAG,
            operand.colflags.contains(ColumnFlags::NOT_NULL_FLAG),
        );
    }
    if query
        .from
        .iter()
        .flat_map(|from| &from.joins)
        .any(|join| join.scalar_aggregate)
    {
        column.colflags.set(ColumnFlags::NOT_NULL_FLAG, false);
    }
    column
}

/// Whether `MySQL` 8.4 declares the function's column nullable though no
/// argument is, which is not whether it answers NULL: `FROM_DAYS` can and is
/// declared NOT NULL, and `SIN` cannot and is not. Under a strict `sql_mode`
/// every function whose answer is text is declared nullable as well.
#[allow(clippy::too_many_lines)] // a flat list reads best unsplit
fn declared_nullable(function: &ScalarFunction, args: &[BoundExpr], inputs: &[Column]) -> bool {
    use ScalarFunction as F;
    let from_json = args
        .first()
        .is_some_and(|argument| argument.data_type == Some(DataType::Json));
    match function {
        F::Sqrt
        | F::Exp
        | F::Power
        | F::Ln
        | F::LogBase
        | F::Log2
        | F::Log10
        | F::Asin
        | F::Acos
        | F::Atan
        | F::Atan2
        | F::Sin
        | F::Cos
        | F::Tan
        | F::Cot
        | F::Space
        | F::FromBase64
        | F::Elt
        | F::Conv
        | F::Bin
        | F::Oct
        | F::Unhex
        | F::Sha2
        | F::InetAton
        | F::InetNtoa
        | F::Inet6Aton
        | F::Inet6Ntoa
        | F::RegexpSubstr
        | F::RegexpReplace
        | F::WeightString { .. }
        | F::JsonExtract { .. }
        | F::JsonUnquote
        | F::JsonValue
        | F::JsonSearch
        | F::JsonKeys
        | F::JsonLength
        | F::JsonContains
        | F::JsonContainsPath
        | F::JsonType
        | F::JsonDepth
        | F::JsonValid
        | F::JsonObject
        | F::JsonArray
        | F::JsonQuote
        | F::JsonModify { .. }
        | F::JsonRemove
        | F::JsonArrayModify { .. }
        | F::JsonMergePreserve
        | F::JsonMergePatch
        | F::Date
        | F::Time
        | F::DatePart(_)
        | F::ExtractTime { .. }
        | F::ExtractMicros { .. }
        | F::PackedDateParts { .. }
        | F::DateFormat
        | F::TimeFormat
        | F::DateInterval { .. }
        | F::DateDiff
        | F::TimestampDiff { .. }
        | F::TimestampDiffMicros
        | F::DayName
        | F::MonthName
        | F::LastDay
        | F::ToDays
        | F::ToSeconds
        | F::YearWeek
        | F::TimeToSec
        | F::SecToTime
        | F::MakeTime
        | F::MakeDate
        | F::AddTime
        | F::SubTime
        | F::TimeDiff
        | F::StrToDate
        | F::FromUnixTime
        | F::ConvertTz
        | F::UuidToBin
        | F::BinToUuid
        | F::IsUuid
        | F::Spatial(_)
        | F::UserVariableRead => true,
        F::Cast(target) | F::DeclaredCast { target, .. } => match target {
            DataType::Date32
            | DataType::DateTime64 { .. }
            | DataType::Time64 { .. }
            | DataType::Year
            | DataType::Json => true,
            DataType::Utf8 | DataType::Binary => {
                from_json || pintail_sql::session_parse_mode().strict || over_a_packet(function)
            }
            _ => false,
        },
        F::Concat
        | F::ConcatWs
        | F::Replace
        | F::Insert
        | F::ToBase64
        | F::Hex
        | F::Md5
        | F::Sha1
        | F::Upper
        | F::Lower
        | F::Trim
        | F::TrimPattern { .. }
        | F::Left
        | F::Right
        | F::Substring
        | F::SubstringIndex
        | F::Reverse
        | F::Char
        | F::Soundex
        | F::Format
        | F::DecodeText(_)
        | F::CoerceText(_)
        | F::EncodeText(_)
        | F::PadTextBytes(_)
        | F::Collate { .. }
        | F::JsonPretty
        | F::Uuid => pintail_sql::session_parse_mode().strict,
        F::Repeat | F::Lpad | F::Rpad => {
            pintail_sql::session_parse_mode().strict || !bounded_length(function, args, inputs)
        }
        _ => false,
    }
}

/// Whether the length a cast declares could be over 64 MiB, and is NULL then.
fn over_a_packet(function: &ScalarFunction) -> bool {
    matches!(
        function,
        ScalarFunction::DeclaredCast { target, characters: Some(length) }
            if u64::from(*length) * if *target == DataType::Binary { 1 } else { 4 } > 64 << 20
    )
}

/// Whether the length `REPEAT`, `LPAD` or `RPAD` is given is known, is not
/// negative and makes no text that could be over 16 MiB: `MySQL` declares
/// the column nullable otherwise.
fn bounded_length(function: &ScalarFunction, args: &[BoundExpr], inputs: &[Column]) -> bool {
    const WIDEST: u64 = 16 * 1024 * 1024;
    let ([text, length, ..], [written, ..]) = (args, inputs) else {
        return false;
    };
    let each = match text.data_type {
        _ if *function != ScalarFunction::Repeat => {
            if text.data_type == Some(DataType::Binary) {
                1
            } else {
                4
            }
        }
        Some(DataType::Utf8 | DataType::Binary) => u64::from(written.column_length),
        _ => u64::from(written.column_length) * 4,
    };
    pintail_sql::constant_unsigned(length)
        .is_some_and(|length| length.saturating_mul(each) <= WIDEST)
}

fn mysql80(facts: &SourceFacts) -> bool {
    facts
        .server_version
        .as_deref()
        .is_some_and(|version| version.starts_with("8.0."))
}

fn date_format_width(format: &str) -> u32 {
    let mut chars = format.chars();
    let mut width = 0u32;
    while let Some(ch) = chars.next() {
        width = width.saturating_add(if ch == '%' {
            match chars.next() {
                Some('M' | 'W') => 64,
                Some('D' | 'Y' | 'X' | 'x') => 4,
                Some('a' | 'b') => 32,
                Some('j') => 3,
                Some('r') => 11,
                Some('T') => 8,
                Some('f') => 6,
                Some('w' | '%') => 1,
                Some(_) => 2,
                None => 0,
            }
        } else {
            1
        });
    }
    width
}

/// The fixed decimal count an arithmetic operand brings to a DOUBLE result.
/// A number with a declared scale brings its scale, as does a bit aggregate
/// (0, even over bytes); a string brings none - a CHAR column reports 0
/// decimals, yet `a + 0` over it is an unfixed DOUBLE.
fn fixed_scale(expr: &BoundExpr, column: &Column, query: &BoundQuery) -> Option<u8> {
    if let BoundExprKind::Aggregate(slot) = &expr.kind
        && let Some(aggregate) = slot
            .checked_sub(query.group_by.len())
            .and_then(|index| query.aggregates.get(index))
        && matches!(
            aggregate.function,
            AggregateFunction::BitAnd | AggregateFunction::BitOr | AggregateFunction::BitXor
        )
    {
        return Some(0);
    }
    let numeric = integer(column)
        || matches!(
            column.coltype,
            ColumnType::MysqlTypeFloat
                | ColumnType::MysqlTypeDouble
                | ColumnType::MysqlTypeNewdecimal
        );
    (numeric && column.decimals < 31).then_some(column.decimals)
}

fn grouped_scalar(expr: &BoundExpr) -> bool {
    match &expr.kind {
        BoundExprKind::GroupKey(_) | BoundExprKind::Literal(_) => true,
        BoundExprKind::Scalar { args, .. } => args.iter().all(grouped_scalar),
        BoundExprKind::Binary { left, right, .. } => grouped_scalar(left) && grouped_scalar(right),
        _ => false,
    }
}

fn ordered_group(query: &BoundQuery) -> bool {
    let Some(from) = query.from.first() else {
        return false;
    };
    query.aggregates.iter().any(|aggregate| aggregate.distinct)
        || (!query.group_by.is_empty()
            && from.joins.is_empty()
            && !from.base.key_column_ids.is_empty()
            && query
                .group_by
                .iter()
                .zip(&from.base.key_column_ids)
                .all(|(expr, key)| {
                    matches!(&expr.kind, BoundExprKind::Column(column)
                    if column.column_id == *key && column.relation_name == from.base.relation_name)
                }))
}

/// The expression a column reference stands for when it reads a derived
/// table's projection, followed down through nested derived tables; a
/// base-table column stands for itself. Grouping materializes a computed
/// integer as INT in `MySQL` whether it is grouped where it is computed or
/// read back from a derived table first, while a stored column keeps its
/// declared type either way.
fn resolved_expr<'a>(expr: &'a BoundExpr, query: &'a BoundQuery) -> &'a BoundExpr {
    let BoundExprKind::Column(reference) = &expr.kind else {
        return expr;
    };
    for relation in query.from.iter().flat_map(|from| {
        std::iter::once(&from.base).chain(from.joins.iter().map(|join| &join.table))
    }) {
        if let Some(input) = &relation.input
            && relation
                .relation_name
                .eq_ignore_ascii_case(&reference.relation_name)
            && let Some(index) = relation
                .columns
                .iter()
                .position(|value| value.column_id == reference.column_id)
            && let Some(projection) = input.projection.get(index)
        {
            // A set operation stores its rows: the column is its own, not
            // what one branch computes.
            if united(input) {
                return expr;
            }
            return match projection.expr.kind {
                BoundExprKind::GroupKey(key) => input
                    .group_by
                    .get(key)
                    .map_or(&projection.expr, |grouped| resolved_expr(grouped, input)),
                _ => resolved_expr(&projection.expr, input),
            };
        }
    }
    expr
}

/// Whether `MySQL` materializes a derived table rather than merging it into
/// the outer query: grouping, aggregates, DISTINCT, windows, LIMIT and set
/// operations all prevent the merge.
fn materialized_derived(input: &BoundQuery) -> bool {
    !input.group_by.is_empty()
        || !input.aggregates.is_empty()
        || input.distinct
        || !input.windows.is_empty()
        || input.limit.is_some()
        || !input.union_all.is_empty()
        || !input.set_ops.is_empty()
}

/// Whether the binder wrote this set operation for `GROUP BY ... WITH
/// ROLLUP`, which is one grouped query in `MySQL`.
fn rollup(query: &BoundQuery) -> bool {
    query
        .projection
        .iter()
        .any(|item| item.name.starts_with("<rollup-"))
}

/// Whether `query` is a set operation the statement wrote.
fn united(query: &BoundQuery) -> bool {
    (!query.union_all.is_empty() || !query.set_ops.is_empty()) && !rollup(query)
}

/// The most digits, a sign counted among them, that a computed integer may
/// have for `MySQL` 8.4 to store it as an INT: every number they spell fits.
const STORED_INT_DIGITS: u32 = 9;

/// Whether `MySQL` stores the computed integer `expr`, presented as
/// `column`, as an INT when it copies the rows. It counts a sign for a
/// written number, which is presented here by its digits alone.
fn stored_as_int(column: &Column, expr: &BoundExpr) -> bool {
    let sign = u32::from(matches!(
        expr.kind,
        BoundExprKind::Literal(Value::Int64(0..) | Value::UInt64(_))
    ));
    integer(column) && column.column_length.saturating_add(sign) <= STORED_INT_DIGITS
}

/// Declares the integer `column` as `MySQL` declares a value it stores in
/// the rows of a window: an INT where its digits fit one, whatever `expr`
/// was, and a BIGINT otherwise.
fn stored_integer(column: &mut Column, expr: &BoundExpr) {
    if stored_as_int(column, expr) || column.coltype == ColumnType::MysqlTypeYear {
        column.coltype = ColumnType::MysqlTypeLong;
    } else if integer(column) {
        column.coltype = ColumnType::MysqlTypeLonglong;
    }
}

/// The grouping key `expr` reads, as a slot of either spelling.
fn key_of<'a>(expr: &BoundExpr, query: &'a BoundQuery) -> Option<&'a BoundExpr> {
    match &expr.kind {
        BoundExprKind::GroupKey(index) | BoundExprKind::Aggregate(index) => {
            query.group_by.get(*index)
        }
        _ => None,
    }
}

fn rollup_key(expr: &BoundExpr, query: &BoundQuery) -> bool {
    key_of(expr, query).is_some()
}

/// Whether `expr` hands on a table's own column, which keeps its declared
/// type where a computed integer is stored as INT.
fn stored_column(expr: &BoundExpr, query: &BoundQuery) -> bool {
    let read = key_of(expr, query).unwrap_or(expr);
    matches!(resolved_expr(read, query).kind, BoundExprKind::Column(_))
}

/// A key of `GROUP BY ... WITH ROLLUP` as `MySQL` stores it when it copies
/// the rollup's rows, to sort them or for the query around it: the key is an
/// expression there, NULL in the totals, so a short one is an INT whatever
/// the column was - a YEAR is INT UNSIGNED - and an INT itself a BIGINT
/// (measured against `MySQL` 8.4). A rollup sent as it is produced keeps the
/// column's type.
fn copied_rollup_key(column: &mut Column) {
    let year = column.coltype == ColumnType::MysqlTypeYear;
    if integer(column) && column.column_length > STORED_INT_DIGITS {
        column.coltype = ColumnType::MysqlTypeLonglong;
    } else if year || integer(column) {
        column.coltype = ColumnType::MysqlTypeLong;
        if year {
            // INT UNSIGNED, without YEAR's zero-filled display.
            let flags = column.colflags.bits() & !64;
            set_flags(column, flags);
        }
    }
}

fn group_key(column: &mut Column, expr: &BoundExpr) {
    if !matches!(expr.kind, BoundExprKind::Column(_)) {
        if column.character_set != 63 {
            column.decimals = 0;
        }
        if column.coltype == ColumnType::MysqlTypeLongBlob {
            column.coltype = ColumnType::MysqlTypeBlob;
            column.colflags |= ColumnFlags::from_bits(16);
        }
        // The grouping temporary table stores a short integer as INT; a
        // wider one - `id + 1`, NTILE - stays BIGINT.
        if stored_as_int(column, expr) {
            column.coltype = ColumnType::MysqlTypeLong;
            column.colflags.set(ColumnFlags::BINARY_FLAG, false);
        }
    }
    if !column.colflags.contains(ColumnFlags::NOT_NULL_FLAG) {
        column.colflags |= ColumnFlags::from_bits(32768);
    }
}

fn expression_precision(expr: &BoundExpr, column: &Column) -> u32 {
    if let BoundExprKind::Literal(Value::Int64(value)) = expr.kind {
        return u32::try_from(value.unsigned_abs().to_string().len()).unwrap_or(20);
    }
    precision(column)
}

fn precision(column: &Column) -> u32 {
    if integer(column) && column.column_length == 1 {
        return 1;
    }
    column
        .column_length
        .saturating_sub(u32::from(!unsigned(column)))
        .saturating_sub(u32::from(column.decimals > 0))
}

fn literal_i64(expr: &BoundExpr) -> Option<i64> {
    match &expr.kind {
        BoundExprKind::Literal(Value::Int64(value)) => Some(*value),
        BoundExprKind::Literal(Value::UInt64(value)) => i64::try_from(*value).ok(),
        _ => None,
    }
}

/// The width in a column type such as `int(8)`, which a server before
/// 8.0.19 reports.
fn display_width(fact: &pintail_sql::ColumnFacts) -> Option<u32> {
    fact.mysql_column_type
        .as_deref()?
        .split_once('(')
        .and_then(|(_, tail)| tail.split(')').next())
        .and_then(|width| width.parse::<u32>().ok())
}

/// What the source says `column` is. The width of an INT or a BIGINT is
/// left out: it shows a number, and holds back none that is longer, where
/// the lengths here say how many digits a value may have.
fn source_declaration(column: &mut Column, fact: &pintail_sql::ColumnFacts) {
    let declaration = fact.mysql_column_type.as_deref().unwrap_or_default();
    let kind = fact.mysql_data_type.as_deref().unwrap_or_default();
    let width = display_width(fact);
    let unsigned = declaration.contains("unsigned");
    let mut flags = u16::from(fact.nullable == Some(false)) | if unsigned { 32 } else { 0 };
    if fact.auto_increment {
        flags |= 512;
    }
    if fact.nullable == Some(false)
        && fact.default_value.is_none()
        && !fact.auto_increment
        && !fact.generated_stored
    {
        flags |= 4096;
    }
    if fact.extra.contains("on update") {
        flags |= 8192;
    }
    match kind {
        "year" => {
            column.column_length = 4;
            flags |= 32 | 64;
        }
        "tinyint" => column.column_length = width.unwrap_or(if unsigned { 3 } else { 4 }),
        "smallint" => column.column_length = width.unwrap_or(if unsigned { 5 } else { 6 }),
        "mediumint" => column.column_length = width.unwrap_or(if unsigned { 8 } else { 9 }),
        "int" | "integer" => column.column_length = if unsigned { 10 } else { 11 },
        "bigint" => column.column_length = 20,
        "float" | "double" | "real" => {
            if let Some((width, decimals)) = declaration
                .split_once('(')
                .and_then(|(_, tail)| tail.split(')').next())
                .and_then(|shape| shape.split_once(','))
                .and_then(|(width, decimals)| {
                    Some((
                        width.trim().parse::<u32>().ok()?,
                        decimals.trim().parse::<u8>().ok()?,
                    ))
                })
                && decimals <= 30
            {
                column.column_length = width;
                column.decimals = decimals;
            }
        }
        "varchar" | "char" => {
            column.column_length = width.unwrap_or(256).saturating_mul(4);
            if kind == "char" {
                column.coltype = ColumnType::MysqlTypeString;
            }
        }
        "enum" | "set" => {
            column.coltype = ColumnType::MysqlTypeString;
            let labels = pintail_types::declaration_labels(declaration, kind).unwrap_or_default();
            let length = if kind == "enum" {
                labels
                    .iter()
                    .map(|label| label.chars().count())
                    .max()
                    .unwrap_or(0)
            } else {
                labels
                    .iter()
                    .map(|label| label.chars().count())
                    .sum::<usize>()
                    + labels.len().saturating_sub(1)
            };
            column.column_length = u32::try_from(length).unwrap_or(u32::MAX).saturating_mul(4);
            flags |= if kind == "enum" { 256 } else { 2048 };
        }
        "datetime" | "date" | "time" => flags |= 128,
        "timestamp" => {
            column.coltype = ColumnType::MysqlTypeTimestamp;
            flags |= 128;
            // MySQL 8.4 marks a TIMESTAMP column with TIMESTAMP_FLAG only when
            // it initializes or updates itself - DEFAULT CURRENT_TIMESTAMP or
            // ON UPDATE - not every TIMESTAMP (measured against the server).
            let initializes = fact.default_value.as_deref().is_some_and(|default| {
                default
                    .to_ascii_uppercase()
                    .starts_with("CURRENT_TIMESTAMP")
            });
            if initializes || fact.extra.contains("on update") {
                flags |= 1024;
            }
        }
        "json" => {
            flags |= 128 | 16;
            column.character_set = 63;
            column.column_length = u32::MAX;
        }
        _ => {}
    }
    if matches!(kind, "varchar" | "char" | "enum" | "set" | "json") {
        column.decimals = 0;
    }
    set_flags(column, flags);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_projection_keeps_wire_type_and_numeric_expression_does_not() {
        use pintail_catalog::{DatabaseEntry, DatabaseId, TableEntry, TableId};
        use pintail_types::{Column as SchemaColumn, TableSchema};

        let schema = TableSchema::new(
            1,
            vec![SchemaColumn::new(0, "flags", DataType::UInt64, false).with_bit_width(Some(16))],
        )
        .unwrap();
        let catalog = CatalogSnapshot::new([DatabaseEntry::new(
            DatabaseId::new(1),
            "sample",
            [TableEntry::new(
                TableId::new(1),
                "flags_table",
                schema,
                pintail_catalog::TableStatistics::default(),
            )
            .unwrap()],
        )
        .unwrap()])
        .unwrap();
        let statement =
            pintail_sql::parse_statement("SELECT flags, flags + 0 FROM flags_table").unwrap();
        let query = pintail_sql::Binder::new(&catalog, Some("sample"))
            .bind(&statement)
            .unwrap();
        let fields = columns(&query, &catalog, &SourceFacts::default());
        assert_eq!(
            (
                fields[0].coltype,
                fields[0].column_length,
                fields[0].character_set
            ),
            (ColumnType::MysqlTypeBit, 16, 63)
        );
        assert_ne!(fields[1].coltype, ColumnType::MysqlTypeBit);
    }

    #[test]
    fn if_and_case_over_bit_values_stay_bit_and_the_merging_functions_do_not() {
        use pintail_catalog::{DatabaseEntry, DatabaseId, TableEntry, TableId};
        use pintail_types::{Column as SchemaColumn, TableSchema};

        let schema = TableSchema::new(
            1,
            vec![
                SchemaColumn::new(0, "narrow", DataType::UInt64, true).with_bit_width(Some(8)),
                SchemaColumn::new(1, "wide", DataType::UInt64, true).with_bit_width(Some(16)),
                SchemaColumn::new(2, "n", DataType::Int64, true),
                SchemaColumn::new(3, "u", DataType::UInt32, true),
            ],
        )
        .unwrap();
        let catalog = CatalogSnapshot::new([DatabaseEntry::new(
            DatabaseId::new(1),
            "sample",
            [TableEntry::new(
                TableId::new(1),
                "flags_table",
                schema,
                pintail_catalog::TableStatistics::default(),
            )
            .unwrap()],
        )
        .unwrap()])
        .unwrap();
        let statement = pintail_sql::parse_statement(
            "SELECT IF(n > 1, narrow, narrow), CASE WHEN n > 1 THEN narrow END, \
             CASE n WHEN 1 THEN narrow WHEN 2 THEN wide ELSE narrow END, \
             COALESCE(narrow, narrow), IFNULL(narrow, wide), \
             IF(n > 1, narrow, n), CASE WHEN n > 1 THEN n ELSE wide END, \
             IF(n > 1, narrow, u) \
             FROM flags_table",
        )
        .unwrap();
        let query = pintail_sql::Binder::new(&catalog, Some("sample"))
            .bind(&statement)
            .unwrap();
        let fields = columns(&query, &catalog, &SourceFacts::default());
        // Chosen as they are, BIT values stay BIT, as wide as the widest.
        for (index, width) in [(0, 8), (1, 8), (2, 16)] {
            assert_eq!(
                (fields[index].coltype, fields[index].column_length),
                (ColumnType::MysqlTypeBit, width),
                "item {index}"
            );
        }
        // Merged, or chosen beside a value of another type, they do not.
        for (index, field) in fields.iter().enumerate().take(8).skip(3) {
            assert_ne!(field.coltype, ColumnType::MysqlTypeBit, "item {index}");
        }
        // Beside another type the BIT value is its bytes, so the result is
        // a string and not the number.
        for (index, item) in query.projection.iter().enumerate().take(7).skip(5) {
            assert!(
                matches!(item.expr.data_type, Some(DataType::Utf8 | DataType::Binary)),
                "item {index}: {:?}",
                item.expr.data_type
            );
        }
        // An unsigned integer is the one companion it stays a number beside.
        assert!(
            !matches!(
                query.projection[7].expr.data_type,
                Some(DataType::Utf8 | DataType::Binary)
            ),
            "{:?}",
            query.projection[7].expr.data_type
        );
    }

    #[test]
    fn spatial_and_text_carried_temporal_declarations_survive_binding() {
        use pintail_catalog::{DatabaseEntry, DatabaseId, TableEntry, TableId};
        use pintail_types::{Column as SchemaColumn, TableSchema};
        let schema = TableSchema::new(
            1,
            vec![
                SchemaColumn::new(0, "location", DataType::Binary, false).with_geometry(true),
                SchemaColumn::new(1, "at", DataType::DateTime64 { fsp: 6 }, true),
            ],
        )
        .unwrap();
        let catalog = CatalogSnapshot::new([DatabaseEntry::new(
            DatabaseId::new(1),
            "sample",
            [TableEntry::new(
                TableId::new(1),
                "markers",
                schema,
                pintail_catalog::TableStatistics::default(),
            )
            .unwrap()],
        )
        .unwrap()])
        .unwrap();
        let statement = pintail_sql::parse_statement(
            "SELECT location, HEX(location), SEC_TO_TIME(3661), CONVERT_TZ(at, '+00:00', '+05:30') FROM markers"
        ).unwrap();
        let query = pintail_sql::Binder::new(&catalog, Some("sample"))
            .bind(&statement)
            .unwrap();
        let fields = columns(&query, &catalog, &SourceFacts::default());
        assert_eq!(
            (fields[0].coltype, fields[0].character_set),
            (ColumnType::MysqlTypeGeometry, 63)
        );
        assert_eq!(
            (fields[1].coltype, fields[1].column_length),
            (ColumnType::MysqlTypeLongBlob, u32::MAX)
        );
        assert_eq!(
            (
                fields[2].coltype,
                fields[2].character_set,
                fields[2].decimals
            ),
            (ColumnType::MysqlTypeTime, 63, 0)
        );
        assert_eq!(
            (
                fields[3].coltype,
                fields[3].character_set,
                fields[3].decimals
            ),
            (ColumnType::MysqlTypeDatetime, 63, 6)
        );
    }

    #[test]
    fn source_version_controls_year_and_group_concat_declarations() {
        let catalog = CatalogSnapshot::new([]).unwrap();
        for (version, year_width, unsigned_year, concat_width) in
            [("8.0.46", 5, false, 16384), ("8.4.8", 4, true, 65536)]
        {
            let facts = SourceFacts {
                server_version: Some(version.to_owned()),
                ..SourceFacts::default()
            };
            let statement =
                pintail_sql::parse_statement("SELECT YEAR('2025-01-02'), GROUP_CONCAT('x')")
                    .unwrap();
            let query = pintail_sql::Binder::new(&catalog, None)
                .bind(&statement)
                .unwrap();
            let fields = columns(&query, &catalog, &facts);
            assert_eq!(fields[0].column_length, year_width);
            assert_eq!(
                fields[0].colflags.contains(ColumnFlags::UNSIGNED_FLAG),
                unsigned_year
            );
            assert_eq!(fields[1].column_length, concat_width);
        }
    }

    #[test]
    fn declared_decimal_scale_and_temporal_precision_survive_binding() {
        let catalog = CatalogSnapshot::new([]).unwrap();
        let statement = pintail_sql::parse_statement("SELECT CAST(1 AS DECIMAL(18,4)), CAST('2024-01-02 03:04:05.123456' AS DATETIME(6)), COUNT(*)").unwrap();
        let query = pintail_sql::Binder::new(&catalog, None)
            .bind(&statement)
            .unwrap();
        let fields = columns(&query, &catalog, &SourceFacts::default());
        assert_eq!(
            (
                fields[0].coltype,
                fields[0].decimals,
                fields[0].column_length
            ),
            (ColumnType::MysqlTypeNewdecimal, 4, 20)
        );
        assert_eq!(
            (fields[1].coltype, fields[1].decimals),
            (ColumnType::MysqlTypeDatetime, 6)
        );
        assert!(fields[2].colflags.contains(ColumnFlags::NOT_NULL_FLAG));
        assert!(!fields[2].colflags.contains(ColumnFlags::UNSIGNED_FLAG));
    }
    /// `MySQL` prints `PI()` as 3.141593: its column carries six decimals. An
    /// expression over it is a plain double again.
    #[test]
    fn pi_is_declared_with_six_decimals() {
        let catalog = CatalogSnapshot::new([]).unwrap();
        let statement = pintail_sql::parse_statement("SELECT PI(), DEGREES(PI())").unwrap();
        let query = pintail_sql::Binder::new(&catalog, None)
            .bind(&statement)
            .unwrap();
        let fields = columns(&query, &catalog, &SourceFacts::default());
        assert_eq!(
            (fields[0].coltype, fields[0].decimals),
            (ColumnType::MysqlTypeDouble, 6)
        );
        assert_eq!(fields[1].decimals, 31);
    }
    /// An integer expression grouped on is materialized in the `MySQL` grouping
    /// temporary table as INT, and keeps that type when an outer query reads
    /// it back through a derived table or groups on it there (measured
    /// against `MySQL` 8.4: `YEAR(...)` as a grouping key reads as LONG).
    #[test]
    fn a_grouped_integer_expression_reads_as_int_through_a_derived_table() {
        use pintail_catalog::{DatabaseEntry, DatabaseId, TableEntry, TableId};
        use pintail_types::{Column as SchemaColumn, TableSchema};
        let schema = TableSchema::new(
            1,
            vec![
                SchemaColumn::new(0, "id", DataType::Int64, false),
                SchemaColumn::new(1, "at", DataType::DateTime64 { fsp: 0 }, false),
            ],
        )
        .unwrap();
        let catalog = CatalogSnapshot::new([DatabaseEntry::new(
            DatabaseId::new(1),
            "sample",
            [TableEntry::new(
                TableId::new(1),
                "sales",
                schema,
                pintail_catalog::TableStatistics::default(),
            )
            .unwrap()
            .with_key_columns([0])
            .unwrap()],
        )
        .unwrap()])
        .unwrap();
        let types = |sql: &str| {
            let statement = pintail_sql::parse_statement(sql).unwrap();
            let query = pintail_sql::Binder::new(&catalog, Some("sample"))
                .bind(&statement)
                .unwrap();
            columns(&query, &catalog, &SourceFacts::default())
                .into_iter()
                .map(|column| column.coltype)
                .collect::<Vec<_>>()
        };
        let inner = "SELECT s.id, YEAR(CONVERT_TZ(s.at, '+00:00', '+09:30')) AS year, \
                     MONTH(CONVERT_TZ(s.at, '+00:00', '+09:30')) AS month, COUNT(*) AS n \
                     FROM sales s JOIN sales o ON o.id = s.id GROUP BY s.id, year, month";
        assert_eq!(
            types(&format!("SELECT t.year, t.month FROM ({inner}) t")),
            vec![ColumnType::MysqlTypeLong, ColumnType::MysqlTypeLong],
            "grouped inside the derived table"
        );
        assert_eq!(
            types(
                "SELECT t.year, COUNT(*) FROM (SELECT YEAR(CONVERT_TZ(at, '+00:00', '+09:30')) \
                 AS year FROM sales) t GROUP BY t.year"
            )[0],
            ColumnType::MysqlTypeLong,
            "grouped on outside it"
        );
        assert_eq!(
            types(
                "SELECT t.w, COUNT(*) FROM (SELECT NTILE(4) OVER (ORDER BY id) AS w FROM sales) t \
                 GROUP BY t.w"
            )[0],
            ColumnType::MysqlTypeLonglong,
            "a BIGINT-wide integer stays BIGINT when grouped"
        );
        assert_eq!(
            types("SELECT t.id FROM (SELECT id, COUNT(*) AS n FROM sales GROUP BY id) t")[0],
            ColumnType::MysqlTypeLonglong,
            "a stored BIGINT keeps its type through a grouped derived table"
        );
        assert_eq!(
            types("SELECT t.y FROM (SELECT YEAR(at) AS y FROM sales) t")[0],
            ColumnType::MysqlTypeLonglong,
            "a merged derived table keeps the computed type"
        );
    }

    /// `(SELECT SUM(..) ..)` in a select list is declared as the SUM is
    /// (measured against `MySQL` 8.4: DECIMAL, 24 wide for a comparison's
    /// 0/1; COUNT stays BIGINT, 21 wide), correlated or not.
    #[test]
    fn a_scalar_subquery_presents_its_aggregate_as_the_aggregate_itself() {
        use pintail_catalog::{DatabaseEntry, DatabaseId, TableEntry, TableId};
        use pintail_types::{Column as SchemaColumn, TableSchema};
        let schema = TableSchema::new(
            1,
            vec![
                SchemaColumn::new(0, "id", DataType::Int64, false),
                SchemaColumn::new(1, "bin", DataType::Int64, true),
            ],
        )
        .unwrap();
        let catalog = CatalogSnapshot::new([DatabaseEntry::new(
            DatabaseId::new(1),
            "sample",
            [TableEntry::new(
                TableId::new(1),
                "crates",
                schema,
                pintail_catalog::TableStatistics::default(),
            )
            .unwrap()
            .with_key_columns([0])
            .unwrap()],
        )
        .unwrap()])
        .unwrap();
        let statement = pintail_sql::parse_statement(
            "SELECT (SELECT SUM(i.bin = 3) FROM crates i WHERE i.id = c.id) AS matched, \
             (SELECT COUNT(*) FROM crates i WHERE i.bin = c.bin) AS peers, \
             (SELECT SUM(i.bin = 3) FROM crates i) AS everywhere \
             FROM crates c",
        )
        .unwrap();
        let query = pintail_sql::Binder::new(&catalog, Some("sample"))
            .bind(&statement)
            .unwrap();
        let shown = columns(&query, &catalog, &SourceFacts::default())
            .into_iter()
            .map(|column| (column.coltype, column.column_length, column.decimals))
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            vec![
                (ColumnType::MysqlTypeNewdecimal, 24, 0),
                (ColumnType::MysqlTypeLonglong, 21, 0),
                (ColumnType::MysqlTypeNewdecimal, 24, 0),
            ]
        );
    }

    /// The type byte, the unsigned flag and the width of each column of
    /// `sql` over one table of every integer width, large enough that a
    /// grouped join of it folds before the join.
    fn declared(sql: &str) -> Vec<(ColumnType, bool, u32)> {
        declared_on("8.4.13", sql)
    }

    /// [`declared`], of a source of `version`.
    fn declared_on(version: &str, sql: &str) -> Vec<(ColumnType, bool, u32)> {
        use pintail_catalog::{DatabaseEntry, DatabaseId, TableEntry, TableId};
        use pintail_types::{Column as SchemaColumn, TableSchema};
        let typed = [
            ("id", DataType::Int64, "bigint"),
            ("s8", DataType::Int8, "tinyint"),
            ("s16", DataType::Int16, "smallint"),
            ("s32", DataType::Int32, "int"),
            ("s64", DataType::Int64, "bigint"),
            ("u8", DataType::UInt8, "tinyint unsigned"),
            ("u16", DataType::UInt16, "smallint unsigned"),
            ("u24", DataType::UInt32, "mediumint unsigned"),
            ("old_u32", DataType::UInt32, "int(8) unsigned"),
            ("old_s64", DataType::Int64, "bigint(5)"),
            (
                "n",
                DataType::Decimal {
                    precision: 10,
                    scale: 2,
                },
                "decimal(10,2)",
            ),
            ("u32", DataType::UInt32, "int unsigned"),
            ("u64", DataType::UInt64, "bigint unsigned"),
            ("y", DataType::Year, "year"),
            ("b8", DataType::UInt64, "bit(8)"),
            ("b64", DataType::UInt64, "bit(64)"),
            ("f", DataType::Float32, "float"),
            ("v", DataType::Utf8, "varchar(20)"),
        ];
        let schema = TableSchema::new(
            1,
            typed
                .iter()
                .enumerate()
                .map(|(index, (name, data_type, _))| {
                    let bits = name.strip_prefix('b').and_then(|bits| bits.parse().ok());
                    SchemaColumn::new(u32::try_from(index).unwrap(), *name, *data_type, index > 0)
                        .with_bit_width(bits)
                })
                .collect(),
        )
        .unwrap();
        let catalog = CatalogSnapshot::new([DatabaseEntry::new(
            DatabaseId::new(1),
            "sample",
            [TableEntry::new(
                TableId::new(1),
                "widths",
                schema,
                pintail_catalog::TableStatistics::with_row_count(100_000),
            )
            .unwrap()
            .with_key_columns([0])
            .unwrap()],
        )
        .unwrap()])
        .unwrap();
        let facts = SourceFacts {
            columns: typed
                .iter()
                .map(|(name, _, declaration)| pintail_sql::ColumnFacts {
                    database: "sample".into(),
                    table: "widths".into(),
                    column: (*name).into(),
                    mysql_data_type: declaration.split(' ').next().map(str::to_owned),
                    mysql_column_type: Some((*declaration).into()),
                    nullable: Some(*name != "id"),
                    ..Default::default()
                })
                .collect(),
            server_version: Some(version.to_owned()),
            ..Default::default()
        };
        let statement = pintail_sql::parse_statement(sql).unwrap();
        let query = pintail_sql::Binder::new(&catalog, Some("sample"))
            .bind(&statement)
            .unwrap();
        let visible = query.projection.len() - query.hidden_sort_columns;
        columns(&query, &catalog, &facts)
            .into_iter()
            .take(visible)
            .map(|column| {
                (
                    column.coltype,
                    column.colflags.contains(ColumnFlags::UNSIGNED_FLAG),
                    column.column_length,
                )
            })
            .collect()
    }

    /// Measured against `MySQL` 8.4 for every pair, in both orders. A
    /// MEDIUMINT result is declared INT here. The declaration decides how a
    /// prepared statement's rows are encoded, so one narrower than its
    /// values, or an integer one over DECIMAL values, corrupts them.
    #[test]
    fn a_set_operation_declares_the_type_that_holds_both_signs() {
        use ColumnType::{
            MysqlTypeLong as Int, MysqlTypeLonglong as Big, MysqlTypeNewdecimal as Dec,
            MysqlTypeShort as Small, MysqlTypeTiny as Tiny,
        };
        for (left, right, expected) in [
            ("s8", "u8", (Small, false, 4)),
            ("s8", "u16", (Int, false, 5)),
            ("s8", "u24", (Int, false, 8)),
            ("s8", "u32", (Big, false, 10)),
            ("s8", "u64", (Dec, false, 21)),
            ("s16", "u8", (Small, false, 6)),
            ("s16", "u16", (Int, false, 6)),
            ("s16", "u32", (Big, false, 10)),
            ("s32", "u8", (Int, false, 11)),
            ("s32", "u24", (Int, false, 11)),
            ("s32", "u32", (Big, false, 11)),
            ("s32", "u64", (Dec, false, 21)),
            ("s64", "u32", (Big, false, 20)),
            ("s64", "u64", (Dec, false, 21)),
            ("s8", "y", (Tiny, false, 4)),
            ("u8", "y", (Tiny, true, 4)),
            ("u8", "u16", (Small, true, 5)),
            ("u64", "0", (Dec, false, 21)),
            ("u64", "-1", (Dec, false, 21)),
            ("u8", "0", (Big, false, 3)),
            ("s32", "1.5", (Dec, false, 13)),
            ("u64", "1.5", (Dec, false, 23)),
        ] {
            for (first, second) in [(left, right), (right, left)] {
                for operator in ["UNION ALL", "INTERSECT"] {
                    let sql = format!(
                        "SELECT {first} AS x FROM widths {operator} SELECT {second} FROM widths"
                    );
                    assert_eq!(declared(&sql), [expected], "{sql}");
                    for tail in ["", " GROUP BY x"] {
                        let sql = format!("SELECT x FROM ({sql}) d{tail}");
                        assert_eq!(declared(&sql), [expected], "{sql}");
                    }
                }
            }
        }
    }

    /// A prepared statement sends as many bytes as the declaration says, so
    /// it has to hold every value the expression can give. Types as `MySQL`
    /// 8.4 declares them; a server before 8.0.19 reports display widths, and
    /// an INT(8) or BIGINT(5) is no narrower for its own.
    #[test]
    fn a_declaration_holds_every_value_of_its_column() {
        use ColumnType::{
            MysqlTypeLong as Int, MysqlTypeLonglong as Big, MysqlTypeNewdecimal as Dec,
            MysqlTypeTiny as Tiny,
        };
        for (sql, expected) in [
            ("SELECT IFNULL(s8, 300) FROM widths", (Big, false)),
            ("SELECT COALESCE(s8, NULL, 0) FROM widths", (Big, false)),
            ("SELECT IFNULL(s32, 5000000000) FROM widths", (Big, false)),
            ("SELECT IFNULL(u32, s8) FROM widths", (Big, false)),
            ("SELECT IFNULL(s8, s32) FROM widths", (Int, false)),
            ("SELECT IFNULL(s64, u64) FROM widths", (Dec, false)),
            ("SELECT GREATEST(s8, u32) FROM widths", (Big, false)),
            ("SELECT NULLIF(s8, 300) FROM widths", (Tiny, false)),
            ("SELECT MAX(IFNULL(s8, 300)) FROM widths", (Big, false)),
            (
                "SELECT LAG(s8, 1, 300) OVER (ORDER BY id) FROM widths",
                (Int, false),
            ),
            (
                "SELECT LAG(s32, 1, 5000000000) OVER (ORDER BY id) FROM widths",
                (Big, false),
            ),
            (
                "SELECT old_u32 FROM widths UNION ALL SELECT s8 FROM widths",
                (Big, false),
            ),
            (
                "SELECT old_s64 FROM widths GROUP BY old_s64 WITH ROLLUP ORDER BY old_s64",
                (Big, false),
            ),
            (
                "SELECT k FROM (SELECT DISTINCT 9999999999 AS k FROM widths) d",
                (Big, false),
            ),
            (
                "SELECT k FROM (SELECT DISTINCT 99999999 AS k FROM widths) d",
                (Int, false),
            ),
            ("SELECT u32 + u32 AS k FROM widths GROUP BY k", (Big, true)),
            (
                "SELECT old_s64 + 0 AS k FROM widths GROUP BY k",
                (Big, false),
            ),
            (
                "SELECT IFNULL(old_s64, 0) AS k FROM widths GROUP BY k",
                (Big, false),
            ),
            (
                "SELECT LAG(old_s64, 1, 0) OVER (ORDER BY id) FROM widths",
                (Big, false),
            ),
        ] {
            let (coltype, unsigned, _) = declared(sql)[0];
            assert_eq!((coltype, unsigned), expected, "{sql}");
        }
        assert_eq!(declared("SELECT old_s64 FROM widths"), [(Big, false, 5)]);
    }

    /// A MEDIUMINT UNSIGNED fits an INT beside any signed type up to INT.
    #[test]
    fn a_mediumint_beside_a_signed_integer_is_an_int() {
        for sql in [
            "SELECT IFNULL(u24, s8) FROM widths",
            "SELECT COALESCE(u24, NULL, s16) FROM widths",
            "SELECT x FROM (SELECT u24 AS x FROM widths) d UNION ALL SELECT s8 FROM widths",
            "SELECT MIN(u24) FROM widths UNION ALL SELECT s8 FROM widths",
        ] {
            let (coltype, unsigned, _) = declared(sql)[0];
            assert_eq!(
                (coltype, unsigned),
                (ColumnType::MysqlTypeLong, false),
                "{sql}"
            );
        }
    }

    /// `MySQL` stores the rows a window answers over, a short integer as an
    /// INT and any other as a BIGINT, and the default is one of the values.
    #[test]
    fn a_window_declares_its_default_too() {
        use ColumnType::{
            MysqlTypeLong as Int, MysqlTypeLonglong as Big, MysqlTypeNewdecimal as Dec,
        };
        for (call, expected) in [
            ("LAG(s8)", (Int, false)),
            ("LAG(y)", (Int, true)),
            ("LAG(s32)", (Big, false)),
            ("FIRST_VALUE(u32)", (Big, true)),
            ("MAX(s8)", (Int, false)),
            ("MIN(s32)", (Big, false)),
            ("LAG(s8, 1, s8)", (Int, false)),
            ("LAG(s8, 1, s64)", (Big, false)),
            ("LEAD(u8, 1, u64)", (Big, true)),
            ("LAG(s8, 1, u64)", (Dec, false)),
            ("LAG(s32, 1, 1.5)", (Dec, false)),
            ("LAG(u8, 1, n)", (Dec, false)),
            ("LAG(n, 1, s64)", (Dec, false)),
        ] {
            let sql = format!("SELECT {call} OVER (ORDER BY id) FROM widths");
            let (coltype, unsigned, _) = declared(&sql)[0];
            assert_eq!((coltype, unsigned), expected, "{sql}");
        }
    }

    /// A BIT is a number in the rows a window stores, its own bytes where
    /// one value is handed on as it is, and a string beside a string.
    #[test]
    fn a_bit_is_declared_by_what_stands_beside_it() {
        use ColumnType::{
            MysqlTypeBit as Bit, MysqlTypeDouble as Double, MysqlTypeLong as Int,
            MysqlTypeLonglong as Big, MysqlTypeNewdecimal as Dec, MysqlTypeVarString as Text,
        };
        for (item, expected) in [
            ("LAG(b8) OVER (ORDER BY id)", Int),
            ("LAG(b8, 1, b64) OVER (ORDER BY id)", Big),
            ("LAG(u8, 1, b64) OVER (ORDER BY id)", Big),
            ("LAG(b8, 1, 300) OVER (ORDER BY id)", Dec),
            ("LAG(b8, 1, 'x') OVER (ORDER BY id)", Text),
            ("LAG(f, 1, b8) OVER (ORDER BY id)", Double),
            ("MIN(b8) OVER (ORDER BY id)", Int),
            ("MIN(b8)", Bit),
            ("NULLIF(b8, 5)", Bit),
            ("DISTINCT NULLIF(b8, 5)", Big),
            ("IFNULL(b8, v)", Text),
            ("GREATEST(v, b8)", Text),
            ("IF(id = 1, b8, v)", Text),
            ("IF(id = 1, b8, y)", Big),
            ("IFNULL(f, b8)", Double),
            ("IF(id = 1, f, b8)", Double),
        ] {
            let sql = format!("SELECT {item} FROM widths");
            assert_eq!(declared(&sql)[0].0, expected, "{sql}");
        }
        assert_eq!(
            declared("SELECT f FROM widths UNION ALL SELECT b8 FROM widths")[0].0,
            Double
        );
    }

    /// A value past the signed range has nowhere to go in a signed BIGINT.
    #[test]
    fn an_unsigned_value_is_declared_unsigned() {
        for (sql, expected) in [
            ("SELECT u64 + 1 FROM widths", true),
            ("SELECT 0 + u64 FROM widths", true),
            ("SELECT u64 * 1 FROM widths", true),
            ("SELECT u64 - 0 FROM widths", true),
            ("SELECT u8 - u8 FROM widths", true),
            ("SELECT u8 - 5 FROM widths", true),
            ("SELECT 5 - u8 FROM widths", true),
            ("SELECT LENGTH(v) - u8 FROM widths", true),
            ("SELECT COUNT(*) + u8 FROM widths GROUP BY u8", true),
            ("SELECT id - 5 FROM widths", false),
            ("SELECT ANY_VALUE(u8) FROM widths GROUP BY id", true),
            ("SELECT ANY_VALUE(u64) FROM widths GROUP BY id", true),
            (
                "WITH RECURSIVE c AS (SELECT u64 AS n FROM widths UNION ALL \
                 SELECT n FROM c WHERE n < 0) SELECT n FROM c",
                true,
            ),
        ] {
            assert_eq!(declared(sql)[0].1, expected, "{sql}");
        }
        let mode = pintail_sql::ParseMode {
            no_unsigned_subtraction: true,
            ..pintail_sql::ParseMode::default()
        };
        pintail_sql::with_parse_mode(mode, || {
            assert!(!declared("SELECT u8 - u8 FROM widths")[0].1);
        });
    }

    /// Whether a difference of two of it is declared UNSIGNED, and so
    /// refused below zero, measured against `MySQL` 8.0 and 8.4.
    #[test]
    fn a_difference_has_a_sign_where_mysql_gives_it_one() {
        // Whether it is unsigned on 8.0, and on 8.4.
        for (sides, unsigned) in [
            ("YEAR(v)", (false, true)),
            ("CAST(v AS YEAR)", (false, true)),
            ("EXTRACT(YEAR FROM v)", (false, false)),
            ("y", (true, true)),
            ("u8", (true, true)),
            ("(SELECT MAX(u8) FROM widths)", (true, true)),
            ("IF(id = 1, u8, u16)", (true, true)),
            ("CRC32(v)", (true, true)),
            ("INET_ATON(v)", (true, true)),
            ("LENGTH(v)", (false, false)),
            ("CHAR_LENGTH(v)", (false, false)),
            ("LOCATE('a', v)", (false, false)),
            ("INSTR(v, 'a')", (false, false)),
            ("FIND_IN_SET(v, 'a')", (false, false)),
            ("FIELD(v, 'a')", (false, false)),
            ("ASCII(v)", (false, false)),
            ("ORD(v)", (false, false)),
            ("BIT_COUNT(u64)", (false, false)),
            ("REGEXP_INSTR(v, 'a')", (false, false)),
            ("YEARWEEK(v)", (false, false)),
            ("DATEDIFF(v, v)", (false, false)),
            ("COUNT(*)", (false, false)),
            ("MAX(LENGTH(v))", (false, false)),
        ] {
            let sql = format!("SELECT {sides} - {sides} FROM widths");
            for (version, unsigned) in [("8.0.46", unsigned.0), ("8.4.13", unsigned.1)] {
                let column = declared_on(version, &sql)[0];
                assert_eq!(
                    (column.0, column.1),
                    (ColumnType::MysqlTypeLonglong, unsigned),
                    "{sql} on {version}"
                );
            }
        }
    }

    /// A difference of unsigned columns beside a BIGINT UNSIGNED is computed
    /// as DECIMAL, and is a BIGINT UNSIGNED column in `MySQL` all the same.
    #[test]
    fn an_unsigned_difference_beside_a_bigint_unsigned_is_one() {
        for sql in [
            "SELECT IF(id = 1, u8 - u16, u64) FROM widths",
            "SELECT CASE id WHEN 1 THEN u64 ELSE u8 - u16 END FROM widths",
            "SELECT COALESCE(u8 - u16, u64) FROM widths",
            "SELECT u8 - u16 FROM widths UNION ALL SELECT u64 FROM widths",
            "SELECT u64 FROM widths EXCEPT SELECT u8 - u16 FROM widths",
        ] {
            let column = declared(sql)[0];
            assert_eq!(
                (column.0, column.1),
                (ColumnType::MysqlTypeLonglong, true),
                "{sql}"
            );
        }
    }

    /// `COUNT` is BIGINT in `MySQL` 8.4, never unsigned, and stays so where
    /// a large grouped join is folded before it joins and the partial counts
    /// are added up.
    #[test]
    fn a_count_is_a_signed_bigint_wherever_it_is_folded() {
        let count = (ColumnType::MysqlTypeLonglong, false, 21);
        for sql in [
            "SELECT COUNT(*) FROM widths",
            "SELECT COUNT(b.s32) FROM widths a JOIN widths b ON a.s64 = b.s64 GROUP BY a.s64",
            "SELECT n FROM (SELECT COUNT(b.s32) AS n FROM widths a \
             JOIN widths b ON a.s64 = b.s64 GROUP BY a.s64) d",
            "SELECT IF(COUNT(*) > 1, COUNT(*), 0) FROM widths",
            "SELECT ROUND(COUNT(*)) FROM widths",
            "SELECT (SELECT COUNT(*) FROM widths)",
            "SELECT COUNT(*) FROM widths UNION ALL SELECT 0",
            "SELECT COUNT(*) FROM widths UNION ALL SELECT s64 FROM widths",
        ] {
            assert_eq!(declared(sql), [count], "{sql}");
        }
        assert_eq!(
            declared(
                "SELECT SUM(b.s32) FROM widths a JOIN widths b ON a.s64 = b.s64 GROUP BY a.s64"
            )[0]
            .0,
            ColumnType::MysqlTypeNewdecimal,
            "a written SUM keeps its DECIMAL"
        );
    }

    /// Measured against `MySQL` 8.4: a rollup's key keeps its column's type
    /// when the rollup is sent as it is produced, and is an INT once its
    /// rows are copied, to sort them or for a query around it.
    #[test]
    fn a_rollup_key_is_an_int_once_the_rows_are_copied() {
        use ColumnType::{
            MysqlTypeLong as Int, MysqlTypeLonglong as Big, MysqlTypeTiny as Tiny,
            MysqlTypeYear as Year,
        };
        for (sql, expected) in [
            (
                "SELECT y FROM widths GROUP BY y WITH ROLLUP",
                (Year, true, 4),
            ),
            (
                "SELECT y FROM widths GROUP BY y WITH ROLLUP ORDER BY y",
                (Int, true, 4),
            ),
            (
                "SELECT k FROM (SELECT y AS k FROM widths GROUP BY y WITH ROLLUP) d",
                (Int, true, 4),
            ),
            (
                "SELECT k FROM (SELECT y AS k FROM widths GROUP BY y) d",
                (Year, true, 4),
            ),
            (
                "SELECT k FROM (SELECT s8, MAX(y) AS k FROM widths GROUP BY s8 WITH ROLLUP) d",
                (Year, true, 4),
            ),
            (
                "SELECT s8 FROM widths GROUP BY s8 WITH ROLLUP",
                (Tiny, false, 4),
            ),
            (
                "SELECT s8 FROM widths GROUP BY s8 WITH ROLLUP ORDER BY s8",
                (Int, false, 4),
            ),
            (
                "SELECT s64 FROM widths GROUP BY s64 WITH ROLLUP ORDER BY s64",
                (Big, false, 20),
            ),
            (
                "SELECT x FROM (SELECT DISTINCT u8 AS x FROM widths) d",
                (Tiny, true, 3),
            ),
        ] {
            assert_eq!(declared(sql), [expected], "{sql}");
        }
    }

    #[test]
    fn widened_set_branches_and_grouped_derived_text_present_as_mysql_does() {
        use pintail_catalog::{DatabaseEntry, DatabaseId, TableEntry, TableId};
        use pintail_types::{Column as SchemaColumn, TableSchema};
        let accounts =
            TableSchema::new(1, vec![SchemaColumn::new(0, "id", DataType::UInt32, false)]).unwrap();
        let events = TableSchema::new(
            1,
            vec![
                SchemaColumn::new(0, "id", DataType::UInt64, false),
                SchemaColumn::new(1, "account_id", DataType::UInt64, false),
                SchemaColumn::new(2, "kind", DataType::Utf8, false),
                SchemaColumn::new(
                    3,
                    "amount",
                    DataType::Decimal {
                        precision: 12,
                        scale: 2,
                    },
                    false,
                ),
            ],
        )
        .unwrap();
        let table = |id, name, schema| {
            TableEntry::new(
                TableId::new(id),
                name,
                schema,
                pintail_catalog::TableStatistics::default(),
            )
            .unwrap()
            .with_key_columns([0])
            .unwrap()
        };
        let catalog = CatalogSnapshot::new([DatabaseEntry::new(
            DatabaseId::new(1),
            "sample",
            [table(1, "accounts", accounts), table(2, "events", events)],
        )
        .unwrap()])
        .unwrap();
        let first = |sql: &str| {
            let statement = pintail_sql::parse_statement(sql).unwrap();
            let query = pintail_sql::Binder::new(&catalog, Some("sample"))
                .bind(&statement)
                .unwrap();
            let column = columns(&query, &catalog, &SourceFacts::default()).remove(0);
            (column.coltype, column.decimals)
        };
        // Measured against MySQL 8.4: an INT branch widened by a BIGINT one
        // is BIGINT, whichever set operator joins them.
        for operator in ["UNION ALL", "UNION", "INTERSECT", "EXCEPT"] {
            assert_eq!(
                first(&format!(
                    "SELECT id FROM accounts {operator} SELECT account_id FROM events"
                ))
                .0,
                ColumnType::MysqlTypeLonglong,
                "{operator}"
            );
        }
        assert_eq!(
            first(
                "SELECT kind FROM (SELECT CAST(kind AS CHAR) AS kind, SUM(amount) AS total \
                 FROM events GROUP BY kind) t"
            ),
            (ColumnType::MysqlTypeVarString, 0),
            "a grouped derived table stores its text without decimals"
        );
    }
}
