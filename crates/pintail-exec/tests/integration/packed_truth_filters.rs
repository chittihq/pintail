//! A filter above a join over an `OR` of `AND`s of text equalities is
//! answered as packed three-valued masks, and keeps the column's collation,
//! NULL and `NOT` exactly.
//!
//! Each shipment joins its origin and its destination port; the filter
//! names a pair of ports in either direction, as a route report does. The
//! port names number more than a batch's few distinct texts, carry case and
//! trailing-space variants a case- and pad-insensitive collation folds
//! together, and some are NULL. Every answer is checked against the same
//! predicate decided in the test from the rows, and the counters say the
//! packed path answered and that the second side of a connective was
//! skipped for rows its first side had decided.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const GENERAL_CI: &str = "utf8mb4_general_ci";
const SHIPMENTS: u64 = 6_000;
const PORTS: u64 = 48;

/// A port's name: forty-odd distinct texts, several spelled two ways the
/// collation folds together, one long enough to live outside its view, and
/// a NULL.
fn port_name(id: u64) -> Option<String> {
    match id {
        0 => Some("North".to_owned()),
        1 => Some("NORTH ".to_owned()),
        2 => Some("south".to_owned()),
        3 => Some("SOUTH  ".to_owned()),
        4 => None,
        5 => Some("a harbour with a long name".to_owned()),
        6 => Some("A HARBOUR WITH A LONG NAME ".to_owned()),
        _ => Some(format!("port {id}")),
    }
}

/// The name as the collation compares it: case folded, trailing spaces
/// dropped.
fn folded(id: u64) -> Option<String> {
    port_name(id).map(|name| name.trim_end_matches(' ').to_lowercase())
}

fn ports_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "name", DataType::Utf8, true)
                .with_collation(Some(GENERAL_CI.to_owned())),
        ],
    )
    .expect("schema")
}

fn shipments_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "origin", DataType::UInt64, false),
            Column::new(3, "destination", DataType::UInt64, false),
        ],
    )
    .expect("schema")
}

const fn origin(id: u64) -> u64 {
    id % PORTS
}

const fn destination(id: u64) -> u64 {
    (id / PORTS + id * 7) % PORTS
}

fn key(id: u64) -> PrimaryKey {
    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key")
}

fn store(
    schema: TableSchema,
    rows: impl Iterator<Item = Vec<Value>>,
) -> (tempfile::TempDir, TableStore) {
    let directory = tempfile::tempdir().expect("table directory");
    let mut table =
        TableStore::open(directory.path(), schema, StoreOptions::default()).expect("open table");
    table
        .bulk_ingest_snapshot(
            rows.map(|values| {
                let Value::UInt64(id) = values[0] else {
                    panic!("an id first")
                };
                StoredRow::new(key(id), values, 1, false)
            })
            .collect(),
        )
        .expect("ingest");
    (directory, table)
}

fn run(sql: &str) -> Vec<u64> {
    let (_ports_dir, ports) = store(
        ports_schema(),
        (0..PORTS).map(|id| {
            vec![
                Value::UInt64(id),
                port_name(id).map_or(Value::Null, Value::Utf8),
            ]
        }),
    );
    let (_shipments_dir, shipments) = store(
        shipments_schema(),
        (0..SHIPMENTS).map(|id| {
            vec![
                Value::UInt64(id),
                Value::UInt64(origin(id)),
                Value::UInt64(destination(id)),
            ]
        }),
    );
    let ports_snapshot = ports.snapshot();
    let shipments_snapshot = shipments.snapshot();
    let database_id = DatabaseId::new(1);
    let (ports_id, shipments_id) = (TableId::new(1), TableId::new(2));
    let database = DatabaseEntry::new(
        database_id,
        "app",
        [
            TableEntry::new(
                ports_id,
                "ports",
                ports_schema(),
                TableStatistics::with_row_count(PORTS),
            )
            .expect("ports entry")
            .with_key_columns([1])
            .expect("ports key"),
            TableEntry::new(
                shipments_id,
                "shipments",
                shipments_schema(),
                TableStatistics::with_row_count(SHIPMENTS),
            )
            .expect("shipments entry")
            .with_key_columns([1])
            .expect("shipments key"),
        ],
    )
    .expect("database entry");
    let catalog = CatalogSnapshot::new([database]).expect("catalog");
    let provider = SnapshotScanProvider::new([
        (database_id, ports_id, &ports_snapshot),
        (database_id, shipments_id, &shipments_snapshot),
    ])
    .expect("provider");
    let statement = parse_statement(sql).expect("parse");
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&statement)
        .expect("bind");
    let physical = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plan");
    let mut execution =
        Execution::start(physical, &provider, 256 * 1024 * 1024, Collation::default())
            .expect("start");
    let mut ids = Vec::new();
    while let Some(batch) = execution.next_batch().expect("batch") {
        for row in batch.selection().selected_rows() {
            match batch.column(0).and_then(|column| column.value(row)) {
                Some(Value::UInt64(id)) => ids.push(*id),
                other => panic!("unexpected id {other:?}"),
            }
        }
    }
    ids.sort_unstable();
    ids
}

/// The shipments whose ports' folded names satisfy `keep`, which answers
/// in three values: `None` is NULL.
fn expected(keep: impl Fn(Option<&str>, Option<&str>) -> Option<bool>) -> Vec<u64> {
    (0..SHIPMENTS)
        .filter(|id| {
            keep(
                folded(origin(*id)).as_deref(),
                folded(destination(*id)).as_deref(),
            ) == Some(true)
        })
        .collect()
}

fn equal(name: Option<&str>, constant: &str) -> Option<bool> {
    name.map(|name| name == constant)
}

fn and(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

fn or(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

fn route(origin: Option<&str>, destination: Option<&str>, a: &str, b: &str) -> Option<bool> {
    or(
        and(equal(origin, a), equal(destination, b)),
        and(equal(origin, b), equal(destination, a)),
    )
}

const JOINED: &str = "SELECT s.id FROM shipments s \
     JOIN ports o ON o.id = s.origin JOIN ports d ON d.id = s.destination WHERE ";

/// Runs `predicate` above the join and returns its ids and what the
/// counters say the filter did.
fn filtered(predicate: &str) -> (Vec<u64>, pintail_exec::ExecCounters) {
    let _ = pintail_exec::take_exec_counters();
    let ids = run(&format!("{JOINED}{predicate}"));
    (ids, pintail_exec::take_exec_counters())
}

#[test]
fn an_or_of_text_pairs_folds_case_and_padding_and_skips_decided_rows() {
    let (ids, counters) = filtered(
        "(o.name = 'north' AND d.name = 'SOUTH') OR (o.name = 'South ' AND d.name = 'NORTH')",
    );
    assert_eq!(
        ids,
        expected(|origin, destination| route(origin, destination, "north", "south"))
    );
    assert!(!ids.is_empty(), "the fixture holds the route");
    assert!(counters.filter_truth_batches > 0, "{counters:?}");
    assert!(counters.filter_truth_rows_skipped > 0, "{counters:?}");
}

#[test]
fn a_long_text_folds_like_a_short_one() {
    let (ids, counters) = filtered(
        "(o.name = 'A Harbour With A Long Name' AND d.name = 'north') \
         OR (o.name = 'north' AND d.name = 'a harbour with a long name   ')",
    );
    assert_eq!(
        ids,
        expected(|origin, destination| route(
            origin,
            destination,
            "a harbour with a long name",
            "north"
        ))
    );
    assert!(!ids.is_empty(), "the fixture holds the route");
    assert!(counters.filter_truth_batches > 0, "{counters:?}");
}

#[test]
fn not_of_a_route_drops_the_rows_whose_answer_is_null() {
    let (ids, counters) = filtered(
        "NOT ((o.name = 'north' AND d.name = 'south') OR (o.name = 'south' AND d.name = 'north'))",
    );
    assert_eq!(
        ids,
        expected(
            |origin, destination| route(origin, destination, "north", "south")
                .map(|answer| !answer)
        )
    );
    assert!(counters.filter_truth_batches > 0, "{counters:?}");
}

#[test]
fn null_beside_true_and_false_keeps_three_valued_logic() {
    // A NULL origin: NULL OR TRUE is TRUE, NULL AND FALSE is FALSE (so its
    // NOT is TRUE), and NULL AND TRUE stays NULL.
    let (ids, _) = filtered("o.name = 'north' OR d.name = 'north'");
    assert_eq!(
        ids,
        expected(|origin, destination| or(equal(origin, "north"), equal(destination, "north")))
    );
    let (ids, counters) = filtered("NOT (o.name = 'north' AND d.name = 'port 9')");
    assert_eq!(
        ids,
        expected(
            |origin, destination| and(equal(origin, "north"), equal(destination, "port 9"))
                .map(|answer| !answer)
        )
    );
    assert!(
        ids.iter().any(|id| port_name(origin(*id)).is_none()),
        "a NULL origin beside a FALSE destination passes NOT"
    );
    assert!(counters.filter_truth_batches > 0, "{counters:?}");
    let (ids, _) = filtered("NOT (o.name <> 'north' OR d.name = 'north')");
    assert_eq!(
        ids,
        expected(|origin, destination| or(
            equal(origin, "north").map(|answer| !answer),
            equal(destination, "north")
        )
        .map(|answer| !answer))
    );
}

#[test]
fn an_ordering_comparison_of_text_keeps_the_collation() {
    let (ids, counters) = filtered("o.name < 'PORT 2' OR d.name >= 'port 40 '");
    let before = |name: &str, constant: &str| name < constant;
    assert_eq!(
        ids,
        expected(|origin, destination| or(
            origin.map(|name| before(name, "port 2")),
            destination.map(|name| !before(name, "port 40"))
        ))
    );
    assert!(counters.filter_truth_batches > 0, "{counters:?}");
}
