//! An inner or semi join whose build side finishes empty never reads its
//! probe side.
//!
//! Every output row of such a join pairs a probe row with a build row, so
//! with no build row there is nothing to answer, however large the probe
//! side is. A join whose filtered dimension matched nothing still scanned
//! the whole fact table beneath it, row by row, to find no partner for any
//! of them. A left join keeps its probe rows either way and reads them.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{
    Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider, take_exec_counters,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const DIMENSION_ROWS: u64 = 2_000;
const FACT_ROWS: u64 = 60_000;

fn dimension_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "label", DataType::Utf8, false),
        ],
    )
    .expect("schema")
}

fn fact_schema() -> TableSchema {
    TableSchema::new(
        2,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "ref_id", DataType::UInt64, false),
            Column::new(3, "note", DataType::Utf8, false),
        ],
    )
    .expect("schema")
}

fn row(values: Vec<Value>, id: u64) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
        values,
        id + 1,
        false,
    )
}

struct Fixture {
    _directory: tempfile::TempDir,
    dimension: TableStore,
    fact: TableStore,
    catalog: CatalogSnapshot,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("directory");
        let mut dimension = TableStore::open(
            directory.path().join("dimension"),
            dimension_schema(),
            StoreOptions::default(),
        )
        .expect("dimension");
        dimension
            .bulk_ingest_snapshot(
                (0..DIMENSION_ROWS)
                    .map(|id| {
                        row(
                            vec![Value::UInt64(id), Value::Utf8(format!("label-{id:06}"))],
                            id,
                        )
                    })
                    .collect(),
            )
            .expect("dimension rows");
        let mut fact = TableStore::open(
            directory.path().join("fact"),
            fact_schema(),
            StoreOptions::default(),
        )
        .expect("fact");
        fact.bulk_ingest_snapshot(
            (0..FACT_ROWS)
                .map(|id| {
                    row(
                        vec![
                            Value::UInt64(id),
                            Value::UInt64(id % DIMENSION_ROWS),
                            Value::Utf8(format!("note-{id:06}")),
                        ],
                        id,
                    )
                })
                .collect(),
        )
        .expect("fact rows");
        let entries = [
            TableEntry::new(
                TableId::new(1),
                "dimension",
                dimension_schema(),
                TableStatistics::with_row_count(DIMENSION_ROWS),
            )
            .expect("entry")
            .with_key_columns([1])
            .expect("key"),
            TableEntry::new(
                TableId::new(2),
                "fact",
                fact_schema(),
                TableStatistics::with_row_count(FACT_ROWS),
            )
            .expect("entry")
            .with_key_columns([1])
            .expect("key"),
        ];
        Self {
            _directory: directory,
            dimension,
            fact,
            catalog: CatalogSnapshot::new([
                DatabaseEntry::new(DatabaseId::new(1), "app", entries).expect("database")
            ])
            .expect("catalog"),
        }
    }

    /// The rows `sql` answers and how many joins skipped their probe side.
    fn run(&self, sql: &str) -> (usize, u64) {
        let dimension = self.dimension.snapshot();
        let fact = self.fact.snapshot();
        let provider = SnapshotScanProvider::new([
            (DatabaseId::new(1), TableId::new(1), &dimension),
            (DatabaseId::new(1), TableId::new(2), &fact),
        ])
        .expect("provider");
        let bound = Binder::new(&self.catalog, Some("app"))
            .bind(&parse_statement(sql).expect("parse"))
            .expect("bind");
        let physical = PhysicalPlanner::plan(
            Optimizer::optimize(LogicalPlanner::plan(bound)),
            Collation::default(),
        )
        .expect("plan");
        let _ = take_exec_counters();
        let mut execution =
            Execution::start(physical, &provider, 1 << 30, Collation::default()).expect("start");
        let mut rows = 0;
        while let Some(batch) = execution.next_batch().expect("batch") {
            rows += batch.selection().selected_rows().count();
        }
        (rows, take_exec_counters().probes_skipped_empty_build)
    }
}

#[test]
fn an_empty_build_side_leaves_the_probe_side_unread() {
    let fixture = Fixture::new();
    // The comma join hashes the smaller dimension, whose filter keeps
    // nothing, and probes it with the fact table.
    let (rows, skipped) = fixture
        .run("SELECT f.note FROM fact f, dimension d WHERE d.id = f.ref_id AND d.label > 'zzz'");
    assert_eq!(rows, 0);
    assert_eq!(skipped, 1, "the fact table was never read");

    // A build side that holds rows is probed as before.
    let (rows, skipped) = fixture.run(
        "SELECT f.note FROM fact f, dimension d WHERE d.id = f.ref_id AND d.label > 'label-001998'",
    );
    assert_eq!(
        u64::try_from(rows).expect("rows"),
        FACT_ROWS / DIMENSION_ROWS
    );
    assert_eq!(skipped, 0);
}

#[test]
fn a_left_join_over_an_empty_build_side_keeps_every_probe_row() {
    let fixture = Fixture::new();
    let (rows, skipped) = fixture.run(
        "SELECT f.note, d.label FROM fact f \
         LEFT JOIN (SELECT id, label FROM dimension WHERE label > 'zzz') d ON d.id = f.ref_id",
    );
    assert_eq!(u64::try_from(rows).expect("rows"), FACT_ROWS);
    assert_eq!(skipped, 0);
}
