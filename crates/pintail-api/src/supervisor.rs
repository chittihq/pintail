use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};

use chrono::{DateTime, Utc};
use pintail_cdc::{CdcOptions, CdcTarget, RetiredTables, Watermark, run_cdc};
use pintail_meta::{DatabaseRecord, MetaStore, TableRecord};
use pintail_poll::{
    CascadePlan, CascadeTable, PollOptions, PollTarget, TablePollOutcome, apply_cascade_plan,
    comparison_under_way, plan_cascade_pass, read_cascade_queues, run_poll_cycle,
};
use pintail_probe::ProbeReport;
use pintail_store::StoreOptions;
use pintail_types::{in_any_case, same_in_any_case};

use crate::{
    ApiState,
    backup::start_scheduled_if_due,
    events::ApiEvent,
    outage::{CycleOutcome, IncompleteTables, OUTAGES, checkpoint_age},
    snapshot::table_directory,
    source::NoSource,
    state::{JobClaim, JobSignal, panic_point, run_job, spawn_job},
};

const SUPERVISOR_INTERVAL: Duration = Duration::from_secs(5);

/// Why a cycle failed, and whether the cause was only that the source could
/// not be reached - which the next cycle retries from the checkpoint, and
/// which is reported as one outage rather than an error per cycle.
struct CycleError {
    message: String,
    /// The report code when the source was unreachable: what the cycle was
    /// doing when it lost the source (`cdc.reconnect`, `cdc.reprobe` or
    /// `cdc.resnapshot`). `None` for every other failure.
    unavailable: Option<&'static str>,
}

impl From<String> for CycleError {
    fn from(message: String) -> Self {
        Self {
            message,
            unavailable: None,
        }
    }
}

impl CycleError {
    fn source(message: String, source_unavailable: bool) -> Self {
        Self {
            message,
            unavailable: source_unavailable.then_some("cdc.reconnect"),
        }
    }

    fn cdc(error: &pintail_cdc::CdcError) -> Self {
        Self {
            message: display(error),
            unavailable: error.source_unavailable().then_some(match error {
                pintail_cdc::CdcError::Probe(_) => "cdc.reprobe",
                pintail_cdc::CdcError::Snapshot(_) => "cdc.resnapshot",
                _ => "cdc.reconnect",
            }),
        }
    }
}

/// How long one replication cycle may run before it returns at its next
/// commit. A source written faster than it is applied has no end of binlog
/// to reach, so an unbounded cycle ran for as long as the backlog lasted:
/// its run stayed open, the status it reports at the end never moved, and
/// the job slot was never free. The next cadence continues from where this
/// one stopped.
const CYCLE_BUDGET: Duration = Duration::from_secs(30);

/// [`CYCLE_BUDGET`], or `PINTAIL_CYCLE_BUDGET_MS`, which lets a test harness
/// spread a backlog over several cycles without writing half a minute of it.
fn cycle_budget() -> Duration {
    std::env::var("PINTAIL_CYCLE_BUDGET_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(CYCLE_BUDGET, |ms| Duration::from_millis(ms.max(100)))
}

/// Unflushed row bytes a database's tables may hold between them when a
/// cycle ends: what the next cycle's open replays from their logs.
const SETTLED_MEMTABLE_BYTES: usize = 8 * 1024 * 1024;

/// The supervision cadence: five seconds in production, overridable through
/// `PINTAIL_SUPERVISOR_INTERVAL_MS` so test harnesses stop paying multiples
/// of five seconds for every adoption, auto-include, and re-probe wait.
/// Clamped to 100ms so a typo cannot turn supervision into a busy loop.
fn supervisor_interval() -> Duration {
    std::env::var("PINTAIL_SUPERVISOR_INTERVAL_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .map_or(SUPERVISOR_INTERVAL, |ms| Duration::from_millis(ms.max(100)))
}

/// Starts Pintail's per-database finite replication supervisor.
///
/// Every eligible database receives an independent task on each cadence. A
/// source or storage failure is contained to that database and retried on a
/// later cadence.
#[must_use]
pub fn spawn(
    state: ApiState,
    mut shutdown: tokio::sync::broadcast::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    // Metadata upkeep runs beside the supervisor, not inside its cadence: a
    // full integrity check of a large file takes seconds, and the five-second
    // replication cycle must not wait on it.
    tokio::spawn(crate::metadata_health::run(
        state.clone(),
        shutdown.resubscribe(),
    ));
    tokio::spawn(async move {
        // No job survives a restart, so any table still marked
        // 'snapshotting' holds a PARTIAL copy from a process that died
        // mid-resnapshot. Left alone it answered queries as a healthy
        // 'streaming' table with a fraction of the source's rows -
        // quarantine each one visibly before the first cadence runs.
        // Databases whose copy the restart cut short, and whether that copy
        // was a forced re-snapshot. Quarantining the tables is only half of
        // recovery: a database interrupted mid-snapshot is left in
        // 'created', 'probed' or 'snapshotting', none of which the
        // supervisor schedules, so nothing would ever run its cycles, reach
        // the automatic table repair, or copy the tables it never got to.
        // A production instance sat that way for over a day with most of its
        // tables quarantined or never copied. The copy is re-armed here, on
        // the same job slot an operator's click would take.
        let mut resume: std::collections::BTreeMap<String, bool> =
            std::collections::BTreeMap::new();
        // Of those, the ones whose first copy had its position: a copy of the
        // tables that are missing, all in one, and not table after table.
        let mut first = Vec::new();
        if let Ok(metadata) = state.metadata() {
            first = leave_first_snapshots_unfinished(&metadata);
            restore_tables_after_restart(&state, &metadata);
            match metadata.quarantine_interrupted_snapshots(
                "a table copy was interrupted by a restart; resync to repair the partial data",
            ) {
                Ok(interrupted) => {
                    for (database_id, table) in interrupted {
                        state.publish(ApiEvent::database(
                            "resnapshot.interrupted",
                            &database_id,
                            format!(
                                "{table} was mid-copy when the process stopped; \
                                 flagged needs_resync so the partial data never \
                                 answers as healthy"
                            ),
                        ));
                        resume.entry(database_id).or_insert(false);
                    }
                }
                Err(error) => {
                    state.publish(ApiEvent::database(
                        "supervisor.error",
                        "control-plane",
                        format!("interrupted-snapshot sweep failed: {error}"),
                    ));
                }
            }
            follow_live_tables_marked_retired(&state, &metadata);
            // A database row still in 'snapshotting' was a FORCED copy, which
            // recopies everything; resuming it non-forced would leave the
            // tables the sweep did not touch believing they are current.
            match metadata.databases_left_snapshotting() {
                Ok(forced) => {
                    for database_id in forced {
                        begin_anew(&state, &metadata, &database_id);
                        resume.insert(database_id, true);
                    }
                }
                Err(error) => {
                    state.publish(ApiEvent::database(
                        "supervisor.error",
                        "control-plane",
                        format!("interrupted-database sweep failed: {error}"),
                    ));
                }
            }
            for database_id in &first {
                resume.entry(database_id.clone()).or_insert(false);
            }
            // After the sweeps above, so a copy they re-armed is owed and
            // not named: it replaces the table's rows anyway. Advice only;
            // the operator decides when to resync.
            if let Ok(data_dir) = state.data_dir() {
                crate::value_audit::warn_at_startup(data_dir, &metadata);
            }
        }
        for (database_id, force) in resume {
            // A database already replicating lost one table's copy, not its
            // snapshot: repair that table the way the stream would, and the
            // rest of the database stays live meanwhile.
            if !force
                && !first.contains(&database_id)
                && let Ok(metadata) = state.metadata()
                && let Ok(Some(database)) = metadata.database(&database_id)
                && let Ok(true) = crate::snapshot::has_handed_off(&metadata, &database)
            {
                state.publish(ApiEvent::database(
                    "resync.resumed",
                    &database_id,
                    "the table copy interrupted by the restart resumes as a table resync; \
                     the rest of the database stays live",
                ));
                crate::controls::auto_resync_quarantined(&state, &database_id);
                continue;
            }
            match crate::snapshot::begin_snapshot_job(&state, &database_id, force) {
                Ok(run_id) => state.publish(ApiEvent::database(
                    "snapshot.resumed",
                    &database_id,
                    format!(
                        "a copy interrupted by the restart is resuming as snapshot {run_id}\
                         {}",
                        if force {
                            " (forced: it was a full re-snapshot)"
                        } else {
                            ""
                        }
                    ),
                )),
                // Said out loud rather than swallowed: a paused database is an
                // operator's choice and stays put, but anything else here is
                // the exact silence that let the stranding go unnoticed.
                Err(error) => state.publish(ApiEvent::database(
                    "snapshot.resume_failed",
                    &database_id,
                    format!("the copy interrupted by the restart could not resume: {error}"),
                )),
            }
        }
        supervise_until_shutdown(&state, &mut shutdown).await;
    })
}

/// Starts cycles at the cadence, and at once for a database whose cycle
/// asks for its next one, until shutdown.
async fn supervise_until_shutdown(
    state: &ApiState,
    shutdown: &mut tokio::sync::broadcast::Receiver<()>,
) {
    let mut interval = tokio::time::interval(supervisor_interval());
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // A change-capture cycle that followed its stream to the end of its
    // window asks for the next one here, by database, instead of leaving
    // the source unread until the cadence comes round. Only that database
    // is looked at: every other one keeps its cadence.
    let (resume, mut resumed) = tokio::sync::mpsc::unbounded_channel::<String>();
    loop {
        tokio::select! {
            _ = interval.tick() => supervise_once(state, &resume, None),
            Some(database_id) = resumed.recv() => {
                supervise_once(state, &resume, Some(&database_id));
            }
            _ = shutdown.recv() => break,
        }
    }
}

/// Begins the full copy a restart cut short anew. It stays owed that way, and
/// no table reads as whole, when the first attempt cannot reach the source.
fn begin_anew(state: &ApiState, metadata: &MetaStore, database_id: &str) {
    if let Err(error) = metadata.begin_resnapshot(database_id, None, &Utc::now().to_rfc3339()) {
        state.publish(ApiEvent::database(
            "snapshot.resume_failed",
            database_id,
            format!("the interrupted copy could not begin anew: {error}"),
        ));
    }
}

/// Turns every database whose first snapshot captured its position and never
/// handed off into one that failed there ([`crate::snapshot::leave_unfinished`]).
/// Its tables may all read complete, or none: nothing else would ever start
/// its stream. Returns those databases. Only an earlier version leaves one: a
/// copy marks its database now, and one so marked starts over.
fn leave_first_snapshots_unfinished(metadata: &MetaStore) -> Vec<String> {
    let reason = "the first snapshot was interrupted by a restart";
    metadata
        .databases()
        .unwrap_or_default()
        .into_iter()
        .filter(|database| {
            matches!(database.state.as_str(), "created" | "probed")
                && matches!(metadata.snapshot_checkpoint(&database.id), Ok(Some(_)))
        })
        .filter(|database| {
            crate::snapshot::leave_unfinished(metadata, &database.id, reason).is_ok()
        })
        .map(|database| database.id)
        .collect()
}

/// Starts a cycle for every eligible database whose job slot is free, or
/// for `only` when one database asked for its next cycle.
pub(crate) fn supervise_once(
    state: &ApiState,
    resume: &tokio::sync::mpsc::UnboundedSender<String>,
    only: Option<&str>,
) {
    let databases = match state.metadata().and_then(|metadata| {
        metadata
            .databases()
            .map_err(crate::error::ApiError::internal)
    }) {
        Ok(databases) => databases,
        Err(error) => {
            state.publish(ApiEvent::database(
                "supervisor.error",
                "control-plane",
                error.to_string(),
            ));
            return;
        }
    };
    for database in databases
        .into_iter()
        .filter(|database| only.is_none_or(|id| database.id == id))
    {
        // A panic over one database must not keep the rest from their cycles,
        // now or on any later tick. The panic hook reports it.
        let considered = std::panic::AssertUnwindSafe(|| start_if_due(state, resume, database));
        let _ = std::panic::catch_unwind(considered);
    }
}

/// A database whose tables are being copied, or that was marked for it, and
/// whose job slot is free has lost the job that did it: a purge recovery cut
/// short by an operator action, by a pause, or by a stop. No cycle runs in
/// those states, so it is left as any copy that did not finish.
fn leave_abandoned_copy(state: &ApiState, database_id: &str) {
    // Read again under the slot: a job may have taken it, or ended, since.
    let Ok(_claim) = state.acquire_automatic_job(database_id, "an abandoned copy") else {
        return;
    };
    if let Ok(metadata) = state.metadata()
        && let Ok(Some(database)) = metadata.database(database_id)
        && matches!(database.state.as_str(), "snapshotting" | "needs_resync")
    {
        let reason = "the copy of its tables was cut short";
        let _ = crate::snapshot::leave_unfinished(&metadata, database_id, reason);
    }
}

/// Starts what `database` is due: the copy a reset or a change of mode owes
/// it, or its next cycle.
fn start_if_due(
    state: &ApiState,
    resume: &tokio::sync::mpsc::UnboundedSender<String>,
    database: DatabaseRecord,
) {
    if matches!(database.state.as_str(), "snapshotting" | "needs_resync") {
        leave_abandoned_copy(state, &database.id);
        return;
    }
    // A database still owed a full copy has no tables or no position: there
    // is nothing to replicate until one gets that far.
    if crate::snapshot::resume_owed_copy(state, &database) || !eligible(&database) {
        return;
    }
    // A polling cycle overwrites the source checkpoint with a polling
    // one, and CDC can never start from that - so a database switched
    // from polling back to cdc has no position to resume from and every
    // cycle would fail with "polling checkpoint cannot start CDC". The
    // only honest handoff is a fresh snapshot: resuming from any older
    // binlog position would skip the interval polling covered, and there
    // is no per-table shortcut because every table shares the position.
    // (This previously worked only by accident, when the old
    // whole-database resync endpoint happened to run right after a mode
    // switch and rebuilt the checkpoint as a side effect.)
    if crate::snapshot::running_mode(&database) == Some("cdc")
        && let Ok(metadata) = state.metadata()
        && let Ok(Some(checkpoint)) = metadata.snapshot_checkpoint(&database.id)
        && checkpoint.kind == "polling"
    {
        if crate::snapshot::copy_has_to_wait(&database.id, "") {
            return;
        }
        // A begin failure means the job is already active or the
        // control plane hiccupped; the next cadence retries. Said out
        // loud rather than swallowed: the e2e gate twice watched a
        // database sit in exactly this state for its whole two-minute
        // adoption window with nothing in the log to say why - the
        // handoff was retrying against a held job lock every cadence,
        // and silence here is indistinguishable from not trying.
        let begun =
            crate::snapshot::begin_snapshot_job(state, &database.id, true).and_then(|run_id| {
                pintail_failpoint::hit("supervisor.handoff.after_begin")
                    .map_err(crate::error::ApiError::internal)?;
                Ok(run_id)
            });
        match begun {
            Ok(run_id) => {
                state.publish(ApiEvent::database(
                    "resync.auto",
                    &database.id,
                    format!("rebuilding the CDC handoff after polling via snapshot {run_id}"),
                ));
            }
            Err(error) => {
                state.publish(ApiEvent::database(
                    "resync.retry",
                    &database.id,
                    format!("the CDC handoff rebuild will retry next cadence: {error}"),
                ));
            }
        }
        return;
    }
    if let Ok(claim) = state.acquire_job(&database.id) {
        start_cycle(state, resume, database, claim);
    }
}

/// How a cycle ended, for what comes after it.
#[derive(Clone, Copy, Default)]
struct CycleEnd {
    /// The next cycle should start at once.
    followed: bool,
    /// It could not reach its source.
    source_away: bool,
}

/// Runs one cycle on a thread and runtime of its own, which hold `claim`
/// until the cycle has ended, however it ends.
pub(crate) fn start_cycle(
    state: &ApiState,
    resume: &tokio::sync::mpsc::UnboundedSender<String>,
    database: DatabaseRecord,
    claim: JobClaim,
) {
    let run_id = crate::state::random_identifier("run_", 16);
    let started = std::time::Instant::now();
    let database = Arc::new(database);
    let cycle = {
        let (state, resume) = (state.clone(), resume.clone());
        let (database, run_id) = (Arc::clone(&database), run_id.clone());
        move |claim: JobClaim| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let cycle = supervise_database(&state, &database, claim.signal(), &run_id);
            let ended = run_job(runtime, cycle).unwrap_or_else(|error| {
                fail_cycle(&state, &database, &run_id, started, error.into());
                CycleEnd::default()
            });
            // Deleted or changed while the cycle ran: nothing else will clear
            // what it recorded after the change did.
            if superseded(&state, &database) {
                forget_replication(&database.id);
            }
            drop(claim);
            after_cycle(&state, &database.id, ended.source_away);
            if ended.followed {
                // A supervisor that has shut down is not listening, and
                // nothing is owed to it.
                let _ = resume.send(database.id.clone());
            }
        }
    };
    if let Err((error, _claim)) = spawn_job("supervisor", claim, cycle) {
        let error = format!("could not start the cycle: {error}");
        fail_cycle(state, &database, &run_id, started, error.into());
    }
}

/// Records a cycle that failed: its run and its database say so until a later
/// cycle succeeds. The next one starts at the cadence, not at once.
fn fail_cycle(
    state: &ApiState,
    database: &DatabaseRecord,
    run_id: &str,
    started: std::time::Instant,
    failure: CycleError,
) {
    let CycleError {
        message,
        unavailable,
    } = failure;
    if let Ok(metadata) = state.metadata() {
        let elapsed = elapsed_ms(started);
        let _ = metadata.finish_sync_run(run_id, "error", 0, 0, elapsed, Some(&message));
        // It says nothing about a database that was paused, or given another
        // source or mode, meanwhile.
        if !superseded(state, database) {
            let now = Utc::now().to_rfc3339();
            let _ = metadata.fail_database_job(&database.id, &message, &now);
        }
    }
    state.record_replication_cycle(0, false);
    report_failed_cycle(state, &database.id, message, unavailable);
}

fn eligible(database: &DatabaseRecord) -> bool {
    // effective_mode is unset when the operator resumes to 'auto': the mode
    // change deliberately clears it for recomputation. Requiring it here
    // meant a pause followed by resume-to-auto unscheduled the database
    // FOREVER - the badge kept saying streaming while no cycle ever ran
    // again. An unset mode with a probe in hand is recomputed by the cycle.
    let mode_known = match database.effective_mode.as_deref() {
        Some(mode) => matches!(mode, "cdc" | "polling"),
        // Or it was named when the database was created, and a copy that
        // probed by itself failed before it had run in any.
        None => database.mode != "paused",
    };
    // state stays 'paused' after a resume to 'auto' - the pause wrote it and
    // the auto arm deliberately defers recomputation. That combination is a
    // database WAITING for its first cycle, not a stopped one; requiring a
    // live state here was the other half of the resume-to-auto trap.
    let state_live = matches!(database.state.as_str(), "streaming" | "polling" | "error")
        || (database.state == "paused" && database.mode != "paused");
    // A local database has no source to replicate from. It is refused on
    // kind FIRST, before any mode/state reasoning: a synthesized catalog
    // gives it a probe_json, so every other condition here could pass.
    database.kind != "local"
        && database.mode != "paused"
        && database.probe_json.is_some()
        && mode_known
        && state_live
}

/// Runs one replication cycle and records it. Returns whether the next
/// cycle should start at once: a change-capture cycle that succeeded and
/// stayed on its stream for a whole cadence has, by ending, stopped reading
/// a source that may be writing. Anything else - a failure, a polling
/// cycle, a cycle that returned early or gave way to an operator - waits
/// for the cadence, which is what keeps a cycle that cannot run from
/// spinning.
async fn supervise_database(
    state: &ApiState,
    database: &DatabaseRecord,
    signal: &JobSignal,
    run_id: &str,
) -> CycleEnd {
    let started = std::time::Instant::now();
    // Derived exactly as run_cycle derives it, so the success path's
    // replication-state write (which insists on cdc|polling) re-persists the
    // mode that 'auto' cleared instead of being silently rejected.
    let kind = database
        .effective_mode
        .clone()
        .filter(|mode| matches!(mode.as_str(), "cdc" | "polling"))
        .or_else(|| {
            let report: ProbeReport = serde_json::from_str(database.probe_json.as_deref()?).ok()?;
            Some(crate::snapshot::effective_mode(database, &report).to_owned())
        })
        .unwrap_or_else(|| "replication".to_owned());
    let kind = kind.as_str();
    if let Ok(metadata) = state.metadata() {
        let _ = metadata.start_sync_run(run_id, &database.id, None, kind, &Utc::now().to_rfc3339());
    }
    let cycle_started = std::time::Instant::now();
    let result = signal
        .until_cancelled(Box::pin(run_cycle(state, database, signal)))
        .await;
    pintail_log::log_debug!(
        "supervisor cycle db={} kind={kind} total_ms={} cut_short={}",
        database.id,
        cycle_started.elapsed().as_millis(),
        result.is_none()
    );
    let followed = kind == "cdc"
        && matches!(result, Some(Ok(_)))
        && !signal.stop().requested()
        && cycle_started.elapsed() >= supervisor_interval();
    let source_away =
        matches!(&result, Some(Err(CycleError { unavailable, .. })) if unavailable.is_some());
    match result {
        // The slot was taken mid-cycle. What the cycle had committed stays
        // committed and the rest is read again from the checkpoint; nothing
        // is recorded against the database, which did nothing wrong.
        None => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(
                    run_id,
                    "completed",
                    0,
                    0,
                    elapsed_ms(started),
                    Some("ended early: an operator action took the job slot"),
                );
            }
        }
        Some(Ok(outcome)) => {
            finish_cycle(state, database, run_id, kind, elapsed_ms(started), &outcome);
            report_reached_source(state, database, cycle_started, &outcome);
            if outcome.rows > 0 {
                state.publish(ApiEvent::database(
                    "replication.progress",
                    &database.id,
                    format!("{kind} cycle applied {} rows or tombstones", outcome.rows),
                ));
            }
        }
        Some(Err(failure)) => fail_cycle(state, database, run_id, started, failure),
    }
    CycleEnd {
        followed,
        source_away,
    }
}

/// Records a cycle that reached the source. One that ended by setting a table
/// aside did not finish its work: the stream stopped at that table's rows, so
/// its run is an error and the state an earlier failure left is not lifted.
/// The next cycle, which passes the table over, does both.
fn finish_cycle(
    state: &ApiState,
    database: &DatabaseRecord,
    run_id: &str,
    kind: &str,
    duration_ms: u64,
    outcome: &CycleOutcome,
) {
    let quarantined = outcome.quarantined.as_deref();
    if let Ok(metadata) = state.metadata() {
        let status = if quarantined.is_some() {
            "error"
        } else {
            "completed"
        };
        let _ = metadata.finish_sync_run(run_id, status, outcome.rows, 0, duration_ms, quarantined);
        if quarantined.is_none() {
            let now = Utc::now().to_rfc3339();
            let _ = metadata.set_database_replication_state(&database.id, kind, &now);
        }
    }
    state.record_replication_cycle(outcome.rows, quarantined.is_none());
}

/// Whether a database is no longer the one a job started on: deleted, or
/// given another mode or connection since. What the cycle proved is about the
/// earlier one. Every such change is stored before it calls
/// [`forget_replication`], so a cycle that records and then finds none
/// cannot outlive one.
pub(crate) fn superseded(state: &ApiState, started_on: &DatabaseRecord) -> bool {
    let stored = state
        .metadata()
        .map(|metadata| metadata.database(&started_on.id));
    match stored {
        Ok(Ok(Some(now))) => {
            now.mode != started_on.mode || now.encrypted_dsn != started_on.encrypted_dsn
        }
        Ok(Ok(None)) => true,
        _ => false,
    }
}

/// Tells the outage tracker what the cycle proved, with the tables read after
/// the cycle recorded itself, and publishes what follows from it.
fn report_reached_source(
    state: &ApiState,
    database: &DatabaseRecord,
    started: std::time::Instant,
    outcome: &CycleOutcome,
) {
    if superseded(state, database) {
        return;
    }
    crate::controls::forget_copy_outages(&database.id);
    let read = state.metadata().map_err(display).and_then(|metadata| {
        // As the cycle left it: a table it copied can have made others wait
        // for a repair that the probe before it knew no reason for.
        let now = metadata.database(&database.id).map_err(display)?;
        let now = now.ok_or_else(|| "the database is gone".to_owned())?;
        let tables = IncompleteTables::of(&metadata, &now).map_err(display)?;
        let age = checkpoint_age(&metadata, &database.id).map_err(display)?;
        Ok((tables, age))
    });
    // Without the tables nothing can be said about them; the next cycle asks
    // again and the outage stays open until one can.
    let (tables, age) = match read {
        Ok(read) => read,
        Err(error) => {
            pintail_log::log_error!(
                "supervisor cycle db={} could not read its tables: {error}",
                database.id
            );
            return;
        }
    };
    pintail_log::log_debug!(
        "supervisor cycle db={} watermark={:?} checkpoint_advanced={} incomplete_tables={}",
        database.id,
        outcome.watermark,
        outcome.checkpoint_advanced,
        tables.total()
    );
    let now = std::time::Instant::now();
    if let Some(notice) = OUTAGES.reached(&database.id, started, now, outcome, tables, age) {
        state.publish_reported(
            ApiEvent::database(notice.kind, &database.id, notice.message),
            Some(notice.report.hashed("database", &database.id)),
        );
    }
}

/// A failure the source caused by being unreachable belongs to its outage,
/// which reports itself once; any other failure is an error every time.
pub(crate) fn report_failed_cycle(
    state: &ApiState,
    database_id: &str,
    error: String,
    unavailable: Option<&'static str>,
) {
    let Some(code) = unavailable else {
        state.publish(ApiEvent::database("replication.error", database_id, error));
        return;
    };
    match OUTAGES.source_unavailable(
        database_id,
        code,
        &error,
        std::time::Instant::now(),
        crate::outage::escalate_after(),
    ) {
        Some(notice) => state.publish_reported(
            ApiEvent::database(notice.kind, database_id, notice.message),
            Some(notice.report.hashed("database", database_id)),
        ),
        None => pintail_log::log_debug!(
            "replication.retry db={database_id} source still unavailable: {error}"
        ),
    }
}

/// Publishes that nothing is taken from the source any more, or is again: a
/// page that is open reads the state when something happens.
fn tell_of_the_wait(state: &ApiState, database_id: &str, wait: Option<&pintail_cdc::SourceWait>) {
    static TOLD: Mutex<BTreeMap<String, (String, bool, bool)>> = Mutex::new(BTreeMap::new());
    let now = wait.map(|wait| (wait.server.clone(), wait.doubt.is_some(), wait.aside));
    let mut told = TOLD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = match &now {
        Some(now) => told.insert(database_id.to_owned(), now.clone()),
        None => told.remove(database_id),
    };
    drop(told);
    if before == now {
        return;
    }
    let (kind, message) = match wait {
        Some(wait) => ("replication.source_in_doubt", wait.to_string()),
        None => (
            "replication.source_known",
            "the source is the one this mirror is of: replication goes on".to_owned(),
        ),
    };
    state.publish(ApiEvent::database(kind, database_id, message));
}

/// What follows every cycle once its job slot is free again.
fn after_cycle(state: &ApiState, database_id: &str, source_away: bool) {
    // Not while the source is away: a copy that then got the slot just as it
    // came back would keep every other table waiting for its own length. The
    // cycle that finds the source goes first, and the copies follow it.
    // Nor while it lacks transactions applied here: a table copied from it
    // would lose what they changed, for good.
    let wait = state
        .metadata()
        .and_then(|metadata| {
            pintail_cdc::SourceWait::shown(&metadata, database_id)
                .map_err(crate::error::ApiError::internal)
        })
        .ok()
        .flatten();
    tell_of_the_wait(state, database_id, wait.as_ref());
    let behind = wait.is_some_and(|wait| !wait.aside);
    let held = behind || source_away && OUTAGES.holds_copies(database_id);
    if !held {
        // A table CDC quarantined (needs_resync) stays frozen until recopied;
        // under binlog_row_metadata=MINIMAL that legitimately happens when the
        // stream falls more than one hidden ALTER behind, so the repair cannot
        // wait for an operator. The release above is deliberate: the repair
        // claims the job slot afresh, exactly as the operator endpoint would,
        // and losing the claim to another claimant in the window costs one
        // cycle, not correctness.
        crate::controls::auto_resync_quarantined(state, database_id);
        // Included tables the catalog lost are never recreated by the stream,
        // which only adopts tables it sees created; the same non-forced snapshot
        // an operator would start copies them, on a gap so it cannot loop.
        crate::upstream::repair_catalog_drift(state, database_id);
    }
    if let Err(error) = start_scheduled_if_due(state, database_id) {
        state.publish(ApiEvent::database(
            "backup.schedule.error",
            database_id,
            error.to_string(),
        ));
    }
}

#[allow(clippy::too_many_lines)]
async fn run_cycle(
    state: &ApiState,
    database: &DatabaseRecord,
    signal: &JobSignal,
) -> Result<CycleOutcome, CycleError> {
    panic_point("cycle", &database.id);
    #[cfg(test)]
    crate::state::stored_off_the_stream(&database.id).await;
    let phase = std::time::Instant::now();
    let report: ProbeReport = serde_json::from_str(
        database
            .probe_json
            .as_deref()
            .ok_or_else(|| "database has not been probed".to_owned())?,
    )
    .map_err(display)?;
    let metadata = state.metadata().map_err(display)?;
    // Whatever kept a copy from recording its own end: this cycle holds the
    // slot, so none is under way, and it must not write to half of a table.
    metadata
        .abandon_table_copies(&database.id, "its copy did not finish")
        .map_err(display)?;
    let records = metadata.tables(&database.id).map_err(display)?;
    let checkpoint_before = metadata
        .checkpoint_updated_at(&database.id)
        .map_err(display)?;
    let metadata_path = state.metadata_path().map_err(display)?.to_path_buf();
    let root = state
        .data_dir()
        .map_err(display)?
        .join("databases")
        .join(&database.id)
        .join("tables");
    let targets = open_targets(&metadata_path, &database.id, &root, &report, &records)?;
    drop(metadata);
    pintail_log::log_debug!(
        "supervisor cycle db={} opened {} targets in {}ms",
        database.id,
        targets.len(),
        phase.elapsed().as_millis()
    );

    let dsn = state
        .decrypt_dsn(&database.encrypted_dsn)
        .map_err(display)?;
    // Recompute the mode the way the snapshot handoff would when 'auto'
    // cleared it; a successful cycle re-persists it via the replication
    // state below, so this heals the record too.
    let effective = database
        .effective_mode
        .as_deref()
        .filter(|mode| matches!(*mode, "cdc" | "polling"))
        .unwrap_or_else(|| crate::snapshot::effective_mode(database, &report));
    // A stream asks the guard itself, on the connection it reads and again
    // whenever it opens it. Polling has no other word for whose rows these are.
    let mut origin = None;
    let pool = if effective == "polling" {
        match state.admitted_source(database, None).await {
            Ok(source) => origin.insert(source).pool().clone(),
            Err(NoSource::Stands(_)) => {
                return Ok(CycleOutcome {
                    answered_at: Some(std::time::Instant::now()),
                    ..CycleOutcome::default()
                });
            }
            Err(refused) => {
                let failure = crate::controls::CopyFailure::from(refused);
                if crate::source::met_another(&failure.message) {
                    // The address led to others all the time: the next cycle
                    // asks again, and nothing is wrong with any of them.
                    pintail_log::log_debug!(
                        "poll db={} the server that was asked is not reached again",
                        database.id
                    );
                    return Ok(CycleOutcome {
                        answered_at: Some(std::time::Instant::now()),
                        ..CycleOutcome::default()
                    });
                }
                return Err(CycleError::source(
                    failure.message,
                    failure.source_unavailable,
                ));
            }
        }
    } else {
        crate::dsn::source_pool(&dsn).await?
    };
    // Polling keeps its cursor by it; change capture asks once.
    let unsettled = effective == "cdc"
        && !crate::value_audit::asked_after_upgrade(
            &state.metadata().map_err(display)?,
            &database.id,
        )
        .map_err(display)?;
    if unsettled {
        origin = state.admitted_source(database, None).await.ok();
    }
    let defaults = match &origin {
        Some(origin) => crate::dsn::source_defaults(origin).await?,
        None => None,
    };
    // Advice about the copies that were made, by the source they were made
    // from.
    if unsettled && let Some(defaults) = &defaults {
        crate::value_audit::settle_after_upgrade(
            state.data_dir().map_err(display)?,
            &state.metadata().map_err(display)?,
            database,
            defaults,
        )
        .map_err(display)?;
    }
    if unsettled && let Some(origin) = origin {
        crate::source::close(origin).await;
    }
    let result = match effective {
        "cdc" => {
            let includes = decode_names(database.include_tables.as_deref())?;
            let excludes = decode_names(database.exclude_tables.as_deref())?;
            // MySQL executes `ON DELETE/UPDATE CASCADE` and `SET NULL` inside
            // InnoDB without writing row events, so those child rows are
            // invisible to any CDC reader. The probe flags the affected
            // tables; the cascade pass repairs them. Its planning half reads
            // snapshots taken here, at the stream position the cycle starts
            // from, and runs beside the stream.
            start_cascade_plan(&metadata_path, database, &report, &targets);
            let held_before = state
                .metadata()
                .map_err(display)?
                .cascade_holds(&database.id)
                .map_err(display)?;
            let streamed = run_cdc(
                &pool,
                &metadata_path,
                &database.id,
                &report,
                targets,
                CdcOptions {
                    blocking: false,
                    max_duration: Some(cycle_budget()),
                    stop: Some(signal.stop()),
                    // The cycle stays on the stream for one cadence, so a
                    // change is applied when it arrives, not when the next
                    // cycle would have connected to read it.
                    follow: Some(supervisor_interval()),
                    new_table_root: Some(root.clone()),
                    new_table_includes: includes,
                    new_table_excludes: excludes,
                    ..CdcOptions::default()
                },
            )
            .await;
            settle_plan(
                &database.id,
                &report,
                streamed
                    .as_ref()
                    .ok()
                    .map(|outcome| (outcome.recopied, outcome.names_changed)),
            );
            let waits_for_source = streamed
                .as_ref()
                .is_ok_and(|outcome| outcome.stream.waits_for_source);
            let result = match streamed {
                Ok(mut outcome) => {
                    if outcome.recopied {
                        crate::stream_charsets::forget(&database.id);
                    }
                    // A copy that failed makes the next one of that table
                    // wait, and not one of the table that has its name now.
                    for name in &outcome.names_given {
                        crate::snapshot::table_copy_landed(&database.id, name);
                    }
                    let metadata = MetaStore::open(&metadata_path).map_err(display)?;
                    end_holds(&metadata, &held_before, outcome.stream.watermark)?;
                    drop(metadata);
                    // Leave little for the next cycle's open to replay. A
                    // waiting operator is not made to wait for it: the cycle
                    // after theirs settles the same rows.
                    if !signal.stop().requested() {
                        let settling = std::time::Instant::now();
                        match pintail_cdc::settle_memtables(
                            &mut outcome.targets,
                            SETTLED_MEMTABLE_BYTES,
                        ) {
                            Ok(0) => {}
                            Ok(flushed) => pintail_log::log_debug!(
                                "supervisor cycle db={} flushed {flushed} tables in {}ms",
                                database.id,
                                settling.elapsed().as_millis()
                            ),
                            // The rows are durable in the log either way.
                            Err(error) => pintail_log::log_error!(
                                database = &database.id;
                                "supervisor cycle db={} could not flush after the cycle: {error}",
                                database.id
                            ),
                        }
                    }
                    Ok(CycleOutcome {
                        rows: u64::try_from(outcome.mutations).unwrap_or(u64::MAX),
                        transactions: Some(u64::try_from(outcome.commits).unwrap_or(u64::MAX)),
                        answered_at: outcome.stream.answered_at,
                        watermark: outcome.stream.watermark,
                        reached_at: outcome.stream.reached_at,
                        lag: outcome.stream.lag,
                        ..CycleOutcome::default()
                    })
                }
                // One table's storage refused its rows, or its first copy
                // failed: quarantine that table and let the rest stream.
                // Failing the cycle instead wrote the one error onto every
                // table and replayed the same failure every cycle.
                Err(error) => match error.failing_table().map(str::to_owned) {
                    Some(table) => {
                        let reason = error.to_string();
                        MetaStore::open(&metadata_path)
                            .and_then(|metadata| {
                                metadata.mark_table_needs_resync(&database.id, &table, &reason)
                            })
                            .map_err(display)?;
                        pintail_log::report!(
                            pintail_log::ERROR,
                            "schema.quarantine",
                            database = &database.id, table = &table;
                            "table quarantined db={} table={table}: {reason}",
                            database.id
                        );
                        // The rows came from the source, so it answered; how
                        // far the rest of the database got is not known.
                        Ok(CycleOutcome {
                            quarantined: Some(format!("table {table} was quarantined: {reason}")),
                            ..CycleOutcome::default()
                        })
                    }
                    None => Err(CycleError::cdc(&error)),
                },
            };

            // A pass planned during an earlier cycle (or this one) whose
            // planning has finished is applied here, between this cycle's
            // last checkpoint and the next cycle's first event.
            // It reads rows from the source, and may only read newer ones.
            if !waits_for_source {
                finish_cascade_pass(state, &metadata_path, database, &report, &root, &records)
                    .await;
            }
            // The next cycle tries again; the stream itself did its work.
            if result
                .as_ref()
                .is_ok_and(|outcome| outcome.watermark == Watermark::Reached)
            {
                if let Err(error) = look_after_retired_tables(state, database).await {
                    pintail_log::log_warn!(
                        "supervisor cycle db={} could not look after its retired tables: {error}",
                        database.id
                    );
                }
                if let Err(error) = look_at_character_sets(state, database, &report).await {
                    pintail_log::log_warn!(
                        "supervisor cycle db={} could not compare the character sets of its \
                         tables: {error}",
                        database.id
                    );
                }
            }
            result
        }
        "polling" => {
            // Quarantine is per table. In particular, a keyless table under
            // the default policy needs operator repair and must not hold up
            // unrelated tables while it waits for that repair. A paused
            // table is left alone the same way until it is resumed.
            let paused = records
                .iter()
                .filter(|record| record.paused.is_some() && record.orphaned_at.is_none())
                .count();
            let names = report.names();
            let mut targets = targets
                .into_iter()
                .filter(|target| {
                    !records.iter().any(|record| {
                        names.same(&record.name, &target.source().name)
                            && (record.state == "needs_resync" || record.paused.is_some())
                    })
                })
                .collect::<Vec<_>>();
            // Of what is polled only: a table that is paused, set aside or not
            // at the source is not reconciled, so its last time stays old and
            // would make every cycle a reconciliation of all the others. So
            // would one whose comparison every cycle goes on with already.
            let metadata = MetaStore::open(&metadata_path).map_err(display)?;
            let mut polled_records = Vec::new();
            for record in &records {
                if targets
                    .iter()
                    .any(|target| names.same(&target.source().name, &record.name))
                    && !comparison_under_way(&metadata, &database.id, &record.name)
                        .map_err(display)?
                {
                    polled_records.push(record);
                }
            }
            drop(metadata);
            let polled_records = polled_records.into_iter();
            let reconcile = reconciliation_due(database, polled_records);
            if reconcile || look_due(database) {
                // Polling has no DDL stream. A projection that still names
                // only the old columns can keep succeeding forever after an
                // ADD COLUMN, silently hiding the drift from row checksums.
                // Probe at reconciliation cadence and hand changed shapes to
                // the same repair policy used for other quarantined tables.
                // Shapes only: counting every table exactly on this cadence
                // would scan the source's indexes end to end each time.
                let begun =
                    pintail_cdc::ProbeStart::now(&state.metadata().map_err(display)?, &database.id)
                        .map_err(display)?;
                let refreshed = pintail_probe::probe_with(
                    &pool,
                    &database.name,
                    pintail_probe::RowCounts::Estimated,
                )
                .await
                .map_err(|error| CycleError::source(display(&error), error.source_unavailable()))?;
                looked(database);
                let probe = begun.found(refreshed);
                let refreshed = &probe.report;
                let changed = targets
                    .iter()
                    .filter(|target| {
                        let previous = target.source();
                        refreshed
                            .tables
                            .iter()
                            .find(|source| names.same(&source.name, &previous.name))
                            .is_some_and(|source| {
                                !pintail_probe::stabilize_source_table(previous, source.clone())
                                    .is_ok_and(|source| source.columns == previous.columns)
                            })
                    })
                    .map(|target| target.source().name.clone())
                    .collect::<Vec<_>>();
                if !changed.is_empty() {
                    let metadata = state.metadata().map_err(display)?;
                    let reason = "polling source schema changed; resnapshot required";
                    for name in &changed {
                        metadata
                            .mark_table_needs_resync(&database.id, name, reason)
                            .map_err(display)?;
                    }
                    state.publish(ApiEvent::database(
                        "replication.schema-drift",
                        &database.id,
                        format!("{reason}: {}", changed.join(", ")),
                    ));
                    targets.retain(|target| !changed.contains(&target.source().name));
                }
                // No log says more of a table than this probe: at once.
                let metadata = state.metadata().map_err(display)?;
                let found = RetiredTables::found_by(&metadata, &database.id, &probe);
                let mut found = found.map_err(display)?.here_again;
                only_included(database, &mut found)?;
                take_tables_back(state, &metadata, &database.id, &found)?;
            }
            // A tracked table can vanish from the source between probes (DROP
            // or RENAME that CDC has no handler for). Polling validates every
            // target against the probe report, so one ghost record would fail
            // the whole cycle forever; skip those tables instead and say so.
            let (present, absent): (Vec<_>, Vec<_>) = targets.into_iter().partition(|target| {
                report
                    .tables
                    .iter()
                    .any(|table| names.same(&table.name, &target.source().name))
            });
            if !absent.is_empty() {
                let names = absent
                    .iter()
                    .map(|target| target.source().name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                state.publish(ApiEvent::database(
                    "replication.skip",
                    &database.id,
                    format!("polling skipped tables absent from the source: {names}"),
                ));
            }
            let poll_targets = present
                .into_iter()
                .map(|target| {
                    let source = target.source().clone();
                    PollTarget::new(source, target.into_store())
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(display)?;
            let (poll_targets, beyond) = set_aside_beyond_poll_versions(
                state,
                &state.metadata().map_err(display)?,
                &database.id,
                poll_targets,
            )?;
            let unread = paused + absent.len() + beyond;
            // Every table paused, quarantined or absent: there is nothing
            // to poll, and the poller refuses an empty target list as a
            // configuration error, which this is not. The source is still
            // asked to answer: a cycle that returns has reached it.
            if poll_targets.is_empty() {
                let unavailable = |error: mysql_async::Error| {
                    CycleError::source(display(&error), pintail_probe::source_unavailable(&error))
                };
                drop(pintail_probe::connect(&pool).await.map_err(unavailable)?);
                pool.disconnect().await.map_err(unavailable)?;
                return Ok(polled(&[], unread));
            }
            let cursor_overrides = records
                .iter()
                .filter(|table| table.orphaned_at.is_none())
                .filter_map(|table| {
                    table
                        .cursor_column
                        .as_ref()
                        .map(|cursor| (in_any_case(&table.name), cursor.clone()))
                })
                .collect();
            let soft_delete_columns = records
                .iter()
                .filter(|table| table.orphaned_at.is_none())
                .filter_map(|table| {
                    table
                        .soft_delete_column
                        .as_ref()
                        .map(|column| (in_any_case(&table.name), column.clone()))
                })
                .collect();
            run_poll_cycle(
                &pool,
                &metadata_path,
                &database.id,
                &report,
                poll_targets,
                PollOptions {
                    reconcile,
                    cursor_overrides,
                    soft_delete_columns,
                    source_defaults_agree: defaults
                        .as_ref()
                        .is_some_and(crate::dsn::SourceDefaults::agree),
                    ..PollOptions::default()
                },
            )
            .await
            .map(|result| {
                for name in &result.gone {
                    // It is retired; a listing that outlives it is put right
                    // by the next probe.
                    if let Ok(metadata) = state.metadata() {
                        let _ = pintail_cdc::forget_missed_table(&metadata, &database.id, name);
                    }
                }
                if !result.gone.is_empty() {
                    let names = result.gone.join(", ");
                    pintail_log::log_info!(
                        "poll db={} retired what the source no longer has: {names}",
                        database.id
                    );
                    state.publish(ApiEvent::database(
                        "replication.skip",
                        &database.id,
                        format!("the source no longer has {names}; the rows are kept as they were"),
                    ));
                }
                polled(&result.tables, unread)
            })
            .map_err(|error| CycleError::source(display(&error), error.source_unavailable()))
        }
        _ => Err(CycleError::from(
            "database has no active replication mode".to_owned(),
        )),
    };
    let closed = tokio::time::timeout(crate::source::CLOSES_WITHIN, pool.disconnect()).await;
    let disconnect = closed.unwrap_or(Ok(())).map_err(|error| {
        CycleError::source(display(&error), pintail_probe::source_unavailable(&error))
    });
    match (result, disconnect) {
        (Ok(mut outcome), Ok(())) => {
            let checkpoint = state
                .metadata()
                .map_err(display)?
                .checkpoint_updated_at(&database.id)
                .map_err(display)?;
            outcome.checkpoint_advanced = checkpoint != checkpoint_before;
            Ok(outcome)
        }
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

/// Leaves out of a polling cycle, and marks for a new copy, every table
/// whose rows a cycle cannot write above; answers the others and how many
/// were left out. That is a table a change stream wrote from a binlog
/// numbered high enough, once its database is switched to polling: its
/// cycle would fail every time, and with it the tables after it.
fn set_aside_beyond_poll_versions(
    state: &ApiState,
    metadata: &MetaStore,
    database_id: &str,
    targets: Vec<PollTarget>,
) -> Result<(Vec<PollTarget>, usize), String> {
    let (beyond, targets): (Vec<_>, Vec<_>) = targets
        .into_iter()
        .partition(PollTarget::is_beyond_poll_versions);
    let reason = "the rows replicated from the binlog are at versions above those polling can \
                  write; resnapshot required";
    for target in &beyond {
        let name = &target.source().name;
        metadata
            .mark_table_needs_resync(database_id, name, reason)
            .map_err(display)?;
        state.publish(ApiEvent::database(
            "replication.poll-version",
            database_id,
            format!("{name}: {reason}"),
        ));
    }
    Ok((targets, beyond.len()))
}

/// What a polling cycle over `tables` proved. One table's failure fails the
/// cycle, so each was read; which of them are known to be current it says
/// itself ([`TablePollOutcome::verified`]). None of the `unread` tables is,
/// which the cycle left out.
fn polled(tables: &[TablePollOutcome], unread: usize) -> CycleOutcome {
    let unverified_tables = unread + tables.iter().filter(|table| !table.verified).count();
    CycleOutcome {
        rows: tables
            .iter()
            .map(|table| table.ingested.saturating_add(table.tombstones))
            .fold(0_u64, |total, rows| {
                total.saturating_add(u64::try_from(rows).unwrap_or(u64::MAX))
            }),
        watermark: if unverified_tables == 0 {
            Watermark::Reached
        } else {
            Watermark::Unknown
        },
        unverified_tables,
        ..CycleOutcome::default()
    }
}

fn open_targets(
    metadata_path: &std::path::Path,
    database_id: &str,
    root: &std::path::Path,
    report: &ProbeReport,
    records: &[TableRecord],
) -> Result<Vec<CdcTarget>, String> {
    // A dropped table is retained for reading, not streamed: opening it would
    // apply a re-created table's rows to the old generation's store, and
    // hold the directory the new table has to be copied into.
    let names = report.names();
    let tracked = records
        .iter()
        .filter(|table| table.orphaned_at.is_none())
        .map(|table| names.key(&table.name))
        .collect::<BTreeSet<_>>();
    // Two source tables whose names differ only in case cannot be told apart
    // by change capture, which matches names regardless of case. Streaming
    // either would stop the stream for every table, so neither is streamed.
    let mut spellings = std::collections::BTreeMap::<String, usize>::new();
    for source in &report.tables {
        *spellings.entry(in_any_case(&source.name)).or_default() += 1;
    }
    // Skipping is not enough on its own. The changes a tracked table misses
    // while it is ambiguous are gone - nothing queues them - so when the
    // other spelling is dropped it would rejoin the stream, and the query
    // catalog, holding rows from before the ambiguity and answering as if
    // they were current. Quarantining it makes rejoining go through a
    // recopy, which is the only thing that can close that gap.
    let ambiguous = records
        .iter()
        .filter(|table| {
            table.orphaned_at.is_none()
                && table.state != "needs_resync"
                && spellings
                    .get(&in_any_case(&table.name))
                    .is_some_and(|count| *count > 1)
        })
        .map(|table| table.name.clone())
        .collect::<Vec<_>>();
    if !ambiguous.is_empty() {
        let metadata = MetaStore::open(metadata_path).map_err(display)?;
        for name in &ambiguous {
            metadata
                .mark_table_needs_resync(
                    database_id,
                    name,
                    "the source holds another table whose name differs only in case; change \
                     capture cannot tell them apart",
                )
                .map_err(display)?;
        }
        pintail_log::report!(
            pintail_log::ERROR,
            "schema.quarantine",
            database = database_id;
            "table quarantined db={database_id} tables={}: another source table's name differs \
             only in case",
            ambiguous.join(", ")
        );
    }
    let mut targets = Vec::new();
    for source in report.tables.iter().filter(|source| {
        let name = in_any_case(&source.name);
        tracked.contains(&names.key(&source.name)) && spellings[&name] == 1
    }) {
        let directory = table_directory(root, &source.name);
        match CdcTarget::open_tracked(
            metadata_path,
            database_id,
            source.clone(),
            directory,
            StoreOptions::default(),
        ) {
            Ok(target) => targets.push(target),
            // One store written for a shape the control plane no longer
            // describes used to fail the whole cycle, and the failure was
            // then stamped on every table of the database - one stale table
            // stopped all of them, every cycle, with nothing to repair it.
            // The refusal belongs to that table alone: quarantine it so the
            // automatic resync recopies it, and stream the rest.
            Err(error) if store_layout_refused(&error) => {
                let reason = format!("its stored files no longer match its schema: {error}");
                let metadata = MetaStore::open(metadata_path).map_err(display)?;
                // Its files are the same until it is copied, and every cycle
                // up to then finds them so. It was set aside and reported
                // before, for this or for what led to it.
                let waits = metadata
                    .tables(database_id)
                    .map_err(display)?
                    .iter()
                    .any(|row| names.same(&row.name, &source.name) && row.state == "needs_resync");
                if waits {
                    pintail_log::log_debug!(
                        "table db={database_id} table={} still waits for its copy: {reason}",
                        source.name
                    );
                    continue;
                }
                metadata
                    .mark_table_needs_resync(database_id, &source.name, &reason)
                    .map_err(display)?;
                pintail_log::report!(
                    pintail_log::ERROR,
                    "schema.quarantine",
                    database = database_id, table = &source.name;
                    "table quarantined db={database_id} table={}: {reason}",
                    source.name
                );
            }
            Err(error) => return Err(display(error)),
        }
    }
    Ok(targets)
}

/// Whether a tracked store refused to open because its files were written
/// for another shape of the table, which a recopy repairs, rather than
/// because the store or the control plane itself failed.
fn store_layout_refused(error: &pintail_cdc::CdcError) -> bool {
    use pintail_store::StoreError;
    match error {
        pintail_cdc::CdcError::Store(
            StoreError::SchemaMismatch { .. }
            | StoreError::SchemaFingerprintMismatch { .. }
            | StoreError::IncompatibleSchema(_),
        ) => true,
        pintail_cdc::CdcError::InvalidConfiguration(message) => {
            message.contains("differs from durable schema history")
        }
        _ => false,
    }
}

/// The cascade passes this process runs: one in flight per database at
/// most, and what the last pass of each table cost.
#[derive(Default)]
struct CascadeSchedule {
    in_flight: HashMap<String, CascadeInFlight>,
    /// Work time of each table's last pass, by (database, lower-case table).
    last_ms: HashMap<(String, String), u64>,
    /// Tables swept since the process started, by (database, lower-case
    /// table): the first pass of each also looks for children whose parent
    /// the replica no longer holds, which covers parent changes from before
    /// the queue of parent keys existed or while it was not being written.
    swept: HashSet<(String, String)>,
}

/// A pass whose planning half is running off the replication cycle.
struct CascadeInFlight {
    handle: tokio::task::JoinHandle<CascadePlan>,
    sweep: BTreeSet<String>,
    started: std::time::Instant,
}

static CASCADE: LazyLock<Mutex<CascadeSchedule>> = LazyLock::new(Mutex::default);

fn cascade_schedule() -> std::sync::MutexGuard<'static, CascadeSchedule> {
    CASCADE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Drops the cascade pass still being planned for a database, whose tables are
/// being copied anew. What it would have consumed stays queued, or was cleared.
pub(crate) fn drop_cascade_plan(database_id: &str) {
    cascade_schedule().in_flight.remove(database_id);
}

/// Drops a planned cascade pass that the stream has overtaken. `streamed` says
/// whether every table was copied anew and whether a name changed hands, or
/// nothing where the stream failed.
fn settle_plan(database_id: &str, report: &ProbeReport, streamed: Option<(bool, bool)>) {
    match streamed {
        // Planned over what the copies replaced. They came with everything a
        // first pass would look for.
        Some((true, _)) => {
            drop_cascade_plan(database_id);
            let mut schedule = cascade_schedule();
            for table in &report.tables {
                let key = (database_id.to_owned(), in_any_case(&table.name));
                schedule.swept.insert(key);
            }
        }
        Some((false, false)) => {}
        // Planned by names that are other tables' now, or nobody's; or, where
        // the stream failed, before a recovery that did not finish. What it
        // would have repaired stays queued, under the names the tables have.
        Some((false, true)) | None => drop_cascade_plan(database_id),
    }
}

/// Forgets what cycles have learnt of a database that was deleted, or that
/// is to be replicated another way from now on. A cascade pass still being
/// planned is not applied.
pub(crate) fn forget_replication(database_id: &str) {
    crate::snapshot::forget_failed_copies(database_id);
    crate::stream_charsets::forget(database_id);
    pintail_probe::forget_patience(database_id);
    OUTAGES.forget(database_id);
    crate::controls::forget_copy_outages(database_id);
    drop_cascade_plan(database_id);
    let mut schedule = cascade_schedule();
    schedule
        .last_ms
        .retain(|(database, _), _| database != database_id);
    schedule
        .swept
        .retain(|(database, _)| database != database_id);
}

/// The shortest a flagged table's repair interval adapts down to.
const CASCADE_MIN_INTERVAL_S: u64 = 30;

/// How often a flagged table is repaired: four times its last pass, so a
/// pass never takes more than a quarter of the time, and at least every
/// thirty seconds - capped by the database's own reconcile interval, which
/// stays the operator's upper bound. A table whose pass must compare it in
/// full (its cascading key references something other than a replicated
/// parent's primary key) keeps the database's interval: that pass reads the
/// whole table from the source and runs inside the cycle.
fn cascade_interval_seconds(
    database: &DatabaseRecord,
    report: &ProbeReport,
    table: &str,
    last_ms: Option<u64>,
) -> u64 {
    let operator = database.reconcile_interval_seconds;
    if !cascade_targeted(report, table) {
        return operator;
    }
    let adaptive = last_ms
        .map_or(0, |ms| ms.saturating_mul(4).div_ceil(1000))
        .max(CASCADE_MIN_INTERVAL_S);
    adaptive.min(operator)
}

/// Whether `table`'s cascading keys all reference a replicated, keyed
/// parent's primary key, so its pass is a targeted repair rather than a
/// full compare.
fn cascade_targeted(report: &ProbeReport, table: &str) -> bool {
    let names = report.names();
    let Some(child) = report
        .tables
        .iter()
        .find(|source| names.same(&source.name, table))
    else {
        return false;
    };
    let invisible =
        |rule: &str| rule.eq_ignore_ascii_case("CASCADE") || rule.eq_ignore_ascii_case("SET NULL");
    child
        .foreign_keys
        .iter()
        .filter(|key| invisible(&key.delete_rule) || invisible(&key.update_rule))
        .all(|key| {
            report
                .tables
                .iter()
                .find(|parent| names.same(&parent.name, &key.referenced_table))
                .is_some_and(|parent| {
                    parent.key.mode != pintail_types::KeyMode::AppendRowId
                        && parent.key.columns.len() == key.referenced_columns.len()
                        && parent.key.columns.iter().all(|column| {
                            key.referenced_columns
                                .iter()
                                .any(|referenced| referenced.eq_ignore_ascii_case(column))
                        })
                })
        })
}

/// Ends the holds a cycle found when it began, if it has read to the end of
/// the source's log: that is past every copy made before it, whatever their
/// places are called there. Not past one it made itself, whose hold is not
/// among them: the end may have been asked for before that.
fn end_holds(
    metadata: &MetaStore,
    held_before: &[pintail_meta::CascadeHold],
    watermark: Watermark,
) -> Result<(), String> {
    if watermark == Watermark::Reached {
        for hold in held_before {
            metadata.release_cascade_hold(hold).map_err(display)?;
        }
    }
    Ok(())
}

/// The children no pass may touch yet, in lower case: a parent of theirs was
/// copied ahead of the stream. Holds the stream has passed end here.
fn held_children(metadata: &MetaStore, database_id: &str) -> Result<BTreeSet<String>, String> {
    let checkpoint = metadata.snapshot_checkpoint(database_id).map_err(display)?;
    let mut held = BTreeSet::new();
    for hold in metadata.cascade_holds(database_id).map_err(display)? {
        let at = checkpoint.as_ref();
        if at.is_some_and(|at| pintail_cdc::copy_passed(&hold.place, at)) {
            metadata.release_cascade_hold(&hold).map_err(display)?;
        } else {
            held.insert(in_any_case(&hold.child));
        }
    }
    Ok(held)
}

/// Tables the probe flagged as cascade-affected whose last pass is older
/// than their interval. Returns names, because the caller reopens targets
/// rather than holding stores across the CDC run.
fn cascade_reconciliation_due(
    metadata_path: &Path,
    database: &DatabaseRecord,
    report: &ProbeReport,
    schedule: &CascadeSchedule,
) -> Result<Vec<String>, String> {
    let flagged = report
        .tables
        .iter()
        .filter(|table| table.requires_reconciliation)
        .map(|table| table.name.clone())
        .collect::<Vec<_>>();
    if flagged.is_empty() {
        return Ok(Vec::new());
    }
    let metadata = MetaStore::open(metadata_path).map_err(display)?;
    let held = held_children(&metadata, &database.id)?;
    let records = metadata.tables(&database.id).map_err(display)?;
    let last_ms = &schedule.last_ms;
    let names = report.names();
    Ok(records
        .into_iter()
        .filter(|record| {
            let interval = cascade_interval_seconds(
                database,
                report,
                &record.name,
                last_ms
                    .get(&(database.id.clone(), in_any_case(&record.name)))
                    .copied(),
            );
            record.paused.is_none()
                && record.state != "needs_resync"
                && !held.contains(&in_any_case(&record.name))
                && flagged.iter().any(|name| names.same(name, &record.name))
                && record
                    .last_reconcile_at
                    .as_deref()
                    .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
                    .is_none_or(|last| {
                        Utc::now()
                            .signed_duration_since(last.with_timezone(&Utc))
                            .num_seconds()
                            >= i64::try_from(interval).unwrap_or(i64::MAX)
                    })
        })
        .map(|record| record.name)
        .collect())
}

/// Starts planning a cascade pass over the database's due tables, unless one
/// is already in flight. The queues of parent keys are read and the replica
/// snapshots pinned here, before the cycle's stream runs, so both describe
/// the same stream position; the planning itself - reading the children and
/// merging their references with the parents - runs on a blocking thread
/// while the stream applies events.
fn start_cascade_plan(
    metadata_path: &Path,
    database: &DatabaseRecord,
    report: &ProbeReport,
    targets: &[CdcTarget],
) {
    let mut schedule = cascade_schedule();
    if schedule.in_flight.contains_key(&database.id) {
        return;
    }
    let due = match cascade_reconciliation_due(metadata_path, database, report, &schedule) {
        Ok(due) if !due.is_empty() => due,
        Ok(_) => return,
        Err(error) => {
            pintail_log::log_error!(
                database = &database.id;
                "cascade reconcile db={} could not read its schedule: {error}",
                database.id
            );
            return;
        }
    };
    let queues = match read_cascade_queues(metadata_path, &database.id, &due) {
        Ok(queues) => queues,
        Err(error) => {
            pintail_log::log_error!(
                database = &database.id;
                "cascade reconcile db={} could not read its queues: {error}",
                database.id
            );
            return;
        }
    };
    let sweep = due
        .iter()
        .filter(|name| {
            !schedule
                .swept
                .contains(&(database.id.clone(), in_any_case(name)))
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let names = report.names();
    // The due children and the tables they reference.
    let wanted = |name: &str| {
        due.iter().any(|due| {
            same_in_any_case(due, name)
                || report
                    .tables
                    .iter()
                    .find(|source| names.same(&source.name, due))
                    .is_some_and(|child| {
                        child
                            .foreign_keys
                            .iter()
                            .any(|key| names.same(&key.referenced_table, name))
                    })
        })
    };
    let tables = targets
        .iter()
        .filter(|target| wanted(&target.source().name))
        .map(|target| CascadeTable {
            source: target.source().clone(),
            snapshot: target.store().snapshot(),
        })
        .collect::<Vec<_>>();
    let planned_sweep = sweep.clone();
    let handle = tokio::task::spawn_blocking(move || {
        plan_cascade_pass(&tables, &queues, &due, &planned_sweep)
    });
    schedule.in_flight.insert(
        database.id.clone(),
        CascadeInFlight {
            handle,
            sweep,
            started: std::time::Instant::now(),
        },
    );
}

/// How long a cycle waits for a plan that has not finished when its stream
/// is done: a small plan is applied in the cycle that started it, and a
/// large one in a later cycle, without holding this one up.
const CASCADE_PLAN_WAIT: Duration = Duration::from_millis(200);

/// Applies the database's planned cascade pass if its planning finished.
/// The apply runs on stores opened by this cycle, after the stream's last
/// checkpoint, so the repair is serialized with the tables' own ingest.
#[allow(clippy::too_many_lines)]
async fn finish_cascade_pass(
    state: &ApiState,
    metadata_path: &Path,
    database: &DatabaseRecord,
    report: &ProbeReport,
    root: &Path,
    records: &[TableRecord],
) {
    let Some(mut in_flight) = cascade_schedule().in_flight.remove(&database.id) else {
        return;
    };
    let plan = match tokio::time::timeout(CASCADE_PLAN_WAIT, &mut in_flight.handle).await {
        Err(_) => {
            cascade_schedule()
                .in_flight
                .insert(database.id.clone(), in_flight);
            return;
        }
        Ok(Err(error)) => {
            state.publish(ApiEvent::database(
                "replication.cascade-reconcile.error",
                &database.id,
                format!("cascade planning failed: {error}"),
            ));
            return;
        }
        Ok(Ok(plan)) => plan,
    };
    // The stream has been closed since it was asked.
    let source = match state.admitted_source(database, None).await {
        Ok(source) => source,
        Err(refused) => {
            let failure = crate::controls::CopyFailure::from(refused);
            pintail_log::log_warn!(
                "cascade reconcile db={} is left to a later pass: {failure}",
                database.id
            );
            return;
        }
    };
    let names = plan.tables().join(", ");
    let targets = match open_targets(metadata_path, &database.id, root, report, records) {
        Ok(targets) => targets,
        Err(error) => {
            state.publish(ApiEvent::database(
                "replication.cascade-reconcile.error",
                &database.id,
                format!("could not open cascade targets: {error}"),
            ));
            return;
        }
    };
    // Every target is opened: the due tables are repaired through their
    // parents, so the parents ride along.
    let targets = match targets
        .into_iter()
        .map(|target| {
            let source = target.source().clone();
            PollTarget::new(source, target.into_store())
        })
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(targets) => targets,
        Err(error) => {
            state.publish(ApiEvent::database(
                "replication.cascade-reconcile.error",
                &database.id,
                format!("could not build cascade targets: {error}"),
            ));
            return;
        }
    };
    let applying = std::time::Instant::now();
    let applied = apply_cascade_plan(
        source.pool(),
        metadata_path,
        &database.id,
        report,
        targets,
        plan,
        10_000,
    )
    .await;
    crate::source::close(source).await;
    match applied {
        Ok(outcome) => {
            let applied_ms = elapsed_ms(applying);
            // What the pass cost and found, per table: the interval is a
            // trade between this and how long a cascade stays visible, and
            // the trade cannot be judged without it.
            let mut schedule = cascade_schedule();
            for table in &outcome.tables {
                pintail_log::log_info!(
                    "cascade reconcile db={} table={} rows_compared={} source_verified={} tombstoned={} refreshed={} elapsed_ms={} skipped={} resync={}{}",
                    database.id,
                    table.table,
                    table.rows_compared,
                    table.source_verified,
                    table.tombstones,
                    table.ingested,
                    table.elapsed_ms,
                    table.skipped,
                    table.resync,
                    table
                        .error
                        .as_deref()
                        .map_or_else(String::new, |error| format!(" error={error}"))
                );
                if table.error.is_none() {
                    let key = (database.id.clone(), in_any_case(&table.table));
                    schedule.last_ms.insert(key.clone(), table.elapsed_ms);
                    if in_flight
                        .sweep
                        .iter()
                        .any(|swept| same_in_any_case(swept, &table.table))
                    {
                        schedule.swept.insert(key);
                    }
                }
            }
            drop(schedule);
            let tombstoned: usize = outcome.tables.iter().map(|table| table.tombstones).sum();
            let refreshed: usize = outcome.tables.iter().map(|table| table.ingested).sum();
            let compared: u64 = outcome.tables.iter().map(|table| table.rows_compared).sum();
            let work: u64 = outcome.tables.iter().map(|table| table.elapsed_ms).sum();
            let failed = outcome
                .tables
                .iter()
                .filter(|table| table.error.is_some())
                .count();
            // elapsed_ms is the work the pass did - planning plus applying -
            // and apply_ms the part of it the replication cycle waited for.
            pintail_log::log_info!(
                "cascade reconcile db={} tables={} rows_compared={compared} tombstoned={tombstoned} refreshed={refreshed} elapsed_ms={work} apply_ms={applied_ms} wall_ms={} failed={failed}",
                database.id,
                outcome.tables.len(),
                elapsed_ms(in_flight.started)
            );
            state.publish(ApiEvent::database(
                "replication.cascade-reconcile",
                &database.id,
                format!(
                    "reconciled cascade-affected tables ({names}); {tombstoned} rows tombstoned, {refreshed} refreshed, {compared} compared in {work}ms"
                ),
            ));
            for table in outcome.tables.iter().filter(|table| table.error.is_some()) {
                state.publish(ApiEvent::database(
                    "replication.cascade-reconcile.error",
                    &database.id,
                    format!(
                        "cascade reconciliation failed for {}: {}",
                        table.table,
                        table.error.as_deref().unwrap_or_default()
                    ),
                ));
            }
        }
        // A failed repair must not fail the CDC cycle: streaming is still
        // correct for everything cascades do not touch.
        Err(error) => state.publish(ApiEvent::database(
            "replication.cascade-reconcile.error",
            &database.id,
            format!("cascade reconciliation failed for {names}: {error}"),
        )),
    }
}

/// Leaves of `tables` what the configuration of `database` includes.
fn only_included(database: &DatabaseRecord, tables: &mut Vec<String>) -> Result<(), String> {
    let includes = decode_names(database.include_tables.as_deref())?;
    let excludes = decode_names(database.exclude_tables.as_deref())?;
    tables.retain(|table| {
        let name = in_any_case(table);
        (includes.is_empty() || includes.contains(&name)) && !excludes.contains(&name)
    });
    Ok(())
}

/// The retired tables of `database` the configuration includes, as the probe
/// stored in this record of it says.
pub(crate) fn retired_tables(
    metadata: &MetaStore,
    database: &DatabaseRecord,
) -> Result<RetiredTables, String> {
    let mut tables = RetiredTables::of(metadata, &database.id, database.probe_json.as_deref())
        .map_err(display)?;
    only_included(database, &mut tables.here_again)?;
    only_included(database, &mut tables.away)?;
    Ok(tables)
}

/// Follows the retired tables again that a probe `found` at the source since.
/// The copy they are owed starts after this cycle. Returns them.
fn take_tables_back(
    state: &ApiState,
    metadata: &MetaStore,
    database_id: &str,
    found: &[String],
) -> Result<Vec<String>, String> {
    let mut back = Vec::new();
    for table in found {
        if metadata
            .take_table_back(database_id, table)
            .map_err(display)?
        {
            back.push(table.clone());
        }
    }
    if !back.is_empty() {
        state.publish(ApiEvent::database(
            "replication.table-back",
            database_id,
            format!(
                "the source has these again; they are copied anew: {}",
                back.join(", ")
            ),
        ));
        pintail_failpoint::hit("supervisor.after_table_back").map_err(display)?;
    }
    Ok(back)
}

/// Looks after the retired tables of a database once its stream has read to
/// the end of the source's log. One that the probe stored before that found
/// at the source is followed again: whatever the log says of it has been
/// read by now. For the others the source is asked now and then: a release
/// before this one kept nothing of what its probes had found.
async fn look_after_retired_tables(
    state: &ApiState,
    database: &DatabaseRecord,
) -> Result<(), String> {
    let begun = {
        let metadata = state.metadata().map_err(display)?;
        let retired = retired_tables(&metadata, database)?;
        take_tables_back(state, &metadata, &database.id, &retired.here_again)?;
        if retired.away.is_empty() || !look_due(database) {
            return Ok(());
        }
        pintail_cdc::ProbeStart::now(&metadata, &database.id).map_err(display)?
    };
    let source = state
        .admitted_source(database, None)
        .await
        .map_err(crate::controls::CopyFailure::from)?;
    let shapes = pintail_probe::RowCounts::Estimated;
    let report = pintail_probe::probe_with(source.pool(), &database.name, shapes).await;
    crate::source::close(source).await;
    let report = report.map_err(display)?;
    looked(database);
    let probe = begun.found(report);
    let metadata = state.metadata().map_err(display)?;
    pintail_cdc::store_live_probe(&metadata, &database.id, &probe, pintail_cdc::Own::None)
        .map_err(display)
}

/// Finds the tables whose text the stream reads in another character set than
/// the source has them in, once in the life of the process: see
/// [`crate::stream_charsets`].
async fn look_at_character_sets(
    state: &ApiState,
    database: &DatabaseRecord,
    report: &ProbeReport,
) -> Result<(), String> {
    use crate::stream_charsets::{Due, asked, not_answered, reached};
    let data_dir = state.data_dir().map_err(display)?;
    {
        let metadata = state.metadata().map_err(display)?;
        if reached(data_dir, &metadata, database).map_err(display)? == Due::Nothing {
            return Ok(());
        }
    }
    let shown = async {
        let source = state
            .admitted_source(database, None)
            .await
            .map_err(crate::controls::CopyFailure::from)?;
        let flavor = report.server.flavor;
        let shown = pintail_probe::character_sets(source.pool(), &database.name, flavor).await;
        crate::source::close(source).await;
        shown.map_err(display)
    };
    let shown = shown
        .await
        .inspect_err(|_| not_answered(data_dir, &database.id))?;
    let metadata = state.metadata().map_err(display)?;
    asked(data_dir, &metadata, &database.id, report.names(), shown).map_err(display)
}

fn reconciliation_due<'a>(
    database: &DatabaseRecord,
    mut polled: impl Iterator<Item = &'a TableRecord>,
) -> bool {
    polled.any(|table| {
        table
            .last_reconcile_at
            .as_deref()
            .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
            .is_none_or(|last| {
                Utc::now()
                    .signed_duration_since(last.with_timezone(&Utc))
                    .num_seconds()
                    >= i64::try_from(database.reconcile_interval_seconds).unwrap_or(i64::MAX)
            })
    })
}

/// When a polled database's tables were last compared with the source's own
/// list and shapes. A clock of its own: a table that changes between two polls
/// is reconciled by the poll, so that among busy tables no reconciliation is
/// ever due, and an added column or a table made again would not be seen.
static LAST_LOOKS: LazyLock<Mutex<HashMap<String, std::time::Instant>>> =
    LazyLock::new(Mutex::default);

fn looked(database: &DatabaseRecord) {
    LAST_LOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(database.id.clone(), std::time::Instant::now());
}

/// Whether to look now, once in a reconciliation interval.
fn look_due(database: &DatabaseRecord) -> bool {
    let interval = std::time::Duration::from_secs(database.reconcile_interval_seconds);
    LAST_LOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&database.id)
        .is_none_or(|last| last.elapsed() >= interval)
}

fn decode_names(encoded: Option<&str>) -> Result<BTreeSet<String>, String> {
    encoded.map_or_else(
        || Ok(BTreeSet::new()),
        |encoded| {
            serde_json::from_str::<Vec<String>>(encoded)
                .map(|names| names.into_iter().map(|name| in_any_case(&name)).collect())
                .map_err(display)
        },
    )
}

fn elapsed_ms(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn display(error: impl std::fmt::Display) -> String {
    // Alternate form: an `anyhow` chain prints every cause, so "failed to
    // create private metadata database" arrives with the OS error behind it.
    crate::source::in_words(format!("{error:#}"))
}

/// Owes a copy to the tables an earlier release copied again and left marked
/// as retired: they read as live, and the stream passed them over. The next
/// cycle's automatic repair copies them.
fn follow_live_tables_marked_retired(state: &ApiState, metadata: &MetaStore) {
    let reason = "it was copied again after it had been retired, and its changes since were not \
                  applied";
    match metadata.follow_live_tables_marked_retired(reason) {
        Ok(missed) => {
            for (database_id, table) in missed {
                pintail_log::report!(
                    pintail_log::ERROR,
                    "schema.quarantine",
                    database = &database_id, table = &table;
                    "table quarantined db={database_id} table={table}: {reason}"
                );
            }
        }
        Err(error) => state.publish(ApiEvent::database(
            "supervisor.error",
            "control-plane",
            format!("sweep of retired tables failed: {error}"),
        )),
    }
}

/// Hands every fully copied table a restart left mid-walk back to its live
/// state, per database that has already handed off to replication.
///
/// The states a job writes - snapshotting, pending, error - describe the
/// walk, not the copy; the copy marker does. Restoring from it means a
/// restart in the middle of a whole-database walk, or after a job failed on
/// one table, costs nothing but the tables that were genuinely incomplete.
fn restore_tables_after_restart(state: &ApiState, metadata: &MetaStore) {
    let databases = match metadata.databases() {
        Ok(databases) => databases,
        Err(error) => {
            state.publish(ApiEvent::database(
                "supervisor.error",
                "control-plane",
                format!("restart table restore could not list databases: {error:#}"),
            ));
            return;
        }
    };
    for database in databases {
        // A checkpoint is not a handoff: a first copy cut short holds one
        // while still 'probed', and its resumed snapshot flips the tables.
        let Ok(true) = crate::snapshot::has_handed_off(metadata, &database) else {
            continue;
        };
        let Some(mode) = database
            .effective_mode
            .as_deref()
            .filter(|mode| matches!(*mode, "cdc" | "polling"))
        else {
            continue;
        };
        let table_state = if mode == "polling" {
            "polling"
        } else {
            "streaming"
        };
        let restored = match metadata.restore_complete_tables(&database.id, table_state) {
            Ok(restored) => restored,
            Err(error) => {
                state.publish(ApiEvent::database(
                    "supervisor.error",
                    &database.id,
                    format!("restart table restore failed: {error:#}"),
                ));
                continue;
            }
        };
        // A table a failed job marked error without a complete copy is the
        // automatic resync's to repair, and it only looks at needs_resync.
        let flagged = metadata
            .flag_incomplete_errors_for_resync(&database.id)
            .unwrap_or_default();
        if restored.is_empty() && flagged.is_empty() {
            continue;
        }
        let cleared = metadata
            .clear_database_error(&database.id, mode, &Utc::now().to_rfc3339())
            .unwrap_or(false);
        state.publish(ApiEvent::database(
            "restart.restored",
            &database.id,
            format!(
                "{} fully copied table(s) a restart left mid-walk are live again: {}{}{}",
                restored.len(),
                crate::snapshot::summarize_names(restored.iter().map(String::as_str)),
                if flagged.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; {} incomplete table(s) flagged for resync: {}",
                        flagged.len(),
                        crate::snapshot::summarize_names(flagged.iter().map(String::as_str))
                    )
                },
                if cleared {
                    "; the database is out of its error state"
                } else {
                    ""
                }
            ),
        ));
    }
}

#[cfg(test)]
pub(crate) use tests::baskets;

#[cfg(test)]
mod tests {
    use super::{
        CycleOutcome, Duration, IncompleteTables, OUTAGES, ProbeReport, Watermark, eligible,
        leave_first_snapshots_unfinished, open_targets, report_reached_source,
        restore_tables_after_restart, set_aside_beyond_poll_versions, superseded, tell_of_the_wait,
    };
    use crate::test_support::Node;
    use pintail_meta::{DatabaseRecord, MetaStore};
    use pintail_poll::PollTarget;

    const NOW: &str = "2026-07-30T00:00:00Z";

    /// A source of two tables, the second of which references the first.
    pub(crate) fn baskets(delete_rule: &str) -> ProbeReport {
        let table = |name: &str, foreign_keys: serde_json::Value| {
            serde_json::json!({
                "name": name,
                "engine": "InnoDB",
                "estimated_rows": 0,
                "columns": [],
                "key": {"mode": "primary", "index_name": "PRIMARY", "columns": ["id"]},
                "unique_keys": [],
                "requires_reconciliation": name == "basket_lines" && delete_rule == "CASCADE",
                "foreign_keys": foreign_keys,
                "warnings": [],
            })
        };
        let reference = serde_json::json!([{
            "name": "line_basket",
            "columns": ["basket_id"],
            "referenced_table": "baskets",
            "referenced_columns": ["id"],
            "unique_constraint_name": "PRIMARY",
            "update_rule": "RESTRICT",
            "delete_rule": delete_rule,
        }]);
        serde_json::from_value(serde_json::json!({
            "database": "shop",
            "server": {"version": "8.4.0", "version_comment": "", "flavor": "mysql"},
            "variables": {},
            "grants": [],
            "capabilities": {
                "log_bin": true,
                "row_binlog": true,
                "full_row_image": true,
                "full_row_metadata": true,
                "replication_grants": true,
                "global_read_lock": true,
                "gtid_available": true,
                "recommended_mode": "cdc",
                "reasons": [],
            },
            "tables": [
                table("baskets", serde_json::json!([])),
                table("basket_lines", reference),
            ],
            "warnings": [],
        }))
        .expect("probe report")
    }

    /// Gives `id` the source [`baskets`] describes, copied and streaming.
    fn stream_baskets(metadata: &MetaStore, id: &str) {
        let report = serde_json::to_string(&baskets("CASCADE")).expect("report");
        metadata
            .update_database_probe(id, &report, "cdc", NOW)
            .expect("probe");
        for name in ["baskets", "basket_lines"] {
            metadata
                .upsert_snapshot_table(id, name, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("register");
            metadata.complete_snapshot_table(id, name).expect("copy");
        }
        metadata
            .set_database_replication_state(id, "cdc", NOW)
            .expect("streaming");
    }

    /// A pass planned before the stream gave a name to another table would
    /// repair that one, and consume what was queued for it.
    #[tokio::test]
    async fn a_plan_does_not_outlive_the_names_it_was_made_by() {
        let id = "db-planned-by-name";
        for (streamed, kept) in [
            (Some((false, false)), true),
            (Some((false, true)), false),
            (Some((true, false)), false),
            (None, false),
        ] {
            super::cascade_schedule().in_flight.insert(
                id.to_owned(),
                super::CascadeInFlight {
                    handle: tokio::spawn(std::future::pending()),
                    sweep: std::collections::BTreeSet::new(),
                    started: std::time::Instant::now(),
                },
            );
            super::settle_plan(id, &baskets("CASCADE"), streamed);
            let planned = super::cascade_schedule().in_flight.remove(id);
            assert_eq!(planned.is_some(), kept, "{streamed:?}");
        }
    }

    /// A parent recopied between two cycles leaves its children owed a sweep.
    /// That is outstanding for exactly as long as a pass will come to do it.
    #[allow(clippy::too_many_lines)]
    #[test]
    fn a_recopied_parent_leaves_its_children_owed_while_a_pass_will_come() {
        let directory = tempfile::tempdir().expect("data directory");
        let mut metadata =
            MetaStore::open(&directory.path().join("pintail-meta.db")).expect("metadata");
        metadata
            .upsert_database("db-owed", "shop", b"secret", NOW)
            .expect("database");
        stream_baskets(&metadata, "db-owed");
        let outstanding = |metadata: &MetaStore| {
            let database = metadata.database("db-owed").unwrap().unwrap();
            IncompleteTables::of(metadata, &database)
                .expect("tables")
                .pending_repair_tables
        };
        assert_eq!(outstanding(&metadata), 0);
        // An unrelated table's pause has no say in it.
        metadata.pause_table("db-owed", "baskets").expect("pause");
        let copied = |metadata: &mut MetaStore, report: &ProbeReport, names: &[&str]| {
            let names = names.iter().map(ToString::to_string).collect::<Vec<_>>();
            let captured = pintail_snapshot::SnapshotPosition::FilePosition {
                file: "bin.000002".to_owned(),
                position: 500,
            };
            crate::snapshot::settle_cascades(metadata, "db-owed", report, &names, &captured)
                .expect("settle the cascades");
        };
        copied(&mut metadata, &baskets("CASCADE"), &["Baskets"]);
        assert_eq!(outstanding(&metadata), 1);
        let pending = metadata.cascade_pending("db-owed", "basket_lines").unwrap();
        assert!(pending.sweep && pending.keys.is_empty(), "{pending:?}");

        // A polled table is compared with its source, not repaired by a pass.
        metadata
            .set_database_mode("db-owed", "polling", NOW)
            .expect("poll");
        assert_eq!(outstanding(&metadata), 0);
        metadata
            .set_database_mode("db-owed", "cdc", NOW)
            .expect("stream");
        assert_eq!(outstanding(&metadata), 1);
        // The foreign key no longer cascades.
        let set_probe = |rule: &str| {
            let report = serde_json::to_string(&baskets(rule)).expect("report");
            metadata
                .update_database_probe("db-owed", &report, "cdc", NOW)
                .expect("probe");
        };
        set_probe("RESTRICT");
        assert_eq!(outstanding(&metadata), 0);
        set_probe("CASCADE");
        assert_eq!(outstanding(&metadata), 1);
        // Nothing queued outlives the rows it was about.
        let nothing = pintail_meta::CascadePending::default();
        let empties = |metadata: &mut MetaStore, how: &str, act: &dyn Fn(&mut MetaStore)| {
            copied(metadata, &baskets("CASCADE"), &["baskets"]);
            assert!(outstanding(metadata) == 1, "{how}");
            act(metadata);
            let pending = metadata.cascade_pending("db-owed", "basket_lines").unwrap();
            assert_eq!(pending, nothing, "{how}");
        };
        empties(&mut metadata, "copied itself", &|metadata| {
            copied(metadata, &baskets("CASCADE"), &["basket_lines"]);
        });
        empties(&mut metadata, "copied with its parent", &|metadata| {
            copied(metadata, &baskets("CASCADE"), &["basket_lines", "baskets"]);
        });
        empties(&mut metadata, "dropped and made again", &|metadata| {
            metadata
                .supersede_table_generation("db-owed", "basket_lines", false)
                .expect("supersede");
            metadata
                .complete_snapshot_table("db-owed", "basket_lines")
                .expect("copy");
        });
        empties(&mut metadata, "the whole database copied", &|metadata| {
            metadata
                .begin_resnapshot("db-owed", None, NOW)
                .expect("begin");
            for name in ["baskets", "basket_lines"] {
                metadata
                    .complete_snapshot_table("db-owed", name)
                    .expect("copy");
            }
            metadata
                .set_database_replication_state("db-owed", "cdc", NOW)
                .expect("streaming");
        });
        empties(&mut metadata, "removed", &|metadata| {
            metadata
                .remove_table("db-owed", "basket_lines")
                .expect("remove");
        });
        copied(&mut metadata, &baskets("CASCADE"), &["baskets"]);
        metadata
            .reset_database_replication("db-owed", NOW)
            .expect("reset");
        let pending = metadata.cascade_pending("db-owed", "basket_lines").unwrap();
        assert_eq!(pending, nothing, "reset");

        // Its own key moves with its parent's: a sweep would miss the new row.
        let mut report = baskets("CASCADE");
        report.tables[1].key.columns = vec!["Basket_ID".to_owned(), "n".to_owned()];
        copied(&mut metadata, &report, &["baskets"]);
        let pending = metadata.cascade_pending("db-owed", "basket_lines").unwrap();
        assert!(pending.sweep && !pending.full, "the key is not updated");
        report.tables[1].foreign_keys[0].update_rule = "CASCADE".to_owned();
        copied(&mut metadata, &report, &["baskets"]);
        let pending = metadata.cascade_pending("db-owed", "basket_lines").unwrap();
        assert!(pending.full, "{pending:?}");
    }

    /// Followed again is what was retired and is at the source again, whatever
    /// retired it, and nothing an operator or the configuration took out.
    #[test]
    fn only_a_retired_table_the_source_has_again_is_taken_back() {
        let directory = tempfile::tempdir().expect("data directory");
        let mut metadata =
            MetaStore::open(&directory.path().join("pintail-meta.db")).expect("open");
        metadata
            .upsert_database("db-back", "shop", b"secret", NOW)
            .expect("database");
        let mut report = baskets("CASCADE");
        let table = report.tables[0].clone();
        let names = [
            "back", "dropped", "paused", "left_out", "followed", "removed",
        ];
        report.tables = names
            .iter()
            .map(|name| {
                let mut table = table.clone();
                (*name).clone_into(&mut table.name);
                table
            })
            .collect();
        let polled = pintail_meta::PollStateUpdate {
            cursor_column: Some("updated_at"),
            cursor_json: Some("\"a place in the old rows\""),
            source_token_json: Some("{}"),
            source_count: 2,
            version: 7,
            reconciled: true,
        };
        for name in names.into_iter().filter(|name| *name != "removed") {
            metadata
                .upsert_snapshot_table("db-back", name, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("register");
            metadata
                .complete_snapshot_table("db-back", name)
                .expect("copy");
            metadata
                .commit_poll_state("db-back", name, &polled, NOW)
                .expect("polled");
            let reason = match name {
                "followed" => continue,
                "dropped" => "DROP TABLE dropped",
                _ => pintail_meta::SOURCE_LACKS_TABLE,
            };
            metadata
                .mark_table_orphaned("db-back", name, reason, NOW)
                .expect("retire");
        }
        metadata.pause_table("db-back", "paused").expect("pause");
        let mut database = metadata.database("db-back").unwrap().unwrap();
        database.exclude_tables = Some("[\"Left_Out\"]".to_owned());
        // A probe that is stored, and then what the record of it says.
        let take_back = |settings: &DatabaseRecord| {
            let begun = pintail_cdc::ProbeStart::now(&metadata, "db-back").expect("begun");
            let own = pintail_cdc::Own::None;
            pintail_cdc::store_live_probe(&metadata, "db-back", &begun.found(report.clone()), own)
                .expect("store");
            let mut database = metadata.database("db-back").unwrap().unwrap();
            database.exclude_tables.clone_from(&settings.exclude_tables);
            database.include_tables.clone_from(&settings.include_tables);
            let found = super::retired_tables(&metadata, &database).expect("retired");
            let tables = crate::outage::IncompleteTables::of(&metadata, &database);
            // Not caught up while there is one, and it is said once.
            assert!(tables.expect("tables").missing_tables >= found.here_again.len());
            for name in &found.here_again {
                assert!(metadata.take_table_back("db-back", name).expect("back"));
            }
            found.here_again
        };
        let back = take_back(&database);
        assert_eq!(back, ["back", "dropped"]);
        let owed = metadata.tables_needing_auto_resync_under("db-back", false);
        assert!(owed.expect("owed").into_iter().eq(["back", "dropped"]));
        metadata
            .begin_table_resnapshot("db-back", "back")
            .expect("its copy");
        let state = metadata.poll_state("db-back", "back").expect("state");
        let state = state.expect("polled before");
        assert_eq!((state.cursor_json, state.version), (None, 7));
        let again = take_back(&database);
        assert!(again.is_empty(), "once");
        // The configuration leaves out whatever it does not name.
        database.exclude_tables = None;
        database.include_tables = Some("[\"followed\"]".to_owned());
        let back = take_back(&database);
        assert!(back.is_empty(), "{back:?}");
        database.include_tables = None;
        let back = take_back(&database);
        assert_eq!(back, ["left_out"], "once it is included again");
    }

    /// A pass over the children of a copied parent waits for the stream to
    /// pass the copy, and the children are owed it all that time.
    #[test]
    fn a_pass_waits_for_the_stream_to_pass_the_parents_copy() {
        let directory = tempfile::tempdir().expect("data directory");
        let path = directory.path().join("pintail-meta.db");
        let metadata = MetaStore::open(&path).expect("metadata");
        metadata
            .upsert_database("db-held", "shop", b"secret", NOW)
            .expect("database");
        stream_baskets(&metadata, "db-held");
        let database = metadata.database("db-held").unwrap().unwrap();
        let report = baskets("CASCADE");
        let reads = |pos: u64| {
            metadata
                .upsert_snapshot_checkpoint(
                    "db-held",
                    "filepos",
                    None,
                    Some("bin.000002"),
                    Some(pos),
                    NOW,
                )
                .expect("position");
        };
        let due = || {
            let schedule = super::CascadeSchedule::default();
            super::cascade_reconciliation_due(&path, &database, &report, &schedule).expect("due")
        };
        reads(100);
        assert_eq!(due(), ["basket_lines"]);
        let captured = pintail_snapshot::SnapshotPosition::FilePosition {
            file: "bin.000002".to_owned(),
            position: 500,
        };
        let copied = ["baskets".to_owned()];
        let mut writer = MetaStore::open(&path).expect("metadata");
        crate::snapshot::settle_cascades(&mut writer, "db-held", &report, &copied, &captured)
            .expect("settle");
        for pos in [100, 499] {
            reads(pos);
            assert!(due().is_empty(), "at {pos}");
            let owed = metadata.tables_awaiting_cascade("db-held").unwrap();
            assert!(owed.contains("basket_lines"), "at {pos}");
        }
        reads(500);
        assert_eq!(due(), ["basket_lines"]);
        assert!(metadata.cascade_holds("db-held").unwrap().is_empty());
        let pending = metadata.cascade_pending("db-held", "basket_lines").unwrap();
        assert!(pending.sweep, "and what it was owed is left");

        // At the end of the source's log, those a cycle began with end. One
        // of a copy it made itself is of a place that may be past that end.
        let mut copy = || {
            crate::snapshot::settle_cascades(&mut writer, "db-held", &report, &copied, &captured)
                .expect("settle");
            metadata.cascade_holds("db-held").expect("holds")
        };
        reads(100);
        let before = copy();
        super::end_holds(&metadata, &before, Watermark::Unknown).expect("not there yet");
        assert_eq!(copy().len(), 2);
        super::end_holds(&metadata, &before, Watermark::Reached).expect("the end");
        assert_eq!(metadata.cascade_holds("db-held").expect("holds").len(), 1);
        assert!(due().is_empty(), "the later copy still holds it");
    }

    /// Through the endpoints an operator uses: whatever a cycle proved before
    /// a change is not claimed after it, whichever of the two finishes last.
    #[tokio::test]
    async fn a_change_of_mode_or_connection_outlives_the_cycle_it_interrupted() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        stream_baskets(&node.metadata(), &id);
        let path = format!("/api/databases/{id}");
        let record = || node.metadata().database(&id).unwrap().unwrap();
        let caught_up = || {
            crate::outage::ReplicationStatus::of(&node.metadata(), &record())
                .expect("status")
                .expect("replicated")
                .caught_up
        };
        let finish = |started_on: &DatabaseRecord| {
            let outcome = CycleOutcome {
                watermark: Watermark::Reached,
                ..CycleOutcome::default()
            };
            report_reached_source(&node.state, started_on, std::time::Instant::now(), &outcome);
        };
        let update = |mode: &str, dsn: &str| {
            serde_json::json!({
                "name": "shop", "mode": mode, "dsn": dsn,
                "poll_interval_seconds": 5, "reconcile_interval_seconds": 60,
            })
            .to_string()
        };
        finish(&record());
        assert!(caught_up(), "a cycle proved it");

        let mode = format!("{path}/mode");
        for (method, uri, body) in [
            ("POST", &mode, r#"{"mode":"cdc"}"#.to_owned()),
            (
                "PUT",
                &path,
                update("auto", "mysql://pintail:secret@db/shop"),
            ),
            (
                "PUT",
                &path,
                update("auto", "mysql://pintail:secret@other/shop"),
            ),
            ("POST", &mode, r#"{"mode":"polling"}"#.to_owned()),
        ] {
            let started_on = record();
            finish(&started_on);
            assert!(caught_up(), "before {body}");
            let (status, answer) = node.call(method, uri, Some(&node.admin), Some(&body)).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{answer}");
            assert!(!caught_up(), "forgotten by {body}");
            finish(&started_on);
            assert!(!caught_up(), "the earlier cycle ended after {body}");
        }

        let (last, now) = (record(), std::time::Instant::now());
        OUTAGES.source_unavailable(&id, "cdc.reconnect", "refused", now, Duration::MAX);
        let (status, _) = node.call("DELETE", &path, Some(&node.admin), None).await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT);
        assert!(OUTAGES.take(&id).is_none(), "nothing is kept of it");
        assert!(superseded(&node.state, &last));
    }

    /// The cycle that ends an outage can copy a parent, and leave a child owed
    /// a repair that the probe it began with knew no reason for.
    #[tokio::test]
    async fn an_outage_is_not_over_while_a_repair_its_cycle_brought_is_owed() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        let mut metadata = node.metadata();
        stream_baskets(&metadata, &id);
        let store = |rule: &str| {
            let probe = serde_json::to_string(&baskets(rule)).expect("probe");
            node.metadata()
                .refresh_database_probe_json(&id, &probe, NOW)
                .expect("stored");
        };
        store("RESTRICT");
        let started_on = metadata.database(&id).unwrap().unwrap();
        let now = std::time::Instant::now();
        OUTAGES.source_unavailable(&id, "cdc.reconnect", "refused", now, Duration::MAX);
        store("CASCADE");
        metadata
            .queue_cascade_sweep(&id, "baskets", vec!["basket_lines".to_owned()])
            .expect("owed");
        let outcome = CycleOutcome {
            watermark: Watermark::Reached,
            ..CycleOutcome::default()
        };
        report_reached_source(&node.state, &started_on, now, &outcome);
        assert!(OUTAGES.take(&id).is_some(), "it still catches up");
    }

    /// A first copy that stored its position and finished every table but
    /// never handed off is resumed at restart; one that handed off, or never
    /// captured a position, is left alone.
    #[test]
    fn a_first_snapshot_that_never_handed_off_is_resumed_at_restart() {
        let directory = tempfile::tempdir().expect("data directory");
        let metadata =
            MetaStore::open(&directory.path().join("pintail-meta.db")).expect("metadata");
        let now = "2026-09-14T00:00:00Z";
        for id in ["stranded", "live", "fresh"] {
            metadata
                .upsert_database(id, id, b"secret", now)
                .expect("database");
            metadata
                .update_database_probe(id, "{}", "cdc", now)
                .expect("probe");
        }
        for id in ["stranded", "live"] {
            metadata
                .insert_snapshot_checkpoint_if_absent(
                    id,
                    "filepos",
                    None,
                    Some("mysql-bin.000003"),
                    Some(4),
                    now,
                )
                .expect("checkpoint");
        }
        metadata
            .set_database_replication_state("live", "cdc", now)
            .expect("handoff");
        assert_eq!(
            leave_first_snapshots_unfinished(&metadata),
            vec!["stranded".to_owned()]
        );
        // It has a position, so it goes on as a live database would.
        let database = metadata.database("stranded").unwrap().unwrap();
        assert_eq!(database.state, "error");
        assert!(crate::snapshot::has_handed_off(&metadata, &database).unwrap());
    }

    /// Change capture matches table names regardless of case, so once the
    /// source holds two tables whose names differ only in case, neither can
    /// be streamed. Skipping them is not enough: the changes missed in the
    /// meantime are never queued, so the tracked one has to be quarantined
    /// or it rejoins the stream later carrying stale rows.
    #[test]
    fn a_table_the_stream_cannot_tell_apart_is_quarantined_not_just_skipped() {
        let directory = tempfile::tempdir().expect("data directory");
        let metadata_path = directory.path().join("pintail-meta.db");
        let now = "2026-09-14T00:00:00Z";
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("db-1", "shop", b"secret", now)
            .expect("database");
        for name in ["Orders", "customers"] {
            metadata
                .upsert_snapshot_table("db-1", name, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("register");
            metadata
                .complete_snapshot_table("db-1", name)
                .expect("copy");
        }

        // The source grew a second spelling of one tracked table.
        let source = |name: &str| {
            serde_json::json!({
                "name": name,
                "engine": "InnoDB",
                "estimated_rows": 1,
                "columns": [{
                    "id": 1,
                    "name": "id",
                    "mysql_data_type": "bigint",
                    "mysql_column_type": "bigint",
                    "pintail_type": "int64",
                    "nullable": false,
                    "character_set": null,
                    "collation": null,
                    "generated_stored": false,
                    "generation_expression": "",
                    "extra": "",
                    "auto_increment": false,
                    "default_value": null,
                    "default_generated": false,
                    "ordinal": 0
                }],
                "key": {"mode": "primary", "index_name": "PRIMARY", "columns": ["id"]},
                "unique_keys": [],
                "requires_reconciliation": false,
                "warnings": []
            })
        };
        let report: pintail_probe::ProbeReport = serde_json::from_value(serde_json::json!({
            "database": "shop",
            "server": {
                "version": "8.4.0",
                "version_comment": "MySQL Community Server",
                "flavor": "mysql"
            },
            "variables": {},
            "grants": [],
            "capabilities": {
                "log_bin": true,
                "row_binlog": true,
                "full_row_image": true,
                "full_row_metadata": true,
                "replication_grants": true,
                "global_read_lock": true,
                "gtid_available": true,
                "recommended_mode": "cdc",
                "reasons": []
            },
            "tables": [source("Orders"), source("orders")],
            "warnings": []
        }))
        .expect("probe report");

        let records = metadata.tables("db-1").expect("tables");
        let targets = open_targets(
            &metadata_path,
            "db-1",
            &directory.path().join("tables"),
            &report,
            &records,
        )
        .expect("targets");
        assert!(
            targets
                .iter()
                .all(|target| target.source().name != "Orders"),
            "an ambiguous table is not streamed"
        );
        let states = metadata
            .tables("db-1")
            .expect("tables")
            .into_iter()
            .map(|table| (table.name, table.state))
            .collect::<Vec<_>>();
        assert_eq!(
            states,
            vec![
                ("customers".to_owned(), "pending".to_owned()),
                ("Orders".to_owned(), "needs_resync".to_owned()),
            ],
            "the ambiguous table is quarantined; an unrelated one is untouched"
        );
    }

    /// A store whose files were written for another shape of its table
    /// refuses to open. That refusal is the one table's: it used to fail
    /// the whole cycle, and the failure was then written onto every table
    /// of the database, so one stale store stopped all replication for
    /// good. It must quarantine that table and leave the rest streaming.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn a_store_written_for_another_shape_quarantines_only_its_table() {
        let directory = tempfile::tempdir().expect("data directory");
        let metadata_path = directory.path().join("pintail-meta.db");
        let root = directory.path().join("tables");
        let now = "2026-09-24T00:00:00Z";
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("db-1", "shop", b"secret", now)
            .expect("database");
        for name in ["orders", "customers"] {
            metadata
                .upsert_snapshot_table("db-1", name, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("register");
            metadata
                .complete_snapshot_table("db-1", name)
                .expect("copy");
        }

        let column = |id: u32, name: &str, nullable: bool| {
            serde_json::json!({
                "id": id,
                "name": name,
                "mysql_data_type": "bigint",
                "mysql_column_type": "bigint",
                "pintail_type": "int64",
                "nullable": nullable,
                "character_set": null,
                "collation": null,
                "generated_stored": false,
                "generation_expression": "",
                "extra": "",
                "auto_increment": false,
                "default_value": null,
                "default_generated": false,
                "ordinal": id - 1
            })
        };
        let source = |name: &str, columns: Vec<serde_json::Value>| {
            serde_json::json!({
                "name": name,
                "engine": "InnoDB",
                "estimated_rows": 1,
                "columns": columns,
                "key": {"mode": "primary", "index_name": "PRIMARY", "columns": ["id"]},
                "unique_keys": [],
                "requires_reconciliation": false,
                "warnings": []
            })
        };

        // The orders store on disk holds a column the source no longer has,
        // under the same schema version: no history row bridges the two.
        let stale: pintail_probe::SourceTable = serde_json::from_value(source(
            "orders",
            vec![column(1, "id", false), column(2, "total", true)],
        ))
        .expect("stale shape");
        let mut store = pintail_store::TableStore::open(
            pintail_store::table_directory(&root, "orders"),
            stale.table_schema().expect("stale schema"),
            pintail_store::StoreOptions::default(),
        )
        .expect("stale store");
        store
            .ingest(vec![pintail_types::StoredRow::new(
                pintail_types::PrimaryKey::new(vec![pintail_types::KeyPart::Int64(1)])
                    .expect("key"),
                vec![pintail_types::Value::Int64(1), pintail_types::Value::Null],
                1,
                false,
            )])
            .expect("ingest");
        store.flush().expect("flush");
        drop(store);

        let report: pintail_probe::ProbeReport = serde_json::from_value(serde_json::json!({
            "database": "shop",
            "server": {
                "version": "8.4.0",
                "version_comment": "MySQL Community Server",
                "flavor": "mysql"
            },
            "variables": {},
            "grants": [],
            "capabilities": {
                "log_bin": true,
                "row_binlog": true,
                "full_row_image": true,
                "full_row_metadata": true,
                "replication_grants": true,
                "global_read_lock": true,
                "gtid_available": true,
                "recommended_mode": "cdc",
                "reasons": []
            },
            "tables": [
                source("customers", vec![column(1, "id", false)]),
                source("orders", vec![column(1, "id", false)]),
            ],
            "warnings": []
        }))
        .expect("probe report");

        let records = metadata.tables("db-1").expect("tables");
        let targets = open_targets(&metadata_path, "db-1", &root, &report, &records)
            .expect("one stale store does not fail the cycle");
        let streamed = targets
            .iter()
            .map(|target| target.source().name.clone())
            .collect::<Vec<_>>();
        assert_eq!(streamed, vec!["customers".to_owned()]);
        let states = metadata
            .tables("db-1")
            .expect("tables")
            .into_iter()
            .map(|table| (table.name, table.state))
            .collect::<Vec<_>>();
        assert_eq!(
            states,
            vec![
                ("customers".to_owned(), "pending".to_owned()),
                ("orders".to_owned(), "needs_resync".to_owned()),
            ],
            "only the stale table is quarantined, so the automatic resync recopies it"
        );

        // Every cycle until the copy finds the files the same. Said again, it
        // was an error in the log each time, and took the place of the
        // statement a table had been set aside for.
        drop(targets);
        let why = "ALTER TABLE orders DROP COLUMN total";
        metadata
            .mark_table_needs_resync("db-1", "orders", why)
            .expect("set aside for another reason");
        let targets = open_targets(&metadata_path, "db-1", &root, &report, &records)
            .expect("the next cycle opens the others");
        assert_eq!(targets.len(), 1);
        let row = metadata.tables("db-1").expect("tables").pop().expect("row");
        assert_eq!(
            (row.name.as_str(), row.last_error.as_deref()),
            ("orders", Some(why))
        );
    }

    /// The state a failed whole-database job leaves behind: the database
    /// and every table in error, the copies on disk untouched. Boot must
    /// put the complete tables back, hand the incomplete one to the
    /// automatic resync, leave a quarantined table quarantined, and lift
    /// the database out of error - all from the copy marker.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn boot_restores_complete_tables_and_flags_the_incomplete_one() {
        let directory = tempfile::tempdir().expect("data directory");
        let metadata_path = directory.path().join("pintail-meta.db");
        let state = crate::ApiState::new(
            directory.path(),
            &metadata_path,
            b"test-jwt-secret-with-enough-entropy",
            &"42".repeat(32),
        )
        .expect("api state");
        let now = "2026-09-05T00:00:00Z";
        let mut metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("db-1", "shop", b"secret", now)
            .expect("database");
        metadata
            .update_database_probe("db-1", "{}", "cdc", now)
            .expect("probe");
        for name in ["orders", "payments", "users", "audit"] {
            metadata
                .upsert_snapshot_table("db-1", name, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("register");
        }
        for name in ["orders", "users", "audit"] {
            metadata
                .complete_snapshot_table("db-1", name)
                .expect("complete");
        }
        metadata
            .set_database_replication_state("db-1", "cdc", now)
            .expect("handoff");
        metadata
            .insert_snapshot_checkpoint_if_absent(
                "db-1",
                "filepos",
                None,
                Some("mysql-bin.000007"),
                Some(4),
                now,
            )
            .expect("checkpoint");
        // audit was quarantined by the stream; payments was mid-copy when
        // the job failed and took every other table down with it.
        metadata
            .mark_table_needs_resync("db-1", "audit", "row image wider than the schema")
            .expect("quarantine");
        metadata
            .begin_table_resnapshot("db-1", "payments")
            .expect("resync begins");
        metadata
            .fail_database_job("db-1", "the copy of payments failed", now)
            .expect("job fails");
        let states = |metadata: &MetaStore| {
            metadata
                .tables("db-1")
                .expect("tables")
                .into_iter()
                .map(|table| (table.name, table.state))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            states(&metadata),
            vec![
                ("audit".to_owned(), "needs_resync".to_owned()),
                ("orders".to_owned(), "error".to_owned()),
                ("payments".to_owned(), "error".to_owned()),
                ("users".to_owned(), "error".to_owned()),
            ]
        );
        assert_eq!(
            metadata
                .database("db-1")
                .expect("query")
                .expect("row")
                .state,
            "error"
        );

        restore_tables_after_restart(&state, &metadata);

        assert_eq!(
            states(&metadata),
            vec![
                ("audit".to_owned(), "needs_resync".to_owned()),
                ("orders".to_owned(), "streaming".to_owned()),
                ("payments".to_owned(), "needs_resync".to_owned()),
                ("users".to_owned(), "streaming".to_owned()),
            ]
        );
        assert_eq!(
            metadata
                .database("db-1")
                .expect("query")
                .expect("row")
                .state,
            "streaming"
        );
        assert_eq!(
            metadata
                .tables_without_complete_copy("db-1")
                .expect("incomplete")
                .into_iter()
                .collect::<Vec<_>>(),
            vec!["audit".to_owned(), "payments".to_owned()]
        );
        // Boot is idempotent: a second restart changes nothing.
        restore_tables_after_restart(&state, &metadata);
        assert_eq!(states(&metadata).len(), 4);
        let _ = &mut metadata;
    }

    /// A database that never handed off has no live state to restore to:
    /// its interrupted first snapshot resumes as a snapshot, untouched here -
    /// with no checkpoint yet, and with the one the first copy stores before
    /// it copies a row.
    #[test]
    fn boot_leaves_a_database_that_never_handed_off_alone() {
        let directory = tempfile::tempdir().expect("data directory");
        let metadata_path = directory.path().join("pintail-meta.db");
        let state = crate::ApiState::new(
            directory.path(),
            &metadata_path,
            b"test-jwt-secret-with-enough-entropy",
            &"42".repeat(32),
        )
        .expect("api state");
        let now = "2026-09-05T00:00:00Z";
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("db-1", "shop", b"secret", now)
            .expect("database");
        metadata
            .update_database_probe("db-1", "{}", "cdc", now)
            .expect("probe");
        metadata
            .upsert_snapshot_table("db-1", "orders", Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("register");
        metadata
            .complete_snapshot_table("db-1", "orders")
            .expect("complete");
        restore_tables_after_restart(&state, &metadata);
        assert_eq!(
            metadata.tables("db-1").expect("tables")[0].state,
            "pending",
            "pending is what the snapshot's own handoff will flip"
        );
        metadata
            .insert_snapshot_checkpoint_if_absent(
                "db-1",
                "filepos",
                None,
                Some("mysql-bin.000003"),
                Some(4),
                now,
            )
            .expect("checkpoint");
        restore_tables_after_restart(&state, &metadata);
        assert_eq!(
            metadata.tables("db-1").expect("tables")[0].state,
            "pending",
            "the first copy's checkpoint is not a handoff"
        );
    }

    /// A table counts as known to be current when the cycle says so, and not
    /// for having been compared: rows may have changed behind that.
    #[test]
    fn a_table_is_current_when_its_cycle_verified_it() {
        let polled = |verified, unread| {
            super::polled(
                &[pintail_poll::TablePollOutcome {
                    table: "notes".to_owned(),
                    strategy: pintail_poll::PollStrategy::Cursor,
                    changed: false,
                    ingested: 0,
                    tombstones: 0,
                    source_count: 1,
                    version: 1,
                    reconciled: true,
                    compared_in_full: true,
                    verified,
                    stopped_early: false,
                    in_pieces: false,
                    chunks_scanned: 0,
                    chunks_redumped: 0,
                    unique_repairs: 0,
                }],
                unread,
            )
            .unverified_tables
        };
        assert_eq!(
            (polled(false, 0), polled(true, 0), polled(true, 2)),
            (1, 0, 2)
        );
    }

    /// A polled table of one row at `version`, stored under `directory`.
    fn polled_table(directory: &std::path::Path, name: &str, version: u64) -> PollTarget {
        use pintail_types::{DataType, KeyMode, KeyPart, PrimaryKey, StoredRow, Value};
        let source = pintail_probe::SourceTable {
            name: name.to_owned(),
            engine: Some("InnoDB".to_owned()),
            estimated_rows: Some(1),
            rows_are_exact: false,
            columns: vec![pintail_probe::SourceColumn {
                id: 1,
                name: "id".to_owned(),
                mysql_data_type: "bigint".to_owned(),
                mysql_column_type: "bigint unsigned".to_owned(),
                pintail_type: DataType::UInt64,
                nullable: false,
                character_set: None,
                collation: None,
                generated_stored: false,
                generation_expression: String::new(),
                generation_captured: true,
                extra: String::new(),
                auto_increment: false,
                default_value: None,
                default_generated: false,
                absent_fill: None,
                ordinal: 0,
            }],
            key: pintail_probe::SourceKey {
                mode: KeyMode::Primary,
                index_name: Some("PRIMARY".to_owned()),
                columns: vec!["id".to_owned()],
            },
            unique_keys: Vec::new(),
            requires_reconciliation: false,
            foreign_keys: Vec::new(),
            secondary_indexes: Vec::new(),
            warnings: Vec::new(),
            source_column_count: 1,
        };
        let mut store = pintail_store::TableStore::open(
            directory.join(name),
            source.table_schema().expect("schema"),
            pintail_store::StoreOptions::default(),
        )
        .expect("store");
        store
            .ingest_cdc(vec![StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(1)]).expect("key"),
                vec![Value::UInt64(1)],
                version,
                false,
            )])
            .expect("rows");
        PollTarget::new(source, store).expect("target")
    }

    /// Of two polled tables one holds rows from a binlog numbered 32768,
    /// above what a poll version can hold: it is marked for a new copy, and
    /// the other goes on to be polled.
    #[test]
    fn a_table_above_the_poll_versions_is_recopied_and_the_others_polled() {
        let directory = tempfile::tempdir().expect("data directory");
        let metadata_path = directory.path().join("pintail-meta.db");
        let state = crate::ApiState::new(
            directory.path(),
            &metadata_path,
            b"test-jwt-secret-with-enough-entropy",
            &"42".repeat(32),
        )
        .expect("api state");
        let now = "2026-09-05T00:00:00Z";
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("db-1", "shop", b"secret", now)
            .expect("database");
        let target = |name: &str, version: u64| {
            metadata
                .upsert_snapshot_table("db-1", name, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("register");
            metadata
                .complete_snapshot_table("db-1", name)
                .expect("complete");
            polled_table(directory.path(), name, version)
        };
        let targets = vec![
            target("audit", 32_768 << 48),
            target("orders", 32_767 << 48),
        ];
        let (polled, left_out) =
            set_aside_beyond_poll_versions(&state, &metadata, "db-1", targets).expect("set aside");
        assert_eq!(left_out, 1);
        let names = polled
            .iter()
            .map(|target| target.source().name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["orders"]);
        let tables = metadata.tables("db-1").expect("tables");
        let audit = tables
            .iter()
            .find(|table| table.name == "audit")
            .expect("audit");
        assert_eq!(audit.state, "needs_resync");
        assert!(
            audit
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("above those polling can write"))
        );
        let orders = tables
            .iter()
            .find(|table| table.name == "orders")
            .expect("orders");
        assert_ne!(orders.state, "needs_resync");
    }

    /// A database that IS eligible, so each test below changes exactly one
    /// thing and the assertion names the cause.
    fn streaming_replica() -> DatabaseRecord {
        DatabaseRecord {
            restored_backup_created_at: None,
            id: "db-1".to_owned(),
            name: "shop".to_owned(),
            encrypted_dsn: vec![1, 2, 3],
            mode: "auto".to_owned(),
            effective_mode: Some("cdc".to_owned()),
            state: "streaming".to_owned(),
            probe_json: Some("{}".to_owned()),
            include_tables: None,
            exclude_tables: None,
            poll_interval_seconds: 10,
            reconcile_interval_seconds: 600,
            created_at: "2026-08-24T00:00:00Z".to_owned(),
            updated_at: "2026-08-24T00:00:00Z".to_owned(),
            keyless_policy: "quarantine".to_owned(),
            kind: "replicated".to_owned(),
            workspace_id: Some("ws-1".to_owned()),
        }
    }

    #[test]
    fn a_replicated_database_is_eligible_for_a_cycle() {
        assert!(eligible(&streaming_replica()));
    }

    #[test]
    fn a_local_database_never_runs_a_replication_cycle() {
        // The dangerous case: a local database carries a synthesized catalog,
        // so probe_json is present and every OTHER condition here passes.
        // Only the kind check keeps the supervisor off it.
        let local = DatabaseRecord {
            kind: "local".to_owned(),
            ..streaming_replica()
        };
        assert!(!eligible(&local));
    }

    /// A server whose log is in question stands in the way of replication, or another
    /// one goes on beside it: each change between the two is told, and nothing twice.
    #[tokio::test]
    async fn a_question_is_told_again_when_another_server_goes_on() {
        const ID: &str = "db-told";
        let node = Node::new().await;
        let metadata = node.metadata();
        let now = "2026-12-24T00:00:00Z";
        metadata
            .upsert_database(ID, "app", b"unused", now)
            .expect("a database");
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
        let shown = pintail_cdc::SourceWait::shown(&metadata, ID).expect("read");
        let aside = shown.expect("a question");
        let mut stands = aside.clone();
        stands.aside = false;
        let mut events = node.state.subscribe().expect("events");
        for wait in [&stands, &stands, &aside, &aside, &stands] {
            tell_of_the_wait(&node.state, ID, Some(wait));
        }
        tell_of_the_wait(&node.state, ID, None);
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            told.push((event.kind, event.message));
        }
        let doubt = |wait: &pintail_cdc::SourceWait| {
            ("replication.source_in_doubt".to_owned(), wait.to_string())
        };
        assert_eq!(told[..3], [doubt(&stands), doubt(&aside), doubt(&stands)]);
        assert_eq!(told.len(), 4);
        assert_eq!(told[3].0, "replication.source_known");
    }
}
