//! A chain of joins that fans out below an aggregate probes a round of
//! probe batches on the pool at once, each batch on its own worker. The
//! answer must be the one the serial probe gives, row for row and in the
//! same order: a LEFT join with a residual ON predicate, a composite key,
//! probe rows that find nothing, and a fan-out wide enough that one probe
//! batch yields several output batches.
//!
//! The measurement is `#[ignore]`d:
//! `cargo test --profile recovery -p pintail-exec --test integration join_probe_rounds::
//! -- --ignored --nocapture`.

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{
    BatchStream, ExecError, Execution, LogicalPlanner, Optimizer, PhysicalPlanner, RecordBatch,
    Scan, ScanProvider, SnapshotScanProvider, shared_memory_budget,
};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

fn schema(columns: &[(&str, DataType)]) -> TableSchema {
    TableSchema::new(
        1,
        columns
            .iter()
            .zip(1_u32..)
            .map(|((name, data_type), id)| Column::new(id, *name, *data_type, id != 1))
            .collect(),
    )
    .expect("schema")
}

fn members_schema() -> TableSchema {
    schema(&[
        ("id", DataType::UInt64),
        ("team", DataType::UInt64),
        ("since", DataType::DateTime64 { fsp: 0 }),
    ])
}

fn steps_schema() -> TableSchema {
    schema(&[("id", DataType::UInt64), ("team", DataType::UInt64)])
}

fn sessions_schema() -> TableSchema {
    schema(&[
        ("id", DataType::UInt64),
        ("step", DataType::UInt64),
        ("held", DataType::DateTime64 { fsp: 0 }),
    ])
}

fn marks_schema() -> TableSchema {
    schema(&[
        ("id", DataType::UInt64),
        ("session", DataType::UInt64),
        ("member", DataType::UInt64),
        ("present", DataType::Int64),
    ])
}

fn stamp(day: u64) -> Value {
    Value::Utf8(format!(
        "2026-{:02}-{:02} 10:00:00",
        1 + day / 28 % 12,
        1 + day % 28
    ))
}

struct Fixture {
    _directory: tempfile::TempDir,
    tables: Vec<TableStore>,
    catalog: CatalogSnapshot,
}

impl Fixture {
    #[allow(clippy::too_many_lines)]
    fn new(members: u64) -> Self {
        let teams = (members / 40).max(1);
        let steps = teams * 6;
        let sessions = steps * 5;
        let directory = tempfile::tempdir().expect("directory");
        let data: [(&str, TableSchema, Vec<Vec<Value>>); 4] = [
            (
                "members",
                members_schema(),
                (0..members)
                    .map(|id| {
                        vec![
                            Value::UInt64(id),
                            if id % 29 == 0 {
                                Value::Null
                            } else {
                                Value::UInt64(id % teams)
                            },
                            if id % 3 == 0 {
                                Value::Null
                            } else {
                                stamp(id % 200)
                            },
                        ]
                    })
                    .collect(),
            ),
            (
                "steps",
                steps_schema(),
                (0..steps)
                    .map(|id| vec![Value::UInt64(id), Value::UInt64(id % teams)])
                    .collect(),
            ),
            (
                "sessions",
                sessions_schema(),
                (0..sessions)
                    .map(|id| {
                        vec![
                            Value::UInt64(id),
                            Value::UInt64(id % steps),
                            stamp(id * 7 % 330),
                        ]
                    })
                    .collect(),
            ),
            (
                "marks",
                marks_schema(),
                (0..members * 4)
                    .map(|id| {
                        vec![
                            Value::UInt64(id),
                            Value::UInt64(id * 13 % sessions),
                            Value::UInt64(id / 4),
                            Value::Int64(i64::from(id % 5 != 0)),
                        ]
                    })
                    .collect(),
            ),
        ];
        let mut tables = Vec::new();
        let mut entries = Vec::new();
        for ((name, schema, rows), id) in data.into_iter().zip(1_u64..) {
            let count = rows.len() as u64;
            let mut table = TableStore::open(
                directory.path().join(name),
                schema.clone(),
                StoreOptions::default(),
            )
            .expect("table");
            table
                .bulk_ingest_snapshot(
                    rows.into_iter()
                        .zip(0_u64..)
                        .map(|(values, key)| {
                            StoredRow::new(
                                PrimaryKey::new(vec![KeyPart::UInt64(key)]).expect("key"),
                                values,
                                key + 1,
                                false,
                            )
                        })
                        .collect(),
                )
                .expect("rows");
            tables.push(table);
            entries.push(
                TableEntry::new(
                    TableId::new(id),
                    name,
                    schema,
                    TableStatistics::with_row_count(count),
                )
                .expect("entry")
                .with_key_columns([1])
                .expect("key"),
            );
        }
        Self {
            _directory: directory,
            tables,
            catalog: CatalogSnapshot::new([
                DatabaseEntry::new(DatabaseId::new(1), "app", entries).expect("database")
            ])
            .expect("catalog"),
        }
    }

    fn run(&self, sql: &str) -> Vec<String> {
        let mut rows = Vec::new();
        self.each_row(1 << 31, sql, |row| rows.push(row));
        rows
    }

    fn try_run(&self, memory: usize, sql: &str) -> Result<Vec<String>, String> {
        let mut rows = Vec::new();
        self.try_each_row(memory, sql, |row| rows.push(row))?;
        Ok(rows)
    }

    fn each_row(&self, memory: usize, sql: &str, take: impl FnMut(String)) {
        self.try_each_row(memory, sql, take)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }

    fn try_each_row(
        &self,
        memory: usize,
        sql: &str,
        take: impl FnMut(String),
    ) -> Result<(), String> {
        self.read_through(memory, sql, take, |tables| Box::new(tables))
    }

    /// [`Self::try_each_row`] with the tables read through what `through`
    /// makes of them.
    fn read_through(
        &self,
        memory: usize,
        sql: &str,
        mut take: impl FnMut(String),
        through: impl for<'t> FnOnce(SnapshotScanProvider<'t>) -> Box<dyn ScanProvider + 't>,
    ) -> Result<(), String> {
        let snapshots = self
            .tables
            .iter()
            .map(TableStore::snapshot)
            .collect::<Vec<_>>();
        let provider = SnapshotScanProvider::new(
            snapshots
                .iter()
                .zip(1_u64..)
                .map(|(snapshot, id)| (DatabaseId::new(1), TableId::new(id), snapshot)),
        )
        .expect("provider");
        let provider = through(provider);
        let bound = Binder::new(&self.catalog, Some("app"))
            .bind(&parse_statement(sql).expect("parse"))
            .unwrap_or_else(|error| panic!("bind {sql}: {error}"));
        let physical = PhysicalPlanner::plan(
            Optimizer::optimize(LogicalPlanner::plan(bound)),
            Collation::default(),
        )
        .expect("plan");
        let mut execution =
            Execution::start(physical, provider.as_ref(), memory, Collation::default())
                .map_err(|error| error.to_string())?;
        while let Some(batch) = execution.next_batch().map_err(|error| error.to_string())? {
            for row in batch.selection().selected_rows() {
                take(format!(
                    "{:?}",
                    (0..batch.columns().len())
                        .map(|column| batch
                            .column(column)
                            .and_then(|column| column.value(row))
                            .cloned())
                        .collect::<Vec<_>>()
                ));
            }
        }
        Ok(())
    }
}

/// `work` on a pool of one thread, where every probe is serial. The fixture
/// is built there too: a table store cannot be shared across threads.
fn on_one_thread<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    on_threads(1, work)
}

/// `work` on a pool of `threads`, however many cores the host has.
fn on_threads<T: Send>(threads: usize, work: impl FnOnce() -> T + Send) -> T {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("pool")
        .install(work)
}

/// Rows straight out of the join chain, in the order it emits them.
const ROWS: &str = "SELECT m.id, st.id, se.id, mk.id, mk.present FROM members m \
     LEFT JOIN steps st ON st.team = m.team \
     LEFT JOIN sessions se ON se.step = st.id AND se.held >= COALESCE(m.since, '1900-01-01') \
     LEFT JOIN marks mk ON mk.session = se.id AND mk.member = m.id";

/// The chain under an aggregate that counts across the fan-out.
const GROUPED: &str = "SELECT m.team, m.id, COUNT(DISTINCT st.id), COUNT(DISTINCT se.id), \
     SUM(CASE WHEN mk.id IS NOT NULL AND mk.present = 1 THEN 1 ELSE 0 END), COUNT(*) \
     FROM members m \
     LEFT JOIN steps st ON st.team = m.team \
     LEFT JOIN sessions se ON se.step = st.id AND se.held >= COALESCE(m.since, '1900-01-01') \
     LEFT JOIN marks mk ON mk.session = se.id AND mk.member = m.id \
     GROUP BY m.team, m.id ORDER BY m.id";

#[test]
fn a_round_on_the_pool_answers_as_the_serial_probe_does() {
    let fixture = Fixture::new(24_000);
    for sql in [ROWS, GROUPED] {
        let serial = on_one_thread(|| Fixture::new(24_000).run(sql));
        let pooled = fixture.run(sql);
        assert!(serial.len() >= 24_000, "{}", serial.len());
        assert_eq!(serial.len(), pooled.len(), "{sql}");
        assert!(serial == pooled, "{sql}: the rows or their order moved");
    }
}

/// A round whose output has no room ends where the room does, and the join
/// goes on from there: the same rows in the same order.
#[test]
fn a_round_without_room_for_its_output_answers_the_same() {
    // A round is as wide as the pool. On the four cores of a small host it
    // has room enough, and none is cut.
    on_threads(16, rounds_without_room_answer_the_same);
}

fn rounds_without_room_answer_the_same() {
    use std::hash::{Hash, Hasher};
    let fixture = Fixture::new(48_000);
    let answer = |megabytes: usize| {
        let mut hash = std::hash::DefaultHasher::new();
        let mut rows = 0_u64;
        let _ = pintail_exec::take_exec_counters();
        fixture.each_row(
            megabytes << 20,
            "SELECT m.id, n.id, o.id, m.since FROM members m \
             JOIN members n ON n.team % 3 = m.team % 3 AND n.id <= 30 \
             JOIN members o ON o.team % 3 = m.team % 3 AND o.id <= 90",
            |row| {
                row.hash(&mut hash);
                rows += 1;
            },
        );
        let cut = pintail_exec::take_exec_counters().probe_rounds_cut;
        println!("{megabytes} MB: {rows} rows, {cut} rounds cut");
        ((rows, hash.finish()), cut)
    };
    let (all, uncut) = answer(1 << 14);
    assert_eq!(uncut, 0);
    assert!(all.0 > 5_000_000);
    let (rows, cut) = answer(90);
    assert_eq!(all, rows, "the rows or their order moved");
    assert!(cut > 0, "no round was cut");
}

/// Workers share what the statement has left, so one of them can lack what
/// it would have alone: whatever limit the serial probe answers under, the
/// pool answers under too, with the same rows and the same end.
#[test]
fn a_round_refuses_nothing_that_the_serial_probe_answers() {
    // Batches of two rows that each meet the whole other side, which is
    // wide: a step takes about fifty megabytes and makes thirty, so where
    // one of the first steps is charged a second one has too little.
    let few = (1..=16)
        .map(|id| {
            format!(
                "SELECT id, team * 0 AS one FROM steps WHERE id IN ({}, {})",
                id * 2,
                id * 2 + 1
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let sql = format!(
        "SELECT m.id, n.id, LENGTH(n.wide) FROM ({few}) m \
         JOIN (SELECT id, id * 0 AS one, REPEAT('x', 3000) AS wide FROM members) n \
         ON n.one = m.one AND n.id + m.id < 9600"
    );
    let limits = (108..=124).step_by(4).collect::<Vec<_>>();
    let answer = |fixture: &Fixture, megabytes: usize| {
        use std::hash::{Hash, Hasher};
        let mut hash = std::hash::DefaultHasher::new();
        let mut rows = 0_u64;
        fixture
            .try_each_row(megabytes << 20, &sql, |row| {
                row.hash(&mut hash);
                rows += 1;
            })
            .map(|()| (rows, hash.finish()))
    };
    let fixture = Fixture::new(16_000);
    let serial = on_one_thread(|| {
        let fixture = Fixture::new(16_000);
        limits
            .iter()
            .map(|megabytes| answer(&fixture, *megabytes))
            .collect::<Vec<_>>()
    });
    let mut answered = 0;
    for (megabytes, serial) in limits.iter().zip(serial) {
        for _ in 0..3 {
            let pooled = answer(&fixture, *megabytes);
            println!("{megabytes} MB: {serial:?} and {pooled:?}");
            match (&serial, &pooled) {
                (Ok(serial), Ok(pooled)) => {
                    assert!(serial == pooled, "{megabytes} MB: other rows");
                    answered += 1;
                }
                (Ok(_), Err(error)) => panic!("{megabytes} MB: only the pool refuses: {error}"),
                (Err(_), _) => {}
            }
        }
    }
    assert!(answered > 0, "the serial probe answered under no limit");
}

/// A row that fails behind the ones a LIMIT asks for is not reached.
#[test]
fn a_round_does_not_fail_on_rows_the_serial_probe_never_reaches() {
    // Eight batches, of which the seventh holds the first row that fails.
    let parts = (0..8)
        .map(|part| {
            format!(
                "SELECT id FROM members WHERE id >= {} AND id < {}",
                part * 6_000,
                (part + 1) * 6_000
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let fixture = Fixture::new(48_000);
    // In the join, and in what it reads.
    for failing in [
        &format!(
            "SELECT m.id, n.id FROM ({parts}) m \
             JOIN members n ON n.id = m.id AND 9223372036854775807 + (m.id + n.id >= 80000) > 0"
        ),
        &format!(
            "SELECT m.id, n.id, m.big FROM \
             (SELECT id, 9223372036854775807 + (id >= 40000) AS big FROM ({parts}) p) m \
             JOIN members n ON n.id = m.id"
        ),
    ] {
        let limited = format!("{failing} LIMIT 20000");
        let serial = on_one_thread(|| {
            let fixture = Fixture::new(48_000);
            [failing, &limited].map(|sql| fixture.try_run(1 << 31, sql))
        });
        assert!(
            serial[0].is_err() && serial[1].is_ok(),
            "{:?}",
            serial[0].as_ref().err()
        );
        for (sql, serial) in [failing, &limited].iter().zip(serial) {
            assert!(fixture.try_run(1 << 31, sql) == serial, "{sql}");
        }
    }
}

/// Reads of the first table: before each, what the server counts as used,
/// and the bytes the reads before it handed out.
type Reads = std::sync::Arc<std::sync::Mutex<Vec<(usize, usize)>>>;

struct Watched<'t> {
    tables: SnapshotScanProvider<'t>,
    reads: Reads,
}

impl ScanProvider for Watched<'_> {
    fn open_scan(
        &self,
        scan: &Scan,
        memory_limit: usize,
    ) -> Result<Box<dyn BatchStream>, ExecError> {
        let mut stream = self.tables.open_scan(scan, memory_limit)?;
        Ok(if scan.table.table_name == "members" {
            // Each batch four times, and nothing held but them, so that what
            // is counted beside them is the join's.
            let mut batches = Vec::new();
            while let Some(batch) = stream.next_batch(memory_limit)? {
                batches.extend(std::iter::repeat_n(batch, 4));
            }
            Box::new(WatchedStream {
                batches: batches.into_iter(),
                reads: Reads::clone(&self.reads),
                handed: 0,
            })
        } else {
            stream
        })
    }
}

struct WatchedStream {
    batches: std::vec::IntoIter<RecordBatch>,
    reads: Reads,
    handed: usize,
}

impl BatchStream for WatchedStream {
    fn next_batch(&mut self, _: usize) -> Result<Option<RecordBatch>, ExecError> {
        self.reads
            .lock()
            .expect("reads")
            .push((shared_memory_budget().used(), self.handed));
        let batch = self.batches.next();
        self.handed += batch.as_ref().map_or(0, RecordBatch::estimated_bytes);
        Ok(batch)
    }

    fn retained_bytes(&self) -> usize {
        0
    }

    fn next_batch_memory_upper_bound(&self, _: usize) -> usize {
        0
    }
}

/// What a round holds is off the statement's limit while its input reads,
/// and on the server's budget all the same: other statements would take the
/// room a second time.
#[test]
fn what_a_round_holds_is_counted_while_its_input_reads() {
    const WIDTH: usize = 4;
    shared_memory_budget().set_limit(1 << 40);
    let reads = Reads::default();
    let rows = rayon::ThreadPoolBuilder::new()
        .num_threads(WIDTH)
        .build()
        .expect("pool")
        .install(|| {
            let fixture = Fixture::new(600_000);
            let mut rows = 0_u64;
            fixture
                .read_through(
                    1 << 31,
                    "SELECT m.id, m.since, s.id FROM members m LEFT JOIN steps s ON s.id = m.id",
                    |_| rows += 1,
                    |tables| {
                        Box::new(Watched {
                            tables,
                            reads: Reads::clone(&reads),
                        })
                    },
                )
                .expect("answer");
            rows
        });
    assert_eq!(rows, 4 * 600_000);
    let reads = reads.lock().expect("reads");
    println!("{reads:?}");
    // From one read to the next inside a round, what was handed out in
    // between is held: every round but the last has such reads.
    let batches = reads.len() - 1;
    let counted = reads
        .windows(2)
        .filter(|pair| {
            let handed = pair[1].1 - pair[0].1;
            handed > 0 && pair[1].0 >= pair[0].0 + handed
        })
        .count();
    assert!(
        batches >= 4 * WIDTH,
        "{batches} batches make too few rounds"
    );
    assert!(
        counted >= batches / 2,
        "{counted} of {batches} reads found the batch before them counted"
    );
}

/// What a round has read ahead takes no room from the operators that make
/// the batches after it.
#[test]
fn a_round_leaves_its_input_the_room_the_serial_probe_leaves() {
    // Wide batches a round reads ahead, and behind them the batches of
    // another join, each of which takes far more to make.
    let plain = (0..12)
        .map(|part| {
            format!(
                "SELECT id, REPEAT('y', 3000) AS wide FROM members WHERE id >= {} AND id < {}",
                part * 1_000,
                (part + 1) * 1_000
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let sql = format!(
        "SELECT m.id, LENGTH(m.wide) + LENGTH(o.team) FROM ({plain} UNION ALL \
         SELECT x.id + n.id, n.wide FROM steps x \
         JOIN (SELECT id, id * 0 AS one, REPEAT('x', 3000) AS wide FROM members) n \
         ON n.one = x.team * 0 AND n.id + x.id < 9600 WHERE x.id < 4) m \
         JOIN members o ON o.id = m.id"
    );
    let limits = (96..=200).step_by(8).collect::<Vec<_>>();
    let answer = |fixture: &Fixture, megabytes: usize| {
        let mut rows = 0_u64;
        fixture
            .try_each_row(megabytes << 20, &sql, |_| rows += 1)
            .map(|()| rows)
    };
    let fixture = Fixture::new(16_000);
    let serial = on_one_thread(|| {
        let fixture = Fixture::new(16_000);
        limits
            .iter()
            .map(|megabytes| answer(&fixture, *megabytes))
            .collect::<Vec<_>>()
    });
    let mut answered = 0;
    for (megabytes, serial) in limits.iter().zip(serial) {
        let pooled = answer(&fixture, *megabytes);
        println!("{megabytes} MB: {serial:?} and {pooled:?}");
        match (&serial, &pooled) {
            (Ok(serial), Ok(pooled)) => {
                assert_eq!(serial, pooled, "{megabytes} MB");
                answered += 1;
            }
            (Ok(_), Err(error)) => panic!("{megabytes} MB: only the pool refuses: {error}"),
            (Err(_), _) => {}
        }
    }
    assert!(answered > 0, "the serial probe answered under no limit");
}

#[test]
#[ignore = "measurement"]
fn measure_a_fanning_join_chain_under_an_aggregate() {
    const MEMBERS: u64 = 200_000;
    let timed = |fixture: &Fixture| {
        let started = std::time::Instant::now();
        let rows = fixture.run(GROUPED).len();
        (rows, started.elapsed())
    };
    let fixture = Fixture::new(MEMBERS);
    for _ in 0..2 {
        let (rows, serial) = on_one_thread(|| timed(&Fixture::new(MEMBERS)));
        let (_, pooled) = timed(&fixture);
        println!(
            "{rows} rows: serial {serial:?}, pool of {} {pooled:?}",
            rayon::current_num_threads()
        );
    }
}

/// The chain with the residual spelled without COALESCE: a probe row with no
/// start date keeps the sessions on or after the literal, any other the
/// sessions on or after its date.
const GROUPED_EXPANDED: &str = "SELECT m.team, m.id, COUNT(DISTINCT st.id), \
     COUNT(DISTINCT se.id), \
     SUM(CASE WHEN mk.id IS NOT NULL AND mk.present = 1 THEN 1 ELSE 0 END), COUNT(*) \
     FROM members m \
     LEFT JOIN steps st ON st.team = m.team \
     LEFT JOIN sessions se ON se.step = st.id \
       AND (se.held >= m.since OR (m.since IS NULL AND se.held >= '1900-01-01 00:00:00')) \
     LEFT JOIN marks mk ON mk.session = se.id AND mk.member = m.id \
     GROUP BY m.team, m.id ORDER BY m.id";

/// A DATETIME compared with `COALESCE(datetime, 'literal')` compares as a
/// DATETIME, whether the literal is a date or a datetime, and a residual
/// reading two of the joined columns answers as one reading them all.
#[test]
fn a_datetime_coalesce_residual_answers_as_its_expanded_form() {
    let fixture = Fixture::new(6_000);
    let expanded = fixture.run(GROUPED_EXPANDED);
    assert!(expanded.len() >= 6_000, "{}", expanded.len());
    assert!(fixture.run(GROUPED) == expanded, "a date literal");
    let datetime_literal = GROUPED.replace("'1900-01-01'", "'1900-01-01 00:00:00'");
    assert!(
        fixture.run(&datetime_literal) == expanded,
        "a datetime literal"
    );
    // A literal after every session keeps only the probe rows with a date.
    let late = fixture.run(
        "SELECT COUNT(*) FROM members m JOIN sessions se ON se.step = m.team \
         AND se.held >= COALESCE(m.since, '2099-01-01')",
    );
    let dated = fixture.run(
        "SELECT COUNT(*) FROM members m JOIN sessions se ON se.step = m.team \
         AND se.held >= m.since",
    );
    assert_eq!(late, dated);
}

#[test]
#[ignore = "measurement"]
fn measure_a_datetime_coalesce_residual() {
    let fixture = Fixture::new(200_000);
    for _ in 0..3 {
        let started = std::time::Instant::now();
        let rows = fixture.run(GROUPED).len();
        println!("{rows} rows in {:?}", started.elapsed());
    }
}
