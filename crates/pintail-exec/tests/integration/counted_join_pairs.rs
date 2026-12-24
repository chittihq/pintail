//! `COUNT(*)` over an inner join on equalities, where each key holds many
//! rows, is counted from how many rows each key holds on either side:
//! no pair is produced.
//!
//! The expected counts come from the rows: per key, the rows that carry it
//! on the left times the rows that carry it on the right. A NULL key joins
//! nothing under `=` and joins NULL under `<=>`; text keys are one key per
//! collation class; a filter on either side removes its rows before they
//! are counted. A join on a unique key, and one with few rows per key,
//! keep the paths that produce their pairs, and answer the same.

use std::collections::BTreeMap;

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{
    ExecCounters, Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider,
    take_exec_counters,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const ROWS: u64 = 2_400;
const ZONES: [&str; 4] = ["north", "North", "south", "east"];

#[derive(Clone, Debug)]
struct Reading {
    id: u64,
    /// One of five instants, NULL for every eleventh row.
    slot: Option<String>,
    /// One of three zones once case is folded, NULL for every seventh row.
    zone: Option<&'static str>,
    /// Two rows share each pair number.
    pair: i64,
}

fn reading(id: u64) -> Reading {
    Reading {
        id,
        slot: (!id.is_multiple_of(11)).then(|| format!("2024-05-0{} 12:00:00", 1 + id % 5)),
        zone: (!id.is_multiple_of(7)).then(|| ZONES[usize::try_from(id % 4).expect("small")]),
        pair: i64::try_from(id / 2).expect("small"),
    }
}

/// Which half of the table a row is in: about a thousand rows share each,
/// and every thirteenth row has none.
fn half(row: &Reading) -> Option<i64> {
    (!row.id.is_multiple_of(13)).then(|| i64::try_from(row.id % 2).expect("small"))
}

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "slot", DataType::DateTime64 { fsp: 0 }, true),
            Column::new(3, "zone", DataType::Utf8, true),
            Column::new(4, "pair", DataType::Int64, false),
            Column::new(5, "half", DataType::Int64, true),
        ],
    )
    .expect("schema")
}

fn run(sql: &str) -> (Vec<Vec<Value>>, ExecCounters) {
    run_estimated(sql, ROWS)
}

/// The answer when the catalog says the table holds `estimate` rows.
fn run_estimated(sql: &str, estimate: u64) -> (Vec<Vec<Value>>, ExecCounters) {
    let directory = tempfile::tempdir().expect("directory");
    let mut table =
        TableStore::open(directory.path(), schema(), StoreOptions::default()).expect("table");
    table
        .bulk_ingest_snapshot(
            (0..ROWS)
                .map(|id| {
                    let row = reading(id);
                    StoredRow::new(
                        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                        vec![
                            Value::UInt64(id),
                            row.slot.clone().map_or(Value::Null, Value::Utf8),
                            row.zone
                                .map_or(Value::Null, |zone| Value::Utf8(zone.to_owned())),
                            Value::Int64(row.pair),
                            half(&row).map_or(Value::Null, Value::Int64),
                        ],
                        1,
                        false,
                    )
                })
                .collect(),
        )
        .expect("ingest");
    let snapshot = table.snapshot();
    let entry = TableEntry::new(
        TableId::new(1),
        "readings",
        schema(),
        TableStatistics::with_row_count(estimate),
    )
    .expect("entry")
    .with_key_columns([1])
    .expect("key");
    let catalog = CatalogSnapshot::new([
        DatabaseEntry::new(DatabaseId::new(1), "app", [entry]).expect("database")
    ])
    .expect("catalog");
    let provider = SnapshotScanProvider::new([(DatabaseId::new(1), TableId::new(1), &snapshot)])
        .expect("provider");
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&parse_statement(sql).expect("parse"))
        .unwrap_or_else(|error| panic!("bind {sql}: {error}"));
    let plan = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plan");
    let _ = take_exec_counters();
    let mut execution =
        Execution::start(plan, &provider, 256 << 20, Collation::default()).expect("execution");
    let mut answer = Vec::new();
    while let Some(batch) = execution
        .next_batch()
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
    {
        for row in batch.selection().selected_rows() {
            answer.push(
                batch
                    .columns()
                    .iter()
                    .map(|column| column.value_owned(row).expect("value"))
                    .collect(),
            );
        }
    }
    (answer, take_exec_counters())
}

/// The pairs of the rows `left` keeps with the rows `right` keeps that
/// carry the same key; a row whose key is `None` pairs with nothing.
fn pairs<K: Ord>(
    left: impl Fn(&Reading) -> bool,
    right: impl Fn(&Reading) -> bool,
    key: impl Fn(&Reading) -> Option<K>,
) -> u64 {
    let count = |keep: &dyn Fn(&Reading) -> bool| {
        let mut counts = BTreeMap::new();
        for row in (0..ROWS).map(reading).filter(|row| keep(row)) {
            if let Some(key) = key(&row) {
                *counts.entry(key).or_insert(0_u64) += 1;
            }
        }
        counts
    };
    let right = count(&right);
    count(&left)
        .into_iter()
        .map(|(key, rows)| rows * right.get(&key).copied().unwrap_or(0))
        .sum()
}

fn all(_: &Reading) -> bool {
    true
}

fn folded(row: &Reading) -> Option<String> {
    row.zone.map(str::to_lowercase)
}

#[test]
fn many_rows_per_key_are_counted_by_key() {
    let cases: [(&str, u64); 6] = [
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b ON a.slot = b.slot",
            pairs(all, all, |row| row.slot.clone()),
        ),
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b ON a.zone = b.zone",
            pairs(all, all, folded),
        ),
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b \
             ON a.slot = b.slot AND a.zone = b.zone",
            pairs(all, all, |row| Some((row.slot.clone()?, folded(row)?))),
        ),
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b ON a.slot <=> b.slot",
            pairs(all, all, |row| Some(row.slot.clone())),
        ),
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b ON a.slot = b.slot \
             WHERE a.id % 3 = 0 AND b.id > 100",
            pairs(
                |row| row.id % 3 == 0,
                |row| row.id > 100,
                |row| row.slot.clone(),
            ),
        ),
        (
            "SELECT COUNT(*), COUNT(*) + 1 FROM readings a JOIN readings b ON b.zone = a.zone",
            pairs(all, all, folded),
        ),
    ];
    for (sql, expected) in cases {
        let (answer, counters) = run(sql);
        assert_eq!(answer.len(), 1, "{sql}");
        assert_eq!(answer[0][0], Value::Int64(expected.cast_signed()), "{sql}");
        assert_eq!(counters.join_pairs_counted, expected, "{sql}");
    }
}

/// Every pair of rows the model accepts, counted the slow way: per left
/// row, the right rows `accepts` pairs it with.
fn paired(accepts: impl Fn(&Reading, &Reading) -> bool) -> Vec<(Reading, Vec<Reading>)> {
    let rows = (0..ROWS).map(reading).collect::<Vec<_>>();
    rows.iter()
        .map(|left| {
            (
                left.clone(),
                rows.iter()
                    .filter(|right| accepts(left, right))
                    .cloned()
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn an_inequality_is_counted_without_its_pairs() {
    // `<>` over a key, and over text with NULLs: a NULL pairs with nothing.
    let unequal_ids = ROWS * (ROWS - 1);
    let (answer, counters) = run("SELECT COUNT(*) FROM readings a JOIN readings b ON a.id <> b.id");
    assert_eq!(answer, vec![vec![Value::Int64(unequal_ids.cast_signed())]]);
    assert_eq!(counters.join_pairs_counted, unequal_ids);

    let zones =
        paired(|left, right| matches!((folded(left), folded(right)), (Some(a), Some(b)) if a != b));
    let unequal_zones = zones
        .iter()
        .map(|(_, right)| right.len() as u64)
        .sum::<u64>();
    let (answer, counters) =
        run("SELECT COUNT(*), COUNT(b.slot) FROM readings a JOIN readings b ON b.zone <> a.zone");
    let with_slot = zones
        .iter()
        .flat_map(|(_, right)| right)
        .filter(|right| right.slot.is_some())
        .count() as u64;
    assert_eq!(
        answer,
        vec![vec![
            Value::Int64(unequal_zones.cast_signed()),
            Value::Int64(with_slot.cast_signed())
        ]]
    );
    assert_eq!(counters.join_pairs_counted, unequal_zones);
}

#[test]
fn a_range_is_counted_per_left_row() {
    // Inner: a left row with no earlier row has no group.
    let earlier = paired(|left, right| right.id < left.id);
    let sql = "SELECT a.id, COUNT(b.id), COUNT(*), COUNT(b.zone) FROM readings a \
               JOIN readings b ON b.id < a.id GROUP BY a.id ORDER BY a.id";
    let (answer, counters) = run(sql);
    let expected = earlier
        .iter()
        .filter(|(_, right)| !right.is_empty())
        .map(|(left, right)| {
            vec![
                Value::UInt64(left.id),
                Value::Int64((right.len() as u64).cast_signed()),
                Value::Int64((right.len() as u64).cast_signed()),
                Value::Int64(
                    (right.iter().filter(|row| row.zone.is_some()).count() as u64).cast_signed(),
                ),
            ]
        })
        .collect::<Vec<_>>();
    assert_eq!(answer.len(), expected.len(), "{sql}");
    assert_eq!(answer, expected, "{sql}");
    assert_eq!(
        counters.join_pairs_counted,
        earlier
            .iter()
            .map(|(_, right)| right.len() as u64)
            .sum::<u64>()
    );

    // Left, with a conjunct on the right side alone and a window of two
    // bounds: an unpaired left row is one row whose right side is NULL.
    let window =
        paired(|left, right| right.pair < left.pair && right.pair >= left.pair - 3 && right.id > 2);
    let sql = "SELECT a.id, COUNT(b.id), COUNT(*), COUNT(b.slot) FROM readings a \
               LEFT JOIN readings b ON b.pair < a.pair AND b.pair >= a.pair - 3 AND b.id > 2 \
               GROUP BY a.id ORDER BY a.id";
    let (answer, counters) = run(sql);
    let expected = window
        .iter()
        .map(|(left, right)| {
            vec![
                Value::UInt64(left.id),
                Value::Int64((right.len() as u64).cast_signed()),
                Value::Int64((right.len().max(1) as u64).cast_signed()),
                Value::Int64(
                    (right.iter().filter(|row| row.slot.is_some()).count() as u64).cast_signed(),
                ),
            ]
        })
        .collect::<Vec<_>>();
    assert_eq!(answer, expected, "{sql}");
    assert_eq!(
        counters.join_pairs_counted,
        window
            .iter()
            .map(|(_, right)| right.len() as u64)
            .sum::<u64>()
    );

    // Grouped by a left column many rows share, with a filter on the left
    // side in the condition.
    let by_zone = paired(|left, right| right.pair <= left.pair && left.id % 2 == 0);
    let sql = "SELECT a.zone, COUNT(*) FROM readings a JOIN readings b \
               ON b.pair <= a.pair AND a.id % 2 = 0 GROUP BY a.zone ORDER BY a.zone";
    let (answer, _) = run(sql);
    let mut groups: BTreeMap<Option<String>, u64> = BTreeMap::new();
    for (left, right) in &by_zone {
        if !right.is_empty() {
            *groups.entry(folded(left)).or_default() += right.len() as u64;
        }
    }
    let counts = answer
        .iter()
        .map(|row| match &row[1] {
            Value::UInt64(count) => *count,
            Value::Int64(count) => u64::try_from(*count).expect("count"),
            other => panic!("{other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        counts,
        groups.values().copied().collect::<Vec<_>>(),
        "{sql}"
    );
}

/// An equality join grouped by its left side, where each key holds over a
/// thousand right rows: under `=` a NULL key pairs with nothing, under
/// `<=>` with the other NULLs, and a left join keeps the unpaired rows.
#[test]
fn an_equality_grouped_by_its_left_side_is_counted_per_left_row() {
    for (operator, left_join) in [("=", false), ("=", true), ("<=>", true), ("<=>", false)] {
        let pairs_of = paired(|left, right| match (half(left), half(right)) {
            (Some(a), Some(b)) => a == b,
            (None, None) => operator == "<=>",
            _ => false,
        });
        let sql = format!(
            "SELECT a.id, COUNT(b.id), COUNT(*), COUNT(b.zone) FROM readings a {} JOIN \
             readings b ON a.half {operator} b.half GROUP BY a.id ORDER BY a.id",
            if left_join { "LEFT" } else { "INNER" }
        );
        let (answer, counters) = run(&sql);
        let expected = pairs_of
            .iter()
            .filter(|(_, right)| left_join || !right.is_empty())
            .map(|(left, right)| {
                vec![
                    Value::UInt64(left.id),
                    Value::Int64((right.len() as u64).cast_signed()),
                    Value::Int64((right.len().max(1) as u64).cast_signed()),
                    Value::Int64(
                        (right.iter().filter(|row| row.zone.is_some()).count() as u64)
                            .cast_signed(),
                    ),
                ]
            })
            .collect::<Vec<_>>();
        assert_eq!(answer.len(), expected.len(), "{sql}");
        assert_eq!(answer, expected, "{sql}");
        assert_eq!(
            counters.join_pairs_counted,
            pairs_of
                .iter()
                .map(|(_, right)| right.len() as u64)
                .sum::<u64>(),
            "{sql}"
        );
    }
}

#[test]
fn few_rows_per_key_keep_the_join() {
    let cases: [(&str, u64); 3] = [
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b ON a.id = b.id",
            ROWS,
        ),
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b ON a.pair = b.pair",
            pairs(all, all, |row| Some(row.pair)),
        ),
        (
            "SELECT COUNT(*) FROM readings a JOIN readings b ON a.slot = b.slot \
             WHERE a.id < 0 AND b.id < 0",
            0,
        ),
    ];
    for (sql, expected) in cases {
        let (answer, counters) = run(sql);
        assert_eq!(
            answer,
            vec![vec![Value::Int64(expected.cast_signed())]],
            "{sql}"
        );
        assert_eq!(counters.join_pairs_counted, 0, "{sql}");
    }
}

/// A left join's unpaired row has a NULL right side, and a counted right
/// expression is counted by what it gives there: `COALESCE(b.id, 0)` and
/// `b.zone IS NULL` are not NULL over it, so the row counts once for each.
#[test]
fn an_unpaired_left_row_counts_what_its_null_side_gives() {
    let earlier = paired(|left, right| right.id < left.id);
    let sql = "SELECT a.id, COUNT(b.id), COUNT(COALESCE(b.id, 0)), COUNT(b.zone IS NULL), \
               COUNT(b.zone) FROM readings a LEFT JOIN readings b ON b.id < a.id \
               GROUP BY a.id ORDER BY a.id";
    let (answer, counters) = run(sql);
    let expected = earlier
        .iter()
        .map(|(left, right)| {
            let pairs = right.len() as u64;
            vec![
                Value::UInt64(left.id),
                Value::Int64(pairs.cast_signed()),
                Value::Int64((pairs.max(1)).cast_signed()),
                Value::Int64((pairs.max(1)).cast_signed()),
                Value::Int64(
                    (right.iter().filter(|row| row.zone.is_some()).count() as u64).cast_signed(),
                ),
            ]
        })
        .collect::<Vec<_>>();
    assert_eq!(answer, expected, "{sql}");
    assert_eq!(
        counters.join_pairs_counted,
        earlier
            .iter()
            .map(|(_, right)| right.len() as u64)
            .sum::<u64>(),
        "{sql}"
    );

    // Without GROUP BY the unpaired row is added to the one total.
    let sql = "SELECT COUNT(*), COUNT(b.id), COUNT(COALESCE(b.id, 0)) FROM readings a \
               LEFT JOIN readings b ON b.id < a.id";
    let (answer, _) = run(sql);
    let pairs = earlier
        .iter()
        .map(|(_, right)| right.len() as u64)
        .sum::<u64>();
    let rows = earlier
        .iter()
        .map(|(_, right)| right.len().max(1) as u64)
        .sum::<u64>();
    assert_eq!(
        answer,
        vec![vec![
            Value::Int64(rows.cast_signed()),
            Value::Int64(pairs.cast_signed()),
            Value::Int64(rows.cast_signed())
        ]],
        "{sql}"
    );
}

/// The pairs of `b.id < a.id` whose left row is one of the first `left`.
fn pairs_below(left: u64) -> u64 {
    (0..left).sum()
}

#[test]
fn a_volatile_expression_keeps_the_join() {
    // A grouping key that answers anew on every evaluation puts each pair
    // in a group of its own. Counted, it would be evaluated once per left
    // row and gather that row's pairs into one group.
    let pairs = pairs_below(40);
    let (answer, counters) = run("SELECT COUNT(*) FROM readings a JOIN readings b \
         ON b.id < a.id AND a.pair < 20 GROUP BY UUID_SHORT()");
    assert_eq!(answer.len() as u64, pairs);
    assert!(answer.iter().all(|row| row == &[Value::Int64(1)]));
    assert_eq!(counters.join_pairs_counted, 0);

    // The same of a counted expression, evaluated once per pair.
    let (answer, counters) = run(
        "SELECT COUNT(IF(RAND() < 2, b.id, NULL)) FROM readings a JOIN readings b \
         ON b.id < a.id AND a.pair < 20",
    );
    assert_eq!(answer, vec![vec![Value::Int64(pairs.cast_signed())]]);
    assert_eq!(counters.join_pairs_counted, 0);

    // Without the volatile call the same join is counted.
    let (answer, counters) = run("SELECT COUNT(b.id) FROM readings a JOIN readings b \
         ON b.id < a.id AND a.pair < 20");
    assert_eq!(answer, vec![vec![Value::Int64(pairs.cast_signed())]]);
    assert_eq!(counters.join_pairs_counted, pairs);
}

#[test]
fn a_counted_expression_that_fails_on_an_unpaired_row_keeps_the_join() {
    // Every zone is text that is not a JSON document, and reading it as one
    // fails; rows with no zone read as NULL. Only the first two rows are on
    // the left, so the one pair is row 1 with row 0, which has no zone. The
    // join as written evaluates the expression for that pair alone and
    // counts nothing; counting it over every right row would fail on rows
    // no left row pairs with.
    let (answer, counters) = run(
        "SELECT COUNT(*), COUNT(JSON_EXTRACT(b.zone, '$')) FROM readings a JOIN readings b \
         ON b.id < a.id AND a.pair = 0",
    );
    assert_eq!(answer, vec![vec![Value::Int64(1), Value::Int64(0)]]);
    assert_eq!(counters.join_pairs_counted, 0);
}

/// Per row of the table, how many rows share its pair number: two for all
/// of them, so the right side holds two rows per key.
fn pairs_by_id() -> Vec<Vec<Value>> {
    (0..ROWS)
        .map(|id| vec![Value::UInt64(id), Value::Int64(2)])
        .collect()
}

/// A right side of few rows per key is left to the join after its first
/// rows, not after all of them, and the join still sees every row.
#[test]
fn few_rows_per_key_are_given_up_early() {
    for kind in ["LEFT", "INNER"] {
        let sql = format!(
            "SELECT a.id, COUNT(b.id) FROM readings a {kind} JOIN readings b \
             ON a.pair = b.pair GROUP BY a.id ORDER BY a.id"
        );
        let (answer, counters) = run(&sql);
        assert_eq!(answer, pairs_by_id(), "{sql}");
        assert_eq!(counters.join_pairs_counted, 0, "{sql}");
        assert_eq!(counters.counted_join_declined_rows, 1_024, "{sql}");

        // Read through the keys of two left rows, the right side is read
        // once and counted, however few rows it gives.
        let sql = format!(
            "SELECT a.id, COUNT(b.id) FROM readings a {kind} JOIN readings b \
             ON a.pair = b.pair WHERE a.id IN (2, 8) GROUP BY a.id ORDER BY a.id"
        );
        let (answer, counters) = run(&sql);
        let two = [2, 8].map(|id| vec![Value::UInt64(id), Value::Int64(2)]);
        assert_eq!(answer, two, "{sql}");
        assert_eq!(counters.join_pairs_counted, 4, "{sql}");
        assert_eq!(counters.counted_join_right_rows, 4, "{sql}");
        assert_eq!(counters.counted_join_declined_rows, 0, "{sql}");
    }
}

/// A small left side is read first and only the right rows that carry one
/// of its keys are taken: those left out pair with nothing, and a left row
/// with no pair still has its zero.
#[test]
fn the_right_side_is_read_through_a_small_left_sides_keys() {
    type Key = fn(&Reading) -> Option<String>;
    type Case = (&'static str, Vec<(Key, Key)>, bool);
    let id: Key = |row| Some(row.id.to_string());
    let pair: Key = |row| Some(row.pair.to_string());
    let halved: Key = |row| half(row).map(|half| half.to_string());
    let filter = "a.id IN (0, 1, 7, 13, 26, 900, 901, 5000)";
    let ids = [0, 1, 7, 13, 26, 900, 901];
    // The condition, the keys either side is paired by, and whether the
    // first of them is one to read through.
    let cases: [Case; 9] = [
        ("a.pair = b.pair", vec![(pair, pair)], true),
        // Unsigned beside signed, and the left table's own key.
        ("a.id = b.pair", vec![(id, pair)], true),
        // Rows 13 and 26 have no half.
        ("a.half = b.half", vec![(halved, halved)], true),
        ("a.zone = b.zone", vec![(folded, folded)], true),
        // Read through one key, paired by both.
        (
            "a.pair = b.pair AND a.half = b.half",
            vec![(pair, pair), (halved, halved)],
            true,
        ),
        // Read whole: a key worked out, and one read as a double.
        ("a.pair = b.pair + 0", vec![(pair, pair)], false),
        ("a.pair = b.pair + 0e0", vec![(pair, pair)], false),
        ("a.half <=> b.half", vec![(halved, halved)], false),
        ("a.pair <=> b.pair", vec![(pair, pair)], false),
    ];
    for (on, keys, through) in cases {
        let null_safe = on.contains("<=>");
        let pairs_up = |left: &Reading, right: &Reading| {
            keys.iter().all(|(of_left, of_right)| {
                let (left, right) = (of_left(left), of_right(right));
                left == right && (null_safe || left.is_some())
            })
        };
        let rows = (0..ROWS).map(reading).collect::<Vec<_>>();
        let lefts = ids.map(reading);
        let (first_left, first_right) = keys[0];
        let reached = rows
            .iter()
            .filter(|right| {
                lefts.iter().any(|left| {
                    first_left(left).is_some() && first_left(left) == first_right(right)
                })
            })
            .count() as u64;
        for kind in ["LEFT", "INNER"] {
            let sql = format!(
                "SELECT a.id, COUNT(b.id), COUNT(*) FROM readings a {kind} JOIN readings b \
                 ON {on} WHERE {filter} GROUP BY a.id ORDER BY a.id"
            );
            let expected = lefts
                .iter()
                .filter_map(|left| {
                    let count = rows.iter().filter(|right| pairs_up(left, right)).count() as u64;
                    let all = if kind == "LEFT" { count.max(1) } else { count };
                    (all > 0).then(|| {
                        vec![
                            Value::UInt64(left.id),
                            Value::Int64(count.cast_signed()),
                            Value::Int64(all.cast_signed()),
                        ]
                    })
                })
                .collect::<Vec<_>>();
            let (answer, counters) = run(&sql);
            assert_eq!(answer, expected, "{sql}");
            if through {
                assert!(counters.join_pairs_counted > 0, "{sql}");
                assert_eq!(counters.counted_join_right_rows, reached, "{sql}");
                assert_eq!(counters.counted_join_declined_rows, 0, "{sql}");
            } else {
                assert!(
                    counters.counted_join_right_rows == ROWS
                        || counters.counted_join_declined_rows >= 1_024,
                    "{sql}"
                );
            }
        }
    }
    // No left row, or none with a key: nothing of the right side is read.
    for (filter, answers) in [("a.id = 5000", 0), ("a.id IN (13, 26)", 2)] {
        let sql = format!(
            "SELECT a.id, COUNT(b.id) FROM readings a LEFT JOIN readings b \
             ON a.half = b.half WHERE {filter} GROUP BY a.id ORDER BY a.id"
        );
        let (answer, counters) = run(&sql);
        assert_eq!(answer.len(), answers, "{sql}");
        assert!(answer.iter().all(|row| row[1] == Value::Int64(0)), "{sql}");
        assert_eq!(counters.counted_join_right_rows, 0, "{sql}");
        assert_eq!(counters.counted_join_declined_rows, 0, "{sql}");
    }
}

/// An estimate has no say in whether a join is counted: none far too low
/// turns away keys of many rows, on either side.
#[test]
fn a_wrong_estimate_changes_the_path_and_never_the_answer() {
    let many = "SELECT a.id, COUNT(b.id) FROM readings a JOIN readings b \
                ON a.half = b.half GROUP BY a.id ORDER BY a.id";
    let few = "SELECT a.id, COUNT(b.id) FROM readings a JOIN readings b \
               ON a.pair = b.pair GROUP BY a.id ORDER BY a.id";
    let (expected, _) = run(many);
    for estimate in [1, 100, 1_500, 2_100, ROWS, 5_000] {
        let (answer, counters) = run_estimated(many, estimate);
        assert_eq!(answer, expected, "estimated {estimate}");
        assert!(counters.join_pairs_counted > 0, "estimated {estimate}");
        assert_eq!(counters.counted_join_declined_rows, 0, "{estimate}");

        let (answer, counters) = run_estimated(few, estimate);
        assert_eq!(answer, pairs_by_id(), "estimated {estimate}");
        assert_eq!(counters.join_pairs_counted, 0, "estimated {estimate}");
    }

    // Five keys of over four hundred rows each, mixed, in a table taken for
    // next to nothing.
    let mixed = "SELECT a.id, COUNT(b.id) FROM readings a JOIN readings b \
                 ON a.slot = b.slot GROUP BY a.id ORDER BY a.id";
    let (expected, counters) = run(mixed);
    assert!(counters.join_pairs_counted > 0, "{mixed}");
    let (answer, counters) = run_estimated(mixed, 1);
    assert_eq!(answer, expected, "{mixed}");
    assert!(counters.join_pairs_counted > 0, "{mixed}");
    assert_eq!(counters.counted_join_declined_rows, 0, "{mixed}");
}

/// What `sql` answers and leaves in its session.
struct InSession {
    answer: Vec<Vec<Value>>,
    counters: ExecCounters,
    /// The user variable `n`, zero before the statement.
    n: Option<Value>,
    divisions_by_zero: u64,
    conversions: u64,
}

impl InSession {
    fn warnings(&self) -> u64 {
        self.divisions_by_zero + self.conversions
    }
}

fn run_with_session(sql: &str) -> InSession {
    let writes = pintail_sql::UserVariableWrites::default();
    writes.set("n".to_owned(), Value::Int64(0), Some(DataType::Int64));
    let _ = pintail_exec::take_session_division_warnings();
    let _ = pintail_exec::take_session_conversion_warnings();
    let (answer, counters) =
        pintail_sql::with_user_variable_writes(Some(writes.clone()), || run(sql));
    InSession {
        answer,
        counters,
        n: writes.get("n"),
        divisions_by_zero: pintail_exec::take_session_division_warnings(),
        conversions: pintail_exec::take_session_conversion_warnings().1,
    }
}

/// A side that assigns a user variable is read once: the join that takes
/// over from a count given up would read it again, from where the first
/// reading left the variable.
#[test]
fn a_side_that_assigns_a_variable_is_read_once() {
    // The first ten rows of the numbered side are marked, and each row of
    // it pairs with the two rows that share its pair number.
    let numbered = "(SELECT id, pair, IF((@n := @n + 1) <= 10, 1, NULL) AS hit FROM readings)";
    let counts = |sql: &str| {
        let InSession { answer, n, .. } = run_with_session(sql);
        // The variable's arithmetic is in doubles.
        let rows = f64::from(u32::try_from(ROWS).expect("small"));
        assert_eq!(
            n,
            Some(Value::Float64(pintail_types::Float64::new(rows))),
            "{sql}: one assignment a row"
        );
        answer
    };
    let sql = format!(
        "SELECT a.id, COUNT(b.hit) FROM readings a JOIN {numbered} b ON a.pair = b.pair \
         GROUP BY a.id ORDER BY a.id"
    );
    let expected = (0..ROWS)
        .map(|id| vec![Value::UInt64(id), Value::Int64(if id < 10 { 2 } else { 0 })])
        .collect::<Vec<_>>();
    assert_eq!(counts(&sql), expected, "{sql}");

    // The numbered side on the left, each of its rows in a group by itself.
    let sql = format!(
        "SELECT a.id, a.hit, COUNT(b.id) FROM {numbered} a JOIN readings b ON a.pair = b.pair \
         GROUP BY a.id, a.hit ORDER BY a.id"
    );
    let answer = counts(&sql);
    assert_eq!(answer.len() as u64, ROWS, "{sql}");
    assert_eq!(
        answer.iter().filter(|row| row[1] != Value::Null).count(),
        10,
        "{sql}"
    );
}

/// Asks for `SELECT {key}, {counted} FROM {from} GROUP BY {key}` as it is
/// and with an aggregate beside it that keeps the join from being counted,
/// holds the two to one answer and one number of warnings, and gives that
/// number and what the first did.
fn asked_as_the_join(key: &str, counted: &str, from: &str) -> (u64, ExecCounters) {
    let ask = |more: &str| {
        run_with_session(&format!(
            "SELECT {key}, {counted}{more} FROM {from} GROUP BY {key} ORDER BY {key}"
        ))
    };
    let (tried, mut joined) = (ask(""), ask(", MAX(a.id)"));
    for row in &mut joined.answer {
        row.pop();
    }
    assert_eq!(tried.answer, joined.answer, "{counted} FROM {from}");
    assert_eq!(joined.counters.join_pairs_counted, 0, "{from}");
    assert_eq!(
        tried.warnings(),
        joined.warnings(),
        "{key}, {counted} FROM {from}"
    );
    (tried.warnings(), tried.counters)
}

/// The sides, keys and counted expressions of an equality may warn. Given
/// up, the statement warns as often as its join does, and so it does
/// counted where the expression counted is not what warns.
#[test]
fn an_equality_warns_as_its_join_does() {
    // Text that is no number warns when it is read as one, and rows 0 and 1
    // hold pair 0. Two rows share a pair, a thousand a half.
    for (counted, on, either_way) in [
        ("COUNT(b.id)", "= b.{key} AND b.zone + 0 = 0", true),
        (
            "COUNT(b.id)",
            "= b.{key} AND DAYOFWEEK(b.zone) IS NULL",
            true,
        ),
        ("COUNT(b.id)", "= CONCAT(b.{key}, 'x')", true),
        ("COUNT(1 / b.pair)", "= b.{key}", false),
        ("COUNT(b.zone + b.id)", "= b.{key}", false),
    ] {
        for (key, few) in [("pair", true), ("half", false)] {
            for kind in ["INNER", "LEFT"] {
                if !few && !either_way {
                    continue;
                }
                let on = on.replace("{key}", key);
                let from = format!("readings a {kind} JOIN readings b ON a.{key} {on}");
                let (warnings, counters) = asked_as_the_join("a.id", counted, &from);
                assert!(warnings > 0, "{counted} FROM {from}");
                assert_eq!(counters.join_pairs_counted == 0, few, "{from}");
                assert_eq!(counters.counted_join_declined_rows > 0, few, "{from}");
            }
        }
    }
    // Grouped by what could warn and does not.
    let from = "readings a JOIN readings b ON a.half = b.half";
    let (warnings, counters) = asked_as_the_join("DATE(a.slot)", "COUNT(b.id)", from);
    assert!(warnings == 0 && counters.join_pairs_counted > 0);
}

/// Whatever a side is, and whether or not it keeps its answer for a second
/// reading, a count over it warns as the join does.
#[test]
fn a_costly_side_warns_once() {
    let grouped = "(SELECT pair, id FROM readings GROUP BY pair, id)";
    let asked = "(SELECT id, pair, half, (SELECT SUM(1 / c.pair) FROM readings c {more} \
                 WHERE c.pair = readings.pair) AS v FROM readings)";
    let asked_together = asked.replace("{more}", "JOIN readings e ON e.id = c.id");
    let asked_apart = asked.replace("{more}", "");
    for (counted, right, on, warnings) in [
        // The counted expression alone warns.
        (
            "COUNT(1 / b.pair)",
            grouped,
            "a.pair = b.pair AND a.pair > 0",
            0,
        ),
        ("COUNT(1 / b.pair)", grouped, "a.pair = b.pair", 4),
        // The same given up only after the last of its few rows.
        (
            "COUNT(1 / b.pair)",
            "(SELECT pair, id FROM readings WHERE id < 900 GROUP BY pair, id)",
            "a.pair = b.pair",
            4,
        ),
        // Nothing is kept: two pairs of rows for pair 0.
        (
            "COUNT(b.v)",
            "(SELECT c.pair, 1 / e.pair AS v FROM readings c JOIN readings e ON c.pair = e.pair)",
            "a.pair = b.pair",
            4,
        ),
        (
            "COUNT(b.v)",
            "(SELECT DISTINCT id, pair, 1 / pair AS v FROM readings)",
            "a.pair = b.pair",
            2,
        ),
        // All of it is kept.
        (
            "COUNT(b.v)",
            "(SELECT pair, SUM(1 / pair) AS v FROM readings GROUP BY pair)",
            "a.pair = b.pair",
            2,
        ),
        (
            "COUNT(b.v)",
            "(SELECT pair, id, SUM(1 / pair) AS v FROM readings GROUP BY pair, id)",
            "a.pair = b.pair",
            2,
        ),
        // It is kept, and a counted expression fails on rows nothing pairs
        // with, so the join is left to answer.
        (
            "COUNT(b.v), COUNT(JSON_EXTRACT(b.zone, '$'))",
            "(SELECT pair, id, zone, SUM(1 / pair) AS v FROM readings GROUP BY pair, id, zone)",
            "a.pair = b.pair + 100000",
            2,
        ),
        (
            "COUNT(b.v)",
            "(SELECT half, id, SUM(1 / pair) AS v FROM readings GROUP BY half, id)",
            "a.half = b.half",
            2,
        ),
    ] {
        let from = format!("readings a JOIN {right} b ON {on}");
        let (warned, _) = asked_as_the_join("a.id", counted, &from);
        assert_eq!(warned, warnings, "{counted} FROM {from}");
    }
    // Windows, and rows of two selects compared whole, are worked out again.
    for right in [
        "(SELECT pair, id, 1 / pair AS v, ROW_NUMBER() OVER (ORDER BY id) AS n FROM readings)",
        "(SELECT pair, SUM(1 / pair) OVER (PARTITION BY id) AS v FROM readings)",
        "(SELECT id, pair, 1 / pair AS v FROM readings EXCEPT SELECT 0, 0, 0)",
    ] {
        let from = format!("readings a JOIN {right} b ON a.pair = b.pair");
        let (warned, counters) = asked_as_the_join("a.id", "COUNT(b.v)", &from);
        assert_eq!(warned, 2, "{from}");
        assert!(counters.counted_join_declined_rows > 0, "{from}");
    }
    // The groups are kept and what is worked out over them is not: the join
    // goes on with the side the count had begun to read, so that is worked
    // out, and warns, once.
    let sql = "SELECT a.id, COUNT(b.v) FROM readings a JOIN (SELECT pair, id, 1 / pair AS v \
               FROM readings GROUP BY pair, id) b ON a.pair = b.pair GROUP BY a.id";
    let tried = run_with_session(sql);
    assert!(tried.counters.counted_join_declined_rows > 0);
    assert_eq!(tried.counters.counted_join_sides_handed, 1);
    assert_eq!(tried.warnings(), 2);
    for right in [asked_together, asked_apart] {
        for key in ["pair", "half"] {
            let from = format!("readings a JOIN {right} b ON a.{key} = b.{key}");
            let (warned, _) = asked_as_the_join("a.id", "COUNT(b.v)", &from);
            assert!(warned > 0, "{from}");
            // Grouped by the right side, it is not one to count.
            let (warned, counters) = asked_as_the_join("b.id", "COUNT(b.v)", &from);
            assert!(warned > 0 && counters.join_pairs_counted == 0, "{from}");
        }
    }
    // A costly left side beside a plain right one.
    let from = "(SELECT DISTINCT pair, pair AS id FROM readings WHERE pair > 0) a \
                JOIN readings b ON a.pair = b.pair";
    let (warned, _) = asked_as_the_join("a.pair", "COUNT(1 / b.pair)", from);
    assert_eq!(warned, 0);
}

/// Reading a user variable changes nothing, so sides filtered by one are
/// counted like any other.
#[test]
fn a_side_filtered_by_a_variable_is_counted() {
    // A variable the connection has not set binds as text.
    let count = |least: &str| {
        let side = format!("(SELECT id, half FROM readings WHERE zone > {least})");
        run_with_session(&format!(
            "SELECT a.id, COUNT(b.id) FROM {side} a JOIN {side} b ON a.half = b.half \
             GROUP BY a.id ORDER BY a.id"
        ))
    };
    let read = count("@n");
    let written = count("'0'");
    assert_eq!(read.answer, written.answer);
    assert!(read.counters.join_pairs_counted > 0);
    assert_eq!(
        read.counters.join_pairs_counted,
        written.counters.join_pairs_counted
    );
}

/// An inequality's join makes every pair, so it is counted over any side
/// but one that assigns.
#[test]
fn an_inequality_is_counted_over_any_side_that_assigns_nothing() {
    let mut answers = Vec::new();
    for right in [
        "readings b ON b.id < a.id AND DATE(b.slot) = '2024-05-02'",
        "(SELECT id FROM readings WHERE DATE(slot) = '2024-05-02' AND id > @n) b ON b.id < a.id",
        "(SELECT id FROM readings WHERE DATE(slot) = '2024-05-02' GROUP BY id) b ON b.id < a.id",
        "(SELECT c.id FROM readings c JOIN readings d ON d.id = c.id \
          WHERE DATE(c.slot) = '2024-05-02') b ON b.id < a.id",
    ] {
        let sql = format!(
            "SELECT a.id, COUNT(b.id) FROM readings a JOIN {right} GROUP BY a.id ORDER BY a.id"
        );
        let InSession {
            answer, counters, ..
        } = run_with_session(&sql);
        assert!(counters.join_pairs_counted > 0, "{sql}");
        answers.push(answer);
    }
    assert!(answers.iter().all(|answer| *answer == answers[0]));

    let sql = "SELECT a.id, COUNT(b.hit) FROM readings a JOIN \
               (SELECT id, (@n := @n + 1) AS hit FROM readings WHERE id < 40) b ON b.id < a.id \
               WHERE a.id < 40 GROUP BY a.id";
    assert_eq!(
        run_with_session(sql).counters.join_pairs_counted,
        0,
        "{sql}"
    );
}

/// A join is counted though its counted expression warns: once for each
/// right row, and once for all the left rows that pair with none.
#[test]
fn a_counted_expression_that_warns_is_counted() {
    for (counted, on, warnings) in [
        ("COUNT(1 / b.pair)", "b.id < a.id", 2),
        ("COUNT(1 / b.pair)", "a.half <> b.half", 2),
        // Row 0 has no half to pair by, and is not evaluated.
        ("COUNT(1 / b.pair)", "a.half = b.half", 1),
        ("COUNT(1 / IF(b.id IS NULL, 0, 1))", "a.half = b.half", 1),
    ] {
        let sql = format!(
            "SELECT a.id, {counted} FROM readings a LEFT JOIN readings b ON {on} GROUP BY a.id"
        );
        let tried = run_with_session(&sql);
        assert!(tried.counters.join_pairs_counted > 0, "{sql}");
        assert_eq!(tried.warnings(), warnings, "{sql}");
    }
}

const POINTS: u64 = 3_000;

/// A row of `points`: keys at both ends of their types, text under two
/// collations, and a text wide enough to be worth not holding.
#[derive(Clone)]
struct Point {
    id: u64,
    signed: Option<i64>,
    big: Option<u64>,
    text: String,
}

fn point(id: u64, shift: u64) -> Point {
    let step = id / 6 + shift;
    let keyed = !id.is_multiple_of(11);
    let small = i64::try_from(step).expect("small");
    Point {
        id,
        signed: keyed.then(|| match id % 3 {
            0 => i64::MIN + small,
            1 => -small,
            _ => small,
        }),
        big: keyed.then(|| {
            if id.is_multiple_of(2) {
                u64::MAX - step
            } else {
                step
            }
        }),
        text: format!(
            "{} {step}",
            if id.is_multiple_of(2) { "KEY" } else { "key" }
        ),
    }
}

fn point_row(point: &Point, version: u64, deleted: bool) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(point.id)]).expect("key"),
        vec![
            Value::UInt64(point.id),
            point.signed.map_or(Value::Null, Value::Int64),
            point.big.map_or(Value::Null, Value::UInt64),
            Value::Utf8(point.text.clone()),
            Value::Utf8(point.text.clone()),
            Value::Utf8(format!("{} {}", point.id, "x".repeat(200))),
        ],
        version,
        deleted,
    )
}

fn over_points(
    sql: &str,
    ceiling: usize,
) -> (Vec<Point>, Result<Vec<Vec<Value>>, String>, ExecCounters) {
    over_many_points(POINTS, sql, ceiling)
}

/// `points` once every fifth row was replaced and every seventh deleted,
/// by changes still in memory; and what `sql` answers under `ceiling`.
fn over_many_points(
    points: u64,
    sql: &str,
    ceiling: usize,
) -> (Vec<Point>, Result<Vec<Vec<Value>>, String>, ExecCounters) {
    let text = |id, name: &str, collation: &str| {
        Column::new(id, name, DataType::Utf8, false).with_collation(Some(collation.to_owned()))
    };
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "signed", DataType::Int64, true),
            Column::new(3, "big", DataType::UInt64, true),
            text(4, "ai", "utf8mb4_0900_ai_ci"),
            text(5, "ci", "utf8mb4_general_ci"),
            Column::new(6, "wide", DataType::Utf8, false),
        ],
    )
    .expect("schema");
    let directory = tempfile::tempdir().expect("directory");
    let mut table =
        TableStore::open(directory.path(), schema.clone(), StoreOptions::default()).expect("table");
    let rows = (0..points).map(|id| point_row(&point(id, 0), 1, false));
    table.bulk_ingest_snapshot(rows.collect()).expect("ingest");
    let mut now = Vec::new();
    let mut changes = Vec::new();
    for id in 0..points {
        let replaced = id.is_multiple_of(5);
        let row = point(id, if replaced { 40 } else { 0 });
        if id.is_multiple_of(7) {
            changes.push(point_row(&row, 2, true));
            continue;
        }
        if replaced {
            changes.push(point_row(&row, 2, false));
        }
        now.push(row);
    }
    table.ingest(changes).expect("changes");
    let snapshot = table.snapshot();
    let entry = TableEntry::new(
        TableId::new(1),
        "points",
        schema,
        TableStatistics::with_row_count(200_000),
    )
    .expect("entry")
    .with_key_columns([1])
    .expect("key");
    let catalog = CatalogSnapshot::new([
        DatabaseEntry::new(DatabaseId::new(1), "app", [entry]).expect("database")
    ])
    .expect("catalog");
    let provider = SnapshotScanProvider::new([(DatabaseId::new(1), TableId::new(1), &snapshot)])
        .expect("provider");
    let bound = Binder::new(&catalog, Some("app"))
        .bind(&parse_statement(sql).expect("parse"))
        .unwrap_or_else(|error| panic!("bind {sql}: {error}"));
    let plan = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plan");
    let _ = take_exec_counters();
    let answer = Execution::start(plan, &provider, ceiling, Collation::default())
        .and_then(|mut execution| {
            let mut answer = Vec::new();
            while let Some(batch) = execution.next_batch()? {
                for row in batch.selection().selected_rows() {
                    let values = batch.columns().iter().map(|column| column.value_owned(row));
                    answer.push(values.map(|value| value.expect("value")).collect());
                }
            }
            Ok(answer)
        })
        .map_err(|error| error.to_string());
    (now, answer, take_exec_counters())
}

/// Keys at the ends of their types, over rows replaced and deleted since:
/// what the keys leave out of the right side pairs with nothing.
#[test]
fn changed_rows_and_extreme_keys_are_read_through() {
    type Pairs = fn(&Point, &Point) -> bool;
    let cases: [(&str, Pairs, bool); 5] = [
        (
            "a.signed = b.signed",
            |a, b| a.signed.is_some() && a.signed == b.signed,
            true,
        ),
        (
            "a.big = b.big",
            |a, b| a.big.is_some() && a.big == b.big,
            true,
        ),
        (
            "a.signed = b.big",
            |a, b| match (a.signed, b.big) {
                (Some(signed), Some(big)) => u64::try_from(signed) == Ok(big),
                _ => false,
            },
            true,
        ),
        (
            "a.ai = b.ai",
            |a, b| a.text.eq_ignore_ascii_case(&b.text),
            true,
        ),
        // One side under another collation is read whole.
        (
            "a.ai = b.ci COLLATE utf8mb4_0900_ai_ci",
            |a, b| a.text.eq_ignore_ascii_case(&b.text),
            false,
        ),
    ];
    for (on, pairs_up, through) in cases {
        let sql = format!(
            "SELECT a.id, COUNT(b.id) FROM points a LEFT JOIN points b ON {on} \
             WHERE a.id < 400 GROUP BY a.id ORDER BY a.id"
        );
        let (now, answer, counters) = over_points(&sql, 256 << 20);
        let lefts = now.iter().filter(|row| row.id < 400).collect::<Vec<_>>();
        let expected = lefts
            .iter()
            .map(|a| {
                let count = now.iter().filter(|b| pairs_up(a, b)).count() as u64;
                vec![Value::UInt64(a.id), Value::Int64(count.cast_signed())]
            })
            .collect::<Vec<_>>();
        assert_eq!(answer.expect("runs"), expected, "{sql}");
        let reached = now
            .iter()
            .filter(|b| lefts.iter().any(|a| pairs_up(a, b)))
            .count() as u64;
        assert_eq!(counters.counted_join_looks_dropped, 0, "{sql}");
        if through {
            assert_eq!(counters.counted_join_right_rows, reached, "{sql}");
        } else {
            assert_ne!(counters.counted_join_right_rows, reached, "{sql}");
        }
    }
}

/// Whatever the ceiling, a statement whose left side is looked at finishes
/// where the same statement does whose key does not allow a look.
#[test]
fn a_look_never_costs_a_statement_its_memory() {
    let numbered = "(SELECT signed, ROW_NUMBER() OVER (ORDER BY id) AS id, wide FROM points)";
    for (right, on, filter) in [
        // Nothing pairs, and no left row has a key.
        ("points", "a.big = b.signed", "a.big > 5000000"),
        ("points", "a.signed = b.signed", "a.signed IS NULL"),
        ("points", "a.signed = b.signed", "a.id >= 0"),
        // The window holds all of its one partition and cannot spill it.
        (numbered, "a.signed = b.signed", "a.id >= 0"),
        (numbered, "a.signed = b.signed", "a.id < 300"),
        // A filter over two columns, tested once whole batches are read:
        // few of their wide rows pass.
        (
            numbered,
            "a.signed = b.signed",
            "a.wide LIKE CONCAT(a.signed, '%')",
        ),
    ] {
        let statement = |on: &str| {
            format!(
                "SELECT a.id, a.wide, COUNT(b.id) FROM points a LEFT JOIN {right} b ON {on} \
                 WHERE {filter} GROUP BY a.id, a.wide ORDER BY a.id"
            )
        };
        let (looked, plain) = (statement(on), statement(&format!("{on} + 0")));
        let mut finished = 0;
        for ceiling in (1..=24).map(|step| step * (512 << 10)) {
            let (_, answer, counters) = over_points(&looked, ceiling);
            let (_, expected, _) = over_points(&plain, ceiling);
            assert!(counters.counted_join_looks_dropped <= 1, "{looked}");
            if let Ok(expected) = expected {
                assert_eq!(answer, Ok(expected), "{looked} under {ceiling} bytes");
                finished += 1;
            }
        }
        assert!(finished > 0, "{looked}");
    }
}

/// Of a table too large to scan for nothing, only what is found by its key
/// is looked at, and only where the scan reads little beside the ids.
#[test]
fn a_large_table_is_looked_at_by_its_key_alone() {
    const MANY: u64 = 70_000;
    let statement = |filter: &str| {
        format!(
            "SELECT a.id, COUNT(b.id) FROM points a LEFT JOIN points b ON a.id = b.big \
             WHERE {filter} GROUP BY a.id ORDER BY a.id"
        )
    };
    let listed = |ids: u64| {
        let ids = (0..ids).map(|id| (1_000 * id + 1).to_string());
        format!("a.id IN ({})", ids.collect::<Vec<_>>().join(", "))
    };
    for (filter, looked) in [
        (listed(64), true),
        // Sixty-seven runs are read as one span of 66,001 rows.
        (listed(67), false),
        ("a.id >= 0".to_owned(), false),
    ] {
        let sql = statement(&filter);
        let (now, answer, counters) = over_many_points(MANY, &sql, 256 << 20);
        let ids = now
            .iter()
            .map(|row| row.id)
            .filter(|id| match filter.split_once(" IN (") {
                None => true,
                Some((_, ids)) => ids
                    .trim_end_matches(')')
                    .split(", ")
                    .any(|listed| listed.parse() == Ok(*id)),
            })
            .collect::<std::collections::BTreeSet<_>>();
        let mut counts = ids
            .iter()
            .map(|id| (*id, 0_u64))
            .collect::<BTreeMap<_, _>>();
        let mut reached = 0;
        for big in now.iter().filter_map(|row| row.big) {
            if let Some(count) = counts.get_mut(&big) {
                *count += 1;
                reached += 1;
            }
        }
        let expected = counts
            .into_iter()
            .map(|(id, count)| vec![Value::UInt64(id), Value::Int64(count.cast_signed())])
            .collect::<Vec<_>>();
        assert_eq!(answer.expect("runs"), expected, "{filter}");
        // A look would be dropped here for the rows it finds, or have left
        // the right side with those that pair.
        assert_eq!(counters.counted_join_looks_dropped, 0, "{filter}");
        assert_eq!(
            looked,
            counters.counted_join_declined_rows == 0 && counters.counted_join_right_rows == reached,
            "{filter}"
        );
    }
}
