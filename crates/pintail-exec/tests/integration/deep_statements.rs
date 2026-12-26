//! Statements with very many operators answer, or are refused with an
//! error. A stack overflow ends the process and cannot be caught, so each
//! one runs in a process of its own.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const STATEMENT: &str = "PINTAIL_TEST_DEEP_STATEMENT";

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "zone", DataType::Int64, false),
            Column::new(3, "kind", DataType::Utf8, false)
                .with_enum_labels(Some(vec!["whole".to_owned(), "half".to_owned()])),
        ],
    )
    .expect("schema")
}

fn run(sql: &str) -> Result<String, String> {
    let directory = tempfile::tempdir().expect("directory");
    let mut store =
        TableStore::open(directory.path(), schema(), StoreOptions::default()).expect("store");
    store
        .ingest(
            (0..8_u64)
                .map(|id| {
                    StoredRow::new(
                        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                        vec![
                            Value::UInt64(id),
                            Value::Int64(3),
                            Value::Utf8("half".to_owned()),
                        ],
                        id + 1,
                        false,
                    )
                })
                .collect(),
        )
        .expect("rows");
    let snapshot = store.snapshot();
    let (database, table) = (DatabaseId::new(1), TableId::new(1));
    let entry = TableEntry::new(table, "parts", schema(), TableStatistics::with_row_count(8))
        .expect("entry");
    let catalog =
        CatalogSnapshot::new([DatabaseEntry::new(database, "app", [entry]).expect("database")])
            .expect("catalog");
    let provider = SnapshotScanProvider::new([(database, table, &snapshot)]).expect("provider");
    let statement = parse_statement(sql).map_err(|error| error.to_string())?;
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&statement)
        .map_err(|error| error.to_string())?;
    let plan = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .map_err(|error| error.to_string())?;
    let mut execution = Execution::start(plan, &provider, 256 << 20, Collation::default())
        .map_err(|error| error.to_string())?;
    let mut rows = Vec::new();
    while let Some(batch) = execution.next_batch().map_err(|error| error.to_string())? {
        for row in batch.selection().selected_rows() {
            rows.push(format!(
                "{:?}",
                batch.columns()[0].value(row).expect("value")
            ));
        }
    }
    Ok(rows.join(" "))
}

fn chain(count: usize, separator: &str, part: impl Fn(usize) -> String) -> String {
    (0..count).map(part).collect::<Vec<_>>().join(separator)
}

#[allow(clippy::too_many_lines)] // a list
fn statement(case: &str) -> String {
    let count = "SELECT COUNT(*) FROM parts WHERE ";
    match case {
        "or" => count.to_owned() + &chain(5_000, " OR ", |id| format!("id = {}", id + 4)),
        "and" => count.to_owned() + &chain(5_000, " AND ", |id| format!("id <> {}", id + 4)),
        "many" => count.to_owned() + &chain(50_000, " AND ", |id| format!("zone <> {}", id + 100)),
        "mixed" => {
            count.to_owned()
                + &chain(5_000, " OR ", |id| {
                    format!("(id = {} AND zone = 3)", id + 4)
                })
        }
        "unfinished" => {
            count.to_owned() + &chain(50_000, " OR ", |id| format!("id = {id}")) + " OR"
        }
        "plus" => format!("SELECT {}", chain(900_000, " + ", |_| "1".to_owned())),
        "union" => chain(100_000, " UNION ALL ", |_| "SELECT 1".to_owned()),
        "case" => format!(
            "SELECT CASE {} END",
            chain(100_000, " ", |id| format!("WHEN {id} = 7 THEN 1"))
        ),
        // Words that would start a clause name a column after a period.
        "names" => format!("SELECT {} FROM parts t", vec!["t.on"; 200_000].join(" + ")),
        "cases" => format!(
            "SELECT {} FROM parts t",
            vec!["t.case"; 200_000].join(" + ")
        ),
        // AND binds tighter than XOR, so it does not end the chain.
        "xor" => format!("SELECT {}", vec!["1 AND 1"; 90_000].join(" XOR ")),
        "minus" => vec!["SELECT 1 a"; 100_000].join(" MINUS "),
        // Lists that become conditions or queries of their own.
        "rows" => format!(
            "{count}(id, zone) IN ({})",
            chain(50_000, ",", |id| format!("({},3)", id + 4))
        ),
        "strings" => format!(
            "{count}id IN (4,{})",
            chain(50_000, ",", |id| format!("'{}'", id + 5))
        ),
        "values" => format!(
            "SELECT COUNT(*) FROM (VALUES {}) v",
            chain(20_000, ",", |id| format!("ROW({id})"))
        ),
        "distinct" => format!(
            "SELECT COUNT(DISTINCT {}) FROM parts",
            chain(20_000, ",", |id| ["id", "zone"][id % 2].to_owned())
        ),
        "tables" => format!(
            "WITH c0 AS (SELECT 1 AS a){} SELECT a FROM c5000",
            (1..=5_000)
                .map(|id| format!(", c{id} AS (SELECT a FROM c{})", id - 1))
                .collect::<Vec<_>>()
                .concat()
        ),
        // The most of each that is let through.
        "most_plus" => format!(
            "SELECT MAX(id + {}) FROM parts",
            vec!["1"; 3_980].join(" + ")
        ),
        // Every step groups, over the longest CASE and chain of operators.
        "most_tables" => format!(
            "WITH c0 AS (SELECT id + {} AS id, CASE {} ELSE zone END AS zone FROM parts){} \
             SELECT COUNT(*) FROM c1000",
            vec!["1"; 3_900].join(" + "),
            chain(19_000, " ", |id| format!("WHEN id = {} THEN 1", id + 10)),
            (1..=1_000)
                .map(|id| format!(
                    ", c{id} AS (SELECT id, MAX(zone) AS zone FROM c{} GROUP BY id)",
                    id - 1
                ))
                .collect::<Vec<_>>()
                .concat()
        ),
        // Nothing here is a chain that is balanced, or not as it is read.
        "div" => format!("SELECT 1 DIV 2 OR {}", vec!["0"; 100_000].join(" OR ")),
        "ampersands" => count.to_owned() + &chain(5_000, " && ", |id| format!("id <> {}", id + 4)),
        "grouped" => {
            let first = "id = 0 OR id = 1";
            let rest = chain(100, " OR ", |id| format!("id = {}", id + 2));
            format!("SELECT ({first}) OR {rest}, COUNT(*) FROM parts GROUP BY {first} OR {rest}")
        }
        "joined" | "too_joined" | "right_joined" | "nested_joined" => {
            let tables = if case == "joined" { 61 } else { 20_000 };
            let kind = if case == "right_joined" {
                "RIGHT JOIN"
            } else {
                "JOIN"
            };
            if case == "nested_joined" {
                let inside = "parts a0 JOIN parts b0 ON a0.id = b0.id";
                format!(
                    "SELECT COUNT(*) FROM {}",
                    chain(40, " JOIN ", |id| if id == 0 {
                        "parts p".to_owned()
                    } else {
                        format!(
                            "({}) ON p.id = a{id}.id",
                            inside
                                .replace("a0", &format!("a{id}"))
                                .replace("b0", &format!("b{id}"))
                        )
                    })
                )
            } else {
                format!(
                    "SELECT COUNT(*) FROM parts t0{}",
                    (1..tables)
                        .map(|id| format!(" {kind} parts t{id} ON t{id}.id = t{}.id", id - 1))
                        .collect::<Vec<_>>()
                        .concat()
                )
            }
        }
        "most_union" => format!(
            "SELECT COUNT(*) FROM ({}) u",
            vec!["SELECT 1 AS a"; 20_000].join(" UNION ALL ")
        ),
        "most_except" => vec!["SELECT 1 AS a"; 3_900].join(" EXCEPT "),
        "most_case" => format!(
            "SELECT MAX(CASE {} ELSE 5 END) FROM parts",
            chain(20_000, " ", |id| format!("WHEN id = {} THEN 1", id + 10))
        ),
        other if other.starts_with("most_deep_") => deep_plan(other),
        // Rows of 3,000 columns, equal but for the last one.
        other if other.starts_with("wide_") => {
            let columns =
                |first: &str, last: &str| format!("({first}{}, {last})", ", id + 0".repeat(2_998));
            let (left, right) = (columns("id", "zone"), columns("id", "id"));
            let condition = match other {
                "wide_less" => format!("{left} < {right}"),
                "wide_at_most" => format!("{left} <= {right}"),
                "wide_equal" => format!("{left} = {right}"),
                "wide_unequal" => format!("{left} <> {right}"),
                "wide_same" => format!("{left} <=> {right}"),
                "wide_listed" => format!("{left} IN ({right}, {})", columns("id", "9")),
                other => panic!("no case {other}"),
            };
            format!("SELECT COUNT(*) FROM parts WHERE {condition}")
        }
        // Rewritten into joins and lookups, by the ways there are.
        "exists" | "exists_first" | "scalar" | "member" => {
            let conditions = chain(180_000, " AND ", |id| format!("b.id <> {}", id + 10));
            let inner = format!("FROM parts b WHERE b.id = a.id AND {conditions}");
            let condition = match case {
                "exists" => format!("EXISTS (SELECT 1 {inner})"),
                "exists_first" => format!("EXISTS (SELECT 1 {inner} LIMIT 1)"),
                "scalar" => format!("(SELECT COUNT(*) {inner}) = 1"),
                _ => format!("a.zone IN (SELECT b.zone {inner})"),
            };
            format!("SELECT COUNT(*) FROM parts a WHERE {condition}")
        }
        "correlated" => {
            let conditions = chain(5_000, " AND ", |_| "b.id = a.id".to_owned());
            format!(
                "SELECT COUNT(*) FROM parts a WHERE EXISTS (SELECT 1 FROM parts b WHERE {conditions})"
            )
        }
        "member_correlated" => format!(
            "SELECT COUNT(*) FROM parts a WHERE a.zone IN (SELECT b.zone FROM parts b WHERE {})",
            chain(20_000, " AND ", |_| "b.id = a.id".to_owned())
        ),
        // Each condition is moved into both branches.
        "branches" => format!(
            "SELECT COUNT(*) FROM (SELECT id, kind FROM parts WHERE id < 4 \
             UNION ALL SELECT id, kind FROM parts WHERE id > 3) u WHERE {}",
            chain(10_000, " AND ", |id| format!("kind <> {}", id + 3))
        ),
        "between" => format!("SELECT 1 {}", "BETWEEN 0 AND 1 ".repeat(100_000)),
        other => panic!("no case {other}"),
    }
}

/// `most_deep_<way>_<steps>`: the ways in which a query comes to stand inside
/// another, repeated.
fn deep_plan(case: &str) -> String {
    let steps = |first: &str, count: usize, step: &dyn Fn(usize) -> String| {
        (0..count).fold(first.to_owned(), |mut text, id| {
            text.push_str(", ");
            text.push_str(&step(id));
            text
        })
    };
    let (way, count) = case
        .strip_prefix("most_deep_")
        .and_then(|case| case.rsplit_once('_'))
        .expect("a way and its steps");
    let count = count.parse::<usize>().expect("steps");
    match way {
        // Every other UNION puts all before it into a derived table.
        "union" => "SELECT 1 AS a".to_owned() + &" UNION SELECT 1 UNION ALL SELECT 1".repeat(count),
        // The subquery is bound alone first, which fails.
        "exists" => format!(
            "WITH {} SELECT COUNT(*) FROM c{count}",
            steps("c0 AS (SELECT id FROM parts)", count, &|id| format!(
                "c{} AS (SELECT x.id FROM c{id} x WHERE EXISTS \
                 (SELECT 1 FROM parts WHERE parts.id = x.id))",
                id + 1
            ))
        ),
        "recursive" => format!(
            "WITH RECURSIVE {} SELECT COUNT(*) FROM r{count}",
            steps(
                "r0 (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r0 WHERE n < 1)",
                count,
                &|id| {
                    let next = id + 1;
                    format!(
                        "r{next} (n) AS (SELECT n FROM r{id} UNION ALL \
                         SELECT n + 1 FROM r{next} WHERE n < 1)"
                    )
                }
            )
        ),
        // The joins are those of the second branch.
        "branch" => format!(
            "WITH {} SELECT COUNT(*) FROM c{count}",
            steps("c0 AS (SELECT 1 AS id)", count, &|id| format!(
                "c{} AS (SELECT 1 AS id FROM parts WHERE id < 0 UNION ALL \
                 SELECT x.id FROM c{id} x{})",
                id + 1,
                chain(20, "", |join| format!(
                    " LEFT JOIN parts j{join} ON j{join}.id = x.id"
                ))
            ))
        ),
        "except" => format!(
            "WITH {} SELECT COUNT(*) FROM c{count}",
            steps("c0 AS (SELECT 1 AS id)", count, &|id| format!(
                "c{} AS (SELECT id FROM c{id}{})",
                id + 1,
                " EXCEPT SELECT 0".repeat(100)
            ))
        ),
        "sum" => format!(
            "WITH {} SELECT MAX(id) FROM c{count}",
            steps("c0 AS (SELECT 1 AS id)", count, &|id| format!(
                "c{} AS (SELECT id{} AS id FROM c{id})",
                id + 1,
                " + 1".repeat(100)
            ))
        ),
        other => panic!("no case {other}"),
    }
}

/// Not a test of its own: what the others run in another process.
#[test]
#[ignore = "run by the tests beside it"]
fn one_statement() {
    let Ok(case) = std::env::var(STATEMENT) else {
        return;
    };
    // What the server gives a statement, or far less.
    let stack = if case.starts_with("most") {
        pintail_exec::STATEMENT_STACK_BYTES
    } else {
        8 << 20
    };
    let answer = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || run(&statement(&case)))
        .expect("thread")
        .join()
        .expect("no panic");
    println!("answer: {answer:?}");
}

fn in_a_process(case: &str) -> String {
    let output = std::process::Command::new(std::env::current_exe().expect("this test"))
        .args([
            "--exact",
            "deep_statements::one_statement",
            "--ignored",
            "--nocapture",
        ])
        .env(STATEMENT, case)
        .output()
        .expect("process");
    assert!(
        output.status.success(),
        "{case} ended the process with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.lines()
        .find_map(|line| line.split_once("answer: "))
        .map_or_else(
            || panic!("{case} gave no answer: {text}"),
            |(_, answer)| answer.to_owned(),
        )
}

#[test]
fn long_lists_of_conditions_answer() {
    assert_eq!(in_a_process("many"), "Ok(\"Int64(8)\")");
    for case in ["or", "and", "mixed"] {
        assert_eq!(
            in_a_process(case),
            "Ok(\"UInt64(4)\")".replace("UInt64", "Int64"),
            "{case}"
        );
    }
}

#[test]
fn what_is_deeper_than_the_stack_allows_is_refused() {
    for (case, reason) in [
        ("plus", "nested too deeply"),
        ("between", "nested too deeply"),
        ("names", "nested too deeply"),
        ("cases", "nested too deeply"),
        ("xor", "nested too deeply"),
        ("union", "set operations"),
        ("minus", "set operations"),
        ("case", "too many WHEN branches"),
        ("too_joined", "Too many tables"),
        ("right_joined", "Too many tables"),
        ("nested_joined", "Too many tables"),
    ] {
        let answer = in_a_process(case);
        assert!(answer.contains(reason), "{case}: {answer}");
    }
    assert!(in_a_process("tables").contains("nested too deeply"));
    assert!(in_a_process("unfinished").starts_with("Err("));
}

#[test]
fn long_lists_that_are_rewritten_answer() {
    for (case, answer) in [
        ("rows", "4"),
        ("strings", "4"),
        ("values", "20000"),
        ("distinct", "8"),
        ("ampersands", "4"),
        ("joined", "8"),
    ] {
        assert_eq!(
            in_a_process(case),
            format!("Ok(\"Int64({answer})\")"),
            "{case}"
        );
    }
}

/// The last columns are 3 and the id, which is 0 to 7.
#[test]
fn rows_of_many_columns_are_compared() {
    for (case, answer) in [
        ("wide_less", 4),
        ("wide_at_most", 5),
        ("wide_equal", 1),
        ("wide_unequal", 7),
        ("wide_same", 1),
        ("wide_listed", 1),
    ] {
        assert_eq!(
            in_a_process(case),
            format!("Ok(\"Int64({answer})\")"),
            "{case}"
        );
    }
}

#[test]
fn subqueries_with_many_conditions_answer() {
    for case in [
        "exists",
        "exists_first",
        "scalar",
        "member",
        "correlated",
        "member_correlated",
        "branches",
    ] {
        assert_eq!(in_a_process(case), "Ok(\"Int64(8)\")", "{case}");
    }
}

#[test]
fn a_repair_as_long_as_the_statement_does_not_run_out_of_stack() {
    assert_eq!(in_a_process("div"), "Ok(\"Boolean(false)\")");
}

/// A long condition is the same one with parentheses around its beginning.
#[test]
fn a_long_condition_groups_by_either_spelling() {
    let answer = in_a_process("grouped");
    assert!(answer.starts_with("Ok("), "{answer}");
}

/// The limits let nothing through that the server's stack does not hold.
#[test]
fn the_most_that_is_let_through_fits_the_stack() {
    assert_eq!(
        in_a_process("most_plus"),
        "Ok(\"Int64(3987)\")".replace("Int64", "UInt64")
    );
    assert_eq!(in_a_process("most_tables"), "Ok(\"Int64(8)\")");
    assert_eq!(in_a_process("most_union"), "Ok(\"Int64(20000)\")");
    assert_eq!(in_a_process("most_except"), "Ok(\"\")");
    assert_eq!(in_a_process("most_case"), "Ok(\"Int64(5)\")");
}

/// A condition is tested only on the rows the ones before it kept, however
/// many there are: `id - 4` is out of range for the others.
#[test]
fn many_conditions_keep_the_order_they_are_written_in() {
    let others = |count| chain(count, " AND ", |id| format!("id <> {}", id + 1_000));
    let either = |count| chain(count, " OR ", |id| format!("id = {}", id + 1_000));
    for count in [3, 100, 300] {
        for (condition, answer) in [
            (format!("id >= 4 AND id - 4 >= 1 AND {}", others(count)), 3),
            (format!("id >= 4 AND {} AND id - 4 >= 1", others(count)), 3),
            (format!("{} AND id >= 4 AND id - 4 >= 1", others(count)), 3),
            (format!("id >= 4 AND ({} OR id - 4 >= 1)", either(count)), 3),
        ] {
            let sql = format!("SELECT COUNT(*) FROM parts WHERE {condition}");
            assert_eq!(
                run(&sql),
                Ok(format!("Int64({answer})")),
                "{count}: {condition}"
            );
        }
        // The other way round the first one fails, as it does in few.
        let sql = format!(
            "SELECT COUNT(*) FROM parts WHERE id - 4 >= 1 AND id >= 4 AND {}",
            others(count)
        );
        assert!(run(&sql).is_err(), "{count}");
    }
}

/// Just below the limit a statement answers on the stack a server has, and
/// above it, by little or by much, it is refused.
fn is_held_to_the_limit(way: &str, below: usize, above: [usize; 2]) {
    let answer = in_a_process(&format!("most_deep_{way}_{below}"));
    assert!(answer.starts_with("Ok("), "{way} {below}: {answer}");
    for steps in above {
        let answer = in_a_process(&format!("most_deep_{way}_{steps}"));
        assert!(
            answer.contains("nested too deeply"),
            "{way} {steps}: {answer}"
        );
    }
}

#[test]
fn unions_that_wrap_what_is_before_them_are_counted() {
    is_held_to_the_limit("union", 1000, [1100, 9999]);
}

#[test]
fn a_subquery_that_does_not_bind_alone_loses_no_levels() {
    is_held_to_the_limit("exists", 500, [1100, 10000]);
}

#[test]
fn recursive_table_expressions_that_read_one_another_are_counted() {
    is_held_to_the_limit("recursive", 1000, [1100, 10000]);
}

#[test]
fn joins_of_a_later_branch_are_counted() {
    is_held_to_the_limit("branch", 46, [50, 900]);
}

#[test]
fn chains_of_except_inside_one_another_are_counted() {
    is_held_to_the_limit("except", 38, [42, 400]);
}

#[test]
fn an_expression_that_grows_from_step_to_step_ends_in_order() {
    let answer = in_a_process("most_deep_sum_1000");
    assert!(answer.starts_with("Ok("), "{answer}");
}

fn binds(sql: &str) -> Result<(), String> {
    let (database, table) = (DatabaseId::new(1), TableId::new(1));
    let entry = TableEntry::new(table, "parts", schema(), TableStatistics::with_row_count(8))
        .expect("entry");
    let catalog =
        CatalogSnapshot::new([DatabaseEntry::new(database, "app", [entry]).expect("database")])
            .expect("catalog");
    let statement = parse_statement(sql).map_err(|error| error.to_string())?;
    Binder::new(&catalog, Some("app"))
        .bind(&statement)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

const NOT_DEEP: &[&str] = &[
    "WITH RECURSIVE d (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < 30) SELECT n FROM d",
    "SELECT id FROM parts UNION SELECT zone FROM parts UNION ALL SELECT 1",
];

/// A statement is as deep as it is, however often it is asked.
#[test]
fn a_statement_is_no_deeper_for_being_asked_again() {
    for sql in NOT_DEEP {
        for time in 1..=1_100 {
            assert_eq!(binds(sql), Ok(()), "the {time}th time: {sql}");
        }
    }
}

/// And whatever its thread bound before it.
#[test]
fn a_statement_is_no_deeper_after_a_deep_one() {
    for sql in NOT_DEEP {
        std::thread::Builder::new()
            .stack_size(pintail_exec::STATEMENT_STACK_BYTES)
            .spawn(move || {
                let refused = binds(&statement("tables"));
                assert!(refused.is_err_and(|error| error.contains("nested too deeply")));
                assert_eq!(binds(sql), Ok(()), "{sql}");
            })
            .expect("thread")
            .join()
            .expect("no panic");
    }
}
