//! Statements stopped at every point they can be: after any pull, by a
//! source that fails, and by a cancellation between any two checks. What an
//! operator has reserved by then comes back when the plan is released, all
//! of it and once.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{
    Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value as Stored,
};

use super::{
    BatchStream, ExecError, ExecutionCancellation, MemoryTracker, PhysicalPlan, PhysicalPlanner,
    PullOperator, ScanProvider, build_operator, shared_memory_budget, with_execution_cancellation,
};
use crate::collation::Collation;
use crate::{LogicalPlanner, Optimizer, RecordBatch, Scan, SnapshotScanProvider};

const ROWS: u64 = 6_000;
/// Rows a scan hands on at a time.
const PIECE: usize = 700;
/// What another operator of the statement holds beside the plan: a plan
/// that gives back too much takes it from here.
const OTHERS: usize = 1 << 20;

/// The table's scans in pieces of [`PIECE`] rows. The pull numbered
/// `fails_at`, counted over all scans of the statement, fails.
struct Pieces<'a> {
    inner: &'a SnapshotScanProvider<'a>,
    pulls: Arc<AtomicUsize>,
    fails_at: usize,
}

struct PieceStream {
    inner: Box<dyn BatchStream>,
    waiting: std::collections::VecDeque<RecordBatch>,
    pulls: Arc<AtomicUsize>,
    fails_at: usize,
}

impl ScanProvider for Pieces<'_> {
    fn open_scan(
        &self,
        scan: &Scan,
        memory_limit: usize,
    ) -> Result<Box<dyn BatchStream>, ExecError> {
        self.open_scan_collated(scan, memory_limit, Collation::default())
    }

    fn open_scan_collated(
        &self,
        scan: &Scan,
        memory_limit: usize,
        collation: Collation,
    ) -> Result<Box<dyn BatchStream>, ExecError> {
        Ok(Box::new(PieceStream {
            inner: self
                .inner
                .open_scan_collated(scan, memory_limit, collation)?,
            waiting: std::collections::VecDeque::new(),
            pulls: Arc::clone(&self.pulls),
            fails_at: self.fails_at,
        }))
    }
}

impl BatchStream for PieceStream {
    fn next_batch(&mut self, available_memory: usize) -> Result<Option<RecordBatch>, ExecError> {
        if self.pulls.fetch_add(1, Ordering::Relaxed) == self.fails_at {
            return Err(ExecError::InvalidPhysicalPlan("the source failed"));
        }
        if self.waiting.is_empty() {
            let Some(batch) = self.inner.next_batch(available_memory)? else {
                return Ok(None);
            };
            let rows = batch
                .selection()
                .selected_rows()
                .map(|row| (0, u32::try_from(row).expect("few rows")))
                .collect::<Vec<_>>();
            for picks in rows.chunks(PIECE) {
                let columns = batch
                    .columns()
                    .iter()
                    .map(|column| super::gather::gather(&[column], picks, column.data_type()))
                    .collect::<Result<Vec<_>, _>>()?;
                self.waiting
                    .push_back(RecordBatch::new(picks.len(), columns)?);
            }
        }
        Ok(self.waiting.pop_front())
    }

    fn retained_bytes(&self) -> usize {
        self.waiting
            .iter()
            .map(RecordBatch::estimated_bytes)
            .sum::<usize>()
            + self.inner.retained_bytes()
    }

    fn next_batch_memory_upper_bound(&self, budget: usize) -> usize {
        self.inner.next_batch_memory_upper_bound(budget)
    }
}

/// The table's scans as they are, but that hold more rows ready after every
/// round folded on the pool.
struct Growing<'a>(&'a SnapshotScanProvider<'a>);

struct GrowingStream(Box<dyn BatchStream>, usize);

impl ScanProvider for Growing<'_> {
    fn open_scan(
        &self,
        scan: &Scan,
        memory_limit: usize,
    ) -> Result<Box<dyn BatchStream>, ExecError> {
        let inner = self
            .0
            .open_scan_collated(scan, memory_limit, Collation::default())?;
        Ok(Box::new(GrowingStream(inner, 0)))
    }
}

impl BatchStream for GrowingStream {
    fn next_batch(&mut self, available_memory: usize) -> Result<Option<RecordBatch>, ExecError> {
        self.0.next_batch(available_memory)
    }

    fn retained_bytes(&self) -> usize {
        self.0.retained_bytes() + self.1 * 9_999
    }

    fn next_batch_memory_upper_bound(&self, budget: usize) -> usize {
        self.0.next_batch_memory_upper_bound(budget)
    }

    fn fold_round(
        &mut self,
        available_memory: usize,
        max_batches: usize,
        fold: super::ScanBatchFold<'_>,
    ) -> Result<super::FoldedRound, ExecError> {
        self.1 += 1;
        self.0.fold_round(available_memory, max_batches, fold)
    }
}

/// Where a statement's rows come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum From {
    Pieces,
    Table,
    Growing,
}

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "pair", DataType::Int64, true),
            Column::new(3, "few", DataType::Int64, false),
            Column::new(4, "note", DataType::Utf8, false),
            Column::new(5, "site", DataType::Utf8, false),
            Column::new(6, "taken", DataType::Date32, false),
        ],
    )
    .expect("schema")
}

/// Runs `test` on `sql` planned over a table where two rows share a `pair`,
/// every tenth has none, 1,200 share a `few` and eight or nine a `site`.
fn planned<T>(sql: &str, test: impl FnOnce(&PhysicalPlan, &SnapshotScanProvider<'_>) -> T) -> T {
    let directory = tempfile::tempdir().expect("directory");
    let options = StoreOptions {
        block_rows: 256,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("table");
    let row = |id: u64| {
        let signed = i64::try_from(id).expect("small");
        let pair = if id.is_multiple_of(10) {
            Stored::Null
        } else {
            Stored::Int64(signed / 2)
        };
        StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
            vec![
                Stored::UInt64(id),
                pair,
                Stored::Int64(signed % 5),
                Stored::Utf8(format!("note {id} {}", "x".repeat(100))),
                Stored::Utf8(format!("site {}", id % 700)),
                Stored::Utf8(format!("{}-{:02}-11", 2_020 + id % 4, id % 12 + 1)),
            ],
            1,
            false,
        )
    };
    table
        .bulk_ingest_snapshot((0..ROWS - 1_000).map(row).collect())
        .expect("ingest");
    table
        .ingest((ROWS - 1_000..ROWS).map(row).collect())
        .expect("ingest");
    let snapshot = table.snapshot();
    let entry = TableEntry::new(
        TableId::new(1),
        "readings",
        schema(),
        TableStatistics::with_row_count(ROWS),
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
    let mut plan = PhysicalPlanner::plan(
        Optimizer::optimize(LogicalPlanner::plan(bound)),
        Collation::default(),
    )
    .expect("plan");
    estimate_sides(&mut plan);
    test(&plan, &provider)
}

/// Takes the sides of a join right beneath an aggregate for a table's rows
/// each, which is what has its count tried.
fn estimate_sides(plan: &mut PhysicalPlan) {
    match plan {
        PhysicalPlan::Project { input, .. }
        | PhysicalPlan::Filter { input, .. }
        | PhysicalPlan::Sort { input, .. } => estimate_sides(input),
        PhysicalPlan::HashAggregate { input, .. } => {
            if let PhysicalPlan::HashJoin {
                probe_estimate,
                build_estimate,
                ..
            } = &mut **input
            {
                (*probe_estimate, *build_estimate) = (Some(ROWS), Some(ROWS));
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy, Debug)]
enum Stop {
    /// By a parent that has its rows after so many pulls.
    Pulls(usize),
    /// By the source, at its pull of this number.
    Source(usize),
    /// By a cancellation, at the check of this number.
    Check(usize),
}

struct Ended {
    /// Whether it ran to its end before it was stopped.
    whole: bool,
    pulls: usize,
    source_pulls: usize,
    checks: usize,
    /// What the released plan left charged, or gave back that was others'.
    off_by: i128,
}

fn stopped(
    plan: &PhysicalPlan,
    provider: &SnapshotScanProvider<'_>,
    from: From,
    limit: usize,
    stop: Stop,
) -> Ended {
    let pulls = Arc::new(AtomicUsize::new(0));
    let source = Pieces {
        inner: provider,
        pulls: Arc::clone(&pulls),
        fails_at: match stop {
            Stop::Source(at) => at,
            _ => usize::MAX,
        },
    };
    let growing = Growing(provider);
    let source: &dyn ScanProvider = match from {
        From::Pieces => &source,
        From::Table => provider,
        From::Growing => &growing,
    };
    let cancellation = ExecutionCancellation::new();
    let memory =
        with_execution_cancellation(cancellation.clone(), || MemoryTracker::new(OTHERS + limit));
    memory.reserve(OTHERS).expect("room");
    let checks = match stop {
        Stop::Check(at) => at,
        _ => usize::MAX / 2,
    };
    cancellation.cancel_after(checks);
    let mut ended = Ended {
        whole: false,
        pulls: 0,
        source_pulls: 0,
        checks: 0,
        off_by: 0,
    };
    let run = |ended: &mut Ended| -> Result<Option<PullOperator>, ExecError> {
        with_execution_cancellation(cancellation.clone(), || {
            let mut root = build_operator(plan.clone(), source, &memory, Collation::default())?.0;
            let outcome = loop {
                if matches!(stop, Stop::Pulls(most) if ended.pulls == most) {
                    break Ok(());
                }
                match root.next_batch(&memory) {
                    Ok(Some(_)) => {
                        ended.pulls += 1;
                        assert!(memory.used() >= OTHERS, "gave back what is others'");
                    }
                    Ok(None) => {
                        ended.whole = true;
                        break Ok(());
                    }
                    Err(error) => break Err(error),
                }
            };
            root.release_reservations(&memory);
            outcome.map(|()| Some(root))
        })
    };
    let outcome = run(&mut ended);
    match (stop, &outcome) {
        (_, Ok(_))
        | (Stop::Source(_), Err(_))
        | (Stop::Check(_), Err(ExecError::QueryCancelled)) => {}
        (_, Err(error)) => panic!("{stop:?} under {limit}: {error}"),
    }
    ended.checks = checks.saturating_sub(cancellation.checks_left());
    ended.source_pulls = pulls.load(Ordering::Relaxed);
    let used = i128::try_from(memory.held_by_operators()).expect("small");
    ended.off_by = used - i128::try_from(OTHERS).expect("small");
    ended
}

/// Up to `most` numbers under `end`, the first few always among them.
fn spread(end: usize, most: usize) -> impl Iterator<Item = usize> {
    let step = end.div_ceil(most).max(1);
    (0..end).filter(move |at| *at < 6 || at.is_multiple_of(step))
}

/// A statement, the most its finished groups or rows may stay charged for
/// after a release, and whether it can run in a megabyte. The operators that
/// make such rows do not know what they hold; it goes with the statement.
struct Statement {
    finished: usize,
    small: bool,
    sql: &'static str,
}

const fn statement(finished: usize, small: bool, sql: &'static str) -> Statement {
    Statement {
        finished,
        small,
        sql,
    }
}

const STATEMENTS: &[Statement] = &[
    statement(0, true, "SELECT id, note FROM readings"),
    statement(
        0,
        true,
        "SELECT a.id, b.note FROM readings a JOIN readings b ON a.pair = b.pair",
    ),
    statement(
        0,
        true,
        "SELECT a.id, b.note FROM readings a LEFT JOIN readings b ON a.pair = b.pair",
    ),
    statement(
        0,
        true,
        "SELECT a.id, a.note FROM readings a WHERE NOT EXISTS \
         (SELECT 1 FROM readings b WHERE b.pair = a.pair AND b.id > 4000)",
    ),
    statement(
        0,
        false,
        "SELECT a.id, b.note FROM readings a JOIN readings b ON a.few = b.few AND a.id < 40",
    ),
    // Counted, and given up; and the same with nothing to join.
    statement(
        6_000_000,
        false,
        "SELECT a.pair, COUNT(d.note) FROM readings a LEFT JOIN \
         (SELECT pair, id, MAX(note) AS note FROM readings GROUP BY pair, id) d \
         ON a.pair = d.pair GROUP BY a.pair",
    ),
    statement(
        0,
        true,
        "SELECT a.id, COUNT(d.note) FROM \
         (SELECT id, pair FROM readings WHERE note = 'none' GROUP BY id, pair) a LEFT JOIN \
         (SELECT pair, id, MAX(note) AS note FROM readings GROUP BY pair, id) d \
         ON a.pair = d.pair GROUP BY a.id",
    ),
    // A side that is not read as the other is empty.
    statement(
        0,
        true,
        "SELECT a.id, d.note FROM \
         (SELECT id, pair FROM readings WHERE note = 'none' GROUP BY id, pair) a LEFT JOIN \
         (SELECT b.pair, c.note FROM readings b JOIN readings c ON c.pair = b.pair) d \
         ON a.pair = d.pair",
    ),
    statement(
        0,
        true,
        "SELECT d.pair, a.id FROM \
         (SELECT b.pair, c.note FROM readings b JOIN readings c ON c.pair = b.pair) d JOIN \
         (SELECT id, pair FROM readings WHERE note = 'none' GROUP BY id, pair) a \
         ON a.pair = d.pair",
    ),
    statement(
        2_600_000,
        true,
        "SELECT pair, MAX(note), COUNT(DISTINCT few) FROM readings GROUP BY pair",
    ),
    statement(0, false, "SELECT id, note FROM readings ORDER BY note"),
    statement(1_050_000, false, "SELECT DISTINCT pair, note FROM readings"),
    statement(
        1_050_000,
        true,
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY few ORDER BY note) FROM readings",
    ),
    statement(
        380_000,
        false,
        "SELECT note FROM readings WHERE id < 1500 EXCEPT SELECT note FROM readings WHERE id < 900",
    ),
    statement(
        1_000,
        true,
        "SELECT a.id, b.id FROM readings a JOIN readings b WHERE b.id < 3",
    ),
    // Grouped by the build side, which stops with rows in hand.
    statement(
        1_000,
        false,
        "SELECT d.pair, COUNT(a.id) FROM readings a JOIN \
         (SELECT pair FROM readings WHERE pair + 0 >= 0 LIMIT 5) d \
         ON a.pair = d.pair GROUP BY d.pair",
    ),
    statement(
        1_000,
        false,
        "SELECT d.pair, COUNT(a.id) FROM readings a JOIN \
         (SELECT b.pair FROM readings b JOIN readings c ON b.pair = c.pair LIMIT 5) d \
         ON a.pair = d.pair GROUP BY d.pair",
    ),
    statement(
        1_000,
        false,
        "SELECT DISTINCT t.pair FROM (SELECT a.pair FROM readings a \
         JOIN readings b ON a.pair = b.pair LIMIT 5) t",
    ),
    statement(
        40_000,
        false,
        "SELECT t.pair FROM (SELECT a.pair FROM readings a \
         JOIN readings b ON a.pair = b.pair LIMIT 5) t \
         EXCEPT SELECT u.pair FROM (SELECT pair FROM readings LIMIT 2) u",
    ),
    // A range join, and a subquery for each row, over a side that stops.
    statement(
        2_000,
        false,
        "SELECT t.id, u.id FROM (SELECT a.id FROM readings a \
         JOIN readings b ON a.pair = b.pair LIMIT 5) t JOIN \
         (SELECT id FROM readings LIMIT 5) u ON t.id < u.id OR t.id + u.id = 3",
    ),
    statement(
        2_000,
        false,
        "SELECT t.id, (SELECT COUNT(*) FROM readings r JOIN readings s ON s.id = r.id \
         WHERE r.id = t.id AND s.few >= t.pair - t.pair) FROM (SELECT a.id, a.pair \
         FROM readings a JOIN readings b ON a.pair = b.pair LIMIT 5) t",
    ),
    statement(
        2_000,
        false,
        "SELECT t.id FROM (SELECT a.id, a.pair \
         FROM readings a JOIN readings b ON a.pair = b.pair LIMIT 5) t WHERE t.id >= \
         (SELECT COUNT(*) FROM readings r JOIN readings s ON s.id = r.id \
         WHERE r.id = t.id AND s.few > t.pair - t.pair) - 2",
    ),
    statement(
        0,
        false,
        "SELECT a.id, b.note FROM readings a JOIN readings b ON a.pair = b.pair \
         WHERE EXISTS (SELECT 1 FROM readings c WHERE c.id = a.id)",
    ),
    statement(
        0,
        false,
        "SELECT a.id, b.note FROM readings a JOIN readings b ON a.pair = b.pair \
         WHERE b.pair % 7 = 0",
    ),
    statement(
        0,
        true,
        "SELECT id, note FROM readings WHERE pair IN (SELECT id FROM readings) LIMIT 5",
    ),
    // The left side is looked at first, and the count is given up.
    statement(
        6_000_000,
        false,
        "SELECT a.id, COUNT(d.note) FROM readings a JOIN \
         (SELECT pair, id, MAX(note) AS note FROM readings GROUP BY pair, id) d \
         ON a.pair = d.pair WHERE a.id < 200 GROUP BY a.id",
    ),
    statement(
        1_000,
        false,
        "SELECT few, COUNT(DISTINCT id), SUM(id) FROM readings GROUP BY few",
    ),
    // Folded on the pool, in rounds that read the scan as they go.
    statement(
        150_000,
        false,
        "SELECT site, COUNT(*), SUM(id) FROM readings GROUP BY site",
    ),
    statement(
        150_000,
        false,
        "SELECT site, COUNT(DISTINCT id) FROM readings GROUP BY site",
    ),
    statement(
        20_000,
        false,
        "SELECT YEAR(taken) y, MONTH(taken) m, COUNT(*), SUM(id) FROM readings GROUP BY y, m",
    ),
];

/// Stopped by a parent that has its rows, a plan gives back all it holds but
/// for its finished groups and rows. However it is stopped it never gives
/// back more: what is taken from others lets the budget admit more than there
/// is. One that fails or is cancelled part-way may keep a charge that only
/// the operator at work knew of; it goes with the statement, whose budget is
/// square once its tracker is gone.
#[test]
fn a_stopped_statement_gives_back_what_it_took_and_no_more() {
    let _serial = super::budget_serial::Serial::acquire();
    let before = shared_memory_budget().used();
    let mut wrong = Vec::new();
    for Statement {
        finished,
        small,
        sql,
    } in STATEMENTS
    {
        planned(sql, |plan, provider| {
            for (from, limit) in [
                (From::Pieces, 1 << 20),
                (From::Pieces, 64 << 20),
                (From::Table, 64 << 20),
                (From::Growing, 64 << 20),
            ] {
                if limit == 1 << 20 && !small {
                    continue;
                }
                let whole = stopped(plan, provider, from, limit, Stop::Pulls(usize::MAX));
                assert!(whole.whole && whole.checks > 10, "{sql}");
                let stops = spread(whole.pulls + 1, 10)
                    .map(Stop::Pulls)
                    .chain(spread(whole.source_pulls, 8).map(Stop::Source))
                    .chain(spread(whole.checks, 20).map(Stop::Check))
                    .chain([Stop::Pulls(usize::MAX)]);
                let mut early = 0;
                for stop in stops {
                    let ended = stopped(plan, provider, from, limit, stop);
                    early += usize::from(!ended.whole);
                    let off_by = ended.off_by;
                    let most = i128::try_from(*finished).expect("small");
                    let kept = off_by > most && matches!(stop, Stop::Pulls(_));
                    if off_by < 0 || kept {
                        wrong.push(format!("{off_by} {stop:?} {from:?} {limit} {sql}"));
                    }
                    assert_eq!(shared_memory_budget().used(), before, "{sql}, {stop:?}");
                }
                assert!(early > 6, "{sql} was stopped {early} times");
            }
        });
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// A join that goes to disk leaves the scans it still reads their room,
/// whatever the limit: what it writes through is a megabyte if it is let.
#[test]
fn a_join_on_disk_leaves_its_scans_their_room() {
    let _serial = super::budget_serial::Serial::acquire();
    for sql in [
        "SELECT a.id, b.note FROM readings a JOIN readings b ON a.pair = b.pair",
        "SELECT a.id, b.note FROM readings a LEFT JOIN readings b ON a.pair = b.pair",
    ] {
        planned(sql, |plan, provider| {
            let rows = |limit: usize| {
                let memory = MemoryTracker::new(limit);
                let mut root =
                    build_operator(plan.clone(), provider, &memory, Collation::default())?.0;
                let mut rows = 0;
                while let Some(batch) = root.next_batch(&memory)? {
                    rows += batch.visible_row_count();
                }
                root.release_reservations(&memory);
                Ok::<_, ExecError>(rows)
            };
            let all = rows(64 << 20).expect("room for all");
            for limit in (1_000..=3_000).step_by(20) {
                match rows(limit << 10) {
                    Ok(some) => assert_eq!(some, all, "{limit} KB: {sql}"),
                    Err(error) => panic!("{limit} KB: {error}: {sql}"),
                }
            }
        });
    }
}

/// A projection put off until the limit has its rows is done with its input
/// by then, and with all that input made.
#[test]
fn a_projection_put_off_gives_its_input_back() {
    let sql = "SELECT g.pair, g.note, (SELECT COUNT(*) FROM readings r \
               JOIN readings s ON s.id = r.id WHERE r.id = g.pair AND s.few + 0 >= g.pair - g.pair) \
               FROM (SELECT pair, MAX(note) AS note FROM readings GROUP BY pair) g \
               ORDER BY g.pair LIMIT 5";
    planned(sql, |plan, provider| {
        let memory = MemoryTracker::new(64 << 20);
        let mut root = build_operator(plan.clone(), provider, &memory, Collation::default())
            .expect("runs")
            .0;
        assert!(matches!(root, PullOperator::Rows { .. }), "it is put off");
        let page = root.next_batch(&memory).expect("reads").expect("rows");
        assert_eq!(page.visible_row_count(), 5);
        let held = memory.held_by_operators();
        assert!(held < 10_000, "{held} bytes for five rows");
        assert!(memory.peak() > 500_000, "{}", memory.peak());
    });
}
