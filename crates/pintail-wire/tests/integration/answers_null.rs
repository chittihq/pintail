//! Everything that can answer NULL for values that are not, over columns
//! that never are: what `NOT IN` makes of it, and how its column is declared.
//! Both read one list, `ScalarFunction::answers_null` and
//! `BinaryOp::answers_null`; a function missing there is found here.

use crate::common;

use common::{DATABASE, Replica};
use pintail_protocol::ColumnFlags;
use pintail_types::Value;

/// Two numbers and texts that are a date, no date, no time and nothing.
const ROWS: &str = "(SELECT 1 AS id, 'one' AS body UNION ALL SELECT 2, '2024-02-30' \
     UNION ALL SELECT 3, '2024-01-01' UNION ALL SELECT 4, '' UNION ALL SELECT 5, '99:99:99')";

const EXPRESSIONS: &[&str] = &[
    "t.id / (t.id - 1)",
    "t.id DIV (t.id - 1)",
    "t.id % (t.id - 1)",
    "MOD(t.id, t.id - 1)",
    "LN(t.id - 1)",
    "LOG(t.id - 1)",
    "LOG(t.id, 8)",
    "LOG2(t.id - 1)",
    "LOG10(t.id - 1)",
    "SQRT(CAST(t.id AS SIGNED) - 2)",
    "ASIN(t.id)",
    "ACOS(t.id)",
    "DATE(t.body)",
    "TIME(t.body)",
    "YEAR(t.body)",
    "MONTH(t.body)",
    "DAY(t.body)",
    "HOUR(t.body)",
    "WEEK(t.body)",
    "DAYOFWEEK(t.body)",
    "WEEKDAY(t.body)",
    "DAYOFYEAR(t.body)",
    "QUARTER(t.body)",
    "DAYNAME(t.body)",
    "MONTHNAME(t.body)",
    "LAST_DAY(t.body)",
    "TO_DAYS(t.body)",
    "TO_SECONDS(t.body)",
    "YEARWEEK(t.body)",
    "DATEDIFF(t.body, '2020-01-01')",
    "TIMESTAMPDIFF(DAY, t.body, '2020-01-01')",
    "DATE_ADD(t.body, INTERVAL 1 DAY)",
    "DATE_FORMAT(t.body, '%Y')",
    "TIME_FORMAT(t.body, '%H')",
    "STR_TO_DATE(t.body, '%Y-%m-%d')",
    "UNIX_TIMESTAMP(t.body)",
    "FROM_UNIXTIME(CAST(t.id AS SIGNED) - 2)",
    "MAKEDATE(2020, t.id - 1)",
    "MAKETIME(t.id, 58 + t.id, 1)",
    "TIME_TO_SEC(t.body)",
    "TIMESTAMP(t.body)",
    "MICROSECOND(t.body)",
    "EXTRACT(DAY FROM t.body)",
    "ADDTIME('10:00:00', t.body)",
    "SUBTIME('10:00:00', t.body)",
    "TIMEDIFF('10:00:00', t.body)",
    "CONVERT_TZ('2020-01-01', t.body, '+00:00')",
    "CAST(t.body AS DATE)",
    "CAST(t.body AS DATETIME)",
    "CAST(t.body AS TIME)",
    "CAST(t.body AS YEAR)",
    "CAST(IF(t.id > 2, DATE '9999-12-31', DATE '2020-01-01') AS YEAR)",
    "CAST(IF(t.id > 2, TIMESTAMP '1800-12-31 00:00:00', TIMESTAMP '2020-01-01 00:00:00') AS YEAR)",
    "CAST(t.id AS BINARY(900000000))",
    "UNHEX(t.body)",
    "FROM_BASE64(t.body)",
    "INET_ATON(t.body)",
    "INET_NTOA(CAST(t.id AS SIGNED) - 2)",
    "INET6_ATON(t.body)",
    "ELT(t.id - 1, 'a', 'b')",
    "NULLIF(t.id, 1)",
    "LPAD(t.body, CAST(t.id AS SIGNED) - 2, 'x')",
    "RPAD(t.body, CAST(t.id AS SIGNED) - 2, 'x')",
    "REGEXP_SUBSTR(t.body, 'zzz')",
    "CONV(t.id, t.id, 10)",
    "SHA2(t.body, IF(t.id = 1, 5, 256))",
    r#"JSON_VALUE(CONCAT('{"a":', t.id, '}'), IF(t.id = 1, '$.b', '$.a'))"#,
    r#"JSON_EXTRACT('{"a":1}', IF(t.id = 1, '$.b', '$.a'))"#,
    r#"JSON_UNQUOTE(JSON_EXTRACT('{"a":1}', IF(t.id = 1, '$.b', '$.a')))"#,
    r#"JSON_SEARCH('["x"]', 'one', IF(t.id = 1, 'y', 'x'))"#,
    r#"JSON_LENGTH('{"a":1}', IF(t.id = 1, '$.b', '$.a'))"#,
    r#"JSON_KEYS('{"a":{}}', IF(t.id = 1, '$.b', '$.a'))"#,
    r#"JSON_CONTAINS('{"a":1}', '1', IF(t.id = 1, '$.b', '$.a'))"#,
    "CASE WHEN t.id > 1 THEN t.id END",
    "IF(t.id > 1, t.id, NULL)",
    "SPACE(t.id - 2) + 0",
    "t.id / 2",
    "ROUND(t.id / (t.id - 1), 1)",
    "IFNULL(t.id / (t.id - 1), NULL)",
    "GREATEST(t.id, t.id / (t.id - 1))",
    "CONCAT('a', t.id / (t.id - 1))",
    "-(t.id / (t.id - 1))",
    "(t.id / (t.id - 1)) + 1",
    "(t.id / (t.id - 1)) > 0",
    "SQRT(t.id - 2)",
    "LOG(t.id, 2)",
    "LOG(t.id - 1, 2)",
    "POW(t.id, 2)",
    "EXP(t.id)",
    "COT(t.id)",
    "DATEDIFF(t.body, t.body)",
    "TIMESTAMPDIFF(DAY, t.body, t.body)",
    "STR_TO_DATE(t.body, '%Y')",
    "FROM_UNIXTIME(t.id - 5)",
    "FROM_DAYS(t.id)",
    "MAKEDATE(t.id, t.id - 1)",
    "MAKETIME(t.id, 99, 1)",
    "SEC_TO_TIME(t.id)",
    "CAST(t.body AS SIGNED)",
    "CAST(t.body AS DECIMAL(5,2))",
    "CAST(t.id AS CHAR)",
    "CAST(t.body AS JSON)",
    "INET_NTOA(t.id - 5)",
    "UUID_TO_BIN('x')",
    "CONV(t.body, 99, 10)",
    "ELT(t.id, 'a')",
    "SUBSTRING_INDEX(t.body, 'a', 1)",
    "REPEAT(t.body, 2)",
    "LPAD(t.body, t.id - 2, 'x')",
    "RPAD(t.body, -t.id, 'x')",
    "SPACE(t.id)",
    "INSERT(t.body, 1, 1, 'x')",
    "REPLACE(t.body, 'a', 'b')",
    "CONCAT(t.body, 'x')",
    "CONCAT_WS('-', t.body)",
    "REGEXP_REPLACE(t.body, 'a', 'b')",
    "JSON_EXTRACT('{}', '$.a')",
    "JSON_UNQUOTE(JSON_EXTRACT('{}', '$.a'))",
    "JSON_VALUE('{}', '$.a')",
    "JSON_SEARCH('{}', 'one', 'x')",
    "JSON_KEYS('[]')",
    "JSON_LENGTH('{}', '$.a')",
    "JSON_TYPE('1')",
    "JSON_CONTAINS_PATH('{}', 'one', '$.a')",
    "JSON_CONTAINS('{}', '1', '$.a')",
    "ADDTIME(t.body, 'x')",
    "TIMEDIFF(t.body, 'x')",
    "CONVERT_TZ('2020-01-01', t.body, t.body)",
    "PERIOD_ADD(202001, t.id)",
    "ST_X(ST_GeomFromText('POINT(1 1)'))",
    "CHAR(t.id)",
    "FIELD(t.id, 1)",
    "FIND_IN_SET(t.body, 'a')",
    "SOUNDEX(t.body)",
    "CASE WHEN t.id > 1 THEN 1 END",
    "IF(t.id > 1, 1, NULL)",
    "IFNULL(NULL, NULL)",
    "GREATEST(t.id, 1)",
    "INTERVAL(t.id, 1)",
    "t.id / 1",
    "-t.id",
    "t.id << 1",
    "ROUND(t.id / 0)",
    "TRUNCATE(t.id, 1)",
    "FORMAT(t.id, 1)",
    "BIT_COUNT(t.id)",
    "CRC32(t.body)",
    "SHA2(t.body, 5)",
    "SHA2(t.body, 256)",
    "MD5(t.body)",
    "EXPORT_SET(t.id, 'Y', 'N')",
    "MAKE_SET(t.id, 'a')",
    "QUOTE(t.body)",
    "STRCMP(t.body, 'a')",
    "BIN(t.id)",
    "HEX(t.body)",
    "ORD(t.body)",
    "LEFT(t.body, 1)",
    "DATE('2020-13-01')",
    "YEAR('x')",
    "(SELECT NULL)",
    "LOCATE('a', t.body)",
    "JSON_VALID(t.body)",
    "JSON_DEPTH('[]')",
];

#[test]
fn no_function_hides_the_null_it_answers() {
    let replica = Replica::seed();
    let engine = replica.engine();
    let (mut wrong, mut nulls, mut refused) = (Vec::new(), 0, Vec::new());
    for expression in EXPRESSIONS {
        let answer = |sql: &str| engine.execute(DATABASE, sql, 100);
        let value = match answer(&format!("SELECT {expression} FROM {ROWS} t")) {
            Ok(value) => value,
            Err(error) => {
                refused.push(format!("{expression}: {error}"));
                continue;
            }
        };
        let known = value
            .rows
            .iter()
            .filter(|row| row[0] != Value::Null)
            .count();
        nulls += value.rows.len() - known;
        let declared = value.fields[0].wire_column.as_ref().expect("a declaration");
        if known < value.rows.len() && declared.colflags.contains(ColumnFlags::NOT_NULL_FLAG) {
            wrong.push(format!("{expression} is declared NOT NULL"));
        }
        // No value is in the list, so what is not NULL stays; a NULL does not.
        let theirs = expression.replace("t.", "u.");
        for (side, sql) in [
            (
                "left",
                format!(
                    "SELECT t.id FROM {ROWS} t WHERE {expression} NOT IN \
                     (SELECT u.id + 777777777 FROM {ROWS} u WHERE u.id = t.id)"
                ),
            ),
            (
                "right",
                format!(
                    "SELECT t.id FROM {ROWS} t WHERE t.id + 777777777 NOT IN \
                     (SELECT {theirs} FROM {ROWS} u WHERE u.id = t.id)"
                ),
            ),
        ] {
            match answer(&sql) {
                Ok(kept) if kept.rows.len() == known => {}
                Ok(kept) => wrong.push(format!(
                    "{expression} {side} of NOT IN: {} rows of {known}",
                    kept.rows.len()
                )),
                Err(error) => refused.push(format!("{expression} {side}: {error}")),
            }
        }
    }
    println!("{nulls} NULLs; refused: {refused:#?}");
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(nulls > 150, "{nulls}");
    assert!(refused.len() < 20, "{refused:#?}");
}

/// `TIMESTAMP(text)` is the text as a cast reads it: no day is taken that
/// its month does not have.
#[test]
fn a_timestamp_of_text_is_a_day_there_is() {
    let replica = Replica::seed();
    let engine = replica.engine();
    let answer = engine
        .execute(
            DATABASE,
            "SELECT TIMESTAMP(d), TIMESTAMP(d, '01:00:00'), CAST(d AS DATETIME) FROM \
             (SELECT '2024-02-29' AS d UNION ALL SELECT '2024-02-30' UNION ALL SELECT 'x') t",
            10,
        )
        .expect("answer");
    let missing = answer
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| *value == Value::Null)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(missing, [[false; 3], [true; 3], [true; 3]], "{answer:?}");
}
