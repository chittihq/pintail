//! `EXPLAIN` and `EXPLAIN ANALYZE` of a statement that is refused are
//! refused for the statement's own reason.

use crate::common;

use common::{DATABASE, Replica};

#[test]
fn explaining_a_refused_statement_gives_its_own_error() {
    let engine = Replica::seed();
    let engine = engine.engine();
    let refusal = |sql: &str| {
        let error = engine.execute(DATABASE, sql, 10).expect_err(sql);
        format!("{error:?}")
    };
    for sql in [
        "SELECT id FROM nowhere".to_owned(),
        "SELECT nothing FROM a".to_owned(),
        "SELECT id FROM a WHERE SUM(id) > 1".to_owned(),
    ] {
        let own = refusal(&sql);
        assert_eq!(refusal(&format!("EXPLAIN {sql}")), own);
        assert_eq!(refusal(&format!("EXPLAIN ANALYZE {sql}")), own);
    }
    // A form that is not read is still refused as one.
    assert!(refusal("EXPLAIN FORMAT=JSON SELECT id FROM a").contains("EXPLAIN"));
    for form in ["EXPLAIN", "EXPLAIN ANALYZE"] {
        assert!(
            engine
                .execute(DATABASE, &format!("{form} SELECT id FROM a"), 10)
                .is_ok(),
            "{form}"
        );
    }
}

/// `MySQL` joins 61 tables and no more, however they are written.
#[test]
fn a_join_of_more_than_61_tables_is_error_1116() {
    let replica = Replica::seed();
    let engine = replica.engine();
    let joined = |count: usize, join: &str| {
        let tables = (1..count)
            .map(|id| format!(" {join} a t{id} ON t{id}.id = t{}.id", id - 1))
            .collect::<Vec<_>>()
            .concat();
        engine.execute(DATABASE, &format!("SELECT COUNT(*) FROM a t0{tables}"), 10)
    };
    for join in ["JOIN", "LEFT JOIN"] {
        assert!(joined(61, join).is_ok(), "{join}");
        let refused = joined(62, join).expect_err("62 tables");
        assert!(
            matches!(
                refused,
                pintail_wire::QueryError::Rejected {
                    rejection: pintail_wire::SqlRejection::TooManyTables,
                    ..
                }
            ),
            "{refused:?}"
        );
    }
}
