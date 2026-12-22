//! In-process timing of a JSON constant compared with a BIGINT primary key
//! and a plain BIGINT column, beside the same comparisons written with an
//! integer: the JSON constant is stored into the column's type once, so it
//! should cost what the integer does. Ignored: a measurement, not a gate.
//! Run with `PINTAIL_DISABLE_SETTLED_MEMO=1` (a repeat is otherwise a
//! replay of the first run's memo) and
//! `cargo test --release -p pintail-exec --test integration json_constant_key_bench:: -- --ignored --nocapture`.
//! `PINTAIL_BENCH_ROWS` overrides the table size (one million by default).
use std::time::{Duration, Instant};

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::Int64, false),
            Column::new(2, "amount", DataType::Int64, false),
        ],
    )
    .expect("schema")
}

fn row(id: i64) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::Int64(id)]).expect("key"),
        vec![Value::Int64(id), Value::Int64(id % 1000)],
        u64::try_from(id).expect("positive id"),
        false,
    )
}

fn answer_of(sql: &str, catalog: &CatalogSnapshot, provider: &SnapshotScanProvider<'_>) -> String {
    let statement = parse_statement(sql).expect("parse query");
    let bound = Binder::new(catalog, Some("app"))
        .bind(&statement)
        .expect("bind query");
    let physical = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("physical plan");
    let mut execution =
        Execution::start(physical, provider, 256 * 1024 * 1024, Collation::default())
            .expect("start execution");
    let mut answer = String::new();
    while let Some(batch) = execution.next_batch().expect("pull batch") {
        for row in batch.selection().selected_rows() {
            answer = format!("{:?}", batch.column(0).and_then(|column| column.value(row)));
        }
    }
    answer
}

#[test]
#[ignore = "a measurement, not a gate"]
fn json_constant_beside_a_bigint_key() {
    let rows: i64 = std::env::var("PINTAIL_BENCH_ROWS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1_000_000);
    let directory = tempfile::tempdir().expect("temporary table");
    let mut table =
        TableStore::open(directory.path(), schema(), StoreOptions::default()).expect("open table");
    table
        .bulk_ingest_snapshot((1..=rows).map(row).collect())
        .expect("bulk snapshot");
    let snapshot = table.snapshot();
    let (database_id, table_id) = (DatabaseId::new(15), TableId::new(17));
    let entry = TableEntry::new(
        table_id,
        "events",
        schema(),
        TableStatistics::with_row_count(u64::try_from(rows).expect("rows")),
    )
    .expect("table entry");
    let database = DatabaseEntry::new(database_id, "app", [entry]).expect("database entry");
    let catalog = CatalogSnapshot::new([database]).expect("catalog");
    let provider =
        SnapshotScanProvider::new([(database_id, table_id, &snapshot)]).expect("provider");
    let middle = rows / 2;
    for sql in [
        format!("SELECT SUM(amount) FROM events WHERE id = {middle}"),
        format!("SELECT SUM(amount) FROM events WHERE id = CAST('{middle}' AS JSON)"),
        format!("SELECT SUM(amount) FROM events WHERE id IN (CAST('{middle}' AS JSON))"),
        "SELECT SUM(amount) FROM events WHERE amount < 10".to_owned(),
        "SELECT SUM(amount) FROM events WHERE amount < CAST('10' AS JSON)".to_owned(),
    ] {
        let mut times: Vec<Duration> = Vec::new();
        let mut answer = String::new();
        for _ in 0..7 {
            let started = Instant::now();
            answer = answer_of(&sql, &catalog, &provider);
            times.push(started.elapsed());
        }
        times.sort();
        println!(
            "{sql}: median {:?}, min {:?}, answer {answer}",
            times[times.len() / 2],
            times[0]
        );
    }
}
