use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path as FsPath, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::Utc;
use mysql_async::Pool;
use pintail_cdc::{CdcOptions, CdcTarget, run_cdc};
use pintail_meta::{CopyMark, DatabaseRecord, MetaStore, SnapshotChunkStatus, TableRecord};
use pintail_poll::{PollOptions, PollTarget, run_poll_cycle};
use pintail_probe::{ProbeReport, RecommendedMode, RowCounts, probe_with};
use pintail_snapshot::{
    SnapshotOptions, SnapshotPosition, SnapshotProgress, SnapshotResult, SnapshotTarget,
    TableSnapshotFailure, run_snapshot_with_progress,
};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::in_any_case;
use serde::{Deserialize, Serialize};

use crate::{
    ApiState, audit,
    auth::AuthPrincipal,
    controls::{CopyFailure, Unbegun},
    error::ApiError,
    events::ApiEvent,
    source::NoSource,
    state::{JobClaim, Preempt, panic_point, run_job, spawn_job},
};

/// How long the supervisor waits, after a full copy failed, to try the one
/// its database is still owed: this long at first, twice as long after each
/// further failure, up to the maximum. No attempt before it had read a row,
/// but each asks the source for its whole inventory and its read lock.
const COPY_RETRY_GAP: Duration = Duration::from_secs(15);
const COPY_RETRY_GAP_MAX: Duration = Duration::from_secs(300);

/// A copy that failed: when, how many have since one landed or an operator
/// acted, and how long the next one waits.
struct FailedCopy {
    at: Instant,
    failures: u32,
    gap: Duration,
    /// The shorter wait once the source answers, if its absence was all.
    once_back: Option<Duration>,
}

/// By database, and by table for the copy of one; that of a whole database
/// has no table.
static FAILED_COPIES: Mutex<BTreeMap<(String, String), FailedCopy>> = Mutex::new(BTreeMap::new());

fn failed_copies() -> std::sync::MutexGuard<'static, BTreeMap<(String, String), FailedCopy>> {
    FAILED_COPIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Lets every copy of a database start at once: an operator changed something
/// or asked for one, or a whole copy landed.
pub(crate) fn forget_failed_copies(database_id: &str) {
    failed_copies().retain(|(database, _), _| database != database_id);
}

fn full_copy_failed(database_id: &str) {
    let mut failed = failed_copies();
    let key = (database_id.to_owned(), String::new());
    let failures = failed.get(&key).map_or(0, |last| last.failures) + 1;
    let gap = copy_retry_gap(failures);
    let at = Instant::now();
    let once_back = None;
    failed.insert(
        key,
        FailedCopy {
            at,
            failures,
            gap,
            once_back,
        },
    );
}

/// Notes a table's copy that failed after `spent`. The next one starts from
/// the first row again, so it waits as a full copy would, and at least as long
/// as this one read. Meanwhile the other tables have their turn.
pub(crate) fn table_copy_failed(
    database_id: &str,
    table: &str,
    spent: Duration,
    unavailable: bool,
) {
    let mut failed = failed_copies();
    let key = (database_id.to_owned(), in_any_case(table));
    let failures = failed.get(&key).map_or(0, |last| last.failures) + 1;
    let spent = spent.min(COPY_RETRY_GAP_MAX);
    let copy = FailedCopy {
        at: Instant::now(),
        failures,
        gap: spent.max(copy_retry_gap(failures)),
        once_back: unavailable.then_some(spent),
    };
    failed.insert(key, copy);
}

/// Forgets how often a table's copy failed: one landed.
pub(crate) fn table_copy_landed(database_id: &str, table: &str) {
    failed_copies().remove(&(database_id.to_owned(), in_any_case(table)));
}

/// The source answers again. A table whose copy failed because it did not
/// waits no longer than after a first failure.
pub(crate) fn source_is_back(database_id: &str) {
    for ((database, _), last) in failed_copies().iter_mut() {
        if database == database_id
            && let Some(spent) = last.once_back.take()
        {
            last.gap = spent.max(COPY_RETRY_GAP);
        }
    }
}

/// Ends every wait, as time does.
#[cfg(test)]
pub(crate) fn end_waits(database_id: &str) {
    for ((database, _), last) in failed_copies().iter_mut() {
        if database == database_id {
            last.gap = Duration::ZERO;
        }
    }
}

/// When the last copy of `table` failed, if none has landed since.
pub(crate) fn last_copy_failure(database_id: &str, table: &str) -> Option<Instant> {
    failed_copies()
        .get(&(database_id.to_owned(), in_any_case(table)))
        .map(|last| last.at)
}

/// Whether the copy of `table`, or of the whole database for an empty name,
/// has to wait because the last one failed.
pub(crate) fn copy_has_to_wait(database_id: &str, table: &str) -> bool {
    failed_copies()
        .get(&(database_id.to_owned(), in_any_case(table)))
        .is_some_and(|last| last.at.elapsed() < last.gap)
}

fn copy_retry_gap(failures: u32) -> Duration {
    let doubled = 2_u32.saturating_pow(failures.saturating_sub(1));
    COPY_RETRY_GAP
        .saturating_mul(doubled)
        .min(COPY_RETRY_GAP_MAX)
}

/// How long a finished copy keeps the job slot to catch up on the stream
/// before leaving the rest to the replication cycle.
const HANDOFF_BUDGET: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
pub(crate) struct SnapshotRequest {
    #[serde(default)]
    force: bool,
    /// What the server that is the right one calls itself, as the status
    /// shows it. A copy from a server that is not known to be the one this
    /// mirror is of begins with this word alone, and from no other.
    #[serde(default)]
    server: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct AcceptedSnapshot {
    run_id: String,
    state: &'static str,
}

#[derive(Serialize)]
pub(crate) struct SnapshotStatus {
    database_id: String,
    state: String,
    effective_mode: Option<String>,
    /// What holds the database's job slot right now, so a page can say why
    /// an action is waiting instead of showing a spinner.
    job: Option<RunningJob>,
    /// How far replication has got and which tables are incomplete.
    #[serde(skip_serializing_if = "Option::is_none")]
    replication: Option<crate::outage::ReplicationStatus>,
    tables: Vec<TableSnapshotStatus>,
}

#[derive(Serialize)]
struct RunningJob {
    claim: String,
    seconds: u64,
}

#[derive(Serialize)]
struct TableSnapshotStatus {
    name: String,
    state: String,
    rows: u64,
    completed_chunks: usize,
    total_chunks: usize,
    last_error: Option<String>,
    /// Present while an operator holds the table still: what that means.
    #[serde(skip_serializing_if = "Option::is_none")]
    paused: Option<&'static str>,
    /// Present when rows an earlier binary stored may hold wrong values
    /// (decoded wrong by change capture, or read as NULL in a `NOT NULL`
    /// column added in place without a recorded fill): which columns, and
    /// why. A resync of the table clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    resync_advised: Option<crate::value_audit::ResyncAdvice>,
}

pub(crate) async fn start(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
    payload: Option<Json<SnapshotRequest>>,
) -> Result<(StatusCode, Json<AcceptedSnapshot>), ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    let (force, server) = payload
        .map(|Json(request)| (request.force, request.server.filter(|_| request.force)))
        .unwrap_or_default();
    let run_id = begin_operator_snapshot(&state, &database_id, force, server.clone()).await?;
    audit::record(
        &state,
        &principal,
        "snapshot.start",
        Some(("database", &database_id)),
        Some(serde_json::json!({"force": force, "server": server})),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(AcceptedSnapshot {
            run_id,
            state: "snapshotting",
        }),
    ))
}

/// Clears the mirror and starts over with the stored connection.
///
/// The operator's escape hatch when replication state is wedged beyond what
/// a per-table resync repairs: every tracked table, checkpoint, quarantined
/// event and on-disk store is dropped, then a forced snapshot re-probes the
/// source and copies everything fresh, continuing in whatever mode the
/// database is configured for. Nothing about the connection is asked again.
///
/// It has to work on exactly the databases where nothing else does, so it
/// waits for nothing: whatever holds the job slot - a cycle that never
/// ends, a copy against a source that stopped answering - is cancelled,
/// and the slot is kept from the wipe through to the snapshot that follows,
/// so nothing can start on the emptied mirror in between. The intent is
/// recorded with the wipe; if the snapshot cannot start or the process
/// stops, the supervisor finishes the reset.
pub(crate) async fn reset(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
) -> Result<(StatusCode, Json<AcceptedSnapshot>), ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&database_id)?;
    let database = crate::databases::load_database(&state, &principal, &database_id)?;
    state.require_replicated(&database_id, "a factory reset")?;
    // Refused before anything is interrupted or cleared.
    if database.mode == "paused" {
        return Err(ApiError::conflict(
            "resume the database before resetting it",
        ));
    }
    let claim = state
        .acquire_operator_job(&database_id, "a factory reset", Preempt::Cancel)
        .await?;
    forget_failed_copies(&database_id);
    pintail_failpoint::hit("reset.before_metadata_wipe").map_err(ApiError::internal)?;
    wipe_mirror(&state, &database_id)?;
    state.publish(ApiEvent::database(
        "database.reset",
        &database_id,
        "replication state cleared; a fresh snapshot follows",
    ));
    audit::record(
        &state,
        &principal,
        "database.reset",
        Some(("database", &database_id)),
        None,
    );
    claim.relabel("a full snapshot");
    let run_id = start_snapshot_holding(&state, &database_id, true, None, claim)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(AcceptedSnapshot {
            run_id,
            state: "snapshotting",
        }),
    ))
}

/// Drops everything mirrored for one database: the control-plane rows, with
/// the pending-reset mark written in the same transaction, then the stores.
/// Safe to repeat, which is how an interrupted reset is finished.
fn wipe_mirror(state: &ApiState, database_id: &str) -> Result<(), ApiError> {
    let mut metadata = state.metadata()?;
    metadata
        .reset_database_replication(database_id, &Utc::now().to_rfc3339())
        .map_err(ApiError::internal)?;
    crate::supervisor::drop_cascade_plan(database_id);
    pintail_failpoint::hit("reset.after_metadata_wipe").map_err(ApiError::internal)?;
    remove_stores(state, database_id)
}

fn remove_stores(state: &ApiState, database_id: &str) -> Result<(), ApiError> {
    let tables_dir = state
        .data_dir()?
        .join("databases")
        .join(database_id)
        .join("tables");
    if tables_dir.exists() {
        pintail_store::stop_merges_under(&tables_dir);
        std::fs::remove_dir_all(&tables_dir).map_err(ApiError::internal)?;
        pintail_store::publish_changes_under(&tables_dir);
    }
    Ok(())
}

/// Starts the full copy a database is still owed: the one after a reset did
/// not finish, or a first or forced one failed before it had a position. The
/// source was unreachable, the copy panicked, or the process stopped. Until
/// one gets that far the database has no tables or no position, so a cycle
/// would replicate nothing and call it healthy.
/// Called by the supervisor on every tick; `false` when there was nothing to do.
pub(crate) fn resume_owed_copy(state: &ApiState, database: &DatabaseRecord) -> bool {
    let Ok(metadata) = state.metadata() else {
        return false;
    };
    if database.kind == "local" {
        return false;
    }
    match metadata.full_copy_owed(&database.id) {
        Ok(true) => {}
        Ok(false) => return false,
        // Not known to have a position, so not replicated on this tick.
        Err(_) => return true,
    }
    if database.mode == "paused" {
        return true;
    }
    let of_reset = metadata.reset_pending(&database.id).unwrap_or(false);
    if copy_has_to_wait(&database.id, "") {
        return true;
    }
    let Ok(claim) = state.acquire_automatic_job(&database.id, "a full snapshot") else {
        return true;
    };
    // A stop between the control-plane wipe and the file removal leaves
    // stores nothing tracks; with no table recorded they are all leftovers.
    let untracked = metadata
        .tables(&database.id)
        .is_ok_and(|tables| tables.is_empty());
    drop(metadata);
    if untracked && let Err(error) = remove_stores(state, &database.id) {
        state.publish(ApiEvent::database(
            "reset.resume_failed",
            &database.id,
            format!("the interrupted copy could not clear its stores: {error}"),
        ));
        return true;
    }
    let (resumed, failed, copy) = if of_reset {
        (
            "reset.resumed",
            "reset.resume_failed",
            "the reset's fresh copy",
        )
    } else {
        (
            "snapshot.resumed",
            "snapshot.resume_failed",
            "the full copy that did not finish",
        )
    };
    match start_snapshot_holding(state, &database.id, true, None, claim) {
        Ok(run_id) => state.publish(ApiEvent::database(
            resumed,
            &database.id,
            format!("{copy} is starting again as snapshot {run_id}"),
        )),
        Err(error) => state.publish(ApiEvent::database(
            failed,
            &database.id,
            format!("{copy} could not start and will be tried again: {error}"),
        )),
    }
    true
}

/// Starts a snapshot for the supervisor: claims the job slot at once, and
/// not at all while an operator action waits for it.
pub(crate) fn begin_snapshot_job(
    state: &ApiState,
    database_id: &str,
    force: bool,
) -> Result<String, ApiError> {
    state.require_replicated(database_id, "a snapshot")?;
    if !force {
        state.require_current_source(database_id, "a copy of the missing tables")?;
    }
    let claim = state.acquire_automatic_job(database_id, "a full snapshot")?;
    start_snapshot_holding(state, database_id, force, None, claim)
}

/// Starts a snapshot an operator asked for, behind at most the replication
/// cycle that is running.
pub(crate) async fn begin_operator_snapshot(
    state: &ApiState,
    database_id: &str,
    force: bool,
    server: Option<String>,
) -> Result<String, ApiError> {
    state.require_replicated(database_id, "a snapshot")?;
    if force {
        // The copy asks again, before it changes anything. Asked here as
        // well, the refusal and what it takes reach whoever sent this.
        let database = state
            .metadata()?
            .database(database_id)
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("database does not exist"))?;
        match state.admitted_source(&database, server.as_deref()).await {
            Ok(source) => {
                let _ = source.disconnect().await;
            }
            // It may answer by the time the copy begins, or else that says so.
            Err(NoSource::Failed(_)) => {}
            Err(refused) => return Err(refused.refuses("a full snapshot")),
        }
    } else {
        state.require_current_source(database_id, "a copy of the missing tables")?;
    }
    let claim = state
        .acquire_operator_job(database_id, "a full snapshot", Preempt::Yield)
        .await?;
    forget_failed_copies(database_id);
    start_snapshot_holding(state, database_id, force, server, claim)
}

/// Journals a snapshot run and detaches the worker, which holds the job slot
/// from here on.
fn start_snapshot_holding(
    state: &ApiState,
    database_id: &str,
    force: bool,
    server: Option<String>,
    claim: JobClaim,
) -> Result<String, ApiError> {
    let run_id = crate::state::random_identifier("run_", 16);
    let metadata = state.metadata()?;
    let database = metadata
        .database(database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("database does not exist"))?;
    if database.mode == "paused" {
        return Err(ApiError::conflict(
            "resume the database before starting a snapshot",
        ));
    }
    metadata
        .start_sync_run(
            &run_id,
            database_id,
            None,
            "snapshot",
            &Utc::now().to_rfc3339(),
        )
        .map_err(ApiError::internal)?;
    crate::outage::OUTAGES.unproven(database_id);
    drop(metadata);
    let job_state = state.clone();
    let job_database_id = database_id.to_owned();
    let job_run_id = run_id.clone();
    let database = Arc::new(database);
    let started_on = Arc::clone(&database);
    if let Err((error, _claim)) = spawn_job("snapshot", claim, move |claim| {
        let started = Instant::now();
        let copy = crate::controls::copied_as_it_is_by_now(&job_database_id, async || {
            let server = server.as_deref();
            run_snapshot_job(&job_state, &job_database_id, &job_run_id, force, server).await
        });
        let outcome = run_job(snapshot_runtime(), claim.signal().until_cancelled(copy))
            .unwrap_or_else(|error| Some(Err(error.into())));
        finish_snapshot_job(
            &job_state,
            &started_on,
            &job_run_id,
            outcome,
            duration_ms(started),
        );
    }) {
        let message = format!("could not start snapshot worker: {error}");
        finish_snapshot_job(
            state,
            &database,
            &run_id,
            Some(Err(message.clone().into())),
            0,
        );
        return Err(ApiError::unavailable(message));
    }
    Ok(run_id)
}

pub(crate) type SnapshotOutcome =
    Result<(u64, u64, &'static str, Vec<TableSnapshotFailure>), CopyFailure>;

/// The runtime one snapshot job runs on, private to it so that whatever the
/// copy leaves running ends with it. The copy's workers each hold a source
/// transaction and run as tasks; on a single-threaded runtime one worker's
/// segment write held up every other worker's reads. It gets a thread per
/// copy worker (`PINTAIL_SNAPSHOT_THREADS` overrides, 1 to 16; 1 is the
/// single-threaded runtime).
fn snapshot_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let threads = std::env::var("PINTAIL_SNAPSHOT_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map_or_else(
            || pintail_snapshot::SnapshotOptions::default().workers,
            |threads| threads.clamp(1, 16),
        );
    if threads <= 1 {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .thread_name("pintail-snapshot-worker")
        .enable_all()
        .build()
}

/// Journals how a snapshot ended.
/// `None` is a snapshot whose slot was taken by a reset.
pub(crate) fn finish_snapshot_job(
    state: &ApiState,
    started_on: &DatabaseRecord,
    run_id: &str,
    outcome: Option<SnapshotOutcome>,
    elapsed_ms: u64,
) {
    let database_id = started_on.id.as_str();
    match outcome {
        Some(Ok((rows, bytes, mode, failed))) => {
            forget_failed_copies(database_id);
            let partial = (!failed.is_empty()).then(|| {
                format!(
                    "{} table(s) could not be copied and are flagged for resync: {}",
                    failed.len(),
                    failed
                        .iter()
                        .map(|failure| format!("{} ({})", failure.table, failure.error))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            });
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(
                    run_id,
                    "completed",
                    rows,
                    bytes,
                    elapsed_ms,
                    partial.as_deref(),
                );
                // The full copy this database was owed, if it was, has landed.
                let _ = metadata.finish_database_reset(database_id);
                let _ = hand_over_a_changed_database(&metadata, database_id);
            }
            if let Some(partial) = &partial {
                state.publish(ApiEvent::database("snapshot.partial", database_id, partial));
            }
            state.publish(ApiEvent::database(
                "replication.ready",
                database_id,
                format!("{mode} handoff is ready"),
            ));
        }
        // The guard did not let it begin: everything is as it was.
        Some(Err(CopyFailure {
            message: error,
            unbegun: Some(Unbegun::Refused),
            ..
        })) => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "error", 0, 0, elapsed_ms, Some(&error));
                // One that a restart had cut short is owed still.
                if metadata.database(database_id).is_ok_and(|database| {
                    database.is_some_and(|database| database.state == "snapshotting")
                }) {
                    let _ = leave_unfinished(&metadata, database_id, &error);
                }
            }
            full_copy_failed(database_id);
            state.publish(ApiEvent::database("snapshot.refused", database_id, error));
        }
        Some(Err(CopyFailure {
            message: error,
            source_unavailable,
            ..
        })) => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "error", 0, 0, elapsed_ms, Some(&error));
                let _ = leave_unfinished(&metadata, database_id, &error);
            }
            // Paused, deleted, or given another source or mode meanwhile: the
            // failure is no news about the database as it is now.
            if crate::supervisor::superseded(state, started_on) {
                return;
            }
            full_copy_failed(database_id);
            let unavailable = source_unavailable.then_some("cdc.resnapshot");
            crate::supervisor::report_failed_cycle(state, database_id, error, unavailable);
        }
        None => {
            let reason = "cancelled: a reset took this database's job slot";
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "error", 0, 0, elapsed_ms, Some(reason));
                let _ = leave_unfinished(&metadata, database_id, reason);
            }
            state.publish(ApiEvent::database(
                "snapshot.cancelled",
                database_id,
                reason,
            ));
        }
    }
}

/// Leaves what a snapshot had begun as what it is, however it failed: by an
/// error, a panic, or a reset or restart that took its place.
///
/// Its incomplete tables are flagged: no cycle writes to them, and each is
/// copied anew behind a fence of its own. Going on with them instead would
/// read their rest at a later time than the position the stream replays from,
/// and give a keyless table the rows between twice.
///
/// With a position the database replicates its complete tables from there on.
/// Without one it is owed the whole copy ([`resume_owed_copy`]). Either way
/// it is in error until that has been done, unless it was paused meanwhile.
pub(crate) fn leave_unfinished(
    metadata: &MetaStore,
    database_id: &str,
    error: &str,
) -> anyhow::Result<()> {
    metadata.abandon_table_copies(database_id, error)?;
    if metadata.snapshot_checkpoint(database_id)?.is_some() {
        // What a reset promised is under way: the tables it lacks are owed.
        metadata.finish_database_reset(database_id)?;
    }
    if let Some(database) = metadata.database(database_id)?
        && database.mode != "paused"
    {
        metadata.fail_database_job(database_id, error, &Utc::now().to_rfc3339())?;
    }
    Ok(())
}

/// A snapshot that finished hands its database over in the mode it began in.
/// When that was switched meanwhile the switch stands, but the state is still
/// the snapshot's, and no cycle would ever be scheduled.
fn hand_over_a_changed_database(metadata: &MetaStore, database_id: &str) -> anyhow::Result<()> {
    if let Some(database) = metadata.database(database_id)?
        && database.mode != "paused"
        && matches!(
            database.state.as_str(),
            "created" | "probed" | "snapshotting"
        )
    {
        let reason = "the database was given another mode while it was copied";
        metadata.fail_database_job(database_id, reason, &Utc::now().to_rfc3339())?;
    }
    Ok(())
}

pub(crate) async fn status(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
) -> Result<Json<SnapshotStatus>, ApiError> {
    principal.require_scope("read")?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    let metadata = state.metadata()?;
    let database = metadata
        .database(&database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("database does not exist"))?;
    let suspects = crate::value_audit::suspect_tables(state.data_dir()?, &metadata, &database)
        .map_err(ApiError::internal)?;
    let tables = metadata
        .tables(&database_id)
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|table| {
            let advice = suspects
                .iter()
                .find(|suspect| suspect.table == table.name)
                .map(crate::value_audit::SuspectTable::advice);
            table_snapshot_status(&metadata, table, advice)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let job = state
        .job_holder(&database_id)
        .map(|(claim, seconds)| RunningJob { claim, seconds });
    let replication =
        crate::outage::ReplicationStatus::of(&metadata, &database).map_err(ApiError::internal)?;
    Ok(Json(SnapshotStatus {
        replication,
        database_id,
        state: database.state,
        effective_mode: database.effective_mode,
        job,
        tables,
    }))
}

/// Retains every tracked table a fresh probe no longer finds, the way a
/// DROP the stream reads retains it: kept, never streamed, removable by an
/// operator. A table renamed while the process was down - or while its copy
/// was cut short - has no DROP for the stream to read, and its old name
/// otherwise sat in `snapshotting` for good, since the snapshot copies only
/// what the probe lists.
///
/// In a live database only the tables whose copy is owed: a whole one missing
/// from this probe may be back in the next, and nothing but a CREATE in the
/// stream would ever take it up again.
fn retire_tables_the_source_dropped(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    report: &ProbeReport,
    live: bool,
) -> anyhow::Result<()> {
    let now = Utc::now().to_rfc3339();
    for table in metadata.tables(database_id)? {
        let listed = report
            .tables
            .iter()
            .any(|source| report.names().same(&source.name, &table.name));
        if table.orphaned_at.is_none() && !listed && !(live && table.copy_complete) {
            metadata.mark_table_orphaned(
                database_id,
                &table.name,
                pintail_meta::SOURCE_LACKS_TABLE,
                &now,
            )?;
        }
    }
    Ok(())
}

/// Refuses a source whose database is empty or missing while there are tables
/// here. It is another server, more likely than one that dropped them all, and
/// nothing is retired or emptied for it, whoever asked for a copy.
pub(crate) fn refuse_empty_source(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    report: &ProbeReport,
) -> anyhow::Result<()> {
    let lives = |table: &pintail_meta::TableRecord| table.orphaned_at.is_none();
    if report.tables.is_empty() && metadata.tables(database_id)?.iter().any(lives) {
        anyhow::bail!(
            "the source has no tables in database {}: it is empty or missing there, so nothing \
             here was changed. Correct the connection if it leads to the wrong server; to take \
             over the empty database, reset this one",
            report.database
        );
    }
    Ok(())
}

/// Stores the probe a copy starts from, and retires what it lacks, at once: a
/// probe stored between the two still took such a table for a live one that
/// the stream will drop, and the copy's position is past that `DROP`.
///
/// Probe JSON only: this must not disturb the lifecycle state, which is what
/// removed a live database from the supervisor's schedule.
pub(crate) fn store_copys_probe(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    probe: &pintail_cdc::TakenProbe,
    live: bool,
) -> anyhow::Result<()> {
    refuse_empty_source(metadata, database_id, &probe.report)?;
    let own = pintail_cdc::Own::All;
    metadata.rebuild_database_probe_json(database_id, &Utc::now().to_rfc3339(), || {
        retire_tables_the_source_dropped(metadata, database_id, &probe.report, live)?;
        Ok(pintail_cdc::live_probe_json(
            metadata,
            database_id,
            probe,
            own,
        )?)
    })
}

#[allow(clippy::too_many_lines)]
async fn run_snapshot_job(
    state: &ApiState,
    database_id: &str,
    run_id: &str,
    force: bool,
    server: Option<&str>,
) -> SnapshotOutcome {
    panic_point("snapshot", database_id);
    let mut metadata = state.metadata().map_err(display)?;
    let database = metadata
        .database(database_id)
        .map_err(display)?
        .ok_or_else(|| "database does not exist".to_owned())?;
    let source = state
        .admitted_for_a_copy(&database, server, usize::MAX)
        .await?;
    let pool = source.pool().clone();
    // A database that already handed off to replication keeps its copied
    // tables live. Without `force`, a snapshot here copies only the tables
    // whose copy never reached its end - a restart's leftovers - and any
    // table the source added since; walking the complete ones re-read the
    // whole source and turned them all pending while it did.
    let handed_off = !force && has_handed_off(&metadata, &database).map_err(display)?;
    // A full snapshot can run MID-STREAM, so the stored probe can be older
    // than the source: a table created since it was taken is absent from it.
    // Snapshotting the stale list and then handing the stream a position
    // captured AFTER that CREATE TABLE loses the statement outright - the
    // table is never copied and never auto-included, the stream looks
    // healthy, and nothing errors. Re-probing first is what keeps the
    // snapshot and the position it hands over describing the same source.
    // So it does for the tables of a live database: a column added in a part
    // of the log that was purged would be missing from a copy, and filled with
    // its default once a row brought it.
    // Shapes only: an attempt that keeps failing must not count every table
    // of the source each time.
    let begun = pintail_cdc::ProbeStart::now(&metadata, database_id).map_err(display)?;
    let report = probe_with(&pool, &database.name, RowCounts::Estimated)
        .await
        .map_err(|error| CopyFailure {
            message: display(&error),
            source_unavailable: error.source_unavailable(),
            changed: false,
            ..CopyFailure::default()
        })?;
    let probe = begun.found(report);
    if !handed_off {
        crate::databases::refuse_keyless(&database, &probe.report)?;
    }
    store_copys_probe(&metadata, database_id, &probe, handed_off).map_err(display)?;
    let report = probe.report;
    let sources = selected_sources(&database, &report)?;
    let names = report.names();
    let tracked = metadata
        .tables(database_id)
        .map_err(display)?
        .into_iter()
        .map(|table| names.key(&table.name))
        .collect::<BTreeSet<_>>();
    let sources = if handed_off {
        let incomplete = metadata
            .tables_without_complete_copy(database_id)
            .map_err(display)?
            .into_iter()
            .map(|name| names.key(&name))
            .collect::<BTreeSet<_>>();
        // One the stream has yet to bring is the stream's to copy.
        let known = database
            .probe_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<ProbeReport>(json).ok())
            .map(|report| report.tables.into_iter())
            .into_iter()
            .flatten()
            .map(|table| names.key(&table.name))
            .collect::<BTreeSet<_>>();
        let total = sources.len();
        let selected = sources
            .into_iter()
            .filter(|source| {
                let name = names.key(&source.name);
                incomplete.contains(&name) || (!tracked.contains(&name) && known.contains(&name))
            })
            .collect::<Vec<_>>();
        if selected.is_empty() {
            state.publish(ApiEvent::database(
                "snapshot.nothing_to_copy",
                database_id,
                format!("every one of the {total} tables holds a complete copy; nothing to do"),
            ));
            pool.disconnect().await.map_err(display)?;
            return Ok((0, 0, effective_mode(&database, &report), Vec::new()));
        }
        state.publish(ApiEvent::database(
            "snapshot.partial_copy",
            database_id,
            format!(
                "copying {} of {total} tables whose copy is incomplete: {}; the rest stay live",
                selected.len(),
                summarize_names(selected.iter().map(|source| source.name.as_str()))
            ),
        ));
        selected
    } else {
        sources
    };
    let data_dir = state.data_dir().map_err(display)?.to_path_buf();
    let metadata_path = state.metadata_path().map_err(display)?.to_path_buf();
    let root = data_dir.join("databases").join(database_id).join("tables");
    std::fs::create_dir_all(&root).map_err(display)?;
    let mut targets = Vec::with_capacity(sources.len());
    if !handed_off {
        metadata
            .begin_resnapshot(database_id, source.server(), &Utc::now().to_rfc3339())
            .map_err(display)?;
        crate::supervisor::drop_cascade_plan(database_id);
    }
    pintail_failpoint::hit("snapshot.before_targets").map_err(display)?;
    // Every table starts over, on a store rebuilt if its schema no longer
    // matches. Chunks an earlier attempt left are of an earlier position than
    // this copy's: what changed in them since, and in a keyless table the rows
    // read since, would never come right.
    for source in sources {
        let mut source = source;
        let directory = table_directory(&root, &source.name);
        let mut store = open_tracked_store(
            &mut metadata,
            database_id,
            &mut source,
            directory,
            true,
            Some(TableCopy),
        )?;
        if handed_off && tracked.contains(&names.key(&source.name)) {
            metadata
                .begin_table_resnapshot(database_id, &source.name)
                .map_err(display)?;
        }
        store.reset_for_resnapshot().map_err(display)?;
        targets.push(SnapshotTarget::new(source, store).map_err(display)?);
    }
    drop(metadata);
    let bytes = Arc::new(AtomicU64::new(0));
    let progress_state = state.clone();
    let progress_bytes = Arc::clone(&bytes);
    let progress_database_id = database_id.to_owned();
    let result = run_snapshot_with_progress(
        &pool,
        &metadata_path,
        database_id,
        &report,
        targets,
        SnapshotOptions {
            completed_by_caller: handed_off,
            ..SnapshotOptions::default()
        },
        move |progress| {
            progress_bytes.fetch_add(progress.bytes, Ordering::Relaxed);
            progress_state.publish(snapshot_event(&progress_database_id, progress));
        },
    )
    .await
    .map_err(CopyFailure::from)?;
    let rows = result.tables.iter().map(|table| table.rows).sum();
    let failed = result.failed.clone();
    if handed_off {
        // The database is already replicating: finish each copied table the
        // way a table resync does - fence it against replaying its own rows,
        // hand it back to the live state, drop its dead letters - and leave
        // the handoff alone. In the mode it runs in, whatever the source
        // would support by now: that decides whether a stream replays them.
        let mode =
            running_mode(&database).ok_or_else(|| "the database runs in no mode".to_owned())?;
        let table_state = if mode == "polling" {
            "polling"
        } else {
            "streaming"
        };
        pintail_failpoint::hit("snapshot.before_bookkeeping").map_err(display)?;
        let mut metadata = state.metadata().map_err(display)?;
        let copied = copied_names(&result.targets, &failed)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        record_copied_defaults(
            &pool,
            &metadata,
            database_id,
            &database.name,
            copied.iter().map(String::as_str),
        )
        .await?;
        for name in &copied {
            fence_table_after_copy(
                &metadata,
                database_id,
                name,
                &result.captured_position,
                mode == "cdc",
            )?;
        }
        if mode == "cdc" {
            settle_cascades(
                &mut metadata,
                database_id,
                &report,
                &copied,
                &result.captured_position,
            )?;
        }
        for name in &copied {
            metadata
                .finish_table_resnapshot(database_id, name, table_state)
                .map_err(display)?;
            crate::stream_charsets::copied(database_id, name);
            metadata
                .clear_dlq_for_table(database_id, name)
                .map_err(display)?;
        }
        pool.disconnect().await.map_err(display)?;
        state.publish(ApiEvent::database(
            "snapshot.completed",
            database_id,
            format!("snapshot run {run_id} copied {rows} rows into the live database"),
        ));
        return Ok((rows, bytes.load(Ordering::Relaxed), mode, failed));
    }
    // A full repair replaces the affected rows too. Clear only dead letters
    // belonging to successful copies, before CDC resumes and can create new
    // ones. Failed copies must retain their diagnostic evidence.
    let mut metadata = state.metadata().map_err(display)?;
    // The first generation of each copied table, now that the copy has
    // registered it: without one, its default has nothing to mark and the
    // first text column the hand-over reads would be copied again.
    for target in &result.targets {
        if !failed
            .iter()
            .any(|failure| failure.table == target.source().name)
        {
            pintail_cdc::freeze_first_generation(&mut metadata, database_id, target.source())
                .map_err(display)?;
        }
    }
    record_copied_defaults(
        &pool,
        &metadata,
        database_id,
        &database.name,
        copied_names(&result.targets, &failed),
    )
    .await?;
    // The copy set the database's position, and the marks belong to it.
    metadata
        .follow_generation_marks(database_id)
        .map_err(display)?;
    for target in &result.targets {
        let name = &target.source().name;
        if !failed.iter().any(|failure| &failure.table == name) {
            metadata
                .clear_dlq_for_table(database_id, name)
                .map_err(display)?;
        }
    }
    drop(metadata);
    let mode = handoff_replication(
        &pool,
        &metadata_path,
        database_id,
        &database,
        &report,
        result,
        root,
    )
    .await?;
    crate::stream_charsets::forget(database_id);
    pool.disconnect().await.map_err(display)?;
    pintail_failpoint::hit("snapshot.before_bookkeeping").map_err(display)?;
    state
        .metadata()
        .map_err(display)?
        .set_database_replication_state(database_id, mode, &Utc::now().to_rfc3339())
        .map_err(display)?;
    state.publish(ApiEvent::database(
        "snapshot.completed",
        database_id,
        format!("snapshot run {run_id} completed with {rows} rows"),
    ));
    Ok((rows, bytes.load(Ordering::Relaxed), mode, failed))
}

/// Whether a database finished its first snapshot and handed off to
/// replication.
///
/// The stored checkpoint alone does not say so: the first snapshot persists
/// its position as soon as it captures it, so that a copy cut short by a
/// restart resumes against the same position. A database whose first copy
/// was interrupted therefore holds a checkpoint while still 'probed' - and
/// reading that as "already replicating" finished the resumed copy table by
/// table without ever handing off, leaving the database outside the
/// supervisor's schedule with every table reporting streaming and no change
/// ever applied. Only a lifecycle state past onboarding means the handoff
/// happened - or that the copy failed, and left the database to its stream
/// ([`leave_unfinished`]).
pub(crate) fn has_handed_off(
    metadata: &MetaStore,
    database: &DatabaseRecord,
) -> anyhow::Result<bool> {
    if matches!(
        database.state.as_str(),
        "created" | "probed" | "snapshotting"
    ) {
        return Ok(false);
    }
    Ok(metadata.snapshot_checkpoint(&database.id)?.is_some())
}

/// Up to a dozen names, then a count of the rest.
pub(crate) fn summarize_names<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names = names.collect::<Vec<_>>();
    if names.len() <= 12 {
        return names.join(", ");
    }
    format!("{} and {} more", names[..12].join(", "), names.len() - 12)
}

/// Records where a freshly copied table's data stands in the stream, so CDC
/// does not replay the rows the copy already holds.
///
/// Without a fence the stream would replay events the copy already holds.
/// Deletes and updates would land again harmlessly on a keyed table, but an
/// append-keyed one would duplicate, so a CDC database whose source reported
/// no position refuses the copy rather than leave that to chance. A polling
/// database has no stream to replay, and its source may not write a binlog
/// at all.
///
/// # Errors
///
/// Returns the metadata error, or the refusal.
pub(crate) fn fence_table_after_copy(
    metadata: &MetaStore,
    database_id: &str,
    table_name: &str,
    captured: &SnapshotPosition,
    cdc: bool,
) -> Result<(), String> {
    let fence = match captured {
        SnapshotPosition::Gtid {
            file: Some(file),
            position: Some(position),
            ..
        }
        | SnapshotPosition::FilePosition { file, position } => Some((file.clone(), *position)),
        // The copy itself has recorded the names of the transactions, before
        // it read a row, if the stream had not come as far.
        SnapshotPosition::Gtid { set, .. }
            if copied_by_name(metadata, database_id, table_name, set).map_err(display)? =>
        {
            return Ok(());
        }
        SnapshotPosition::Gtid { .. } | SnapshotPosition::Unavailable => None,
    };
    match fence {
        Some((file, position)) => metadata
            .set_setting(
                &pintail_cdc::snapshot_fence_key(database_id, &in_any_case(table_name)),
                &format!("{file}:{position}"),
            )
            .map_err(display),
        None if cdc => Err(
            "source did not report a binlog position for the snapshot, so the table \
             cannot be fenced against replaying its own rows"
                .to_owned(),
        ),
        None => Ok(()),
    }
}

/// Whether the stream knows by the names of transactions what a copy holds of
/// a source that had those of `set`: from the copy's mark, or because it is to
/// go on right there.
fn copied_by_name(
    metadata: &MetaStore,
    database_id: &str,
    table_name: &str,
    set: &str,
) -> anyhow::Result<bool> {
    let mark = metadata.copy_mark(CopyMark::Holds, database_id, table_name)?;
    if mark.is_some_and(|mark| mark.gtid_set.is_some()) {
        return Ok(true);
    }
    let checkpoint = metadata.snapshot_checkpoint(database_id)?;
    Ok(checkpoint.is_some_and(|at| at.kind == "gtid" && at.gtid_set.as_deref() == Some(set)))
}

/// Accounts for the cascades around tables that were just copied together
/// ([`pintail_poll::settle_cascades`]).
///
/// # Errors
///
/// Returns the metadata error.
pub(crate) fn settle_cascades(
    metadata: &mut MetaStore,
    database_id: &str,
    report: &ProbeReport,
    copied: &[String],
    captured: &SnapshotPosition,
) -> Result<(), String> {
    let place = pintail_cdc::copy_place(captured);
    pintail_poll::settle_cascades(metadata, database_id, report, copied, place.as_deref())
        .map_err(display)?;
    // One planned before the copy would act on what the copy replaced.
    crate::supervisor::drop_cascade_plan(database_id);
    Ok(())
}

async fn handoff_replication(
    pool: &Pool,
    metadata_path: &FsPath,
    database_id: &str,
    database: &DatabaseRecord,
    report: &ProbeReport,
    result: SnapshotResult,
    root: PathBuf,
) -> Result<&'static str, String> {
    let mode = effective_mode(database, report);
    match mode {
        "cdc" => {
            let new_table_includes = decode_name_set(database.include_tables.as_deref())?;
            let new_table_excludes = decode_name_set(database.exclude_tables.as_deref())?;
            let targets = result
                .targets
                .into_iter()
                .map(|target| {
                    let source = target.source().clone();
                    CdcTarget::new(source, target.into_store())
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(display)?;
            run_cdc(
                pool,
                metadata_path,
                database_id,
                report,
                targets,
                CdcOptions {
                    blocking: false,
                    // The copy is done and the position is durable after
                    // every commit; what is left of a long backlog is the
                    // replication cycle's to apply. Unbounded, this ran for
                    // as long as the source outran it, holding the job
                    // slot as "a full snapshot" well after the last table
                    // had been copied.
                    max_duration: Some(HANDOFF_BUDGET),
                    new_table_root: Some(root),
                    new_table_includes,
                    new_table_excludes,
                    ..CdcOptions::default()
                },
            )
            .await
            .map_err(display)?;
        }
        "polling" => {
            let targets = result
                .targets
                .into_iter()
                .map(|target| {
                    let source = target.source().clone();
                    PollTarget::new(source, target.into_store())
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(display)?;
            run_poll_cycle(
                pool,
                metadata_path,
                database_id,
                report,
                targets,
                PollOptions {
                    force: true,
                    ..PollOptions::default()
                },
            )
            .await
            .map_err(display)?;
        }
        _ => return Err("unsupported replication mode".to_owned()),
    }
    Ok(mode)
}

fn selected_sources(
    database: &DatabaseRecord,
    report: &ProbeReport,
) -> Result<Vec<pintail_probe::SourceTable>, String> {
    let includes = decode_name_set(database.include_tables.as_deref())?;
    let excludes = decode_name_set(database.exclude_tables.as_deref())?;
    let selected = report
        .tables
        .iter()
        .filter(|table| {
            let name = in_any_case(&table.name);
            (includes.is_empty() || includes.contains(&name)) && !excludes.contains(&name)
        })
        .cloned()
        .collect::<Vec<_>>();
    if selected.is_empty() {
        Err("table selection is empty".to_owned())
    } else {
        Ok(selected)
    }
}

fn decode_name_set(value: Option<&str>) -> Result<BTreeSet<String>, String> {
    value.map_or_else(
        || Ok(BTreeSet::new()),
        |value| {
            serde_json::from_str::<Vec<String>>(value)
                .map(|names| names.into_iter().map(|name| in_any_case(&name)).collect())
                .map_err(display)
        },
    )
}

/// The mode the next cycle of `database` runs in: the one it is in, or once
/// a resume to `auto` has cleared that, the one its stored probe leads to.
pub(crate) fn running_mode(database: &DatabaseRecord) -> Option<&'static str> {
    match database.effective_mode.as_deref() {
        Some("cdc") => Some("cdc"),
        Some("polling") => Some("polling"),
        _ => {
            let report = serde_json::from_str(database.probe_json.as_deref()?).ok()?;
            Some(effective_mode(database, &report))
        }
    }
}

pub(crate) fn effective_mode(database: &DatabaseRecord, report: &ProbeReport) -> &'static str {
    match database.mode.as_str() {
        "cdc" => "cdc",
        "polling" => "polling",
        _ => match report.capabilities.recommended_mode {
            RecommendedMode::Cdc => "cdc",
            RecommendedMode::Polling => "polling",
        },
    }
}

/// What the status says of a paused table.
pub(crate) const PAUSED: &str = "paused: changes are skipped, not kept, until it is resumed; the \
     pause stays when the table is dropped and created again, and moves with a rename";

fn table_snapshot_status(
    metadata: &pintail_meta::MetaStore,
    table: TableRecord,
    resync_advised: Option<crate::value_audit::ResyncAdvice>,
) -> Result<TableSnapshotStatus, ApiError> {
    let chunks = metadata
        .snapshot_chunks(&table.database_id, &table.name)
        .map_err(ApiError::internal)?;
    let completed_chunks = chunks
        .iter()
        .filter(|chunk| chunk.status == SnapshotChunkStatus::Completed)
        .count();
    Ok(TableSnapshotStatus {
        name: table.name,
        state: table.state,
        rows: table.rows_synced,
        completed_chunks,
        total_chunks: chunks.len(),
        last_error: table.last_error,
        paused: table.paused.map(|_| PAUSED),
        resync_advised,
    })
}

/// Progress for a single-table resnapshot, distinguishable from a full
/// snapshot's chunks in the activity feed.
pub(crate) fn resnapshot_progress_event(database_id: &str, progress: SnapshotProgress) -> ApiEvent {
    ApiEvent {
        kind: "resnapshot.progress".to_owned(),
        database_id: Some(database_id.to_owned()),
        table: Some(progress.table),
        message: format!("chunk {} is durable", progress.chunk_id),
        rows: Some(progress.rows),
        bytes: Some(progress.bytes),
        eta_seconds: progress.eta_seconds,
        at: Utc::now().to_rfc3339(),
    }
}

fn snapshot_event(database_id: &str, progress: SnapshotProgress) -> ApiEvent {
    ApiEvent {
        kind: "snapshot.progress".to_owned(),
        database_id: Some(database_id.to_owned()),
        table: Some(progress.table),
        message: format!("chunk {} is durable", progress.chunk_id),
        rows: Some(progress.rows),
        bytes: Some(progress.bytes),
        eta_seconds: progress.eta_seconds,
        at: Utc::now().to_rfc3339(),
    }
}

/// Opens a table store at its durable schema-history version: live DDL can
/// evolve a store past the probe's version-1 shape, and opening it with a
/// stale schema fails with a version mismatch (the resync path did exactly
/// that — found by the e2e control-plane gate, 2026-08-03). Mirrors
/// `CdcTarget::open_tracked`.
pub(crate) fn open_tracked_store(
    metadata: &mut pintail_meta::MetaStore,
    database_id: &str,
    source: &mut pintail_probe::SourceTable,
    directory: std::path::PathBuf,
    wipe_on_schema_mismatch: bool,
    copy: Option<TableCopy>,
) -> Result<pintail_store::TableStore, String> {
    if let (Some(_), Some(root)) = (&copy, directory.parent()) {
        pintail_cdc::take_the_spelling(metadata, database_id, root, &source.name)
            .map_err(display)?;
    }
    let history = metadata
        .schema_history(database_id, &source.name)
        .map_err(display)?;
    let attempted = open_store_with_history(
        metadata,
        database_id,
        source,
        directory.clone(),
        &history,
        copy.is_some(),
    );
    let opened = match attempted {
        Err(message)
            if wipe_on_schema_mismatch
                && (message.contains("schema fingerprint mismatch")
                    || message.contains("schema version mismatch")
                    // The store's own refusal to re-read its segments under
                    // the new schema: a changed column type, or a required
                    // column - a key renamed at the source reaches the copy
                    // as a new column - that the old segments never held.
                    || message.contains("changed physical type")
                    || message.contains("incompatible schema evolution")
                    // A source table that gained or lost its key, or was
                    // replaced by one with other columns, under the same
                    // name: the store's layout cannot read the new shape at
                    // all, and a recopy was the only way forward.
                    || message.contains("key mode cannot change")
                    || message.contains("is absent from schema version")
                    // Every in-place refusal the probe makes, under one
                    // marker: adoptable here because the branch below deletes
                    // the store before rebuilding it.
                    || message.contains(pintail_probe::IN_PLACE_REFUSAL)) =>
        {
            // The store on disk was built from a shape this control plane has
            // no usable record of - schema history is only written by DDL
            // events, so a source migrated while nothing was streaming leaves
            // the durable store and the fresh probe disagreeing with no
            // history row to bridge them. The caller is recopying the table
            // wholesale, so the data carries no information worth keeping:
            // rebuild the store around the source's current shape instead of
            // refusing forever.
            pintail_store::stop_merges_under(&directory);
            std::fs::remove_dir_all(&directory).map_err(display)?;
            pintail_store::publish_changes_under(&directory);
            let version = match history.last() {
                None => 1,
                Some(record) => {
                    let stored: Vec<pintail_probe::SourceColumn> =
                        serde_json::from_str(&record.columns_json).map_err(display)?;
                    let mut previous = source.clone();
                    previous.columns = stored;
                    // Stable-ID continuity is a property of LIVE evolution;
                    // this store was just deleted, so a column whose physical
                    // type changed (which stabilize rightly refuses to adopt
                    // in place) simply takes a fresh identity - refusing here
                    // left "column X changed physical type" looping forever
                    // on the exact path that exists to repair it.
                    if let Ok(adopted) =
                        pintail_probe::stabilize_source_table(&previous, source.clone())
                    {
                        source.columns = adopted.columns;
                    }
                    let version = record
                        .version
                        .checked_add(1)
                        .ok_or_else(|| "table schema version exceeds UInt32".to_owned())?;
                    let columns_json = serde_json::to_string(&source.columns).map_err(display)?;
                    metadata
                        .record_schema_history(
                            database_id,
                            &source.name,
                            version,
                            None,
                            &columns_json,
                            &Utc::now().to_rfc3339(),
                        )
                        .map_err(display)?;
                    version
                }
            };
            TableStore::open(
                directory,
                source.table_schema_with_version(version).map_err(display)?,
                StoreOptions::default(),
            )
            .map_err(display)
        }
        other => other,
    };
    // A copy empties the store first, so only a reconcile meets its rows.
    if copy.is_none()
        && let Ok(store) = &opened
    {
        store
            .check_key_order(&pintail_cdc::key_column_ids(source))
            .map_err(|error| {
                format!(
                    "{}: {error}. Resync the table instead of reconciling it.",
                    source.name
                )
            })?;
    }
    // The copy about to run fills this shape; recording it as the first
    // generation keeps a later re-probe from redefining it (see
    // `freeze_first_generation`).
    if history.is_empty() && opened.is_ok() {
        pintail_cdc::freeze_first_generation(metadata, database_id, source).map_err(display)?;
    }
    // Anything recorded before the copy describes the table as it was. The
    // copy's own default is read once it is done (see
    // `record_copied_defaults`).
    if opened.is_ok() && copy.is_some() {
        metadata
            .forget_generation_marks(database_id, &source.name)
            .map_err(display)?;
    }
    opened
}

/// A table about to be copied, as opposed to one reconciled in place.
#[derive(Clone, Copy)]
pub(crate) struct TableCopy;

/// Records each copied table's default character set, read after its copy
/// so that it is never older than the position the copy reflects.
pub(crate) async fn record_copied_defaults(
    pool: &mysql_async::Pool,
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    database: &str,
    tables: impl IntoIterator<Item = &str>,
) -> Result<(), String> {
    for table in tables {
        pintail_cdc::record_table_charset(pool, metadata, database_id, database, table)
            .await
            .map_err(display)?;
    }
    Ok(())
}

fn open_store_with_history(
    metadata: &mut pintail_meta::MetaStore,
    database_id: &str,
    source: &mut pintail_probe::SourceTable,
    directory: std::path::PathBuf,
    history: &[pintail_meta::SchemaHistoryRecord],
    copying: bool,
) -> Result<pintail_store::TableStore, String> {
    let Some(record) = history.last() else {
        return TableStore::open(
            directory,
            source.table_schema_with_version(1).map_err(display)?,
            StoreOptions::default(),
        )
        .map_err(display);
    };
    let stored: Vec<pintail_probe::SourceColumn> =
        serde_json::from_str(&record.columns_json).map_err(display)?;
    if columns_equivalent(&stored, &source.columns) {
        source.columns = stored;
        return TableStore::open(
            directory,
            source
                .table_schema_with_version(record.version)
                .map_err(display)?,
            StoreOptions::default(),
        )
        .map_err(display);
    }
    // A table reconciled in place keeps the stream's position: its backlog
    // was written under the shape the history holds, and a new generation
    // here would have the stream read it under the source's later one.
    if !copying {
        return Err(format!(
            "{} no longer has the shape the stream holds for it: a schema change the \
             stream has not read yet. Resync the table instead of reconciling it.",
            source.name
        ));
    }
    // The source's schema moved while nothing was streaming - a migration
    // during downtime, or DDL whose binlog was purged before it replayed.
    // The history's shape can no longer read the source (its SELECT dies on
    // the source's own "Unknown column"), and since every retry read the
    // same stale history, the copy stayed impossible until someone deleted
    // the mirror. The probe in hand describes the source as it IS, so adopt
    // it as the next schema version and let the copy rewrite every row.
    let mut previous = source.clone();
    previous.columns = stored;
    let adopted = pintail_probe::stabilize_source_table(&previous, source.clone())?;
    let version = record
        .version
        .checked_add(1)
        .ok_or_else(|| "table schema version exceeds UInt32".to_owned())?;
    let mut store = TableStore::open(
        directory,
        previous
            .table_schema_with_version(record.version)
            .map_err(display)?,
        StoreOptions::default(),
    )
    .map_err(display)?;
    pintail_cdc::evolve_tracked_schema(
        metadata,
        database_id,
        &source.name,
        &mut store,
        &adopted.columns,
        adopted
            .table_schema_with_version(version)
            .map_err(display)?,
        None,
    )
    .map_err(display)?
    .map_err(display)?;
    source.columns = adopted.columns;
    Ok(store)
}

/// Same table shape, ignoring the stable IDs the probe cannot know.
fn columns_equivalent(
    stored: &[pintail_probe::SourceColumn],
    fresh: &[pintail_probe::SourceColumn],
) -> bool {
    stored.len() == fresh.len()
        && stored.iter().zip(fresh).all(|(left, right)| {
            // Every probed field but the stable ID and the fill the mirror
            // keeps for itself: a copy that kept a stored description the
            // source no longer has - a character set, a generated
            // expression, AUTO_INCREMENT, a default - was judged against
            // it by the next statement and copied again, every time.
            let comparable = |column: &pintail_probe::SourceColumn| {
                let mut column = column.clone();
                column.id = 0;
                column.absent_fill = None;
                column
            };
            comparable(left) == comparable(right)
        })
}

fn copied_names<'a>(
    targets: &'a [SnapshotTarget],
    failed: &'a [pintail_snapshot::TableSnapshotFailure],
) -> impl Iterator<Item = &'a str> + 'a {
    targets
        .iter()
        .map(|target| target.source().name.as_str())
        .filter(|name| !failed.iter().any(|failure| failure.table == *name))
}

pub(crate) fn table_directory(root: &FsPath, table: &str) -> PathBuf {
    pintail_store::table_directory(root, table)
}

fn duration_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn display(error: impl std::fmt::Display) -> String {
    // Alternate form: an `anyhow` chain prints every cause, so "failed to
    // create private metadata database" arrives with the OS error behind it.
    format!("{error:#}")
}

#[cfg(test)]
mod tests {
    use super::{fence_table_after_copy, has_handed_off, summarize_names};
    use pintail_meta::{CopyMark, MetaStore};
    use pintail_snapshot::SnapshotPosition;

    /// A copy under a new spelling is the same table's where the source has
    /// one name for both, and takes the place of a retired one elsewhere. It
    /// leaves one row, under the name the source has, and one directory.
    #[test]
    fn a_copy_takes_the_row_and_the_files_of_the_other_spelling() {
        const NOW: &str = "2026-12-22T00:00:00Z";
        for (setting, retired, names) in [
            ("0", true, vec!["report"]),
            ("0", false, vec!["Report"]),
            ("1", true, vec!["report"]),
            ("2", false, vec!["report"]),
        ] {
            let directory = tempfile::tempdir().expect("directory");
            let path = directory.path().join("meta.db");
            let mut metadata = MetaStore::open(&path).expect("open");
            metadata
                .upsert_database("db", "shop", b"unused", NOW)
                .expect("database");
            let probe = format!(r#"{{"variables":{{"lower_case_table_names":"{setting}"}}}}"#);
            metadata
                .update_database_probe("db", &probe, "cdc", NOW)
                .expect("probe");
            metadata
                .upsert_snapshot_table("db", "Report", Some("[\"id\"]"), None)
                .expect("table");
            if retired {
                metadata
                    .mark_table_orphaned("db", "Report", "DROP TABLE Report", NOW)
                    .expect("retire");
            }
            let files = super::table_directory(directory.path(), "Report");
            std::fs::create_dir_all(&files).expect("files");
            std::fs::write(files.join("rows"), "of the table before").expect("rows");
            let mut source: pintail_probe::SourceTable =
                serde_json::from_value(serde_json::json!({
                    "name": "report", "engine": "InnoDB", "estimated_rows": 1,
                    "columns": [], "unique_keys": [], "requires_reconciliation": false,
                    "key": {"mode": "primary", "index_name": "PRIMARY", "columns": ["id"]},
                    "foreign_keys": [], "warnings": [],
                }))
                .expect("source");
            let new = super::table_directory(directory.path(), "report");
            // Without columns the store itself does not open: that is after.
            let _ = super::open_tracked_store(
                &mut metadata,
                "db",
                &mut source,
                new,
                true,
                Some(super::TableCopy),
            );
            let rows = metadata.tables("db").expect("rows").into_iter();
            let rows = rows.map(|row| row.name).collect::<Vec<_>>();
            assert_eq!(rows, names, "{setting} {retired}");
            assert_eq!(files.join("rows").exists(), names == ["Report"]);
        }
    }

    fn fence(metadata: &MetaStore) -> Option<String> {
        metadata
            .setting(&pintail_cdc::snapshot_fence_key("db-1", "orders"))
            .expect("setting")
    }

    fn int_column(name: &str) -> pintail_probe::SourceColumn {
        pintail_probe::SourceColumn {
            id: 2,
            name: name.to_owned(),
            mysql_data_type: "int".to_owned(),
            mysql_column_type: "int".to_owned(),
            pintail_type: pintail_types::DataType::Int32,
            nullable: true,
            character_set: None,
            collation: None,
            generated_stored: false,
            generation_expression: String::new(),
            generation_captured: true,
            extra: String::new(),
            auto_increment: false,
            default_value: None,
            default_generated: false,
            ordinal: 2,
            absent_fill: None,
        }
    }

    /// A full copy and an operator's probe both miss a dropped table. The
    /// copy's position is past the `DROP`, so the stream never reads it.
    #[test]
    fn a_probe_beside_a_full_copy_keeps_no_table_the_copy_retires() {
        const NOW: &str = "2026-12-22T00:00:00Z";
        let found = |tables: &[&str]| -> pintail_probe::ProbeReport {
            let table = |name: &&str| {
                serde_json::json!({
                    "name": name, "engine": "InnoDB", "estimated_rows": 1, "columns": [],
                    "key": {"mode": "primary", "index_name": "PRIMARY", "columns": ["id"]},
                    "unique_keys": [], "requires_reconciliation": false, "foreign_keys": [],
                    "warnings": [],
                })
            };
            serde_json::from_value(serde_json::json!({
                "database": "shop",
                "server": {"version": "8.4.0", "version_comment": "test", "flavor": "mysql"},
                "variables": {}, "grants": [],
                "capabilities": {
                    "log_bin": true, "row_binlog": true, "full_row_image": true,
                    "full_row_metadata": true, "replication_grants": true,
                    "global_read_lock": true, "gtid_available": true,
                    "recommended_mode": "cdc", "reasons": [],
                },
                "tables": tables.iter().map(table).collect::<Vec<_>>(), "warnings": [],
            }))
            .expect("report")
        };
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("meta.db");
        let metadata = MetaStore::open(&path).expect("open");
        metadata
            .upsert_database("db", "shop", b"unused", NOW)
            .expect("database");
        for round in 0..300 {
            for name in ["stays", "dropped"] {
                metadata.remove_table("db", name).expect("start over");
                metadata
                    .upsert_snapshot_table("db", name, Some("[\"id\"]"), None)
                    .expect("table");
                metadata.complete_snapshot_table("db", name).expect("whole");
            }
            let before = serde_json::to_string(&found(&["stays", "dropped"])).expect("json");
            metadata
                .update_database_probe("db", &before, "cdc", NOW)
                .expect("stored");
            // Either can have begun first, and either can be stored first.
            let begun = || pintail_cdc::ProbeStart::now(&metadata, "db").expect("begun");
            let (first, second) = (begun(), begun());
            let (first, second) = (
                first.found(found(&["stays"])),
                second.found(found(&["stays"])),
            );
            let (copy, probe) = if round % 2 == 0 {
                (first, second)
            } else {
                (second, first)
            };
            let together = std::sync::Barrier::new(2);
            std::thread::scope(|threads| {
                threads.spawn(|| {
                    let metadata = MetaStore::open(&path).expect("open");
                    together.wait();
                    super::store_copys_probe(&metadata, "db", &copy, false).expect("the copy's");
                });
                threads.spawn(|| {
                    let metadata = MetaStore::open(&path).expect("open");
                    together.wait();
                    let none = pintail_cdc::Own::None;
                    pintail_cdc::store_live_probe(&metadata, "db", &probe, none).expect("store");
                });
            });
            let database = metadata.database("db").expect("read").expect("database");
            let stored = database.probe_json.expect("stored");
            assert!(!stored.contains("dropped"), "round {round}");
        }
    }

    #[test]
    fn a_column_renamed_only_in_letter_case_is_a_different_shape() {
        // Polling compares names exactly; a copy that called these the same
        // kept the old name, and the next poll flagged the table again.
        assert!(!super::columns_equivalent(
            &[int_column("Total")],
            &[int_column("total")]
        ));
        let mut moved = int_column("total");
        moved.id = 9;
        assert!(super::columns_equivalent(&[int_column("total")], &[moved]));
    }

    #[test]
    fn a_copied_table_is_fenced_at_the_position_its_copy_reflects() {
        let directory = tempfile::tempdir().expect("metadata directory");
        let metadata = MetaStore::open(&directory.path().join("pintail-meta.db")).expect("open");
        fence_table_after_copy(
            &metadata,
            "db-1",
            "Orders",
            &SnapshotPosition::FilePosition {
                file: "mysql-bin.000012".to_owned(),
                position: 4_096,
            },
            true,
        )
        .expect("fenced");
        assert_eq!(fence(&metadata).as_deref(), Some("mysql-bin.000012:4096"));
        fence_table_after_copy(
            &metadata,
            "db-1",
            "orders",
            &SnapshotPosition::Gtid {
                set: "aaaa:1-9".to_owned(),
                file: Some("mysql-bin.000013".to_owned()),
                position: Some(8),
            },
            true,
        )
        .expect("fenced again");
        assert_eq!(fence(&metadata).as_deref(), Some("mysql-bin.000013:8"));
    }

    #[test]
    fn a_copy_that_keeps_failing_is_tried_less_and_less_often() {
        use super::{
            Duration, copy_has_to_wait, forget_failed_copies, source_is_back, table_copy_failed,
            table_copy_landed,
        };

        let gaps = [1, 2, 3, 5, 6, 40].map(|failures| super::copy_retry_gap(failures).as_secs());
        assert_eq!(gaps, [15, 30, 60, 240, 300, 300]);

        let id = "db_gaps";
        table_copy_failed(id, "Notes", Duration::from_secs(60), false);
        assert!(copy_has_to_wait(id, "notes"));
        assert!(!copy_has_to_wait(id, "other") && !copy_has_to_wait(id, ""));
        source_is_back(id);
        assert!(copy_has_to_wait(id, "notes"), "it was not the source");
        for _ in 0..5 {
            table_copy_failed(id, "quick", Duration::ZERO, true);
        }
        let gap = || super::failed_copies()[&(id.to_owned(), "quick".to_owned())].gap;
        assert_eq!(gap().as_secs(), 240);
        source_is_back(id);
        assert_eq!(gap().as_secs(), 15, "however little it cost");
        table_copy_landed(id, "quick");
        assert!(!copy_has_to_wait(id, "quick"));
        super::full_copy_failed(id);
        assert!(copy_has_to_wait(id, ""));
        forget_failed_copies(id);
        assert!(!copy_has_to_wait(id, ""), "an operator acted");
    }

    #[test]
    fn the_status_of_a_paused_table_says_how_long_that_lasts() {
        let directory = tempfile::tempdir().expect("metadata directory");
        let metadata = MetaStore::open(&directory.path().join("pintail-meta.db")).expect("open");
        metadata
            .upsert_database("db-1", "app", b"mysql://source", "2026-12-25T00:00:00Z")
            .expect("register database");
        for name in ["held", "moving"] {
            metadata
                .upsert_snapshot_table("db-1", name, None, None)
                .expect("table");
        }
        metadata.pause_table("db-1", "held").expect("pause");
        let said = |metadata: &MetaStore| {
            let tables = metadata.tables("db-1").expect("tables").into_iter();
            tables
                .map(|table| {
                    let status = super::table_snapshot_status(metadata, table, None);
                    let status = status.unwrap_or_else(|_| panic!("a status"));
                    serde_json::to_value(status).expect("JSON")["paused"].clone()
                })
                .collect::<Vec<_>>()
        };
        let statuses = said(&metadata);
        let held = statuses[0].as_str().expect("held");
        assert!(held.contains("stays when the table is dropped and created again"));
        assert!(statuses[1].is_null());
        metadata.resume_table("db-1", "held").expect("resume");
        assert!(said(&metadata)[0].is_null());
    }

    #[test]
    fn a_cdc_copy_without_a_position_is_refused_and_a_polling_copy_is_not() {
        let directory = tempfile::tempdir().expect("metadata directory");
        let metadata = MetaStore::open(&directory.path().join("pintail-meta.db")).expect("open");
        let unplaced = SnapshotPosition::Gtid {
            set: "aaaa:1-9".to_owned(),
            file: None,
            position: None,
        };
        let refused = fence_table_after_copy(&metadata, "db-1", "orders", &unplaced, true)
            .expect_err("a CDC table cannot be fenced without a position");
        assert!(refused.contains("cannot be fenced"), "{refused}");
        // One the copy could mark by the names of the transactions is.
        let mark = pintail_meta::SnapshotFence {
            file: String::new(),
            position: 0,
            gtid_set: Some("aaaa:1-9".to_owned()),
        };
        metadata
            .set_copy_mark(CopyMark::Holds, "db-1", "items", &mark)
            .expect("mark");
        fence_table_after_copy(&metadata, "db-1", "Items", &unplaced, true).expect("fenced");
        let kept = metadata.copy_mark(CopyMark::Holds, "db-1", "items");
        assert_eq!(kept.expect("read"), Some(mark));
        fence_table_after_copy(
            &metadata,
            "db-1",
            "orders",
            &SnapshotPosition::Unavailable,
            false,
        )
        .expect("a polling database has no stream to fence against");
        assert_eq!(fence(&metadata), None);
    }

    #[test]
    fn an_interrupted_first_copy_has_not_handed_off() {
        let directory = tempfile::tempdir().expect("metadata directory");
        let metadata = MetaStore::open(&directory.path().join("pintail-meta.db")).expect("open");
        metadata
            .upsert_database("db-1", "app", b"mysql://source", "2026-07-30T00:00:00Z")
            .expect("register database");
        metadata
            .update_database_probe("db-1", "{}", "cdc", "2026-07-30T00:00:01Z")
            .expect("probe");
        let database = |metadata: &MetaStore| {
            metadata
                .database("db-1")
                .expect("read database")
                .expect("database")
        };
        // The first copy persists its position before any table is done.
        metadata
            .insert_snapshot_checkpoint_if_absent(
                "db-1",
                "filepos",
                None,
                Some("mysql-bin.000001"),
                Some(4),
                "2026-07-30T00:00:02Z",
            )
            .expect("checkpoint");
        assert!(
            !has_handed_off(&metadata, &database(&metadata)).expect("judged"),
            "a checkpoint captured by an unfinished first copy is not a handoff"
        );
        metadata
            .set_database_replication_state("db-1", "cdc", "2026-07-30T00:00:03Z")
            .expect("handoff");
        assert!(has_handed_off(&metadata, &database(&metadata)).expect("judged"));
    }

    /// A table reconciled while the stream has not read a schema change
    /// must not take the source's new declarations: the rows still in the
    /// stream's backlog were written under the old ones.
    #[test]
    fn a_reconcile_does_not_adopt_a_change_the_stream_has_not_read() {
        use pintail_probe::{DeclaredColumn, SourceKey, SourceTable, declared_column};
        let directory = tempfile::tempdir().expect("metadata directory");
        let mut metadata =
            MetaStore::open(&directory.path().join("pintail-meta.db")).expect("open");
        metadata
            .upsert_database("db-1", "app", b"mysql://source", "2026-12-22T00:00:00Z")
            .expect("register database");
        metadata
            .begin_local_table("db-1", "notes", "[\"id\"]")
            .expect("register table");
        let column = |ordinal, name, data_type, column_type, collation| {
            let mut column = declared_column(&DeclaredColumn {
                ordinal,
                name,
                data_type,
                column_type,
                numeric_precision: None,
                numeric_scale: None,
                datetime_precision: None,
                nullable: ordinal != 1,
                collation,
            })
            .expect("declared column");
            column.id = ordinal;
            column
        };
        let table = |collation| SourceTable {
            name: "notes".to_owned(),
            engine: Some("InnoDB".to_owned()),
            estimated_rows: Some(1),
            rows_are_exact: false,
            columns: vec![
                column(1, "id", "bigint", "bigint", None),
                column(2, "c", "varchar", "varchar(20)", Some(collation)),
            ],
            key: SourceKey {
                mode: pintail_types::KeyMode::Primary,
                index_name: Some("PRIMARY".to_owned()),
                columns: vec!["id".to_owned()],
            },
            unique_keys: Vec::new(),
            requires_reconciliation: false,
            foreign_keys: Vec::new(),
            secondary_indexes: Vec::new(),
            warnings: Vec::new(),
            source_column_count: 2,
        };
        let tracked = table("utf8mb4_0900_ai_ci");
        metadata
            .record_schema_history(
                "db-1",
                "notes",
                1,
                None,
                &serde_json::to_string(&tracked.columns).expect("columns"),
                "2026-12-22T00:00:01Z",
            )
            .expect("history");
        let store_directory = directory.path().join("notes");
        drop(
            pintail_store::TableStore::open(
                &store_directory,
                tracked.table_schema_with_version(1).expect("schema"),
                pintail_store::StoreOptions::default(),
            )
            .expect("store"),
        );
        // The source has since moved the column to latin1; the stream has
        // not read that statement yet.
        let mut probed = table("latin1_swedish_ci");
        let opened = super::open_tracked_store(
            &mut metadata,
            "db-1",
            &mut probed,
            store_directory,
            false,
            None,
        );
        assert!(
            opened.is_err(),
            "a reconcile adopted a declaration the stream has not reached"
        );
    }

    #[test]
    fn long_name_lists_are_summarized() {
        assert_eq!(summarize_names(["a", "b"].into_iter()), "a, b");
        let many = (0..15).map(|index| format!("t{index}")).collect::<Vec<_>>();
        assert_eq!(
            summarize_names(many.iter().map(String::as_str)),
            "t0, t1, t2, t3, t4, t5, t6, t7, t8, t9, t10, t11 and 3 more"
        );
    }
}

/// The job-slot behaviour behind Reset mirror, Resnapshot and adding
/// tables: none of them may lose the slot to the supervisor for good.
#[cfg(test)]
mod operator_admission_tests {
    use std::{
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU32, Ordering},
        },
        time::{Duration, Instant},
    };

    use axum::http::StatusCode;

    use super::resume_owed_copy;
    use crate::{ApiState, state::Preempt, test_support::Node};

    /// Tracks one table with a file in its store, and returns the store.
    fn seed(node: &Node, database_id: &str) -> PathBuf {
        node.metadata()
            .upsert_snapshot_table(database_id, "orders", None, None)
            .expect("tracked table");
        let store = node
            .state
            .data_dir()
            .expect("data directory")
            .join("databases")
            .join(database_id)
            .join("tables")
            .join("orders");
        std::fs::create_dir_all(&store).expect("store directory");
        std::fs::write(store.join("part"), b"rows").expect("store file");
        store
    }

    /// A supervisor whose cycles follow one another with no gap: each takes
    /// the slot the moment the last one lets go.
    struct TightCycles {
        done: Arc<AtomicBool>,
        cycles: Arc<AtomicU32>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl TightCycles {
        fn start(state: &ApiState, database_id: &str) -> Self {
            let done = Arc::new(AtomicBool::new(false));
            let cycles = Arc::new(AtomicU32::new(0));
            let (state, id) = (state.clone(), database_id.to_owned());
            let (thread_done, thread_cycles) = (Arc::clone(&done), Arc::clone(&cycles));
            let thread = std::thread::spawn(move || {
                while !thread_done.load(Ordering::Acquire) {
                    if let Ok(claim) = state.acquire_job(&id) {
                        thread_cycles.fetch_add(1, Ordering::AcqRel);
                        std::thread::sleep(Duration::from_millis(40));
                        drop(claim);
                    } else {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            });
            let cycles_seen = Arc::clone(&cycles);
            let started = Instant::now();
            while cycles_seen.load(Ordering::Acquire) < 3 {
                assert!(started.elapsed() < Duration::from_secs(10), "no cycle ran");
                std::thread::sleep(Duration::from_millis(5));
            }
            Self {
                done,
                cycles,
                thread: Some(thread),
            }
        }
    }

    impl Drop for TightCycles {
        fn drop(&mut self) {
            self.done.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Holds the slot as a job that never finishes by itself and only lets
    /// go when it is cancelled: a cycle on a source that stopped answering,
    /// or a copy with hours left.
    fn hold_until_cancelled(state: &ApiState, database_id: &str, operator: bool) {
        let (state, id) = (state.clone(), database_id.to_owned());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let claim = if operator {
                runtime
                    .block_on(state.acquire_operator_job(&id, "a full snapshot", Preempt::Yield))
                    .expect("operator claim")
            } else {
                state.acquire_job(&id).expect("cycle claim")
            };
            ready_tx.send(()).expect("ready");
            let held = claim.signal().until_cancelled(std::future::pending::<()>());
            runtime.block_on(held);
        });
        ready_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the holder claimed the slot");
    }

    async fn wait_until_not_snapshotting(state: &ApiState, database_id: &str) {
        let started = Instant::now();
        while state
            .job_holder(database_id)
            .is_some_and(|(claim, _)| claim == "a full snapshot")
        {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "the snapshot against an unreachable source never ended"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn reset_and_resnapshot_are_admitted_while_cycles_retake_the_slot() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        let store = seed(&node, &id);
        let cycles = TightCycles::start(&node.state, &id);

        let asked = Instant::now();
        let (status, body) = node
            .call(
                "POST",
                &format!("/api/databases/{id}/snapshot"),
                Some(&node.admin),
                Some(r#"{"force":true}"#),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert!(
            asked.elapsed() < Duration::from_secs(3),
            "the resnapshot waited {:?} behind 40ms cycles",
            asked.elapsed()
        );
        wait_until_not_snapshotting(&node.state, &id).await;

        let asked = Instant::now();
        let (status, body) = node
            .call(
                "POST",
                &format!("/api/databases/{id}/reset"),
                Some(&node.admin),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert!(
            asked.elapsed() < Duration::from_secs(3),
            "the reset waited {:?} behind 40ms cycles",
            asked.elapsed()
        );
        assert!(node.metadata().tables(&id).expect("tables").is_empty());
        assert!(!store.exists(), "the store outlived the reset");
        assert!(cycles.cycles.load(Ordering::Acquire) >= 3);
    }

    #[tokio::test]
    async fn reset_cancels_a_cycle_that_never_ends() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        seed(&node, &id);
        hold_until_cancelled(&node.state, &id, false);

        let asked = Instant::now();
        let (status, body) = node
            .call(
                "POST",
                &format!("/api/databases/{id}/reset"),
                Some(&node.admin),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert!(
            asked.elapsed() < Duration::from_secs(10),
            "{:?}",
            asked.elapsed()
        );
        assert!(node.metadata().tables(&id).expect("tables").is_empty());
    }

    #[tokio::test]
    async fn a_running_snapshot_refuses_a_second_one_by_name_and_yields_to_a_reset() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        seed(&node, &id);
        hold_until_cancelled(&node.state, &id, true);

        let (status, body) = node
            .call(
                "POST",
                &format!("/api/databases/{id}/snapshot"),
                Some(&node.admin),
                Some(r#"{"force":true}"#),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let refusal = body["error"].as_str().expect("refusal");
        assert!(
            refusal.starts_with("a full snapshot has been running for")
                && refusal.contains("job slot"),
            "{refusal}"
        );
        assert_eq!(node.metadata().tables(&id).expect("tables").len(), 1);

        let (status, body) = node
            .call(
                "POST",
                &format!("/api/databases/{id}/reset"),
                Some(&node.admin),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert!(node.metadata().tables(&id).expect("tables").is_empty());
    }

    #[tokio::test]
    async fn a_reset_that_cannot_copy_stays_owed_and_is_resumed() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        seed(&node, &id);
        let (status, body) = node
            .call(
                "POST",
                &format!("/api/databases/{id}/reset"),
                Some(&node.admin),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        // The source in the stored connection does not exist, so the copy
        // fails; the reset must not be forgotten with it.
        wait_until_not_snapshotting(&node.state, &id).await;
        assert!(node.metadata().reset_pending(&id).expect("mark"));
        let database = node.metadata().database(&id).expect("read").expect("row");
        assert!(resume_owed_copy(&node.state, &database));
        wait_until_not_snapshotting(&node.state, &id).await;
        assert!(node.metadata().reset_pending(&id).expect("mark"));
    }

    #[tokio::test]
    async fn a_reset_stopped_after_its_control_plane_wipe_is_finished_by_the_supervisor() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        let store = seed(&node, &id);
        // What a process killed between the two halves of the wipe leaves.
        node.metadata()
            .reset_database_replication(&id, "2026-01-01T00:00:00Z")
            .expect("control-plane wipe");
        assert!(store.exists());

        let database = node.metadata().database(&id).expect("read").expect("row");
        assert!(resume_owed_copy(&node.state, &database));
        assert!(!store.exists(), "the untracked store survived the resume");
        wait_until_not_snapshotting(&node.state, &id).await;
        // A database with nothing owed is left to the ordinary cycle.
        node.metadata().finish_database_reset(&id).expect("clear");
        let now = "2026-01-01T00:00:01Z";
        node.metadata()
            .insert_snapshot_checkpoint_if_absent(&id, "polling", None, None, None, now)
            .expect("the copy's position");
        assert!(!resume_owed_copy(&node.state, &database));
    }

    #[tokio::test]
    async fn reset_refusals_change_nothing() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        let store = seed(&node, &id);
        let path = format!("/api/databases/{id}/reset");
        let intact = |why: &str| {
            assert_eq!(
                node.metadata().tables(&id).expect("tables").len(),
                1,
                "{why}"
            );
            assert!(store.exists(), "{why}");
            assert!(!node.metadata().reset_pending(&id).expect("mark"), "{why}");
            assert!(node.state.job_holder(&id).is_none(), "{why}");
        };

        let (status, _) = node.call("POST", &path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        intact("anonymous");

        let (_, viewer) = node.member(&node.first_workspace, "viewer");
        let (status, _) = node.call("POST", &path, Some(&viewer), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        intact("viewer");

        // Another workspace's administrator must not learn the database
        // exists, let alone clear it.
        let (_, outsider) = node.workspace(&node.admin, "Second").await;
        let (status, body) = node.call("POST", &path, Some(&outsider), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        intact("another workspace");

        let (_, secret) = node.api_key(&node.admin, &id).await;
        let (status, _) = node.call("POST", &path, Some(&secret), None).await;
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED),
            "{status}"
        );
        intact("API key");

        let (status, body) = node
            .call(
                "POST",
                &format!("/api/databases/{id}/mode"),
                Some(&node.admin),
                Some(r#"{"mode":"paused"}"#),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = node.call("POST", &path, Some(&node.admin), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "resume the database before resetting it");
        intact("paused");
    }
}
