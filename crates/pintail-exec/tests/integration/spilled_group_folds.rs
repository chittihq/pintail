//! Partial aggregates whose groups went to disk.
//!
//! Three paths aggregate a part of a table on its own and merge the finished
//! groups: a segment's fold, the fold of the memtable rows outside every
//! segment, and the inserted rows that extend a memoized answer. When the
//! part's group map outgrew the statement's memory its groups went to disk,
//! and the merge read the rows held in memory, which were none: the answer
//! came back without those groups and without an error. The segment's fold
//! and the memo then kept the short result for statements with memory to
//! spare.
//!
//! Every answer here is compared whole with one computed from the rows
//! themselves.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{
    ExecError, Execution, LogicalPlanner, MemoryScope, MemoryTracker, Optimizer, PhysicalPlanner,
    SnapshotScanProvider, shared_memory_budget, take_exec_counters, take_session_division_warnings,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const MIB: usize = 1 << 20;
/// Room for every answer here without a spill.
const PLENTY: usize = 2048 * MIB;
const SQL: &str = "SELECT tag, COUNT(*), MAX(body) FROM notes GROUP BY tag";

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "tag", DataType::Int64, false),
            Column::new(3, "body", DataType::Utf8, false),
        ],
    )
    .expect("schema")
}

/// A group's count and largest body, by its tag.
type Answer = BTreeMap<i64, (i64, String)>;

struct Notes {
    _directory: tempfile::TempDir,
    table: TableStore,
    catalog: CatalogSnapshot,
    /// What the table holds: each id's tag and body.
    held: BTreeMap<u64, (i64, String)>,
    body: usize,
    version: u64,
}

impl Notes {
    /// One segment per range of ids, each row its own tag, with bodies of
    /// `body` bytes.
    fn new(segments: &[Range<u64>], body: usize) -> Self {
        let directory = tempfile::tempdir().expect("directory");
        let table =
            TableStore::open(directory.path(), schema(), StoreOptions::default()).expect("table");
        let entry = TableEntry::new(
            TableId::new(1),
            "notes",
            schema(),
            TableStatistics::with_row_count(segments.iter().map(|ids| ids.end - ids.start).sum()),
        )
        .expect("entry")
        .with_key_columns([1])
        .expect("key");
        let mut notes = Self {
            _directory: directory,
            table,
            catalog: CatalogSnapshot::new([
                DatabaseEntry::new(DatabaseId::new(1), "app", [entry]).expect("database")
            ])
            .expect("catalog"),
            held: BTreeMap::new(),
            body,
            version: 0,
        };
        for ids in segments {
            let rows = notes.rows(ids.clone());
            notes.table.bulk_ingest_snapshot(rows).expect("segment");
        }
        notes
    }

    /// Writes `ids` into the memtable, over the rows that are there.
    fn write(&mut self, ids: Range<u64>) {
        let rows = self.rows(ids);
        self.table.ingest(rows).expect("write");
    }

    fn rows(&mut self, ids: Range<u64>) -> Vec<StoredRow> {
        self.version += 1;
        ids.map(|id| {
            let tag = i64::try_from(id).expect("small");
            let body = format!("{:06}-{id:0width$}", self.version, width = self.body);
            self.held.insert(id, (tag, body.clone()));
            StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                vec![Value::UInt64(id), Value::Int64(tag), Value::Utf8(body)],
                self.version,
                false,
            )
        })
        .collect()
    }

    /// The answer to [`SQL`], from the rows themselves.
    fn expected(&self) -> Answer {
        let mut answer = Answer::new();
        for (tag, body) in self.held.values() {
            let (count, largest) = answer.entry(*tag).or_default();
            *count += 1;
            if body > largest {
                largest.clone_from(body);
            }
        }
        answer
    }

    /// The engine's answer to [`SQL`] under a statement limit of `limit`
    /// bytes, with what the statement did.
    fn answer(&self, limit: usize) -> (Answer, pintail_exec::ExecCounters) {
        self.answer_to(SQL, limit)
    }

    /// [`Self::answer`] to a statement whose first columns are those of
    /// [`SQL`].
    fn answer_to(&self, sql: &str, limit: usize) -> (Answer, pintail_exec::ExecCounters) {
        let (answer, counters) = self.answer_by(None, sql, limit);
        (answer.expect("answer"), counters)
    }

    /// [`Self::answer_to`] that may fail, by `deadline` at the latest.
    fn answer_by(
        &self,
        deadline: Option<Instant>,
        sql: &str,
        limit: usize,
    ) -> (Result<Answer, ExecError>, pintail_exec::ExecCounters) {
        let snapshot = self.table.snapshot();
        let provider =
            SnapshotScanProvider::new([(DatabaseId::new(1), TableId::new(1), &snapshot)])
                .expect("provider");
        let bound = Binder::new(&self.catalog, Some("app"))
            .bind(&parse_statement(sql).expect("parse"))
            .expect("bind");
        let physical = PhysicalPlanner::plan(
            Optimizer::optimize(LogicalPlanner::plan(bound)),
            Collation::default(),
        )
        .expect("plan");
        let _ = take_exec_counters();
        let mut execution = Execution::start_with_deadline(
            physical,
            &provider,
            limit,
            deadline,
            Collation::default(),
        )
        .expect("execution");
        let mut answer = Answer::new();
        loop {
            let batch = match execution.next_batch() {
                Ok(Some(batch)) => batch,
                Ok(None) => break,
                Err(error) => return (Err(error), take_exec_counters()),
            };
            for row in batch.selection().selected_rows() {
                let value = |column: usize| {
                    batch
                        .column(column)
                        .and_then(|column| column.value_owned(row))
                };
                let (Some(Value::Int64(tag)), Some(Value::Int64(count))) = (value(0), value(1))
                else {
                    panic!("a row of another shape");
                };
                let body = match value(2) {
                    Some(Value::Utf8(body)) => body,
                    None => String::new(),
                    Some(other) => panic!("a body of another type: {other:?}"),
                };
                assert!(
                    answer.insert(tag, (count, body)).is_none(),
                    "group {tag} came twice"
                );
            }
        }
        (Ok(answer), take_exec_counters())
    }
}

/// Fails with what differs, not with both answers whole.
fn assert_same(answer: &Answer, expected: &Answer, when: &str) {
    let missing = expected
        .keys()
        .filter(|tag| !answer.contains_key(*tag))
        .count();
    let wrong = answer
        .iter()
        .filter(|(tag, group)| expected.get(*tag) != Some(*group))
        .count();
    assert!(
        answer == expected,
        "{when}: {missing} of {} groups missing, {wrong} wrong",
        expected.len()
    );
}

/// A clean segment with more groups than the statement can hold, beside one
/// the memtable touches.
#[test]
fn a_segment_whose_groups_spill_is_answered_whole_and_not_kept_short() {
    let mut notes = Notes::new(&[0..60_000, 100_000..100_100], 200);
    notes.write(100_010..100_011);
    let (answer, counters) = notes.answer(48 * MIB);
    assert_same(&answer, &notes.expected(), "under pressure");
    assert_eq!(counters.partial_folds_given_up, 1, "the fold was given up");

    // Another write, so that no memoized answer is replayed: with memory to
    // spare the clean segment comes from its kept fold when it has one.
    notes.write(100_020..100_021);
    let (answer, counters) = notes.answer(PLENTY);
    assert_same(&answer, &notes.expected(), "after a statement that spilled");
    assert_eq!(
        (
            counters.grouped_spans_folded,
            counters.grouped_spans_reused,
            counters.partial_folds_given_up
        ),
        (2, 0, 0),
        "both segments were folded, and no fold had been kept"
    );
}

/// Rows in the memtable outside every segment, with more groups than the
/// statement can hold.
#[test]
fn rows_outside_every_segment_that_spill_are_answered_whole() {
    let settled = 0..100;
    let mut notes = Notes::new(&[settled], 1_000);
    notes.write(1_000..11_000);
    let (answer, counters) = notes.answer(32 * MIB);
    assert_same(&answer, &notes.expected(), "under pressure");
    assert_eq!(counters.partial_folds_given_up, 1, "the fold was given up");
    let (answer, _) = notes.answer(PLENTY);
    assert_same(&answer, &notes.expected(), "after a statement that spilled");
}

/// Inserted rows that extend a memoized answer, with more groups than the
/// statement can hold.
#[test]
fn inserted_rows_that_spill_extend_a_memoized_answer_whole() {
    let settled = 0..100;
    let mut notes = Notes::new(&[settled], 3_000);
    let (answer, _) = notes.answer(PLENTY);
    assert_same(&answer, &notes.expected(), "before the writes");

    notes.write(1_000..5_000);
    let (answer, counters) = notes.answer(32 * MIB);
    assert_same(&answer, &notes.expected(), "under pressure");
    // The memoized answer is not extended, and the rows outside the segment
    // do not fit the fold that is tried next either.
    assert_eq!(counters.partial_folds_given_up, 2, "both were given up");
    assert_eq!(counters.settled_delta_merges, 0, "nothing was extended");
    let (answer, _) = notes.answer(PLENTY);
    assert_same(&answer, &notes.expected(), "after a statement that spilled");
}

/// Segments that fit one by one and not together. A run that gives its fold
/// up keeps none of it: kept folds cost the next run nothing, which then got
/// further before it gave up, until each run held the whole table.
#[test]
fn a_fold_that_does_not_fit_ends_at_the_limit_in_every_run() {
    const SEGMENTS: u64 = 24;
    const RUNS: u64 = 6;
    const ROWS: u64 = 1_000;
    let segments = (0..SEGMENTS)
        .map(|segment| segment * 2 * ROWS..(segment * 2 + 1) * ROWS)
        .collect::<Vec<_>>();
    let mut notes = Notes::new(&segments, 1_000);
    let last = (SEGMENTS - 1) * 2 * ROWS;
    for run in 0..RUNS {
        notes.write(last + run..last + run + 1);
        let (answer, counters) = notes.answer(16 * MIB);
        assert_same(&answer, &notes.expected(), &format!("run {run}"));
        assert_eq!(counters.partial_folds_given_up, 1, "run {run} gave up");
        assert_eq!(counters.grouped_spans_reused, 0, "run {run} reused a fold");
        assert!(
            counters.grouped_spans_folded < SEGMENTS / 2,
            "run {run} folded {} segments before it gave up",
            counters.grouped_spans_folded
        );
    }
    // With room for them the folds are kept, and the answer is the same.
    for run in RUNS..RUNS + 2 {
        notes.write(last + run..last + run + 1);
        let (answer, counters) = notes.answer(PLENTY);
        assert_same(&answer, &notes.expected(), "with memory to spare");
        assert_eq!(
            counters.grouped_spans_reused,
            if run == RUNS { 0 } else { SEGMENTS - 1 }
        );
    }
}

/// The shape whose attempts reserve on the statement's own thread, which
/// waits for the server's memory.
const COUNTS: &str = "SELECT tag, COUNT(*) FROM notes GROUP BY tag";

/// The server's whole budget in these tests.
const SERVER: usize = 256 * MIB;

/// A table with a memoized answer to [`COUNTS`] and rows inserted since.
fn inserted_since_the_memo() -> Notes {
    let settled = 0..100;
    let mut notes = Notes::new(&[settled], 1_000);
    shared_memory_budget().set_limit(SERVER);
    let (answer, _) = notes.answer_to(COUNTS, 128 * MIB);
    assert_eq!(answer.len(), 100, "before the writes");
    notes.write(1_000..5_000);
    notes
}

/// The server's budget is the process's, so each test that fills it gets a
/// process of its own, whatever runs the tests.
#[test]
fn a_full_server_is_waited_for_once() {
    for test in [
        "it_is_waited_for",
        "its_refusal_ends_the_statement",
        "a_time_limit_met_in_the_wait_keeps_the_folds",
    ] {
        let output = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args([
                "--exact",
                &format!("spilled_group_folds::{test}"),
                "--ignored",
            ])
            .output()
            .expect("process");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{test}: {text}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[ignore = "run by a_full_server_is_waited_for_once"]
fn it_is_waited_for() {
    let notes = inserted_since_the_memo();
    // Another statement, which goes on and then ends.
    let other = MemoryTracker::new(PLENTY);
    other.reserve(SERVER - MIB / 4).expect("it fits");
    let held_for = Duration::from_millis(500);
    let started = Instant::now();
    let (answer, counters) = std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(held_for);
            drop(other);
        });
        notes.answer_to(COUNTS, 128 * MIB)
    });
    assert!(
        started.elapsed() >= held_for,
        "answered with the memory held"
    );
    let mut expected = notes.expected();
    for (_, body) in expected.values_mut() {
        body.clear();
    }
    assert_same(&answer, &expected, "after the wait");
    assert_eq!(counters.settled_delta_merges, 1, "the memo was extended");
    assert_eq!(counters.partial_folds_given_up, 0, "nothing was given up");
    assert_eq!(shared_memory_budget().used(), 0, "all was given back");
}

/// A server that stays out of memory ends the statement, as it does on every
/// path: it is not tried again in another way, with another wait each time.
#[test]
#[ignore = "run by a_full_server_is_waited_for_once"]
fn its_refusal_ends_the_statement() {
    let budget = shared_memory_budget();
    for (sql, free) in [(COUNTS, MIB / 4), (SQL, 2 * MIB)] {
        let notes = inserted_since_the_memo();
        // Held by no statement that could give it back, so that the wait
        // ends in its refusal at once and not after a minute.
        budget.reserve(SERVER - free).expect("the budget is empty");
        let (answer, counters) = notes.answer_by(None, sql, 128 * MIB);
        assert!(
            matches!(
                answer,
                Err(ExecError::MemoryLimitExceeded {
                    scope: MemoryScope::Server,
                    ..
                })
            ),
            "{sql}: the server's refusal"
        );
        assert_eq!(counters.partial_folds_given_up, 0, "{sql}: tried again");
        assert_eq!(budget.used(), SERVER - free, "{sql}: something is kept");
        budget.release(SERVER - free);
    }
}

/// A row that warns does so once, however often it was read.
#[test]
fn an_attempt_that_is_given_up_leaves_no_warnings() {
    let settled = 0..100;
    let mut notes = Notes::new(&[settled], 1_000);
    notes.write(1_000..11_000);
    let sql = "SELECT tag, COUNT(*), MAX(body), MIN(id / (tag % 2)) FROM notes GROUP BY tag";
    let _ = take_session_division_warnings();
    let (answer, counters) = notes.answer_to(sql, 32 * MIB);
    assert_same(&answer, &notes.expected(), "under pressure");
    assert_eq!(counters.partial_folds_given_up, 1, "the fold was given up");
    assert_eq!(
        take_session_division_warnings(),
        (50 + 5_000),
        "one warning for each row with an even tag"
    );
}

/// A run that ends at its time limit leaves the folds it finished, so that
/// the next one goes on from them.
#[test]
#[ignore = "run by a_full_server_is_waited_for_once"]
fn a_time_limit_met_in_the_wait_keeps_the_folds() {
    let segments = [0..100, 200..300, 400..500, 600..700];
    let mut notes = Notes::new(&segments, 8);
    notes.write(1_000..11_000);
    shared_memory_budget().set_limit(SERVER);
    // Room for the segments and not for the rows outside them, for which
    // the statement waits until its time is up.
    let other = MemoryTracker::new(PLENTY);
    other.reserve(SERVER - MIB).expect("it fits");
    let deadline = Instant::now() + Duration::from_secs(2);
    let sql = "SELECT tag, COUNT(*), SUM(id) FROM notes GROUP BY tag";
    let (answer, counters) = notes.answer_by(Some(deadline), sql, 128 * MIB);
    assert!(
        matches!(answer, Err(ExecError::QueryTimedOut)),
        "it was to wait: {:?}",
        answer.map(|answer| answer.len())
    );
    assert_eq!(counters.grouped_spans_folded, segments.len() as u64);
    drop(other);
    let (answer, counters) = notes.answer_to(sql, 128 * MIB);
    assert_eq!(answer.len(), 10_400);
    assert_eq!(counters.grouped_spans_reused, segments.len() as u64);
}

/// The fold cannot read a small segment that holds a deleted row, and leaves
/// the table to the general path. The segments before it stay folded.
#[test]
fn a_segment_the_fold_cannot_read_leaves_the_others_folded() {
    let mut notes = Notes::new(&[0..100, 200..300, 400..500], 100);
    notes.write(600..700);
    notes.version += 1;
    notes.held.remove(&650);
    notes
        .table
        .ingest(vec![StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(650)]).expect("key"),
            vec![
                Value::UInt64(650),
                Value::Int64(0),
                Value::Utf8(String::new()),
            ],
            notes.version,
            true,
        )])
        .expect("delete");
    notes.table.flush().expect("flush");
    for (run, reused) in [(0, 0), (1, 3)] {
        notes.write(1_000 + run..1_001 + run);
        let (answer, counters) = notes.answer(PLENTY);
        assert_same(&answer, &notes.expected(), &format!("run {run}"));
        assert_eq!(counters.grouped_spans_reused, reused, "run {run}");
        assert_eq!(counters.grouped_spans_folded, 4 - reused, "run {run}");
    }
}

/// What the statement holds already counts against its limit and does not
/// make the limit smaller: the parts spill where they did without an
/// attempt.
#[test]
fn a_fold_beside_rows_the_statement_holds_is_not_given_up() {
    let settled = 0..100;
    let mut notes = Notes::new(&[settled], 3_000);
    let (answer, _) = notes.answer(PLENTY);
    assert_same(&answer, &notes.expected(), "before the writes");
    notes.write(1_000..3_000);
    // The join holds its right side when it comes to the left one.
    let side = "SELECT tag, COUNT(*) n, MAX(body) body FROM notes";
    let sql = format!(
        "SELECT a.* FROM ({side} GROUP BY tag) a \
         JOIN ({side} WHERE id >= 0 GROUP BY tag) b ON a.tag = b.tag AND a.n = b.n"
    );
    let (answer, counters) = notes.answer_to(&sql, 28 * MIB);
    assert_same(&answer, &notes.expected(), "beside the other side");
    assert_eq!(counters.partial_folds_given_up, 0, "nothing was given up");
    assert_eq!(counters.grouped_spans_folded, 1, "the fold was tried");
}
