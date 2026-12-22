//! A JSON constant compared with an integer column, as `MySQL` compares it.
//!
//! Measured against `MySQL` 8.4: beside a BIGINT column (signed or
//! unsigned) `MySQL` stores the constant into the column's type before
//! running the statement - its integer reading: a double rounded half to
//! even, a string's leading digits, `true` 1, `null` and containers 0 - and
//! compares integers, so `9007199254740993` stays exact and `"2"` equals 2.
//! It keeps that only when the value fits and the stored integer equals the
//! constant read as a double, so `2.5` and `"1.5"` are not converted.
//! Beside a YEAR column only a JSON number is stored: rounded half away
//! from zero, 0-69 as 2000-2069, 70-99 as 1970-1999, 1901-2155 as itself.
//! Beside a smaller integer column, and wherever the value is not kept, the
//! pair compares by the JSON order, the column read as a JSON integer.
//!
//! This module is that rule, in one place: the binder reads it to type a
//! `NULLIF` whose JSON constant is written in the statement, the executor
//! applies it per row, and the optimizer applies it once when the constant
//! folds, turning the pair into an ordinary integer comparison or a
//! JSON-order one.

use std::fmt::Write as _;

use pintail_types::{DataType, Value};

/// The integer `MySQL` compares a JSON constant as beside an integer column
/// of type `column`, or `None` where it keeps the JSON comparison.
#[must_use]
pub fn json_constant_for_column(json: &str, column: DataType) -> Option<Value> {
    let document: serde_json::Value = serde_json::from_str(json).ok()?;
    if column == DataType::Year {
        return year_reading(&document).map(Value::UInt64);
    }
    let (min, max, unsigned): (i128, i128, bool) = match column {
        DataType::Int64 => (i128::from(i64::MIN), i128::from(i64::MAX), false),
        DataType::UInt64 => (0, i128::from(u64::MAX), true),
        _ => return None,
    };
    // A JSON decimal (`9007199254740993.00`, a DECIMAL cast to JSON) is
    // stored from its digits, never through a double.
    let integer = match (&document, integral_decimal(json.trim())) {
        (serde_json::Value::Number(number), Some(exact)) if number.is_f64() => exact,
        _ => integer_reading(&document)?,
    };
    if integer < min || integer > max {
        return None;
    }
    // Kept only when the stored integer is the constant, read as MySQL
    // reads both for this check: as doubles, where -0 equals 0.
    #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
    let changed = integer as f64 != real_reading(&document);
    if changed {
        return None;
    }
    Some(if unsigned {
        Value::UInt64(u64::try_from(integer).ok()?)
    } else {
        Value::Int64(i64::try_from(integer).ok()?)
    })
}

/// The integer a plain decimal text with a zero fraction spells
/// (`-12.00`), or `None`: a JSON decimal read from its digits.
#[must_use]
pub fn integral_decimal(text: &str) -> Option<i128> {
    let (whole, fraction) = text.split_once('.')?;
    let digits = whole.strip_prefix('-').unwrap_or(whole);
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte == b'0')
    {
        return None;
    }
    whole.parse().ok()
}

/// A JSON number as `MySQL` stores it into a YEAR column; `None` for any
/// other JSON value and for a number no year is read from.
fn year_reading(document: &serde_json::Value) -> Option<u64> {
    let serde_json::Value::Number(number) = document else {
        return None;
    };
    let value = number.as_f64()?;
    // Measured: -0.0 is not stored as a year, where 0 is 2000.
    if value.is_sign_negative() {
        return None;
    }
    let value = value.round();
    if !(0.0..=2155.0).contains(&value) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // within 0..=2155
    let year = value as u64;
    match year {
        0..=69 => Some(2000 + year),
        70..=99 => Some(1900 + year),
        1901..=2155 => Some(year),
        _ => None,
    }
}

/// The JSON value `NULLIF(json, column)` answers beside a column the
/// constant is stored into: the stored integer, or the constant itself
/// where it is not stored.
#[must_use]
pub fn json_constant_as_stored(json: &str, column: DataType) -> String {
    match json_constant_for_column(json, column) {
        Some(Value::Int64(value)) => value.to_string(),
        Some(Value::UInt64(value)) => value.to_string(),
        _ => json.to_owned(),
    }
}

/// A JSON value's integer reading, as `MySQL` stores it into an integer
/// column; `None` where it overflows.
fn integer_reading(document: &serde_json::Value) -> Option<i128> {
    Some(match document {
        serde_json::Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                i128::from(value)
            } else if let Some(value) = number.as_u64() {
                i128::from(value)
            } else {
                let value = number.as_f64()?.round_ties_even();
                if !value.is_finite() || value.abs() >= 1e38 {
                    return None;
                }
                #[allow(clippy::cast_possible_truncation)] // bounded above
                {
                    value as i128
                }
            }
        }
        serde_json::Value::String(text) => leading_integer(text)?,
        serde_json::Value::Bool(flag) => i128::from(*flag),
        serde_json::Value::Null | serde_json::Value::Array(_) | serde_json::Value::Object(_) => 0,
    })
}

/// A JSON value read as a double, as `MySQL` reads it for the BIGINT check.
fn real_reading(document: &serde_json::Value) -> f64 {
    match document {
        serde_json::Value::Number(number) => number.as_f64().unwrap_or(0.0),
        serde_json::Value::String(text) => leading_real(text),
        serde_json::Value::Bool(flag) => f64::from(u8::from(*flag)),
        serde_json::Value::Null | serde_json::Value::Array(_) | serde_json::Value::Object(_) => 0.0,
    }
}

/// The integer a string starts with (blanks, a sign, digits); 0 for none,
/// `None` past the BIGINT UNSIGNED range.
fn leading_integer(text: &str) -> Option<i128> {
    let text = text.trim_start_matches([' ', '\t', '\n', '\r']);
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = &rest[..rest.bytes().take_while(u8::is_ascii_digit).count()];
    let value = if digits.is_empty() {
        0
    } else {
        digits.parse::<u64>().ok().map(i128::from)?
    };
    Some(if negative { -value } else { value })
}

/// The double a string starts with; 0 for none.
fn leading_real(text: &str) -> f64 {
    let text = text.trim_start_matches([' ', '\t', '\n', '\r']);
    let bytes = text.as_bytes();
    let mut end = usize::from(matches!(bytes.first(), Some(b'-' | b'+')));
    let mut digits = 0;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
        digits += 1;
    }
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return 0.0;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'-' | b'+')) {
            exponent += 1;
        }
        if bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            end = exponent;
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
        }
    }
    text[..end].parse().unwrap_or(0.0)
}

/// A JSON value's double reading, as `MySQL` compares it in BETWEEN beside
/// numbers.
#[must_use]
pub fn json_real(json: &str) -> Option<f64> {
    serde_json::from_str(json)
        .ok()
        .map(|document| real_reading(&document))
}

/// Whether `ordering` (column against constant) satisfies `op`.
#[must_use]
pub fn satisfies(op: crate::BinaryOp, ordering: std::cmp::Ordering) -> Option<bool> {
    use crate::BinaryOp;
    Some(match op {
        BinaryOp::Equal => ordering.is_eq(),
        BinaryOp::NotEqual => ordering.is_ne(),
        BinaryOp::Less => ordering.is_lt(),
        BinaryOp::LessOrEqual => ordering.is_le(),
        BinaryOp::Greater => ordering.is_gt(),
        BinaryOp::GreaterOrEqual => ordering.is_ge(),
        _ => return None,
    })
}

/// An integer column's value compared with a converted constant.
#[must_use]
pub fn compare_integers(column: &Value, constant: &Value) -> Option<std::cmp::Ordering> {
    let read = |value: &Value| match value {
        Value::Int64(value) => Some(i128::from(*value)),
        Value::UInt64(value) => Some(i128::from(*value)),
        Value::Boolean(value) => Some(i128::from(*value)),
        _ => None,
    };
    Some(read(column)?.cmp(&read(constant)?))
}

/// An integer column's value as JSON text, for the JSON-order comparison.
#[must_use]
pub fn integer_json_text(column: &Value) -> Option<String> {
    match column {
        Value::Int64(value) => Some(value.to_string()),
        Value::UInt64(value) => Some(value.to_string()),
        Value::Boolean(value) => Some(u8::from(*value).to_string()),
        _ => None,
    }
}

/// The double `MySQL`'s JSON parser reads a number written as `text` to,
/// or `None` for a number it keeps as an integer (no fraction, no
/// exponent, within 64 bits) or text that is no number.
///
/// `MySQL` parses JSON text in `RapidJSON`'s default (not full-precision)
/// mode: the digits go into a 64-bit integer until it would pass 2^64 (in
/// the integer part) or 2^53 - 1 (in the fraction), the rest of up to 17
/// significant digits are added in double arithmetic, and the result is
/// multiplied or divided once by a power of ten. That differs from the
/// nearest double for many numbers past 15 digits (`9007199254740993.5` is
/// read as 9007199254740992); measured to agree with `MySQL` 8.4 on four
/// thousand random numbers of 14 to 20 digits.
#[must_use]
#[allow(clippy::too_many_lines)] // the parser's steps, in its order
pub fn mysql_json_double(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let digit = |index: usize| {
        bytes
            .get(index)
            .filter(|byte| byte.is_ascii_digit())
            .map(|byte| byte - b'0')
    };
    let mut index = 0;
    let negative = bytes.first() == Some(&b'-');
    if negative {
        index += 1;
    }
    let mut integer: u64 = 0;
    let mut double = 0.0_f64;
    let mut use_double = false;
    let mut significant = 0_u32;
    match digit(index) {
        Some(0) => index += 1,
        Some(first) => {
            integer = u64::from(first);
            index += 1;
            let (limit, last) = if negative {
                (0x0CCC_CCCC_CCCC_CCCC_u64, 8)
            } else {
                (0x1999_9999_9999_9999_u64, 5)
            };
            while let Some(next) = digit(index) {
                if integer >= limit && (integer != limit || next > last) {
                    break;
                }
                integer = integer * 10 + u64::from(next);
                significant += 1;
                index += 1;
            }
            if digit(index).is_some() {
                use_double = true;
                #[allow(clippy::cast_precision_loss)] // as the parser does
                {
                    double = integer as f64;
                }
                while let Some(next) = digit(index) {
                    double = double * 10.0 + f64::from(next);
                    index += 1;
                }
            }
        }
        None => return None,
    }
    let mut fraction_exponent = 0_i32;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        digit(index)?;
        if !use_double {
            while let Some(next) = digit(index) {
                if integer > 0x001F_FFFF_FFFF_FFFF {
                    break;
                }
                integer = integer * 10 + u64::from(next);
                fraction_exponent -= 1;
                if integer != 0 {
                    significant += 1;
                }
                index += 1;
            }
            #[allow(clippy::cast_precision_loss)] // as the parser does
            {
                double = integer as f64;
            }
            use_double = true;
        }
        while let Some(next) = digit(index) {
            if significant < 17 {
                double = double * 10.0 + f64::from(next);
                fraction_exponent -= 1;
                if double > 0.0 {
                    significant += 1;
                }
            }
            index += 1;
        }
    }
    let mut exponent = 0_i32;
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if !use_double {
            #[allow(clippy::cast_precision_loss)] // as the parser does
            {
                double = integer as f64;
            }
            use_double = true;
        }
        let negative_exponent = bytes.get(index) == Some(&b'-');
        if matches!(bytes.get(index), Some(b'-' | b'+')) {
            index += 1;
        }
        digit(index)?;
        while let Some(next) = digit(index) {
            exponent = exponent.saturating_mul(10).saturating_add(i32::from(next));
            index += 1;
        }
        if negative_exponent {
            exponent = -exponent;
        }
    }
    if index != bytes.len() || !use_double {
        return None;
    }
    let power = exponent.saturating_add(fraction_exponent);
    let scaled = |value: f64, power: i32| -> f64 {
        if power < -308 {
            0.0
        } else if power >= 0 {
            value * power_of_ten(power)
        } else {
            value / power_of_ten(-power)
        }
    };
    let value = if power < -308 {
        scaled(scaled(double, -308), power + 308)
    } else {
        scaled(double, power)
    };
    value
        .is_finite()
        .then_some(if negative { -value } else { value })
}

/// 10^`power` as the double the parser's table holds (`1e<power>`).
fn power_of_ten(power: i32) -> f64 {
    format!("1e{power}").parse().unwrap_or(f64::INFINITY)
}

/// `text`, a JSON document written in the statement, with each number
/// `MySQL` reads as a double written as that double (see
/// [`mysql_json_double`]), so that any later reading of the text is
/// `MySQL`'s. Applied once, where text becomes JSON.
#[must_use]
pub fn with_mysql_numbers(text: &str) -> std::borrow::Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut output: Option<String> = None;
    let mut copied = 0;
    let mut index = 0;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            match byte {
                b'\\' => index += 1,
                b'"' => in_string = false,
                _ => {}
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            index += 1;
            continue;
        }
        if byte == b'-' || byte.is_ascii_digit() {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_digit()
                    || matches!(bytes[index], b'-' | b'+' | b'.' | b'e' | b'E'))
            {
                index += 1;
            }
            let token = &text[start..index];
            // Every number the parser reads as a double is written as that
            // double, so a later reading never takes its digits for an
            // integer (`9007199254740993.00` is 9007199254740992).
            if let Some(mysql) = mysql_json_double(token) {
                let output = output.get_or_insert_with(String::new);
                output.push_str(&text[copied..start]);
                // The shortest form that reads back to the same double, in
                // exponent form as MySQL prints large doubles: never the
                // digits of a fixed-point form past 2^53, which no reader may
                // take for an exact integer.
                let _ = write!(output, "{mysql:e}");
                copied = index;
            }
            continue;
        }
        index += 1;
    }
    match output {
        Some(mut output) => {
            output.push_str(&text[copied..]);
            std::borrow::Cow::Owned(output)
        }
        None => std::borrow::Cow::Borrowed(text),
    }
}

#[cfg(test)]
mod tests {
    use super::json_constant_for_column;
    use pintail_types::{DataType, Value};

    #[test]
    fn a_json_constant_converts_as_mysql_stores_it_into_the_column() {
        let int = |text: &str, column| json_constant_for_column(text, column);
        // Exact integers past 2^53 stay exact.
        assert_eq!(
            int("9007199254740993", DataType::Int64),
            Some(Value::Int64(9_007_199_254_740_993))
        );
        assert_eq!(
            int("9223372036854775808", DataType::UInt64),
            Some(Value::UInt64(9_223_372_036_854_775_808))
        );
        assert_eq!(int("9223372036854775808", DataType::Int64), None);
        // What MySQL keeps beside a BIGINT: values whose integer is exact.
        assert_eq!(int("\"2\"", DataType::Int64), Some(Value::Int64(2)));
        assert_eq!(int("true", DataType::Int64), Some(Value::Int64(1)));
        assert_eq!(int("null", DataType::Int64), Some(Value::Int64(0)));
        assert_eq!(int("2.0", DataType::Int64), Some(Value::Int64(2)));
        assert_eq!(int("2.5", DataType::Int64), None);
        assert_eq!(int("\"1.5\"", DataType::Int64), None);
        assert_eq!(int("-1", DataType::UInt64), None);
        // A YEAR column stores numbers only, as years.
        assert_eq!(int("24", DataType::Year), Some(Value::UInt64(2024)));
        assert_eq!(int("0", DataType::Year), Some(Value::UInt64(2000)));
        assert_eq!(int("2.5", DataType::Year), Some(Value::UInt64(2003)));
        assert_eq!(int("70", DataType::Year), Some(Value::UInt64(1970)));
        assert_eq!(int("1e3", DataType::Year), None);
        assert_eq!(int("\"2024\"", DataType::Year), None);
        assert_eq!(int("true", DataType::Year), None);
        // Negative zero, in a string or a double, is stored as 0.
        assert_eq!(int("\"-0\"", DataType::Int64), Some(Value::Int64(0)));
        assert_eq!(int("\"-0.0\"", DataType::UInt64), Some(Value::UInt64(0)));
        assert_eq!(int("-0.0", DataType::Int64), Some(Value::Int64(0)));
        assert_eq!(int("-0.0", DataType::Year), None);
        // A decimal past 2^53 keeps its digits.
        assert_eq!(
            int("9007199254740993.00", DataType::Int64),
            Some(Value::Int64(9_007_199_254_740_993))
        );
        // Smaller integer columns keep the JSON comparison.
        assert_eq!(int("2", DataType::Int32), None);
        assert_eq!(int("true", DataType::Int8), None);
    }

    #[test]
    fn a_json_number_is_read_as_mysql_reads_it() {
        use super::{mysql_json_double, with_mysql_numbers};
        // Measured against MySQL 8.4.
        for (text, mysql) in [
            ("9007199254740993.5", 9_007_199_254_740_992.0),
            ("9007199254740993.4999", 9_007_199_254_740_992.0),
            ("9007199254740993.9", 9_007_199_254_740_994.0),
            ("9007199254740997.5", 9_007_199_254_740_996.0),
            ("9007199254740995.5", 9_007_199_254_740_996.0),
            ("1.5", 1.5),
            ("-2.5e3", -2500.0),
        ] {
            assert_eq!(mysql_json_double(text), Some(mysql), "{text}");
        }
        assert_eq!(mysql_json_double("12"), None);
        assert_eq!(
            with_mysql_numbers(r#"{"x": 9007199254740993.5, "s": "9007199254740993.5"}"#),
            r#"{"x": 9.007199254740992e15, "s": "9007199254740993.5"}"#
        );
        assert_eq!(with_mysql_numbers("[1.5, 2]"), "[1.5e0, 2]");
        assert_eq!(
            with_mysql_numbers("9007199254740993.00"),
            "9.007199254740992e15"
        );
        // Past 2^54 the double is written as itself, never as digits it
        // does not have.
        assert_eq!(
            with_mysql_numbers("4611686018427387904.0"),
            "4.611686018427388e18"
        );
    }
}
