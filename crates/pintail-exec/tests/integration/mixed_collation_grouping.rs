//! Grouping keys of two text collations is answerable: grouping never
//! compares one key column AGAINST another, so each key folds under its own
//! rules - exactly as a sort orders each key by its own collation. Reported
//! by a customer whose staging schema groups a `general_ci` column next to a
//! `0900_ai_ci` one; Pintail refused the query outright.
//!
//! The fixture makes the two collations' rules pull apart: `general_ci`
//! PAD SPACE folds `'red'` and `'red '` together, while `0900_ai_ci` is
//! NO PAD and keeps `'ann'` and `'ann '` distinct - in the same query.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const GENERAL_CI: &str = "utf8mb4_general_ci";
const AI_CI: &str = "utf8mb4_0900_ai_ci";

/// (id, ci, ai, depot, n). Folds: `ci` under `general_ci` gives red x3 and
/// blue x2; `ai` under `0900_ai_ci` gives Ann x2, 'ann ' x1, Bob x2.
const ROWS: [(u64, &str, &str, u64, i64); 5] = [
    (1, "red", "Ann", 1, 10),
    (2, "RED", "ann", 1, 5),
    (3, "red ", "ann ", 1, 1),
    (4, "blue", "Bob", 2, 2),
    (5, "BLUE", "bob", 2, 4),
];

fn items_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "ci", DataType::Utf8, true).with_collation(Some(GENERAL_CI.to_owned())),
            Column::new(3, "ai", DataType::Utf8, true).with_collation(Some(AI_CI.to_owned())),
            Column::new(4, "depot", DataType::UInt64, false),
            Column::new(5, "n", DataType::Int64, false),
            Column::new(6, "placed", DataType::DateTime64 { fsp: 0 }, false),
            Column::new(
                7,
                "amt",
                DataType::Decimal {
                    precision: 12,
                    scale: 2,
                },
                false,
            ),
        ],
    )
    .expect("schema")
}

fn depots_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "label", DataType::Utf8, true)
                .with_collation(Some(GENERAL_CI.to_owned())),
            Column::new(3, "code", DataType::Utf8, true)
                .with_collation(Some("utf8mb4_bin".to_owned())),
        ],
    )
    .expect("schema")
}

fn item_row(id: u64, ci: &str, ai: &str, depot: u64, n: i64) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
        vec![
            Value::UInt64(id),
            Value::Utf8(ci.to_owned()),
            Value::Utf8(ai.to_owned()),
            Value::UInt64(depot),
            Value::Int64(n),
            Value::Utf8(format!("2026-01-{id:02} 10:00:00")),
            Value::Utf8(format!("{n}.25")),
        ],
        id,
        false,
    )
}

fn depot_row(id: u64, label: &str, code: &str) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
        vec![
            Value::UInt64(id),
            Value::Utf8(label.to_owned()),
            Value::Utf8(code.to_owned()),
        ],
        id,
        false,
    )
}

fn render(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::Utf8(text) | Value::Enum { label: text, .. } => text.clone(),
        Value::UInt64(number) => number.to_string(),
        Value::Int64(number) => number.to_string(),
        other => format!("{other:?}"),
    }
}

fn run(sql: &str) -> Vec<Vec<String>> {
    let items_dir = tempfile::tempdir().expect("temporary items table");
    let mut items = TableStore::open(items_dir.path(), items_schema(), StoreOptions::default())
        .expect("open items");
    items
        .bulk_ingest_snapshot(
            ROWS.iter()
                .map(|(id, ci, ai, depot, n)| item_row(*id, ci, ai, *depot, *n))
                .collect(),
        )
        .expect("bulk items");
    let depots_dir = tempfile::tempdir().expect("temporary depots table");
    let mut depots = TableStore::open(depots_dir.path(), depots_schema(), StoreOptions::default())
        .expect("open depots");
    depots
        .bulk_ingest_snapshot(vec![
            depot_row(1, "North", "RED"),
            depot_row(2, "SOUTH", "blue"),
        ])
        .expect("bulk depots");

    let items_snapshot = items.snapshot();
    let depots_snapshot = depots.snapshot();
    let database_id = DatabaseId::new(15);
    let items_id = TableId::new(17);
    let depots_id = TableId::new(18);
    let database = DatabaseEntry::new(
        database_id,
        "app",
        [
            TableEntry::new(
                items_id,
                "items",
                items_schema(),
                TableStatistics::with_row_count(ROWS.len() as u64),
            )
            .expect("items entry"),
            TableEntry::new(
                depots_id,
                "depots",
                depots_schema(),
                TableStatistics::with_row_count(2),
            )
            .expect("depots entry"),
        ],
    )
    .expect("database entry");
    let catalog = CatalogSnapshot::new([database]).expect("catalog");
    let provider = SnapshotScanProvider::new([
        (database_id, items_id, &items_snapshot),
        (database_id, depots_id, &depots_snapshot),
    ])
    .expect("provider");

    let statement = parse_statement(sql).expect("parse query");
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&statement)
        .expect("bind query");
    let physical = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("physical plan");
    let mut execution =
        Execution::start(physical, &provider, 64 * 1024 * 1024, Collation::default())
            .expect("start execution");
    let mut rows = Vec::new();
    while let Some(batch) = execution
        .next_batch()
        .unwrap_or_else(|error| panic!("pull batch for {sql}: {error}"))
    {
        let columns = batch.columns().len();
        for row in batch.selection().selected_rows() {
            let mut values = Vec::with_capacity(columns);
            for column in 0..columns {
                let value = batch
                    .column(column)
                    .and_then(|column| column.value(row))
                    .cloned()
                    .expect("selected value");
                values.push(render(&value));
            }
            rows.push(values);
        }
    }
    rows
}

#[test]
fn v1_grouping_a_general_ci_key_next_to_an_ai_ci_key_answers() {
    // The customer's blocker shape. Each key folds by its own collation:
    // general_ci merges red/RED/'red ' and blue/BLUE; 0900_ai_ci merges
    // Ann/ann but keeps 'ann ' its own group (NO PAD).
    let rows = run("SELECT ci, ai, COUNT(*) AS c FROM items GROUP BY ci, ai ORDER BY ci, ai");
    assert_eq!(
        rows,
        [
            ["blue", "Bob", "2"],
            ["red", "Ann", "2"],
            ["red ", "ann ", "1"]
        ]
    );
}

#[test]
fn v2_the_key_order_reversed_answers_the_same_groups() {
    let rows = run("SELECT ai, ci, COUNT(*) AS c FROM items GROUP BY ai, ci ORDER BY ai, ci");
    assert_eq!(
        rows,
        [
            ["Ann", "red", "2"],
            ["ann ", "red ", "1"],
            ["Bob", "blue", "2"]
        ]
    );
}

#[test]
fn v3_an_aggregate_over_mixed_keys_sums_within_each_fold() {
    let rows = run("SELECT ci, ai, SUM(n) AS total FROM items GROUP BY ci, ai ORDER BY ci, ai");
    assert_eq!(
        rows,
        [
            ["blue", "Bob", "6"],
            ["red", "Ann", "15"],
            ["red ", "ann ", "1"],
        ]
    );
}

#[test]
fn v4_grouping_the_general_ci_key_alone_still_pads_and_folds_case() {
    let rows = run("SELECT ci, COUNT(*) AS c FROM items GROUP BY ci ORDER BY ci");
    assert_eq!(rows, [["blue", "2"], ["red", "3"]]);
}

#[test]
fn v5_grouping_the_ai_ci_key_alone_keeps_no_pad_semantics() {
    let rows = run("SELECT ai, COUNT(*) AS c FROM items GROUP BY ai ORDER BY ai");
    assert_eq!(rows, [["Ann", "2"], ["ann ", "1"], ["Bob", "2"]]);
}

#[test]
fn v6_a_numeric_key_rides_along_with_the_mixed_pair() {
    let rows = run("SELECT depot, ci, ai, COUNT(*) AS c FROM items \
         GROUP BY depot, ci, ai ORDER BY depot, ci, ai");
    assert_eq!(
        rows,
        [
            ["1", "red", "Ann", "2"],
            ["1", "red ", "ann ", "1"],
            ["2", "blue", "Bob", "2"],
        ]
    );
}

#[test]
fn v7_the_customer_shape_join_then_group_by_both_sides_names() {
    // JOIN Depot then GROUP BY s.crewName, sc.depotName, verbatim in
    // miniature: one key from each table, different collations.
    let rows = run("SELECT s.label, i.ai, COUNT(*) AS c FROM items i \
         JOIN depots s ON s.id = i.depot \
         GROUP BY s.label, i.ai ORDER BY s.label, i.ai");
    assert_eq!(
        rows,
        [
            ["North", "Ann", "2"],
            ["North", "ann ", "1"],
            ["SOUTH", "Bob", "2"],
        ]
    );
}

#[test]
fn v8_distinct_over_the_mixed_pair_folds_each_side_by_its_own_rules() {
    let rows = run("SELECT DISTINCT ci, ai FROM items ORDER BY ci, ai");
    assert_eq!(rows, [["blue", "Bob"], ["red", "Ann"], ["red ", "ann "]]);
}

#[test]
fn v9_having_filters_the_mixed_grouping() {
    let rows = run("SELECT ci, ai, COUNT(*) AS c FROM items GROUP BY ci, ai \
         HAVING COUNT(*) > 1 ORDER BY ci, ai");
    assert_eq!(rows, [["blue", "Bob", "2"], ["red", "Ann", "2"]]);
}

#[test]
fn v10_each_collation_keeps_its_own_pad_rule_in_one_query() {
    // The sharpest split: the SAME query must PAD-fold the general_ci key
    // ('red' absorbs 'red ') while NOT pad-folding the 0900 key ('ann '
    // stays distinct from 'ann'). A single shared collation gets one of
    // the two wrong, whichever it picks.
    let rows = run("SELECT COUNT(DISTINCT ci) AS ci_folds, COUNT(*) AS total FROM items");
    assert_eq!(rows, [["2", "5"]]);
    let rows = run("SELECT COUNT(DISTINCT ai) AS ai_folds FROM items");
    assert_eq!(rows, [["3"]]);
}

#[test]
fn v11_a_join_grouped_on_one_general_ci_key_pad_folds() {
    // The #258 shape in miniature: GROUP BY a single general_ci key over an
    // inner join. 'red', 'RED' and 'red ' are one group under PAD SPACE +
    // case folding; the failing path split 'red ' out and lost the others.
    let rows = run(
        "SELECT i.ci, COUNT(*) AS c, MIN(s.id) AS first_depot FROM items i \
         JOIN depots s ON s.id = i.depot \
         GROUP BY i.ci ORDER BY i.ci",
    );
    assert_eq!(rows, [["blue", "2", "2"], ["red", "3", "1"]]);
}

#[test]
fn v12_a_join_grouped_on_the_build_sides_general_ci_key_pad_folds() {
    // Same fold with the key on the BUILD side, which routes through the
    // fused inner-join aggregate - the path oracle case #258 fails on.
    let rows = run(
        "SELECT i.ci, COUNT(*) AS c, MIN(s.id) AS first_depot FROM depots s \
         JOIN items i ON i.depot = s.id \
         GROUP BY i.ci ORDER BY i.ci",
    );
    assert_eq!(rows, [["blue", "2", "2"], ["red", "3", "1"]]);
}

#[test]
fn v13_two_pass_lanes_over_a_join_keep_the_general_ci_fold() {
    // The exact #258 oracle shape: MIN(datetime) + MAX(decimal) route the
    // single general_ci key through the streaming two-pass lanes over a
    // JOIN output. The fold must still PAD/case-merge red/RED/'red '.
    let rows = run("SELECT i.ci, MIN(i.placed), MAX(i.amt) FROM depots s \
         JOIN items i ON i.depot = s.id \
         GROUP BY i.ci ORDER BY MIN(i.placed), MAX(i.amt)");
    assert_eq!(
        rows,
        [
            ["red", "2026-01-01 10:00:00", "10.25"],
            ["blue", "2026-01-04 10:00:00", "4.25"],
        ]
    );
}

/// `CROSS JOIN .. ON` is an inner join. The condition was dropped, and the
/// join answered with every pair.
#[test]
fn a_cross_join_with_a_condition_keeps_the_pairs_it_accepts() {
    let expected = [["1", "1"], ["1", "2"], ["1", "3"], ["2", "4"], ["2", "5"]];
    for from in [
        "depots d CROSS JOIN items i ON i.depot = d.id",
        "depots d CROSS JOIN (SELECT * FROM items) i ON i.depot = d.id",
        "depots d CROSS JOIN depots e ON e.id = d.id CROSS JOIN items i ON i.depot = e.id",
        "depots d CROSS JOIN items i ON i.depot = d.id \
         AND i.id IN (SELECT x.id FROM items x WHERE x.depot = d.id)",
        "depots d STRAIGHT_JOIN items i ON i.depot = d.id",
        "depots d INNER JOIN items i WHERE i.depot = d.id",
    ] {
        assert_eq!(
            run(&format!(
                "SELECT d.id, i.id FROM {from} ORDER BY d.id, i.id"
            )),
            expected,
            "{from}"
        );
    }
    assert_eq!(
        run("SELECT d.id, e.label FROM depots d CROSS JOIN depots e USING (id) ORDER BY d.id"),
        [["1", "North"], ["2", "SOUTH"]]
    );
    assert_eq!(
        run("SELECT d.id, i.id FROM depots d CROSS JOIN items i").len(),
        10
    );
}

/// Text compared with a number is equal in larger sets than DISTINCT makes
/// of it. An outer join whose membership was joined on such pairs answered
/// one row once per spelling.
#[test]
fn a_membership_compared_with_a_number_matches_a_row_once() {
    for membership in [
        "i.depot IN (SELECT x.depot FROM items x WHERE x.ai = d.id - d.id)",
        "EXISTS (SELECT 1 FROM items x WHERE x.depot = i.depot AND x.ai = d.id - d.id)",
    ] {
        assert_eq!(
            run(&format!(
                "SELECT d.id, i.id FROM depots d LEFT JOIN items i ON i.depot = d.id \
                 AND {membership} ORDER BY d.id, i.id"
            )),
            [["1", "1"], ["1", "2"], ["1", "3"], ["2", "4"], ["2", "5"]],
            "{membership}"
        );
    }
}

/// Bytes compared with a number are equal in larger sets than grouping
/// makes of them: '01' and '001' are both 1. An aggregate grouped by the
/// bytes and joined on the number came back once for each.
#[test]
fn bytes_compared_with_a_number_answer_one_row() {
    let bytes = "(SELECT id, CAST(IF(id < 3, CONCAT(REPEAT('0', id), '1'), '7') AS BINARY) AS vb \
                 FROM items)";
    assert_eq!(
        run(&format!(
            "SELECT d.id, (SELECT COUNT(*) FROM {bytes} i WHERE i.vb = d.id) FROM depots d \
             ORDER BY d.id"
        )),
        [["1", "2"], ["2", "0"]]
    );
}
