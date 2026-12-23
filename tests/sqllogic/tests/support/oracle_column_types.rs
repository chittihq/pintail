//! Statements whose answer is held to `MySQL`'s values and to the kind of
//! column `MySQL` answers them with: a client reads a number typed DECIMAL
//! as text, so a right value under a wrong type is still a wrong answer.
//!
//! The statements read the `nums` table of [`super::oracle_json_truth`],
//! which has a column of every integer width.

/// Columns of `nums` that are signed (or a truth value), and unsigned.
const SIGNED: [&str; 5] = ["i8", "i16", "i32", "i64", "b"];
const UNSIGNED: [&str; 4] = ["u8", "u32", "u64", "y"];

/// Every signed column united with every unsigned one, in both orders, read
/// as it is and through an expression over it.
fn mixed_signs() -> Vec<String> {
    let mut cases = Vec::new();
    for signed in SIGNED {
        for unsigned in UNSIGNED {
            for (first, second) in [(signed, unsigned), (unsigned, signed)] {
                let union =
                    format!("SELECT {first} AS x FROM nums UNION ALL SELECT {second} FROM nums");
                cases.push(union.clone());
                for (columns, tail) in [
                    ("x", ""),
                    ("x + 0", ""),
                    ("x = 3", ""),
                    ("x", " WHERE x = 3"),
                    ("x", " WHERE x < 0 OR x IS NULL"),
                    ("DISTINCT x", ""),
                    ("SUM(x), MIN(x), MAX(x), AVG(x)", ""),
                    ("IF(x > 2, x, 0), IFNULL(x, -1), -x", ""),
                ] {
                    cases.push(format!("SELECT {columns} FROM ({union}) d{tail}"));
                }
                for operator in ["UNION", "INTERSECT", "EXCEPT"] {
                    cases.push(format!(
                        "SELECT {first} AS x FROM nums {operator} SELECT {second} FROM nums"
                    ));
                }
            }
        }
    }
    cases
}

/// A column united with an integer constant, a function's answer or a third
/// branch.
fn unions() -> Vec<String> {
    let mut cases = Vec::new();
    for column in ["u8", "u32", "u64", "i64"] {
        for constant in ["0", "-1", "300", "1 = 1", "LENGTH('abc')", "1.5", "NULL"] {
            cases.push(format!(
                "SELECT {column} AS x FROM nums UNION ALL SELECT {constant}"
            ));
            cases.push(format!(
                "SELECT {constant} AS x UNION ALL SELECT {column} FROM nums"
            ));
            cases.push(format!(
                "SELECT x FROM (SELECT {column} AS x FROM nums UNION SELECT {constant}) d"
            ));
        }
    }
    for sql in [
        "SELECT LENGTH(i64) AS x FROM nums UNION ALL SELECT 0",
        // A truth value beside a TINYINT is a TINYINT, not the other way.
        "SELECT b AS x FROM nums UNION ALL SELECT i8 FROM nums",
        "SELECT i8 AS x FROM nums UNION ALL SELECT b FROM nums",
        "SELECT 1 = 1 AS x UNION ALL SELECT i8 FROM nums",
        "SELECT b AS x FROM nums INTERSECT SELECT i8 FROM nums",
        "SELECT i8 AS x FROM nums EXCEPT SELECT b FROM nums",
        // MySQL types a chain of set operations from all its branches.
        "SELECT y AS x FROM nums UNION SELECT i8 FROM nums UNION ALL SELECT i64 FROM nums",
        "SELECT y AS x FROM nums UNION SELECT u8 FROM nums UNION ALL SELECT i8 FROM nums",
        "SELECT y AS x FROM nums EXCEPT SELECT i8 FROM nums UNION ALL SELECT i32 FROM nums",
        "(SELECT y AS x FROM nums UNION SELECT i8 FROM nums) UNION ALL SELECT i64 FROM nums",
        "SELECT BIT_COUNT(u8) AS x FROM nums UNION ALL SELECT -1",
        "SELECT CAST(5 AS UNSIGNED) AS x UNION ALL SELECT -1",
        "SELECT u8 AS x FROM nums UNION ALL SELECT i8 FROM nums UNION ALL SELECT y FROM nums",
        "SELECT y AS x FROM nums UNION ALL SELECT u8 FROM nums UNION ALL SELECT i64 FROM nums",
        "SELECT u8 AS x FROM nums UNION ALL SELECT u64 FROM nums UNION ALL SELECT i8 FROM nums",
        "SELECT (SELECT u8 FROM nums WHERE id = 1 UNION ALL SELECT i8 FROM nums WHERE id = 99) + 0",
        "SELECT id FROM nums WHERE i64 IN (SELECT u8 FROM nums UNION ALL SELECT i8 FROM nums)",
        "SELECT n.id FROM (SELECT i8 AS x FROM nums UNION SELECT u8 FROM nums) d \
         JOIN nums n ON n.i32 = d.x",
    ] {
        cases.push(sql.to_owned());
    }
    cases
}

/// COUNT, which `MySQL` types BIGINT: a difference may be negative, and a
/// set operation with a signed branch stays an integer.
fn counts() -> Vec<String> {
    let mut cases = Vec::new();
    for count in [
        "COUNT(*)",
        "COUNT(i32)",
        "COUNT(DISTINCT b)",
        "COUNT(*) - 10",
        "COUNT(*) * -1",
        "-COUNT(*)",
        "COUNT(*) DIV 2",
        "COUNT(*) % 3",
        "COUNT(*) + MAX(i32)",
        "ABS(COUNT(*))",
        "ROUND(COUNT(*))",
        "IF(COUNT(*) > 1, COUNT(*), 0)",
        "CASE WHEN COUNT(*) > 1 THEN COUNT(*) ELSE -1 END",
        "IFNULL(COUNT(*), 0)",
        "GREATEST(COUNT(*), -1)",
        "NULLIF(COUNT(*), 0)",
        "COUNT(*) | 1",
        "CAST(COUNT(*) AS UNSIGNED)",
    ] {
        cases.push(format!("SELECT {count} FROM nums"));
        cases.push(format!("SELECT {count} FROM nums WHERE id < 0"));
        cases.push(format!("SELECT b, {count} FROM nums GROUP BY b"));
        cases.push(format!(
            "SELECT b, {count} FROM nums GROUP BY b WITH ROLLUP"
        ));
        cases.push(format!(
            "SELECT x, x + 0 FROM (SELECT {count} AS x FROM nums GROUP BY b) d"
        ));
    }
    for sql in [
        "SELECT id, COUNT(*) OVER (PARTITION BY b) - 3 FROM nums",
        "SELECT n.id, (SELECT COUNT(*) FROM nums m WHERE m.b = n.b) - 5 FROM nums n",
        "SELECT a.b, COUNT(*) FROM nums a JOIN nums b ON a.b = b.b GROUP BY a.b",
        "SELECT a.b, COUNT(b.i8) - 20 FROM nums a LEFT JOIN nums b ON a.b = b.b GROUP BY a.b",
        "SELECT COUNT(*) AS x FROM nums UNION ALL SELECT 0",
        "SELECT COUNT(*) AS x FROM nums UNION ALL SELECT i64 FROM nums",
        "SELECT COUNT(*) AS x FROM nums UNION ALL SELECT u64 FROM nums",
        "SELECT b, COUNT(*) AS n FROM nums GROUP BY b HAVING n - 3 < 0",
        "SELECT SUM(n), MAX(n), AVG(n) FROM (SELECT COUNT(*) AS n FROM nums GROUP BY b) d",
        "SELECT x, COUNT(*) FROM (SELECT i8 AS x FROM nums UNION ALL SELECT u64 FROM nums) d \
         GROUP BY x",
    ] {
        cases.push(sql.to_owned());
    }
    cases
}

pub fn cases() -> Vec<String> {
    mixed_signs()
        .into_iter()
        .chain(unions())
        .chain(counts())
        .collect()
}
