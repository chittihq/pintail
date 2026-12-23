//! The side index over text columns must answer exactly what a full scan
//! answers under the comparison's collation: a case- and accent-insensitive
//! lookup returns every row equal to its literal under that collation, a
//! PAD SPACE collation ignores trailing spaces, a binary one does neither,
//! and NULLs never match. Checked with the index on and off, against a row
//! model judged by the engine's own comparator, from a fresh snapshot, with
//! changes in the memtable, after flushes wrote postings sections, after
//! compaction, and after a schema change.
//!
//! The measurement is `#[ignore]`d and runs with the memo off:
//! `PINTAIL_DISABLE_SETTLED_MEMO=1 cargo test --profile recovery -p pintail-exec
//! --test integration side_index_text:: -- --ignored --nocapture`.

use std::collections::BTreeMap;

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{
    Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider,
    compare_collated_text,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableSnapshot, TableStore, override_side_index};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const DATABASE_ID: DatabaseId = DatabaseId::new(1);
const TABLE_ID: TableId = TableId::new(1);
const ROWS: u64 = 120_000;
const NAMES: u64 = 997;

fn schema(version: u32, evolved: bool) -> TableSchema {
    let mut columns = vec![
        Column::new(1, "id", DataType::UInt64, false),
        Column::new(2, "label", DataType::Utf8, true)
            .with_collation(Some("utf8mb4_general_ci".into())),
        Column::new(3, "code", DataType::Utf8, true),
        Column::new(4, "tag", DataType::Utf8, true).with_collation(Some("utf8mb4_bin".into())),
    ];
    if evolved {
        columns.push(Column::new(6, "extra", DataType::Int64, true));
    } else {
        columns.push(Column::new(5, "amount", DataType::Int64, false));
    }
    TableSchema::new(version, columns).expect("schema")
}

/// One base name in several spellings that some collations fold together:
/// case, an accent, trailing spaces.
fn spelling(id: u64, salt: u64) -> Option<String> {
    if (id + salt).is_multiple_of(29) {
        return None;
    }
    let base = format!("name{}", (id * 31 + salt) % NAMES);
    Some(match (id + salt) % 6 {
        0 => base,
        1 => base.to_uppercase(),
        2 => format!("{base}  "),
        3 => base.replacen('a', "\u{e1}", 1),
        4 => format!("N{}", &base[1..]),
        _ => base.replacen('e', "\u{c9}", 1),
    })
}

/// Which of an item's text columns a probe reads.
type Pick = fn(&Item) -> Option<&String>;

#[derive(Clone, Debug)]
struct Item {
    label: Option<String>,
    code: Option<String>,
    tag: Option<String>,
}

fn initial(id: u64) -> Item {
    Item {
        label: spelling(id, 0),
        code: spelling(id, 1),
        tag: spelling(id, 2),
    }
}

fn text(value: Option<&String>) -> Value {
    value.map_or(Value::Null, |text| Value::Utf8(text.clone()))
}

fn row(id: u64, item: &Item, version: u64, deleted: bool, evolved: bool) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
        vec![
            Value::UInt64(id),
            text(item.label.as_ref()),
            text(item.code.as_ref()),
            text(item.tag.as_ref()),
            if evolved {
                Value::Null
            } else {
                Value::Int64(i64::try_from(id % 13).expect("small"))
            },
        ],
        version,
        deleted,
    )
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: TableStore,
    catalog: CatalogSnapshot,
    model: BTreeMap<u64, Item>,
    version: u64,
    evolved: bool,
}

impl Fixture {
    fn new() -> Self {
        Self::holding((1..=ROWS).map(|id| (id, initial(id))).collect())
    }

    fn holding(model: BTreeMap<u64, Item>) -> Self {
        let options = StoreOptions {
            background_compaction: false,
            ..StoreOptions::default()
        };
        let dir = tempfile::tempdir().expect("dir");
        let mut store = TableStore::open(dir.path(), schema(1, false), options).expect("open");
        store
            .bulk_ingest_snapshot(
                model
                    .iter()
                    .map(|(id, item)| row(*id, item, 1, false, false))
                    .collect(),
            )
            .expect("ingest");
        Self {
            _dir: dir,
            store,
            catalog: catalog(schema(1, false)),
            model,
            version: 2,
            evolved: false,
        }
    }

    fn evolve(&mut self) {
        self.store.evolve_schema(schema(2, true)).expect("evolve");
        self.catalog = catalog(schema(2, true));
        self.evolved = true;
    }

    /// Moves rows into and out of the probed names (in other spellings),
    /// to NULL, deletes some, and appends new ones.
    fn change(&mut self, round: u64) {
        let mut changes = Vec::new();
        let ids = self.model.keys().copied().collect::<Vec<_>>();
        for id in ids {
            if id % 97 != round % 97 && id % 89 != 3 {
                continue;
            }
            self.version += 1;
            if id % 5 == 0 {
                let old = self.model.remove(&id).expect("row");
                changes.push(row(id, &old, self.version, true, self.evolved));
                continue;
            }
            let item = Item {
                label: (id % 7 != 0)
                    .then(|| ["NAME17", "n\u{c1}me17 ", "name18"][(id % 3) as usize].to_owned()),
                code: Some(["NAME5", "name5  ", "n\u{e1}me5"][(id % 3) as usize].to_owned()),
                tag: (id % 2 == 0).then(|| "name17".to_owned()),
            };
            changes.push(row(id, &item, self.version, false, self.evolved));
            self.model.insert(id, item);
        }
        for id in ROWS + round * 1_000..ROWS + round * 1_000 + 300 {
            self.version += 1;
            let item = initial(id + round);
            changes.push(row(id, &item, self.version, false, self.evolved));
            self.model.insert(id, item);
        }
        for batch in changes.chunks(2_000) {
            self.store.ingest_cdc(batch.to_vec()).expect("change batch");
        }
    }

    fn run(&self, sql: &str, index: bool) -> Vec<Vec<Value>> {
        self.run_counted(sql, index).0
    }

    /// The rows, and how many slices of segments the scan read through the
    /// side index.
    fn run_counted(&self, sql: &str, index: bool) -> (Vec<Vec<Value>>, usize) {
        answer(&self.catalog, &self.store.snapshot(), sql, index)
    }

    fn expect(&self, pick: Pick, literals: &[&str], collation: Collation) -> Vec<u64> {
        self.model
            .iter()
            .filter(|(_, item)| {
                pick(item).is_some_and(|value| {
                    literals.iter().any(|literal| {
                        compare_collated_text(value, literal, collation)
                            == std::cmp::Ordering::Equal
                    })
                })
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn check(&self, stage: &str) {
        let ids = |rows: Vec<Vec<Value>>| {
            rows.iter()
                .map(|row| match &row[0] {
                    Value::UInt64(id) => *id,
                    other => panic!("not an id: {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        let cases: [(&str, Pick, &[&str], Collation); 5] = [
            (
                "SELECT id, code FROM items WHERE label = 'NAME17' ORDER BY id",
                |item| item.label.as_ref(),
                &["NAME17"],
                Collation::Utf8mb4GeneralCi,
            ),
            (
                "SELECT id, tag FROM items WHERE label IN ('n\u{e1}me300', 'name18  ', 'nope') ORDER BY id",
                |item| item.label.as_ref(),
                &["n\u{e1}me300", "name18  ", "nope"],
                Collation::Utf8mb4GeneralCi,
            ),
            (
                "SELECT id, label FROM items WHERE code = 'N\u{c1}ME5' ORDER BY id",
                |item| item.code.as_ref(),
                &["N\u{c1}ME5"],
                Collation::Utf8mb40900AiCi,
            ),
            (
                "SELECT id, label FROM items WHERE code IN ('name5', 'name6  ') ORDER BY id",
                |item| item.code.as_ref(),
                &["name5", "name6  "],
                Collation::Utf8mb40900AiCi,
            ),
            (
                "SELECT id, code FROM items WHERE tag = 'name17' ORDER BY id",
                |item| item.tag.as_ref(),
                &["name17"],
                Collation::Utf8mb4Bin,
            ),
        ];
        for (sql, pick, literals, collation) in cases {
            let expected = self.expect(pick, literals, collation);
            assert!(
                !expected.is_empty() || literals.len() > 1,
                "{stage}: {sql} matches nothing"
            );
            for index in [false, true] {
                assert_eq!(
                    ids(self.run(sql, index)),
                    expected,
                    "{stage}, index {index}: {sql}"
                );
            }
        }
        self.check_or(stage);
        // An explicit COLLATE decides the comparison, whatever the column's.
        let sql =
            "SELECT id, code FROM items WHERE label = 'name17' COLLATE utf8mb4_bin ORDER BY id";
        let expected = self.expect(
            |item| item.label.as_ref(),
            &["name17"],
            Collation::Utf8mb4Bin,
        );
        for index in [false, true] {
            assert_eq!(
                ids(self.run(sql, index)),
                expected,
                "{stage}, index {index}: {sql}"
            );
        }
    }
}

impl Fixture {
    /// An OR of tests on several columns answers what the tests answer
    /// together, each under its own column's collation, and is read by the
    /// rows the columns' indexes name instead of by the whole table.
    #[allow(clippy::too_many_lines)] // one entry per form of the OR
    fn check_or(&self, stage: &str) {
        type Wanted = fn(&Item) -> bool;
        fn is(value: Option<&String>, literal: &str, collation: Collation) -> bool {
            value.is_some_and(|value| {
                compare_collated_text(value, literal, collation) == std::cmp::Ordering::Equal
            })
        }
        const GENERAL: Collation = Collation::Utf8mb4GeneralCi;
        const AI: Collation = Collation::Utf8mb40900AiCi;
        const BIN: Collation = Collation::Utf8mb4Bin;
        // The statement, the rows it wants, and whether the indexes answer it.
        let cases: [(&str, Wanted, bool); 9] = [
            // A literal under a collation of its own is not looked up.
            (
                "SELECT id, tag FROM items WHERE label = 'name17' COLLATE utf8mb4_bin \
                 OR label = 'NAME18' ORDER BY id",
                |item| {
                    is(item.label.as_ref(), "name17", BIN)
                        || is(item.label.as_ref(), "NAME18", GENERAL)
                },
                false,
            ),
            (
                "SELECT id, tag FROM items WHERE label = 'NAME17' OR code = 'n\u{e1}me5' ORDER BY id",
                |item| {
                    is(item.label.as_ref(), "NAME17", GENERAL)
                        || is(item.code.as_ref(), "n\u{e1}me5", AI)
                },
                true,
            ),
            (
                "SELECT id FROM items WHERE label = 'name300' OR 'name17' = tag ORDER BY id",
                |item| {
                    is(item.label.as_ref(), "name300", GENERAL)
                        || is(item.tag.as_ref(), "name17", BIN)
                },
                true,
            ),
            (
                "SELECT id, label, code FROM items WHERE label IN ('name18', NULL) OR code = 'name5' \
                 OR tag = 'name9' OR code = 'NAME40' ORDER BY id",
                |item| {
                    is(item.label.as_ref(), "name18", GENERAL)
                        || is(item.code.as_ref(), "name5", AI)
                        || is(item.code.as_ref(), "NAME40", AI)
                        || is(item.tag.as_ref(), "name9", BIN)
                },
                true,
            ),
            (
                "SELECT id, tag FROM items WHERE (label = 'name17' OR code = 'name5') \
                 AND (tag = 'name17' OR tag IS NULL) ORDER BY id",
                |item| {
                    (is(item.label.as_ref(), "name17", GENERAL)
                        || is(item.code.as_ref(), "name5", AI))
                        && (item.tag.is_none() || is(item.tag.as_ref(), "name17", BIN))
                },
                true,
            ),
            // An equality beside the OR names the rows by itself.
            (
                "SELECT id, code FROM items WHERE tag = 'name17' \
                 AND (label = 'NAME15' OR code = 'name5') ORDER BY id",
                |item| {
                    is(item.tag.as_ref(), "name17", BIN)
                        && (is(item.label.as_ref(), "NAME15", GENERAL)
                            || is(item.code.as_ref(), "name5", AI))
                },
                true,
            ),
            // One branch no index answers: every row has to be looked at.
            (
                "SELECT id, code FROM items WHERE label = 'name17' OR tag IS NULL ORDER BY id",
                |item| is(item.label.as_ref(), "name17", GENERAL) || item.tag.is_none(),
                false,
            ),
            // The branches resolve only once their subqueries have run.
            (
                "SELECT id, tag FROM items \
                 WHERE label = (SELECT CONCAT('NAME', '17') FROM items WHERE id = 11) \
                 OR code = (SELECT CONCAT('NAME', '5') FROM items WHERE id = 11) ORDER BY id",
                |item| {
                    is(item.label.as_ref(), "NAME17", GENERAL)
                        || is(item.code.as_ref(), "NAME5", AI)
                },
                true,
            ),
            // A subquery with no row is NULL, which equals nothing.
            (
                "SELECT id, tag FROM items \
                 WHERE label = (SELECT label FROM items WHERE id = 999999999) \
                 OR code = 'NAME5' ORDER BY id",
                |item| is(item.code.as_ref(), "NAME5", AI),
                true,
            ),
        ];
        for (sql, wanted, indexed) in cases {
            let expected = self
                .model
                .iter()
                .filter(|(_, item)| wanted(item))
                .map(|(id, _)| *id)
                .collect::<Vec<_>>();
            assert!(!expected.is_empty(), "{stage}: {sql} matches nothing");
            // The model is the oracle; the read without the index is
            // checked against it once.
            let settings: &[bool] = if stage == "snapshot" {
                &[false, true]
            } else {
                &[true]
            };
            for &index in settings {
                let (rows, slices) = self.run_counted(sql, index);
                let found = rows
                    .iter()
                    .map(|row| match &row[0] {
                        Value::UInt64(id) => *id,
                        other => panic!("not an id: {other:?}"),
                    })
                    .collect::<Vec<_>>();
                assert_eq!(found, expected, "{stage}, index {index}: {sql}");
                assert_eq!(
                    slices > 0,
                    index && indexed,
                    "{stage}, index {index}: {slices} slices read through the index: {sql}"
                );
            }
        }
    }
}

/// The rows of `sql` over `snapshot`, and how many slices of segments the scan
/// read through the side index.
fn answer(
    catalog: &CatalogSnapshot,
    snapshot: &TableSnapshot,
    sql: &str,
    index: bool,
) -> (Vec<Vec<Value>>, usize) {
    override_side_index(Some(index));
    let provider =
        SnapshotScanProvider::new([(DATABASE_ID, TABLE_ID, snapshot)]).expect("provider");
    let statement = parse_statement(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    let bound = Binder::new(catalog, Some("app"))
        .bind(&statement)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    let logical = Optimizer::optimize(LogicalPlanner::plan(bound));
    let physical = PhysicalPlanner::plan(logical, Collation::default()).expect("plan");
    let mut execution =
        Execution::start(physical, &provider, 512 * 1024 * 1024, Collation::default())
            .expect("start");
    let mut rows = Vec::new();
    while let Some(batch) = execution
        .next_batch()
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
    {
        for index in batch.selection().selected_rows() {
            rows.push(
                batch
                    .columns()
                    .iter()
                    .map(|column| column.value(index).cloned().expect("value"))
                    .collect::<Vec<_>>(),
            );
        }
    }
    override_side_index(None);
    let slices = provider
        .scan_stats(DATABASE_ID, TABLE_ID)
        .unwrap_or_default()
        .index_slices;
    (rows, slices)
}

fn catalog(schema: TableSchema) -> CatalogSnapshot {
    let entry = TableEntry::new(
        TABLE_ID,
        "items",
        schema,
        TableStatistics::with_row_count(ROWS),
    )
    .expect("entry")
    .with_key_columns([1])
    .expect("key");
    let database = DatabaseEntry::new(DATABASE_ID, "app", [entry]).expect("database");
    CatalogSnapshot::new([database]).expect("catalog")
}

/// An OR one side of which the index declines, because it names more rows
/// than are worth reading apart: what the other side names is then not all
/// the scan wants, and the segment is read as if there were no index. So it
/// is when each side is worth it alone and the two together are not.
#[test]
fn an_or_with_a_common_value_on_one_side_reads_the_segment() {
    let common = |id: u64| id.is_multiple_of(2).then(|| "common".to_owned());
    let fixture = Fixture::holding(
        (1..=4_000)
            .map(|id| {
                let fifth = |of: u64, name: u64| match id % 5 {
                    rest if rest == of => "fifth".to_owned(),
                    _ => format!("name{name}"),
                };
                let item = Item {
                    label: Some(fifth(0, id % 500)),
                    code: common(id),
                    tag: Some(fifth(1, id % 400)),
                };
                (id, item)
            })
            .collect(),
    );
    for (sql, wanted, by_index) in [
        (
            "SELECT id, tag FROM items WHERE label = 'name7' OR code = 'common' ORDER BY id",
            (|id| id % 2 == 0 || id % 500 == 7) as fn(u64) -> bool,
            false,
        ),
        // A fifth of the rows by either side is worth it, two are not.
        (
            "SELECT id, code FROM items WHERE label = 'fifth' OR tag = 'name9' ORDER BY id",
            |id| id % 5 == 0 || id % 400 == 9,
            true,
        ),
        (
            "SELECT id, code FROM items WHERE label = 'fifth' OR tag = 'fifth' ORDER BY id",
            |id| id % 5 < 2,
            false,
        ),
        (
            "SELECT id, code FROM items WHERE label = 'name7' OR tag = 'name9' ORDER BY id",
            |id| id % 500 == 7 || id % 400 == 9,
            true,
        ),
    ] {
        let (rows, slices) = fixture.run_counted(sql, true);
        let found = rows
            .into_iter()
            .map(|mut row| row.swap_remove(0))
            .collect::<Vec<_>>();
        let expected = (1..=4_000)
            .filter(|id| wanted(*id))
            .map(Value::UInt64)
            .collect::<Vec<_>>();
        assert_eq!(found, expected, "{sql}");
        assert_eq!(slices > 0, by_index, "{slices} slices by the index: {sql}");
    }
}

/// Statements that look rows up through the side index keep their answer while
/// merges replace the segments they read and delete them, and the next
/// statement finds the same rows in what the merges wrote.
#[test]
fn an_or_lookup_keeps_its_answer_while_merges_replace_the_segments() {
    let mut fixture = Fixture::holding((1..=20_000).map(|id| (id, initial(id))).collect());
    fixture.change(1);
    fixture.store.flush().expect("flush");
    let sql = "SELECT id FROM items WHERE label = 'NAME17' OR code = 'NAME5' ORDER BY id";
    let (before, slices) = fixture.run_counted(sql, true);
    assert!(slices > 0 && before.len() > 20, "{} rows", before.len());
    let snapshot = fixture.store.snapshot();
    let catalog = fixture.catalog.clone();
    let done = std::sync::atomic::AtomicBool::new(false);
    let mut merges = 0;
    std::thread::scope(|scope| {
        let readers = [(); 3].map(|()| {
            scope.spawn(|| {
                let mut read = 0;
                while read < 3 || !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let (rows, slices) = answer(&catalog, &snapshot, sql, true);
                    assert_eq!(rows, before, "read {read}");
                    assert!(slices > 0);
                    read += 1;
                }
                read
            })
        });
        // A pile over the table, then the folds that empty it.
        for id in 1..=90_u64 {
            fixture.version += 1;
            let item = initial(id * 7 + 1);
            let changed = row(id * 200, &item, fixture.version, false, false);
            fixture.store.ingest_cdc(vec![changed]).expect("change");
            fixture.model.insert(id * 200, item);
            fixture.store.flush().expect("flush");
        }
        while fixture.store.merge_pile().expect("pile")
            || fixture.store.compact().expect("compact").input_segments() > 0
        {
            fixture.store.reclaim_obsolete_segments().expect("reclaim");
            merges += 1;
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        for reader in readers {
            assert!(reader.join().expect("reader") >= 3);
        }
    });
    assert!(merges >= 2, "{merges} merges");
    drop(snapshot);
    fixture.store.reclaim_obsolete_segments().expect("reclaim");
    let (indexed, slices) = fixture.run_counted(sql, true);
    assert!(slices > 0);
    assert_eq!(indexed, fixture.run(sql, false));
    let expected = fixture.expect(
        |item| item.label.as_ref(),
        &["NAME17"],
        Collation::Utf8mb4GeneralCi,
    );
    assert!(indexed.len() >= expected.len());
}

#[test]
fn a_text_side_index_lookup_answers_under_the_comparison_collation() {
    let mut fixture = Fixture::new();
    fixture.check("snapshot");
    fixture.change(1);
    fixture.check("changes in the memtable");
    fixture.store.flush().expect("flush");
    fixture.check("flushed over the snapshot");
    fixture.change(2);
    fixture.store.flush().expect("flush");
    fixture.store.compact().expect("compact");
    fixture.check("compacted");
    fixture.evolve();
    fixture.check("schema changed");
    fixture.change(3);
    fixture.store.flush().expect("flush");
    fixture.store.compact().expect("compact");
    fixture.check("compacted under the changed schema");
}

#[test]
#[ignore = "measurement: run with --ignored --nocapture"]
fn measure_text_side_index_lookups() {
    let mut fixture = Fixture::new();
    for sql in [
        "SELECT id, code FROM items WHERE label = 'NAME17' ORDER BY id",
        "SELECT id, label FROM items WHERE code IN ('name5', 'name6', 'NAME7')",
        "SELECT COUNT(*), SUM(amount) FROM items WHERE code = 'n\u{e1}me9' AND label IS NOT NULL",
    ] {
        for round in ["built", "persisted"] {
            for index in [false, true] {
                fixture.run(sql, index);
                let mut samples = (0..9)
                    .map(|_| {
                        let started = std::time::Instant::now();
                        fixture.run(sql, index);
                        started.elapsed().as_secs_f64() * 1_000.0
                    })
                    .collect::<Vec<_>>();
                samples.sort_by(f64::total_cmp);
                println!(
                    "{:>8.2} ms median {:>8.2} ms min  {round} index={index}  {sql}",
                    samples[samples.len() / 2],
                    samples[0]
                );
            }
            // A compaction writes the used columns' postings sections.
            fixture.store.compact().expect("compact");
        }
    }
    let (entries, bytes, build_us) = pintail_store::side_index_totals();
    println!("side index: {entries} entries, {bytes} bytes, built in {build_us} us");
}
