//! `RAND()` beside a join is one draw for each joined row, as in `MySQL`.
//! A plan that filters, folds or indexes one side first draws once for a row
//! of that side and lets it stand for every row it joins to, which shows in
//! the counts: they move in blocks, or a pair has to win two draws.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

/// Past every row count from which a side is folded before it joins.
const VISITS: i64 = 60_000;
const TAGS: i64 = 100;
/// Tags in fifty groups, where a count is looked at for each group.
const MANY_TAGS: i64 = 1_000;
/// Each `g` is held by twenty tags.
const SHARED: i64 = 20;

struct Fixture {
    _directory: tempfile::TempDir,
    stores: Vec<TableStore>,
    catalog: CatalogSnapshot,
}

fn fixture(tags: i64) -> Fixture {
    let directory = tempfile::tempdir().expect("directory");
    let mut stores = Vec::new();
    let mut tables = Vec::new();
    for (table, name, second, rows, of) in [
        (1, "tags", "g", tags, tags / SHARED),
        (2, "visits", "k", VISITS, VISITS / 2),
    ] {
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::Int64, false),
                Column::new(2, second, DataType::Int64, false),
            ],
        )
        .expect("schema");
        let mut store = TableStore::open(
            directory.path().join(name),
            schema.clone(),
            StoreOptions::default(),
        )
        .expect("store");
        store
            .bulk_ingest_snapshot(
                (1..=rows)
                    .map(|id| {
                        StoredRow::new(
                            PrimaryKey::new(vec![KeyPart::Int64(id)]).expect("key"),
                            vec![Value::Int64(id), Value::Int64(id % of)],
                            id.cast_unsigned(),
                            false,
                        )
                    })
                    .collect(),
            )
            .expect("ingest");
        stores.push(store);
        tables.push(
            TableEntry::new(
                TableId::new(table),
                name,
                schema,
                TableStatistics::with_row_count(rows.cast_unsigned()),
            )
            .expect("entry")
            .with_key_columns([1])
            .expect("key"),
        );
    }
    let catalog = CatalogSnapshot::new([
        DatabaseEntry::new(DatabaseId::new(1), "app", tables).expect("database")
    ])
    .expect("catalog");
    Fixture {
        _directory: directory,
        stores,
        catalog,
    }
}

impl Fixture {
    /// The last column of every row, an integer.
    fn counts(&self, sql: &str) -> Vec<i64> {
        let snapshots = self
            .stores
            .iter()
            .map(TableStore::snapshot)
            .collect::<Vec<_>>();
        let provider = SnapshotScanProvider::new(
            (1..)
                .zip(&snapshots)
                .map(|(table, snapshot)| (DatabaseId::new(1), TableId::new(table), snapshot)),
        )
        .expect("provider");
        let bound = Binder::new(&self.catalog, Some("app"))
            .bind(&parse_statement(sql).expect("parse"))
            .unwrap_or_else(|error| panic!("bind {sql}: {error}"));
        let plan = PhysicalPlanner::plan(
            Optimizer::optimize(LogicalPlanner::plan(bound)),
            Collation::default(),
        )
        .expect("plan");
        let mut execution =
            Execution::start(plan, &provider, 1 << 30, Collation::default()).expect("start");
        let mut counts = Vec::new();
        while let Some(batch) = execution.next_batch().expect("batch") {
            let last = batch.columns().last().expect("a column");
            for row in batch.selection().selected_rows() {
                match last.value_owned(row) {
                    Some(Value::Int64(count)) => counts.push(count),
                    other => panic!("{sql}: {other:?}"),
                }
            }
        }
        counts
    }
}

#[test]
fn a_fold_below_a_join_leaves_draws_to_the_joined_rows() {
    let fixture = fixture(MANY_TAGS);
    // A tag meets two visits: one draw for the pair keeps both or neither.
    let counts = fixture.counts(
        "SELECT t.id, COUNT(v.id) FROM visits v JOIN tags t ON v.k = t.id \
         WHERE RAND() < 0.5 GROUP BY t.id",
    );
    assert!(counts.contains(&1), "{counts:?}");
    // A visit meets twenty tags: one draw for it keeps all or none, and every
    // count is a multiple of twenty. With one for each of its forty pairs a
    // count is that one time in eight, and all fifty are one time in 10^45.
    for sql in [
        "SELECT t.g, COUNT(v.id) FROM visits v JOIN tags t ON v.k = t.g \
         WHERE v.id * 0 + RAND() < 0.5 GROUP BY t.g",
        "SELECT t.g, COUNT(IF(v.id * 0 + RAND() < 0.5, 1, NULL)) \
         FROM visits v JOIN tags t ON v.k = t.g GROUP BY t.g",
        "SELECT t.g, COUNT(DISTINCT t.id), COUNT(v.id) FROM tags t \
         LEFT JOIN visits v ON v.k = t.g AND RAND() < 0.5 GROUP BY t.g",
        "SELECT t.g, COUNT(DISTINCT t.id), COUNT(v.id) FROM tags t \
         LEFT JOIN visits v ON v.k = t.g AND v.id * 0 + RAND() < 0.5 GROUP BY t.g",
    ] {
        let counts = fixture.counts(sql);
        assert!(
            counts.iter().any(|count| count % SHARED != 0),
            "{sql}: {counts:?}"
        );
    }
}

#[test]
fn a_draw_is_no_key_of_a_range_join() {
    let fixture = fixture(TAGS);
    // About half of the 10,000 pairs pass one draw, a third of them two.
    for condition in [
        "a.id * 1e0 < b.id * 0e0 + RAND() * 100",
        "a.id * 1e0 BETWEEN b.id * 0e0 + RAND() * 100 AND 200e0 + b.id",
    ] {
        let pairs = fixture.counts(&format!(
            "SELECT COUNT(*) FROM tags a JOIN tags b ON {condition}"
        ))[0];
        assert!((4_400..=5_600).contains(&pairs), "{condition}: {pairs}");
    }
}

#[test]
fn a_draw_tested_against_a_subquery_is_drawn_for_the_joined_row() {
    let fixture = fixture(TAGS);
    let counts = fixture.counts(
        "SELECT a.id, COUNT(*) FROM tags a JOIN tags b ON a.g = b.g \
         WHERE a.g * 0 + FLOOR(RAND() * 2) IN \
               (SELECT c.g FROM tags c WHERE c.g = 1 AND c.id <> a.id) GROUP BY a.id",
    );
    assert!(
        counts.iter().any(|count| (1..SHARED).contains(count)),
        "{counts:?}"
    );
    // One draw keeps about half of the rows; a draw for each of the hundred
    // rows of the subquery keeps none.
    let kept = fixture.counts(
        "SELECT COUNT(*) FROM tags a WHERE a.g * 0 + FLOOR(RAND() * 2) NOT IN \
           (SELECT c.g * 0 FROM tags c WHERE c.id <> a.id)",
    )[0];
    assert!((20..=80).contains(&kept), "{kept}");
}
