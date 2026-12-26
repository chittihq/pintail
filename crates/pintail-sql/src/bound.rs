use std::cell::RefCell;

use pintail_catalog::{DatabaseId, TableId};
use pintail_types::{DataType, Value};

/// The default text collation.
pub const DEFAULT_TEXT_COLLATION: &str = "utf8mb4_0900_ai_ci";

/// The relation a row constructor's `IN (subquery)` reads its members
/// through: the derived table over the subquery that names its columns.
pub const ROW_MEMBERS_RELATION: &str = "<row-members>";

/// The older `MySQL` 5.x default, which most existing schemas still carry
/// because a table keeps whatever collation it was created with.
///
pub const GENERAL_CI_TEXT_COLLATION: &str = "utf8mb4_general_ci";

/// Collations the executor can compare.
///
/// A query may use one of them, not a mixture: `general_ci` and
/// `0900_ai_ci` disagree about trailing spaces and about every character
/// above the BMP, so a comparison spanning both has two defensible answers
/// and no way to choose. `MySQL` resolves that by coercibility rules; until
/// those are implemented, refusing is the honest option, because the failure
/// mode of guessing is a wrong answer rather than an error.
/// The collation `MySQL` gives every string produced by the JSON functions,
/// regardless of session or argument collations - measured live.
/// The internal per-key "collation" name that routes a sort, group, or
/// distinct key through `MySQL`'s JSON comparison ladder instead of a text
/// collation. Not a `MySQL` collation name; user-written `COLLATE` clauses
/// are validated against real names before this can ever be seen.
pub const JSON_TEXT_COLLATION: &str = "json";

pub const BIN_TEXT_COLLATION: &str = "utf8mb4_bin";

/// UCA 4.0.0, which a schema created before `MySQL` 8 names explicitly
/// rather than inheriting. It expands and ignores where `general_ci` does
/// neither, so it is its own profile and not an alias for one.
pub const UNICODE_CI_TEXT_COLLATION: &str = "utf8mb4_unicode_ci";
pub const AS_CS_TEXT_COLLATION: &str = "utf8mb4_0900_as_cs";
pub const SUPPORTED_TEXT_COLLATIONS: [&str; 13] = [
    DEFAULT_TEXT_COLLATION,
    AS_CS_TEXT_COLLATION,
    GENERAL_CI_TEXT_COLLATION,
    UNICODE_CI_TEXT_COLLATION,
    BIN_TEXT_COLLATION,
    "latin1_swedish_ci",
    "latin1_bin",
    "tis620_thai_ci",
    "tis620_bin",
    "latin2_general_ci",
    "latin2_bin",
    "koi8r_general_ci",
    "koi8r_bin",
];
const MIXED_COLLATION_PREFIX: &str = "mixed:";

/// The supported collation a comparison under `name` follows, if any.
///
/// utf8mb3 holds only characters of the basic plane, and over those its
/// `general_ci`, `unicode_ci` and `bin` collations weigh every character exactly
/// as their utf8mb4 twins do - so a legacy `utf8` column compares as the
/// twin rather than being refused.
#[must_use]
pub fn comparison_collation(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let twin = lower
        .strip_prefix("utf8mb3_")
        .or_else(|| lower.strip_prefix("utf8_"))
        .or_else(|| lower.strip_prefix("ucs2_"))
        .or_else(|| lower.strip_prefix("utf16_"))
        .or_else(|| lower.strip_prefix("utf16le_"))
        .or_else(|| lower.strip_prefix("utf32_"))
        .filter(|rest| matches!(*rest, "general_ci" | "unicode_ci" | "bin"))
        .map(|rest| format!("utf8mb4_{rest}"));
    let wanted = twin.as_deref().unwrap_or(&lower);
    SUPPORTED_TEXT_COLLATIONS
        .into_iter()
        .find(|supported| *supported == wanted)
}

/// The one collation several column collations meeting in one operation
/// resolve to, when `MySQL` resolves them at all.
///
/// Columns sit on one coercibility rung, so `MySQL` decides by charset first
/// and collation second, measured against 8.4:
///
/// - Across charsets the wider one wins outright, whatever collation the
///   narrower side carries: utf8mb4 over utf8mb3, either over a single-byte
///   charset. Two single-byte charsets have no winner.
/// - Within one charset a binary-sort collation beats a case-insensitive one;
///   two different non-binary collations have no winner.
///
/// `MySQL` folds an argument list pairwise left to right, so three
/// collations can resolve in one order and fail in another. This accepts
/// only mixtures whose answer cannot depend on order: after the charset
/// step, at most one non-binary collation beside at most one binary one.
///
/// Replicated text is stored decoded, so comparing a narrower column's
/// values under the winner's rules is what `MySQL` does after converting
/// them.
#[must_use]
pub fn aggregate_column_collations(collations: &[String]) -> Option<String> {
    fn charset(collation: &str) -> (u8, String) {
        let lower = collation.to_ascii_lowercase();
        let charset = lower.split('_').next().unwrap_or_default().to_owned();
        let rank = match charset.as_str() {
            "utf8mb4" => 3,
            "utf8mb3" | "utf8" => 2,
            "ucs2" | "utf16" | "utf16le" | "utf32" => 0,
            _ => 1,
        };
        let charset = if charset == "utf8" {
            "utf8mb3".to_owned()
        } else {
            charset
        };
        (rank, charset)
    }
    let normalized = |collation: &String| {
        let lower = collation.to_ascii_lowercase();
        lower
            .strip_prefix("utf8_")
            .map_or_else(|| lower.clone(), |rest| format!("utf8mb3_{rest}"))
    };
    let top = collations.iter().map(|c| charset(c).0).max()?;
    if top == 0 {
        return None;
    }
    let mut winners: Vec<String> = collations
        .iter()
        .filter(|collation| charset(collation).0 == top)
        .map(normalized)
        .collect();
    winners.sort_unstable();
    winners.dedup();
    let mut charsets: Vec<String> = winners.iter().map(|c| charset(c).1).collect();
    charsets.dedup();
    if charsets.len() != 1 {
        return None;
    }
    let (binary, other): (Vec<&String>, Vec<&String>) = winners
        .iter()
        .partition(|collation| collation.ends_with("_bin"));
    match (binary.as_slice(), other.as_slice()) {
        ([only], [] | [_]) | ([], [only]) => Some((*only).clone()),
        _ => None,
    }
}

/// A table made unambiguous against one catalog snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundTable {
    /// Stable source database ID.
    pub database_id: DatabaseId,
    /// Stable physical table ID.
    pub table_id: TableId,
    /// Source database spelling.
    pub database_name: String,
    /// Source table spelling.
    pub table_name: String,
    /// Query-visible relation name, including any alias.
    pub relation_name: String,
    /// Catalog schema version used while binding.
    pub schema_version: u32,
    /// Columns visible through this relation.
    pub columns: Vec<BoundColumn>,
    /// Exact catalog row count, when available.
    pub row_count: Option<u64>,
    /// Best-effort row-count estimate (exact when known); used only for
    /// planning guards, never to answer queries.
    pub estimated_rows: Option<u64>,
    /// Stable columns that produce the physical storage key.
    pub key_column_ids: Vec<u32>,
    /// Per-column statistics from the table's stored data, for planning
    /// only.
    pub column_statistics: Option<pintail_catalog::LazyColumnStatistics>,
    /// Bound input for a derived table or common table expression.
    ///
    /// Catalog-backed tables leave this empty and become storage scans. It
    /// is shared: a query holds each of its tables in its FROM list and in
    /// its table list, and a table read through a name is in every query
    /// that reads it, so a copy at each would double a chain of them with
    /// every step.
    pub input: Option<std::sync::Arc<BoundQuery>>,
    /// Whether `input` is a `LATERAL` derived table reading columns of the
    /// relations to its left in the same FROM clause. Those references are
    /// bound as outer columns; the table is evaluated once per distinct
    /// tuple of them rather than once for the statement.
    pub lateral: bool,
    /// The table function whose rows this relation is, for a `JSON_TABLE`.
    ///
    /// Such a relation carries a placeholder `input` naming its own columns,
    /// so everything that asks "is this a stored table" answers no; its rows
    /// come from this description and never from that query.
    pub json_table: Option<std::sync::Arc<BoundJsonTable>>,
}

/// A bound `JSON_TABLE(document, path COLUMNS (...))`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundJsonTable {
    /// The document. It may read columns of relations written before the
    /// table function in the same `FROM`; it never reads an enclosing query.
    pub document: BoundExpr,
    /// The path whose matches are the rows.
    pub path: String,
    /// The column list as written, nested lists included.
    pub columns: Vec<JsonTableColumn>,
    /// How many columns a row has across every nesting level.
    pub width: usize,
}

/// One entry of a `JSON_TABLE` column list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JsonTableColumn {
    /// `name FOR ORDINALITY`: the 1-based position of the row among the
    /// matches of the path that owns the list.
    Ordinality {
        /// Position of the column in a row.
        output: usize,
    },
    /// `name type PATH path [ON EMPTY] [ON ERROR]`.
    Value {
        /// Position of the column in a row.
        output: usize,
        /// The column's name, for error messages.
        name: String,
        /// What the matched value is stored as.
        target: JsonTableType,
        /// Path evaluated against the row's value.
        path: String,
        /// What a path with no match yields.
        on_empty: JsonTableFallback,
        /// What a value that cannot be stored yields.
        on_error: JsonTableFallback,
    },
    /// `name type EXISTS PATH path`: 1 when the path has a match, else 0.
    Exists {
        /// Position of the column in a row.
        output: usize,
        /// The column's name, for error messages.
        name: String,
        /// What the 1 or 0 is stored as.
        target: JsonTableType,
        /// Path evaluated against the row's value.
        path: String,
    },
    /// `NESTED [PATH] path COLUMNS (...)`: one row per match of `path`
    /// under the row's value, beside the row's own columns.
    Nested {
        /// Path evaluated against the row's value.
        path: String,
        /// The nested column list.
        columns: Vec<Self>,
    },
}

/// What a `JSON_TABLE` column yields in place of a value it does not have.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JsonTableFallback {
    /// `NULL ON ...`, which is also what an absent clause means.
    Null,
    /// `ERROR ON ...`: the statement fails.
    Error,
    /// `DEFAULT 'json' ON ...`: the JSON text, stored as a value would be.
    Default(String),
}

/// The declared type of a `JSON_TABLE` column, as far as storing a JSON
/// value into it needs to know.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JsonTableType {
    /// An integer type with its inclusive range.
    Integer {
        /// Smallest value: zero for an unsigned type.
        min: i64,
        /// Largest value.
        max: u64,
    },
    /// `DECIMAL(precision, scale)`.
    Decimal {
        /// Total digits.
        precision: u8,
        /// Fraction digits.
        scale: u8,
    },
    /// Single-precision `FLOAT`.
    Float,
    /// `DOUBLE`.
    Double,
    /// A character type and what it holds at most.
    Text {
        /// Characters, for `CHAR(n)` and `VARCHAR(n)`.
        max_chars: Option<u64>,
        /// Bytes, for the `TEXT` family.
        max_bytes: Option<u64>,
    },
    /// `JSON`: the matched value as a document.
    Json,
    /// `DATE`.
    Date,
    /// `DATETIME(fsp)`.
    DateTime {
        /// Fractional-second digits.
        fsp: u8,
    },
}

impl JsonTableType {
    /// The engine type a column of this declared type carries.
    #[must_use]
    pub const fn data_type(self) -> DataType {
        match self {
            Self::Integer { min: 0, max } => match max {
                0..=0xff => DataType::UInt8,
                0x100..=0xffff => DataType::UInt16,
                0x1_0000..=0xffff_ffff => DataType::UInt32,
                _ => DataType::UInt64,
            },
            Self::Integer { max, .. } => match max {
                0..=0x7f => DataType::Int8,
                0x80..=0x7fff => DataType::Int16,
                0x8000..=0x7fff_ffff => DataType::Int32,
                _ => DataType::Int64,
            },
            Self::Decimal { precision, scale } => DataType::Decimal { precision, scale },
            Self::Float => DataType::Float32,
            Self::Double => DataType::Float64,
            Self::Text { .. } => DataType::Utf8,
            Self::Json => DataType::Json,
            Self::Date => DataType::Date32,
            Self::DateTime { fsp } => DataType::DateTime64 { fsp },
        }
    }
}

/// A column made unambiguous against one catalog snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent source-column facts
pub struct BoundColumn {
    /// Stable source database ID.
    pub database_id: DatabaseId,
    /// Stable physical table ID.
    pub table_id: TableId,
    /// Stable physical column ID.
    pub column_id: u32,
    /// Query-visible relation name.
    pub relation_name: String,
    /// Source column spelling.
    pub name: String,
    /// Logical scalar type.
    pub data_type: DataType,
    /// Whether the value can be `NULL`.
    pub nullable: bool,
    /// Source text collation, preserved through derived layouts. `None` is a
    /// non-text value or a synthetic expression using the connection default.
    pub collation: Option<String>,
    /// Declared ENUM labels in declaration order, when the source column is
    /// an ENUM. `MySQL` compares an ENUM to a string constant by the
    /// constant's declared ordinal, and the binder is the only layer that
    /// still knows both the column's declaration and which side of a
    /// comparison is the constant.
    pub enum_labels: Option<std::sync::Arc<Vec<String>>>,
    /// Whether the source column is a spatial type; the wire advertises
    /// `MYSQL_TYPE_GEOMETRY` for it so clients decode as `MySQL` does.
    pub geometry: bool,
    /// Whether the source column is a `TIMESTAMP`; drives the wire type byte.
    pub timestamp: bool,
    /// Declared BINARY/VARBINARY bytes, including empty/all-NULL inputs.
    pub binary_width: Option<u32>,
    /// Source BIT width for binary string consumers.
    pub bit_width: Option<u8>,
    /// Declared fractional digits of a floating source column.
    pub float_decimals: Option<u8>,
    /// Whether this reference resolves in an enclosing query scope rather
    /// than the query that owns the expression. Dependent execution replaces
    /// it with the current outer-row value before compiling the inner plan.
    pub outer: bool,
    /// How many query scopes out of the query being bound this column is
    /// declared: zero for its own FROM clause, one for the query around
    /// it. Name resolution reads it, to prefer the nearest scope that
    /// declares a name; nothing after binding does.
    pub scope_depth: u8,
    /// Consumed as the right side of a `USING`/`NATURAL` join: hidden from
    /// unqualified name resolution and unqualified `*`, still reachable
    /// through a qualified reference.
    pub using_shadowed: bool,
    /// Whether the source column is a SET. Its values carry the member mask
    /// the way an ENUM's carry their position, and the binder has to know
    /// where `MySQL` hands one on as plain text.
    pub declared_set: bool,
}

/// A fully name-resolved and type-checked scalar expression.
#[derive(Debug, Eq, PartialEq)]
pub struct BoundExpr {
    /// Expression operation and operands.
    pub kind: BoundExprKind,
    /// Logical scalar type, or `None` for an untyped `NULL` literal.
    pub data_type: Option<DataType>,
    /// Whether evaluating the expression can produce `NULL`.
    pub nullable: bool,
}

/// Every part of a bound statement holds expressions, so a copy of any of
/// them is looked at here.
impl Clone for BoundExpr {
    fn clone(&self) -> Self {
        crate::planning::check();
        Self {
            kind: self.kind.clone(),
            data_type: self.data_type,
            nullable: self.nullable,
        }
    }
}

/// Collects the collations one COMPARED expression contributes, applying the
/// coercibility ladder: a JSON-text producer that brings no column collation
/// of its own contributes `utf8mb4_bin` - so `DISTINCT` and `ORDER BY` over
/// JSON results dedupe and order case-sensitively, as `MySQL` does. (The
/// grouping path resolves per-key via `text_collation`, which already carries
/// the ladder; this is the query-level resolution `Distinct` consumes.)
fn collect_comparison_collations(expr: &BoundExpr, collations: &mut Vec<String>) {
    let before = collations.len();
    expr.collect_source_collations(collations);
    if collations.len() == before && expr.reads_json_text() {
        collations.push(BIN_TEXT_COLLATION.to_owned());
    }
}

std::thread_local! {
    /// The connection's collation, installed per statement by the wire
    /// session. `MySQL` collates otherwise-unconstrained comparisons - two
    /// literals - under the CONNECTION collation, and clients disagree about
    /// it: the mysql CLI negotiates `utf8mb4_0900_ai_ci` (NO PAD) while
    /// mysql2 negotiates a PAD SPACE collation, so `'x' = 'x   '` genuinely
    /// answers differently per client. Absent, the server default applies.
    static SESSION_DEFAULT_COLLATION: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

std::thread_local! {
    /// The zone a source `TIMESTAMP` column reads in, installed per statement;
    /// `None` reads the stored UTC values as they are.
    static SESSION_TIMESTAMP_ZONE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Installs the zone source `TIMESTAMP` columns read in for the current
/// thread's statement, or `None` to read them as stored (UTC).
pub fn set_session_timestamp_zone(zone: Option<&str>) {
    SESSION_TIMESTAMP_ZONE.with(|cell| *cell.borrow_mut() = zone.map(str::to_owned));
}

/// The zone installed by [`set_session_timestamp_zone`].
#[must_use]
pub fn session_timestamp_zone() -> Option<String> {
    SESSION_TIMESTAMP_ZONE.with(|cell| cell.borrow().clone())
}

fn binary_branch_width(args: &[BoundExpr]) -> Option<u32> {
    args.iter().try_fold(0, |maximum, argument| {
        let width = if matches!(argument.kind, BoundExprKind::Literal(Value::Null)) {
            0
        } else {
            argument.binary_width()?
        };
        Some(maximum.max(width))
    })
}

/// The fraction digits a negated date or time shows: it is a double read
/// from the temporal's number, and keeps the digits that number has.
/// `None` for any other negated double.
fn negated_temporal_decimals(operand: &BoundExpr, aggregates: &[BoundAggregate]) -> Option<u8> {
    let BoundExprKind::Scalar {
        function: ScalarFunction::Cast(DataType::Float64),
        args,
    } = &operand.kind
    else {
        return None;
    };
    let number = args.first()?;
    let read_from_temporal = matches!(
        number.data_type,
        Some(DataType::Int64 | DataType::Decimal { .. })
    ) && matches!(
        &number.kind,
        BoundExprKind::Scalar {
            function: ScalarFunction::Cast(_),
            ..
        }
    );
    read_from_temporal
        .then(|| number.numeric_decimals(aggregates))
        .flatten()
}

impl BoundExpr {
    /// Fractional digits used by numeric comparison; absent for unrestricted floats.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per expression kind
    pub fn numeric_decimals(&self, aggregates: &[BoundAggregate]) -> Option<u8> {
        match &self.kind {
            BoundExprKind::Column(column)
                if matches!(column.data_type, DataType::Float32 | DataType::Float64) =>
            {
                column.float_decimals
            }
            BoundExprKind::Aggregate(index) => {
                let aggregate = aggregates.get(*index)?;
                match aggregate.function {
                    AggregateFunction::Count
                    | AggregateFunction::BitAnd
                    | AggregateFunction::BitOr
                    | AggregateFunction::BitXor => Some(0),
                    AggregateFunction::Sum
                    | AggregateFunction::Minimum
                    | AggregateFunction::Maximum
                    | AggregateFunction::AnyValue => {
                        aggregate.expr.as_ref()?.numeric_decimals(aggregates)
                    }
                    AggregateFunction::Average => Some(
                        aggregate
                            .expr
                            .as_ref()?
                            .numeric_decimals(aggregates)?
                            .saturating_add(crate::session_div_precision_increment())
                            .min(30),
                    ),
                    _ => None,
                }
            }
            BoundExprKind::Scalar {
                function: ScalarFunction::Pi,
                ..
            } => Some(6),
            BoundExprKind::Unary {
                op: UnaryOp::Minus,
                expr,
            } if self.data_type == Some(DataType::Float64) => {
                negated_temporal_decimals(expr, aggregates)
            }
            BoundExprKind::Binary { op, left, right }
                if matches!(
                    op,
                    BinaryOp::Add
                        | BinaryOp::Subtract
                        | BinaryOp::Multiply
                        | BinaryOp::Divide
                        | BinaryOp::Modulo
                ) =>
            {
                let left = left.numeric_decimals(aggregates)?;
                let right = right.numeric_decimals(aggregates)?;
                Some(if *op == BinaryOp::Divide {
                    left.saturating_add(crate::session_div_precision_increment())
                        .min(30)
                } else {
                    left.max(right)
                })
            }
            BoundExprKind::Scalar {
                function: ScalarFunction::If,
                args,
            } => Some(
                args[1]
                    .numeric_decimals(aggregates)?
                    .max(args[2].numeric_decimals(aggregates)?),
            ),
            BoundExprKind::Scalar {
                function: ScalarFunction::Coalesce,
                args,
            } => args.iter().try_fold(0, |scale, arg| {
                Some(scale.max(arg.numeric_decimals(aggregates)?))
            }),
            BoundExprKind::Scalar {
                function: ScalarFunction::Round { .. },
                args,
            } => {
                args[0].numeric_decimals(aggregates)?;
                match args.get(1).map(|arg| &arg.kind) {
                    None => Some(0),
                    Some(BoundExprKind::Literal(Value::Int64(value))) => {
                        Some(u8::try_from((*value).clamp(0, 30)).ok()?)
                    }
                    Some(BoundExprKind::Literal(Value::UInt64(value))) => {
                        Some(u8::try_from((*value).min(30)).ok()?)
                    }
                    _ => None,
                }
            }
            _ => match self.data_type {
                Some(DataType::Decimal { scale, .. }) => Some(scale),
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
                    | DataType::Year,
                ) => Some(0),
                _ => None,
            },
        }
    }

    /// Whether this calls a function that answers anew for each row (see
    /// [`ScalarFunction::draws_per_row`]). A rewrite that evaluates an
    /// expression for fewer rows, or other ones, than the statement wrote it
    /// for changes such an answer.
    #[must_use]
    pub fn draws_per_row(&self) -> bool {
        match &self.kind {
            BoundExprKind::Scalar { function, args } => {
                function.draws_per_row() || args.iter().any(Self::draws_per_row)
            }
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => expr.draws_per_row(),
            BoundExprKind::Binary { left, right, .. } => {
                left.draws_per_row() || right.draws_per_row()
            }
            _ => false,
        }
    }

    /// Source BIT identity survives direct projections without changing numeric use.
    #[must_use]
    pub fn bit_width(&self) -> Option<u8> {
        match &self.kind {
            BoundExprKind::Column(column) => column.bit_width,
            // IF and CASE choose one of their values as it is, so over BIT
            // values alone the result is a BIT, as wide as the widest. (The
            // functions that compare or merge - COALESCE, IFNULL, LEAST,
            // GREATEST - answer a number.)
            BoundExprKind::Scalar {
                function: ScalarFunction::If,
                args,
            } => {
                let mut widths = args
                    .iter()
                    .skip(1)
                    .filter(|value| value.data_type.is_some())
                    .map(Self::bit_width);
                let first = widths.next()??;
                widths.try_fold(first, |widest, width| Some(widest.max(width?)))
            }
            // NULLIF answers its first value as it is.
            BoundExprKind::Scalar {
                function: ScalarFunction::NullIf,
                args,
            } => args.first()?.bit_width(),
            _ => None,
        }
    }

    /// Maximum binary result bytes when the declaration determines them.
    #[must_use]
    pub fn binary_width(&self) -> Option<u32> {
        if self.data_type != Some(DataType::Binary) {
            return None;
        }
        match &self.kind {
            BoundExprKind::Column(column) => column.binary_width,
            BoundExprKind::Binary { left, .. } => left.binary_width(),
            BoundExprKind::Literal(Value::Binary(bytes)) => u32::try_from(bytes.len()).ok(),
            BoundExprKind::Scalar {
                function:
                    ScalarFunction::DeclaredCast {
                        target: DataType::Binary,
                        characters: Some(width),
                    },
                ..
            } => Some(*width),
            BoundExprKind::Scalar {
                function:
                    ScalarFunction::Collate { .. }
                    | ScalarFunction::TextCharset(_, _)
                    | ScalarFunction::Cast(DataType::Binary)
                    | ScalarFunction::BitNot,
                args,
            } => args.first()?.binary_width(),
            BoundExprKind::Scalar {
                function: ScalarFunction::Lpad | ScalarFunction::Rpad,
                args,
            } => match &args.get(1)?.kind {
                BoundExprKind::Literal(Value::UInt64(width)) => {
                    Some(u32::try_from(*width).unwrap_or(u32::MAX))
                }
                BoundExprKind::Literal(Value::Int64(width)) => {
                    Some(u32::try_from(*width).unwrap_or(u32::MAX))
                }
                _ => None,
            },
            BoundExprKind::Scalar {
                function: ScalarFunction::If,
                args,
            } => binary_branch_width(&args[1..]),
            BoundExprKind::Scalar {
                function: ScalarFunction::Coalesce,
                args,
            } => binary_branch_width(args),
            _ => None,
        }
    }

    /// A reference to `column`. A source `TIMESTAMP` column reads in the
    /// session's time zone when one is installed, as `MySQL` converts it on
    /// retrieval, so filters, grouping and functions all see the session's
    /// values.
    #[must_use]
    pub fn column(column: BoundColumn) -> Self {
        crate::planning::check();
        let data_type = Some(column.data_type);
        let nullable = column.nullable;
        let zone = column.timestamp.then(session_timestamp_zone).flatten();
        let reference = Self {
            data_type,
            nullable,
            kind: BoundExprKind::Column(column),
        };
        match zone {
            Some(zone) => Self {
                data_type,
                nullable,
                kind: BoundExprKind::Scalar {
                    function: ScalarFunction::SessionTimestamp,
                    args: vec![
                        reference,
                        Self {
                            data_type: Some(DataType::Utf8),
                            nullable: false,
                            kind: BoundExprKind::Literal(Value::Utf8(zone)),
                        },
                    ],
                },
            },
            None => reference,
        }
    }

    /// The key this expression sorts and groups by. A session-zone reading
    /// of a `TIMESTAMP` column is ordered and grouped by the instant the
    /// column stores, as `MySQL` orders it: in the hour a zone repeats when
    /// its clocks go back, two instants read as the same wall clock and the
    /// reading alone would order them by that.
    #[must_use]
    pub fn instant_key(self) -> Self {
        match self.session_timestamp_source() {
            Some(source) if matches!(source.kind, BoundExprKind::Column(_)) => source.clone(),
            _ => self,
        }
    }

    /// The column a session-zone reading wraps, when this is one.
    #[must_use]
    pub fn session_timestamp_source(&self) -> Option<&Self> {
        match &self.kind {
            BoundExprKind::Scalar {
                function: ScalarFunction::SessionTimestamp,
                args,
            } => args.first(),
            _ => None,
        }
    }

    /// Whether this reads a source `TIMESTAMP` column as it is: bare, or
    /// through its session-zone reading.
    #[must_use]
    pub fn is_source_timestamp(&self) -> bool {
        match (&self.kind, self.session_timestamp_source()) {
            (_, Some(source)) => source.is_source_timestamp(),
            (BoundExprKind::Column(column), None) => column.timestamp,
            _ => false,
        }
    }
}

std::thread_local! {
    /// The statement's database, which `MySQL` names in an expression it
    /// prints into a diagnostic.
    static SESSION_DATABASE_NAME: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Installs the database a diagnostic's column names are qualified with,
/// for the current thread's statement.
pub fn set_session_database_name(name: Option<&str>) {
    SESSION_DATABASE_NAME.with(|cell| *cell.borrow_mut() = name.map(str::to_owned));
}

impl BinaryOp {
    /// Whether the answer can be NULL though no operand is: nothing is
    /// divided by zero.
    #[must_use]
    pub const fn answers_null(self) -> bool {
        matches!(self, Self::Divide | Self::IntegerDivide | Self::Modulo)
    }
}

impl BoundExpr {
    /// `MySQL`'s out-of-range error for this expression - `BIGINT UNSIGNED
    /// value is out of range in '(cast(0 as unsigned) - 1)'` - when its type
    /// and shape are ones `MySQL`'s wording is known for.
    #[must_use]
    pub fn out_of_range_message(&self) -> Option<String> {
        // The integer read names the range it reads into and the
        // computation it read.
        if let BoundExprKind::Unary {
            op: UnaryOp::IntegerRead,
            expr,
        } = &self.kind
        {
            return expr.within_message("BIGINT");
        }
        self.within_message(match self.data_type? {
            DataType::UInt64 => "BIGINT UNSIGNED",
            DataType::Int64 => "BIGINT",
            DataType::Float64 => "DOUBLE",
            DataType::Decimal { .. } => "DECIMAL",
            _ => return None,
        })
    }

    fn within_message(&self, value_type: &str) -> Option<String> {
        let mut message = format!("{value_type} value is out of range in '");
        self.write_diagnostic(&mut message)?;
        message.push('\'');
        message.truncate(message.floor_char_boundary(MESSAGE_BYTES));
        Some(message)
    }

    /// Writes the expression as `MySQL` prints it into a diagnostic, for
    /// columns, numeric literals, arithmetic, unary minus, ABS, EXP, POW and
    /// CAST. It ends where the message is full: each operation of a long sum
    /// has a message of its own.
    fn write_diagnostic(&self, message: &mut String) -> Option<()> {
        if message.len() >= MESSAGE_BYTES {
            return Some(());
        }
        match &self.kind {
            BoundExprKind::Column(column) => {
                SESSION_DATABASE_NAME.with(|cell| {
                    if let Some(database) = cell.borrow().as_ref() {
                        message.extend(["`", database.as_str(), "`."]);
                    }
                });
                message.extend([
                    "`",
                    column.relation_name.as_str(),
                    "`.`",
                    column.name.as_str(),
                    "`",
                ]);
            }
            BoundExprKind::Literal(value) => {
                let (negative, digits) = match value {
                    Value::Int64(number) => (*number < 0, number.unsigned_abs().to_string()),
                    Value::UInt64(number) => (false, number.to_string()),
                    Value::Utf8(text)
                        if matches!(self.data_type, Some(DataType::Decimal { .. })) =>
                    {
                        text.strip_prefix('-')
                            .map_or((false, text.clone()), |digits| (true, digits.to_owned()))
                    }
                    Value::Null => (false, "NULL".to_owned()),
                    // As written where it was written with an exponent.
                    Value::Float64(number) => {
                        let magnitude = number.get().abs();
                        (number.get() < 0.0, format!("{magnitude:e}"))
                    }
                    _ => return None,
                };
                // A negative literal is a minus applied to a number.
                if negative {
                    message.extend(["-(", &digits, ")"]);
                } else {
                    message.push_str(&digits);
                }
            }
            BoundExprKind::Unary {
                op: UnaryOp::Minus,
                expr,
            } => {
                message.push_str("-(");
                expr.write_diagnostic(message)?;
                message.push(')');
            }
            BoundExprKind::Binary { op, left, right } => {
                let operator = match op {
                    BinaryOp::Add => " + ",
                    BinaryOp::Subtract => " - ",
                    BinaryOp::Multiply => " * ",
                    BinaryOp::Divide => " / ",
                    BinaryOp::IntegerDivide => " DIV ",
                    BinaryOp::Modulo => " % ",
                    _ => return None,
                };
                message.push('(');
                left.write_diagnostic(message)?;
                message.push_str(operator);
                right.write_diagnostic(message)?;
                message.push(')');
            }
            BoundExprKind::Scalar { function, args } => {
                let (name, end) = match function {
                    ScalarFunction::Abs { .. } => ("abs(", ")".to_owned()),
                    ScalarFunction::Exp => ("exp(", ")".to_owned()),
                    ScalarFunction::Power => ("pow(", ")".to_owned()),
                    ScalarFunction::Cast(target) | ScalarFunction::DeclaredCast { target, .. }
                        if args.len() == 1 =>
                    {
                        let end = match target {
                            DataType::UInt64 => " as unsigned)".to_owned(),
                            DataType::Int64 => " as signed)".to_owned(),
                            DataType::Float64 => " as double)".to_owned(),
                            DataType::Decimal { precision, scale } => {
                                format!(" as decimal({precision},{scale}))")
                            }
                            _ => return None,
                        };
                        ("cast(", end)
                    }
                    _ => return None,
                };
                message.push_str(name);
                for (index, argument) in args.iter().enumerate() {
                    if index > 0 {
                        message.push(',');
                    }
                    argument.write_diagnostic(message)?;
                }
                message.push_str(&end);
            }
            _ => return None,
        }
        Some(())
    }
}

/// The bytes of an error's text `MySQL` sends at most.
const MESSAGE_BYTES: usize = 511;

thread_local! {
    static SESSION_DIV_PRECISION_INCREMENT: std::cell::Cell<u8> =
        const { std::cell::Cell::new(DEFAULT_DIV_PRECISION_INCREMENT) };
}

/// `MySQL`'s default `div_precision_increment`: division and `AVG` widen the
/// dividend's scale by this many fraction digits.
pub const DEFAULT_DIV_PRECISION_INCREMENT: u8 = 4;

/// Installs the connection's `div_precision_increment` for the current
/// thread's statement, or restores the default with `None`. `MySQL` accepts
/// 0 to 30.
pub fn set_session_div_precision_increment(increment: Option<u8>) {
    SESSION_DIV_PRECISION_INCREMENT
        .with(|cell| cell.set(increment.unwrap_or(DEFAULT_DIV_PRECISION_INCREMENT).min(30)));
}

thread_local! {
    static SESSION_SELECT_LIMIT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Installs the connection's `sql_select_limit` for the current thread's
/// statement, or clears it with `None`: the most rows a top-level SELECT
/// without its own LIMIT returns.
pub fn set_session_select_limit(limit: Option<u64>) {
    SESSION_SELECT_LIMIT.with(|cell| cell.set(limit));
}

/// The row limit a top-level SELECT without its own LIMIT takes on this thread.
#[must_use]
pub fn session_select_limit() -> Option<u64> {
    SESSION_SELECT_LIMIT.with(std::cell::Cell::get)
}

/// The fraction digits division and `AVG` add on this thread's statement.
#[must_use]
pub fn session_div_precision_increment() -> u8 {
    SESSION_DIV_PRECISION_INCREMENT.with(std::cell::Cell::get)
}

/// Installs the connection's default collation for the current thread's
/// statement, or clears it with `None`.
pub fn set_session_default_collation(collation: Option<&'static str>) {
    SESSION_DEFAULT_COLLATION.with(|cell| cell.set(collation));
}

/// The collation an unconstrained text comparison uses: the connection's,
/// when a session installed one, otherwise the server default.
#[must_use]
pub fn session_default_collation() -> &'static str {
    SESSION_DEFAULT_COLLATION
        .with(std::cell::Cell::get)
        .unwrap_or(DEFAULT_TEXT_COLLATION)
}

/// One of the executable text collations, by name.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NamedCollation {
    /// `latin1_swedish_ci`.
    Latin1SwedishCi,
    /// `latin1_bin`.
    Latin1Bin,
    /// Central European single-byte case-insensitive weights.
    Latin2GeneralCi,
    /// Central European encoded byte order.
    Latin2Bin,
    /// Thai encoded positional weights.
    Tis620ThaiCi,
    /// Thai encoded byte order.
    Tis620Bin,
    /// Cyrillic single-byte case-insensitive weights.
    Koi8RGeneralCi,
    /// Cyrillic encoded byte order.
    Koi8RBin,
    /// `utf8mb4_0900_ai_ci`.
    Default,
    /// `utf8mb4_0900_as_cs`.
    AccentCaseSensitive,
    /// `utf8mb4_general_ci`.
    GeneralCi,
    /// `utf8mb4_unicode_ci`.
    UnicodeCi,
    /// `utf8mb4_bin`.
    Bin,
}

impl NamedCollation {
    /// Resolves a `MySQL` collation name to a supported profile.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        if lower == "latin1_swedish_ci" {
            Some(Self::Latin1SwedishCi)
        } else if lower == "latin1_bin" {
            Some(Self::Latin1Bin)
        } else if lower == "tis620_thai_ci" {
            Some(Self::Tis620ThaiCi)
        } else if lower == "tis620_bin" {
            Some(Self::Tis620Bin)
        } else if lower == "latin2_general_ci" {
            Some(Self::Latin2GeneralCi)
        } else if lower == "latin2_bin" {
            Some(Self::Latin2Bin)
        } else if lower == "koi8r_general_ci" {
            Some(Self::Koi8RGeneralCi)
        } else if lower == "koi8r_bin" {
            Some(Self::Koi8RBin)
        } else if lower == DEFAULT_TEXT_COLLATION {
            Some(Self::Default)
        } else if lower == AS_CS_TEXT_COLLATION {
            Some(Self::AccentCaseSensitive)
        } else if lower == GENERAL_CI_TEXT_COLLATION {
            Some(Self::GeneralCi)
        } else if lower == UNICODE_CI_TEXT_COLLATION {
            Some(Self::UnicodeCi)
        } else if lower == BIN_TEXT_COLLATION {
            Some(Self::Bin)
        } else if lower.ends_with("_bin") || lower == "binary" {
            // Every binary collation compares code points; over the text a
            // replica holds they agree with utf8mb4_bin.
            Some(Self::Bin)
        } else if lower.ends_with("_unicode_ci") {
            // utf8mb3_unicode_ci weighs the same UCA 4.0.0 table over a
            // subset of the same characters. utf8mb4_unicode_520_ci is UCA
            // 5.2.0 and does NOT end this way, so it stays unsupported.
            Some(Self::UnicodeCi)
        } else if lower.ends_with("_general_ci") || lower.ends_with("_swedish_ci") {
            // The legacy case-insensitive collations (latin1_swedish_ci,
            // utf8mb3_general_ci) fold case the way general_ci does; their
            // accent handling differs only outside ASCII.
            Some(Self::GeneralCi)
        } else {
            None
        }
    }

    /// The collation's `MySQL` name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Latin1SwedishCi => "latin1_swedish_ci",
            Self::Latin1Bin => "latin1_bin",
            Self::Tis620ThaiCi => "tis620_thai_ci",
            Self::Tis620Bin => "tis620_bin",
            Self::Latin2GeneralCi => "latin2_general_ci",
            Self::Latin2Bin => "latin2_bin",
            Self::Koi8RGeneralCi => "koi8r_general_ci",
            Self::Koi8RBin => "koi8r_bin",
            Self::Default => DEFAULT_TEXT_COLLATION,
            Self::AccentCaseSensitive => AS_CS_TEXT_COLLATION,
            Self::GeneralCi => GENERAL_CI_TEXT_COLLATION,
            Self::UnicodeCi => UNICODE_CI_TEXT_COLLATION,
            Self::Bin => BIN_TEXT_COLLATION,
        }
    }
}

/// Whether a scalar function produces JSON-derived text that `MySQL` collates
/// as `utf8mb4_bin` regardless of inputs.
fn json_text_producer(function: ScalarFunction) -> bool {
    matches!(
        function,
        ScalarFunction::JsonUnquote
            | ScalarFunction::JsonText
            | ScalarFunction::JsonExtract { unquote: true }
            | ScalarFunction::JsonValue
            | ScalarFunction::JsonType
    )
}

impl BoundExpr {
    /// Returns the result collation retained by a text expression.
    ///
    /// Text literals and other synthetic text expressions use the declared
    /// default profile. Source columns retain their probed collation. A mixed
    /// marker is internal evidence for the binder's fail-closed checks and is
    /// never produced by a successfully bound collation-sensitive expression.
    #[must_use]
    pub fn result_collation(&self) -> Option<String> {
        if self.data_type != Some(DataType::Utf8) {
            return None;
        }
        let mut explicit = Vec::new();
        self.collect_explicit_collations(&mut explicit);
        explicit.sort_unstable();
        explicit.dedup();
        if let [only] = explicit.as_slice() {
            return Some(only.clone());
        }
        if let BoundExprKind::Scalar {
            function:
                ScalarFunction::TextCharset(_, collation) | ScalarFunction::RawText(_, collation),
            ..
        } = &self.kind
        {
            return Some(collation.as_str().to_owned());
        }
        if let BoundExprKind::Scalar {
            function: ScalarFunction::DecodeText(charset) | ScalarFunction::CoerceText(charset),
            ..
        } = &self.kind
        {
            return Some(charset.default_collation().to_owned());
        }
        let mut collations = Vec::new();
        self.collect_source_collations(&mut collations);
        collations.sort_unstable();
        collations.dedup();
        match collations.as_slice() {
            // MySQL's coercibility ladder, measured: a real column's
            // collation beats the JSON functions' utf8mb4_bin, which in turn
            // beats the session default that literals get. So the bin tier
            // only decides when no column collation flows into the
            // expression - exactly when MySQL groups and compares these
            // results case-sensitively.
            [] if self.reads_json_text() => Some(BIN_TEXT_COLLATION.to_owned()),
            [] => Some(DEFAULT_TEXT_COLLATION.to_owned()),
            [collation] => Some(collation.clone()),
            _ => Some(
                aggregate_column_collations(&collations)
                    .unwrap_or_else(|| format!("{MIXED_COLLATION_PREFIX}{}", collations.join(","))),
            ),
        }
    }

    /// Encoded literals/generated text are a weaker tier than source columns.
    fn collect_encoded_collations(&self, collations: &mut Vec<String>) {
        crate::planning::visit();
        match &self.kind {
            BoundExprKind::Scalar {
                function:
                    ScalarFunction::TextCharset(_, collation) | ScalarFunction::RawText(_, collation),
                ..
            } => collations.push(collation.as_str().to_owned()),
            BoundExprKind::Scalar {
                function: ScalarFunction::DecodeText(charset) | ScalarFunction::CoerceText(charset),
                ..
            } => collations.push(charset.default_collation().to_owned()),
            BoundExprKind::Scalar { args, .. } => {
                for argument in args {
                    argument.collect_encoded_collations(collations);
                }
            }
            BoundExprKind::Binary { left, right, .. } => {
                left.collect_encoded_collations(collations);
                right.collect_encoded_collations(collations);
            }
            BoundExprKind::Unary { expr, .. }
            | BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => expr.collect_encoded_collations(collations),
            _ => {}
        }
    }

    /// Whether any JSON string producer (`JSON_UNQUOTE`, `->>`, `JSON_VALUE`,
    /// `JSON_TYPE`) feeds this expression's text.
    fn reads_json_text(&self) -> bool {
        crate::planning::visit();
        match &self.kind {
            BoundExprKind::Scalar { function, args } => {
                json_text_producer(*function) || args.iter().any(Self::reads_json_text)
            }
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => expr.reads_json_text(),
            BoundExprKind::Binary { left, right, .. } => {
                left.reads_json_text() || right.reads_json_text()
            }
            _ => false,
        }
    }

    /// Every explicit `COLLATE` name in this expression. Coercibility 0 in
    /// `MySQL`'s ladder: one explicit collation dictates the comparison no
    /// matter what the columns underneath carry; the subtree UNDER a
    /// `COLLATE` is not walked because the override replaces it.
    pub(crate) fn collect_explicit_collations(&self, collations: &mut Vec<String>) {
        crate::planning::visit();
        match &self.kind {
            BoundExprKind::Scalar { function, args } => {
                if let ScalarFunction::Collate { collation } = function {
                    collations.push(collation.as_str().to_owned());
                    return;
                }
                for argument in args {
                    argument.collect_explicit_collations(collations);
                }
            }
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => {
                expr.collect_explicit_collations(collations);
            }
            BoundExprKind::Binary { left, right, .. } => {
                left.collect_explicit_collations(collations);
                right.collect_explicit_collations(collations);
            }
            _ => {}
        }
    }

    pub(crate) fn collect_source_collations(&self, collations: &mut Vec<String>) {
        crate::planning::visit();
        match &self.kind {
            BoundExprKind::Column(column) => {
                if column.data_type == DataType::Utf8 {
                    collations.push(
                        column
                            .collation
                            .clone()
                            .unwrap_or_else(|| DEFAULT_TEXT_COLLATION.to_owned()),
                    );
                }
            }
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => {
                expr.collect_source_collations(collations);
            }
            BoundExprKind::Binary { left, right, .. } => {
                left.collect_source_collations(collations);
                right.collect_source_collations(collations);
            }
            BoundExprKind::Scalar { function, args } => {
                // A JSON string producer's output is utf8mb4_bin no matter
                // what flowed in (measured: JSON_UNQUOTE of an ai_ci column
                // still compares case-sensitively), so its arguments'
                // collations must not leak into the expression's tier.
                if let ScalarFunction::Collate { collation } = function {
                    collations.push(collation.as_str().to_owned());
                    return;
                }
                // A JSON value read as text in GREATEST or LEAST is
                // utf8mb4_bin at a column's level, and wins beside one
                // (measured: COLLATION(GREATEST(name, json)) is utf8mb4_bin).
                if *function == ScalarFunction::JsonText {
                    collations.push(BIN_TEXT_COLLATION.to_owned());
                    return;
                }
                if json_text_producer(*function) {
                    return;
                }
                for argument in args {
                    argument.collect_source_collations(collations);
                }
            }
            BoundExprKind::ScalarSubquery(query) => {
                for projection in &query.projection {
                    projection.expr.collect_source_collations(collations);
                }
            }
            BoundExprKind::InSubquery { expr, query, .. } => {
                expr.collect_source_collations(collations);
                for projection in &query.projection {
                    projection.expr.collect_source_collations(collations);
                }
            }
            BoundExprKind::Aggregate(_)
            | BoundExprKind::Window(_)
            | BoundExprKind::ExistsSubquery { .. }
            | BoundExprKind::Literal(_)
            | BoundExprKind::GroupKey(_) => {}
        }
    }
}

/// Failure while probing a query-owned membership set.
#[derive(Debug)]
pub enum MembershipError {
    /// The query was cancelled.
    Cancelled,
    /// The query deadline elapsed.
    TimedOut,
    /// Storage or comparison failed.
    Failed(String),
}

/// Query-owned membership prepared after physical planning. The frontend
/// never constructs this interface; execution supplies its storage strategy.
pub trait MembershipLookup: std::fmt::Debug + Send + Sync {
    /// SQL membership before NOT is applied, including the NULL outcome.
    ///
    /// # Errors
    /// Returns a storage or comparison error from the prepared set.
    fn lookup(&self, value: &Value) -> Result<Value, MembershipError>;
}

/// Shared lifetime for a prepared membership resource and its spill files.
#[derive(Clone, Debug)]
pub struct PreparedMembership(pub std::sync::Arc<dyn MembershipLookup>);

impl PartialEq for PreparedMembership {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PreparedMembership {}

/// Operations represented by a bound scalar expression.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BoundExprKind {
    /// Membership lowered by execution after physical planning.
    PreparedIn {
        /// Value tested against the prepared set.
        expr: Box<BoundExpr>,
        /// Query-owned memory or disk resource.
        membership: PreparedMembership,
        /// Whether membership is negated.
        negated: bool,
    },

    /// Stable catalog column reference.
    Column(BoundColumn),
    /// Positional grouping-key reference after hash aggregation.
    GroupKey(usize),
    /// Absolute positional aggregate-result reference after hash aggregation.
    Aggregate(usize),
    /// Positional reference into [`BoundQuery::windows`].
    Window(usize),
    /// Typed scalar literal.
    Literal(Value),
    /// One-column, at-most-one-row uncorrelated query.
    ScalarSubquery(Box<BoundQuery>),
    /// Uncorrelated `EXISTS` / `NOT EXISTS` test.
    ExistsSubquery {
        /// Query whose row presence is tested.
        query: Box<BoundQuery>,
        /// Whether the test is `NOT EXISTS`.
        negated: bool,
    },
    /// Uncorrelated one-column query used for SQL membership.
    InSubquery {
        /// Outer value tested against the materialized result.
        expr: Box<BoundExpr>,
        /// Query producing candidate values.
        query: Box<BoundQuery>,
        /// Whether membership is negated.
        negated: bool,
    },
    /// Unary scalar operation.
    Unary {
        /// Operation.
        op: UnaryOp,
        /// Operand.
        expr: Box<BoundExpr>,
    },
    /// Binary scalar operation.
    Binary {
        /// Operation.
        op: BinaryOp,
        /// Left operand.
        left: Box<BoundExpr>,
        /// Right operand.
        right: Box<BoundExpr>,
    },
    /// `IS NULL` or `IS NOT NULL`.
    IsNull {
        /// Operand.
        expr: Box<BoundExpr>,
        /// Whether this is `IS NOT NULL`.
        negated: bool,
    },
    /// Built-in scalar function or lowered SQL expression.
    Scalar {
        /// Scalar operation.
        function: ScalarFunction,
        /// Ordered operands.
        args: Vec<BoundExpr>,
    },
}

/// Built-in scalar operations supported by the v1 executor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScalarFunction {
    /// Reads a statement variable, falling back to its initial literal.
    UserVariableRead,
    /// Assigns and returns a value in the current connection.
    UserVariableAssign,
    /// Concatenate strings, returning NULL when any argument is NULL.
    Concat,
    /// `JSON_SET`/`JSON_INSERT`/`JSON_REPLACE`: `(doc, path, value, ...)`.
    /// `insert` admits new members/cells, `replace` overwrites existing
    /// ones; SET does both.
    JsonModify {
        /// Whether a nonexisting target is created.
        insert: bool,
        /// Whether an existing target is overwritten.
        replace: bool,
    },
    /// `JSON_REMOVE(doc, path, ...)`.
    JsonRemove,
    /// `JSON_MERGE_PATCH(doc, doc, ...)`: RFC 7386, folded left.
    JsonMergePatch,
    /// `JSON_MERGE_PRESERVE(doc, doc, ...)`: arrays concatenate, objects
    /// merge member by member, and anything else joins as array cells.
    JsonMergePreserve,
    /// `JSON_ARRAY_APPEND(doc, path, value, ...)`, or `JSON_ARRAY_INSERT`
    /// when `insert`: a value added at the end of the array a path
    /// selects, or placed before the array cell a path names.
    JsonArrayModify {
        /// Whether the value is inserted before a cell rather than appended.
        insert: bool,
    },
    /// `JSON_DEPTH(doc)`.
    JsonDepth,
    /// `JSON_QUOTE(string)`: also the binder's marker that a modification
    /// value argument is a STRING, not a JSON document.
    JsonQuote,
    /// `JSON_PRETTY(doc)`.
    JsonPretty,
    /// A truth value as the JSON boolean it converts to (NULL stays NULL),
    /// read from one evaluation of its operand.
    JsonBoolean,
    /// `JSON_OVERLAPS(doc, doc)`.
    JsonOverlaps,
    /// `value MEMBER OF(array)`.
    JsonMemberOf,
    /// The order-preserving byte key of a JSON document, under `MySQL`'s
    /// JSON comparison ladder. Bind-internal: the binder wraps both sides
    /// of a JSON-to-JSON comparison in this, turning the comparison into a
    /// byte comparison of `Binary` keys. Never spelled in SQL.
    JsonSortKey,
    /// Extract a one-based string slice.
    Substring,
    /// Unicode lowercase conversion.
    Lower,
    /// Unicode uppercase conversion.
    Upper,
    /// Original, unbounded phonetic key.
    Soundex,
    /// The weights a collation compares a string by, as bytes. `None` is a
    /// byte string, which weighs itself; `characters` is the length the
    /// value is cut and, under a padding collation, padded to. `bytes` cuts
    /// the weights themselves to that many bytes, and `fill` then makes
    /// them exactly that long with the weight a pad has. The lengths are
    /// never zero, which keeps this variant no wider than the others: every
    /// expression node carries the width of the widest.
    WeightString {
        collation: Option<NamedCollation>,
        characters: Option<std::num::NonZeroU32>,
        bytes: Option<std::num::NonZeroU32>,
        fill: bool,
        /// The text is utf8mb3, whose binary collation weighs a character
        /// as two bytes where utf8mb4's weighs three.
        narrow: bool,
    },
    /// Trigonometric and angle conversion functions.
    Sin,
    Cos,
    Tan,
    Cot,
    Asin,
    Acos,
    Atan,
    Atan2,
    Degrees,
    Radians,
    /// Trim surrounding whitespace.
    Trim,
    /// `expr COLLATE name`: an identity pass-through whose collation
    /// contribution is the named collation, overriding whatever flows in -
    /// exactly `MySQL`'s explicit-coercibility rung, and the operator escape
    /// hatch when a collation default is wrong.
    Collate {
        /// Which supported collation the expression compares under.
        collation: NamedCollation,
    },
    /// `TRIM([BOTH|LEADING|TRAILING] remstr FROM str)`: strips complete
    /// repetitions of a pattern string from the chosen ends.
    TrimPattern {
        /// Strip from the start.
        leading: bool,
        /// Strip from the end.
        trailing: bool,
    },
    /// Render a single-precision value in a string context.
    FloatString,
    /// Render fixed floating-point display precision without rounding arithmetic inputs.
    FixedFloatString(u8),
    /// Convert a BIT value to its declared big-endian byte string.
    BitBytes(u8),
    /// Retain complete UTF-8 before the first malformed byte sequence.
    Utf8Prefix,
    /// Retain the complete characters of a wide encoding before the first
    /// malformed unit, after padding the first unit in front.
    WidePrefix(pintail_types::CharacterSet),
    /// Normalize Unicode into a SQL character set and retain its identity.
    TextCharset(pintail_types::CharacterSet, NamedCollation),
    /// Raw result bytes interpreted in a declared encoding for character consumers.
    RawText(pintail_types::CharacterSet, NamedCollation),
    /// Change case in complete encoded characters while preserving trailing bytes.
    EncodedCase {
        /// Encoding used to read and rewrite complete characters.
        charset: pintail_types::CharacterSet,
        /// Uppercase when true, lowercase otherwise.
        upper: bool,
    },
    /// Read encoded bytes as Unicode, retaining the original character set.
    DecodeText(pintail_types::CharacterSet),
    /// Convert binary bytes to a required text encoding, rejecting malformed input.
    CoerceText(pintail_types::CharacterSet),
    /// Materialize SQL text bytes at a byte-observing boundary.
    EncodeText(pintail_types::CharacterSet),
    /// Align and validate binary-to-text conversion bytes without decoding.
    PadTextBytes(pintail_types::CharacterSet),
    /// Leading logical character encoded in its SQL character set.
    EncodedOrd(pintail_types::CharacterSet),
    /// Encoded byte length.
    Length,
    /// Unicode scalar-value count.
    CharLength,
    /// Replace every substring occurrence.
    Replace,
    /// Return the leftmost characters.
    Left,
    /// Return the rightmost characters.
    Right,
    /// Find a substring using one-based positions.
    Locate,
    /// `MySQL` truth-valued conditional.
    If,
    /// Return the first non-NULL argument.
    Coalesce,
    /// Return NULL when two arguments compare equal.
    NullIf,
    /// Compare floating values at their declared fractional precision.
    FixedFloatComparison {
        /// Relational comparison to apply.
        op: BinaryOp,
        /// Common fractional precision of the operands.
        decimals: u8,
    },
    /// Exact comparison of two canonical DECIMAL operands.
    DecimalComparison {
        /// Relational comparison to apply after exact scale alignment.
        op: BinaryOp,
    },
    /// An integer column (first argument) compared with a JSON constant
    /// (second) as `MySQL` compares them: the constant stored into the
    /// column's type, else the JSON order. The executor's `json_field`
    /// module holds the rule.
    JsonColumnCompare {
        /// The comparison, column first.
        op: BinaryOp,
    },
    /// `column BETWEEN low AND high` with a JSON constant among the bounds:
    /// both bounds stored into the column's type when both convert, else
    /// all three compared as doubles, as `MySQL` does.
    JsonColumnBetween,
    /// A JSON value read as its JSON text, compared under that text's own
    /// implicit `utf8mb4_bin` (`GREATEST` and `LEAST` beside JSON): an
    /// explicit `COLLATE` beside it wins, and two that conflict are an
    /// error, as in `MySQL`.
    JsonText,
    /// `NULLIF(json, column)`'s answer; see `json_null_if`.
    JsonColumnValue {
        /// The type of the column the constant is stored into.
        column: DataType,
    },
    /// Round a numeric value to an optional decimal precision. `decimal`
    /// marks a canonical-decimal-text operand with a bind-time digit count,
    /// which rounds exactly on scaled units instead of the f64 carrier.
    Round {
        /// Whether the operand is DECIMAL-typed canonical text.
        decimal: bool,
    },
    /// `CEIL(x)` / `CEILING(x)`; `decimal` marks canonical-decimal-text
    /// operands that resolve exactly to an integer.
    Ceil {
        /// Whether the operand is DECIMAL-typed canonical text.
        decimal: bool,
    },
    /// `FLOOR(x)`; see [`ScalarFunction::Ceil`].
    Floor {
        /// Whether the operand is DECIMAL-typed canonical text.
        decimal: bool,
    },
    /// `ABS(x)`: exact for integers and decimals, f64 otherwise. `decimal`
    /// marks a canonical-decimal-text operand whose sign strips exactly.
    Abs {
        /// Whether the operand is DECIMAL-typed canonical text.
        decimal: bool,
    },
    /// `SIGN(x)`: -1, 0, or 1 as an integer.
    Sign,
    /// `POWER(base, exponent)` / `POW`.
    Power,
    /// `SQRT(x)`: NULL for negative input, like `MySQL`.
    Sqrt,
    /// `EXP(x)`.
    Exp,
    /// `LN(x)` / single-argument `LOG(x)`: NULL for non-positive input.
    Ln,
    /// `LOG(base, x)`: NULL outside the valid domain.
    LogBase,
    /// `LOG2(x)`.
    Log2,
    /// `LOG10(x)`.
    Log10,
    /// `TRUNCATE(x, digits)`: toward zero at the given precision.
    /// `decimal` marks a canonical-decimal-text operand with a bind-time
    /// digit count, truncated exactly on scaled units.
    Truncate {
        /// Whether the operand is DECIMAL-typed canonical text.
        decimal: bool,
    },
    /// `GREATEST(...)`; `decimal` selects numeric comparison for canonical
    /// decimal text operands.
    Greatest {
        /// Whether operands unified to DECIMAL and compare numerically.
        decimal: bool,
    },
    /// `LEAST(...)`; see [`ScalarFunction::Greatest`].
    Least {
        /// Whether operands unified to DECIMAL and compare numerically.
        decimal: bool,
    },
    /// `CONCAT_WS(separator, ...)`: NULL arguments are skipped, a NULL
    /// separator returns NULL.
    ConcatWs,
    /// `REVERSE(str)` by characters.
    Reverse,
    /// `REPEAT(str, count)`; NULL past `max_allowed_packet`.
    Repeat,
    /// `INSERT(str, pos, len, newstr)` by characters.
    Insert,
    /// `SPACE(n)`; NULL past `max_allowed_packet` like `REPEAT`.
    Space,
    /// `LPAD(str, len, pad)`; capped like `REPEAT`.
    Lpad,
    /// `RPAD(str, len, pad)`; capped like `REPEAT`.
    Rpad,
    /// `INSTR(str, substr)`: `LOCATE` with swapped arguments.
    Instr,
    /// `FIND_IN_SET(needle, comma_list)`.
    FindInSet,
    /// `ASCII(str)`: first byte, 0 for empty.
    Ascii,
    /// `ORD(str)`: numeric value of the leading character's bytes.
    Ord,
    /// `HEX(value)`: uppercase hex of string bytes or integer value.
    Hex,
    /// `MD5(value)`: lowercase hexadecimal digest of the coerced value bytes.
    Md5,
    /// `SHA1(str)`: 40 hex characters.
    Sha1,
    /// `SHA2(str, bits)`: 224/256/384/512, with 0 meaning 256.
    Sha2,
    /// `CRC32(str)`: the IEEE polynomial, as an unsigned number.
    Crc32,
    /// Count set bits in a binary string or unsigned integer.
    BitCount,
    /// Complement every bit, retaining the argument domain.
    BitNot,
    /// `UUID()`: a fresh random identifier per call (volatile, like RAND).
    Uuid,
    /// A process-wide, increasing unsigned 64-bit identifier.
    UuidShort,
    /// `BIN(n)`: base-2 digits of the 64-bit value.
    Bin,
    /// `OCT(n)`: base-8 digits of the 64-bit value.
    Oct,
    /// `INET_ATON('a.b.c.d')`: the IPv4 address as a number, NULL if invalid.
    InetAton,
    /// `INET_NTOA(n)`: the dotted-quad form, NULL outside the IPv4 range.
    InetNtoa,
    /// `INET6_ATON(str)`: the four bytes of an IPv4 address or the sixteen
    /// of an IPv6 one, NULL for text that is neither.
    Inet6Aton,
    /// `INET6_NTOA(bin)`: four or sixteen bytes as address text; NULL for
    /// any other length and for an argument that is not a binary string.
    Inet6Ntoa,
    /// `IS_IPV4(str)`: whether the text is a dotted-quad address.
    IsIpv4,
    /// `IS_IPV6(str)`: whether the text is an IPv6 address.
    IsIpv6,
    /// `IS_IPV4_COMPAT(bin)`: whether sixteen bytes are `::a.b.c.d`.
    IsIpv4Compat,
    /// `IS_IPV4_MAPPED(bin)`: whether sixteen bytes are `::ffff:a.b.c.d`.
    IsIpv4Mapped,
    /// `IS_UUID(str)`: whether the text spells a UUID - five dashed groups,
    /// the same in braces, or thirty-two bare hex digits.
    IsUuid,
    /// `UUID_TO_BIN(str[, swap])`: the UUID's sixteen bytes; with `swap`
    /// the time-high and time-low groups change places, so values made in
    /// sequence sort together.
    UuidToBin,
    /// `BIN_TO_UUID(bin[, swap])`: sixteen bytes as dashed lowercase text,
    /// undoing `UUID_TO_BIN`'s swap when asked.
    BinToUuid,
    /// The text of a value without the declaration position an ENUM or SET
    /// column's value carries. A set operation's column is plain text in
    /// `MySQL` whatever its branches read, so it orders and compares by the
    /// label; the branch's own column orders by position.
    PlainText,
    /// `UNHEX(str)`: binary from hex text, NULL when malformed.
    Unhex,
    /// `ELT(n, ...)`: 1-based pick, NULL out of range.
    Elt,
    /// `FIELD(needle, ...)`: 1-based position, 0 when absent.
    Field,
    /// `FORMAT(x, d)`: `en_US` grouping with `d` fraction digits.
    Format,
    /// `TO_BASE64(str)`.
    ToBase64,
    /// `FROM_BASE64(str)`: NULL when malformed.
    FromBase64,
    /// `DAYNAME(date)`.
    DayName,
    /// `MONTHNAME(date)`.
    MonthName,
    /// `LAST_DAY(date)`: last day of the month.
    LastDay,
    /// `TO_DAYS(date)`: days since year 0.
    ToDays,
    /// `TO_SECONDS(date)`: seconds since year 0.
    ToSeconds,
    /// `FROM_DAYS(n)`: inverse of `TO_DAYS`.
    FromDays,
    /// `YEARWEEK(date)` default mode 0.
    YearWeek,
    /// `TIME_TO_SEC(time)`.
    TimeToSec,
    /// `PERIOD_ADD(period, months)`: a `YYMM` or `YYYYMM` period moved by
    /// a number of months.
    PeriodAdd,
    /// `PERIOD_DIFF(period, period)`: the months between two periods.
    PeriodDiff,
    /// `SEC_TO_TIME(seconds)`, clamped to `MySQL`'s TIME range.
    SecToTime,
    /// `ADDTIME(expr1, expr2)`: a time or datetime plus a time.
    AddTime,
    /// `SUBTIME(expr1, expr2)`: a time or datetime minus a time.
    SubTime,
    /// `TIMEDIFF(expr1, expr2)`: the time between two times or two datetimes.
    TimeDiff,
    /// `MAKEDATE(year, dayofyear)`: NULL when day < 1.
    MakeDate,
    /// `CURTIME()`.
    Curtime,
    /// `UTC_TIMESTAMP()`: the statement time in UTC, whatever the session zone.
    UtcTimestamp,
    /// `UTC_DATE()`.
    UtcDate,
    /// `UTC_TIME()`.
    UtcTime,
    /// `STR_TO_DATE(text, format)`: NULL when the text does not match.
    StrToDate,
    /// `CONVERT_TZ(datetime, from_tz, to_tz)` with IANA names or numeric
    /// offsets: NULL on malformed datetimes or unknown zones.
    ConvertTz,
    /// A source `TIMESTAMP` column's stored UTC value read in the session's
    /// time zone, as `MySQL` presents it. Arguments: the column, then the
    /// zone.
    SessionTimestamp,
    /// Resolve a datetime string's explicit offset into the captured session zone.
    NormalizeTimestampOffset,
    /// Constant text compared with a DATE (`date_only`) or a DATETIME of
    /// `fsp` fraction digits, as the text a written literal is compared
    /// under: read as a DATETIME, a seventh fraction digit rounding the
    /// sixth, and spelled the way the column prints so the column itself
    /// is compared as it stands. Text no date can be read from is refused
    /// where `strict`, and compared as written otherwise.
    CalendarBound {
        /// Whether the other operand is a DATE.
        date_only: bool,
        /// Fraction digits of the other operand.
        fsp: u8,
        /// Whether text shaped like a date that names none is an error.
        strict: bool,
        /// Whether text that cannot start a date is an error too.
        shapeless: bool,
    },
    /// `CHAR(n, ...)`: integer code points become bytes (values above 255
    /// span multiple bytes); NULL arguments are skipped, never propagated.
    Char,
    /// `RAND()`: volatile uniform value in `[0, 1)`; never memoized or
    /// constant-folded. The seeded form is unsupported.
    Rand,
    /// `PI()`.
    Pi,
    /// The quantity of a compound interval written as an expression, in
    /// the single unit its qualifier counts in; NULL when it has more fields
    /// than the qualifier.
    IntervalQuantity(crate::CompoundUnit),
    /// `RAND(seed)`: the first value of `MySQL`'s seeded generator.
    RandSeeded,
    /// `expr REGEXP pattern` / `REGEXP_LIKE`, case-insensitive by default
    /// like the ci collations.
    RegexpLike {
        /// Whether the match is negated (`NOT REGEXP`).
        negated: bool,
    },
    /// `REGEXP_SUBSTR(expr, pattern[, pos[, occurrence[, match_type]]])`:
    /// the match or NULL.
    RegexpSubstr,
    /// `REGEXP_INSTR(expr, pattern[, pos[, occurrence[, return_option[,
    /// match_type]]]])`: 1-based position of the match (or just past it) or 0.
    RegexpInstr,
    /// `REGEXP_REPLACE(expr, pattern, replacement[, pos[, occurrence[,
    /// match_type]]])`.
    RegexpReplace,
    /// `JSON_EXTRACT(json, path)` / the `->` operator; `unquote` marks the
    /// `->>` / `JSON_UNQUOTE(JSON_EXTRACT(...))` form.
    JsonExtract {
        /// Whether a scalar string result is unquoted (`->>`).
        unquote: bool,
    },
    /// `JSON_UNQUOTE(json)`.
    JsonUnquote,
    /// `SUBSTRING_INDEX(text, delimiter, count)`.
    SubstringIndex,
    /// `CONV(number, from_base, to_base)`.
    Conv,
    /// `MAKETIME(hour, minute, second)`.
    MakeTime,
    /// `JSON_VALID(doc)`.
    JsonValid,
    /// `JSON_SEARCH(doc, 'one'|'all', pattern)`: paths to matching strings.
    JsonSearch,
    /// `JSON_VALUE(doc, path)`, optionally `RETURNING` a type. The cast is
    /// lowered separately, so this only extracts and unquotes.
    JsonValue,
    /// `JSON_TYPE(doc)`.
    JsonType,
    /// `JSON_LENGTH(doc[, path])`.
    JsonLength,
    /// `JSON_KEYS(doc[, path])`.
    JsonKeys,
    /// `JSON_CONTAINS(target, candidate[, path])`.
    JsonContains,
    /// `JSON_CONTAINS_PATH(doc, 'one'|'all', path, ...)`.
    JsonContainsPath,
    /// `JSON_OBJECT(key, value, ...)`: alternating key/value arguments.
    JsonObject,
    /// `JSON_ARRAY(value, ...)`.
    JsonArray,
    /// `TIMESTAMPDIFF(unit, from, to)`: complete units from `from` to
    /// `to`, truncated toward zero, matching `MySQL`.
    TimestampDiff {
        /// Calendar or clock unit being counted.
        unit: IntervalUnit,
    },
    /// `TIMESTAMPDIFF(MICROSECOND, from, to)`: the microseconds from `from`
    /// to `to`. Its own function because no interval unit counts them.
    TimestampDiffMicros,
    /// Case-insensitive SQL pattern matching.
    Like {
        /// Whether the result is negated.
        negated: bool,
        /// Optional single-character escape.
        escape: Option<char>,
    },
    /// SQL list membership.
    InList {
        /// Whether the result is negated.
        negated: bool,
    },
    /// Inclusive range membership.
    Between {
        /// Whether the result is negated.
        negated: bool,
    },
    /// Explicit scalar conversion.
    Cast(DataType),
    /// User-declared cast, retaining an optional character width for presentation.
    DeclaredCast {
        /// Requested scalar type.
        target: DataType,
        /// Maximum character count of an explicit CHAR declaration, or the exact
        /// byte count of a BINARY one.
        characters: Option<u32>,
    },
    /// Current local date and time.
    Now,
    /// Current local date.
    CurrentDate,
    /// Extract the date component.
    Date,
    /// Extract the time component.
    Time,
    /// Extract a calendar/time component.
    DatePart(DatePart),
    /// Signed EXTRACT clock fields, including a calendar day when present.
    ExtractTime {
        /// First component in the packed result.
        leading: DatePart,
        /// Last component in the packed result.
        trailing: DatePart,
    },
    /// Extract fractional seconds, optionally packed after clock fields.
    ExtractMicros {
        /// First clock component, or none for MICROSECOND alone.
        leading: Option<DatePart>,
        /// `EXTRACT(MICROSECOND FROM ...)` carries the sign of a negative
        /// time; the `MICROSECOND` function does not.
        signed: bool,
    },
    /// Concatenated decimal date/time components with their display width.
    PackedDateParts {
        /// Maximum decimal characters, including a sign.
        width: u8,
    },
    /// Format a date/time with a `MySQL` format string.
    DateFormat,
    /// `TIME_FORMAT(time, format)`: the clock directives of `DATE_FORMAT`
    /// over a time, whose hours may pass 23.
    TimeFormat,
    /// Add or subtract one date/time interval.
    DateInterval {
        /// Interval unit.
        unit: IntervalUnit,
        /// Whether the interval is subtracted.
        subtract: bool,
    },
    /// Whole-day difference between two dates.
    DateDiff,
    /// Convert date/time to a Unix timestamp.
    UnixTimestamp,
    /// Convert a Unix timestamp to local date/time.
    FromUnixTime,
    /// A spatial function over `MySQL`'s internal geometry format.
    Spatial(crate::SpatialFunction),
}

impl ScalarFunction {
    /// Whether the answer can be NULL though no argument is, as `MySQL`
    /// declares it too: a number outside of the function's domain, text that
    /// is no date, a part that is not there, a result past the packet.
    #[must_use]
    pub fn answers_null(&self, args: &[BoundExpr]) -> bool {
        match self {
            Self::Sqrt
            | Self::Exp
            | Self::Power
            | Self::Ln
            | Self::LogBase
            | Self::Log2
            | Self::Log10
            | Self::Asin
            | Self::Acos
            | Self::Cot
            | Self::Concat
            | Self::ConcatWs
            | Self::Replace
            | Self::Insert
            | Self::Repeat
            | Self::Space
            | Self::Lpad
            | Self::Rpad
            | Self::ToBase64
            | Self::Elt
            | Self::Conv
            | Self::Sha2
            | Self::Unhex
            | Self::FromBase64
            | Self::InetAton
            | Self::InetNtoa
            | Self::Inet6Aton
            | Self::Inet6Ntoa
            | Self::RegexpSubstr
            | Self::RegexpReplace
            | Self::JsonExtract { .. }
            | Self::JsonUnquote
            | Self::JsonValue
            | Self::JsonSearch
            | Self::JsonKeys
            | Self::JsonLength
            | Self::JsonContains
            | Self::JsonContainsPath
            | Self::Date
            | Self::Time
            | Self::DatePart(_)
            | Self::ExtractTime { .. }
            | Self::ExtractMicros { .. }
            | Self::DateFormat
            | Self::TimeFormat
            | Self::DateInterval { .. }
            | Self::DateDiff
            | Self::TimestampDiff { .. }
            | Self::TimestampDiffMicros
            | Self::DayName
            | Self::MonthName
            | Self::LastDay
            | Self::ToDays
            | Self::ToSeconds
            | Self::YearWeek
            | Self::TimeToSec
            | Self::SecToTime
            | Self::MakeTime
            | Self::MakeDate
            | Self::AddTime
            | Self::SubTime
            | Self::TimeDiff
            | Self::StrToDate
            | Self::FromUnixTime
            | Self::ConvertTz
            // It is padded to a length that a packet may not have; a packet
            // has 1024 bytes at least.
            | Self::DeclaredCast {
                target: DataType::Binary,
                characters: Some(1025..),
            } => true,
            // Text and numbers may be no date, no year is a date, and not
            // each date has a year of the type; a date is a time as well.
            Self::Cast(target) | Self::DeclaredCast { target, .. } => {
                let calendar = |data_type| {
                    matches!(
                        data_type,
                        DataType::Date32
                            | DataType::DateTime64 { .. }
                            | DataType::Time64 { .. }
                            | DataType::Year
                    )
                };
                let year = |data_type| data_type == DataType::Year;
                calendar(*target)
                    && args.first().is_some_and(|argument| {
                        !argument.data_type.is_some_and(calendar)
                            || argument.data_type.is_some_and(year) != year(*target)
                    })
            }
            _ => false,
        }
    }

    /// Whether each evaluation is a new answer, a seeded `RAND(n)` included. A
    /// read of a user variable is left out: a predicate may filter one
    /// relation by it.
    #[must_use]
    pub const fn draws_per_row(&self) -> bool {
        matches!(
            self,
            Self::Rand | Self::RandSeeded | Self::Uuid | Self::UuidShort | Self::UserVariableAssign
        )
    }
}

/// Calendar component extracted from a `MySQL` date/time value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DatePart {
    /// Four-digit year.
    Year,
    /// Month number.
    Month,
    /// Day of month.
    Day,
    /// Hour.
    Hour,
    /// Minute.
    Minute,
    /// Second.
    Second,
    /// Quarter (1-4).
    Quarter,
    /// `DAYOFWEEK`: 1 = Sunday ... 7 = Saturday.
    DayOfWeek,
    /// `WEEKDAY`: 0 = Monday ... 6 = Sunday.
    WeekDay,
    /// Day of year (1-366).
    DayOfYear,
    /// `WEEK` default mode 0: Sunday-start weeks, range 0-53.
    Week,
    /// ISO 8601 week (`WEEK` mode 3 / `WEEKOFYEAR`).
    IsoWeek,
    /// Explicit `WEEK(date, mode)` mode in `MySQL`'s 0-7 inventory.
    WeekMode(u8),
    /// `EXTRACT(WEEK FROM date)` under a week mode: the week `WEEK()` counts
    /// for a date a calendar holds, but counted rather than refused for a
    /// zero date or a zero month or day.
    ExtractWeek(u8),
}

/// Single-field `MySQL` interval units supported by date arithmetic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntervalUnit {
    /// Calendar years.
    Year,
    /// Calendar months.
    Month,
    /// Calendar days.
    Day,
    /// Hours.
    Hour,
    /// Minutes.
    Minute,
    /// Seconds.
    Second,
}

/// Aggregate functions supported by the v1 query engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AggregateFunction {
    /// Count all rows or non-NULL argument values.
    Count,
    /// Sum non-NULL numeric values.
    Sum,
    /// Average non-NULL numeric values.
    Average,
    /// Minimum non-NULL value.
    Minimum,
    /// Maximum non-NULL value.
    Maximum,
    /// Concatenate non-NULL string values.
    GroupConcat,
    /// Collect values (including NULLs) into a JSON array.
    JsonArrayAgg,
    /// Collect key/value pairs into a JSON object.
    JsonObjectAgg,
    /// Any one non-NULL value from the group. Clients emit this to satisfy
    /// `ONLY_FULL_GROUP_BY` for a column they know is functionally dependent
    /// on the grouping key, so which row wins is not observable to them.
    AnyValue,
    /// Standard deviation. `sample` selects `STDDEV_SAMP` (divide by n-1)
    /// over the `STDDEV`/`STD`/`STDDEV_POP` population form (divide by n).
    StdDev { sample: bool },
    /// Variance, with the same population/sample split as [`Self::StdDev`].
    Variance { sample: bool },
    /// Bitwise fold over the group, as `BIGINT UNSIGNED`.
    BitAnd,
    /// Bitwise OR fold over the group.
    BitOr,
    /// Bitwise XOR fold over the group.
    BitXor,
}

/// One deduplicated aggregate computation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundAggregate {
    /// Stable output identity when a nested query references this result.
    pub output_column: Option<Box<BoundColumn>>,
    /// Whether the SQL text explicitly requested this aggregate.
    pub declared: bool,
    /// Aggregate operation.
    pub function: AggregateFunction,
    /// Optional input expression. `COUNT(*)` has no expression.
    pub expr: Option<BoundExpr>,
    /// Whether duplicate non-NULL input values are ignored.
    pub distinct: bool,
    /// Aggregate result type.
    pub data_type: Option<DataType>,
    /// Whether an empty input can produce `NULL`.
    pub nullable: bool,
    /// `GROUP_CONCAT` separator; `None` is `MySQL`'s default comma.
    pub separator: Option<String>,
    /// `GROUP_CONCAT ... ORDER BY` keys as `(expression, ascending)`.
    pub order_within: Vec<(BoundExpr, bool)>,
}

/// One window ordering key evaluated against source rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundWindowOrderKey {
    /// Key expression.
    pub expr: BoundExpr,
    /// Whether smaller values appear first.
    pub ascending: bool,
    /// Whether NULL values appear before non-NULL values.
    pub nulls_first: bool,
}

/// Supported window computations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowFunction {
    /// 1-based position within the partition in window order.
    RowNumber,
    /// Rank with gaps.
    Rank,
    /// Rank without gaps.
    DenseRank,
    /// An aggregate evaluated over the window frame: the whole partition
    /// without `ORDER BY`, or the running frame up to the current row's
    /// peers with it (`MySQL`'s default frame).
    Aggregate(BoundAggregate),
    /// `LAG` / `LEAD`: a positional read a fixed distance from the current
    /// row inside the partition, falling back to `default` (or NULL) past
    /// the edge.
    Offset {
        /// Whether the read moves forward (`LEAD`) rather than back.
        lead: bool,
        /// Value expression read at the offset row.
        expr: Box<BoundExpr>,
        /// Row distance; `MySQL` requires a constant non-negative integer.
        offset: u64,
        /// Value substituted past the partition edge.
        default: Option<Box<BoundExpr>>,
    },
    /// `NTILE(buckets)`: the current row's bucket, 1-based.
    NTile(u64),
    /// `FIRST_VALUE` / `LAST_VALUE` / `NTH_VALUE` over the frame.
    Extreme {
        /// Whether the last framed row is taken rather than one counted
        /// from the first.
        last: bool,
        /// Which framed row is taken, counted from one at the frame's first
        /// row: one for `FIRST_VALUE`, `NTH_VALUE`'s constant otherwise. A
        /// frame with fewer rows answers NULL. Unused when `last` is set.
        nth: u64,
        /// Value expression.
        expr: Box<BoundExpr>,
    },
}

/// One edge of an explicit window frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundFrameBound {
    /// `UNBOUNDED PRECEDING`.
    UnboundedPreceding,
    /// `<n> PRECEDING`.
    Preceding(BoundFrameOffset),
    /// `CURRENT ROW`.
    CurrentRow,
    /// `<n> FOLLOWING`.
    Following(BoundFrameOffset),
    /// `UNBOUNDED FOLLOWING`.
    UnboundedFollowing,
}

/// Constant distance used by a bounded window-frame edge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundFrameOffset {
    /// Physical row count in a `ROWS` frame.
    Rows(u64),
    /// Exact nonnegative value distance in a numeric `RANGE` frame.
    Numeric {
        /// Scaled integer units.
        units: i128,
        /// Fraction digits carried by `units`.
        scale: u8,
    },
    /// Calendar/time distance in a temporal `RANGE` frame.
    Interval {
        /// Nonnegative interval magnitude.
        value: u64,
        /// `MySQL` interval unit.
        unit: IntervalUnit,
    },
}

/// An explicit `ROWS` or `RANGE BETWEEN ... AND ...` frame.
///
/// A bounded `RANGE` applies its numeric or calendar offset to one compatible
/// ordering key. `GROUPS` rejects during binding, matching `MySQL` 8.4.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BoundWindowFrame {
    /// Whether `CURRENT ROW` means the whole peer group (`RANGE`) rather
    /// than the single row (`ROWS`).
    pub range: bool,
    /// Frame start, relative to the current row.
    pub start: BoundFrameBound,
    /// Frame end, relative to the current row.
    pub end: BoundFrameBound,
}

/// One window computation over partitioned, ordered source rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundWindow {
    /// Window computation.
    pub function: WindowFunction,
    /// Partition expressions evaluated against source rows.
    pub partition_by: Vec<BoundExpr>,
    /// In-partition ordering.
    pub order_by: Vec<BoundWindowOrderKey>,
    /// Explicit `ROWS`/`RANGE` frame; `None` uses `MySQL`'s default frame.
    pub frame: Option<BoundWindowFrame>,
    /// Result type.
    pub data_type: Option<DataType>,
    /// Whether the result can be NULL.
    pub nullable: bool,
}

/// Set operations beyond UNION.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundSetOpKind {
    /// Distinct rows present in both inputs.
    Intersect,
    /// Distinct rows of the left input absent from the right.
    Except,
    /// Each row repeated `min(left_count, right_count)` times.
    IntersectAll,
    /// Each row repeated `max(0, left_count - right_count)` times.
    ExceptAll,
}

/// Supported unary scalar operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnaryOp {
    /// Numeric identity.
    Plus,
    /// Numeric negation.
    Minus,
    /// `MySQL` truth-value negation.
    Not,
    /// A computed double where an integer is read: the value passes
    /// unchanged, and one past the BIGINT range is out of range rather than
    /// the end of the range a stored or literal double reads as.
    IntegerRead,
}

/// Supported binary scalar operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinaryOp {
    /// Addition.
    Add,
    /// Subtraction.
    Subtract,
    /// Multiplication.
    Multiply,
    /// Floating-point division.
    Divide,
    /// Integer division.
    IntegerDivide,
    /// Remainder.
    Modulo,
    /// Bit operators: `MySQL` evaluates them over `BIGINT UNSIGNED`.
    BitAnd,
    BitOr,
    BitXor,
    ShiftLeft,
    ShiftRight,
    /// Equality comparison.
    Equal,
    /// Inequality comparison.
    NotEqual,
    /// Less-than comparison.
    Less,
    /// Less-than-or-equal comparison.
    LessOrEqual,
    /// Greater-than comparison.
    Greater,
    /// Greater-than-or-equal comparison.
    GreaterOrEqual,
    /// Boolean conjunction.
    And,
    /// Boolean disjunction.
    Or,
    /// Boolean exclusive-or.
    Xor,
}

/// One named output expression.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundProjection {
    /// Output name exposed to clients.
    pub name: String,
    /// Expression producing the output column.
    pub expr: BoundExpr,
}

/// A normalized non-negative row limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BoundLimit {
    /// Number of rows to skip.
    pub offset: u64,
    /// Maximum number of rows to return.
    pub count: u64,
}

/// How an ordering key interprets its stored value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderValueKind {
    /// Native value ordering, including the key's text collation.
    Ordinary,
    /// Canonical decimal text compares numerically.
    Decimal,
    /// TIME text compares by its signed duration.
    Time,
}

impl OrderValueKind {
    /// Preserve the logical type when ordering values stored as text.
    #[must_use]
    pub fn from_type(data_type: Option<DataType>) -> Self {
        match data_type {
            Some(DataType::Decimal { .. }) => Self::Decimal,
            Some(DataType::Time64 { .. }) => Self::Time,
            _ => Self::Ordinary,
        }
    }
}

/// One ordering key resolved against the projected result layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BoundOrderKey {
    /// Zero-based projected output position.
    pub index: usize,
    /// Whether smaller values appear first.
    pub ascending: bool,
    /// Whether NULL values appear before non-NULL values.
    pub nulls_first: bool,
    /// Interpretation of the key's stored value.
    pub value_kind: OrderValueKind,
    /// The collation this key orders under, when it orders text.
    ///
    /// Per key rather than per query: `ORDER BY general_ci_column,
    /// ai_ci_column` sorts each by its own rules, and `MySQL` answers it. The
    /// sort sees keys, not expressions, so the binder - which knows the
    /// projection each key points at - records it here.
    pub collation: Option<&'static str>,
}

/// One comma-separated `FROM` item and its left-deep explicit join chain.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundFrom {
    /// First table in the chain.
    pub base: BoundTable,
    /// Explicit joins applied from left to right.
    pub joins: Vec<BoundJoin>,
}

/// A resolved explicit join.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundJoin {
    /// This join was lowered from a scalar aggregate subquery.
    pub scalar_aggregate: bool,
    /// Join semantics.
    pub kind: BoundJoinKind,
    /// Right-hand table.
    pub table: BoundTable,
    /// Optional ON predicate. Cross joins have no predicate.
    pub condition: Option<BoundExpr>,
}

/// Join semantics supported by the v1 executor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundJoinKind {
    /// Emit matching row pairs.
    Inner,
    /// Emit matches and unmatched left rows.
    Left,
    /// Emit at most one match per left row, erroring on multiple matches.
    Scalar,
    /// Emit each left row with at least one match.
    Semi,
    /// Emit each left row with no match.
    Anti,
    /// Emit every row pair.
    Cross,
}

/// A correlated scalar aggregate subquery rewritten to answer many outer
/// rows in one execution.
///
/// The outer rows' values are read from virtual relations the executor
/// serves from memory: one per outer relation the subquery refers to, each
/// carrying an ordinal column (the position of the outer tuple) followed by
/// the columns of that relation the subquery may read. The query joins them
/// to its own tables, groups by the ordinal, and projects the ordinal and
/// then the subquery's value. An ordinal with no row is an outer tuple no
/// inner row matched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OuterSetQuery {
    /// The query: ordinal, then value.
    pub query: BoundQuery,
    /// What the rows of one ordinal are.
    pub kind: OuterSetKind,
    /// The subquery as written. Two subqueries of one statement with the
    /// same text and the same outer columns ask the same question.
    pub text: String,
    /// The virtual relations, in the order their columns make up a tuple.
    pub relations: Vec<OuterSetRelation>,
    /// Whether the subquery's value over no rows may be another for each
    /// outer row, as that of `COUNT(*) * o.rate` is.
    pub varies_over_nothing: bool,
}

/// What an [`OuterSetQuery`] answers for one outer tuple.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OuterSetKind {
    /// At most one row: the subquery's value. An ordinal with no row takes
    /// the value the subquery has over no rows.
    Value,
    /// Every row the subquery yields for the tuple, carrying its one
    /// column: the members an `IN` tests, or the rows an `EXISTS` asks for.
    Members,
    /// Every row the subquery yields for the tuple, carrying a constant:
    /// the subquery's select list is not one expression, so only whether a
    /// row exists can be read.
    Presence,
}

/// One virtual relation of an [`OuterSetQuery`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OuterSetRelation {
    /// Synthetic identity its scans carry.
    pub table_id: TableId,
    /// The outer columns it serves, as the enclosing query knows them.
    /// Column `n` of the relation (1-based) is the ordinal for `n = 1` and
    /// `columns[n - 2]` otherwise.
    pub columns: Vec<BoundColumn>,
}

/// A first-stage bound query ready for logical planning.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundQuery {
    /// Comma-separated source items with explicit join chains.
    pub from: Vec<BoundFrom>,
    /// Catalog tables referenced by the query.
    pub tables: Vec<BoundTable>,
    /// Ordered client-visible expressions.
    pub projection: Vec<BoundProjection>,
    /// Optional row predicate.
    pub filter: Option<BoundExpr>,
    /// Ordered grouping expressions evaluated against source rows.
    pub group_by: Vec<BoundExpr>,
    /// Deduplicated aggregate computations.
    pub aggregates: Vec<BoundAggregate>,
    /// Window computations referenced by the projection.
    pub windows: Vec<BoundWindow>,
    /// Optional post-aggregation predicate.
    pub having: Option<BoundExpr>,
    /// Whether duplicate output rows must be removed.
    pub distinct: bool,
    /// Ordered result-layout sort keys.
    pub order_by: Vec<BoundOrderKey>,
    /// Trailing projection columns that exist only so ORDER BY can sort by
    /// unprojected source columns; they are trimmed after the sort.
    pub hidden_sort_columns: usize,
    /// Additional type-compatible SELECT branches concatenated in source order.
    pub union_all: Vec<BoundQuery>,
    /// Whether the union chain deduplicates rows (`UNION [DISTINCT]`).
    pub union_distinct: bool,
    /// `INTERSECT` / `EXCEPT` chain applied left-associatively after the
    /// union chain (`MySQL` distinct set semantics).
    pub set_ops: Vec<(BoundSetOpKind, BoundQuery)>,
    /// Optional normalized row limit.
    pub limit: Option<BoundLimit>,
    /// Recursive-CTE fixpoint: this query is the anchor and `member`
    /// re-executes against the working table until no new rows appear.
    pub recursive: Option<Box<BoundRecursive>>,
    /// For a correlated scalar aggregate subquery: the same question asked
    /// of a whole set of outer rows at once. The dependent path answers it
    /// from this form when it can and row by row otherwise.
    pub outer_set: Option<std::sync::Arc<OuterSetQuery>>,
    /// Why a subquery correlated to the enclosing query has no
    /// set-at-a-time form, for the profile to say.
    pub outer_set_refusal: Option<&'static str>,
    /// The one collation every text comparison in this plan uses.
    ///
    /// Resolved once, at the end of binding, so the row loop dispatches on a
    /// value it already holds rather than resolving anything per comparison.
    /// Defaults to [`DEFAULT_TEXT_COLLATION`] for a query that reads no text,
    /// where it is never consulted.
    pub text_collation: &'static str,
    /// How many levels its plan has, once it is the input of tables; zero
    /// before that. A table that reads it through its name adds its own.
    pub levels: usize,
}

impl BoundExpr {
    /// The collation this expression's own text operands share.
    ///
    /// `None` when it reads no text, or when it reads more than one collation.
    /// The caller decides what that means: a comparison spanning two
    /// collations has no defined answer and is refused, while a QUERY spanning
    /// two is perfectly answerable - each comparison inside it is consistent,
    /// and they simply do not have to agree with each other.
    #[must_use]
    pub fn text_collation(&self) -> Option<&'static str> {
        if let BoundExprKind::Scalar { function, args } = &self.kind {
            match function {
                ScalarFunction::Locate => return args[1].text_collation(),
                ScalarFunction::Instr | ScalarFunction::Field => return args[0].text_collation(),
                _ => {}
            }
        }
        Self::shared_text_collation(&[self])
    }

    /// This expression pinned to `collation` at `MySQL`'s explicit rung, the
    /// way a written `COLLATE` pins it - for a comparison resolved against
    /// operands the rewritten form no longer carries. An unsupported name
    /// leaves it as it was.
    #[must_use]
    pub fn collated(self, collation: &str) -> Self {
        let Some(named) = NamedCollation::from_name(collation) else {
            return self;
        };
        Self {
            data_type: self.data_type,
            nullable: self.nullable,
            kind: BoundExprKind::Scalar {
                function: ScalarFunction::Collate { collation: named },
                args: vec![self],
            },
        }
    }

    /// The collation several operands compare under together - both keys of
    /// a join, or an `IN` operand and its subquery's column - resolved as
    /// one comparison would resolve them.
    #[must_use]
    pub fn shared_text_collation(expressions: &[&Self]) -> Option<&'static str> {
        // Coercibility 0: one explicit COLLATE dictates the whole
        // comparison, whatever the columns underneath carry.
        let mut explicit = Vec::new();
        for expression in expressions {
            expression.collect_explicit_collations(&mut explicit);
        }
        explicit.sort_unstable();
        explicit.dedup();
        if let [only] = explicit.as_slice() {
            return comparison_collation(only);
        }
        let mut collations = Vec::new();
        for expression in expressions {
            expression.collect_source_collations(&mut collations);
        }
        if collations.is_empty() {
            for expression in expressions {
                expression.collect_encoded_collations(&mut collations);
            }
        }
        collations.sort_unstable();
        collations.dedup();
        match collations.as_slice() {
            // No column collation in play: JSON-derived text compares under
            // utf8mb4_bin, everything else under the session default - the
            // same ladder result_collation applies.
            [] if expressions
                .iter()
                .any(|expression| expression.reads_json_text()) =>
            {
                Some(BIN_TEXT_COLLATION)
            }
            [only] => comparison_collation(only),
            _ => comparison_collation(&aggregate_column_collations(&collations)?),
        }
    }
}

/// The shared queries a walk has entered. The statement is borrowed while it
/// lasts, so none of them moves.
type Seen = RefCell<std::collections::HashSet<*const BoundQuery>>;

impl BoundExpr {
    /// Whether any column this expression reads, at any depth, satisfies
    /// `test`.
    #[must_use]
    pub fn any_column(&self, test: &dyn Fn(&BoundColumn) -> bool) -> bool {
        self.any_column_unseen(test, &RefCell::default())
    }

    /// Calls `visit` for each subquery this expression holds, not for those
    /// inside them.
    fn each_subquery(&self, visit: &dyn Fn(&BoundQuery)) {
        crate::planning::visit();
        match &self.kind {
            BoundExprKind::ScalarSubquery(query) | BoundExprKind::ExistsSubquery { query, .. } => {
                visit(query);
            }
            BoundExprKind::InSubquery { expr, query, .. } => {
                expr.each_subquery(visit);
                visit(query);
            }
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => expr.each_subquery(visit),
            BoundExprKind::Binary { left, right, .. } => {
                left.each_subquery(visit);
                right.each_subquery(visit);
            }
            BoundExprKind::Scalar { args, .. } => {
                for arg in args {
                    arg.each_subquery(visit);
                }
            }
            BoundExprKind::Column(_)
            | BoundExprKind::GroupKey(_)
            | BoundExprKind::Aggregate(_)
            | BoundExprKind::Window(_)
            | BoundExprKind::Literal(_) => {}
        }
    }

    fn any_column_unseen(&self, test: &dyn Fn(&BoundColumn) -> bool, seen: &Seen) -> bool {
        match &self.kind {
            BoundExprKind::Column(column) => test(column),
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => expr.any_column_unseen(test, seen),
            BoundExprKind::Binary { left, right, .. } => {
                left.any_column_unseen(test, seen) || right.any_column_unseen(test, seen)
            }
            BoundExprKind::Scalar { args, .. } => {
                args.iter().any(|arg| arg.any_column_unseen(test, seen))
            }
            BoundExprKind::ScalarSubquery(query) | BoundExprKind::ExistsSubquery { query, .. } => {
                query.any_column_unseen(test, seen)
            }
            BoundExprKind::InSubquery { expr, query, .. } => {
                expr.any_column_unseen(test, seen) || query.any_column_unseen(test, seen)
            }
            BoundExprKind::GroupKey(_)
            | BoundExprKind::Aggregate(_)
            | BoundExprKind::Window(_)
            | BoundExprKind::Literal(_) => false,
        }
    }
}

impl BoundQuery {
    /// Whether any column read anywhere in this query - its own clauses,
    /// its derived inputs, its set-operation branches and the subqueries
    /// inside its expressions - satisfies `test`.
    ///
    /// A query that several tables share is looked at once.
    #[must_use]
    pub fn any_column(&self, test: &dyn Fn(&BoundColumn) -> bool) -> bool {
        self.any_column_unseen(test, &RefCell::default())
    }

    fn any_column_unseen(&self, test: &dyn Fn(&BoundColumn) -> bool, seen: &Seen) -> bool {
        crate::planning::check();
        self.any_own_part(&|expr| expr.any_column_unseen(test, seen), &|table| {
            table.input.as_ref().is_some_and(|input| {
                seen.borrow_mut().insert(std::sync::Arc::as_ptr(input))
                    && input.any_column_unseen(test, seen)
            })
        }) || self
            .union_all
            .iter()
            .any(|branch| branch.any_column_unseen(test, seen))
            || self
                .set_ops
                .iter()
                .any(|(_, right)| right.any_column_unseen(test, seen))
            || self
                .recursive
                .as_deref()
                .is_some_and(|recursive| recursive.member.any_column_unseen(test, seen))
    }

    /// How many levels the plan of this query has: queries inside each
    /// other, by whatever way one gets into another, and the joins of each.
    /// A plan is walked, copied and run by functions that call themselves.
    ///
    /// It is worked out from the query as it is. Whether a part of it was
    /// bound more than once, and what was bound before, makes no difference.
    pub(crate) fn plan_levels(&self) -> usize {
        crate::planning::visit();
        let inside = std::cell::Cell::new(0);
        let holds = |levels: usize| {
            inside.set(inside.get().max(levels));
            false
        };
        self.any_own_part(
            &|expr| {
                expr.each_subquery(&|query| {
                    holds(query.plan_levels());
                });
                false
            },
            &|table| {
                table.input.as_ref().is_some_and(|input| {
                    holds(match input.levels {
                        0 => input.plan_levels(),
                        levels => levels,
                    })
                })
            },
        );
        let joined = self.from.iter().map(|source| 1 + source.joins.len());
        let mut deepest = joined.sum::<usize>().max(1) + inside.get();
        for branch in &self.union_all {
            deepest = deepest.max(branch.plan_levels());
        }
        if let Some(recursive) = &self.recursive {
            deepest = deepest.max(recursive.member.plan_levels());
        }
        for (_, right) in &self.set_ops {
            deepest = deepest.max(right.plan_levels());
        }
        deepest
            + self
                .set_ops
                .len()
                .div_ceil(crate::depth::OPERATIONS_IN_A_LEVEL)
    }

    /// Whether `reads` holds for an expression of this query's own clauses
    /// or `table_reads` for a table of its FROM clause. Its branches are not
    /// looked at.
    fn any_own_part(
        &self,
        reads: &dyn Fn(&BoundExpr) -> bool,
        table_reads: &dyn Fn(&BoundTable) -> bool,
    ) -> bool {
        let window_reads = |window: &BoundWindow| {
            let function = match &window.function {
                WindowFunction::Aggregate(aggregate) => aggregate.expr.as_ref().is_some_and(reads),
                WindowFunction::Offset { expr, default, .. } => {
                    reads(expr) || default.as_deref().is_some_and(reads)
                }
                WindowFunction::Extreme { expr, .. } => reads(expr),
                WindowFunction::RowNumber
                | WindowFunction::Rank
                | WindowFunction::DenseRank
                | WindowFunction::NTile(_) => false,
            };
            function
                || window.partition_by.iter().any(reads)
                || window.order_by.iter().any(|key| reads(&key.expr))
        };
        self.projection.iter().any(|item| reads(&item.expr))
            || self.filter.as_ref().is_some_and(reads)
            || self.group_by.iter().any(reads)
            || self.aggregates.iter().any(|aggregate| {
                aggregate.expr.as_ref().is_some_and(reads)
                    || aggregate.order_within.iter().any(|(expr, _)| reads(expr))
            })
            || self.windows.iter().any(window_reads)
            || self.having.as_ref().is_some_and(reads)
            || self.from.iter().any(|source| {
                table_reads(&source.base)
                    || source.joins.iter().any(|join| {
                        table_reads(&join.table) || join.condition.as_ref().is_some_and(reads)
                    })
            })
    }

    /// Preserve a BIT declaration across direct derived and grouping projections.
    #[must_use]
    pub fn result_bit_width(&self, expr: &BoundExpr) -> Option<u8> {
        match &expr.kind {
            // A computed key is stored as its number.
            BoundExprKind::GroupKey(index) => match self.group_by.get(*index)? {
                key if matches!(key.kind, BoundExprKind::Column(_)) => key.bit_width(),
                _ => None,
            },
            // MIN and MAX answer one of the values; as a window they answer
            // from the stored rows, a number.
            BoundExprKind::Aggregate(index) => {
                let aggregate = self
                    .aggregates
                    .get(index.checked_sub(self.group_by.len())?)?;
                matches!(
                    aggregate.function,
                    AggregateFunction::Minimum | AggregateFunction::Maximum
                )
                .then(|| aggregate.expr.as_ref()?.bit_width())?
            }
            BoundExprKind::Scalar { .. } if self.distinct => None,
            _ => expr.bit_width(),
        }
    }

    /// The BIT width of output column `index`: the widest branch's, where
    /// every branch of a set operation is a BIT or NULL. Beside anything else
    /// the column is that type's.
    #[must_use]
    pub fn output_bit_width(&self, index: usize) -> Option<u8> {
        let mut widest = None;
        let branches = self
            .union_all
            .iter()
            .chain(self.set_ops.iter().map(|(_, branch)| branch));
        let own = self.projection.get(index)?;
        if !matches!(own.expr.kind, BoundExprKind::Literal(Value::Null)) {
            widest = Some(self.result_bit_width(&own.expr)?);
        }
        for branch in branches {
            let other = branch.projection.get(index)?;
            if !matches!(other.expr.kind, BoundExprKind::Literal(Value::Null)) {
                widest = widest.max(Some(branch.output_bit_width(index)?));
            }
        }
        widest
    }

    /// Resolve binary width across grouping, aggregate and derived layouts.
    #[must_use]
    pub fn result_binary_width(&self, expr: &BoundExpr) -> Option<u32> {
        if expr.data_type != Some(DataType::Binary) {
            return None;
        }
        match &expr.kind {
            BoundExprKind::GroupKey(index) => self.result_binary_width(self.group_by.get(*index)?),
            BoundExprKind::Aggregate(index) => {
                self.result_binary_width(self.aggregates.get(*index)?.expr.as_ref()?)
            }
            BoundExprKind::Window(index) => match &self.windows.get(*index)?.function {
                WindowFunction::Aggregate(aggregate) => {
                    self.result_binary_width(aggregate.expr.as_ref()?)
                }
                WindowFunction::Offset { expr, .. } | WindowFunction::Extreme { expr, .. } => {
                    self.result_binary_width(expr)
                }
                _ => None,
            },
            _ => expr.binary_width(),
        }
    }

    /// Every distinct text collation this query COMPARES, deduplicated.
    ///
    /// Only comparing positions count. Handing a column back to the client
    /// unchanged is collation-independent - the bytes are copied, never
    /// ordered - so a query may project a collation the executor cannot
    /// compare and still be perfectly answerable. Refusing those would take
    /// away `SELECT name FROM legacy`, which has exactly one right answer.
    ///
    /// Projections therefore enter only when something orders them: `DISTINCT`
    /// compares every projected row against every other, and an `ORDER BY` key
    /// is a projection index.
    #[must_use]
    pub fn source_collations(&self) -> Vec<String> {
        let mut collations = Vec::new();
        self.gather_source_collations(&mut collations);
        collations.sort_unstable();
        collations.dedup();
        collations
    }

    fn gather_source_collations(&self, collations: &mut Vec<String>) {
        for from in &self.from {
            for join in &from.joins {
                if let Some(condition) = &join.condition {
                    condition.collect_source_collations(collations);
                }
            }
        }
        if self.distinct {
            for projection in &self.projection {
                collect_comparison_collations(&projection.expr, collations);
            }
        } else {
            for key in &self.order_by {
                if let Some(projection) = self.projection.get(key.index) {
                    collect_comparison_collations(&projection.expr, collations);
                }
            }
        }
        for expr in self.filter.iter().chain(self.having.iter()) {
            expr.collect_source_collations(collations);
        }
        for expr in &self.group_by {
            expr.collect_source_collations(collations);
        }
        for aggregate in &self.aggregates {
            if let Some(expr) = &aggregate.expr {
                expr.collect_source_collations(collations);
            }
            for (expr, _) in &aggregate.order_within {
                expr.collect_source_collations(collations);
            }
        }
        for window in &self.windows {
            for expr in &window.partition_by {
                expr.collect_source_collations(collations);
            }
        }
        for branch in &self.union_all {
            branch.gather_source_collations(collations);
        }
        for (_, branch) in &self.set_ops {
            branch.gather_source_collations(collations);
        }
        if let Some(recursive) = &self.recursive {
            recursive.member.gather_source_collations(collations);
        }
    }

    /// Returns the text collation of a query-layout expression.
    ///
    /// Grouping, aggregation, and window lowering replace result-bearing
    /// expressions with positional slots. Resolve those slots through the
    /// owning query so client and derived-table metadata retains the source
    /// collation instead of silently falling back to the connection default.
    #[must_use]
    pub fn result_collation(&self, expr: &BoundExpr) -> Option<String> {
        if expr.data_type != Some(DataType::Utf8) {
            return None;
        }
        let mut collations = Vec::new();
        self.collect_result_collations(expr, &mut collations);
        collations.sort_unstable();
        collations.dedup();
        match collations.as_slice() {
            [] => Some(DEFAULT_TEXT_COLLATION.to_owned()),
            [collation] => Some(collation.clone()),
            _ => Some(
                aggregate_column_collations(&collations)
                    .unwrap_or_else(|| format!("{MIXED_COLLATION_PREFIX}{}", collations.join(","))),
            ),
        }
    }

    fn collect_result_collations(&self, expr: &BoundExpr, collations: &mut Vec<String>) {
        crate::planning::visit();
        match &expr.kind {
            BoundExprKind::GroupKey(index) => {
                if let Some(group) = self.group_by.get(*index) {
                    self.collect_result_collations(group, collations);
                }
            }
            BoundExprKind::Aggregate(slot) => {
                let aggregate = slot
                    .checked_sub(self.group_by.len())
                    .and_then(|index| self.aggregates.get(index));
                if let Some(expr) = aggregate.and_then(|aggregate| aggregate.expr.as_ref()) {
                    self.collect_result_collations(expr, collations);
                }
            }
            BoundExprKind::Window(index) => {
                let Some(window) = self.windows.get(*index) else {
                    return;
                };
                match &window.function {
                    WindowFunction::Aggregate(aggregate) => {
                        if let Some(expr) = &aggregate.expr {
                            self.collect_result_collations(expr, collations);
                        }
                    }
                    WindowFunction::Offset { expr, default, .. } => {
                        self.collect_result_collations(expr, collations);
                        if let Some(default) = default {
                            self.collect_result_collations(default, collations);
                        }
                    }
                    WindowFunction::Extreme { expr, .. } => {
                        self.collect_result_collations(expr, collations);
                    }
                    WindowFunction::RowNumber
                    | WindowFunction::Rank
                    | WindowFunction::DenseRank
                    | WindowFunction::NTile(_) => {}
                }
            }
            BoundExprKind::Column(column) => {
                if column.data_type == DataType::Utf8 {
                    collations.push(
                        column
                            .collation
                            .clone()
                            .unwrap_or_else(|| DEFAULT_TEXT_COLLATION.to_owned()),
                    );
                }
            }
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => {
                self.collect_result_collations(expr, collations);
            }
            BoundExprKind::Binary { left, right, .. } => {
                self.collect_result_collations(left, collations);
                self.collect_result_collations(right, collations);
            }
            BoundExprKind::Scalar { function, args } => {
                // Mirror collect_source_collations' ladder: COLLATE pins the
                // collation outright, and a JSON string producer's output is
                // utf8mb4_bin no matter what flowed in. Without this a
                // derived table or CTE column built from ->> recorded the
                // session default, and DISTINCT above the boundary folded
                // case variants MySQL keeps apart (a reported collation case).
                match function {
                    ScalarFunction::Collate { collation }
                    | ScalarFunction::TextCharset(_, collation)
                    | ScalarFunction::RawText(_, collation) => {
                        collations.push(collation.as_str().to_owned());
                        return;
                    }
                    ScalarFunction::DecodeText(charset) | ScalarFunction::CoerceText(charset) => {
                        collations.push(charset.default_collation().to_owned());
                        return;
                    }
                    _ => {}
                }
                if json_text_producer(*function) {
                    collations.push(BIN_TEXT_COLLATION.to_owned());
                    return;
                }
                for argument in args {
                    self.collect_result_collations(argument, collations);
                }
            }
            BoundExprKind::ScalarSubquery(query) => {
                if let Some(projection) = query.projection.first() {
                    query.collect_result_collations(&projection.expr, collations);
                }
            }
            BoundExprKind::InSubquery { expr, query, .. } => {
                self.collect_result_collations(expr, collations);
                if let Some(projection) = query.projection.first() {
                    query.collect_result_collations(&projection.expr, collations);
                }
            }
            BoundExprKind::ExistsSubquery { .. } | BoundExprKind::Literal(_) => {}
        }
    }
}

/// The recursive half of a `WITH RECURSIVE` common table expression.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundRecursive {
    /// Synthetic database identity of the working table.
    pub database_id: DatabaseId,
    /// Synthetic table identity of the working table.
    pub table_id: TableId,
    /// Recursive member; scans of the working identity read the previous
    /// iteration's delta.
    pub member: BoundQuery,
    /// `UNION [DISTINCT]` recursion deduplicates against all produced rows.
    pub distinct: bool,
    /// The CTE's own `LIMIT`: recursion stops once it has produced
    /// `offset + count` rows, as `MySQL` stops it.
    pub limit: Option<BoundLimit>,
}
