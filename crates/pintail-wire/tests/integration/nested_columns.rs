//! A chain of queries in which every step names a column of the one before
//! more than once. Describing and planning it takes time in proportion to
//! its length: whoever follows each mention into the query below takes twice
//! as long with every step, and sixty-one never end.

use crate::common;

use common::{DATABASE, Replica, row};
use pintail_types::Value;
use pintail_wire::ReplicaEngine;
use std::time::Duration;

/// Far more than any of them takes, and far less than a doubling one would.
const PATIENCE: Duration = Duration::from_secs(60);

const STEPS: usize = 61;

/// The one text column `sql` selects, or the engine's error.
fn texts(engine: &ReplicaEngine, sql: &str) -> Result<Vec<String>, String> {
    let output = engine
        .execute(DATABASE, sql, 100)
        .map_err(|error| error.to_string())?;
    let text = |row: &Vec<Value>| match &row[0] {
        Value::Utf8(text) => text.clone(),
        other => panic!("not text: {other:?}"),
    };
    Ok(output.rows.iter().map(text).collect())
}

#[test]
fn naming_a_column_twice_in_every_step_does_not_double_the_work() {
    let replica = Replica::seed();
    let mut table = replica.writer("a");
    table
        .ingest(vec![row(1, "one", 1, false), row(2, "two", 1, false)])
        .expect("rows");
    let engine = std::sync::Arc::new(replica.engine());
    for step in [
        "SELECT DISTINCT id, IF(body = 'x', body, body) AS body FROM {}",
        "SELECT id, COALESCE(body, body) AS body FROM {} LIMIT 100",
        "SELECT id, CASE WHEN body > 'z' THEN body ELSE body END AS body FROM {} ORDER BY body, id LIMIT 50",
        "SELECT id, CONCAT(LEFT(body, 3), RIGHT(body, 0)) AS body FROM {}",
        "SELECT id, IF(MAX(body) = 'x', MIN(body), MAX(body)) AS body FROM {} GROUP BY id",
        "SELECT id, IF(id > 5, body, body) AS body FROM {} UNION SELECT id, body FROM a",
        "SELECT id + id - id AS id, body FROM {} WHERE id > 0 AND id < 9",
        "SELECT id, IF(MAX(body) OVER (PARTITION BY id) = 'x', body, body) AS body FROM {}",
    ] {
        let steps = (0..STEPS)
            .map(|index| {
                let read = step.replace("{}", &format!("c{index}"));
                format!("c{} AS ({read})", index + 1)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "WITH c0 AS (SELECT id, body FROM a), {steps} SELECT body FROM c{STEPS} ORDER BY body"
        );
        let (done, answer) = std::sync::mpsc::channel();
        let engine = std::sync::Arc::clone(&engine);
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || done.send(texts(&engine, &sql)))
            .expect("thread");
        let answer = answer
            .recv_timeout(PATIENCE)
            .unwrap_or_else(|_| panic!("no answer in {PATIENCE:?}: {step}"));
        assert_eq!(
            answer,
            Ok(vec!["one".to_owned(), "two".to_owned()]),
            "{step}"
        );
    }
}
