//! What a statement was doing when `max_execution_time` or `KILL QUERY`
//! stopped it.
//!
//! "Query execution was interrupted" says that a statement ran out of time
//! and nothing about why: whether it was parsing, waiting on a scan of a
//! large table, building a join, or sorting; how many rows it had read; how
//! much memory it held; how many other statements were running beside it;
//! and whether the tables it read had change rows waiting in memory. This
//! module gathers those facts on the thread that ran the statement and hands
//! them back as one [`InterruptDiagnostics`], which the wire server logs at
//! warn and keeps for whatever reports the error.
//!
//! Nothing here is new instrumentation. The phases are the statement trace's
//! marks ([`crate::trace`]), the operators are the execution's profile
//! ([`pintail_exec::ExecutionProfile`], recorded for every statement that has
//! a deadline), and the table facts are the scan statistics the provider
//! already keeps. The payload carries hashes, never statement text or table
//! names: a literal is a row value, and a name is a schema detail.

use std::cell::{Cell, RefCell};
use std::fmt::{self, Write as _};
use std::time::{Duration, Instant};

/// Why the statement stopped.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InterruptCause {
    /// Its `max_execution_time` (session or hint) elapsed.
    #[default]
    Timeout,
    /// It was cancelled: `KILL QUERY` or a dropped connection.
    Cancelled,
    /// The memory watchdog chose it to free memory.
    MemoryPressure,
}

impl InterruptCause {
    /// The cause as the log line and the report name it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::MemoryPressure => "memory_pressure",
        }
    }
}

/// Time the executor spent by kind of work, from the profile's exclusive
/// (self) time per operator.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OperatorTimes {
    /// Scans, key runs included, with their pushed predicates.
    pub scan_us: u64,
    /// Filters above a scan.
    pub filter_us: u64,
    /// Every join kind.
    pub join_us: u64,
    /// Grouping, `DISTINCT` and windows.
    pub aggregate_us: u64,
    /// Sorts and the limits a sort feeds.
    pub sort_us: u64,
    /// Everything else: projections, set operations, derived tables.
    pub other_us: u64,
}

/// One operator's output, for the largest intermediate results.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OperatorRows {
    /// The operator's kind (`Scan`, `HashJoin`, ...): never its detail,
    /// which names tables and carries literals.
    pub kind: String,
    /// Rows it produced before the interruption.
    pub rows: u64,
}

/// The replica state of one table the statement read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TableState {
    /// A hash of the table's name, stable across builds
    /// (FNV-1a, as the statement trace uses).
    pub table: u64,
    /// Rows in its segments and memtable, an upper bound.
    pub rows: u64,
    /// Rows waiting in its memtable: change rows not yet merged into a
    /// segment, which every scan reads row by row.
    pub memtable_rows: u64,
    /// Segments and blocks its scans read and skipped so far.
    pub segments_read: u64,
    pub segments_pruned: u64,
    pub blocks_read: u64,
    pub blocks_pruned: u64,
}

/// What an interrupted statement was doing. Built where the statement ran
/// and logged at warn as one line; [`Self::context`] gives it as JSON for an
/// error report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InterruptDiagnostics {
    /// Why it stopped.
    pub cause: InterruptCause,
    /// A hash of the statement with its literals replaced (the shape the
    /// query log prints), so repeats of one statement share it.
    pub statement_fingerprint: u64,
    /// A hash of the physical plan's operator kinds and depths, when the
    /// execution was profiled; literals and names are not part of it.
    pub plan_fingerprint: Option<u64>,
    /// Whether every operator of the plan was built before the stop. A
    /// statement stopped while it was being built has a fingerprint of the
    /// part that was.
    pub plan_complete: bool,
    /// Time from the statement's arrival to the stop.
    pub elapsed_us: u64,
    /// The limit that applied, when one did.
    pub limit_ms: Option<u64>,
    /// Each statement phase that ended before the stop, with how long it
    /// took, in order (parsed, bound, planned, started, ...).
    pub phases_us: Vec<(&'static str, u64)>,
    /// Executor time by kind of work.
    pub operators: OperatorTimes,
    /// Time building operators that run while they are built (subquery
    /// resolution, nested-loop joins), inside the times above.
    pub construction_us: u64,
    /// Rows the scans produced.
    pub rows_scanned: u64,
    /// The three operators with the most output rows.
    pub largest: Vec<OperatorRows>,
    /// The most memory the statement held at once.
    pub peak_reserved_bytes: u64,
    /// Spill files written and their bytes.
    pub spill_files: u64,
    pub spill_bytes: u64,
    /// Statements executing on the wire when this one stopped, itself
    /// included.
    pub concurrent_statements: usize,
    /// The tables it read.
    pub tables: Vec<TableState>,
    /// How long ago the replica view the statement read was built: every
    /// applied change batch and schema change builds a new one, so this is
    /// an upper bound on the age of the last applied change it saw.
    pub replica_age_ms: Option<u64>,
}

impl InterruptDiagnostics {
    /// The payload as a JSON object, for an error report's context.
    #[must_use]
    pub fn context(&self) -> serde_json::Value {
        let phases: serde_json::Map<String, serde_json::Value> = self
            .phases_us
            .iter()
            .map(|(phase, micros)| ((*phase).to_owned(), (*micros).into()))
            .collect();
        serde_json::json!({
            "cause": self.cause.as_str(),
            "statement_fingerprint": format!("{:016x}", self.statement_fingerprint),
            "plan_fingerprint": self.plan_fingerprint.map(|hash| format!("{hash:016x}")),
            "plan_complete": self.plan_complete,
            "elapsed_us": self.elapsed_us,
            "limit_ms": self.limit_ms,
            "phases_us": phases,
            "operators_us": {
                "scan": self.operators.scan_us,
                "filter": self.operators.filter_us,
                "join": self.operators.join_us,
                "aggregate": self.operators.aggregate_us,
                "sort": self.operators.sort_us,
                "other": self.operators.other_us,
            },
            "construction_us": self.construction_us,
            "rows_scanned": self.rows_scanned,
            "largest": self.largest.iter().map(|operator| serde_json::json!({
                "kind": operator.kind,
                "rows": operator.rows,
            })).collect::<Vec<_>>(),
            "peak_reserved_bytes": self.peak_reserved_bytes,
            "spill_files": self.spill_files,
            "spill_bytes": self.spill_bytes,
            "concurrent_statements": self.concurrent_statements,
            "tables": self.tables.iter().map(|table| serde_json::json!({
                "table": format!("{:016x}", table.table),
                "rows": table.rows,
                "memtable_rows": table.memtable_rows,
                "segments_read": table.segments_read,
                "segments_pruned": table.segments_pruned,
                "blocks_read": table.blocks_read,
                "blocks_pruned": table.blocks_pruned,
            })).collect::<Vec<_>>(),
            "replica_age_ms": self.replica_age_ms,
        })
    }

    /// Folds an execution's profile in: time by kind, rows scanned, the
    /// largest outputs, the plan's fingerprint and its peak reservation.
    fn absorb_profile(&mut self, profile: &pintail_exec::ExecutionProfile, complete: bool) {
        let mut times = OperatorTimes::default();
        let mut shape = FNV_OFFSET;
        let mut outputs = Vec::with_capacity(profile.operators.len());
        for (index, operator) in profile.operators.iter().enumerate() {
            let kind = operator_kind(&operator.label);
            let own = micros(profile.exclusive(index));
            let slot = match kind {
                "Scan" | "KeyRuns" => &mut times.scan_us,
                "Filter" => &mut times.filter_us,
                "HashJoin" | "KeyLookupJoin" | "NestedLoopJoin" | "CrossJoin" | "Lateral" => {
                    &mut times.join_us
                }
                "HashAggregate" | "Distinct" | "Window" => &mut times.aggregate_us,
                "Sort" | "Limit" => &mut times.sort_us,
                _ => &mut times.other_us,
            };
            *slot = slot.saturating_add(own);
            if matches!(kind, "Scan" | "KeyRuns") {
                self.rows_scanned = self.rows_scanned.saturating_add(operator.rows);
            }
            // An operator's construction holds its inputs'.
            if operator.depth == 0 {
                self.construction_us = self
                    .construction_us
                    .saturating_add(micros(operator.construction));
            }
            self.peak_reserved_bytes = self
                .peak_reserved_bytes
                .max(u64::try_from(operator.peak_reserved).unwrap_or(u64::MAX));
            shape = fnv(shape, &operator.depth.to_le_bytes());
            shape = fnv(shape, kind.as_bytes());
            outputs.push(OperatorRows {
                kind: kind.to_owned(),
                rows: operator.rows,
            });
        }
        outputs.sort_by_key(|operator| std::cmp::Reverse(operator.rows));
        outputs.truncate(3);
        self.operators = times;
        self.largest = outputs;
        self.plan_fingerprint = (!profile.operators.is_empty()).then_some(shape);
        self.plan_complete = complete;
        self.spill_files = profile.spill.files;
        self.spill_bytes = profile.spill.written_bytes;
    }

    /// The structured warn line, without the database and key the caller
    /// prefixes.
    fn line(&self) -> String {
        let mut line = format!(
            "cause={} stmt={:016x} plan={} plan_complete={} elapsed_ms={} limit_ms={}",
            self.cause.as_str(),
            self.statement_fingerprint,
            self.plan_fingerprint
                .map_or_else(|| "-".to_owned(), |hash| format!("{hash:016x}")),
            self.plan_complete,
            self.elapsed_us / 1_000,
            self.limit_ms
                .map_or_else(|| "-".to_owned(), |limit| limit.to_string()),
        );
        line.push_str(" phases_ms=");
        for (index, (phase, micros)) in self.phases_us.iter().enumerate() {
            if index > 0 {
                line.push(',');
            }
            let _ = write!(line, "{phase}:{}", millis(*micros));
        }
        let times = &self.operators;
        let _ = write!(
            line,
            " exec_ms=scan:{},filter:{},join:{},aggregate:{},sort:{},other:{} construction_ms={}",
            millis(times.scan_us),
            millis(times.filter_us),
            millis(times.join_us),
            millis(times.aggregate_us),
            millis(times.sort_us),
            millis(times.other_us),
            millis(self.construction_us),
        );
        let _ = write!(line, " rows_scanned={} largest=", self.rows_scanned);
        for (index, operator) in self.largest.iter().enumerate() {
            if index > 0 {
                line.push(',');
            }
            let _ = write!(line, "{}:{}", operator.kind, operator.rows);
        }
        let _ = write!(
            line,
            " peak_reserved_bytes={} spill_files={} spill_bytes={} concurrent={} replica_age_ms={} tables=",
            self.peak_reserved_bytes,
            self.spill_files,
            self.spill_bytes,
            self.concurrent_statements,
            self.replica_age_ms
                .map_or_else(|| "-".to_owned(), |age| age.to_string()),
        );
        for (index, table) in self.tables.iter().enumerate() {
            if index > 0 {
                line.push(',');
            }
            let _ = write!(
                line,
                "{:016x}:rows={}/memtable={}/segments={}+{}skipped/blocks={}+{}skipped",
                table.table,
                table.rows,
                table.memtable_rows,
                table.segments_read,
                table.segments_pruned,
                table.blocks_read,
                table.blocks_pruned,
            );
        }
        line
    }
}

/// The report's fields: numbers, flags, fixed words and hashes only. The
/// per-table and per-operator lists are folded into totals and the
/// largest entry, since a field's name is fixed.
impl pintail_log::Context for InterruptDiagnostics {
    fn fields(&self) -> Vec<(&'static str, pintail_log::Value)> {
        use pintail_log::Value;
        let times = &self.operators;
        let mut fields = vec![
            ("cause", Value::Word(self.cause.as_str())),
            (
                "statement_fingerprint",
                Value::Hash(self.statement_fingerprint),
            ),
            ("plan_complete", Value::Bool(self.plan_complete)),
            ("elapsed_us", Value::U64(self.elapsed_us)),
            ("scan_us", Value::U64(times.scan_us)),
            ("filter_us", Value::U64(times.filter_us)),
            ("join_us", Value::U64(times.join_us)),
            ("aggregate_us", Value::U64(times.aggregate_us)),
            ("sort_us", Value::U64(times.sort_us)),
            ("other_us", Value::U64(times.other_us)),
            ("construction_us", Value::U64(self.construction_us)),
            ("rows_scanned", Value::U64(self.rows_scanned)),
            ("peak_reserved_bytes", Value::U64(self.peak_reserved_bytes)),
            ("spill_files", Value::U64(self.spill_files)),
            ("spill_bytes", Value::U64(self.spill_bytes)),
            ("concurrent_statements", self.concurrent_statements.into()),
            ("tables", self.tables.len().into()),
            (
                "memtable_rows",
                Value::U64(self.tables.iter().map(|table| table.memtable_rows).sum()),
            ),
            (
                "blocks_read",
                Value::U64(self.tables.iter().map(|table| table.blocks_read).sum()),
            ),
            (
                "blocks_skipped",
                Value::U64(self.tables.iter().map(|table| table.blocks_pruned).sum()),
            ),
            (
                "largest_table_rows",
                Value::U64(
                    self.tables
                        .iter()
                        .map(|table| table.rows)
                        .max()
                        .unwrap_or(0),
                ),
            ),
        ];
        if let Some(plan) = self.plan_fingerprint {
            fields.push(("plan_fingerprint", Value::Hash(plan)));
        }
        if let Some(limit) = self.limit_ms {
            fields.push(("limit_ms", Value::U64(limit)));
        }
        if let Some(age) = self.replica_age_ms {
            fields.push(("replica_age_ms", Value::U64(age)));
        }
        // The last phase that ended, and how long after it the statement was
        // stopped: `take` closes the list with that remainder.
        let mut phases = self.phases_us.as_slice();
        if let [ended @ .., (STOPPED_IN, micros)] = phases {
            fields.push(("stopped_after_us", Value::U64(*micros)));
            phases = ended;
        }
        if let Some((phase, micros)) = phases.last() {
            fields.push(("last_phase", Value::Word(phase)));
            fields.push(("last_phase_us", Value::U64(*micros)));
        }
        if let Some(largest) = self.largest.first() {
            fields.push(("largest_operator", Value::Word(fixed_kind(&largest.kind))));
            fields.push(("largest_operator_rows", Value::U64(largest.rows)));
        }
        fields
    }
}

/// An operator kind as a word from the plan's fixed vocabulary.
fn fixed_kind(kind: &str) -> &'static str {
    const KINDS: [&str; 21] = [
        "CrossJoin",
        "Derived",
        "Distinct",
        "Empty",
        "Filter",
        "HashAggregate",
        "HashJoin",
        "JsonTable",
        "KeyLookupJoin",
        "KeyRuns",
        "Lateral",
        "Limit",
        "NestedLoopJoin",
        "OneRow",
        "Project",
        "Recursive",
        "Scan",
        "SetOp",
        "Sort",
        "UnionAll",
        "Window",
    ];
    KINDS
        .iter()
        .find(|known| **known == kind)
        .copied()
        .unwrap_or("other")
}

impl fmt::Display for InterruptDiagnostics {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.line())
    }
}

/// An operator's kind: the first word of its profile label.
fn operator_kind(label: &str) -> &str {
    label.split_whitespace().next().unwrap_or("?")
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// Milliseconds with one decimal, for the log line.
fn millis(micros: u64) -> String {
    format!("{}.{}", micros / 1_000, (micros % 1_000) / 100)
}

/// The entry closing a statement's phases: the time from the last phase that
/// ended to the stop.
const STOPPED_IN: &str = "interrupted";

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

thread_local! {
    /// The diagnostics of the statement this thread is running, filled in
    /// as the layers that know each part give up.
    static PENDING: RefCell<Option<InterruptDiagnostics>> = const { RefCell::new(None) };
    /// The time limit the statement set itself, when it is the one that
    /// applies: when it runs out, and its length in milliseconds.
    static HINTED: Cell<Option<(Instant, u64)>> = const { Cell::new(None) };
    /// Whether somebody will take the diagnostics (see [`Collecting`]).
    static COLLECTING: Cell<bool> = const { Cell::new(false) };
}

/// Records that the statement on this thread carries its own time limit,
/// and that `deadline`, `limit_ms` from now, is the one that applies.
pub(crate) fn note_hinted_limit(deadline: Instant, limit_ms: u64, received: Instant) {
    if COLLECTING.with(Cell::get) {
        HINTED.with(|hinted| hinted.set(Some((deadline, limit_ms))));
        crate::trace::keep_phases(received);
    }
}

/// Collects a statement's diagnostics on this thread until dropped.
///
/// Only the wire server reads them, so only it collects. The engine also
/// runs statements for the HTTP API and for the server's own checks, on
/// threads later statements reuse, and nothing there would take them back.
#[must_use]
pub(crate) struct Collecting(());

/// Starts collecting for the statement this thread is about to run,
/// forgetting whatever an earlier one left.
pub(crate) fn collect() -> Collecting {
    forget();
    COLLECTING.with(|collecting| collecting.set(true));
    Collecting(())
}

impl Drop for Collecting {
    /// Also when the statement panicked, or was declined before it ended.
    /// Its trace was taken by whoever carries it on; one still here has
    /// nobody left to take it.
    fn drop(&mut self) {
        COLLECTING.with(|collecting| collecting.set(false));
        forget();
        drop(crate::trace::take());
    }
}

fn forget() {
    PENDING.with(|pending| pending.borrow_mut().take());
    HINTED.with(Cell::take);
}

fn update(change: impl FnOnce(&mut InterruptDiagnostics)) {
    if COLLECTING.with(Cell::get) {
        PENDING.with(|pending| change(pending.borrow_mut().get_or_insert_with(Default::default)));
    }
}

/// Whether this thread holds anything of a statement's.
#[cfg(test)]
pub(crate) fn holds_nothing() -> bool {
    PENDING.with(|pending| pending.borrow().is_none())
        && HINTED.with(Cell::get).is_none()
        && crate::trace::phase_durations().is_empty()
}

/// Records an interrupted execution's profile. `complete` says whether the
/// execution had been built; `peak` and `spill` are the execution's own
/// counters, when it exists.
pub(crate) fn note_execution(
    profile: &pintail_exec::ExecutionProfile,
    complete: bool,
    peak: Option<usize>,
) {
    update(|diagnostics| {
        diagnostics.absorb_profile(profile, complete);
        if let Some(peak) = peak {
            diagnostics.peak_reserved_bytes = diagnostics
                .peak_reserved_bytes
                .max(u64::try_from(peak).unwrap_or(u64::MAX));
        }
    });
}

/// Records the tables an interrupted statement read and how old the
/// replica view it read was.
pub(crate) fn note_tables(tables: Vec<TableState>, loaded: Instant) {
    update(|diagnostics| {
        diagnostics.tables = tables;
        diagnostics.replica_age_ms =
            Some(u64::try_from(loaded.elapsed().as_millis()).unwrap_or(u64::MAX));
    });
}

/// The hash a table's name is reported as.
pub(crate) fn table_hash(name: &str) -> u64 {
    fnv(FNV_OFFSET, name.as_bytes())
}

/// What the wire server knows about the statement and nothing below it
/// does.
pub(crate) struct Statement<'a> {
    pub(crate) sql: &'a str,
    /// Why the statement was asked to stop, if it was. One that also ran
    /// past its limit is reported as a timeout.
    pub(crate) cancelled: Option<InterruptCause>,
    pub(crate) received: Instant,
    /// The session's limit, and when it runs out for this statement. The
    /// statement's own hint, when tighter, takes their place.
    pub(crate) limit_ms: Option<u64>,
    pub(crate) deadline: Option<Instant>,
    pub(crate) concurrent_statements: usize,
}

/// Takes this thread's diagnostics for an interrupted statement, completed
/// with what the wire server knows and the statement trace's phases.
pub(crate) fn take(statement: &Statement<'_>) -> InterruptDiagnostics {
    let mut diagnostics = PENDING
        .with(|pending| pending.borrow_mut().take())
        .unwrap_or_default();
    let (deadline, limit_ms) = HINTED.with(Cell::take).map_or(
        (statement.deadline, statement.limit_ms),
        |(deadline, limit_ms)| (Some(deadline), Some(limit_ms)),
    );
    let timed_out = deadline.is_some_and(|deadline| Instant::now() >= deadline);
    diagnostics.cause = statement
        .cancelled
        .filter(|_| !timed_out)
        .unwrap_or(InterruptCause::Timeout);
    diagnostics.statement_fingerprint =
        crate::trace::statement_hash(&crate::observe::digest(statement.sql));
    diagnostics.elapsed_us = micros(statement.received.elapsed());
    diagnostics.limit_ms = limit_ms;
    diagnostics.concurrent_statements = statement.concurrent_statements;
    diagnostics.phases_us = crate::trace::phase_durations();
    // The time after the last phase that ended is the one the statement
    // was stopped in.
    let marked: u64 = diagnostics.phases_us.iter().map(|(_, micros)| micros).sum();
    if !diagnostics.phases_us.is_empty() {
        diagnostics
            .phases_us
            .push((STOPPED_IN, diagnostics.elapsed_us.saturating_sub(marked)));
    }
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::{InterruptCause, InterruptDiagnostics, OperatorRows, TableState};

    #[test]
    fn the_line_names_every_part_and_no_text() {
        let diagnostics = InterruptDiagnostics {
            cause: InterruptCause::Timeout,
            statement_fingerprint: 0xab,
            plan_fingerprint: Some(0xcd),
            plan_complete: true,
            elapsed_us: 1_234_567,
            limit_ms: Some(1_000),
            phases_us: vec![("parsed", 120), ("started", 900), ("interrupted", 400)],
            rows_scanned: 42,
            largest: vec![OperatorRows {
                kind: "Scan".to_owned(),
                rows: 42,
            }],
            concurrent_statements: 3,
            tables: vec![TableState {
                table: 7,
                memtable_rows: 5,
                ..TableState::default()
            }],
            replica_age_ms: Some(10),
            ..InterruptDiagnostics::default()
        };
        let line = diagnostics.to_string();
        for part in [
            "cause=timeout",
            "stmt=00000000000000ab",
            "plan=00000000000000cd",
            "elapsed_ms=1234",
            "limit_ms=1000",
            "phases_ms=parsed:0.1,started:0.9,interrupted:0.4",
            "rows_scanned=42",
            "largest=Scan:42",
            "concurrent=3",
            "memtable=5",
            "replica_age_ms=10",
        ] {
            assert!(line.contains(part), "{part} missing from {line}");
        }
        let fields = pintail_log::Context::fields(&diagnostics);
        let field = |name: &str| {
            fields
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| *value)
        };
        assert_eq!(field("cause"), Some(pintail_log::Value::Word("timeout")));
        assert_eq!(field("memtable_rows"), Some(pintail_log::Value::U64(5)));
        assert_eq!(
            field("last_phase"),
            Some(pintail_log::Value::Word("started"))
        );
        assert_eq!(field("last_phase_us"), Some(pintail_log::Value::U64(900)));
        assert_eq!(
            field("stopped_after_us"),
            Some(pintail_log::Value::U64(400))
        );
        assert_eq!(
            field("largest_operator"),
            Some(pintail_log::Value::Word("Scan"))
        );
        let context = diagnostics.context();
        assert_eq!(context["cause"], "timeout");
        assert_eq!(context["tables"][0]["memtable_rows"], 5);
        assert_eq!(context["phases_us"]["started"], 900);
    }
}
