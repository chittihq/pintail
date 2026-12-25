//! Queries read through names, many steps deep. What a statement holds for
//! them grows with the number of steps and not with its power of two.
//!
//! Each one runs in a process of its own, whose peak memory is its own.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const CASE: &str = "PINTAIL_TEST_NESTED_QUERY";

/// What a process may have held at its peak, in megabytes. The eight rows
/// take none of it.
const PEAK: u64 = 300;

fn run(sql: &str) -> String {
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "zone", DataType::Int64, false),
        ],
    )
    .expect("schema");
    let directory = tempfile::tempdir().expect("directory");
    let mut store =
        TableStore::open(directory.path(), schema.clone(), StoreOptions::default()).expect("store");
    let rows = (0..8_u64).map(|id| {
        StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
            vec![Value::UInt64(id), Value::Int64(3)],
            id + 1,
            false,
        )
    });
    store.ingest(rows.collect()).expect("rows");
    let snapshot = store.snapshot();
    let (database, table) = (DatabaseId::new(1), TableId::new(1));
    let entry =
        TableEntry::new(table, "parts", schema, TableStatistics::with_row_count(8)).expect("entry");
    let catalog =
        CatalogSnapshot::new([DatabaseEntry::new(database, "app", [entry]).expect("database")])
            .expect("catalog");
    let provider = SnapshotScanProvider::new([(database, table, &snapshot)]).expect("provider");
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&parse_statement(sql).expect("parses"))
        .expect("binds");
    let plan = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plans");
    let mut execution =
        Execution::start(plan, &provider, 256 << 20, Collation::default()).expect("starts");
    let mut answer = Vec::new();
    while let Some(batch) = execution.next_batch().expect("runs") {
        for row in batch.selection().selected_rows() {
            let columns = batch.columns().iter();
            answer.push(
                columns
                    .map(|column| format!("{:?}", column.value(row).expect("value")))
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
    }
    answer.join(" ")
}

fn steps(count: usize, step: impl Fn(usize) -> String) -> String {
    (1..=count).map(step).collect()
}

fn statement(case: &str) -> String {
    let chain = |rest: String, last: usize| {
        format!(
            "WITH c0 AS (SELECT id, zone FROM parts){rest} SELECT COUNT(*), SUM(id) FROM c{last}"
        )
    };
    match case {
        "names" => chain(
            steps(61, |id| {
                format!(", c{id} AS (SELECT id, zone FROM c{})", id - 1)
            }),
            61,
        ),
        "filters" => chain(
            steps(61, |id| {
                format!(
                    ", c{id} AS (SELECT id, zone + 1 AS zone FROM c{} WHERE zone > {})",
                    id - 1,
                    id % 3
                )
            }),
            61,
        ),
        "groups" => chain(
            steps(61, |id| {
                format!(
                    ", c{id} AS (SELECT id, SUM(zone) AS zone FROM c{} GROUP BY id)",
                    id - 1
                )
            }),
            61,
        ),
        "unions" => chain(
            steps(61, |id| {
                format!(
                    ", c{id} AS (SELECT id, zone FROM c{} UNION SELECT id, zone FROM parts)",
                    id - 1
                )
            }),
            61,
        ),
        "joined" => chain(
            steps(58, |id| {
                format!(
                    ", c{id} AS (SELECT c.id, p.zone FROM parts p JOIN c{} c ON c.id = p.id)",
                    id - 1
                )
            }),
            58,
        ),
        "derived" => format!(
            "SELECT COUNT(*), SUM(id) FROM {}parts{}",
            "(SELECT id, zone FROM ".repeat(20),
            steps(20, |id| format!(") t{id}"))
        ),
        other => panic!("no case {other}"),
    }
}

/// Not a test of its own: what the others run in another process.
#[test]
#[ignore = "run by the test beside it"]
fn one_nested_query() {
    let Ok(case) = std::env::var(CASE) else {
        return;
    };
    let answer = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || run(&statement(&case)))
        .expect("thread")
        .join()
        .expect("no panic");
    // Where the system says it.
    let peak = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        })
        .unwrap_or(0)
        / 1024;
    println!("answer: {answer}; {peak} MB");
}

#[test]
fn a_chain_of_queries_takes_memory_in_proportion_to_its_length() {
    for case in ["names", "filters", "groups", "unions", "joined", "derived"] {
        let output = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args([
                "--exact",
                "nested_queries::one_nested_query",
                "--ignored",
                "--nocapture",
            ])
            .env(CASE, case)
            .output()
            .expect("process");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "{case}: {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let answer = text
            .lines()
            .find_map(|line| line.split_once("answer: "))
            .and_then(|(_, answer)| answer.split_once("; "))
            .unwrap_or_else(|| panic!("{case} gave no answer: {text}"));
        println!("{case}: {answer:?}");
        // Eight rows, and the sum of their ids.
        assert_eq!(answer.0, "Int64(8),Utf8(\"28\")", "{case}");
        let peak = answer
            .1
            .trim_end_matches(" MB")
            .parse::<u64>()
            .expect("a number");
        assert!(peak < PEAK, "{case} held {peak} MB");
    }
}

/// A chain whose steps read the one before twice is small when it is bound,
/// however long, and binding what reads it stays so. It is not planned here:
/// a plan has a copy for every reader.
#[test]
fn binding_enters_a_shared_query_once() {
    let columns = vec![
        Column::new(1, "id", DataType::UInt64, false),
        Column::new(2, "zone", DataType::Int64, false),
    ];
    let schema = TableSchema::new(1, columns).expect("schema");
    let statistics = TableStatistics::with_row_count(8);
    let entry = TableEntry::new(TableId::new(1), "parts", schema, statistics).expect("entry");
    let database = DatabaseEntry::new(DatabaseId::new(1), "app", [entry]).expect("database");
    let catalog = CatalogSnapshot::new([database]).expect("catalog");
    let doubled = (1..=40)
        .map(|id| {
            let before = id - 1;
            format!(
                ", c{id} AS (SELECT x.id, y.zone FROM c{before} x JOIN c{before} y ON x.id = y.id)"
            )
        })
        .collect::<Vec<_>>()
        .concat();
    for read in [
        "SELECT COUNT(*) FROM parts p, LATERAL (SELECT id FROM c40) d",
        "SELECT (SELECT (SELECT SUM(o.id) FROM c40 LIMIT 1) FROM parts p LIMIT 1) FROM parts o",
        "SELECT EXISTS (SELECT SUM(p.id), (SELECT 1) FROM c40) FROM parts p",
    ] {
        let sql = format!("WITH c0 AS (SELECT id, zone FROM parts){doubled} {read}");
        let started = std::time::Instant::now();
        let bound =
            Binder::new(&catalog, Some("app")).bind(&parse_statement(&sql).expect("parses"));
        assert!(bound.is_ok(), "{read}: {bound:?}");
        assert!(
            started.elapsed().as_secs() < 5,
            "{:?}: {read}",
            started.elapsed()
        );
    }
}
