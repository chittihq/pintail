//! The corpus holds Pintail to `MySQL` 8.4, and runs against 8.0 too. The
//! statements here are those 8.0 answers otherwise, each measured on 8.0.46
//! and 8.4.13. On 8.0 they still run: Pintail has to give 8.4's answer,
//! which is written down here and checked against 8.4 itself, and 8.0 has
//! to differ from it, or the statement does not belong here. Every other
//! statement is compared with the server on both.

use super::{MysqlContainer, OracleCase, OracleValue, oracle_rows_equal};

pub struct Changed {
    sql: &'static str,
    pub reason: &'static str,
    answer: fn() -> Vec<Vec<OracleValue>>,
}

const CHANGED: &[Changed] = &[
    Changed {
        sql: "SELECT id FROM users WHERE id IN (VALUES ROW(1), ROW(3), ROW(NULL)) ORDER BY id",
        // 8.0's plan reads the constructor's rows without comparing them:
        // `id IN (VALUES ROW(1), ROW(3))` is true for every row there, with
        // or without the NULL, where the same rows behind a derived table,
        // a UNION or a list answer as 8.4 does.
        reason: "8.0 does not compare IN's operand with the rows of a VALUES of several rows",
        answer: || {
            ["1", "3"]
                .map(|id| vec![OracleValue::Exact(id.to_owned())])
                .to_vec()
        },
    },
    Changed {
        sql: "SELECT SUM(IF(id = 1, total, placed_at)), \
              SUM(DISTINCT IF(id = 1, total, placed_at)), \
              AVG(DISTINCT IF(id = 1, total, placed_at)) FROM orders",
        // 8.0 types them DOUBLE(19,2) and DOUBLE(23,6), 8.4 a plain DOUBLE.
        reason: "8.0 rounds a SUM or AVG over a DECIMAL and a DATETIME to the DECIMAL's digits",
        answer: || {
            vec![
                ["242944992191425.5", "4059.5", "1353.1666666666667"]
                    .map(|number| OracleValue::Float(number.to_owned()))
                    .to_vec(),
            ]
        },
    },
];

/// Whether `version`, as `VERSION()` spells it, is before 8.4.
fn before_84(version: &str) -> Result<bool, String> {
    let mut parts = version.trim().split('.').map(str::parse::<u32>);
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => Ok((major, minor) < (8, 4)),
        _ => Err(format!("cannot read the version {version:?}")),
    }
}

/// Whether the server is one the statements of [`CHANGED`] are not held to.
pub fn older(mysql: &MysqlContainer) -> Result<bool, String> {
    before_84(&mysql.query_batch("SELECT VERSION();")?)
}

/// The status of a case whose answer is 8.4's, and not that of the server it
/// ran beside.
pub const HELD: &str = "HELD_TO_8_4";

pub fn changed(case: &OracleCase) -> Option<&'static Changed> {
    CHANGED.iter().find(|changed| changed.sql == case.sql)
}

impl Changed {
    /// What `case` is compared with: 8.4's answer, once `served` has shown
    /// that the server gives it, or on an `older` one that it does not.
    pub fn expected(
        &self,
        case: &OracleCase,
        served: &[Vec<OracleValue>],
        older: bool,
    ) -> Result<Vec<Vec<OracleValue>>, String> {
        let answer = (self.answer)();
        match (oracle_rows_equal(served, &answer, case.ordered), older) {
            (true, false) | (false, true) => Ok(answer),
            (true, true) => Err(format!(
                "{}\nis marked as changed since 8.0, which answers it as 8.4 does",
                case.sql
            )),
            (false, false) => Err(format!(
                "{}\nis written down as {answer:?}, and MySQL answers {served:?}",
                case.sql
            )),
        }
    }
}

/// Every statement of [`CHANGED`] is one of `cases`.
pub fn check_all_named(cases: &[OracleCase]) -> Result<(), String> {
    match CHANGED
        .iter()
        .find(|changed| !cases.iter().any(|case| case.sql == changed.sql))
    {
        Some(changed) => Err(format!("not a case of the corpus: {}", changed.sql)),
        None => Ok(()),
    }
}

#[test]
fn a_changed_statement_is_held_to_what_was_written_down() {
    assert_eq!(before_84("8.0.46\n"), Ok(true));
    assert_eq!(before_84("8.4.13"), Ok(false));
    assert_eq!(before_84("9.1.0"), Ok(false));
    assert!(before_84("").is_err());
    let changed = &CHANGED[0];
    let case = OracleCase {
        sql_mode: "",
        family: "",
        sql: changed.sql.to_owned(),
        ordered: true,
    };
    let (new, old) = ((changed.answer)(), Vec::new());
    assert!(changed.expected(&case, &new, false).is_ok());
    assert!(changed.expected(&case, &old, true).is_ok());
    assert!(changed.expected(&case, &old, false).is_err());
    assert!(changed.expected(&case, &new, true).is_err());
}
