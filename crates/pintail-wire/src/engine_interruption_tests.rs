//! What an interrupted statement reports about itself.
//!
//! Each test runs a statement that cannot finish inside its deadline and
//! reads the diagnostics the engine left on the thread: the parts the
//! engine knows (the execution's profile, the tables it read) must be
//! there and plausible, and a statement that finishes must leave nothing.

use super::*;
use pintail_write::LocalDatabase;

/// A local database holding `a` with ids `1..=rows`, written through the
/// local writer so its rows sit in the memtable.
fn engine(rows: u64) -> (tempfile::TempDir, ReplicaEngine) {
    let directory = tempfile::tempdir().unwrap();
    let metadata_path = directory.path().join("meta.db");
    let meta = MetaStore::open(&metadata_path).unwrap();
    meta.create_local_database("db", "scratch", "2026-12-21T00:00:00Z")
        .unwrap();
    drop(meta);
    std::fs::create_dir_all(directory.path().join("databases/db/tables")).unwrap();
    let writer = LocalDatabase::new(directory.path(), &metadata_path, "db");
    writer.recover().unwrap();
    let values = (1..=rows)
        .map(|id| format!("({id}, {}, 'label-{}')", id % 7, id % 3))
        .collect::<Vec<_>>()
        .join(",");
    for sql in [
        "CREATE TABLE a (id BIGINT UNSIGNED NOT NULL, n BIGINT NOT NULL, \
         label VARCHAR(16) NOT NULL, PRIMARY KEY (id))"
            .to_owned(),
        format!("INSERT INTO a VALUES {values}"),
    ] {
        writer
            .execute(&pintail_sql::parse_statement(&sql).unwrap())
            .unwrap();
    }
    let engine = ReplicaEngine::new(directory.path(), &metadata_path)
        .with_own_replica_cache()
        .with_plan_cache(0, 0);
    (directory, engine)
}

/// Runs `sql` with a deadline `limit` from now and takes the diagnostics
/// it left, completed as the wire server completes them.
fn interrupted(
    engine: &ReplicaEngine,
    sql: &str,
    limit: Duration,
) -> (
    Result<QueryOutput, QueryError>,
    crate::interruption::InterruptDiagnostics,
) {
    let _collecting = crate::interruption::collect();
    let received = Instant::now();
    let answer = engine.execute_with_deadline("db", sql, 1000, received.checked_add(limit));
    let diagnostics = crate::interruption::take(&crate::interruption::Statement {
        sql,
        cancelled: None,
        received,
        limit_ms: Some(u64::try_from(limit.as_millis()).unwrap()),
        deadline: received.checked_add(limit),
        concurrent_statements: 1,
    });
    (answer, diagnostics)
}

/// A hash join whose output is far larger than its inputs, stopped while
/// it is being pulled: the whole plan was built, so its fingerprint is the
/// full plan's, and the profile says where the rows went.
#[test]
fn a_statement_stopped_while_running_reports_its_plan_rows_and_tables() {
    let (_directory, engine) = engine(4000);
    // Loads the replica, so the deadline covers the statement alone.
    engine.execute("db", "SELECT COUNT(*) FROM a", 10).unwrap();
    let sql = "SELECT x.id, y.id, x.label FROM a x JOIN a y ON x.n = y.n ORDER BY x.label, y.id";
    // Long enough that a loaded machine has the plan built and its scans
    // read, and far short of the join's 2.3 million sorted rows.
    let limit = Duration::from_millis(300);
    let (answer, diagnostics) = interrupted(&engine, sql, limit);
    assert!(
        matches!(answer, Err(QueryError::Interrupted)),
        "{:?}",
        answer.map(|output| output.rows.len())
    );
    assert!(diagnostics.plan_complete, "{diagnostics}");
    assert!(diagnostics.plan_fingerprint.is_some(), "{diagnostics}");
    assert!(diagnostics.elapsed_us >= 300_000, "{diagnostics}");
    // Both sides of the join scanned the table at least once.
    assert!(diagnostics.rows_scanned >= 4000, "{diagnostics}");
    let executed = diagnostics.operators;
    assert!(
        executed.scan_us + executed.join_us + executed.sort_us > 0,
        "{diagnostics}"
    );
    assert!(!diagnostics.largest.is_empty(), "{diagnostics}");
    assert!(diagnostics.peak_reserved_bytes > 0, "{diagnostics}");
    // Built once, inside the time the statement ran.
    assert!(
        diagnostics.construction_us <= diagnostics.elapsed_us,
        "{diagnostics}"
    );
    // One table read, with its rows waiting in the memtable.
    assert_eq!(diagnostics.tables.len(), 1, "{diagnostics}");
    let table = diagnostics.tables[0];
    assert_eq!(table.table, crate::interruption::table_hash("a"));
    assert!(table.rows >= 4000, "{diagnostics}");
    assert!(diagnostics.replica_age_ms.is_some(), "{diagnostics}");
    // No text: the line is hashes and counts.
    let line = diagnostics.to_string();
    assert!(!line.contains("label"), "{line}");
    assert!(!line.contains("SELECT"), "{line}");

    // The same statement with another literal is the same statement, and
    // its plan the same plan; a statement of another shape is not.
    let literal = |value: u32| sql.replace("x.n = y.n", &format!("x.n = y.n AND x.id > {value}"));
    let (_, first) = interrupted(&engine, &literal(0), limit);
    let (_, again) = interrupted(&engine, &literal(7), limit);
    assert_eq!(again.statement_fingerprint, first.statement_fingerprint);
    assert_eq!(again.plan_fingerprint, first.plan_fingerprint);
    let other = literal(0);
    let (_, different) = interrupted(&engine, &other, limit);
    assert_ne!(
        different.statement_fingerprint,
        diagnostics.statement_fingerprint
    );
}

/// A join that does its work while it is built - a non-equality nested
/// loop - is stopped before the execution exists: what was built so far
/// is still reported, and marked as a partial plan.
#[test]
fn a_statement_stopped_while_being_built_reports_what_was_built() {
    let (_directory, engine) = engine(3000);
    engine.execute("db", "SELECT COUNT(*) FROM a", 10).unwrap();
    let sql = "SELECT COUNT(*) FROM a x JOIN a y ON x.n < y.n JOIN a z ON z.n = x.n";
    let (answer, diagnostics) = interrupted(&engine, sql, Duration::from_millis(30));
    assert!(matches!(answer, Err(QueryError::Interrupted)));
    assert!(!diagnostics.plan_complete, "{diagnostics}");
    assert!(diagnostics.plan_fingerprint.is_some(), "{diagnostics}");
    assert!(diagnostics.rows_scanned > 0, "{diagnostics}");
    assert!(!diagnostics.tables.is_empty(), "{diagnostics}");
}

/// A statement that finishes inside its deadline leaves nothing behind.
#[test]
fn a_statement_that_finishes_leaves_no_diagnostics() {
    let (_directory, engine) = engine(100);
    let _collecting = crate::interruption::collect();
    engine
        .execute_with_deadline(
            "db",
            "SELECT COUNT(*) FROM a",
            10,
            Instant::now().checked_add(Duration::from_secs(60)),
        )
        .unwrap();
    let left = crate::interruption::take(&crate::interruption::Statement {
        sql: "SELECT COUNT(*) FROM a",
        cancelled: None,
        received: Instant::now(),
        limit_ms: None,
        deadline: None,
        concurrent_statements: 1,
    });
    assert!(left.plan_fingerprint.is_none());
    assert!(left.tables.is_empty());
}

/// A limit the statement sets itself is the one reported, whether the
/// session has none or a looser one, and its phases are kept.
#[test]
fn a_hinted_limit_is_the_one_reported() {
    let (_directory, engine) = engine(4000);
    engine.execute("db", "SELECT COUNT(*) FROM a", 10).unwrap();
    let sql = "SELECT /*+ MAX_EXECUTION_TIME(30) */ x.id, y.id FROM a x JOIN a y ON x.n = y.n \
               ORDER BY x.label, y.id";
    for session in [None, Some(60_000)] {
        let _collecting = crate::interruption::collect();
        let received = Instant::now();
        let deadline = session.map(|limit| received + Duration::from_millis(limit));
        let answer = engine.execute_with_deadline("db", sql, 1000, deadline);
        assert!(matches!(answer, Err(QueryError::Interrupted)));
        let diagnostics = crate::interruption::take(&crate::interruption::Statement {
            sql,
            // Past its limit it is a timeout, whatever else stopped it.
            cancelled: Some(crate::interruption::InterruptCause::Cancelled),
            received,
            limit_ms: session,
            deadline,
            concurrent_statements: 1,
        });
        assert_eq!(diagnostics.limit_ms, Some(30), "{diagnostics}");
        assert_eq!(
            diagnostics.cause,
            crate::interruption::InterruptCause::Timeout,
            "{diagnostics}"
        );
        let phases = diagnostics
            .phases_us
            .iter()
            .map(|(phase, _)| *phase)
            .collect::<Vec<_>>();
        assert_eq!(phases.first(), Some(&"hinted"), "{diagnostics}");
        assert_eq!(phases.last(), Some(&"interrupted"), "{diagnostics}");
        let fields = pintail_log::Context::fields(&diagnostics);
        let last = fields.iter().find(|(name, _)| *name == "last_phase");
        assert!(
            matches!(last, Some((_, pintail_log::Value::Word(word))) if *word != "interrupted"),
            "{last:?}"
        );
    }
}

/// Stopped on request before its limit, a statement did not time out.
#[test]
fn a_cancelled_statement_is_not_a_timeout() {
    let _collecting = crate::interruption::collect();
    let received = Instant::now();
    let diagnostics = crate::interruption::take(&crate::interruption::Statement {
        sql: "SELECT 1",
        cancelled: Some(crate::interruption::InterruptCause::Cancelled),
        received,
        limit_ms: Some(60_000),
        deadline: Some(received + Duration::from_secs(60)),
        concurrent_statements: 1,
    });
    assert_eq!(
        diagnostics.cause,
        crate::interruption::InterruptCause::Cancelled
    );
}

/// The HTTP API and the server's own checks run statements on threads that
/// go on to others, and take no diagnostics: a hinted statement, finished
/// or stopped, leaves nothing there for the next ones to add to.
#[test]
fn a_statement_nobody_collects_for_leaves_nothing_on_the_thread() {
    let (_directory, engine) = engine(4000);
    engine.execute("db", "SELECT COUNT(*) FROM a", 10).unwrap();
    engine
        .execute(
            "db",
            "SELECT /*+ MAX_EXECUTION_TIME(60000) */ COUNT(*) FROM a",
            10,
        )
        .unwrap();
    assert!(crate::interruption::holds_nothing());
    let stopped = engine.execute(
        "db",
        "SELECT /*+ MAX_EXECUTION_TIME(30) */ x.id, y.id FROM a x JOIN a y ON x.n = y.n \
         ORDER BY x.label, y.id",
        1000,
    );
    assert!(matches!(stopped, Err(QueryError::Interrupted)));
    assert!(crate::interruption::holds_nothing());
    for id in 1..=20 {
        engine
            .execute("db", &format!("SELECT n FROM a WHERE id = {id}"), 10)
            .unwrap();
        assert!(crate::interruption::holds_nothing(), "statement {id}");
    }
}

/// Whoever collects cleans up however the statement ended.
#[test]
fn a_statement_that_panics_leaves_nothing_on_the_thread() {
    let panicked = std::panic::catch_unwind(|| {
        let _collecting = crate::interruption::collect();
        let now = Instant::now();
        crate::interruption::note_hinted_limit(now, 1, now);
        assert!(!crate::interruption::holds_nothing());
        panic!("the statement");
    });
    assert!(panicked.is_err());
    assert!(crate::interruption::holds_nothing());
}
