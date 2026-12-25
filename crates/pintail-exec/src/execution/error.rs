//! Physical planning and execution failures.

use std::fmt;

use pintail_catalog::{DatabaseId, TableId};

use crate::BatchError;

use super::budget::MemoryScope;

/// The spatial error classes, each its own `MySQL` error code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpatialError {
    /// 3033: two geometries in different spatial reference systems.
    DifferentSrids,
    /// 3037: bytes or text that are not a valid geometry.
    InvalidData,
    /// 3516: a geometry of a type the function does not take.
    UnexpectedType,
    /// 3617: a latitude outside [-90, 90].
    LatitudeRange,
    /// 3616: a longitude outside (-180, 180].
    LongitudeRange,
    /// 3726: a geographic-only function over a Cartesian geometry.
    NotGeographic,
    /// 1235: a spatial reference system or combination Pintail does not
    /// compute.
    Unsupported,
}

/// Why a regular expression was refused or its match stopped, each its own
/// `MySQL` error code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegexError {
    /// 3685: a pattern neither matcher reads.
    IllegalArgument,
    /// 3694: a back-reference to a group the pattern does not have.
    InvalidBackReference,
    /// 3695: a look-behind with no bounded length.
    LookBehindLimit,
    /// 3698: the backtracking stack reached its ceiling.
    StackOverflow,
    /// 3699: the match took more steps than a match may.
    Timeout,
    /// 4007: a `{n,m}` count larger than a pattern may name.
    NumberTooBig,
    /// 3686: a replacement names a numbered group the pattern does not have.
    IndexOutOfBounds,
    /// 3887: a replacement's `$` starts no group reference, or names a
    /// group the pattern does not have.
    InvalidCaptureGroupName,
}

impl RegexError {
    /// The text `MySQL` reports for the class.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::IllegalArgument => "Illegal argument to a regular expression.",
            Self::InvalidBackReference => "Invalid back-reference in regular expression.",
            Self::LookBehindLimit => {
                "The look-behind assertion exceeds the limit in regular expression."
            }
            Self::StackOverflow => "Overflow in the regular expression backtrack stack.",
            Self::Timeout => "Timeout exceeded in regular expression match.",
            Self::NumberTooBig => "Decimal number in regular expression is too large.",
            Self::IndexOutOfBounds => "Index out of bounds in regular expression search.",
            Self::InvalidCaptureGroupName => "A capture group has an invalid name.",
        }
    }
}

/// Physical planning or execution failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExecError {
    /// A logical operator has no physical implementation yet.
    UnsupportedOperator(&'static str),
    /// A join predicate is not a single cross-input equality yet.
    UnsupportedJoinCondition,
    /// A scalar subquery produced more than one row.
    ScalarSubqueryRows {
        /// Actual result cardinality.
        rows: usize,
    },
    /// A physical plan violates an internal layout invariant.
    InvalidPhysicalPlan(&'static str),
    /// A source returned a malformed batch.
    InvalidBatch(&'static str),
    /// A compiled expression cannot find its stable input column.
    MissingColumn {
        /// Query-visible relation.
        relation: String,
        /// Source column.
        column: String,
    },
    /// An expression operation received an impossible bound type.
    InvalidExpressionType,
    /// A function was called with arguments it has no answer for; the
    /// function's name as `MySQL` reports it.
    WrongArguments(&'static str),
    /// A regular expression that cannot be compiled, or whose match was
    /// stopped at a limit.
    Regex(RegexError),
    /// Binary bitwise arguments differ in byte length.
    BinaryBitwiseLength,
    /// Aggregate bitwise arguments exceed the supported 511-byte width.
    BinaryBitwiseAggregateWidth,
    /// A path that can select several values, given to a function that
    /// takes one target (3149).
    JsonPathWildcard,
    /// A JSON path expression does not parse; `position` is where `MySQL`'s
    /// parser stood when it stopped.
    InvalidJsonPath {
        /// Character offset the error names.
        position: usize,
    },
    /// A `JSON_TABLE` could not produce its rows: a document that is not
    /// JSON, a `DEFAULT` its column cannot hold, or a column whose `ERROR
    /// ON EMPTY` or `ERROR ON ERROR` clause applied. Carries `MySQL`'s text.
    JsonTable(String),
    /// A value left its type's range; `MySQL`'s message names the expression.
    OutOfRange(String),
    /// Text that is not a value of the type it is compared as (1525);
    /// `MySQL`'s message names the type and the text.
    IncorrectValue(String),
    /// A spatial function refused its arguments; `MySQL`'s message.
    Spatial {
        /// Which of `MySQL`'s spatial error classes this is.
        kind: SpatialError,
        /// The message, worded as `MySQL` words it.
        message: String,
    },
    /// Numeric evaluation exceeded the bound result type.
    NumericOverflow,
    /// Binary numeric coercion encountered invalid UTF-8.
    InvalidUtf8Number,
    /// Bytes cannot be converted to an explicitly required character set.
    CharacterConversion(pintail_types::CharacterSet),
    /// A date/time value or operation is outside the supported `MySQL` range.
    InvalidDateTime,
    /// A recursive CTE did not converge within the iteration cap.
    RecursionDepthExceeded {
        /// Iteration cap (`MySQL`'s `cte_max_recursion_depth` default).
        limit: u64,
    },
    /// The configured statement execution deadline elapsed.
    QueryTimedOut,
    /// The client or caller abandoned the running query.
    QueryCancelled,
    /// A source-specific failure.
    Source(String),
    /// The scan provider was configured twice for one stable table.
    DuplicateSnapshot {
        /// Stable database identity.
        database_id: DatabaseId,
        /// Stable table identity.
        table_id: TableId,
    },
    /// The table's copy from its source has not completed, so its reader
    /// would answer from a partial or empty store.
    TableNotReady {
        /// The table's name as the source knows it.
        table: String,
    },
    /// The table's store could not be opened, so a read of it would answer
    /// from nothing. The rest of its database still reads.
    TableUnreadable {
        /// The table's name and why its store could not be opened.
        detail: String,
    },
    /// The scan provider has no pinned reader for a stable table.
    MissingSnapshot {
        /// Stable database identity.
        database_id: DatabaseId,
        /// Stable table identity.
        table_id: TableId,
    },
    /// The pinned reader and bound catalog used different schema versions.
    SnapshotSchemaChanged {
        /// Stable database identity.
        database_id: DatabaseId,
        /// Stable table identity.
        table_id: TableId,
        /// Version used while binding.
        expected: u32,
        /// Version pinned by storage.
        actual: u32,
    },
    /// The hard per-query memory cap would be exceeded.
    MemoryLimitExceeded {
        /// Bytes already reserved.
        used: usize,
        /// Additional transient or persistent bytes requested.
        requested: usize,
        /// The ceiling that was hit.
        limit: usize,
        /// Which ceiling: one query's own, or the process-wide budget.
        scope: MemoryScope,
    },
    /// A batch invariant was violated.
    Batch(BatchError),
}

impl fmt::Display for ExecError {
    #[allow(clippy::too_many_lines)] // one arm for each error
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedOperator(operator) => {
                write!(formatter, "physical operator {operator} is not implemented")
            }
            Self::UnsupportedJoinCondition => formatter
                .write_str("join ON clause has no equality between the two inputs to join on"),
            Self::ScalarSubqueryRows { rows } => {
                write!(formatter, "scalar subquery produced {rows} rows")
            }
            Self::RecursionDepthExceeded { limit } => write!(
                formatter,
                "recursive query aborted after {} iterations (cte_max_recursion_depth = {limit})",
                limit + 1
            ),
            Self::QueryTimedOut => formatter
                .write_str("query execution was interrupted after max_execution_time elapsed"),
            Self::QueryCancelled => formatter.write_str("query execution was cancelled"),
            Self::InvalidPhysicalPlan(message) => {
                write!(formatter, "invalid physical plan: {message}")
            }
            Self::InvalidBatch(message) => write!(formatter, "invalid source batch: {message}"),
            Self::MissingColumn { relation, column } => {
                write!(formatter, "physical input is missing {relation}.{column}")
            }
            Self::InvalidExpressionType => {
                formatter.write_str("bound expression has an invalid physical type")
            }
            Self::WrongArguments(name) => write!(formatter, "Incorrect arguments to {name}"),
            Self::Regex(kind) => formatter.write_str(kind.message()),
            Self::BinaryBitwiseLength => formatter.write_str("Binary operands of bitwise operators must be of equal length"),
            Self::BinaryBitwiseAggregateWidth => formatter.write_str("Aggregate bitwise functions cannot accept arguments longer than 511 bytes; consider using the SUBSTRING() function"),
            Self::JsonPathWildcard => formatter.write_str(
                "In this situation, path expressions may not contain the * and ** tokens or an array range.",
            ),
            Self::InvalidJsonPath { position } => write!(
                formatter,
                "Invalid JSON path expression. The error is around character position {position}."
            ),
            Self::JsonTable(message) => formatter.write_str(message),
            Self::OutOfRange(message)
            | Self::IncorrectValue(message)
            | Self::Spatial { message, .. } => {
                formatter.write_str(message)
            }
            Self::NumericOverflow => formatter.write_str("numeric expression overflow"),
            Self::CharacterConversion(charset) => write!(formatter, "Cannot convert string from binary to {}", charset.default_collation().split('_').next().unwrap_or("text")),
            Self::InvalidUtf8Number => {
                formatter.write_str("binary value is not valid UTF-8 for numeric coercion")
            }
            Self::InvalidDateTime => formatter.write_str("invalid MySQL date/time value"),
            Self::Source(message) => write!(formatter, "scan source failed: {message}"),
            Self::DuplicateSnapshot {
                database_id,
                table_id,
            } => write!(
                formatter,
                "snapshot provider repeats database {} table {}",
                database_id.get(),
                table_id.get()
            ),
            Self::TableNotReady { table } => write!(
                formatter,
                "table {table} is still being copied from its source; retry once its snapshot completes"
            ),
            Self::TableUnreadable { detail } => formatter.write_str(detail),
            Self::MissingSnapshot {
                database_id,
                table_id,
            } => write!(
                formatter,
                "no pinned snapshot for database {} table {}",
                database_id.get(),
                table_id.get()
            ),
            Self::SnapshotSchemaChanged {
                database_id,
                table_id,
                expected,
                actual,
            } => write!(
                formatter,
                "snapshot schema changed for database {} table {}: bound version {expected}, pinned version {actual}",
                database_id.get(),
                table_id.get()
            ),
            Self::MemoryLimitExceeded {
                used,
                limit,
                scope: MemoryScope::Planning,
                ..
            } => write!(
                formatter,
                "planning the statement took {} MB, more than its memory limit of {} MB: a table \
                 expression or an operand that is read many times is copied for every reader; \
                 raise PINTAIL_QUERY_MEMORY_LIMIT_BYTES or read them fewer times",
                used >> 20,
                limit >> 20
            ),
            Self::MemoryLimitExceeded {
                used,
                limit,
                scope: MemoryScope::PlanningTogether,
                ..
            } => write!(
                formatter,
                "the server has no memory left to plan the statement: {} MB are in use of the {} MB \
                 that planning may fill; run it again when others have finished, or raise \
                 PINTAIL_TOTAL_QUERY_MEMORY_LIMIT_BYTES",
                used >> 20,
                limit >> 20
            ),
            Self::MemoryLimitExceeded {
                used,
                requested,
                limit,
                scope,
            } => write!(
                formatter,
                "{} memory limit exceeded: {used} bytes used, {requested} requested, {limit} limit",
                scope.describe()
            ),
            Self::Batch(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ExecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Batch(error) => Some(error),
            _ => None,
        }
    }
}

impl From<BatchError> for ExecError {
    fn from(error: BatchError) -> Self {
        Self::Batch(error)
    }
}
