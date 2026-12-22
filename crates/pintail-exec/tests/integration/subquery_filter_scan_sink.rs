//! A comparison with an uncorrelated scalar subquery is applied by the
//! scan once the subquery has run, as the same comparison with a literal
//! is. The optimizer cannot push `col = (SELECT ...)` into the scan - the
//! value is unknown until execution runs the subquery - so it stayed a
//! filter over every row of the table: a point lookup by a value another
//! table holds read the whole table. Answers are those of the literal
//! form; a dependent subquery stays where it was.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{
    Execution, LogicalPlanner, Optimizer, PhysicalPlanner, PhysicalScanStats, SnapshotScanProvider,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

struct Fixture {
    _directory: tempfile::TempDir,
    items: TableStore,
    picks: TableStore,
    catalog: CatalogSnapshot,
}

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "grp", DataType::Int64, true),
        ],
    )
    .expect("schema")
}

fn row(id: u64, grp: i64) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
        vec![Value::UInt64(id), Value::Int64(grp)],
        id + 1,
        false,
    )
}

impl Fixture {
    /// `items`: eight segments of a thousand rows, `grp` is `id / 100`.
    /// `picks`: two rows naming a group each.
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("directory");
        let mut items = TableStore::open(
            directory.path().join("items"),
            schema(),
            StoreOptions::default(),
        )
        .expect("items");
        for segment in 0..8_u64 {
            items
                .bulk_ingest_snapshot(
                    (segment * 1_000..(segment + 1) * 1_000)
                        .map(|id| row(id, i64::try_from(id / 100).expect("group")))
                        .collect(),
                )
                .expect("ingest");
        }
        let mut picks = TableStore::open(
            directory.path().join("picks"),
            schema(),
            StoreOptions::default(),
        )
        .expect("picks");
        picks
            .bulk_ingest_snapshot(vec![row(1, 71), row(2, 3_456)])
            .expect("ingest");
        let entry = |id, name: &str, rows| {
            TableEntry::new(
                TableId::new(id),
                name,
                schema(),
                TableStatistics::with_row_count(rows),
            )
            .expect("entry")
            .with_key_columns([1])
            .expect("key")
        };
        let database = DatabaseEntry::new(
            DatabaseId::new(1),
            "app",
            [entry(1, "items", 8_000), entry(2, "picks", 2)],
        )
        .expect("database");
        Self {
            _directory: directory,
            items,
            picks,
            catalog: CatalogSnapshot::new([database]).expect("catalog"),
        }
    }

    fn run(&self, sql: &str) -> (Vec<String>, PhysicalScanStats) {
        let items = self.items.snapshot();
        let picks = self.picks.snapshot();
        let provider = SnapshotScanProvider::new([
            (DatabaseId::new(1), TableId::new(1), &items),
            (DatabaseId::new(1), TableId::new(2), &picks),
        ])
        .expect("provider");
        let statement = parse_statement(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        let bound = Binder::new(&self.catalog, Some("app"))
            .bind(&statement)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        let physical = PhysicalPlanner::plan(
            Optimizer::optimize(LogicalPlanner::plan(bound)),
            Collation::default(),
        )
        .expect("plan");
        let mut execution =
            Execution::start(physical, &provider, 256 * 1024 * 1024, Collation::default())
                .expect("execution");
        let mut rows = Vec::new();
        while let Some(batch) = execution
            .next_batch()
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
        {
            for row in batch.selection().selected_rows() {
                let values: Vec<_> = batch
                    .columns()
                    .iter()
                    .map(|column| column.value(row).expect("value"))
                    .collect();
                rows.push(format!("{values:?}"));
            }
        }
        rows.sort();
        let stats = provider
            .scan_stats(DatabaseId::new(1), TableId::new(1))
            .unwrap_or_default();
        (rows, stats)
    }
}

#[test]
fn an_equality_with_a_scalar_subquery_skips_segments_as_a_literal_does() {
    let fixture = Fixture::new();
    let (literal, literal_stats) = fixture.run("SELECT id FROM items WHERE grp = 71");
    let (subquery, stats) =
        fixture.run("SELECT id FROM items WHERE grp = (SELECT grp FROM picks WHERE id = 1)");
    assert_eq!(subquery, literal);
    assert_eq!(subquery.len(), 100);
    assert!(
        literal_stats.segments_pruned >= 7,
        "the literal reads one segment: {literal_stats:?}"
    );
    assert_eq!(
        stats.segments_pruned, literal_stats.segments_pruned,
        "the subquery's value skips what the literal skips: {stats:?}"
    );
}

#[test]
fn answers_match_the_literal_form_whatever_the_subquery_gives() {
    let fixture = Fixture::new();
    for (subquery, literal) in [
        (
            "SELECT id FROM items WHERE grp = (SELECT grp FROM picks WHERE id = 1) \
             OR id = (SELECT grp FROM picks WHERE id = 2)",
            "SELECT id FROM items WHERE grp = 71 OR id = 3456",
        ),
        (
            "SELECT id FROM items WHERE grp = (SELECT grp FROM picks WHERE id = 99)",
            "SELECT id FROM items WHERE grp = NULL",
        ),
        (
            "SELECT id FROM items WHERE grp = (SELECT grp FROM picks WHERE id = 1) AND id % 2 = 0",
            "SELECT id FROM items WHERE grp = 71 AND id % 2 = 0",
        ),
        (
            // Group 0 holds ids 1 and 2, which `picks` also holds, so the
            // dependent EXISTS left in the filter has rows to keep.
            "SELECT id FROM items i WHERE grp = (SELECT grp - 71 FROM picks WHERE id = 1) \
             AND EXISTS (SELECT 1 FROM picks p WHERE p.id = i.id)",
            "SELECT id FROM items WHERE grp = 0 AND id IN (1, 2)",
        ),
    ] {
        assert_eq!(
            fixture.run(subquery).0,
            fixture.run(literal).0,
            "{subquery}"
        );
    }
    assert_eq!(
        fixture
            .run("SELECT id FROM items WHERE grp = 0 AND id IN (1, 2)")
            .0
            .len(),
        2,
        "the EXISTS case compares rows, not two empty answers"
    );
}
