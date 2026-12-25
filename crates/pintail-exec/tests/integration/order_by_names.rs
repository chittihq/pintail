//! What a name in ORDER BY means when a column and a select alias share it.
//!
//! `MySQL` 8.4 answers every statement here as expected below. A name
//! standing alone is the alias. A qualified name is the source column, and so
//! is a name inside an expression when some column has it. Sorting by the
//! alias instead gave the right rows in the wrong order, and with a LIMIT the
//! wrong rows.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

/// (id, zone, weight)
const PARTS: [(u64, i64, i64); 6] = [
    (1, 3, 40),
    (2, 1, 50),
    (3, 2, 10),
    (4, 1, 60),
    (5, 3, 20),
    (6, 3, 30),
];

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "zone", DataType::Int64, false),
            Column::new(3, "weight", DataType::Int64, false),
        ],
    )
    .expect("schema")
}

fn run(sql: &str) -> Vec<Vec<String>> {
    let directory = tempfile::tempdir().expect("directory");
    let mut store =
        TableStore::open(directory.path(), schema(), StoreOptions::default()).expect("store");
    store
        .ingest(
            PARTS
                .iter()
                .map(|(id, zone, weight)| {
                    StoredRow::new(
                        PrimaryKey::new(vec![KeyPart::UInt64(*id)]).expect("key"),
                        vec![
                            Value::UInt64(*id),
                            Value::Int64(*zone),
                            Value::Int64(*weight),
                        ],
                        *id,
                        false,
                    )
                })
                .collect(),
        )
        .expect("rows");
    let snapshot = store.snapshot();
    let (database, table) = (DatabaseId::new(1), TableId::new(1));
    let entry = TableEntry::new(
        table,
        "parts",
        schema(),
        TableStatistics::with_row_count(PARTS.len() as u64),
    )
    .expect("entry")
    .with_key_columns([1])
    .expect("key");
    let catalog =
        CatalogSnapshot::new([DatabaseEntry::new(database, "app", [entry]).expect("database")])
            .expect("catalog");
    let provider = SnapshotScanProvider::new([(database, table, &snapshot)]).expect("provider");
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&parse_statement(sql).expect("parse"))
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    let plan = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plan");
    let mut execution =
        Execution::start(plan, &provider, 64 << 20, Collation::default()).expect("start");
    let mut rows = Vec::new();
    while let Some(batch) = execution.next_batch().expect("batch") {
        for row in batch.selection().selected_rows() {
            rows.push(
                batch
                    .columns()
                    .iter()
                    .map(|column| match column.value(row).expect("value") {
                        Value::UInt64(number) => number.to_string(),
                        Value::Int64(number) => number.to_string(),
                        Value::Utf8(text) => text.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect(),
            );
        }
    }
    rows
}

fn first_column(sql: &str) -> String {
    run(sql)
        .into_iter()
        .map(|row| row[0].clone())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_qualified_name_is_the_column_and_a_bare_one_the_alias() {
    for (order, expected) in [
        ("p.id", "-1 -2 -3"),
        ("app.p.id", "-1 -2 -3"),
        ("`p`.`ID`", "-1 -2 -3"),
        ("p.id DESC", "-6 -5 -4"),
        ("id", "-6 -5 -4"),
        ("`ID`", "-6 -5 -4"),
        ("(id)", "-6 -5 -4"),
        // Inside an expression the column comes first.
        ("id + 0", "-1 -2 -3"),
        ("-id", "-6 -5 -4"),
        ("IFNULL(id, 0)", "-1 -2 -3"),
        ("CASE WHEN id > 3 THEN 0 ELSE 1 END, p.id", "-4 -5 -6"),
        // A key that is not selected at all, beside the alias.
        ("p.weight", "-3 -5 -6"),
        ("weight + id * 0", "-3 -5 -6"),
    ] {
        assert_eq!(
            first_column(&format!(
                "SELECT -p.id AS id FROM parts p ORDER BY {order} LIMIT 3"
            )),
            expected,
            "{order}"
        );
    }
    // An alias no column has is found inside an expression too, beside a
    // name that is both.
    assert_eq!(
        first_column("SELECT -id AS flipped, weight AS id FROM parts ORDER BY flipped + id * 2"),
        "-1 -2 -3 -4 -5 -6"
    );
}

#[test]
fn the_column_orders_a_derived_table_a_window_and_a_subquery() {
    for (sql, expected) in [
        (
            "SELECT d.id FROM (SELECT -p.id AS id FROM parts p ORDER BY p.id LIMIT 2) d ORDER BY d.id",
            "-2 -1",
        ),
        (
            "WITH c AS (SELECT id FROM parts WHERE id < 4) SELECT -c.id AS id FROM c ORDER BY c.id",
            "-1 -2 -3",
        ),
        (
            "SELECT ROW_NUMBER() OVER (ORDER BY weight) AS id FROM parts p ORDER BY p.id",
            "4 5 1 6 2 3",
        ),
        (
            "(SELECT -id AS id FROM parts ORDER BY parts.id LIMIT 2) UNION ALL \
             (SELECT id FROM parts ORDER BY id LIMIT 1)",
            "-1 -2 1",
        ),
        (
            "SELECT (SELECT -p.id AS id FROM parts p WHERE p.zone = o.zone ORDER BY p.id LIMIT 1) \
             FROM parts o ORDER BY o.id",
            "-1 -2 -3 -2 -1 -1",
        ),
    ] {
        assert_eq!(first_column(sql), expected, "{sql}");
    }
}

#[test]
fn a_grouped_query_sorts_by_the_grouping_column_an_alias_hides() {
    for (sql, expected) in [
        (
            "SELECT COUNT(*) AS zone FROM parts p GROUP BY p.zone ORDER BY p.zone",
            "2 1 3",
        ),
        (
            "SELECT COUNT(*) AS zone FROM parts p GROUP BY p.zone ORDER BY zone",
            "1 2 3",
        ),
        // The key determines the weight of its one row.
        (
            "SELECT COUNT(*) * p.id AS weight FROM parts p GROUP BY p.id ORDER BY p.weight",
            "3 5 6 1 2 4",
        ),
        // A name of the select list that is the column stays that output.
        (
            "SELECT p.zone FROM parts p GROUP BY p.zone ORDER BY p.zone DESC",
            "3 2 1",
        ),
    ] {
        assert_eq!(first_column(sql), expected, "{sql}");
    }
}

#[test]
fn a_name_inside_an_aggregate_is_the_column_an_alias_hides() {
    for (sql, expected) in [
        (
            "SELECT SUM(id) AS id FROM parts GROUP BY zone ORDER BY SUM(id) DESC",
            "12 6 3",
        ),
        (
            "SELECT zone, MAX(id) AS id FROM parts GROUP BY zone ORDER BY MAX(id)",
            "2 1 3",
        ),
        (
            "SELECT zone, MAX(id) AS id FROM parts GROUP BY zone HAVING MAX(id) > 3 ORDER BY zone",
            "1 3",
        ),
        // Beside the aggregate, HAVING reads the alias.
        (
            "SELECT zone, SUM(id) AS id FROM parts GROUP BY zone HAVING MAX(id) > 3 AND id > 6 ORDER BY zone",
            "3",
        ),
        ("SELECT MAX(id) AS id FROM parts ORDER BY MAX(id)", "6"),
        // The alias is no aggregate here, and the column is meant all the same.
        (
            "SELECT zone DIV 2 AS weight FROM parts GROUP BY zone DIV 2 ORDER BY SUM(weight)",
            "1 0",
        ),
    ] {
        assert_eq!(first_column(sql), expected, "{sql}");
    }
}

#[test]
fn a_grouped_query_reads_a_name_in_an_expression_as_the_column_it_kept() {
    for (sql, expected) in [
        // The key determines the weight of its one row.
        (
            "SELECT -p.weight AS weight FROM parts p GROUP BY p.id ORDER BY weight + 0",
            "-10 -20 -30 -40 -50 -60",
        ),
        // The count is of no column, and the zone is the key.
        (
            "SELECT COUNT(*) AS n, -p.zone AS zone FROM parts p GROUP BY p.zone ORDER BY zone * 10 - n",
            "2 1 3",
        ),
    ] {
        assert_eq!(first_column(sql), expected, "{sql}");
    }
}

#[test]
fn an_expression_that_is_a_grouping_key_is_that_key() {
    for (sql, expected) in [
        (
            "SELECT -zone AS zone FROM parts GROUP BY -zone ORDER BY -zone",
            "-3 -2 -1",
        ),
        (
            "SELECT -zone AS zone FROM parts p GROUP BY 1 ORDER BY (-`Zone`) DESC",
            "-1 -2 -3",
        ),
        (
            "SELECT DISTINCT -zone AS zone FROM parts GROUP BY -zone ORDER BY -zone",
            "-3 -2 -1",
        ),
        // A key beside the one that is selected.
        (
            "SELECT weight DIV 40 AS weight FROM parts GROUP BY weight DIV 40, weight % 40 \
             ORDER BY weight % 40 DESC, 1 DESC",
            "0 1 0 1 0 1",
        ),
        // A part of the expression.
        (
            "SELECT zone * 2 AS zone FROM parts GROUP BY zone * 2 \
             ORDER BY CASE zone * 2 WHEN 4 THEN 0 ELSE 1 END, zone * 2 + COUNT(*) * 0 DESC",
            "4 6 2",
        ),
        // HAVING reads the alias first, inside an expression too.
        (
            "SELECT -zone AS zone FROM parts GROUP BY -zone HAVING -zone > 1 ORDER BY -zone",
            "-3 -2",
        ),
    ] {
        assert_eq!(first_column(sql), expected, "{sql}");
    }
}

#[test]
fn a_cte_with_a_column_list_counts_no_hidden_sort_key() {
    for (sql, expected) in [
        (
            "WITH c (k) AS (SELECT p.id + 0 AS id FROM parts p ORDER BY p.id LIMIT 2) \
             SELECT k FROM c ORDER BY k",
            "1 2",
        ),
        (
            "WITH c (k) AS (SELECT id FROM parts ORDER BY weight LIMIT 2) SELECT k FROM c ORDER BY k",
            "3 5",
        ),
        (
            "WITH c (n) AS (SELECT COUNT(*) AS zone FROM parts p GROUP BY p.zone \
             ORDER BY p.zone LIMIT 2) SELECT n FROM c ORDER BY n",
            "1 2",
        ),
        (
            "WITH c (k) AS ((SELECT -id AS id FROM parts p ORDER BY p.id LIMIT 2) UNION ALL \
             (SELECT -id AS id FROM parts p ORDER BY p.weight LIMIT 1)) SELECT k FROM c ORDER BY k",
            "-3 -2 -1",
        ),
        (
            "WITH RECURSIVE c (k) AS (SELECT -id AS id FROM parts p ORDER BY p.id LIMIT 2) \
             SELECT k FROM c ORDER BY k",
            "-2 -1",
        ),
        (
            "WITH RECURSIVE c (k) AS ((SELECT -id AS id FROM parts p ORDER BY p.id LIMIT 1) \
             UNION ALL SELECT k + 1 FROM c WHERE k < 1) SELECT k FROM c ORDER BY k",
            "-1 0 1",
        ),
    ] {
        assert_eq!(first_column(sql), expected, "{sql}");
    }
}
