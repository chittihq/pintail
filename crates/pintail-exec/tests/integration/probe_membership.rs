//! An inner or semi join on one integer key hands its probe scan the
//! build's exact keys once the build is complete, so probe rows no build
//! row can match are dropped before the rest of their columns are decoded.
//! The test must agree with the join's own equality: it may only remove
//! rows the join would reject. These cases check the answers of every join
//! kind and key form against arithmetic over the generators, and that the
//! keys went to the scan only where dropping unmatched probe rows is right.
use std::collections::HashMap;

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

const DATABASE_ID: DatabaseId = DatabaseId::new(1);
const DIM_ID: TableId = TableId::new(1);
const MID_ID: TableId = TableId::new(2);
const FACT_ID: TableId = TableId::new(3);
const GENERAL_CI: &str = "utf8mb4_general_ci";
const DIMS: u64 = 20_000;
const MIDS: u64 = 40_000;
const FACTS: u64 = 120_000;
const DECIMAL: DataType = DataType::Decimal {
    precision: 10,
    scale: 1,
};

fn dim_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "kind", DataType::Int64, false),
            Column::new(3, "signed_id", DataType::Int64, false),
            Column::new(4, "code", DataType::Utf8, false).with_collation(Some(GENERAL_CI.into())),
        ],
    )
    .expect("dim schema")
}

fn mid_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "dim_id", DataType::UInt64, false),
            Column::new(3, "weight", DataType::Int64, false),
        ],
    )
    .expect("mid schema")
}

fn fact_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "dim_id", DataType::UInt64, true),
            Column::new(3, "mid_id", DataType::UInt64, false),
            Column::new(4, "signed_dim", DataType::Int64, true),
            Column::new(5, "decimal_dim", DECIMAL, true),
            Column::new(6, "code", DataType::Utf8, true).with_collation(Some(GENERAL_CI.into())),
            Column::new(7, "amount", DataType::Int64, false),
        ],
    )
    .expect("fact schema")
}

fn key(id: u64) -> PrimaryKey {
    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key")
}

fn dim_kind(id: u64) -> i64 {
    i64::try_from((id * 7) % 50).expect("kind")
}

/// A dimension's signed id: the negatives of half the ids, so a probe
/// column of signed values meets keys of both signs.
fn dim_signed(id: u64) -> i64 {
    let id = i64::try_from(id).expect("id");
    if id % 2 == 0 { -id } else { id }
}

fn dim_code(id: u64) -> String {
    format!("Code-{id:05}")
}

fn dim_row(id: u64) -> StoredRow {
    StoredRow::new(
        key(id),
        vec![
            Value::UInt64(id),
            Value::Int64(dim_kind(id)),
            Value::Int64(dim_signed(id)),
            Value::Utf8(dim_code(id)),
        ],
        id,
        false,
    )
}

fn mid_dim(id: u64) -> u64 {
    (id * 13) % (DIMS + 500) + 1
}

fn mid_row(id: u64) -> StoredRow {
    StoredRow::new(
        key(id),
        vec![
            Value::UInt64(id),
            Value::UInt64(mid_dim(id)),
            Value::Int64(i64::try_from(id % 5).expect("weight")),
        ],
        id,
        false,
    )
}

/// The dimension a fact points at, scattered over ids so the build's key
/// span covers nearly all of them; `None` for NULL keys, and a tail past
/// the dimension table that matches nothing.
fn fact_dim(id: u64) -> Option<u64> {
    (!id.is_multiple_of(97)).then(|| (id * 7_919) % (DIMS + 2_000) + 1)
}

fn fact_mid(id: u64) -> u64 {
    (id * 31) % MIDS + 1
}

fn fact_signed(id: u64) -> Option<i64> {
    fact_dim(id).map(|dim| {
        let dim = i64::try_from(dim).expect("dim");
        if id.is_multiple_of(3) { -dim } else { dim }
    })
}

/// The decimal spelling of the fact's dimension: a whole number for most,
/// which equals the integer key, and a fraction for every fifth, which
/// equals none.
fn fact_decimal(id: u64) -> Option<String> {
    fact_dim(id).map(|dim| {
        if id.is_multiple_of(5) {
            format!("{dim}.5")
        } else {
            format!("{dim}.0")
        }
    })
}

/// The fact's code: the dimension's in another case, with trailing spaces
/// for some, all of which `general_ci` compares equal.
fn fact_code(id: u64) -> Option<String> {
    fact_dim(id).map(|dim| match id % 3 {
        0 => dim_code(dim).to_uppercase(),
        1 => format!("{} ", dim_code(dim).to_lowercase()),
        _ => dim_code(dim),
    })
}

fn fact_amount(id: u64) -> i64 {
    i64::try_from(id % 89).expect("amount") - 30
}

fn fact_row(id: u64) -> StoredRow {
    StoredRow::new(
        key(id),
        vec![
            Value::UInt64(id),
            fact_dim(id).map_or(Value::Null, Value::UInt64),
            Value::UInt64(fact_mid(id)),
            fact_signed(id).map_or(Value::Null, Value::Int64),
            fact_decimal(id).map_or(Value::Null, Value::Utf8),
            fact_code(id).map_or(Value::Null, Value::Utf8),
            Value::Int64(fact_amount(id)),
        ],
        id,
        false,
    )
}

struct Fixture {
    _dirs: Vec<tempfile::TempDir>,
    dim: TableStore,
    mid: TableStore,
    fact: TableStore,
    catalog: CatalogSnapshot,
}

fn open(schema: TableSchema, rows: Vec<StoredRow>) -> (tempfile::TempDir, TableStore) {
    let dir = tempfile::tempdir().expect("dir");
    let mut store = TableStore::open(dir.path(), schema, StoreOptions::default()).expect("open");
    store.ingest(rows).expect("ingest");
    store.flush().expect("flush");
    (dir, store)
}

fn entry(id: TableId, name: &str, schema: TableSchema, rows: u64) -> TableEntry {
    TableEntry::new(id, name, schema, TableStatistics::with_row_count(rows))
        .expect("entry")
        .with_key_columns([1])
        .expect("key")
}

impl Fixture {
    fn new() -> Self {
        let (dim_dir, dim) = open(dim_schema(), (1..=DIMS).map(dim_row).collect());
        let (mid_dir, mid) = open(mid_schema(), (1..=MIDS).map(mid_row).collect());
        let (fact_dir, fact) = open(fact_schema(), (1..=FACTS).map(fact_row).collect());
        let database = DatabaseEntry::new(
            DATABASE_ID,
            "app",
            [
                entry(DIM_ID, "dim", dim_schema(), DIMS),
                entry(MID_ID, "mid", mid_schema(), MIDS),
                entry(FACT_ID, "fact", fact_schema(), FACTS),
            ],
        )
        .expect("database");
        Self {
            _dirs: vec![dim_dir, mid_dir, fact_dir],
            dim,
            mid,
            fact,
            catalog: CatalogSnapshot::new([database]).expect("catalog"),
        }
    }

    /// The answer's rows, and how many joins handed their probe scan a
    /// membership test.
    fn run(&self, sql: &str) -> (Vec<Vec<Value>>, u64) {
        let dim = self.dim.snapshot();
        let mid = self.mid.snapshot();
        let fact = self.fact.snapshot();
        let provider = SnapshotScanProvider::new([
            (DATABASE_ID, DIM_ID, &dim),
            (DATABASE_ID, MID_ID, &mid),
            (DATABASE_ID, FACT_ID, &fact),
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
        let _ = take_exec_counters();
        let mut execution =
            Execution::start(physical, &provider, 1 << 30, Collation::default()).expect("start");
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
                        .collect(),
                );
            }
        }
        (rows, take_exec_counters().probe_memberships)
    }
}

/// `(COUNT(*), SUM(amount))` over the facts `keep` accepts.
fn count_sum(keep: impl Fn(u64) -> bool) -> Vec<Vec<Value>> {
    let (count, sum) = (1..=FACTS)
        .filter(|id| keep(*id))
        .fold((0_u64, 0_i64), |(count, sum), id| {
            (count + 1, sum + fact_amount(id))
        });
    let sum = if count == 0 {
        Value::Null
    } else {
        Value::Utf8(sum.to_string())
    };
    vec![vec![Value::Int64(count.cast_signed()), sum]]
}

fn selected_kind(dim: u64) -> bool {
    dim <= DIMS && dim_kind(dim) == 3
}

#[test]
fn an_inner_join_hands_its_probe_scan_the_build_keys_and_answers_exactly() {
    let fixture = Fixture::new();
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN dim d ON f.dim_id = d.id \
         WHERE d.kind = 3",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_dim(id).is_some_and(selected_kind))
    );
    assert!(handed >= 1, "the probe scan took the build's keys");

    // A semi join keeps exactly the probe rows that have a match.
    let (rows, _) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f \
         WHERE f.dim_id IN (SELECT d.id FROM dim d WHERE d.kind = 3)",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_dim(id).is_some_and(selected_kind))
    );

    // The same semi join spelled as a correlated EXISTS.
    let (rows, _) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f WHERE EXISTS \
         (SELECT 1 FROM dim d WHERE d.id = f.dim_id AND d.kind = 3)",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_dim(id).is_some_and(selected_kind))
    );

    // Signed probe values against unsigned build keys: a negative probe
    // value equals no key, a positive one equals the key of its value.
    let (rows, _) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN dim d ON f.signed_dim = d.id \
         WHERE d.kind = 3",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_signed(id)
            .and_then(|value| u64::try_from(value).ok())
            .is_some_and(selected_kind))
    );

    // Signed keys on both sides, negatives included.
    let by_signed: HashMap<i64, u64> = (1..=DIMS).map(|id| (dim_signed(id), id)).collect();
    let (rows, _) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN dim d ON f.signed_dim = d.signed_id \
         WHERE d.kind = 3",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_signed(id)
            .and_then(|value| by_signed.get(&value).copied())
            .is_some_and(selected_kind))
    );
}

#[test]
fn keys_reach_a_scan_beneath_an_inner_join_on_the_probe_side() {
    let fixture = Fixture::new();
    // The dimension filter's keys can only reach the facts through the
    // join of facts and the middle table: a scan under an inner join.
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN mid m ON f.mid_id = m.id \
         JOIN dim d ON m.dim_id = d.id WHERE d.kind = 3",
    );
    assert_eq!(rows, count_sum(|id| selected_kind(mid_dim(fact_mid(id)))));
    assert!(handed >= 1);

    // Two filtered builds over one fact scan: both tests apply together.
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN mid m ON f.mid_id = m.id \
         JOIN dim d ON f.dim_id = d.id WHERE d.kind = 3 AND m.weight = 2",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_dim(id).is_some_and(selected_kind) && fact_mid(id) % 5 == 2)
    );
    assert!(handed >= 1);
}

#[test]
fn outer_joins_keep_their_unmatched_probe_rows() {
    let fixture = Fixture::new();
    // Every fact appears once whether or not a selected dimension matches.
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), COUNT(d.id), SUM(f.amount) FROM fact f \
         LEFT JOIN dim d ON f.dim_id = d.id AND d.kind = 3",
    );
    let matched = (1..=FACTS)
        .filter(|id| fact_dim(*id).is_some_and(selected_kind))
        .count() as u64;
    let total: i64 = (1..=FACTS).map(fact_amount).sum();
    assert_eq!(
        rows,
        vec![vec![
            Value::Int64(FACTS.cast_signed()),
            Value::Int64(matched.cast_signed()),
            Value::Utf8(total.to_string())
        ]]
    );
    assert_eq!(handed, 0, "a preserved side is never filtered by the build");

    // NOT EXISTS keeps exactly the facts no selected dimension matches,
    // NULL keys included.
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f WHERE NOT EXISTS \
         (SELECT 1 FROM dim d WHERE d.id = f.dim_id AND d.kind = 3)",
    );
    assert_eq!(
        rows,
        count_sum(|id| !fact_dim(id).is_some_and(selected_kind))
    );
    assert_eq!(handed, 0);

    // A null-safe key matches NULL with NULL; it never takes the test.
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN dim d ON f.dim_id <=> d.id \
         WHERE d.kind = 3",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_dim(id).is_some_and(selected_kind))
    );
    assert_eq!(handed, 0);
}

#[test]
fn decimal_and_text_keys_compare_as_the_join_does() {
    let fixture = Fixture::new();
    // A decimal probe value equals an integer key by numeric value: `12.0`
    // matches 12, `12.5` matches nothing. An integer test of the decimal's
    // text or units would get one of the two wrong.
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN dim d ON f.decimal_dim = d.id \
         WHERE d.kind = 3",
    );
    assert_eq!(
        rows,
        count_sum(|id| !id.is_multiple_of(5) && fact_dim(id).is_some_and(selected_kind))
    );
    assert_eq!(handed, 0, "a decimal key is not an integer key");

    // Text keys fold case and trailing spaces under `general_ci`.
    let (rows, handed) = fixture.run(
        "SELECT COUNT(*), SUM(f.amount) FROM fact f JOIN dim d ON f.code = d.code \
         WHERE d.kind = 3",
    );
    assert_eq!(
        rows,
        count_sum(|id| fact_dim(id).is_some_and(selected_kind))
    );
    assert_eq!(handed, 0, "a text key is not an integer key");
}
