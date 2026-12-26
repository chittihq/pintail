//! What a bare name means does not depend on how a subquery is answered. The
//! set-at-a-time form puts the outer rows into the FROM clause and moves
//! conditions between joins, so a name that a second table and the outer row
//! both answer to could come to mean the other. The answers are `MySQL`
//! 8.4's.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

/// A table of whole numbers whose first column is its key.
type Table = (&'static str, &'static [&'static str], Vec<Vec<i64>>);

fn eight(row: impl Fn(i64) -> Vec<i64>) -> Vec<Vec<i64>> {
    (1..=8).map(row).collect()
}

fn tables() -> Vec<Table> {
    vec![
        (
            "l",
            &["id", "k", "b", "late", "alone"],
            eight(|id| vec![id, id, 100, 7, 7]),
        ),
        ("t", &["id", "k", "x"], vec![vec![1, 1, 7], vec![2, 2, 7]]),
        (
            "u",
            &["id", "t_id", "b", "y", "day"],
            vec![vec![1, 1, 7, 1, 5], vec![2, 2, 8, 1, 5]],
        ),
        (
            "w",
            &["id", "u_id", "late"],
            vec![vec![1, 1, 8], vec![2, 2, 7]],
        ),
        // Its columns are those of `u`.
        ("v", &["id", "b"], vec![vec![1, 7], vec![2, 8]]),
    ]
}

fn run(sql: &str) -> Result<String, String> {
    let database = DatabaseId::new(1);
    let directory = tempfile::tempdir().expect("directory");
    let mut stores = Vec::new();
    for (index, (name, columns, rows)) in tables().into_iter().enumerate() {
        let schema = TableSchema::new(
            1,
            columns
                .iter()
                .enumerate()
                .map(|(at, column)| {
                    let id = u32::try_from(at + 1).expect("id");
                    Column::new(id, *column, DataType::Int64, false)
                })
                .collect(),
        )
        .expect("schema");
        let mut store = TableStore::open(
            directory.path().join(name),
            schema.clone(),
            StoreOptions::default(),
        )
        .expect("store");
        let count = rows.len() as u64;
        store
            .ingest(
                rows.into_iter()
                    .enumerate()
                    .map(|(at, row)| {
                        StoredRow::new(
                            PrimaryKey::new(vec![KeyPart::Int64(row[0])]).expect("key"),
                            row.into_iter().map(Value::Int64).collect(),
                            at as u64 + 1,
                            false,
                        )
                    })
                    .collect(),
            )
            .expect("rows");
        let table = TableId::new(index as u64 + 1);
        let entry = TableEntry::new(table, name, schema, TableStatistics::with_row_count(count))
            .expect("entry");
        stores.push((table, entry, store.snapshot()));
    }
    let catalog = CatalogSnapshot::new([DatabaseEntry::new(
        database,
        "app",
        stores.iter().map(|(_, entry, _)| entry.clone()),
    )
    .expect("database")])
    .expect("catalog");
    let provider = SnapshotScanProvider::new(
        stores
            .iter()
            .map(|(table, _, rows)| (database, *table, rows)),
    )
    .expect("provider");
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&parse_statement(sql).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    let plan = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .map_err(|error| error.to_string())?;
    let mut execution = Execution::start(plan, &provider, 64 << 20, Collation::default())
        .map_err(|error| error.to_string())?;
    let mut rows = Vec::new();
    while let Some(batch) = execution.next_batch().map_err(|error| error.to_string())? {
        for row in batch.selection().selected_rows() {
            rows.push(
                batch
                    .columns()
                    .iter()
                    .map(|column| match column.value(row).expect("value") {
                        Value::Null => "NULL".to_owned(),
                        Value::Int64(value) => value.to_string(),
                        Value::UInt64(value) => value.to_string(),
                        Value::Boolean(value) => u8::from(*value).to_string(),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
    }
    Ok(rows.join(" "))
}

/// Asks each statement, says whether a form is to answer it, and which
/// answers are others. That a form did not is not looked at: the count is
/// the process's, and tests beside this one add to it.
fn answers(cases: &[(&str, bool, &str)]) {
    let wrong = cases
        .iter()
        .filter_map(|(sql, by_form, expected)| {
            let before = pintail_exec::dependent_set_executions();
            let answer = run(sql);
            let formed = pintail_exec::dependent_set_executions() > before;
            (answer.as_deref() != Ok(*expected) || *by_form && !formed)
                .then(|| format!("{sql}\n  {answer:?}, by its form: {formed}"))
        })
        .collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const ONE: &str = "1,1 2,0 3,0 4,0 5,0 6,0 7,0 8,0";
const TWO: &str = "1,1 2,1 3,0 4,0 5,0 6,0 7,0 8,0";

/// `b` is a column of the second inner table and of the outer row.
const INNER: &str = "FROM t JOIN u ON u.t_id = t.id WHERE t.k = l.k AND t.x = b AND u.y < l.b";

fn count(from: &str) -> String {
    format!("SELECT l.id, (SELECT COUNT(*) {from}) FROM l ORDER BY 1")
}

#[test]
fn a_bare_name_is_the_nearest_tables_column() {
    let nulls = "2,NULL 3,NULL 4,NULL 5,NULL 6,NULL 7,NULL 8,NULL";
    answers(&[
        (&count(INNER), true, ONE),
        (
            &format!("SELECT l.id, EXISTS (SELECT 1 {INNER}) FROM l ORDER BY 1"),
            true,
            ONE,
        ),
        (
            &format!("SELECT l.id FROM l WHERE 1 IN (SELECT u.y {INNER}) ORDER BY 1"),
            true,
            "1",
        ),
        (
            &format!("SELECT l.id, (SELECT u.y {INNER} ORDER BY u.y LIMIT 1) FROM l ORDER BY 1"),
            true,
            &format!("1,1 {nulls}"),
        ),
        // In any case the names are written in.
        (
            &count(&INNER.replace("t.x = b", "X = B").replace("u.y", "Y")),
            true,
            ONE,
        ),
    ]);
}

#[test]
fn a_bare_name_is_one_of_whatever_kind_of_table() {
    let of = |tables: &str| {
        count(&format!(
            "FROM {tables} WHERE t.k = l.k AND x = b AND y < l.b"
        ))
    };
    answers(&[
        (&of("t JOIN u USING (id)"), true, ONE),
        (
            &format!(
                "WITH c AS (SELECT t_id, b, y FROM u) {}",
                of("t JOIN c ON t_id = t.id")
            ),
            true,
            ONE,
        ),
        (
            &of("t JOIN (SELECT t_id, b, y FROM u) d ON t_id = t.id"),
            true,
            ONE,
        ),
        (
            &of("t JOIN (u JOIN w ON u_id = u.id) ON t_id = t.id"),
            true,
            ONE,
        ),
        (&of("t LEFT JOIN u ON t_id = t.id AND b = 7"), true, ONE),
        // Columns are paired by their names, whichever there are.
        (&of("t NATURAL JOIN u"), false, ONE),
        // The merged column is no one table's.
        (
            &count("FROM t JOIN u USING (id) WHERE t.k = l.k AND id > 0 AND x = b AND y < l.b"),
            true,
            ONE,
        ),
        (
            &count(
                "FROM t JOIN u USING (id) WHERE t.k = l.k AND id > 0 AND x = b AND y < l.id + 9",
            ),
            false,
            ONE,
        ),
    ]);
}

/// A condition of a join sees the tables up to there, and then the outer
/// row: `late` is the outer row's in it, though a later table has one too.
#[test]
fn a_bare_name_in_a_join_is_not_of_a_later_table() {
    answers(&[
        (
            &count(
                "FROM t JOIN u ON u.t_id = t.id AND t.x = late JOIN w ON w.u_id = u.id \
                 WHERE t.k = l.k AND l.late > 0",
            ),
            false,
            TWO,
        ),
        (
            &count(
                "FROM t JOIN u ON t_id = t.id AND x = 7 JOIN w ON u_id = u.id AND w.late > y \
                 WHERE t.k = l.k AND b < l.b",
            ),
            true,
            TWO,
        ),
        // Only the outer row has it, read by the form or not.
        (
            &count("FROM t JOIN u ON t_id = t.id WHERE t.k = l.k AND x = alone AND y < l.b"),
            false,
            TWO,
        ),
        (
            &count("FROM t JOIN u ON t_id = t.id WHERE t.k = l.k AND x = alone AND y < l.alone"),
            true,
            TWO,
        ),
        // Inside a subquery of its own.
        (
            &count(
                "FROM t JOIN u ON t_id = t.id WHERE t.k = l.k AND y < l.b AND \
                 x IN (SELECT w.late - 1 FROM w WHERE w.u_id = u.id AND w.late > b - 1)",
            ),
            false,
            ONE,
        ),
    ]);
}

/// ORDER BY looks into the select list first.
#[test]
fn a_bare_key_is_the_select_item_called_so() {
    let nulls = "3,NULL 4,NULL 5,NULL 6,NULL 7,NULL 8,NULL";
    let first = |select: &str, key: &str| {
        format!(
            "SELECT l.id, (SELECT {select} FROM t JOIN u ON t_id = t.id WHERE t.k = l.k \
             AND u.b < l.b ORDER BY {key} LIMIT 1) FROM l ORDER BY 1"
        )
    };
    answers(&[
        (&first("y AS b", "b"), true, &format!("1,1 2,1 {nulls}")),
        (&first("y", "b DESC"), true, &format!("1,1 2,1 {nulls}")),
    ]);
}

/// A unit or a type is a keyword, whatever columns there are.
#[test]
fn a_keyword_argument_is_no_column() {
    let days = "'2024-01-01', '2024-01-08'";
    answers(&[(
        &count(&format!(
            "FROM t JOIN u ON t_id = t.id AND TIMESTAMPDIFF(DAY, {days}) = 7 WHERE t.k = l.k \
             AND TIMESTAMPDIFF(DAY, {days}) = x AND TIMESTAMPADD(DAY, y, '2024-01-01') > '2024' \
             AND y < l.b"
        )),
        true,
        TWO,
    )]);
}

/// A column of the outer row is one value for all rows of the subquery and
/// sorts by nothing, also where a select item has its name; in an expression
/// it is what it is.
#[test]
fn a_key_that_is_the_outer_rows_sorts_by_nothing() {
    let of = |select: &str, from: &str, rest: &str| {
        format!("SELECT l.id, (SELECT {select} FROM {from} {rest} LIMIT 1) FROM l ORDER BY 1")
    };
    let all = |value: &str| {
        (1..=8)
            .map(|id| format!("{id},{value}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (first, last) = (all("-1"), all("-2"));
    let joined = "t JOIN u ON t_id = t.id";
    answers(&[
        (
            &of("-u.id AS k", "u", "WHERE y < l.b ORDER BY l.k, u.id"),
            false,
            &first,
        ),
        (
            &of("-u.id AS k", "u", "WHERE y < l.b ORDER BY (l.k) DESC, u.id"),
            false,
            &first,
        ),
        (
            &of("-u.id AS k", joined, "WHERE y < l.b ORDER BY l.k, u.id"),
            false,
            &first,
        ),
        (
            &of("-u.id", "u", "WHERE y < l.b ORDER BY alone, u.id"),
            false,
            &first,
        ),
        (
            &of("-u.id AS alone", "u", "WHERE y < l.b ORDER BY alone, u.id"),
            false,
            &last,
        ),
        (
            &of("-u.id", "u", "WHERE y < l.b ORDER BY u.id * l.k DESC"),
            false,
            &last,
        ),
        (
            &of("-u.id", "u", "WHERE y < l.b ORDER BY alone - u.id"),
            false,
            &last,
        ),
        (
            &of(
                "-u.id",
                "u",
                "WHERE y < l.b GROUP BY u.id ORDER BY l.k, u.id",
            ),
            false,
            &first,
        ),
        (
            &of(
                "-u.id",
                "u",
                "WHERE y < l.b GROUP BY u.id ORDER BY MAX(u.b) * l.k DESC",
            ),
            false,
            &last,
        ),
        (
            &of(
                "DISTINCT -u.id AS k",
                "u",
                "WHERE y < l.b ORDER BY l.b, k DESC",
            ),
            false,
            &first,
        ),
        (
            "SELECT l.id, (SELECT -u.id AS late FROM t JOIN u ON t_id = t.id WHERE t.k = l.k \
             ORDER BY l.late, u.id LIMIT 1) FROM l ORDER BY 1",
            true,
            "1,-1 2,-2 3,NULL 4,NULL 5,NULL 6,NULL 7,NULL 8,NULL",
        ),
    ]);
}

/// A table that does not bind alone may have a column of any name, so a name
/// beside it is not written with the one other table that has it: a join
/// may merge the two.
#[test]
fn a_name_beside_a_table_of_unknown_columns_is_left_alone() {
    let nulls = "2,NULL 3,NULL 4,NULL 5,NULL 6,NULL 7,NULL 8,NULL";
    let none = "2,0 3,0 4,0 5,0 6,0 7,0 8,0";
    for unknown in [
        "JOIN LATERAL (SELECT t.x AS y) d ON 1 = 1",
        "JOIN JSON_TABLE(CONCAT('[', t.x, ']'), '$[*]' COLUMNS (y INT PATH '$')) d ON 1 = 1",
    ] {
        // No row of `u` has a `y` of 7, and it is the first table's that counts.
        for merged in [
            "LEFT JOIN u USING (y)",
            "NATURAL LEFT JOIN (SELECT y FROM u) n",
        ] {
            let inner = format!("FROM t {unknown} {merged} WHERE t.k = l.k AND t.k = 1 AND y = 7");
            answers(&[
                (&count(&inner), false, &format!("1,1 {none}")),
                (
                    &format!("SELECT l.id, (SELECT MAX(y) {inner}) FROM l ORDER BY 1"),
                    false,
                    &format!("1,7 {nulls}"),
                ),
                (
                    &format!(
                        "SELECT l.id, (SELECT y {inner} ORDER BY y LIMIT 1) FROM l ORDER BY 1"
                    ),
                    false,
                    &format!("1,7 {nulls}"),
                ),
                (
                    &format!("SELECT l.id FROM l WHERE EXISTS (SELECT 1 {inner}) ORDER BY 1"),
                    false,
                    "1",
                ),
            ]);
        }
    }
}

/// A key of a set operation is no column of the outer row, whatever its first
/// branch is: `MySQL` refuses it (1250).
#[test]
fn a_set_operation_is_not_sorted_by_the_outer_row() {
    let mut answered = Vec::new();
    for first in [
        "SELECT u.id FROM u",
        "SELECT u.id FROM u GROUP BY u.id",
        "SELECT MAX(u.id) FROM u",
    ] {
        for operation in ["EXCEPT", "INTERSECT", "UNION", "UNION ALL"] {
            for (rest, key) in [
                ("", "l.k"),
                ("WHERE v.id > 5", "l.k"),
                ("", "l.k + 1"),
                ("", "l.k * (SELECT MAX(w.id) FROM w)"),
            ] {
                let sql = format!(
                    "SELECT l.id, ({first} {operation} SELECT v.id FROM v {rest} \
                     ORDER BY {key} LIMIT 1) FROM l ORDER BY 1"
                );
                if let Ok(answer) = run(&sql) {
                    answered.push(format!("{sql}\n  {answer}"));
                }
            }
        }
    }
    assert!(answered.is_empty(), "{}", answered.join("\n"));
}

/// A subquery in the ORDER BY clause does not change what the names beside it
/// mean: a column of the subquery's tables, then an alias, then a column of
/// the outer row.
#[test]
fn an_alias_beside_a_subquery_in_a_key_is_the_alias() {
    const MOST: &str = "(SELECT MAX(w.id) FROM w)";
    let of = |select: &str, rest: &str| {
        format!(
            "SELECT l.id, (SELECT {select} FROM u WHERE y < l.b {rest} LIMIT 1) FROM l ORDER BY 1"
        )
    };
    let all = |value: &str| {
        (1..=8)
            .map(|id| format!("{id},{value}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (first, last) = (all("-1"), all("-2"));
    for (select, rest, expected) in [
        ("-u.id AS k", format!("ORDER BY k * {MOST}"), &last),
        ("-u.id AS k", format!("ORDER BY k * {MOST} DESC"), &first),
        ("-u.id AS k", format!("ORDER BY k + 0, {MOST}"), &last),
        ("-u.id AS k", format!("ORDER BY l.k * {MOST}, k"), &last),
        // `b` is a column of `u` as well.
        ("-u.id AS b", format!("ORDER BY b * {MOST}"), &first),
        // No alias, so the outer row's: every key is the same.
        ("-u.id", format!("ORDER BY k * {MOST}, u.id DESC"), &last),
        (
            "-MAX(u.id) AS k",
            format!("GROUP BY u.b ORDER BY k * {MOST}"),
            &last,
        ),
        (
            "-u.id AS k",
            format!("GROUP BY u.id ORDER BY k * {MOST} DESC"),
            &first,
        ),
    ] {
        answers(&[(&of(select, &rest), false, expected)]);
    }
    answers(&[
        (
            &format!("SELECT -id AS k FROM u ORDER BY k * {MOST}"),
            false,
            "-2 -1",
        ),
        (
            &format!("SELECT -MAX(id) AS k FROM u GROUP BY b ORDER BY k * {MOST}"),
            false,
            "-2 -1",
        ),
    ]);
}

/// The unit of a call is a word, whatever is called by it.
#[test]
fn a_unit_in_having_and_order_by_is_no_alias_and_no_key() {
    const DAYS: &str = "TIMESTAMPDIFF(DAY, '2024-01-01', '2024-01-03')";
    answers(&[
        (
            &format!("SELECT day, COUNT(*) FROM u GROUP BY day HAVING MAX({DAYS}) < day"),
            false,
            "5,2",
        ),
        (
            &format!("SELECT day, MAX(id) FROM u GROUP BY day ORDER BY MAX({DAYS}) + day"),
            false,
            "5,2",
        ),
        (
            &format!("SELECT id AS day FROM u HAVING {DAYS} = day"),
            false,
            "2",
        ),
        (
            "SELECT id AS month FROM u HAVING \
             TIMESTAMPADD(MONTH, month, '2024-01-01') = '2024-03-01'",
            false,
            "2",
        ),
        (
            "SELECT id AS date FROM u ORDER BY GET_FORMAT(DATE, 'EUR'), date DESC",
            false,
            "2 1",
        ),
    ]);
}

/// A column that joined tables have in common is of neither, wherever in
/// the FROM clause they are joined.
#[test]
fn a_merged_name_is_not_the_outer_rows() {
    let nulls = "2,NULL 3,NULL 4,NULL 5,NULL 6,NULL 7,NULL 8,NULL";
    for joined in [
        "t JOIN (u JOIN v USING (b)) ON u.t_id = t.id",
        "t JOIN (u NATURAL JOIN v) ON u.t_id = t.id",
        "t JOIN (w JOIN (u JOIN v USING (b)) ON u_id = u.id) ON u.t_id = t.id",
        "t JOIN ((u JOIN v USING (b)) JOIN w ON u_id = u.id) ON u.t_id = t.id",
        "t JOIN u ON u.t_id = t.id JOIN v USING (b)",
    ] {
        let inner = format!("FROM {joined} WHERE t.k = l.k AND b = 7 AND u.y < l.b");
        answers(&[
            (&count(&inner), false, ONE),
            (
                &format!("SELECT l.id, EXISTS (SELECT 1 {inner}) FROM l ORDER BY 1"),
                false,
                ONE,
            ),
            (
                &format!("SELECT l.id FROM l WHERE 1 IN (SELECT u.y {inner}) ORDER BY 1"),
                false,
                "1",
            ),
            (
                &format!(
                    "SELECT l.id, (SELECT u.y {inner} ORDER BY u.y LIMIT 1) FROM l ORDER BY 1"
                ),
                false,
                &format!("1,1 {nulls}"),
            ),
            (
                &format!("SELECT l.id, (SELECT MAX(b) {inner}) FROM l ORDER BY 1"),
                false,
                &format!("1,7 {nulls}"),
            ),
        ]);
    }
}
