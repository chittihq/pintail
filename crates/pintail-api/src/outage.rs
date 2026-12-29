//! A source outage, reported as one interruption and one recovery, and what
//! the last replication cycle proved about a database.
//!
//! A source that restarts, stops for maintenance or crashes refuses or drops
//! every connection until it is back, and every replication cycle in between
//! fails the same way. Each of those failures used to be reported as its own
//! error: a restart of ten seconds raised forty, a minute's stop nearly three
//! hundred, and none of them said whether replication came back. The stream
//! resumes from its durable checkpoint by itself, so what an operator needs is
//! one warning when it stops, one line when the source answers again, and an
//! error only when the source stays away long enough to be an incident in its
//! own right.
//!
//! The connection's recovery is not the data's. A cycle that returns has
//! reached the source; only one whose applied position reached the end of the
//! source's log, over a database with every table complete, has caught up.
//! When the first recovered cycle does not prove that, the recovery says so
//! and a second line follows from the cycle that does.
//!
//! What each line reports, always measured and left out when not known:
//! `down_seconds` is how long the source was unreachable, `lag_peak_seconds`
//! how old a change was when it was applied, by the source's own timestamps
//! and clock, `backlog_transactions` how much the source still held,
//! `catchup_seconds` the time from the source's return to its watermark, and
//! `checkpoint_age_seconds` the time since the checkpoint last advanced. None
//! of them claims the rows were compared with the source: nothing here
//! compares them.
//!
//! Only failures the source caused by being unreachable open an outage (see
//! `pintail_probe::source_unavailable`). Any other failure is still reported
//! as an error every time it happens.

use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use pintail_cdc::Watermark;
use pintail_meta::{DatabaseRecord, MetaStore};
use pintail_probe::ProbeReport;
use serde::Serialize;

/// Open source outages and last cycles, by database.
pub(crate) static OUTAGES: LazyLock<Outages> = LazyLock::new(Outages::default);

/// How long the source may stay unreachable before the outage is reported
/// as an error after all.
const ESCALATE_AFTER: Duration = Duration::from_secs(300);

/// `PINTAIL_SOURCE_OUTAGE_ERROR_SECONDS` overrides [`ESCALATE_AFTER`].
pub(crate) fn escalate_after() -> Duration {
    std::env::var("PINTAIL_SOURCE_OUTAGE_ERROR_SECONDS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(ESCALATE_AFTER, Duration::from_secs)
}

/// What to report about one cycle: an event kind and its message for the
/// event stream and the log line, and the coded report the exporters get.
#[derive(Debug)]
pub(crate) struct Notice {
    pub kind: &'static str,
    pub message: String,
    pub report: pintail_log::Report,
}

/// What a replication cycle that reached its source did there. A cycle that
/// did not reach it is an error, not an outcome.
#[derive(Debug, Default)]
pub(crate) struct CycleOutcome {
    /// Rows and tombstones applied.
    pub rows: u64,
    /// Source transactions applied; `None` when the mode has no such unit.
    pub transactions: Option<u64>,
    /// When the source answered, where the cycle knows it better than by its
    /// own start.
    pub answered_at: Option<Instant>,
    /// Whether the durable checkpoint moved.
    pub checkpoint_advanced: bool,
    /// What was applied against the end of the source's log. A polling pass
    /// has no log; it has reached its watermark when it left no table
    /// unverified.
    pub watermark: Watermark,
    /// Tables a polling pass could not prove current: a table followed by a
    /// cursor, whose deleted rows only a reconciliation finds, and one the
    /// pass did not read because it is paused or gone from the source.
    pub unverified_tables: usize,
    pub reached_at: Option<Instant>,
    /// How old a change was, at most, when it was applied.
    pub lag: Option<Duration>,
    /// Why the cycle ended early by setting one table aside.
    pub quarantined: Option<String>,
}

/// Tables of a database that do not hold what the source holds, whatever
/// position the stream reached.
// The names are the API's, flattened into a larger object.
#[allow(clippy::struct_field_names)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub(crate) struct IncompleteTables {
    /// Set aside until a resync replaces their rows.
    pub quarantined_tables: usize,
    /// Owed a copy that has not started again.
    pub awaiting_copy_tables: usize,
    /// Being copied now.
    pub copying_tables: usize,
    /// Included, in the source, and absent from the catalog; or retired there
    /// from a time when the source did not have them.
    pub missing_tables: usize,
    /// Held still by an operator. Not incomplete by itself: this is a
    /// choice, and the table holds what the source does until a write is
    /// passed over.
    pub paused_tables: usize,
    /// The paused tables whose changes were passed over. Those are lost to
    /// the mirror until a resume recopies the table.
    pub paused_stale_tables: usize,
    /// Tables whose rows a foreign key changed or deleted at the source,
    /// which no event says, and whose repair is queued. Not in the total: it
    /// clears by itself within the repair interval. It is outstanding all
    /// the same, so nothing is caught up while it is not zero.
    pub pending_repair_tables: usize,
}

impl IncompleteTables {
    pub(crate) fn of(metadata: &MetaStore, database: &DatabaseRecord) -> anyhow::Result<Self> {
        // A retired table that is there again counts like one never followed.
        let retired =
            crate::supervisor::retired_tables(metadata, database).map_err(anyhow::Error::msg)?;
        let mut counts = Self {
            missing_tables: crate::upstream::stored_drift(metadata, database)?.len()
                + retired.here_again.len(),
            ..Self::default()
        };
        let queued = repairs_queued(metadata, database)?;
        for table in metadata.tables(&database.id)? {
            if table.orphaned_at.is_some() || table.state == "excluded" {
                continue;
            }
            if table.state == "snapshotting" {
                counts.copying_tables += 1;
            } else if table.state == "needs_resync" && !table.copy_pending {
                // Its old rows are whole and stale; a resync has not begun.
                counts.quarantined_tables += 1;
            } else if table.copy_pending || !table.copy_complete {
                counts.awaiting_copy_tables += 1;
            } else {
                if let Some(paused) = table.paused {
                    counts.paused_tables += 1;
                    counts.paused_stale_tables += usize::from(paused.skipped_changes);
                }
                counts.pending_repair_tables += usize::from(queued.contains(&table.name));
            }
        }
        Ok(counts)
    }

    pub(crate) const fn total(&self) -> usize {
        self.quarantined_tables
            + self.awaiting_copy_tables
            + self.copying_tables
            + self.missing_tables
            + self.paused_stale_tables
    }

    /// Whether nothing is known to be outstanding in any table.
    pub(crate) const fn settled(&self) -> bool {
        self.total() == 0 && self.pending_repair_tables == 0
    }
}

/// The tables whose queued cascade repair is still to come. Only change
/// capture repairs from the queue: a polled table is compared with its source
/// instead, and one that lost its cascading foreign key is not repaired at
/// all, so what either left in the queue is not outstanding.
fn repairs_queued(
    metadata: &MetaStore,
    database: &DatabaseRecord,
) -> anyhow::Result<BTreeSet<String>> {
    let mut queued = metadata.tables_awaiting_cascade(&database.id)?;
    if !queued.is_empty()
        && let Some(report) = database
            .probe_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<ProbeReport>(json).ok())
    {
        // The mode it runs in, not the one its latest probe would choose.
        let cdc = crate::snapshot::running_mode(database) == Some("cdc");
        queued.retain(|queued| {
            cdc && report.tables.iter().any(|table| {
                table.requires_reconciliation && report.names().same(&table.name, queued)
            })
        });
    }
    Ok(queued)
}

/// Where a database's replication stands, for the control-plane API.
#[derive(Debug, Serialize)]
pub(crate) struct ReplicationStatus {
    /// The last cycle applied everything the source held when it was asked,
    /// every table is complete and no repair is queued.
    pub caught_up: bool,
    /// `reached`, `behind`, or `unknown` when the last cycle could not tell:
    /// the source was not asked, it lacks transactions the mirror holds, or
    /// a polling pass left tables unverified.
    pub watermark: &'static str,
    /// Tables the last polling pass could not prove current; the next
    /// reconciliation does.
    pub unverified_tables: usize,
    /// Tables that do not hold what the source holds, by any of the reasons
    /// counted beside it.
    pub incomplete_tables: usize,
    #[serde(flatten)]
    pub tables: IncompleteTables,
    /// How long the source has been unreachable, while it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outage_seconds: Option<f64>,
    /// Time since the durable checkpoint last advanced. It grows over a
    /// source that writes nothing, so it is not a lag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_age_seconds: Option<f64>,
    /// How old a change was, at most, when the last cycle applied it. Absent
    /// when that cycle applied none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replication_lag_seconds: Option<f64>,
    /// Transactions the source held beyond the last cycle's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backlog_transactions: Option<u64>,
    /// Time since the cycle these describe ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_cycle_seconds: Option<f64>,
    /// Nothing is read at the moment, because the source is another server or
    /// lacks transactions that are applied here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for_source: Option<WaitingForSource>,
    /// A polled database takes any host with this port and `server_id` for
    /// its source, as an operator chose. Another server with the two is not
    /// noticed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub any_host: Option<String>,
}

/// Why replication stands still, since when, and what ends that.
#[derive(Debug, Serialize)]
pub(crate) struct WaitingForSource {
    pub since: String,
    pub missing_transactions: u64,
    /// What the server that answers calls itself.
    pub server: String,
    /// The server the rows here came from, as far as is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_from: Option<String>,
    /// It does not go on by itself: the connection has to be corrected, or
    /// a forced snapshot to say that this is the right server.
    pub needs_confirmation: bool,
    /// What a forced snapshot names as its `server` to confirm this one.
    /// Absent where a reset alone takes the database over.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    /// Another server answers there as well, and the database goes on with
    /// that one.
    pub aside: bool,
    /// It is `aside` for what its log told a stream, and not as a polled server
    /// that is not known.
    pub log_in_question: bool,
    /// What to call the server by to say that it has the same data, which is
    /// asked of a polled database alone and copies nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_data: Option<String>,
    pub message: String,
}

impl From<pintail_cdc::SourceWait> for WaitingForSource {
    fn from(wait: pintail_cdc::SourceWait) -> Self {
        Self {
            since: wait.since.to_rfc3339(),
            missing_transactions: wait.missing,
            server: wait.server.clone(),
            read_from: wait.read_from.clone(),
            needs_confirmation: wait.doubt.is_some(),
            confirm: wait.confirmed_by().map(str::to_owned),
            aside: wait.aside,
            log_in_question: wait.is_of_a_log_aside(),
            same_data: wait.same_data_on().map(str::to_owned),
            message: wait.to_string(),
        }
    }
}

impl ReplicationStatus {
    /// Reads `database`'s status; `None` for one with no source.
    pub(crate) fn of(
        metadata: &MetaStore,
        database: &DatabaseRecord,
    ) -> anyhow::Result<Option<Self>> {
        if database.kind == "local" {
            return Ok(None);
        }
        let tables = IncompleteTables::of(metadata, database)?;
        let live = matches!(database.state.as_str(), "streaming" | "polling");
        // Nothing asks a paused database's source anything, so what the last
        // cycle found, an outage included, is no longer known.
        let nothing_known = Outages::default();
        let outages = if database.mode == "paused" {
            &nothing_known
        } else {
            &*OUTAGES
        };
        let mut status = outages.status(
            &database.id,
            live,
            tables,
            checkpoint_age(metadata, &database.id)?,
            Instant::now(),
        );
        status.any_host = metadata.polled_source(&database.id)?.any_host;
        if database.mode != "paused" {
            status.waiting_for_source =
                pintail_cdc::SourceWait::shown(metadata, &database.id)?.map(Into::into);
            // Also right after a restart, before the first cycle has asked.
            let waits = status.waiting_for_source.as_ref();
            status.caught_up &= waits.is_none_or(|wait| wait.aside);
        }
        Ok(Some(status))
    }
}

/// Time since `database_id`'s checkpoint was last written.
pub(crate) fn checkpoint_age(
    metadata: &MetaStore,
    database_id: &str,
) -> anyhow::Result<Option<Duration>> {
    Ok(metadata
        .checkpoint_updated_at(database_id)?
        .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
        .and_then(|at| (Utc::now() - at.with_timezone(&Utc)).to_std().ok()))
}

struct Outage {
    /// The code of the failure that opened the outage: `cdc.reconnect`,
    /// `cdc.reprobe` or `cdc.resnapshot`.
    code: &'static str,
    started: Instant,
    failed_cycles: u64,
    escalated: bool,
}

/// A source that answers again, and a replica that has not caught up yet.
struct CatchUp {
    code: &'static str,
    /// When the source was back.
    back: Instant,
    /// When the applied position first reached the end of the source's log.
    reached: Option<Instant>,
    transactions: Option<u64>,
    lag: Option<Duration>,
}

impl CatchUp {
    fn absorb(&mut self, cycle: &CycleOutcome, now: Instant) {
        if let Some(applied) = cycle.transactions {
            self.transactions = Some(self.transactions.unwrap_or(0).saturating_add(applied));
        }
        self.lag = self.lag.max(cycle.lag);
        if cycle.watermark == Watermark::Reached {
            self.reached
                .get_or_insert(cycle.reached_at.unwrap_or(now).max(self.back));
        }
    }
}

/// What the last cycle that reached the source proved.
struct Last {
    at: Instant,
    watermark: Watermark,
    unverified_tables: usize,
    lag: Option<Duration>,
}

#[derive(Default)]
struct Databases {
    open: HashMap<String, Outage>,
    catching_up: HashMap<String, CatchUp>,
    last: HashMap<String, Last>,
}

/// Every database's open outage, process-wide like the supervisor itself.
#[derive(Default)]
pub(crate) struct Outages {
    databases: Mutex<Databases>,
}

impl Outages {
    /// Forgets `database_id`: it was deleted, or its mode was set, and what
    /// was known of it no longer holds. It is not caught up again until a
    /// cycle proves it. An incident still open is reported as over.
    pub(crate) fn forget(&self, database_id: &str) {
        if let Some(report) = self.take(database_id) {
            report.hashed("database", database_id).emit(&format!(
                "replication db={database_id} was changed or removed; its source outage is no \
                 longer followed"
            ));
        }
    }

    /// Removes what is known of `database_id`, and returns the end of the
    /// incident this leaves unfinished.
    pub(crate) fn take(&self, database_id: &str) -> Option<pintail_log::Report> {
        let mut databases = self
            .databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        databases.last.remove(database_id);
        let catching = databases.catching_up.remove(database_id);
        let open = databases.open.remove(database_id);
        open.map(|outage| outage.code)
            .or(catching.map(|catching| catching.code))
            .map(|code| pintail_log::Report::abandoned(code).module(module_path!()))
    }

    /// Whether the copies of `database_id` wait for a cycle to find its source
    /// again. One failed cycle in sixty lets them try all the same: a source
    /// that answers queries and drops every stream would else never have its
    /// tables copied.
    pub(crate) fn holds_copies(&self, database_id: &str) -> bool {
        self.databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .open
            .get(database_id)
            .is_some_and(|outage| outage.failed_cycles % 60 != 0)
    }

    /// Drops what the last cycle proved, once the tables are to be copied
    /// anew. An outage stays open: a cycle still has to report its end.
    pub(crate) fn unproven(&self, database_id: &str) {
        self.databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last
            .remove(database_id);
    }

    /// A cycle failed because the source was unreachable. Reports the first
    /// failure of an outage as a warning and, once, an outage that outlasted
    /// `escalate_after` as an error; every other failure in between only
    /// counts.
    pub(crate) fn source_unavailable(
        &self,
        database_id: &str,
        code: &'static str,
        error: &str,
        now: Instant,
        escalate_after: Duration,
    ) -> Option<Notice> {
        let mut databases = self
            .databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Lost again before it caught up: one incident, under one code, or
        // the first would never be reported as over.
        let code = databases
            .catching_up
            .remove(database_id)
            .map_or(code, |catching| catching.code);
        let outage = databases
            .open
            .entry(database_id.to_owned())
            .or_insert_with(|| Outage {
                code,
                started: now,
                failed_cycles: 0,
                escalated: false,
            });
        outage.failed_cycles += 1;
        if outage.failed_cycles == 1 {
            return Some(Notice {
                kind: "replication.interrupted",
                message: format!(
                    "source unavailable; replication resumes from its checkpoint when it is \
                     back: {error}"
                ),
                report: pintail_log::Report::new(
                    pintail_log::WARN,
                    outage.code,
                    "source unavailable; replication resumes when it is back",
                )
                .awaiting_end()
                .module(module_path!()),
            });
        }
        let down = now.saturating_duration_since(outage.started);
        if !outage.escalated && down >= escalate_after {
            outage.escalated = true;
            return Some(Notice {
                kind: "replication.error",
                message: format!(
                    "source unavailable for {:.0}s across {} cycles, still retrying: {error} \
                     down_seconds={:.1} failed_cycles={}",
                    down.as_secs_f64(),
                    outage.failed_cycles,
                    down.as_secs_f64(),
                    outage.failed_cycles
                ),
                report: pintail_log::Report::escalated(
                    outage.code,
                    "source unavailable past the outage limit",
                )
                .module(module_path!())
                .field("down_ms", down)
                .field("failed_cycles", outage.failed_cycles),
            });
        }
        None
    }

    /// A cycle reached the source. Closes an open outage and reports that the
    /// source is back, and with it whether the database has caught up; when
    /// it had not, the cycle that proves it later reports that.
    pub(crate) fn reached(
        &self,
        database_id: &str,
        started: Instant,
        now: Instant,
        cycle: &CycleOutcome,
        tables: IncompleteTables,
        checkpoint_age: Option<Duration>,
    ) -> Option<Notice> {
        let mut databases = self
            .databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        databases.last.insert(
            database_id.to_owned(),
            Last {
                at: now,
                watermark: cycle.watermark,
                unverified_tables: cycle.unverified_tables,
                lag: cycle.lag,
            },
        );
        let caught_up = cycle.watermark == Watermark::Reached && tables.settled();
        if let Some(outage) = databases.open.remove(database_id) {
            let back = cycle.answered_at.unwrap_or(started).max(outage.started);
            let mut catching = CatchUp {
                code: outage.code,
                back,
                reached: None,
                transactions: None,
                lag: None,
            };
            catching.absorb(cycle, now);
            let notice = recovered(&outage, &catching, cycle, tables, checkpoint_age, caught_up);
            if !caught_up {
                databases
                    .catching_up
                    .insert(database_id.to_owned(), catching);
            }
            return Some(notice);
        }
        let catching = databases.catching_up.get_mut(database_id)?;
        catching.absorb(cycle, now);
        if !caught_up {
            return None;
        }
        let catching = databases.catching_up.remove(database_id)?;
        let took = now.saturating_duration_since(catching.back);
        let mut facts = Facts::default();
        facts.seconds("complete_after_seconds", "complete_after_ms", Some(took));
        facts.catch_up(&catching);
        Some(Notice {
            kind: "replication.caught_up",
            message: format!(
                "replication caught up with the source and every table is complete {:.1}s after \
                 the source was back{}",
                took.as_secs_f64(),
                facts.text
            ),
            report: facts
                .onto(pintail_log::Report::caught_up(catching.code).module(module_path!())),
        })
    }

    /// Where `database_id` stands. `live` is whether its recorded state is a
    /// replicating one.
    pub(crate) fn status(
        &self,
        database_id: &str,
        live: bool,
        tables: IncompleteTables,
        checkpoint_age: Option<Duration>,
        now: Instant,
    ) -> ReplicationStatus {
        let databases = self
            .databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outage = databases.open.get(database_id);
        let last = databases.last.get(database_id);
        let watermark = last.map_or(Watermark::Unknown, |last| last.watermark);
        let since = |at: Instant| now.saturating_duration_since(at).as_secs_f64();
        ReplicationStatus {
            caught_up: live
                && outage.is_none()
                && watermark == Watermark::Reached
                && tables.settled(),
            watermark: match watermark {
                Watermark::Reached => "reached",
                Watermark::Behind { .. } => "behind",
                Watermark::Unknown => "unknown",
            },
            unverified_tables: last.map_or(0, |last| last.unverified_tables),
            incomplete_tables: tables.total(),
            tables,
            outage_seconds: outage.map(|outage| since(outage.started)),
            checkpoint_age_seconds: checkpoint_age.map(|age| age.as_secs_f64()),
            replication_lag_seconds: last.and_then(|last| last.lag).map(|lag| lag.as_secs_f64()),
            backlog_transactions: backlog(watermark),
            last_cycle_seconds: last.map(|last| since(last.at)),
            waiting_for_source: None,
            any_host: None,
        }
    }
}

const fn backlog(watermark: Watermark) -> Option<u64> {
    match watermark {
        Watermark::Behind { transactions } => transactions,
        Watermark::Reached | Watermark::Unknown => None,
    }
}

/// The measurements of one line: as text for the event, as fields for the
/// report. An unknown one is in neither.
#[derive(Default)]
struct Facts {
    text: String,
    fields: Vec<(&'static str, pintail_log::Value)>,
}

impl Facts {
    fn add(&mut self, name: &'static str, value: u64) {
        let _ = write!(self.text, " {name}={value}");
        self.fields.push((name, value.into()));
    }

    fn seconds(&mut self, name: &'static str, field: &'static str, value: Option<Duration>) {
        if let Some(value) = value {
            let _ = write!(self.text, " {name}={:.1}", value.as_secs_f64());
            self.fields.push((field, value.into()));
        }
    }

    fn catch_up(&mut self, catching: &CatchUp) {
        self.seconds("lag_peak_seconds", "lag_peak_ms", catching.lag);
        self.seconds(
            "catchup_seconds",
            "catchup_ms",
            catching
                .reached
                .map(|at| at.saturating_duration_since(catching.back)),
        );
        if let Some(applied) = catching.transactions {
            self.add("applied_transactions", applied);
        }
    }

    fn onto(self, report: pintail_log::Report) -> pintail_log::Report {
        self.fields
            .into_iter()
            .fold(report, |report, (name, value)| report.field(name, value))
    }
}

fn recovered(
    outage: &Outage,
    catching: &CatchUp,
    cycle: &CycleOutcome,
    tables: IncompleteTables,
    checkpoint_age: Option<Duration>,
    caught_up: bool,
) -> Notice {
    let down = catching.back.saturating_duration_since(outage.started);
    let incomplete = tables.total();
    let state = if caught_up {
        "caught up with the source".to_owned()
    } else {
        let mut state = match cycle.watermark {
            Watermark::Reached => "read to the end of the source's log".to_owned(),
            Watermark::Behind { .. } => "still catching up".to_owned(),
            Watermark::Unknown => "not known to be caught up".to_owned(),
        };
        for (count, what) in [
            (incomplete, "incomplete"),
            (tables.pending_repair_tables, "awaiting a cascade repair"),
            (cycle.unverified_tables, "unverified until reconciled"),
        ] {
            if count > 0 {
                let plural = if count == 1 { "" } else { "s" };
                let _ = write!(state, ", {count} table{plural} {what}");
            }
        }
        state
    };
    let mut facts = Facts::default();
    facts.add("failed_cycles", outage.failed_cycles);
    facts.add("incomplete_tables", incomplete as u64);
    for (name, count) in [
        ("pending_repair_tables", tables.pending_repair_tables),
        ("unverified_tables", cycle.unverified_tables),
    ] {
        if count > 0 {
            facts.add(name, count as u64);
        }
    }
    if let Some(transactions) = backlog(cycle.watermark) {
        facts.add("backlog_transactions", transactions);
    }
    facts.seconds(
        "checkpoint_age_seconds",
        "checkpoint_age_ms",
        checkpoint_age,
    );
    facts.catch_up(catching);
    Notice {
        kind: "replication.recovered",
        message: format!(
            "the source is back after {down:.1}s; {state} down_seconds={down:.1} \
             caught_up={caught_up}{}",
            facts.text,
            down = down.as_secs_f64(),
        ),
        report: facts.onto(
            if caught_up {
                pintail_log::Report::recovered(outage.code, down)
            } else {
                pintail_log::Report::recovered(outage.code, down).awaiting_end()
            }
            .module(module_path!())
            .field("caught_up", caught_up),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: &str = "db_outage";
    const COMPLETE: IncompleteTables = IncompleteTables {
        quarantined_tables: 0,
        awaiting_copy_tables: 0,
        copying_tables: 0,
        missing_tables: 0,
        paused_tables: 0,
        paused_stale_tables: 0,
        pending_repair_tables: 0,
    };

    fn at_the_end() -> CycleOutcome {
        CycleOutcome {
            watermark: Watermark::Reached,
            ..CycleOutcome::default()
        }
    }

    /// One cycle that started and ended at `now`.
    fn cycle(
        outages: &Outages,
        now: Instant,
        outcome: &CycleOutcome,
        tables: IncompleteTables,
    ) -> Option<Notice> {
        outages.reached(DB, now, now, outcome, tables, None)
    }

    fn lose(outages: &Outages, now: Instant) {
        outages.source_unavailable(DB, "cdc.reconnect", "refused", now, ESCALATE_AFTER);
    }

    #[test]
    fn a_restart_reports_one_warning_and_one_recovery() {
        let outages = Outages::default();
        let start = Instant::now();
        assert!(cycle(&outages, start, &at_the_end(), COMPLETE).is_none());
        let first = outages
            .source_unavailable(
                DB,
                "cdc.reconnect",
                "connection closed",
                start + Duration::from_secs(1),
                ESCALATE_AFTER,
            )
            .expect("the first failure is reported");
        assert_eq!(first.kind, "replication.interrupted");
        for second in 2..40 {
            assert!(
                outages
                    .source_unavailable(
                        DB,
                        "cdc.reconnect",
                        "Connection refused",
                        start + Duration::from_millis(1000 + second * 250),
                        ESCALATE_AFTER
                    )
                    .is_none()
            );
        }
        let recovered = cycle(
            &outages,
            start + Duration::from_secs(12),
            &at_the_end(),
            COMPLETE,
        )
        .expect("the recovery is reported");
        assert_eq!(recovered.kind, "replication.recovered");
        assert!(
            recovered.message.contains("down_seconds=11.0")
                && recovered.message.contains("failed_cycles=39")
                && !recovered.message.contains("lag_peak_seconds")
                && recovered.message.contains("caught_up=true"),
            "{}",
            recovered.message
        );
        // Closed: the next success reports nothing.
        assert!(
            cycle(
                &outages,
                start + Duration::from_secs(13),
                &at_the_end(),
                COMPLETE
            )
            .is_none()
        );
    }

    #[test]
    fn an_outage_that_outlasts_the_limit_is_an_error_once() {
        let outages = Outages::default();
        let start = Instant::now();
        let limit = Duration::from_secs(60);
        assert!(
            outages
                .source_unavailable(DB, "cdc.reconnect", "refused", start, limit)
                .is_some()
        );
        assert!(
            outages
                .source_unavailable(
                    DB,
                    "cdc.reconnect",
                    "refused",
                    start + Duration::from_secs(30),
                    limit
                )
                .is_none()
        );
        let escalated = outages
            .source_unavailable(
                DB,
                "cdc.reconnect",
                "refused",
                start + Duration::from_secs(61),
                limit,
            )
            .expect("escalated");
        assert_eq!(escalated.kind, "replication.error");
        assert!(
            outages
                .source_unavailable(
                    DB,
                    "cdc.reconnect",
                    "refused",
                    start + Duration::from_secs(120),
                    limit
                )
                .is_none()
        );
        assert_eq!(
            cycle(
                &outages,
                start + Duration::from_secs(121),
                &CycleOutcome::default(),
                COMPLETE
            )
            .map(|report| report.kind),
            Some("replication.recovered")
        );
    }

    #[test]
    fn a_table_quarantined_after_the_outage_is_not_caught_up() {
        let outages = Outages::default();
        let start = Instant::now();
        let second = Duration::from_secs(1);
        lose(&outages, start);
        // The cycle that set the table aside ended fast, without reading to
        // the end of the log.
        let one = IncompleteTables {
            quarantined_tables: 1,
            ..COMPLETE
        };
        let quarantined = CycleOutcome {
            quarantined: Some("orders".to_owned()),
            ..CycleOutcome::default()
        };
        let recovered = cycle(&outages, start + second, &quarantined, one).expect("source is back");
        assert_eq!(recovered.kind, "replication.recovered");
        assert!(
            recovered.message.contains("caught_up=false")
                && recovered.message.contains("incomplete_tables=1")
                && !recovered.message.contains("catchup_seconds"),
            "{}",
            recovered.message
        );
        // The rest of the database reaches the end; the table is still out.
        assert!(cycle(&outages, start + second * 3, &at_the_end(), one).is_none());
        let status = outages.status(DB, true, one, None, start + second * 3);
        assert!(!status.caught_up && status.watermark == "reached");
        assert_eq!(status.incomplete_tables, 1);
        // Recopied.
        let caught_up =
            cycle(&outages, start + second * 9, &at_the_end(), COMPLETE).expect("now complete");
        assert_eq!(caught_up.kind, "replication.caught_up");
        assert!(
            caught_up.message.contains("complete_after_seconds=8.0")
                && caught_up.message.contains("catchup_seconds=2.0"),
            "{}",
            caught_up.message
        );
        assert!(
            outages
                .status(DB, true, COMPLETE, None, start + second * 9)
                .caught_up
        );
        assert!(cycle(&outages, start + second * 10, &at_the_end(), COMPLETE).is_none());
    }

    #[test]
    fn a_backlog_is_reported_until_the_watermark_is_reached() {
        let outages = Outages::default();
        let start = Instant::now();
        let second = Duration::from_secs(1);
        lose(&outages, start);
        let behind = |transactions, lag| CycleOutcome {
            transactions: Some(400),
            answered_at: Some(start + second * 2),
            watermark: Watermark::Behind {
                transactions: Some(transactions),
            },
            lag: Some(Duration::from_secs(lag)),
            ..CycleOutcome::default()
        };
        let now = start + second * 32;
        let first = cycle(&outages, now, &behind(900, 31), COMPLETE).expect("source is back");
        assert!(
            first.message.contains("down_seconds=2.0")
                && first.message.contains("caught_up=false")
                && first.message.contains("backlog_transactions=900")
                && first.message.contains("lag_peak_seconds=31.0"),
            "{}",
            first.message
        );
        let status = outages.status(DB, true, COMPLETE, None, now);
        assert!(!status.caught_up);
        assert_eq!(status.backlog_transactions, Some(900));
        assert!(cycle(&outages, now + second * 30, &behind(500, 61), COMPLETE).is_none());
        let last = CycleOutcome {
            transactions: Some(500),
            reached_at: Some(now + second * 40),
            lag: Some(Duration::from_secs(20)),
            ..at_the_end()
        };
        let done = cycle(&outages, now + second * 45, &last, COMPLETE).expect("caught up");
        assert!(
            done.message.contains("catchup_seconds=70.0")
                && done.message.contains("lag_peak_seconds=61.0")
                && done.message.contains("applied_transactions=1300"),
            "{}",
            done.message
        );
    }

    #[test]
    fn nothing_outstanding_is_reported_as_caught_up() {
        let outages = Outages::default();
        let start = Instant::now();
        let second = Duration::from_secs(1);
        lose(&outages, start);
        // Deletes below a cursor are only found by a reconciliation.
        let pass = CycleOutcome {
            unverified_tables: 2,
            ..CycleOutcome::default()
        };
        let recovered = cycle(&outages, start + second, &pass, COMPLETE).expect("back");
        assert!(
            recovered.message.contains("caught_up=false")
                && recovered.message.contains("unverified_tables=2")
                && !recovered.message.contains("still catching up"),
            "{}",
            recovered.message
        );
        let status = outages.status(DB, true, COMPLETE, None, start + second);
        assert_eq!((status.watermark, status.unverified_tables), ("unknown", 2));
        for outstanding in [
            IncompleteTables {
                pending_repair_tables: 1,
                ..COMPLETE
            },
            IncompleteTables {
                paused_tables: 1,
                paused_stale_tables: 1,
                ..COMPLETE
            },
        ] {
            assert!(cycle(&outages, start + second * 2, &at_the_end(), outstanding).is_none());
            let status = outages.status(DB, true, outstanding, None, start + second * 2);
            assert_eq!(status.watermark, "reached");
            assert!(!status.caught_up, "{outstanding:?}");
        }
        // A pause that has passed nothing over leaves the table whole.
        let paused = IncompleteTables {
            paused_tables: 1,
            ..COMPLETE
        };
        let caught_up = cycle(&outages, start + second * 3, &at_the_end(), paused);
        assert_eq!(
            caught_up.map(|notice| notice.kind),
            Some("replication.caught_up")
        );
    }

    #[test]
    fn a_paused_table_is_incomplete_once_a_write_was_passed_over() {
        let directory = tempfile::tempdir().expect("data directory");
        let mut metadata =
            MetaStore::open(&directory.path().join("pintail-meta.db")).expect("metadata");
        let now = "2026-07-30T00:00:00Z";
        metadata
            .upsert_database("db-paused", "shop", b"secret", now)
            .expect("database");
        for name in ["orders", "order_lines"] {
            metadata
                .upsert_snapshot_table("db-paused", name, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("register");
            metadata
                .complete_snapshot_table("db-paused", name)
                .expect("copy");
        }
        metadata
            .set_database_replication_state("db-paused", "cdc", now)
            .expect("streaming");
        let of = |metadata: &MetaStore| {
            let database = metadata.database("db-paused").unwrap().unwrap();
            IncompleteTables::of(metadata, &database).expect("tables")
        };
        assert_eq!(of(&metadata), COMPLETE);
        metadata.pause_table("db-paused", "orders").expect("pause");
        let paused = of(&metadata);
        assert_eq!((paused.paused_tables, paused.total()), (1, 0));
        metadata
            .mark_table_paused_skipped("db-paused", "orders")
            .expect("skipped");
        let stale = of(&metadata);
        assert_eq!((stale.paused_stale_tables, stale.total()), (1, 1));
        assert!(!stale.settled());

        metadata
            .queue_cascade_keys(
                "db-paused",
                &[pintail_meta::CascadeKeyRecord {
                    child: "order_lines".to_owned(),
                    parent: "orders".to_owned(),
                    key_json: "[1]".to_owned(),
                }],
            )
            .expect("queue");
        assert_eq!(of(&metadata).pending_repair_tables, 1);

        // It runs under change capture still, whatever its latest probe would
        // choose for a database that begins now.
        let mut probe = crate::supervisor::baskets("CASCADE");
        "order_lines".clone_into(&mut probe.tables[1].name);
        probe.capabilities.recommended_mode = pintail_probe::RecommendedMode::Polling;
        let probe = serde_json::to_string(&probe).expect("probe");
        metadata
            .refresh_database_probe_json("db-paused", &probe, now)
            .expect("probe");
        assert_eq!(of(&metadata).pending_repair_tables, 1, "change capture");
    }

    #[test]
    fn an_outage_nobody_follows_any_more_is_reported_as_over() {
        let outages = Outages::default();
        let now = Instant::now();
        assert!(outages.take(DB).is_none(), "nothing was open");
        lose(&outages, now);
        let over = outages.take(DB).expect("the outage was open");
        assert_eq!(
            (over.code(), over.kind_name()),
            ("cdc.reconnect", Some("abandoned"))
        );
        assert!(outages.take(DB).is_none(), "said once");
        // The source came back and the catch-up was still to be reported.
        lose(&outages, now);
        cycle(&outages, now, &CycleOutcome::default(), COMPLETE);
        assert!(outages.take(DB).is_some());
    }

    #[test]
    fn an_outage_before_the_catch_up_continues_the_same_incident() {
        let outages = Outages::default();
        let now = Instant::now();
        outages.source_unavailable(DB, "cdc.reprobe", "refused", now, ESCALATE_AFTER);
        cycle(&outages, now, &CycleOutcome::default(), COMPLETE).expect("back, not caught up");
        lose(&outages, now);
        let ended = cycle(&outages, now, &at_the_end(), COMPLETE).expect("caught up");
        assert_eq!(ended.report.code(), "cdc.reprobe");
        assert!(!ended.report.awaits_end());
    }

    /// The database starts caught up, so each `false` below comes from the
    /// check it is about.
    #[test]
    fn a_status_is_caught_up_only_while_every_reason_holds() {
        const ID: &str = "db-status";
        let directory = tempfile::tempdir().expect("data directory");
        let metadata =
            MetaStore::open(&directory.path().join("pintail-meta.db")).expect("metadata");
        let now = "2026-07-30T00:00:00Z";
        metadata
            .upsert_database(ID, "shop", b"secret", now)
            .expect("database");
        metadata
            .upsert_snapshot_table(ID, "orders", Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("register");
        metadata
            .complete_snapshot_table(ID, "orders")
            .expect("copy");
        metadata
            .set_database_replication_state(ID, "cdc", now)
            .expect("streaming");
        let caught_up = |metadata: &MetaStore| {
            let database = metadata.database(ID).unwrap().unwrap();
            ReplicationStatus::of(metadata, &database)
                .expect("status")
                .expect("a replicated database")
                .caught_up
        };
        let prove = || {
            let now = Instant::now();
            OUTAGES.reached(ID, now, now, &at_the_end(), COMPLETE, None);
        };
        assert!(!caught_up(&metadata), "no cycle has run");
        prove();
        assert!(caught_up(&metadata));

        metadata
            .set_database_mode(ID, "paused", now)
            .expect("pause");
        OUTAGES.source_unavailable(
            ID,
            "cdc.reconnect",
            "refused",
            Instant::now(),
            ESCALATE_AFTER,
        );
        let database = metadata.database(ID).unwrap().unwrap();
        let paused = ReplicationStatus::of(&metadata, &database)
            .unwrap()
            .unwrap();
        assert!(
            !paused.caught_up && paused.outage_seconds.is_none(),
            "{paused:?}"
        );
        OUTAGES.forget(ID);
        metadata.set_database_mode(ID, "cdc", now).expect("resume");
        assert!(!caught_up(&metadata), "no cycle since the pause");
        prove();
        assert!(caught_up(&metadata));

        // The log of one server is in question, and another one goes on.
        metadata
            .upsert_snapshot_checkpoint(ID, "gtid", Some(""), Some("bin.000001"), Some(4), now)
            .expect("a position");
        let doubted = pintail_meta::DoubtedServer {
            server: "first".to_owned(),
            why: "its log went back".to_owned(),
            another: false,
            for_good: false,
            since: now.to_owned(),
            read: Vec::new(),
        };
        metadata.doubt_server(ID, doubted).expect("a doubt");
        let database = metadata.database(ID).unwrap().unwrap();
        let status = ReplicationStatus::of(&metadata, &database)
            .unwrap()
            .unwrap();
        let shown = status.waiting_for_source.expect("it is named");
        assert!(shown.aside && shown.log_in_question);
        assert!(shown.needs_confirmation && status.caught_up);
        assert_eq!(shown.confirm.as_deref(), Some("first"));
        assert!(shown.since.starts_with("2026-07-30T00:00:00"));

        metadata
            .mark_table_needs_resync(ID, "orders", "its storage failed")
            .expect("quarantine");
        assert!(!caught_up(&metadata), "a table is quarantined");
        OUTAGES.forget(ID);
    }

    #[test]
    fn a_new_outage_abandons_the_catch_up_before_it() {
        let outages = Outages::default();
        let start = Instant::now();
        let second = Duration::from_secs(1);
        lose(&outages, start);
        assert!(cycle(&outages, start + second, &CycleOutcome::default(), COMPLETE).is_some());
        lose(&outages, start + second * 2);
        let status = outages.status(DB, true, COMPLETE, None, start + second * 5);
        assert_eq!(status.outage_seconds, Some(3.0));
        assert!(!status.caught_up);
        let recovered = cycle(&outages, start + second * 6, &at_the_end(), COMPLETE).unwrap();
        assert_eq!(recovered.kind, "replication.recovered");
        assert!(recovered.message.contains("caught_up=true"));
        assert!(cycle(&outages, start + second * 7, &at_the_end(), COMPLETE).is_none());
    }
}
