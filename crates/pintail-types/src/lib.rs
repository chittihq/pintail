//! Shared value, type, schema, and error model for Pintail.
//!
//! This crate deliberately has no dependencies on other Pintail crates. The
//! storage, replication, query, and protocol modules all cross this seam with
//! the same typed row representation.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod canonical;
mod charset;
mod json;
mod names;
mod row;
mod schema;
mod value;
mod wide;

pub use canonical::{
    DurationText, ZERO_DATE_DAYS, ZERO_DATETIME_MICROS, civil_from_days, div_decimal_round_half_up,
    duration_fraction_digits, exact_time_text, format_date_days, format_date_units,
    format_datetime_micros, format_datetime_units, format_decimal_scaled, format_time_micros,
    parse_date_days, parse_date_units, parse_datetime_lenient_micros, parse_datetime_micros,
    parse_datetime_units, parse_decimal_rounded, parse_decimal_scaled, parse_time_micros,
    read_duration_text, round_micros_to_fsp,
};
pub use charset::{CharacterSet, utf8_prefix};
pub use json::{mysql_json_document_text, mysql_json_double_text, mysql_json_text};
pub use names::{TableNames, asked_for, in_any_case, same_in_any_case};
pub use row::{KeyPart, PrimaryKey, StoredRow};
pub use schema::{Column, KeyMode, SchemaError, TableSchema, declaration_labels};
pub use value::{DataType, DecimalQuotient, Float64, NATIVE_DECIMAL_MAX_PRECISION, Value};
pub use wide::{WideInt, format_decimal_wide, parse_decimal_wide, parse_decimal_wide_rounded};
