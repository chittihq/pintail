//! A generated sweep of JSON compared with truth values. Every round of
//! review found a new form - an alias, a subquery, a function that binds as
//! an integer - so the forms are crossed here instead of listed: each JSON
//! value, each comparison, each way of writing a truth value and each place
//! it can come from. Pintail must give `MySQL`'s answer or refuse with the
//! documented error; a different answer fails.

/// JSON values: booleans, a number, a string, a column path, and SQL NULL
/// from a path that is missing.
const JSON: &[&str] = &[
    "CAST('true' AS JSON)",
    "CAST('false' AS JSON)",
    "CAST('1' AS JSON)",
    "CAST('\"true\"' AS JSON)",
    "meta->'$.score'",
    "JSON_EXTRACT(meta, '$.missing')",
];

/// Comparisons of a JSON value `{J}` with a truth value `{X}`.
const COMPARISONS: &[&str] = &[
    "{J} = {X}",
    "{X} <> {J}",
    "{J} < {X}",
    "{J} IN (0, {X})",
    "{J} <=> {X}",
    "{J} BETWEEN {X} AND 2",
    "{X} BETWEEN {J} AND CAST('2' AS JSON)",
    "NULLIF({J}, {X})",
    "GREATEST({J}, {X})",
];

/// Truth values as written, with a plain integer and a BOOLEAN-typed
/// non-truth form as controls.
const TRUTH: &[&str] = &[
    "user_id > 2",
    "TRUE",
    "meta IS NULL",
    "status LIKE 's%'",
    "status REGEXP '^s'",
    "NOT (user_id > 2)",
    "user_id > 2 AND id > 3",
    "id IN (1, 2)",
    "id BETWEEN 2 AND 5",
    "user_id <=> 2",
    "user_id > 2 IS TRUE",
    "EXISTS (SELECT 1)",
    "ISNULL(meta)",
    "JSON_VALID(status)",
    "STRCMP(status, 'pending')",
    "IS_IPV4('1.2.3.4')",
    "id MEMBER OF ('[1, 2]')",
    "ST_CONTAINS(POINT(1, 1), POINT(1, 1))",
    "+(user_id > 2)",
    "user_id",
];

/// Where the truth value reaches the comparison from. `E` is the comparison
/// with `T` already in place, `E(p)` the comparison over a name `p`.
const CONTEXTS: &[(&str, &str)] = &[
    ("direct", "SELECT id, {E} FROM orders ORDER BY id"),
    (
        "alias in having",
        "SELECT id, {T} AS p FROM orders HAVING {E(p)} ORDER BY id",
    ),
    (
        "alias in order by",
        "SELECT id, {T} AS p FROM orders ORDER BY {E(p)}, id",
    ),
    (
        "derived table",
        "SELECT id, {E(p)} FROM (SELECT id, meta, {T} AS p FROM orders) d ORDER BY id",
    ),
    (
        "cte",
        "WITH d AS (SELECT id, meta, {T} AS p FROM orders) SELECT id, {E(p)} FROM d ORDER BY id",
    ),
    (
        "union",
        "SELECT id, {E(p)} FROM (SELECT id, meta, {T} AS p FROM orders \
         UNION ALL SELECT 0, NULL, NULL) u ORDER BY id",
    ),
    (
        "if",
        "SELECT id, {E(IF({T}, TRUE, FALSE))} FROM orders ORDER BY id",
    ),
    (
        "coalesce",
        "SELECT id, {E(COALESCE({T}, FALSE))} FROM orders ORDER BY id",
    ),
    (
        "case",
        "SELECT id, {E(CASE WHEN {T} THEN TRUE ELSE FALSE END)} FROM orders ORDER BY id",
    ),
    (
        "subquery reading a table",
        "SELECT id, {E((SELECT {T} FROM orders o WHERE o.id = 1))} FROM orders ORDER BY id",
    ),
    (
        "table-less subquery",
        "SELECT id, {E((SELECT {T} FROM DUAL))} FROM orders ORDER BY id",
    ),
    ("aggregate", "SELECT {E(MAX({T}))} FROM orders"),
];

/// One generated statement: its family (context) and text.
pub struct Case {
    pub family: &'static str,
    pub sql: String,
}

/// Every combination, minus the ones that do not form a statement: an
/// aggregate beside a column of the grouped rows.
pub fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for &(family, template) in CONTEXTS {
        for json in JSON {
            if family == "aggregate" && json.contains("meta") {
                continue;
            }
            // A table-less subquery here selects constants only.
            for comparison in COMPARISONS {
                for truth in TRUTH {
                    if family == "table-less subquery"
                        && ["id", "user_id", "status", "meta"]
                            .iter()
                            .any(|column| truth.contains(column))
                    {
                        continue;
                    }
                    let compare = |operand: &str| {
                        comparison
                            .replace("{J}", json)
                            .replace("{X}", &format!("({operand})"))
                    };
                    let mut sql = template.to_owned();
                    // `{E(...)}`: the comparison over what the parentheses hold.
                    while let Some(start) = sql.find("{E(") {
                        let mut depth = 0;
                        let mut end = start + 2;
                        for (offset, byte) in sql[start + 2..].bytes().enumerate() {
                            match byte {
                                b'(' => depth += 1,
                                b')' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        end = start + 2 + offset;
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                        let operand = sql[start + 3..end].replace("{T}", truth);
                        sql = format!("{}{}{}", &sql[..start], compare(&operand), &sql[end + 2..]);
                    }
                    let sql = sql.replace("{E}", &compare(truth)).replace("{T}", truth);
                    cases.push(Case { family, sql });
                }
            }
        }
    }
    cases
}

/// One call of every function Pintail binds that answers a number or a
/// truth value, with arguments `MySQL` accepts, each compared with JSON
/// `true`, `false`, `1` and `0`: which functions are truth values beside
/// JSON is measured here, not remembered.
pub const FUNCTION_CALLS: &[&str] = &[
    "ABS('1')",
    "ACOS('1')",
    "BIT_COUNT('1')",
    "CEIL('1')",
    "CHAR_LENGTH('1')",
    "DAY('2024-01-01')",
    "DAYOFYEAR('2024-01-01')",
    "FIELD('1', '1')",
    "FIND_IN_SET('1', '1')",
    "FLOOR('1')",
    "HOUR('1')",
    "INET_ATON('1')",
    "INSTR('1', '1')",
    "IS_IPV4('1')",
    "IS_IPV4_COMPAT('1')",
    "IS_IPV4_MAPPED('1')",
    "IS_IPV6('1')",
    "IS_UUID('1')",
    "ISNULL('1')",
    "JSON_CONTAINS('1', '1')",
    "JSON_CONTAINS_PATH('{\"a\":1}', 'one', '$.a')",
    "JSON_DEPTH('1')",
    "JSON_LENGTH('1')",
    "JSON_OVERLAPS('1', '1')",
    "JSON_VALID('1')",
    "LENGTH('1')",
    "LOCATE('1', '1')",
    "MBRCONTAINS(POINT(1, 1), POINT(1, 1))",
    "MBRDISJOINT(POINT(1, 1), POINT(1, 1))",
    "MBREQUALS(POINT(1, 1), POINT(1, 1))",
    "MBRINTERSECTS(POINT(1, 1), POINT(1, 1))",
    "MBRWITHIN(POINT(1, 1), POINT(1, 1))",
    "MOD('1', '1')",
    "MONTH('2024-01-01')",
    "OCTET_LENGTH('1')",
    "REGEXP_INSTR('1', '1')",
    "REGEXP_LIKE('1', '1')",
    "ROUND('1')",
    "SIGN('1')",
    "SQRT('1')",
    "ST_CONTAINS(POINT(1, 1), POINT(1, 1))",
    "ST_DIMENSION(ST_GEOMFROMTEXT('LINESTRING(0 0,1 1,0 0)'))",
    "ST_DISJOINT(POINT(1, 1), POINT(1, 1))",
    "ST_INTERSECTS(POINT(1, 1), POINT(1, 1))",
    "ST_ISCLOSED(ST_GEOMFROMTEXT('LINESTRING(0 0,1 1,0 0)'))",
    "ST_ISEMPTY(ST_GEOMFROMTEXT('LINESTRING(0 0,1 1,0 0)'))",
    "ST_SRID(ST_GEOMFROMTEXT('LINESTRING(0 0,1 1,0 0)'))",
    "ST_WITHIN(POINT(1, 1), POINT(1, 1))",
    "ST_X(POINT(1, 1))",
    "ST_Y(POINT(1, 1))",
    "STRCMP('1', '1')",
    "TIME_TO_SEC('1')",
    "TRUNCATE('1', '1')",
    "WEEK('2024-01-01')",
    "WEEKDAY('2024-01-01')",
    "WEEKOFYEAR('2024-01-01')",
];

/// The function sweep: one statement per call.
pub fn function_cases() -> Vec<Case> {
    FUNCTION_CALLS
        .iter()
        .map(|call| Case {
            family: "json beside every function",
            sql: format!(
                "SELECT CAST('true' AS JSON) = {call}, CAST('false' AS JSON) = {call}, \
                 CAST('1' AS JSON) = {call}, CAST('0' AS JSON) = {call}"
            ),
        })
        .collect()
}

/// A table with a column of every integer width, signed and unsigned,
/// YEAR, DECIMAL, a BOOLEAN and a DATE, holding values around 2^53, 2^63
/// and 2^64, for JSON constants compared with columns.
pub const NUMS_SQL: &str = "CREATE TABLE nums (\
       id BIGINT PRIMARY KEY, i8 TINYINT, u8 TINYINT UNSIGNED, i16 SMALLINT,\
       i32 INT, u32 INT UNSIGNED, i64 BIGINT, u64 BIGINT UNSIGNED, y YEAR,\
       d DECIMAL(22,2), b BOOLEAN, dt DATE);\
     INSERT INTO nums VALUES\
       (1, 0, 0, 0, 0, 0, 0, 0, 2000, 0.00, 0, '2024-01-01'),\
       (2, 1, 1, 1, 1, 1, 1, 1, 2001, 1.00, 1, '2024-01-02'),\
       (3, 2, 2, 2, 2, 2, 2, 2, 2024, 2.50, 1, '2024-01-02'),\
       (4, -1, 255, -1, -1, 4294967295, -1, 18446744073709551615, 1999, -1.00, 0, '1999-12-31'),\
       (5, 127, 200, 32767, 2147483647, 100, 9007199254740992, 9007199254740992, 2155, 1000.00, 1, '2155-01-01'),\
       (6, -128, 3, -32768, -2147483648, 3, 9007199254740993, 9007199254740993, 1901, 1.50, 0, '1901-01-01'),\
       (7, 3, 4, 3, 3, 4, 9223372036854775807, 9223372036854775808, 2069, 9007199254740993.00, 1, '2069-06-30'),\
       (8, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);";

/// The columns of `nums` compared with JSON constants.
const NUMS_COLUMNS: &[&str] = &[
    "i8", "u8", "i16", "i32", "u32", "i64", "u64", "y", "d", "b", "dt", "id",
];

/// JSON constants: integers of every size and sign around the type limits,
/// fractions, exponents, numeric and non-numeric strings, booleans, null,
/// containers, a date string, and a path read.
const JSON_CONSTANTS: &[&str] = &[
    "CAST('0' AS JSON)",
    "CAST('1' AS JSON)",
    "CAST('-1' AS JSON)",
    "CAST('2' AS JSON)",
    "CAST('2.5' AS JSON)",
    "CAST('1.5' AS JSON)",
    "CAST('2.0' AS JSON)",
    "CAST('1e3' AS JSON)",
    "CAST('\"1.5\"' AS JSON)",
    "CAST('\"1e3\"' AS JSON)",
    "CAST('\"2\"' AS JSON)",
    "CAST('true' AS JSON)",
    "CAST('false' AS JSON)",
    "CAST('null' AS JSON)",
    "CAST('\"2024\"' AS JSON)",
    "CAST('24' AS JSON)",
    "CAST('2024' AS JSON)",
    "CAST('9007199254740992' AS JSON)",
    "CAST('9007199254740993' AS JSON)",
    "CAST('9223372036854775807' AS JSON)",
    "CAST('9223372036854775808' AS JSON)",
    "CAST('18446744073709551615' AS JSON)",
    "CAST('18446744073709551616' AS JSON)",
    "CAST('-9223372036854775808' AS JSON)",
    "CAST('[1]' AS JSON)",
    "CAST('{\"a\": 1}' AS JSON)",
    "CAST('\"2024-01-02\"' AS JSON)",
    "JSON_EXTRACT('{\"x\": 2.5}', '$.x')",
];

/// [`JSON_CONSTANTS`], for the review measure's new forms.
pub fn column_constants() -> &'static [&'static str] {
    JSON_CONSTANTS
}

/// Comparisons of a column `{C}` with a JSON constant `{J}`.
const COLUMN_COMPARISONS: &[&str] = &[
    "{C} = {J}",
    "{J} = {C}",
    "{C} <=> {J}",
    "{C} < {J}",
    "{C} >= {J}",
    "{C} IN ({J})",
    "{C} IN ({J}, 0)",
    "{C} NOT IN ({J})",
    "{C} BETWEEN {J} AND {J}",
    "{C} BETWEEN 0 AND {J}",
    "{J} BETWEEN {C} AND {C}",
    "({C}, id) = ({J}, 1)",
    "NULLIF({J}, {C})",
];

/// Where the column is read from.
const COLUMN_CONTEXTS: &[(&str, &str)] = &[
    (
        "column: select list",
        "SELECT id, {E} FROM nums ORDER BY id",
    ),
    ("column: where", "SELECT id FROM nums WHERE {E} ORDER BY id"),
    (
        "column: join",
        "SELECT a.id FROM nums a JOIN nums b ON b.id = a.id AND {E} ORDER BY a.id",
    ),
    (
        "column: derived table",
        "SELECT id, {E} FROM (SELECT * FROM nums) n ORDER BY id",
    ),
    (
        "column: cte",
        "WITH n AS (SELECT * FROM nums) SELECT id, {E} FROM n ORDER BY id",
    ),
    (
        "column: union",
        "SELECT id, {E} FROM (SELECT * FROM nums UNION ALL SELECT * FROM nums WHERE id = 8) n \
         ORDER BY id",
    ),
];

/// JSON constants compared with columns of every kind, in every place a
/// column can come from, and with a `JSON_TABLE` column.
pub fn column_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for &(family, template) in COLUMN_CONTEXTS {
        for column in NUMS_COLUMNS {
            let column = if family == "column: join" {
                format!("a.{column}")
            } else {
                (*column).to_owned()
            };
            for json in JSON_CONSTANTS {
                for comparison in COLUMN_COMPARISONS {
                    let comparison = if family == "column: join" {
                        comparison.replace("id)", "a.id)")
                    } else {
                        (*comparison).to_owned()
                    };
                    let expression = comparison.replace("{C}", &column).replace("{J}", json);
                    cases.push(Case {
                        family,
                        sql: template.replace("{E}", &expression),
                    });
                }
            }
        }
    }
    for json in JSON_CONSTANTS {
        for comparison in COLUMN_COMPARISONS {
            let expression = comparison
                .replace("{C}", "v")
                .replace("{J}", json)
                .replace("id)", "n)");
            cases.push(Case {
                family: "column: json_table",
                sql: format!(
                    "SELECT n, {expression} FROM JSON_TABLE('[0, 1, 2, 9007199254740993, \
                     9223372036854775807]', '$[*]' COLUMNS (n FOR ORDINALITY, v BIGINT PATH '$')) t \
                     ORDER BY n"
                ),
            });
        }
    }
    // NULLIF with a JSON aggregate first: a stored value, read twice safely.
    for sql in [
        "SELECT NULLIF(MAX(meta->'$.score'), 0) FROM orders",
        "SELECT user_id, NULLIF(JSON_ARRAYAGG(meta->'$.missing'), CAST('[null]' AS JSON)) \
         FROM orders GROUP BY user_id ORDER BY user_id",
        "SELECT NULLIF(MIN(meta->'$.score'), CAST('0.5' AS JSON)) FROM orders",
    ] {
        cases.push(Case {
            family: "nullif over an aggregate",
            sql: sql.to_owned(),
        });
    }
    cases
}

/// The Pintail schema of [`NUMS_SQL`].
pub fn nums_schema() -> pintail_types::TableSchema {
    use pintail_types::{Column, DataType};
    let decimal = DataType::Decimal {
        precision: 22,
        scale: 2,
    };
    pintail_types::TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::Int64, false),
            Column::new(2, "i8", DataType::Int8, true),
            Column::new(3, "u8", DataType::UInt8, true),
            Column::new(4, "i16", DataType::Int16, true),
            Column::new(5, "i32", DataType::Int32, true),
            Column::new(6, "u32", DataType::UInt32, true),
            Column::new(7, "i64", DataType::Int64, true),
            Column::new(8, "u64", DataType::UInt64, true),
            Column::new(9, "y", DataType::Year, true),
            Column::new(10, "d", decimal, true),
            Column::new(11, "b", DataType::Boolean, true),
            Column::new(12, "dt", DataType::Date32, true),
        ],
    )
    .expect("nums schema")
}

/// The rows of [`NUMS_SQL`], as Pintail stores them.
#[allow(clippy::too_many_lines)] // one literal row per fixture row
pub fn nums_rows() -> Vec<pintail_types::StoredRow> {
    use pintail_types::{KeyPart, PrimaryKey, StoredRow, Value};
    type Row = (
        i64,
        i64,
        u64,
        i64,
        i64,
        u64,
        i64,
        u64,
        u64,
        &'static str,
        bool,
        &'static str,
    );
    let rows: [Row; 7] = [
        (1, 0, 0, 0, 0, 0, 0, 0, 2000, "0.00", false, "2024-01-01"),
        (2, 1, 1, 1, 1, 1, 1, 1, 2001, "1.00", true, "2024-01-02"),
        (3, 2, 2, 2, 2, 2, 2, 2, 2024, "2.50", true, "2024-01-02"),
        (
            4,
            -1,
            255,
            -1,
            -1,
            4_294_967_295,
            -1,
            u64::MAX,
            1999,
            "-1.00",
            false,
            "1999-12-31",
        ),
        (
            5,
            127,
            200,
            32_767,
            2_147_483_647,
            100,
            9_007_199_254_740_992,
            9_007_199_254_740_992,
            2155,
            "1000.00",
            true,
            "2155-01-01",
        ),
        (
            6,
            -128,
            3,
            -32_768,
            -2_147_483_648,
            3,
            9_007_199_254_740_993,
            9_007_199_254_740_993,
            1901,
            "1.50",
            false,
            "1901-01-01",
        ),
        (
            7,
            3,
            4,
            3,
            3,
            4,
            i64::MAX,
            9_223_372_036_854_775_808,
            2069,
            "9007199254740993.00",
            true,
            "2069-06-30",
        ),
    ];
    let mut stored = rows
        .into_iter()
        .map(|(id, i8, u8, i16, i32, u32, i64, u64, y, d, b, dt)| {
            StoredRow::new(
                PrimaryKey::new(vec![KeyPart::Int64(id)]).expect("nums key"),
                vec![
                    Value::Int64(id),
                    Value::Int64(i8),
                    Value::UInt64(u8),
                    Value::Int64(i16),
                    Value::Int64(i32),
                    Value::UInt64(u32),
                    Value::Int64(i64),
                    Value::UInt64(u64),
                    Value::UInt64(y),
                    Value::Utf8(d.to_owned()),
                    Value::Boolean(b),
                    Value::Utf8(dt.to_owned()),
                ],
                id.unsigned_abs(),
                false,
            )
        })
        .collect::<Vec<_>>();
    let mut empty = vec![Value::Null; 12];
    empty[0] = Value::Int64(8);
    stored.push(StoredRow::new(
        PrimaryKey::new(vec![KeyPart::Int64(8)]).expect("nums key"),
        empty,
        8,
        false,
    ));
    stored
}

/// A statement's identity in the rc4 floor: the first 16 hex digits of the
/// SHA-256 of its text.
pub fn statement_hash(sql: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    Sha256::digest(sql.as_bytes()).iter().take(8).fold(
        String::with_capacity(16),
        |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        },
    )
}

/// The statements of this sweep that v0.1.8-rc4 answered as `MySQL` 8.4
/// does, by [`statement_hash`], measured over the wire with
/// `tests/sqllogic/json-truth-baseline.ts`. A statement on this list that is
/// now answered differently, or refused, fails the stage: a fix may not
/// lose what a release already answered.
const RC4_MATCHED: &str = include_str!("oracle_json_truth_rc4.txt");

/// The review measure's statements v0.1.8-rc4 answered as `MySQL` 8.4 does,
/// with the same column names and kinds, measured the same way.
const RC4_REVIEW_MATCHED: &str = include_str!("oracle_json_review_rc4.txt");

/// Every statement dev answered as `MySQL` 8.4 does before this series
/// (values, names and kinds), measured the same way: the series may not lose
/// what dev answers either.
const DEV_MATCHED: &str = include_str!("oracle_json_truth_dev.txt");

/// The floor: [`RC4_MATCHED`], [`RC4_REVIEW_MATCHED`] and [`DEV_MATCHED`]
/// as one set.
pub fn rc4_matched() -> std::collections::BTreeSet<&'static str> {
    [RC4_MATCHED, RC4_REVIEW_MATCHED, DEV_MATCHED]
        .iter()
        .flat_map(|list| list.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

/// The statements this sweep expects Pintail to refuse, one per line as
/// `<hash> <family>`. A new refusal, or one fewer, fails the stage until it
/// is pinned here, statement by statement, so a fix cannot hide behind a
/// refusal nobody chose. The run writes its own list to
/// `validate-out/oracle-json-truth-refused.txt` (what is refused, and why,
/// beside it in `oracle-json-truth-refusals.txt`); the kinds are recorded in
/// `docs/limitations.md`.
pub const PINNED_REFUSED: &str = include_str!("oracle_json_truth_refused.txt");

/// The statements `MySQL` itself refuses, pinned the same way: a statement
/// `MySQL` stops answering is never skipped silently.
pub const PINNED_MYSQL_REFUSED: &str = include_str!("oracle_json_truth_mysql_refused.txt");

/// Statements answered with `MySQL`'s values but another kind of column,
/// each a documented limitation (see the file's header), pinned the same
/// way.
pub const PINNED_TYPE_DIFFERENCES: &str = include_str!("oracle_json_truth_type_differences.txt");

/// Statements answered differently from `MySQL`, as rc4 answers them, by a
/// limitation recorded in `docs/limitations.md` (a derived column of a shape
/// outside the measured list compares by the JSON order), each with its
/// statement; one that is answered as `MySQL` now fails until it is
/// removed.
pub const PINNED_AS_RC4: &str = include_str!("oracle_json_truth_as_rc4.txt");

/// [`PINNED_AS_RC4`] as hash to rc4's own rows, each line
/// `<hash> <family> -- <statement> ==> <rows as JSON>`.
pub fn as_rc4() -> std::collections::BTreeMap<&'static str, String> {
    PINNED_AS_RC4
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .filter_map(|line| {
            let hash = line.split_whitespace().next()?;
            let rows = line.rsplit_once(" ==> ")?.1.trim();
            let rows: Vec<Vec<Option<String>>> = serde_json::from_str(rows).ok()?;
            Some((hash, rows_text(rows)))
        })
        .collect()
}

/// Rows as one canonical text, to compare a pinned answer with Pintail's.
pub fn rows_text(rows: impl IntoIterator<Item = Vec<Option<String>>>) -> String {
    serde_json::to_string(&rows.into_iter().collect::<Vec<_>>()).unwrap_or_default()
}

/// Statements of the floor that rc4 or dev answered as `MySQL` only because
/// the fixture's rows hide where their rule is wrong; the file's header
/// says why, and the review measure holds the statements that show it.
pub const FLOOR_EXCEPTIONS: &str = include_str!("oracle_json_truth_floor_exceptions.txt");

/// How many statements [`FLOOR_EXCEPTIONS`] holds, and the number each of
/// them must use: an entry cannot join the list unseen.
pub const FLOOR_EXCEPTION_COUNT: usize = 0;
/// See [`FLOOR_EXCEPTION_COUNT`].
pub const FLOOR_EXCEPTION_NUMBER: &str = "9007199254740993.5";

/// The hashes of a pinned list.
pub fn pinned(list: &str) -> std::collections::BTreeSet<&str> {
    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|hash| !hash.starts_with('#'))
        .collect()
}
