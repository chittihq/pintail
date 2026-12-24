//! The same statement as text and as a prepared statement, on `MySQL` and on
//! Pintail's own wire server over a copy of the same tables.
//!
//! A text row spells its values. A prepared row is bytes the client decodes
//! by the type the column was declared with, so a declaration narrower than
//! the value, or of another kind, gives the client a wrong number and no
//! error. Every statement here therefore runs four times, and the decoded
//! prepared row has to be `MySQL`'s; where `MySQL` refuses a statement that
//! Pintail answers, Pintail's prepared row has to say what its text row says.
//! The types the columns are declared with are compared too, and how many
//! statements ended which way is pinned: a statement that stops being
//! compared fails the test as a wrong answer does.
//!
//! Not covered: the order of the rows, which are sorted before they are
//! compared; display lengths and the flags other than UNSIGNED; whether the
//! answer to preparing a statement declares what executing it does; character
//! sets other than utf8mb4; display widths (`INT(8)`), which `MySQL` 8.4
//! does not report; columns of `BOOLEAN`, `TIMESTAMP`, `JSON`, `SET`,
//! `CHAR`, `BINARY`, `TEXT`, unsigned `DECIMAL` and `FLOAT`, and spatial
//! types; recursion, arithmetic and parameters beside anything but the
//! integers; choices and window defaults between two types
//! of which none is an integer or a BIT; FLOAT beside MEDIUMINT, ROLLUP over
//! BIT, and `IF` and `CASE` over BITs alone or a BIT beside a signed
//! integer or a DECIMAL, which are documented limitations.

use std::collections::BTreeMap;

use mysql_async::{
    Conn, Opts, OptsBuilder, Params, Pool, Row, Value,
    consts::{ColumnFlags, ColumnType},
    prelude::Queryable as _,
};
use pintail_meta::{MetaStore, NewApiKey};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{KeyPart, PrimaryKey, StoredRow, Value as Stored};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

/// A column of every type a result set declares differently, with values at
/// the edges of its range.
pub const WIDTHS_SQL: &str = "SET SESSION sql_mode='';\
     CREATE TABLE widths (id INT PRIMARY KEY, b1 BIT(1), b8 BIT(8), b16 BIT(16), b64 BIT(64),\
       s8 TINYINT, u8 TINYINT UNSIGNED, s16 SMALLINT, u16 SMALLINT UNSIGNED, s24 MEDIUMINT,\
       u24 MEDIUMINT UNSIGNED, s32 INT, u32 INT UNSIGNED, s64 BIGINT, u64 BIGINT UNSIGNED,\
       y YEAR, f FLOAT, d DOUBLE, n DECIMAL(10,2), dt DATE, ts DATETIME(3), tm TIME,\
       v VARCHAR(20), e ENUM('a','b'), bl VARBINARY(20));\
     INSERT INTO widths VALUES\
       (1, 1, 255, 65535, 18446744073709551615, 127, 255, 32767, 65535, 8388607, 16777215,\
        2147483647, 4294967295, 9223372036854775807, 18446744073709551615, 2155, 1.5, 1e100,\
        12345678.91, '2024-02-29', '2024-02-29 10:11:12.345', '-10:11:12', 'x', 'a', 'ab'),\
       (2, 0, 1, 300, 7, -128, 1, -32768, 1, -8388608, 1, -2147483648, 3000000000,\
        -9223372036854775808, 3, 1901, -0.25, -3, -1.10, '0000-00-00', '0000-00-00',\
        '838:59:59', '17', 'b', ''),\
       (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,\
        NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);\
     SET SESSION cte_max_recursion_depth = 10000;\
     CREATE TABLE many (m INT PRIMARY KEY);\
     INSERT INTO many WITH RECURSIVE c AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM c \
       WHERE n < 6000) SELECT n FROM c;";

/// Rows of the two tables. Joined, `widths` and `many` give a result too
/// large to be held whole, whose columns are declared before it is read.
const WIDTHS_ROWS: usize = 3;
const MANY_ROWS: usize = 6_000;

/// How the statements come out: with `MySQL`'s rows, of those streamed, of
/// those under another type, answered only here, refused. A change in either
/// direction is looked at and pinned again.
pub const PINNED: [usize; 5] = [6_878, 866, 482, 47, 1_468];

/// One statement of the sweep, with the parameters it is prepared with.
pub struct Case {
    pub sql: String,
    pub parameters: Vec<Value>,
    pub area: Area,
}

/// What a statement tries, which decides what it may be refused with.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Area {
    SetOperation,
    Recursion,
    Expression,
    /// Answered as a stream: the result has to be that large.
    Streamed,
    /// Only prepared: the parameters have no text form.
    Parameters,
}

const BITS: [&str; 4] = ["b1", "b8", "b16", "b64"];
const INTEGERS: [&str; 11] = [
    "s8", "u8", "s16", "u16", "s24", "u24", "s32", "u32", "s64", "u64", "y",
];
const OTHERS: [&str; 9] = ["f", "d", "n", "dt", "ts", "tm", "v", "e", "bl"];
/// Written values around the edges of the integer types.
const WRITTEN: [&str; 6] = ["0", "300", "-1", "5000000000", "1.5", "NULL"];

fn set_operations(cases: &mut Vec<String>) {
    let columns = BITS.iter().chain(&INTEGERS).chain(&OTHERS);
    for left in columns.clone() {
        for right in columns.clone() {
            // A FLOAT beside a MEDIUMINT is a FLOAT in MySQL and a DOUBLE
            // here, a documented limitation that shows in the digits.
            let apart = |other: &&str| other.ends_with("24");
            if [left, right].contains(&&"f") && [left, right].into_iter().any(apart) {
                continue;
            }
            for operator in ["UNION ALL", "UNION", "INTERSECT", "EXCEPT"] {
                cases.push(format!(
                    "SELECT {left} AS x FROM widths {operator} SELECT {right} FROM widths"
                ));
            }
            cases.push(format!(
                "SELECT x FROM (SELECT {left} AS x FROM widths UNION ALL \
                 SELECT {right} FROM widths) d"
            ));
        }
        for written in WRITTEN {
            cases.push(format!(
                "SELECT {left} AS x FROM widths UNION ALL SELECT {written}"
            ));
            cases.push(format!(
                "SELECT {written} AS x UNION ALL SELECT {left} FROM widths"
            ));
        }
        cases.push(format!(
            "SELECT COUNT(*) AS x FROM widths UNION ALL SELECT {left} FROM widths"
        ));
    }
    for (first, second, third) in [
        ("y", "s8", "s64"),
        ("y", "u8", "s8"),
        ("s8", "y", "u32"),
        ("b8", "b16", "b64"),
        ("u8", "s8", "u64"),
        ("s8", "s32", "n"),
    ] {
        for (one, two) in [
            ("UNION", "UNION ALL"),
            ("UNION ALL", "UNION"),
            ("EXCEPT", "UNION ALL"),
        ] {
            cases.push(format!(
                "SELECT {first} AS x FROM widths {one} SELECT {second} FROM widths \
                 {two} SELECT {third} FROM widths"
            ));
        }
    }
}

/// Whether `right` is a number beside which a chosen BIT is one too: any but
/// a signed integer and a DECIMAL. Beside those `MySQL` 8.4 sends the BIT's
/// bytes under a DECIMAL column, those past 127 converted to utf8 and cut,
/// and Pintail the bytes as they are.
fn bit_stays_number(right: &str) -> bool {
    BITS.contains(&right) || right.starts_with('u') || ["y", "f", "d", "1e0"].contains(&right)
}

/// Every function that hands on one of several values, over a BIT beside
/// each other type.
fn bits(cases: &mut Vec<String>) {
    let text = ["dt", "ts", "tm", "v", "e", "bl", "'x'"];
    let others = BITS.iter().chain(&INTEGERS).chain(&["f", "d", "n"]);
    let others = others.chain(&text).chain(&WRITTEN).chain(&["1e0"]);
    for bit in BITS {
        for other in others.clone() {
            for (left, right) in [(bit, *other), (*other, bit)] {
                cases.push(format!(
                    "SELECT LAG({left}, 1, {right}) OVER (ORDER BY id), \
                     LEAD({left}, 1, {right}) OVER (ORDER BY id) FROM widths"
                ));
                cases.push(format!(
                    "SELECT IFNULL({left}, {right}), COALESCE({left}, NULL, {right}), \
                     LEAST({left}, {right}) FROM widths"
                ));
                // Those beside a DATETIME are text in MySQL and a DATETIME
                // here, whose zero a client spells in its own way.
                if *other != "ts" {
                    cases.push(format!(
                        "SELECT GREATEST({left}, {right}), NULLIF({left}, {right}) FROM widths"
                    ));
                }
                // Of BITs alone each is as wide as its own in MySQL, a byte
                // past 127 converted to utf8, and as wide as the widest
                // here, a documented limitation.
                if (bit_stays_number(other) && !BITS.contains(other)) || text.contains(other) {
                    cases.push(format!(
                        "SELECT IF(id = 1, {left}, {right}), \
                         CASE id WHEN 1 THEN {left} ELSE {right} END FROM widths"
                    ));
                }
            }
        }
        for expression in [
            "LAG({c}) OVER (ORDER BY id), FIRST_VALUE({c}) OVER (ORDER BY id)",
            "LAST_VALUE({c}) OVER (ORDER BY id), NTH_VALUE({c}, 1) OVER (ORDER BY id)",
            "MIN({c}) OVER (ORDER BY id), MAX({c}) OVER (ORDER BY id)",
            "SUM({c}) OVER (ORDER BY id), AVG({c}) OVER (ORDER BY id)",
            "MIN({c}), MAX({c}), ANY_VALUE({c}), SUM({c}), MIN(NULLIF({c}, 5))",
            "{c} + 0, {c} | 1, ~{c}, {c} DIV 1, {c} % 3",
        ] {
            let expression = expression.replace("{c}", bit);
            cases.push(format!("SELECT {expression} FROM widths"));
        }
        for sql in [
            "SELECT id, MIN({c}), MAX({c}) FROM widths GROUP BY id",
            "SELECT id, MIN({c}) FROM widths GROUP BY id WITH ROLLUP",
            "SELECT x FROM (SELECT MIN({c}) AS x FROM widths GROUP BY id) d",
            "SELECT x FROM (SELECT NULLIF({c}, 5) AS x FROM widths) d",
            "SELECT NULLIF({c}, 5) AS x, COUNT(*) FROM widths GROUP BY x",
            "SELECT IF(id = 1, {c}, b1) AS x, COUNT(*) FROM widths GROUP BY x",
            "SELECT DISTINCT NULLIF({c}, 5), IF(id = 1, {c}, b1) FROM widths",
            "SELECT {c}, COUNT(*) FROM widths GROUP BY {c}",
        ] {
            cases.push(sql.replace("{c}", bit));
        }
    }
}

/// A value chosen among several is any of them.
fn choices(cases: &mut Vec<String>) {
    for left in INTEGERS {
        let others = INTEGERS.iter().chain(&WRITTEN[..4]);
        for right in others {
            for choice in ["IFNULL({l}, {r})", "COALESCE({l}, NULL, {r})"] {
                let choice = choice.replace("{l}", left).replace("{r}", right);
                cases.push(format!("SELECT {choice} FROM widths"));
            }
            cases.push(format!("SELECT IF(id = 1, {left}, {right}) FROM widths"));
            cases.push(format!(
                "SELECT CASE id WHEN 1 THEN {left} ELSE {right} END FROM widths"
            ));
            if left != "y" && *right != "y" {
                cases.push(format!(
                    "SELECT GREATEST({left}, {right}), LEAST({left}, {right}) FROM widths"
                ));
            }
        }
        for written in &WRITTEN[..4] {
            for offset in ["LAG", "LEAD"] {
                cases.push(format!(
                    "SELECT {offset}({left}, 1, {written}) OVER (ORDER BY id) FROM widths"
                ));
            }
            cases.push(format!(
                "SELECT MAX(IFNULL({left}, {written})), IFNULL(MIN({left}), {written}) FROM widths"
            ));
        }
        cases.push(format!("SELECT NULLIF({left}, 300) FROM widths"));
    }
}

/// Rows `MySQL` copies, whose integers it stores under a type of its own.
fn stored(cases: &mut Vec<String>) {
    // A BIT key of a rollup is a number or bytes by turns; the documented
    // limitation, not another value.
    for column in INTEGERS.iter().chain(&OTHERS) {
        cases.push(format!(
            "SELECT {column}, COUNT(*) FROM widths GROUP BY {column} WITH ROLLUP"
        ));
        cases.push(format!(
            "SELECT {column}, COUNT(*) FROM widths GROUP BY {column} WITH ROLLUP ORDER BY {column}"
        ));
        cases.push(format!(
            "SELECT x FROM (SELECT {column} AS x FROM widths GROUP BY {column} WITH ROLLUP) d"
        ));
        cases.push(format!(
            "SELECT x FROM (SELECT DISTINCT {column} AS x FROM widths) d"
        ));
        cases.push(format!(
            "SELECT MIN({column}), MAX({column}), ANY_VALUE({column}) FROM widths WHERE id = 1"
        ));
    }
    for value in [
        "99999999",
        "999999999",
        "2147483647",
        "9999999999",
        "99999999999",
        "-999999999",
        "s8 + 1",
        "s8 + s8",
        "u16 * 65535",
        "u32 + 1",
        "u32 + u32",
        "u32 DIV 1",
        "ABS(u32)",
        "ABS(s32)",
        "MOD(u32, 4000000000)",
        "GREATEST(u32, 1)",
        "IFNULL(u32, 1)",
        "LENGTH(v)",
        "id * 2000000000",
        "YEAR(ts)",
        "BIT_COUNT(u64)",
    ] {
        cases.push(format!("SELECT {value} AS q FROM widths GROUP BY q"));
        cases.push(format!(
            "SELECT q FROM (SELECT DISTINCT {value} AS q FROM widths) d"
        ));
        cases.push(format!(
            "SELECT q FROM (SELECT {value} AS q FROM widths LIMIT 2) d"
        ));
        if value.contains(char::is_alphabetic) {
            cases.push(format!(
                "SELECT q FROM (SELECT {value} AS q FROM widths GROUP BY q WITH ROLLUP) d"
            ));
        }
    }
}

/// A recursive member that outgrows the type its anchor gave the column.
fn recursion(cases: &mut Vec<String>) {
    for column in INTEGERS.iter().filter(|column| **column != "y") {
        for (step, more) in [("n + 100", "n < 500"), ("n * -1000", "ABS(n) < 10000000")] {
            for (row, read) in [
                (1, "n"),
                (2, "n"),
                (2, "DISTINCT n"),
                (2, "MAX(n)"),
                (2, "n + 0"),
            ] {
                cases.push(format!(
                    "WITH RECURSIVE c AS (SELECT {column} AS n FROM widths WHERE id = {row} \
                     UNION ALL SELECT {step} FROM c WHERE n > -200 AND {more}) \
                     SELECT {read} FROM c"
                ));
            }
        }
    }
}

/// Integer arithmetic, bits and what else computes an unsigned number.
fn arithmetic(cases: &mut Vec<String>) {
    for column in INTEGERS {
        for expression in [
            "{c} + 0",
            "{c} * 1",
            "0 + {c}",
            "{c} DIV 1",
            "{c} % 7",
            "~{c}",
            "{c} | 1",
            "{c} & 3",
        ] {
            cases.push(format!(
                "SELECT {} FROM widths",
                expression.replace("{c}", column)
            ));
        }
        cases.push(format!(
            "SELECT ANY_VALUE({column}), MAX({column}) FROM widths GROUP BY id"
        ));
        cases.push(format!(
            "SELECT GREATEST(d, {column}), GREATEST({column}, 1.5) FROM widths"
        ));
        if !column.ends_with("24") {
            cases.push(format!("SELECT LEAST(f, {column}) FROM widths"));
        }
    }
    for sql in [
        "SELECT u64 + 1 FROM widths WHERE id > 1",
        "SELECT ~0, 1 | 2, 5 & 3, 1 << 3",
        "SELECT GREATEST(d, n), GREATEST(f, n), GREATEST(d, 1.5), LEAST(d, n, 0) FROM widths",
        "SELECT COUNT(*) + 1, SUM(u64) + 1 FROM widths",
        "SELECT u8 + u8, u8 * u16, u64 + u8 FROM widths WHERE id > 1",
        "SELECT u8 - u16, u16 - u8 FROM widths WHERE id > 1",
        "SELECT u8 - u16 FROM widths",
        "SELECT u8 - u32 AS x FROM widths GROUP BY x",
        "SELECT x FROM (SELECT u8 - u16 AS x FROM widths) d",
    ] {
        cases.push(sql.to_owned());
    }
}

/// One narrow side without a sign takes it from the whole result, below zero
/// and above, whatever the other side is.
fn one_unsigned_side(cases: &mut Vec<String>) {
    let sides = INTEGERS.map(|column| format!("{{t}}{column}"));
    for side in sides.into_iter().chain(WHOLE.map(str::to_owned)) {
        let (all, one) = (side.replace("{t}", ""), side.replace("{t}", "d."));
        for (first, second) in [(all.as_str(), "u16"), ("u8", all.as_str())] {
            for operator in ["+", "-", "*"] {
                cases.push(format!(
                    "SELECT {first} {operator} {second} AS x FROM widths WHERE id < 3"
                ));
            }
        }
        cases.push(format!(
            "SELECT {one} - w.u16 AS x FROM (SELECT * FROM widths) d \
             JOIN widths w ON w.id = d.id"
        ));
    }
    for operator in ["+", "-", "*"] {
        for sql in [
            "SELECT COUNT(*) {o} u16 AS x FROM widths WHERE id < 3 GROUP BY id, u16",
            "SELECT u16 {o} COUNT(v) AS x FROM widths WHERE id < 3 GROUP BY id, u16",
            "SELECT COUNT(*) + 1 {o} u16 AS x FROM widths WHERE id < 3 GROUP BY id, u16",
            "SELECT COUNT(*) OVER () {o} u16 AS x FROM widths WHERE id < 3",
            "SELECT (SELECT COUNT(*) FROM widths) {o} u16 AS x FROM widths WHERE id < 3",
            "SELECT d.c {o} w.u16 AS x FROM (SELECT COUNT(*) AS c FROM widths) d \
             JOIN widths w ON w.id < 3",
        ] {
            cases.push(sql.replace("{o}", operator));
        }
    }
}

/// The winner of a FLOAT or DOUBLE and an exact number is a DOUBLE.
fn extremes(cases: &mut Vec<String>) {
    for function in ["GREATEST", "LEAST"] {
        for (float, exact) in ["f", "d"].iter().flat_map(|float| {
            ["n", "1.50", "s8", "s64", "u64", "9007199254740993"].map(|exact| (*float, exact))
        }) {
            cases.push(format!(
                "SELECT {function}({float}, {exact}) AS x FROM widths"
            ));
            cases.push(format!(
                "SELECT {function}({exact}, {float}) AS x FROM widths"
            ));
        }
    }
}

/// Every kind of expression that is a whole number, of the table `{t}`.
const WHOLE: [&str; 84] = [
    "{t}b1",
    "{t}b8",
    "YEAR({t}dt)",
    "EXTRACT(YEAR FROM {t}dt)",
    "EXTRACT(YEAR_MONTH FROM {t}dt)",
    "EXTRACT(MONTH FROM {t}dt)",
    "EXTRACT(HOUR FROM {t}ts)",
    "EXTRACT(DAY_MICROSECOND FROM {t}ts)",
    "MONTH({t}dt)",
    "DAYOFMONTH({t}dt)",
    "DAYOFYEAR({t}dt)",
    "DAYOFWEEK({t}dt)",
    "WEEKDAY({t}dt)",
    "WEEK({t}dt)",
    "WEEKOFYEAR({t}dt)",
    "YEARWEEK({t}dt)",
    "QUARTER({t}dt)",
    "HOUR({t}tm)",
    "MINUTE({t}tm)",
    "SECOND({t}tm)",
    "MICROSECOND({t}ts)",
    "TO_DAYS({t}dt)",
    "TO_SECONDS({t}dt)",
    "UNIX_TIMESTAMP({t}dt)",
    "DATEDIFF({t}dt, '2024-01-01')",
    "TIMESTAMPDIFF(DAY, '2024-01-01', {t}dt)",
    "TIME_TO_SEC({t}tm)",
    "PERIOD_ADD(202401, {t}id)",
    "PERIOD_DIFF(202401, 202400 + {t}id)",
    "LENGTH({t}v)",
    "LENGTH({t}bl)",
    "CHAR_LENGTH({t}v)",
    "BIT_LENGTH({t}v)",
    "ASCII({t}v)",
    "ORD({t}v)",
    "LOCATE('7', {t}v)",
    "INSTR({t}v, 'x')",
    "FIELD({t}v, '17', 'x')",
    "FIND_IN_SET({t}v, '17,x')",
    "STRCMP({t}v, '2')",
    "REGEXP_INSTR({t}v, '7')",
    "CRC32({t}v)",
    "BIT_COUNT({t}u8)",
    "BIT_COUNT({t}s8)",
    "INET_ATON(CONCAT('10.0.0.', {t}id))",
    "JSON_LENGTH(CONCAT('[', {t}id, ']'))",
    "INTERVAL({t}id, 1, 2)",
    "ISNULL({t}v)",
    "({t}id = 2)",
    "ABS({t}s16)",
    "ABS({t}u16)",
    "SIGN({t}s8)",
    "SIGN({t}u8)",
    "CEIL({t}n)",
    "FLOOR({t}u8)",
    "ROUND({t}s8)",
    "ROUND({t}u8)",
    "TRUNCATE({t}u8, 0)",
    "MOD({t}u8, 4)",
    "MOD({t}s8, 4)",
    "({t}u8 DIV 2)",
    "({t}s8 DIV 2)",
    "-{t}s8",
    "({t}u8 | 1)",
    "({t}s8 & 3)",
    "({t}u8 >> 1)",
    "({t}u8 + 1)",
    "({t}u8 + {t}u16)",
    "({t}u8 * 2)",
    "CAST({t}u8 AS SIGNED)",
    "CAST({t}id AS UNSIGNED)",
    "CAST({t}dt AS SIGNED)",
    "CAST({t}dt AS UNSIGNED)",
    "CAST({t}id AS YEAR)",
    "IF({t}id = 1, {t}u8, {t}u16)",
    "IF({t}id = 1, {t}u8, 0)",
    "CASE {t}id WHEN 1 THEN {t}u8 WHEN 2 THEN {t}u16 END",
    "IFNULL({t}u8, {t}u16)",
    "COALESCE({t}u8, 0)",
    "NULLIF({t}u8, 300)",
    "GREATEST({t}u8, {t}u16)",
    "LEAST({t}u8, {t}s8)",
    "(SELECT MAX(u8) FROM widths w WHERE w.id = {t}id)",
    "(SELECT COUNT(*) FROM widths w WHERE w.id <= {t}id)",
];

/// Everything that is a whole number, on either side of a subtraction that
/// goes below zero. `MySQL` refuses it where one side has no sign, so a sign
/// that is missing here refuses a statement `MySQL` answers.
fn differences(cases: &mut Vec<String>) {
    let columns = INTEGERS.iter().map(|column| format!("{{t}}{column}"));
    for expression in columns.chain(WHOLE.map(str::to_owned)) {
        let of = |table: &str| expression.replace("{t}", table);
        let (a, b) = (of("a."), of("b."));
        cases.push(format!(
            "SELECT {a} - {b} AS x FROM widths a JOIN widths b ON b.id = 3 - a.id"
        ));
        cases.push(format!(
            "SELECT EXTRACT(YEAR FROM a.dt) - {b} AS x FROM widths a JOIN widths b \
             ON b.id = 3 - a.id"
        ));
        cases.push(format!(
            "SELECT p.x - q.x AS x FROM (SELECT id, {a} AS x FROM widths a WHERE id < 3) p \
             JOIN (SELECT DISTINCT id, {b} AS x FROM widths b WHERE id < 3) q ON q.id = 3 - p.id"
        ));
        for apart in ["0 - {e}", "{e} - 9000000000000000"] {
            cases.push(format!(
                "SELECT {} AS x FROM widths a WHERE id = 1",
                apart.replace("{e}", &a)
            ));
        }
        if !expression.starts_with("(SELECT") {
            cases.push(format!(
                "SELECT MIN({a}) - MAX({a}) AS x FROM widths a WHERE id < 3"
            ));
            cases.push(format!(
                "SELECT LAG({a}) OVER (ORDER BY id) - {a} AS x FROM widths a WHERE id < 3"
            ));
        }
    }
    for aggregate in [
        "COUNT(*)",
        "COUNT(DISTINCT id)",
        "SUM(u8)",
        "AVG(u8)",
        "BIT_AND(u8)",
        "BIT_OR(u8)",
        "BIT_XOR(u8)",
        "ANY_VALUE(id)",
        "MAX(b8)",
        "ROW_NUMBER() OVER (ORDER BY id)",
        "RANK() OVER (ORDER BY id)",
        "DENSE_RANK() OVER (ORDER BY id)",
        "NTILE(2) OVER (ORDER BY id)",
        "COUNT(*) OVER (ORDER BY id)",
        "SUM(id) OVER (ORDER BY id)",
    ] {
        cases.push(format!(
            "SELECT {aggregate} - 99999 AS x FROM widths WHERE id = 1"
        ));
        cases.push(format!(
            "SELECT 0 - {aggregate} AS x FROM widths WHERE id = 1"
        ));
        cases.push(format!(
            "SELECT {aggregate} - ({aggregate} + 1) AS x FROM widths WHERE id = 1"
        ));
    }
    // Beside a BIGINT UNSIGNED the two are computed as DECIMAL.
    let both = "FROM widths a JOIN widths b ON b.id = 3 - a.id";
    for wide in ["a.u64", "CAST(a.id AS UNSIGNED)", "CRC32(a.v)", "a.b8"] {
        for narrow in ["a.u8 - b.u16", "a.u16 - a.u8", "a.y - b.y"] {
            for sql in [
                "SELECT {n} AS x {both} UNION ALL SELECT {w} {both}",
                "SELECT {w} AS x {both} UNION SELECT {n} {both}",
                "SELECT {n} AS x {both} INTERSECT SELECT {w} {both}",
                "SELECT {w} AS x {both} EXCEPT SELECT {n} {both}",
                "SELECT x FROM (SELECT {n} AS x {both} UNION ALL SELECT {w} {both}) d",
                "SELECT IF(a.id < 3, {n}, {w}) {both}",
                "SELECT IF(a.id > 3, {n}, {w}) {both}",
                "SELECT CASE WHEN a.id < 3 THEN {n} ELSE {w} END {both}",
                "SELECT COALESCE({n}, {w}) {both}",
                "SELECT IFNULL({w}, {n}) {both}",
                "SELECT LEAST({n}, {w}), GREATEST({n}, {w}) {both}",
                "SELECT NULLIF({n}, {w}) {both}",
            ] {
                // IF and CASE hand on a BIT as its bytes, as documented.
                if wide == "a.b8" && (sql.contains("IF(a") || sql.contains("CASE")) {
                    continue;
                }
                let sql = sql.replace("{n}", narrow).replace("{w}", wide);
                cases.push(sql.replace("{both}", both));
            }
        }
    }
    for sql in [
        "SELECT YEAR(a.dt) - a.y {both}",
        "SELECT a.y - YEAR(b.dt) {both}",
        "SELECT a.u8 - b.u16 {both} UNION ALL SELECT u8 FROM widths",
        "SELECT a.u8 - b.u16 {both} INTERSECT SELECT a.u8 - b.u16 {both}",
        "SELECT a.u8 - b.u16 {both} EXCEPT SELECT u8 FROM widths",
        "SELECT IF(1, a.u8 - b.u16, a.u8) {both}",
        "SELECT CASE WHEN 1 THEN a.u8 - b.u16 ELSE a.u8 END {both}",
        "SELECT IF(a.u8 > b.u16, a.u8 - b.u16, 0) {both}",
        "SELECT (SELECT a.u8 - b.u16 FROM widths a JOIN widths b ON a.id = 2 AND b.id = 1)",
    ] {
        cases.push(sql.replace("{both}", both));
    }
}

/// Window functions that hand on a value or a default.
fn windows(cases: &mut Vec<String>) {
    for left in INTEGERS {
        for right in INTEGERS
            .iter()
            .chain(&["1.5", "1e0", "NULL", "'x'", "n", "d"])
        {
            cases.push(format!(
                "SELECT LAG({left}, 1, {right}) OVER (ORDER BY id) FROM widths"
            ));
        }
        cases.push(format!(
            "SELECT LAG({left}) OVER (ORDER BY id), FIRST_VALUE({left}) OVER (ORDER BY id), \
             MAX({left}) OVER (ORDER BY id) FROM widths"
        ));
    }
}

/// Results past what is held whole before it is sent.
fn streamed(cases: &mut Vec<String>) {
    let both = "FROM widths CROSS JOIN many";
    for expression in [
        "COALESCE(u8 - u16, u64)",
        "LEAST(u8 - u16, u64)",
        "IF(id < 3, u8 - u16, u64)",
        "COALESCE(u16 - u8, u64)",
        "IF(id < 3, u16 - u8, u64)",
    ] {
        cases.push(format!("SELECT {expression} {both}"));
    }
    cases.push(format!(
        "SELECT u8 - u16 AS x {both} UNION ALL SELECT u64 {both}"
    ));
    cases.push(format!(
        "SELECT u16 - u8 AS x {both} UNION ALL SELECT u64 {both}"
    ));
    for left in INTEGERS {
        for right in INTEGERS {
            cases.push(format!("SELECT IFNULL({left}, {right}) {both}"));
            cases.push(format!(
                "SELECT LAG({left}, 1, {right}) OVER (PARTITION BY many.m ORDER BY id) {both}"
            ));
            if (left == "y") == (right == "y") {
                cases.push(format!(
                    "SELECT {left} AS x {both} UNION ALL SELECT {right} FROM widths"
                ));
            }
        }
        for expression in [
            "IFNULL({c}, 300)",
            "COALESCE({c}, 5000000000)",
            "{c} + 0",
            "{c} * 1",
            "~{c}",
            "GREATEST(d, {c})",
            "GREATEST({c}, 1.5)",
            "IF(id = 1, {c}, -1)",
            "NULLIF({c}, 300)",
            "LAG({c}, 1, 1.5) OVER (PARTITION BY many.m ORDER BY id)",
        ] {
            cases.push(format!("SELECT {} {both}", expression.replace("{c}", left)));
        }
        cases.push(format!(
            "SELECT ANY_VALUE({left}), MAX({left}) {both} GROUP BY id, many.m"
        ));
        cases.push(format!(
            "WITH RECURSIVE c AS (SELECT {left} AS n {both} UNION ALL \
             SELECT n FROM c WHERE n < -1000000000000000000000) SELECT n FROM c"
        ));
    }
    for bit in BITS {
        for other in BITS
            .iter()
            .chain(&["u8", "s8", "u64", "y", "f", "n", "300", "v", "dt"])
        {
            for (left, right) in [(bit, *other), (*other, bit)] {
                cases.push(format!(
                    "SELECT LAG({left}, 1, {right}) OVER (PARTITION BY many.m ORDER BY id) {both}"
                ));
                cases.push(format!(
                    "SELECT IFNULL({left}, {right}), GREATEST({left}, {right}) {both}"
                ));
                cases.push(format!("SELECT NULLIF({left}, {right}) {both}"));
                if bit_stays_number(other) && !BITS.contains(other) || ["v", "dt"].contains(other) {
                    cases.push(format!("SELECT IF(id = 1, {left}, {right}) {both}"));
                }
            }
        }
        cases.push(format!(
            "SELECT MIN({bit}), ANY_VALUE({bit}) {both} GROUP BY id, many.m"
        ));
    }
    for column in OTHERS {
        cases.push(format!("SELECT {column} {both}"));
        cases.push(format!(
            "SELECT ANY_VALUE({column}) {both} GROUP BY id, many.m"
        ));
    }
    for expression in [
        "GREATEST(d, n)",
        "GREATEST(f, n)",
        "GREATEST(d, 1.5)",
        "s32 * 1.5",
        "u8 - u16",
        "b8",
        "b64",
    ] {
        cases.push(format!("SELECT {expression} {both}"));
    }
}

/// Statements whose values arrive as parameters. `MySQL` types a parameter
/// that is no integer DOUBLE beside an integer column, and takes a YEAR's
/// from the column; both are documented limitations, so an answer that holds
/// the parameter takes integers alone, beside any column but a YEAR.
fn parameters(cases: &mut Vec<Case>) {
    let values = [
        Value::Int(300),
        Value::Int(-1),
        Value::Int(5_000_000_000),
        Value::UInt(u64::MAX),
        Value::Double(1.5),
        Value::Bytes(b"17".to_vec()),
        Value::NULL,
    ];
    for column in INTEGERS.iter().filter(|column| **column != "y") {
        for value in &values {
            for sql in [
                "SELECT IFNULL({c}, ?) FROM widths",
                "SELECT IF(id = 1, {c}, ?) FROM widths",
                "SELECT {c} AS x FROM widths UNION ALL SELECT ?",
                "SELECT id FROM widths WHERE {c} = ?",
                "SELECT id FROM widths WHERE {c} < ? OR {c} IS NULL",
            ] {
                let answered = !sql.contains("WHERE");
                if answered && !matches!(value, Value::Int(_) | Value::UInt(_)) {
                    continue;
                }
                cases.push(Case {
                    sql: sql.replace("{c}", column),
                    parameters: vec![value.clone()],
                    area: Area::Parameters,
                });
            }
        }
    }
}

pub fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (area, generate) in [
        (Area::SetOperation, set_operations as fn(&mut Vec<String>)),
        (Area::Expression, bits),
        (Area::Expression, choices),
        (Area::Expression, stored),
        (Area::Expression, arithmetic),
        (Area::Expression, differences),
        (Area::Expression, one_unsigned_side),
        (Area::Expression, extremes),
        (Area::Expression, windows),
        (Area::Recursion, recursion),
        (Area::Streamed, streamed),
    ] {
        let mut generated = Vec::new();
        generate(&mut generated);
        cases.extend(generated.into_iter().map(|sql| Case {
            sql,
            parameters: Vec::new(),
            area,
        }));
    }
    parameters(&mut cases);
    cases
}

/// How a column is declared, as far as a client decodes it by that.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Declared {
    Integer { bytes: u8, unsigned: bool },
    Year,
    Bit,
    Decimal { scale: u8 },
    Single,
    Double,
    Calendar,
    Text,
}

fn declared(column: &mysql_async::Column) -> Declared {
    let integer = |bytes| Declared::Integer {
        bytes,
        unsigned: column.flags().contains(ColumnFlags::UNSIGNED_FLAG),
    };
    match column.column_type() {
        ColumnType::MYSQL_TYPE_TINY => integer(1),
        ColumnType::MYSQL_TYPE_SHORT => integer(2),
        // A MEDIUMINT is declared INT here, the same bytes on the wire.
        ColumnType::MYSQL_TYPE_INT24 | ColumnType::MYSQL_TYPE_LONG => integer(4),
        ColumnType::MYSQL_TYPE_LONGLONG => integer(8),
        ColumnType::MYSQL_TYPE_YEAR => Declared::Year,
        ColumnType::MYSQL_TYPE_BIT => Declared::Bit,
        ColumnType::MYSQL_TYPE_NEWDECIMAL => Declared::Decimal {
            scale: column.decimals(),
        },
        ColumnType::MYSQL_TYPE_FLOAT => Declared::Single,
        ColumnType::MYSQL_TYPE_DOUBLE => Declared::Double,
        ColumnType::MYSQL_TYPE_DATE
        | ColumnType::MYSQL_TYPE_DATETIME
        | ColumnType::MYSQL_TYPE_TIME => Declared::Calendar,
        _ => Declared::Text,
    }
}

/// A value as either protocol gives it to the client, spelled one way. Only
/// what the spelling alone decides is taken out, and only from a column
/// declared as such: the digits of a float, the fraction of a time. Every
/// other cell is compared as the digits it was sent as.
fn spelled(value: &Value, declared: Declared) -> String {
    let text = match value {
        Value::NULL => return "NULL".to_owned(),
        Value::Bytes(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains(|character: char| character.is_control()) => text.to_owned(),
            _ => format!("{bytes:?}"),
        },
        Value::Int(number) => number.to_string(),
        Value::UInt(number) => number.to_string(),
        Value::Float(number) => number.to_string(),
        Value::Double(number) => number.to_string(),
        Value::Date(year, month, day, hour, minute, second, micros) => {
            format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{micros:06}")
        }
        Value::Time(negative, days, hours, minutes, seconds, micros) => format!(
            "{}{:02}:{minutes:02}:{seconds:02}.{micros:06}",
            if *negative { "-" } else { "" },
            days * 24 + u32::from(*hours)
        ),
    };
    match declared {
        Declared::Single | Declared::Double => text
            .parse::<f64>()
            .map_or(text, |number| number.to_string()),
        Declared::Calendar => {
            let whole = if text.contains('.') {
                text.trim_end_matches('0').trim_end_matches('.')
            } else {
                &text
            };
            whole.strip_suffix(" 00:00:00").unwrap_or(whole).to_owned()
        }
        _ => text,
    }
}

/// One answer: its columns, and its rows in one order.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    columns: Vec<Declared>,
    rows: Vec<Vec<String>>,
}

/// Why a statement was not answered.
#[derive(Clone, Debug)]
pub enum Failure {
    /// The server refused it.
    Refused(String),
    /// The connection or its decoding failed, which says nothing of the
    /// statement.
    Broken(String),
}

type Outcome = Result<Answer, Failure>;

async fn ask(conn: &mut Conn, case: &Case, prepared: bool) -> Outcome {
    let failed = |error: mysql_async::Error| match error {
        mysql_async::Error::Server(error) => Failure::Refused(error.to_string()),
        error => Failure::Broken(error.to_string()),
    };
    let read = |columns: Option<std::sync::Arc<[mysql_async::Column]>>, rows: Vec<Row>| {
        let columns = columns
            .iter()
            .flat_map(|columns| columns.iter().map(declared))
            .collect::<Vec<_>>();
        let mut rows = rows
            .into_iter()
            .map(|row| {
                row.unwrap()
                    .iter()
                    .zip(&columns)
                    .map(|(value, declared)| spelled(value, *declared))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        rows.sort();
        Answer { columns, rows }
    };
    if prepared {
        let parameters = if case.parameters.is_empty() {
            Params::Empty
        } else {
            Params::Positional(case.parameters.clone())
        };
        let mut result = conn
            .exec_iter(&case.sql, parameters)
            .await
            .map_err(failed)?;
        let columns = result.columns();
        Ok(read(columns, result.collect().await.map_err(failed)?))
    } else {
        let mut result = conn.query_iter(&case.sql).await.map_err(failed)?;
        let columns = result.columns();
        Ok(read(columns, result.collect().await.map_err(failed)?))
    }
}

/// A statement's four answers: text, then prepared.
pub struct Answers {
    pub theirs: [Outcome; 2],
    pub ours: [Outcome; 2],
}

/// How a statement came out.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// `MySQL`'s rows in both protocols; `Some` where a prepared column is
    /// declared another type, `MySQL`'s and ours.
    Same(Option<(Declared, Declared)>),
    /// Answered here, refused by `MySQL`; the two protocols agree.
    OnlyHere,
    /// Refused here in both protocols, for a reason its area allows.
    Refused,
    Wrong(&'static str),
}

/// What `case` may be refused with: branches whose types have no common one
/// here, a recursive member of another type than its anchor, a member's
/// arithmetic past BIGINT where `MySQL` refuses the statement as well, and
/// the `ABS` a member's `AND` need not have reached, a documented limitation.
fn refusal_allowed(case: &Case, message: &str, theirs: &Outcome) -> bool {
    match case.area {
        Area::SetOperation => message.contains("UNION ALL column") && message.contains("has types"),
        Area::Recursion => {
            message.contains("unknown table app.c")
                || (message.contains("out of range")
                    && (matches!(theirs, Err(Failure::Refused(_))) || message.contains("'abs(")))
        }
        // A number past its type, such as a difference of unsigned columns
        // below zero, and only where MySQL refuses it.
        Area::Expression | Area::Streamed => {
            (message.contains("value is out of range")
                || message.contains("numeric expression overflow"))
                && matches!(theirs, Err(Failure::Refused(theirs)) if theirs.contains("1690"))
        }
        Area::Parameters => false,
    }
}

pub fn judge(case: &Case, answers: &Answers) -> Verdict {
    let [theirs, theirs_prepared] = &answers.theirs;
    let [ours, ours_prepared] = &answers.ours;
    if let Some(broken) = [theirs, theirs_prepared, ours, ours_prepared]
        .into_iter()
        .position(|outcome| matches!(outcome, Err(Failure::Broken(_))))
    {
        return Verdict::Wrong(
            [
                "MySQL's connection broke",
                "MySQL's connection broke while prepared",
                "our connection broke",
                "our prepared rows could not be decoded",
            ][broken],
        );
    }
    let (ours, ours_prepared) = match (ours, ours_prepared) {
        (Ok(ours), Ok(prepared)) => (ours, prepared),
        (Err(Failure::Refused(one)), Err(Failure::Refused(other))) => {
            return if refusal_allowed(case, one, theirs) && refusal_allowed(case, other, theirs) {
                Verdict::Refused
            } else {
                Verdict::Wrong("refused for a new reason")
            };
        }
        _ => return Verdict::Wrong("only one of our protocols answers"),
    };
    if case.area == Area::Streamed && ours_prepared.rows.len() <= pintail_wire::STREAM_AFTER_ROWS {
        return Verdict::Wrong("the result was not large enough to be streamed");
    }
    let (theirs, theirs_prepared) = match (theirs, theirs_prepared) {
        (Ok(theirs), Ok(prepared)) => (theirs, prepared),
        (Err(_), Err(_)) if ours.rows == ours_prepared.rows => return Verdict::OnlyHere,
        (Err(_), Err(_)) => return Verdict::Wrong("our protocols differ"),
        _ => return Verdict::Wrong("only one of MySQL's protocols answers"),
    };
    if theirs.rows == theirs_prepared.rows {
        if ours.rows != theirs.rows {
            return Verdict::Wrong("the text rows differ");
        }
        if ours_prepared.rows != theirs.rows {
            return Verdict::Wrong("the prepared rows differ");
        }
    } else if ours.rows != theirs.rows
        || (ours_prepared.rows != theirs_prepared.rows && ours_prepared.rows != theirs.rows)
    {
        // MySQL declares a YEAR beside a TINYINT as TINYINT and cuts it in a
        // prepared row, and rounds a FLOAT in its text alone. Its text is
        // the answer; a prepared row may be that or MySQL's own.
        return Verdict::Wrong("the rows differ where MySQL's protocols do");
    }
    Verdict::Same(
        theirs_prepared
            .columns
            .iter()
            .zip(&ours_prepared.columns)
            .find(|(theirs, ours)| theirs != ours)
            .map(|(theirs, ours)| (*theirs, *ours)),
    )
}

/// What came of the sweep.
#[derive(Default)]
pub struct Sweep {
    pub same: usize,
    pub streamed: usize,
    pub only_here: Vec<String>,
    pub refused: Vec<String>,
    /// Right rows under another type, by `MySQL`'s type and ours.
    pub types: BTreeMap<(Declared, Declared), Vec<String>>,
    pub wrong: Vec<String>,
}

/// Copies the sweep's tables out of the `MySQL` at `source` into a replica
/// under `data`, and records them as a finished snapshot does.
async fn copy(source: &Opts, data: &std::path::Path) -> Result<std::path::PathBuf, String> {
    const DATABASE: &str = "db-1";
    const NOW: &str = "2026-01-01T00:00:00Z";
    let text = |error: &dyn std::fmt::Display| error.to_string();
    let pool = Pool::new(source.clone());
    let mut report = pintail_probe::probe(&pool, "app")
        .await
        .map_err(|error| text(&error))?;
    let sizes = [("widths", WIDTHS_ROWS), ("many", MANY_ROWS)];
    report
        .tables
        .retain(|table| sizes.iter().any(|(name, _)| table.name == *name));
    if report.tables.len() != sizes.len() {
        return Err("the sweep's tables were not probed".to_owned());
    }
    let metadata_path = data.join("pintail-meta.db");
    let mut metadata = MetaStore::open(&metadata_path).map_err(|error| text(&error))?;
    let secret = b"secret";
    let probed = serde_json::to_string(&report).map_err(|error| text(&error))?;
    metadata
        .upsert_database(DATABASE, "app", b"unused", NOW)
        .and_then(|()| metadata.update_database_probe(DATABASE, &probed, "polling", NOW))
        .map_err(|error| text(&error))?;
    let root = data.join("databases").join(DATABASE).join("tables");
    let mut conn = pool.get_conn().await.map_err(|error| text(&error))?;
    for table in &report.tables {
        let name = table.name.as_str();
        let copied: Vec<Row> = conn
            .exec(format!("SELECT * FROM {name}"), ())
            .await
            .map_err(|error| text(&error))?;
        let mut stored = Vec::new();
        for (index, row) in copied.into_iter().enumerate() {
            let values = row
                .unwrap()
                .into_iter()
                .zip(&table.columns)
                .map(|(value, column)| pintail_snapshot::map_mysql_value(name, column, value))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| text(&error))?;
            let Stored::Int64(id) = values[0] else {
                return Err(format!("{name} has no integer key"));
            };
            let key = PrimaryKey::new(vec![KeyPart::Int64(id)]).map_err(|error| text(&error))?;
            stored.push(StoredRow::new(key, values, index as u64 + 1, false));
        }
        let key = format!("[{:?}]", table.columns[0].name);
        let key = Some(key.as_str());
        metadata
            .upsert_snapshot_table(DATABASE, name, key, key)
            .and_then(|()| metadata.start_snapshot_chunk(DATABASE, name, "all", None, None))
            .and_then(|()| {
                metadata.complete_snapshot_chunk(DATABASE, name, "all", stored.len() as u64)
            })
            .and_then(|()| metadata.complete_snapshot_table(DATABASE, name))
            .map_err(|error| text(&error))?;
        TableStore::open(
            pintail_wire::table_directory(&root, name),
            table.table_schema().map_err(|error| text(&error))?,
            StoreOptions::default(),
        )
        .map_err(|error| text(&error))?
        .ingest(stored)
        .map_err(|error| text(&error))?;
    }
    drop(conn);
    pool.disconnect().await.map_err(|error| text(&error))?;
    metadata
        .set_database_replication_state(DATABASE, "polling", NOW)
        .and_then(|()| {
            metadata.create_api_key(&NewApiKey {
                id: "key",
                database_id: DATABASE,
                name: "oracle",
                sha256: &Sha256::digest(secret),
                mysql_native_password_hash: Some(&Sha1::digest(Sha1::digest(secret))),
                caching_sha2_password_hash: Some(&Sha256::digest(Sha256::digest(secret))),
                scopes_json: r#"["query","read"]"#,
                expires_at: None,
                now: NOW,
            })
        })
        .map_err(|error| text(&error))?;
    Ok(metadata_path)
}

/// Fails unless `conn` reads both tables whole.
async fn loaded(conn: &mut Conn) -> Result<(), String> {
    for (table, rows) in [("widths", WIDTHS_ROWS), ("many", MANY_ROWS)] {
        let counted: Option<usize> = conn
            .query_first(format!("SELECT COUNT(*) FROM {table}"))
            .await
            .map_err(|error| format!("count {table}: {error}"))?;
        if counted != Some(rows) {
            return Err(format!("{table} holds {counted:?} rows, not {rows}"));
        }
    }
    Ok(())
}

/// Runs `cases` against the `MySQL` at `source` and a wire server over a
/// copy of its tables.
pub fn sweep(source: OptsBuilder, cases: &[Case]) -> Result<Sweep, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let source = Opts::from(source);
        let data = tempfile::tempdir().map_err(|error| error.to_string())?;
        let metadata = copy(&source, data.path()).await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| error.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let server = tokio::spawn(pintail_wire::serve_until(
            listener,
            data.path().to_path_buf(),
            metadata,
            std::future::pending::<()>(),
        ));
        let here = Opts::from(
            OptsBuilder::default()
                .ip_or_hostname("127.0.0.1")
                .tcp_port(port)
                .user(Some("app"))
                .pass(Some("secret"))
                .db_name(Some("app")),
        );
        let connect =
            |opts: Opts| async move { Conn::new(opts).await.map_err(|error| error.to_string()) };
        let mut mysql = connect(source).await?;
        mysql
            .query_drop("SET SESSION max_execution_time = 60000")
            .await
            .map_err(|error| error.to_string())?;
        let mut pintail = connect(here.clone()).await?;
        loaded(&mut mysql).await?;
        loaded(&mut pintail).await?;
        let mut sweep = Sweep::default();
        for case in cases {
            let prepared = [
                ask(&mut mysql, case, true).await,
                ask(&mut pintail, case, true).await,
            ];
            // A row that could not be decoded leaves its connection unusable.
            if matches!(prepared[1], Err(Failure::Broken(_))) {
                pintail = connect(here.clone()).await?;
            }
            let [theirs_prepared, ours_prepared] = prepared;
            let answers = if case.area == Area::Parameters {
                Answers {
                    theirs: [theirs_prepared.clone(), theirs_prepared],
                    ours: [ours_prepared.clone(), ours_prepared],
                }
            } else {
                Answers {
                    theirs: [ask(&mut mysql, case, false).await, theirs_prepared],
                    ours: [ask(&mut pintail, case, false).await, ours_prepared],
                }
            };
            // Nothing after this would be compared with MySQL.
            for outcome in &answers.theirs {
                if let Err(Failure::Broken(error)) = outcome {
                    return Err(format!("MySQL's connection broke at {}: {error}", case.sql));
                }
            }
            let shown = |outcome: &Outcome| {
                let mut text = format!("{outcome:?}");
                if let Some((end, _)) = text.char_indices().nth(400) {
                    text.truncate(end);
                }
                text
            };
            let sql = format!("{} {:?}", case.sql, case.parameters);
            match judge(case, &answers) {
                Verdict::Same(types) => {
                    sweep.same += 1;
                    sweep.streamed += usize::from(case.area == Area::Streamed);
                    if let Some(types) = types {
                        sweep.types.entry(types).or_default().push(sql);
                    }
                }
                Verdict::OnlyHere => sweep.only_here.push(sql),
                Verdict::Refused => sweep.refused.push(sql),
                Verdict::Wrong(what) => sweep.wrong.push(format!(
                    "{sql}\n  {what}\n  MySQL    {}\n  prepared {}\n  ours     {}\n  prepared {}",
                    shown(&answers.theirs[0]),
                    shown(&answers.theirs[1]),
                    shown(&answers.ours[0]),
                    shown(&answers.ours[1]),
                )),
            }
        }
        server.abort();
        Ok(sweep)
    })
}

/// Each way the sweep once passed without having compared, or having
/// compared less than it said, planted and judged.
mod tests {
    use super::{Answer, Answers, Area, Case, Declared, Failure, Outcome, Value, Verdict};
    use super::{judge, spelled};

    const BIG: Declared = Declared::Integer {
        bytes: 8,
        unsigned: false,
    };

    fn case(area: Area) -> Case {
        Case {
            sql: "SELECT s8 FROM widths".to_owned(),
            parameters: Vec::new(),
            area,
        }
    }

    fn answered(declared: Declared, cell: &str) -> Answer {
        Answer {
            columns: vec![declared],
            rows: vec![vec![spelled(&Value::Bytes(cell.into()), declared)]],
        }
    }

    fn refused(message: &str) -> Outcome {
        Err(Failure::Refused(message.to_owned()))
    }

    fn verdict(area: Area, theirs: [Outcome; 2], ours: [Outcome; 2]) -> Verdict {
        judge(&case(area), &Answers { theirs, ours })
    }

    #[test]
    fn equal_answers_are_the_same() {
        let one = || Ok(answered(BIG, "1"));
        assert_eq!(
            verdict(Area::Expression, [one(), one()], [one(), one()]),
            Verdict::Same(None)
        );
    }

    #[test]
    fn a_table_that_is_not_there_is_no_allowed_refusal() {
        let one = || Ok(answered(BIG, "1"));
        let missing = || refused("ERROR 1146 (42S02): unknown table app.widths");
        for area in [Area::SetOperation, Area::Recursion, Area::Expression] {
            assert!(matches!(
                verdict(area, [one(), one()], [missing(), missing()]),
                Verdict::Wrong(_)
            ));
        }
        // Nor is a second protocol's own reason hidden behind an allowed one.
        let anchor = || refused("unknown table app.c");
        assert!(matches!(
            verdict(Area::Recursion, [one(), one()], [anchor(), missing()]),
            Verdict::Wrong(_)
        ));
        assert_eq!(
            verdict(Area::Recursion, [one(), one()], [anchor(), anchor()]),
            Verdict::Refused
        );
    }

    #[test]
    fn a_run_that_failed_on_mysql_alone_is_not_an_answer_only_here() {
        let one = || Ok(answered(BIG, "1"));
        for theirs in [
            [one(), refused("ERROR 3024 (HY000): interrupted")],
            [refused("ERROR 3024 (HY000): interrupted"), one()],
        ] {
            assert!(matches!(
                verdict(Area::Expression, theirs, [one(), one()]),
                Verdict::Wrong(_)
            ));
        }
        let no = || refused("ERROR 1264 (22003): Out of range value");
        assert_eq!(
            verdict(Area::Expression, [no(), no()], [one(), one()]),
            Verdict::OnlyHere
        );
    }

    #[test]
    fn a_lost_connection_is_never_taken_for_an_answer() {
        for lost in 0..4 {
            let mut outcomes = [(); 4].map(|()| Ok(answered(BIG, "1")));
            outcomes[lost] = Err(Failure::Broken("connection closed".to_owned()));
            let [text, prepared, ours, ours_prepared] = outcomes;
            assert!(matches!(
                verdict(Area::Expression, [text, prepared], [ours, ours_prepared]),
                Verdict::Wrong(_)
            ));
        }
    }

    #[test]
    fn digits_past_a_double_are_compared() {
        let declared = Declared::Decimal { scale: 2 };
        let theirs = || Ok(answered(declared, "9223372036854775807.00"));
        for other in ["9223372036854775800.00", "9223372036854775807"] {
            assert_eq!(
                verdict(
                    Area::SetOperation,
                    [theirs(), theirs()],
                    [theirs(), Ok(answered(declared, other))]
                ),
                Verdict::Wrong("the prepared rows differ")
            );
        }
    }

    #[test]
    fn mysqls_cut_prepared_row_is_not_right_as_text() {
        let (whole, cut) = (|| Ok(answered(BIG, "1901")), || Ok(answered(BIG, "109")));
        assert!(matches!(
            verdict(Area::Expression, [whole(), cut()], [cut(), cut()]),
            Verdict::Wrong(_)
        ));
        assert_eq!(
            verdict(Area::Expression, [whole(), cut()], [whole(), whole()]),
            Verdict::Same(None)
        );
    }

    #[test]
    fn another_type_and_a_result_held_whole_are_seen() {
        let one = || Ok(answered(BIG, "1"));
        let text = || Ok(answered(Declared::Text, "1"));
        assert_eq!(
            verdict(Area::Expression, [one(), one()], [text(), text()]),
            Verdict::Same(Some((BIG, Declared::Text)))
        );
        assert!(matches!(
            verdict(Area::Streamed, [one(), one()], [one(), one()]),
            Verdict::Wrong(_)
        ));
    }
}
