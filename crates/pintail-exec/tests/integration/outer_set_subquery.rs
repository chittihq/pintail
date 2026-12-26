//! Correlated scalar aggregate subqueries answered a batch of outer rows
//! at a time give the answers the per-row path gives.
//!
//! Every expectation is computed here from the fixture's rows, not by a
//! second run of the engine: the value an aggregate has over no rows (0
//! for `COUNT`, NULL for `SUM` and `AVG`), a NULL outer value, outer rows
//! that repeat a value, a nested `IN` correlated to another outer column,
//! `COUNT(DISTINCT)`, a LEFT JOIN inside the subquery, the subquery used
//! by HAVING and ORDER BY as well as the select list, and the shapes that
//! must stay on the per-row path.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{
    Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider,
    dependent_set_executions, dependent_subquery_executions,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

fn parcels_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "label", DataType::Utf8, true)
                .with_collation(Some("utf8mb4_0900_ai_ci".to_owned())),
            Column::new(3, "weight", DataType::Int64, false),
        ],
    )
    .expect("parcels schema")
}

fn scans_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "parcel_id", DataType::UInt64, false),
            Column::new(3, "ok", DataType::Int64, true),
            Column::new(4, "zone_id", DataType::UInt64, false),
        ],
    )
    .expect("scans schema")
}

fn zones_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "open", DataType::Int64, false),
        ],
    )
    .expect("zones schema")
}

fn stored(id: u64, values: Vec<Value>) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
        values,
        id,
        false,
    )
}

/// Parcels with scans: every scan `k` belongs to parcel `k % SCANNED + 1`.
pub(super) const SCANNED: u64 = 200;
pub(super) const SCANS: u64 = 600;

/// `parcels` rows of labels that repeat heavily (and are NULL for every
/// seventeenth), so every page boundary falls inside a tie group; 600 scans
/// over the first 200 parcels; four zones, the odd ones open.
pub(super) struct Fixture {
    _directories: [tempfile::TempDir; 3],
    pub(super) snapshots: [pintail_store::TableSnapshot; 3],
    pub(super) catalog: CatalogSnapshot,
}

const DATABASE: u64 = 11;
const TABLES: [u64; 3] = [111, 112, 113];

pub(super) fn fixture(parcels: u64) -> Fixture {
    fixture_with(parcels, false)
}

/// The same tables with `id` declared as each one's key, as a mirrored
/// table declares its primary key.
pub(super) fn keyed_fixture(parcels: u64) -> Fixture {
    fixture_with(parcels, true)
}

fn fixture_with(parcels: u64, keyed: bool) -> Fixture {
    let directories = [(); 3].map(|()| tempfile::tempdir().expect("table dir"));
    let parcel_rows = (1..=parcels)
        .map(|id| {
            let label = if id % 17 == 0 {
                Value::Null
            } else {
                Value::Utf8(format!("L{:02}", id * 7 % 13))
            };
            stored(
                id,
                vec![
                    Value::UInt64(id),
                    label,
                    Value::Int64(i64::try_from(id * 31 % 101).expect("weight")),
                ],
            )
        })
        .collect::<Vec<_>>();
    let scan_rows = (1..=SCANS)
        .map(|k| {
            let ok = match k % 5 {
                0 => Value::Null,
                _ => Value::Int64(i64::try_from(k % 3).expect("ok")),
            };
            stored(
                k,
                vec![
                    Value::UInt64(k),
                    Value::UInt64(k % SCANNED + 1),
                    ok,
                    Value::UInt64(k % 4 + 1),
                ],
            )
        })
        .collect::<Vec<_>>();
    let zone_rows = (1..=4_u64)
        .map(|id| {
            stored(
                id,
                vec![
                    Value::UInt64(id),
                    Value::Int64(i64::try_from(id % 2).expect("open")),
                ],
            )
        })
        .collect::<Vec<_>>();
    let schemas = [parcels_schema(), scans_schema(), zones_schema()];
    let names = ["parcels", "scans", "zones"];
    let mut snapshots = Vec::new();
    let mut entries = Vec::new();
    for (index, rows) in [parcel_rows, scan_rows, zone_rows].into_iter().enumerate() {
        let count = rows.len() as u64;
        let mut store = TableStore::open(
            directories[index].path(),
            schemas[index].clone(),
            StoreOptions::default(),
        )
        .expect("open table");
        store.bulk_ingest_snapshot(rows).expect("snapshot rows");
        snapshots.push(store.snapshot());
        let entry = TableEntry::new(
            TableId::new(TABLES[index]),
            names[index],
            schemas[index].clone(),
            TableStatistics::with_row_count(count),
        )
        .expect("table entry");
        entries.push(if keyed {
            entry.with_key_columns([1]).expect("table key")
        } else {
            entry
        });
    }
    let database = DatabaseEntry::new(DatabaseId::new(DATABASE), "app", entries).expect("database");
    Fixture {
        _directories: directories,
        snapshots: snapshots.try_into().ok().expect("three snapshots"),
        catalog: CatalogSnapshot::new([database]).expect("catalog"),
    }
}

fn render(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::Boolean(value) => u8::from(*value).to_string(),
        Value::Int64(value) => value.to_string(),
        Value::UInt64(value) => value.to_string(),
        Value::Utf8(value) => value.clone(),
        other => format!("{other:?}"),
    }
}

/// The rows of `sql`, the per-row inner executions and the set executions
/// the dependent path ran for it.
pub(super) fn run(fixture: &Fixture, sql: &str) -> (Vec<Vec<String>>, u64, u64) {
    let database_id = DatabaseId::new(DATABASE);
    let provider = SnapshotScanProvider::new([
        (database_id, TableId::new(TABLES[0]), &fixture.snapshots[0]),
        (database_id, TableId::new(TABLES[1]), &fixture.snapshots[1]),
        (database_id, TableId::new(TABLES[2]), &fixture.snapshots[2]),
    ])
    .expect("provider");
    let statement = parse_statement(sql).expect("parse");
    let bound = Binder::new(&fixture.catalog, Some("app"))
        .bind(&statement)
        .unwrap_or_else(|error| panic!("bind {sql}: {error}"));
    let physical = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plan");
    let before = dependent_subquery_executions();
    let sets_before = dependent_set_executions();
    let mut execution =
        Execution::start(physical, &provider, 256 * 1024 * 1024, Collation::default())
            .unwrap_or_else(|error| panic!("start {sql}: {error}"));
    let mut rows = Vec::new();
    while let Some(batch) = execution
        .next_batch()
        .unwrap_or_else(|error| panic!("run {sql}: {error}"))
    {
        for row in batch.selection().selected_rows() {
            rows.push(
                (0..batch.columns().len())
                    .map(|column| {
                        render(
                            batch
                                .column(column)
                                .and_then(|values| values.value(row))
                                .expect("selected value"),
                        )
                    })
                    .collect(),
            );
        }
    }
    (
        rows,
        dependent_subquery_executions() - before,
        dependent_set_executions() - sets_before,
    )
}

pub(super) const PARCELS: u64 = 300;

/// Scan `k`'s columns: its parcel, `ok` (NULL for every fifth) and zone.
pub(super) fn scan(k: u64) -> (u64, Option<u64>, u64) {
    (
        k % SCANNED + 1,
        (!k.is_multiple_of(5)).then_some(k % 3),
        k % 4 + 1,
    )
}

pub(super) fn scans_of(parcel: u64) -> Vec<(Option<u64>, u64)> {
    (1..=SCANS)
        .map(scan)
        .filter(|(owner, ..)| *owner == parcel)
        .map(|(_, ok, zone)| (ok, zone))
        .collect()
}

pub(super) fn weight(parcel: u64) -> u64 {
    parcel * 31 % 101
}

pub(super) fn nullable(value: Option<u64>) -> String {
    value.map_or_else(|| "NULL".to_owned(), |value| value.to_string())
}

#[test]
fn aggregates_over_a_join_answer_every_row_in_one_execution() {
    let fixture = fixture(PARCELS);
    let (rows, per_row, sets) = run(
        &fixture,
        "SELECT p.id, \
           (SELECT SUM(s.ok = 1) FROM scans s INNER JOIN zones z ON z.id = s.zone_id \
             WHERE s.parcel_id = p.id AND z.open = 1) AS ok_open, \
           (SELECT COUNT(*) FROM scans s INNER JOIN zones z ON z.id = s.zone_id \
             WHERE s.parcel_id = p.id) AS scans, \
           (SELECT COUNT(DISTINCT s.ok) FROM scans s LEFT JOIN zones z \
               ON z.id = s.zone_id AND z.open = 1 \
             WHERE s.parcel_id = p.id AND z.id IS NULL) AS closed_oks, \
           (SELECT MAX(s.id) FROM scans s WHERE s.parcel_id = p.id \
               AND s.zone_id IN (SELECT z.id FROM zones z WHERE z.open = p.weight % 2)) AS latest \
         FROM parcels p ORDER BY p.id",
    );
    assert_eq!(rows.len() as u64, PARCELS);
    for row in &rows {
        let parcel: u64 = row[0].parse().expect("id");
        let scans = scans_of(parcel);
        let open = scans
            .iter()
            .filter(|(_, zone)| zone % 2 == 1)
            .collect::<Vec<_>>();
        // `NULL = 1` is NULL and SUM skips it: only scans with an `ok` count.
        let ok_open = open
            .iter()
            .any(|(ok, _)| ok.is_some())
            .then(|| open.iter().filter(|(ok, _)| *ok == Some(1)).count() as u64);
        let mut closed = scans
            .iter()
            .filter(|(ok, zone)| zone % 2 == 0 && ok.is_some())
            .map(|(ok, _)| *ok)
            .collect::<Vec<_>>();
        closed.sort_unstable();
        closed.dedup();
        let wanted = weight(parcel) % 2;
        let latest = (1..=SCANS)
            .filter(|k| scan(*k).0 == parcel && scan(*k).2 % 2 == wanted)
            .max();
        assert_eq!(
            row[1..],
            [
                nullable(ok_open),
                scans.len().to_string(),
                closed.len().to_string(),
                nullable(latest),
            ],
            "parcel {parcel}"
        );
    }
    // Four subqueries: each asks once what it answers over no rows, and
    // answers the batch in one execution.
    assert_eq!(per_row, 4, "one empty-input probe per subquery");
    assert_eq!(sets, 4, "one set execution per subquery");
}

#[test]
fn null_and_repeated_outer_values_answer_as_the_per_row_path_does() {
    let fixture = fixture(PARCELS);
    // `label` is NULL for every seventeenth parcel and repeats otherwise;
    // the subquery counts the parcels sharing the outer row's label.
    let (rows, _, sets) = run(
        &fixture,
        "SELECT p.id, p.label, \
           (SELECT COUNT(*) FROM parcels q WHERE q.label = p.label) AS same, \
           (SELECT SUM(q.weight) FROM parcels q WHERE q.label = p.label AND q.id < p.id) AS before \
         FROM parcels p ORDER BY p.id",
    );
    let label = |id: u64| (!id.is_multiple_of(17)).then(|| id * 7 % 13);
    for row in &rows {
        let parcel: u64 = row[0].parse().expect("id");
        let same = label(parcel).map_or(0, |own| {
            (1..=PARCELS).filter(|id| label(*id) == Some(own)).count()
        });
        let earlier = (1..parcel)
            .filter(|id| label(parcel).is_some() && label(*id) == label(parcel))
            .map(weight)
            .collect::<Vec<_>>();
        let before = (!earlier.is_empty()).then(|| earlier.iter().sum::<u64>());
        assert_eq!(
            row[2..],
            [same.to_string(), nullable(before)],
            "parcel {parcel}"
        );
    }
    assert!(sets >= 1, "the single-table aggregates take the set form");
}

#[test]
fn having_and_order_by_share_the_select_list_answers() {
    let fixture = fixture(PARCELS);
    let select = "SELECT p.id, \
           (SELECT COUNT(*) FROM scans s INNER JOIN zones z ON z.id = s.zone_id \
             WHERE s.parcel_id = p.id AND z.open = 1) AS open_scans \
         FROM parcels p";
    let (rows, per_row, sets) = run(
        &fixture,
        &format!("{select} HAVING open_scans >= 2 ORDER BY open_scans DESC, p.id LIMIT 0, 500"),
    );
    let mut expected = (1..=PARCELS)
        .map(|parcel| {
            let open = scans_of(parcel)
                .iter()
                .filter(|(_, zone)| zone % 2 == 1)
                .count();
            (parcel, open)
        })
        .filter(|(_, open)| *open >= 2)
        .collect::<Vec<_>>();
    expected.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
    assert_eq!(
        rows,
        expected
            .iter()
            .map(|(parcel, open)| vec![parcel.to_string(), open.to_string()])
            .collect::<Vec<_>>()
    );
    assert_eq!(per_row, 1, "the value over no rows is taken once");
    assert_eq!(
        sets, 1,
        "HAVING answers every row; ORDER BY and the select list read its answers"
    );
}

#[test]
fn shapes_that_are_not_one_row_per_outer_row_stay_per_row() {
    let fixture = fixture(40);
    // A lookup, not an aggregate: more than one scan for parcel 3 is the
    // cardinality error, raised as it always was.
    let database_id = DatabaseId::new(DATABASE);
    let provider = SnapshotScanProvider::new([
        (database_id, TableId::new(TABLES[0]), &fixture.snapshots[0]),
        (database_id, TableId::new(TABLES[1]), &fixture.snapshots[1]),
        (database_id, TableId::new(TABLES[2]), &fixture.snapshots[2]),
    ])
    .expect("provider");
    let sql = "SELECT p.id, (SELECT s.zone_id + z.open FROM scans s INNER JOIN zones z \
                 ON z.id = s.zone_id WHERE s.parcel_id = p.id) AS zone FROM parcels p";
    let statement = parse_statement(sql).expect("parse");
    let bound = Binder::new(&fixture.catalog, Some("app"))
        .bind(&statement)
        .expect("bind");
    let physical = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plan");
    let error = match Execution::start(physical, &provider, 256 * 1024 * 1024, Collation::default())
    {
        Err(error) => error,
        Ok(mut execution) => loop {
            match execution.next_batch() {
                Ok(Some(_)) => {}
                Ok(None) => panic!("three scans for one parcel must be an error"),
                Err(error) => break error,
            }
        },
    };
    assert!(
        error.to_string().contains("scalar subquery produced"),
        "unexpected error: {error}"
    );
    // A grouped subquery and one with its own LIMIT are not rewritten.
    let (rows, _, sets) = run(
        &fixture,
        "SELECT p.id, (SELECT COUNT(*) FROM scans s WHERE s.parcel_id = p.id LIMIT 1) AS n \
         FROM parcels p ORDER BY p.id",
    );
    assert_eq!(sets, 0, "a subquery with its own LIMIT stays per-row");
    for row in &rows {
        let parcel: u64 = row[0].parse().expect("id");
        assert_eq!(row[1], scans_of(parcel).len().to_string());
    }
}

#[test]
fn the_first_row_of_an_ordering_over_a_join_answers_every_row_at_once() {
    let fixture = fixture(PARCELS);
    let (rows, per_row, sets) = run(
        &fixture,
        "SELECT p.id, \
           (SELECT z.open * 1000 + s.id FROM scans s INNER JOIN zones z ON z.id = s.zone_id \
             WHERE s.parcel_id = p.id AND s.ok IS NOT NULL ORDER BY s.id DESC LIMIT 1) AS latest \
         FROM parcels p ORDER BY p.id",
    );
    assert_eq!(rows.len() as u64, PARCELS);
    for row in &rows {
        let parcel: u64 = row[0].parse().expect("id");
        let latest = (1..=SCANS)
            .filter(|k| scan(*k).0 == parcel && scan(*k).1.is_some())
            .max()
            .map(|k| scan(k).2 % 2 * 1000 + k);
        assert_eq!(row[1], nullable(latest), "parcel {parcel}");
    }
    assert_eq!(per_row, 1, "only the value over no rows is asked per row");
    assert_eq!(sets, 1);
}

/// A disjunction beside the outer equality keeps its parentheses in the
/// form: written out as text and read again, `a AND (b OR c)` became
/// `a AND b OR c`, and every row `c` holds for answered every parcel.
#[test]
fn the_first_row_of_an_ordering_keeps_a_disjunction_in_its_condition() {
    let fixture = fixture(PARCELS);
    let (rows, _, sets) = run(
        &fixture,
        "SELECT p.id, \
           (SELECT s.id FROM scans s INNER JOIN zones z ON z.id = s.zone_id \
             WHERE s.parcel_id = p.id AND (s.ok = 1 OR s.zone_id + z.id = 4) AND z.open + s.id > 0 \
             ORDER BY s.id LIMIT 1) AS earliest \
         FROM parcels p ORDER BY p.id",
    );
    assert_eq!(rows.len() as u64, PARCELS);
    for row in &rows {
        let parcel: u64 = row[0].parse().expect("id");
        let earliest = (1..=SCANS).find(|k| {
            let (owner, ok, zone) = scan(*k);
            owner == parcel && (ok == Some(1) || zone == 2)
        });
        assert_eq!(row[1], nullable(earliest), "parcel {parcel}");
    }
    assert_eq!(sets, 1);
}

/// The same where the outer row is read in the disjunction, which then goes
/// into the condition the first table is joined on.
#[test]
fn the_first_row_of_an_ordering_keeps_a_disjunction_over_the_outer_row() {
    let fixture = fixture(PARCELS);
    let (rows, _, sets) = run(
        &fixture,
        "SELECT p.id, \
           (SELECT s.id FROM scans s INNER JOIN zones z ON z.id = s.zone_id \
             WHERE s.parcel_id = p.id AND (s.ok = 1 OR s.zone_id = p.id % 3) \
             ORDER BY s.id LIMIT 1) AS earliest \
         FROM parcels p ORDER BY p.id",
    );
    assert_eq!(rows.len() as u64, PARCELS);
    for row in &rows {
        let parcel: u64 = row[0].parse().expect("id");
        let earliest = (1..=SCANS).find(|k| {
            let (owner, ok, zone) = scan(*k);
            owner == parcel && (ok == Some(1) || zone == parcel % 3)
        });
        assert_eq!(row[1], nullable(earliest), "parcel {parcel}");
    }
    assert_eq!(sets, 1);
}

#[test]
fn a_subquery_with_nothing_to_join_the_outer_rows_on_stays_per_row() {
    let fixture = fixture(60);
    // Correlated only through the nested IN: the outer rows restrict no
    // inner table directly.
    let (rows, _, sets) = run(
        &fixture,
        "SELECT p.id, (SELECT COUNT(*) FROM scans s WHERE s.zone_id IN \
           (SELECT z.id FROM zones z WHERE z.open = p.weight % 2)) AS n \
         FROM parcels p ORDER BY p.id",
    );
    assert_eq!(sets, 0);
    for row in &rows {
        let parcel: u64 = row[0].parse().expect("id");
        let wanted = weight(parcel) % 2;
        let expected = (1..=SCANS).filter(|k| scan(*k).2 % 2 == wanted).count();
        assert_eq!(row[1], expected.to_string(), "parcel {parcel}");
    }
}

/// The first row of an ordering keeps what its text does not say: each
/// spelling on the left was read as another one when the form was written
/// out and read again. `sets` counts the forms that ran; a shape that has
/// none is answered row by row.
#[test]
fn the_first_row_of_an_ordering_reads_as_written() {
    let fixture = fixture(PARCELS);
    let first = |item: &str, join: &str, filter: &str, order: &str| {
        format!(
            "SELECT p.id, (SELECT {item} FROM scans s {join} WHERE s.parcel_id = p.id{filter} \
             ORDER BY {order} LIMIT 1) AS v FROM parcels p ORDER BY p.id"
        )
    };
    let zones = "INNER JOIN zones z ON z.id = s.zone_id";
    for (written, plain, sets) in [
        // A literal's backslashes, once in the condition and once in the
        // select list.
        (
            first(
                "s.id",
                zones,
                r" AND CONCAT(s.id, 'd') REGEXP '^\\d+d$'",
                "s.id",
            ),
            first(
                "s.id",
                zones,
                " AND CONCAT(s.id, 'd') REGEXP '^[0-9]+d$'",
                "s.id",
            ),
            1,
        ),
        (
            first(r"'a\\nb'", zones, "", "s.id"),
            first(
                "CONCAT('a', CHAR(92 USING utf8mb4), 'nb')",
                zones,
                "",
                "s.id",
            ),
            1,
        ),
        // `!` binds tighter than a comparison and than addition.
        (
            first("s.id", zones, " AND !s.ok = 1", "s.id"),
            first("s.id", zones, " AND s.ok = 0", "s.id"),
            1,
        ),
        (
            first("s.id", zones, "", "!s.ok + 1 DESC, s.id"),
            first(
                "s.id",
                zones,
                "",
                "IF(s.ok = 0, 2, IF(s.ok IS NULL, NULL, 1)) DESC, s.id",
            ),
            1,
        ),
        // A key that is the select item's alias is the item, not the column
        // of that name.
        (
            first("-s.ok AS ok", zones, "", "ok, s.id"),
            first("-s.ok", zones, "", "-s.ok, s.id"),
            1,
        ),
        (
            first("-s.ok AS ok", zones, "", "(ok), s.id"),
            first("-s.ok", zones, "", "-s.ok, s.id"),
            1,
        ),
        // Inside an expression the name is the column's.
        (
            first("-s.ok AS ok", zones, "", "ok + 0, s.id"),
            first("-s.ok", zones, "", "s.ok, s.id"),
            1,
        ),
        // One no table of the subquery has is the alias, whatever the outer
        // row has.
        (
            first(
                "-s.ok AS weight",
                zones,
                " AND p.weight >= 0",
                "weight + 0, s.id",
            ),
            first("-s.ok", zones, " AND p.weight >= 0", "-s.ok, s.id"),
            0,
        ),
        // A NATURAL join pairs the names the subquery's own tables share.
        (
            first(
                "s.id",
                "NATURAL JOIN (SELECT id AS zone_id, -1 AS weight FROM zones) z",
                " AND p.weight >= 0",
                "s.id",
            ),
            first("s.id", zones, " AND p.weight >= 0", "s.id"),
            0,
        ),
        (
            first(
                "s.id",
                "JOIN (SELECT id AS zone_id FROM zones) z USING (zone_id)",
                "",
                "s.id",
            ),
            first("s.id", zones, "", "s.id"),
            1,
        ),
    ] {
        let (rows, _, ran) = run(&fixture, &written);
        assert_eq!(rows.len() as u64, PARCELS);
        assert_eq!(rows, run(&fixture, &plain).0, "{written}");
        assert_eq!(ran, sets, "{written}");
    }
}

/// An aggregate and a membership over a NATURAL join, too: the outer rows'
/// columns are not among the ones it pairs.
#[test]
fn a_natural_join_does_not_pair_the_outer_rows() {
    let fixture = fixture(PARCELS);
    let natural = "scans s NATURAL JOIN (SELECT id AS zone_id, -1 AS weight FROM zones) z \
                   WHERE s.parcel_id = p.id AND p.weight >= 0";
    let plain = "scans s INNER JOIN zones z ON z.id = s.zone_id \
                 WHERE s.parcel_id = p.id AND p.weight >= 0";
    for item in ["(SELECT COUNT(*) FROM {})", "1 IN (SELECT s.ok FROM {})"] {
        let sql = |from: &str| {
            format!(
                "SELECT p.id, {} FROM parcels p ORDER BY p.id",
                item.replace("{}", from)
            )
        };
        assert_eq!(
            run(&fixture, &sql(natural)).0,
            run(&fixture, &sql(plain)).0,
            "{item}"
        );
    }
}

/// The operand and the subquery of ANY and ALL are read once, as written.
#[test]
fn a_quantified_comparison_keeps_its_operands() {
    let fixture = fixture(1);
    for (sql, expected) in [
        ("5 < ANY (SELECT 10 DIV 2 + 3)", "1"),
        ("(10 DIV 2 + 3) > ANY (SELECT 5)", "1"),
        ("!2 + 3 > ANY (SELECT 1)", "1"),
        ("3 > ALL (SELECT !p.id + 2 FROM parcels p)", "1"),
        (r"'a\\x' = ALL (SELECT 'ax')", "0"),
        (r"'ax' = ALL (SELECT 'a\\x')", "0"),
    ] {
        let (rows, _, _) = run(
            &fixture,
            &format!("SELECT IF({sql}, 1, 0) FROM parcels q WHERE q.id = 1"),
        );
        assert_eq!(rows, [[expected]], "{sql}");
    }
}

/// The outer row's value beside an aggregate is there where the subquery has
/// no row, each outer row its own, with and without `ONLY_FULL_GROUP_BY`.
#[test]
fn an_outer_value_beside_an_aggregate_needs_no_row_of_the_group() {
    let fixture = fixture(220);
    let sql = "SELECT p.id, (SELECT COUNT(*) + p.id FROM scans s WHERE s.parcel_id = p.id) AS v \
               FROM parcels p ORDER BY p.id";
    let expected = (1..=220_u64)
        .map(|id| {
            let scans = if id <= SCANNED { SCANS / SCANNED } else { 0 };
            vec![id.to_string(), (scans + id).to_string()]
        })
        .collect::<Vec<_>>();
    assert_eq!(run(&fixture, sql).0, expected);
    let permissive = pintail_sql::ParseMode::from_sql_mode("");
    let answered = pintail_sql::with_parse_mode(permissive, || run(&fixture, sql).0);
    assert_eq!(answered, expected);
}

/// Nor does it keep the subquery from its form, whether it shows in the
/// value over no rows, which is each outer row's own then, or not.
#[test]
fn an_outer_value_beside_an_aggregate_keeps_the_form() {
    let fixture = fixture(220);
    for mode in ["", pintail_sql::DEFAULT_SQL_MODE] {
        let mode = pintail_sql::ParseMode::from_sql_mode(mode);
        for item in [
            "SUM(s.id) * p.id",
            "-ROUND(AVG(s.id) + p.id, 1)",
            "MAX(s.id) > p.id",
            "COALESCE(SUM(s.id) * p.id, 7)",
            "COALESCE(SUM(s.id), 7) * p.id",
            "COALESCE(MIN(s.id), p.id)",
            "COUNT(*) * p.id",
            "p.id - IFNULL(SUM(s.id), 0)",
            "MAX(s.id) IS NULL AND p.id > 5",
            "CONCAT(COUNT(*), p.id)",
        ] {
            let of = |rows: &str| {
                format!(
                    "SELECT p.id, (SELECT {item} FROM scans s WHERE s.parcel_id = p.id {rows}) AS v \
                     FROM parcels p ORDER BY p.id"
                )
            };
            let asked = |sql: &str| {
                let (rows, _, sets) = pintail_sql::with_parse_mode(mode, || run(&fixture, sql));
                (rows, sets)
            };
            let (answer, sets) = asked(&of(""));
            // A condition that draws has no form.
            let (plain, none) = asked(&of("AND RAND() >= 0"));
            assert_eq!(answer, plain, "{item}");
            assert_eq!((sets, none), (1, 0), "{item}");
            assert_eq!(
                answer.len(),
                220,
                "outer rows without a match are among them"
            );
        }
    }
}

/// The values over no rows are charged at what each of them holds. Where they
/// do not fit into the statement's memory, the form is given up and its
/// charge returned: the rows are then answered alone, until their answers
/// fill the memory in turn.
#[test]
fn outer_values_over_no_rows_are_charged() {
    let fixture = fixture(220);
    let of = |length: u32| {
        format!(
            "SELECT COUNT(*) FROM parcels p WHERE LENGTH((SELECT CONCAT(COUNT(*), \
             RPAD('x', IF(p.id = 1, 1, {length}), 'x')) FROM scans s \
             WHERE s.parcel_id = p.id AND s.id > 5000)) > 2"
        )
    };
    let (rows, taken, sets) = run(&fixture, &of(100));
    assert_eq!((rows, sets), (vec![vec!["219".to_owned()]], 1));
    assert!(taken <= 221, "{taken} values were taken");
    // 328 MB against a limit of 256 MiB.
    let before = dependent_subquery_executions();
    let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run(&fixture, &of(1_500_000))
    }))
    .expect_err("the values do not fit");
    let message = refused.downcast_ref::<String>().expect("a message");
    assert!(message.contains("memory limit exceeded"), "{message}");
    // About 160 values fit, once for the form and once more for the rows.
    let taken = dependent_subquery_executions() - before;
    assert!(taken > 280, "{taken} values were taken");
}

/// `COUNT(*)` over no rows is a row, so an EXISTS of it holds for every pair
/// of an outer join.
#[test]
fn an_exists_of_an_aggregate_in_an_outer_join_always_holds() {
    let fixture = fixture(6);
    let sql = "SELECT p.id, z.id FROM parcels p LEFT JOIN zones z ON z.id = p.id AND EXISTS \
               (SELECT COUNT(*) FROM scans s WHERE s.parcel_id = p.id AND s.zone_id = z.open) \
               ORDER BY p.id";
    let zones = run(&fixture, sql)
        .0
        .into_iter()
        .map(|row| row[1].clone())
        .collect::<Vec<_>>();
    assert_eq!(zones, ["1", "2", "3", "4", "NULL", "NULL"]);
}
