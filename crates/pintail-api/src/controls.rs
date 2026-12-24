use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::Utc;
use mysql_async::Pool;
use pintail_meta::DatabaseRecord;
use pintail_poll::{
    CdcReconcileScope, PollOptions, PollTarget, run_cdc_reconciliation, run_poll_cycle,
};
use pintail_probe::ProbeReport;
use pintail_snapshot::{SnapshotOptions, SnapshotTarget};
use pintail_types::asked_for;
use serde::Serialize;

use crate::{
    ApiState, audit,
    auth::AuthPrincipal,
    error::ApiError,
    events::ApiEvent,
    snapshot,
    state::{JobClaim, caught, panic_point, run_job, spawn_job},
};

#[derive(Serialize)]
pub(crate) struct AcceptedReconcile {
    run_id: String,
    state: &'static str,
    table: String,
}

/// Recopies one table from the source, leaving the rest of the database
/// replicating.
///
/// This used to resnapshot the whole database, on the grounds that a snapshot
/// handoff checkpoint belongs to the database rather than a table - true, but
/// it is not the only way to stop older binlog events overwriting freshly
/// copied rows. The stream already skips events at or before a per-table
/// snapshot fence, which is how a table auto-included mid-stream is made safe,
/// and recording that fence here buys the same protection for one table
/// without stopping the other tables' replication or re-copying them.
///
/// The fence must come from the position captured under THIS snapshot's read
/// lock, not the database's preserved handoff position, which sits behind the
/// data actually copied.
pub(crate) async fn resync(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path((database_id, table_name)): Path<(String, String)>,
) -> Result<(StatusCode, Json<AcceptedReconcile>), ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    // As the catalog spells it: everything below is recorded by name.
    let table_name = require_table(&state, &database_id, &table_name)?;
    state.require_replicated(&database_id, "a table resnapshot")?;
    state.require_current_source(&database_id, "a table resnapshot")?;
    let claim = state
        .acquire_operator_job(
            &database_id,
            "a table resnapshot",
            crate::state::Preempt::Yield,
        )
        .await?;

    let run_id = crate::state::random_identifier("run_", 16);
    let metadata = state.metadata()?;
    metadata
        .start_sync_run(
            &run_id,
            &database_id,
            Some(&table_name),
            "resnapshot",
            &Utc::now().to_rfc3339(),
        )
        .map_err(ApiError::internal)?;
    drop(metadata);

    let job_state = state.clone();
    let job_database_id = database_id.clone();
    let job_table_name = table_name.clone();
    let job_run_id = run_id.clone();
    if let Err((error, _claim)) = spawn_job("resnapshot", claim, move |claim| {
        run_claimed_resnapshot(
            &claim,
            &job_state,
            &job_database_id,
            &job_table_name,
            &job_run_id,
        );
    }) {
        let message = format!("could not start resnapshot worker: {error}");
        finish_table_resnapshot(
            &state,
            &database_id,
            &table_name,
            &run_id,
            Err(CopyFailure {
                message: message.clone(),
                unbegun: Some(Unbegun::Owed),
                ..CopyFailure::default()
            }),
            0,
        );
        return Err(ApiError::unavailable(message));
    }

    audit::record(
        &state,
        &principal,
        "resnapshot.table",
        Some(("database", &database_id)),
        Some(serde_json::json!({"table": table_name.clone()})),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(AcceptedReconcile {
            run_id,
            state: "snapshotting",
            table: table_name,
        }),
    ))
}

/// One auto-resync attempt per table per five minutes for the same cause: a
/// source that keeps re-quarantining a table the same way (invisible DDL
/// arriving continuously) must not turn the repair into a resnapshot storm.
/// Each entry keeps the quarantine reason the attempt answered; a table
/// quarantined again for a different reason - the next DDL of a migration -
/// is new work, and waiting five minutes left it unreadable meanwhile.
type Cooldown = HashMap<(String, String), (Instant, Option<String>)>;

fn auto_resync_cooldown() -> &'static Mutex<Cooldown> {
    static COOLDOWN: OnceLock<Mutex<Cooldown>> = OnceLock::new();
    COOLDOWN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether the source's last probe knows `name`.
fn probed(report: &ProbeReport, name: &str) -> bool {
    report
        .tables
        .iter()
        .any(|table| report.names().same(&table.name, name))
}

fn auto_resync_candidate(
    metadata: &pintail_meta::MetaStore,
    database: &DatabaseRecord,
) -> Option<String> {
    let database_id = &database.id;
    let mut quarantined = metadata
        .tables_needing_auto_resync_under(database_id, database.keyless_policy == "auto_resync")
        .ok()?
        .into_iter()
        .collect::<Vec<_>>();
    // One is copied at a time: never tried first, then tried longest ago, so
    // that no table takes every turn, whatever it waits for. Among equals
    // an interrupted copy goes first, and then a name the last probe knows: a
    // probe may retire an old name after RENAME/DROP, whose quarantine record
    // stays visible. A name it does not know is still repaired - a table
    // created since that probe, whose CREATE could not be read, is otherwise
    // never copied. The repair probes the source afresh and records a table
    // that is really gone as such.
    let report = database
        .probe_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<ProbeReport>(json).ok());
    let is_known = |name: &str| report.as_ref().is_none_or(|report| probed(report, name));
    let is_pending = |name: &str| {
        metadata
            .table_copy_pending(database_id, name)
            .unwrap_or(false)
    };
    // A failed copy makes the next one wait only while it is still owed. The
    // stream copies a new table itself, and one made again under the name of
    // a table whose copy had failed does not inherit that wait.
    quarantined.retain(|name| {
        if matches!(metadata.table_copy_pending(database_id, name), Ok(false)) {
            snapshot::table_copy_landed(database_id, name);
        }
        !snapshot::copy_has_to_wait(database_id, name)
    });
    let mut tried = auto_resync_cooldown()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Expired entries leave on every pass, including entries for dropped
    // tables and deleted databases - the map is process-lifetime and must not
    // grow monotonically.
    tried.retain(|_, (stamped, _)| stamped.elapsed() < Duration::from_secs(300));
    let last_try = |name: &str| tried.get(&(database_id.to_owned(), name.to_owned()));
    // One that was copied and set aside again for the same reason rests, and
    // the others go on meanwhile. A failed copy is unfinished work, not
    // repeated source drift: it resumes at supervisor cadence, including under
    // keyless quarantine. A keyless table reaches here only under the
    // auto_resync policy, and each quarantine is a new source change the
    // operator chose to have repaired, so it is repaired at cadence too - but
    // only while the source still has it.
    quarantined.retain(|name| {
        let same_cause = last_try(name).is_some_and(|(_, answered)| {
            *answered == table_last_error(metadata, database_id, name)
        });
        !same_cause
            || is_pending(name)
            || (is_known(name) && table_is_keyless(metadata, database_id, name))
    });
    quarantined.sort_by_cached_key(|name| {
        let copied = last_try(name).map(|(stamped, _)| *stamped);
        let tried = copied.max(snapshot::last_copy_failure(database_id, name));
        (tried, !is_pending(name), !is_known(name))
    });
    drop(tried);
    quarantined.into_iter().next()
}

/// Why the control plane last flagged `table_name`, if it recorded a reason.
fn table_last_error(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    table_name: &str,
) -> Option<String> {
    metadata.table(database_id, table_name).ok()??.last_error
}

/// Whether the control plane records `table_name` with no source key.
fn table_is_keyless(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    table_name: &str,
) -> bool {
    metadata
        .table(database_id, table_name)
        .ok()
        .flatten()
        .is_some_and(|table| {
            table
                .primary_key_json
                .as_deref()
                .is_none_or(|key| key == "[]")
        })
}

/// Says why a table is about to be copied again, in the log and in the
/// activity feed. A recopy with no stated cause reads as a fault, and
/// telling a designed one from a fault took reading the metadata while it
/// happened.
fn announce_recopy(state: &ApiState, database_id: &str, table_name: &str, reason: Option<&str>) {
    let cause = reason.unwrap_or("no reason was recorded when it was set aside");
    pintail_log::log_info!(
        "auto resync db={database_id} table={table_name}: quarantined table is being recopied \
         because: {cause}"
    );
    state.publish(ApiEvent::database(
        "replication.table-recopy",
        database_id,
        format!("{table_name} is being recopied because: {cause}"),
    ));
}

/// Recopies the first quarantined table of `database_id`, exactly as the
/// operator resync endpoint would - same job claim, same fence, same
/// completion bookkeeping - but driven by the supervisor, so a table that
/// CDC honestly could not place (a MINIMAL-metadata stream more than one
/// hidden ALTER behind) heals without waiting for a human. One table per
/// call: the next supervisor cycle picks up the next one, which keeps the
/// copy work bounded per cycle.
pub(crate) fn auto_resync_quarantined(state: &ApiState, database_id: &str) {
    let Ok(metadata) = state.metadata() else {
        return;
    };
    let Ok(Some(database)) = metadata.database(database_id) else {
        return;
    };
    let Some(table_name) = auto_resync_candidate(&metadata, &database) else {
        return;
    };
    let reason = table_last_error(&metadata, database_id, &table_name);
    if database.mode == "paused" {
        return;
    }
    let Ok(claim) = state.acquire_automatic_job(database_id, "an automatic table resnapshot")
    else {
        // Another job holds the database; the next cycle tries again. The
        // cooldown is deliberately NOT stamped on this path - it records
        // attempts actually started, and stamping a suppressed one would
        // silence retries for the whole window.
        return;
    };
    let run_id = crate::state::random_identifier("run_", 16);
    let started = metadata.start_sync_run(
        &run_id,
        database_id,
        Some(&table_name),
        "resnapshot",
        &Utc::now().to_rfc3339(),
    );
    drop(metadata);
    if started.is_err() {
        // Bookkeeping never started, so no attempt did: leave the cooldown
        // unstamped and let the next cycle retry.
        return;
    }
    announce_recopy(state, database_id, &table_name, reason.as_deref());
    auto_resync_cooldown()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            (database_id.to_owned(), table_name.clone()),
            (Instant::now(), reason),
        );
    // A dedicated thread with its own runtime, exactly like the operator
    // reconcile path: the caller is supervise_database, which runs on a
    // PER-CYCLE current-thread runtime that dies when the cycle returns.
    // A task spawned onto that runtime is dropped mid-repair when the
    // cycle ends, and nothing would finish it. Measured: the e2e gate's
    // post-storm reads never converged with the spawn-on-caller shape.
    let job_state = state.clone();
    let job_database_id = database_id.to_owned();
    let job_table_name = table_name.clone();
    let job_run_id = run_id.clone();
    if let Err((error, _claim)) = spawn_job("auto-resync", claim, move |claim| {
        run_claimed_resnapshot(
            &claim,
            &job_state,
            &job_database_id,
            &job_table_name,
            &job_run_id,
        );
    }) {
        finish_table_resnapshot(
            state,
            database_id,
            &table_name,
            &run_id,
            Err(format!("could not start auto-resync worker: {error}").into()),
            0,
        );
    }
}

/// One table's copy, on the current thread, under `claim`.
fn run_claimed_resnapshot(
    claim: &JobClaim,
    state: &ApiState,
    database_id: &str,
    table_name: &str,
    run_id: &str,
) {
    let started = Instant::now();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let copy = copied_as_it_is_by_now(database_id, async || {
        run_table_resnapshot_job(state, database_id, table_name).await
    });
    let result = match run_job(runtime, claim.signal().until_cancelled(copy)) {
        Ok(Some(result)) => result,
        Ok(None) => Err("cancelled: a reset took this database's job slot"
            .to_owned()
            .into()),
        Err(error) => Err(error.into()),
    };
    finish_table_resnapshot(
        state,
        database_id,
        table_name,
        run_id,
        result,
        duration_ms(started),
    );
}

/// How often a copy is made for one request while the source goes on changing
/// the table between the probe and the copy. After that it waits as a copy
/// that failed otherwise does.
const COPIES_OF_A_CHANGING_TABLE: usize = 3;

/// Runs `copy`, and again at once while the source had changed what it copies
/// since its probe: each run takes a probe of its own, and until one lands
/// the table answers no query. A refused copy has read no row.
pub(crate) async fn copied_as_it_is_by_now<T>(
    database_id: &str,
    copy: impl AsyncFn() -> Result<T, CopyFailure>,
) -> Result<T, CopyFailure> {
    for _ in 1..COPIES_OF_A_CHANGING_TABLE {
        match copy().await {
            Err(refused) if refused.changed => {
                pintail_log::log_info!("copy starts again db={database_id}: {}", refused.message);
            }
            ended => return ended,
        }
    }
    copy().await
}

/// What becomes of a copy that did not begin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unbegun {
    /// It was asked for, and is made once it can be.
    Owed,
    /// The guard did not let it, and an operator asks again.
    Refused,
}

/// A table copy's failure, and whether the source being unreachable was all
/// that went wrong.
#[derive(Default)]
pub(crate) struct CopyFailure {
    pub(crate) message: String,
    pub(crate) source_unavailable: bool,
    /// It failed before anything here was changed for it.
    pub(crate) unbegun: Option<Unbegun>,
    /// The source had changed every table of the copy since its probe.
    pub(crate) changed: bool,
}

impl From<pintail_snapshot::SnapshotError> for CopyFailure {
    fn from(error: pintail_snapshot::SnapshotError) -> Self {
        Self {
            message: display(&error),
            source_unavailable: error.source_unavailable(),
            changed: error.changed_since_the_probe(),
            ..CopyFailure::default()
        }
    }
}

impl From<String> for CopyFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            source_unavailable: false,
            changed: false,
            ..CopyFailure::default()
        }
    }
}

impl From<CopyFailure> for String {
    fn from(failure: CopyFailure) -> Self {
        failure.message
    }
}

impl std::fmt::Display for CopyFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[allow(clippy::too_many_lines)] // linear copy-and-restore sequence
async fn run_table_resnapshot_job(
    state: &ApiState,
    database_id: &str,
    table_name: &str,
) -> Result<u64, CopyFailure> {
    panic_point("resnapshot", database_id);
    let metadata = state.metadata().map_err(display)?;
    let database = metadata
        .database(database_id)
        .map_err(display)?
        .ok_or_else(|| "database does not exist".to_owned())?;
    if database.mode == "paused" {
        return Err("resume the database before resnapshotting a table"
            .to_owned()
            .into());
    }
    // The metadata handle cannot be held across an await, so it is released
    // here and reopened once the fresh report is in hand.
    drop(metadata);
    let origin = state
        .admitted_for_a_copy(&database, None, 1)
        .await
        .map_err(|refused| {
            let mut failure = CopyFailure::from(refused);
            failure.unbegun.get_or_insert(Unbegun::Owed);
            failure
        })?;
    let pool = origin.pool().clone();
    // From here on the table is owed its copy, however this one ends.
    state
        .metadata()
        .map_err(display)?
        .begin_table_resnapshot(database_id, table_name)
        .map_err(display)?;
    let report = refreshed_probe(state, database_id, &pool, &database.name, table_name).await?;
    let mut source = report
        .tables
        .iter()
        .find(|source| report.names().same(&source.name, table_name))
        .cloned()
        .ok_or_else(|| format!("table {table_name} is absent from the latest probe"))?;
    let directory = snapshot::table_directory(
        &state
            .data_dir()
            .map_err(display)?
            .join("databases")
            .join(database_id)
            .join("tables"),
        &source.name,
    );
    let mut metadata = state.metadata().map_err(display)?;
    // The snapshot-to-stream handoff checkpoint belongs to the database, and
    // every other table's stream starts from it. A snapshot run owns that
    // checkpoint - it is written for the database being copied wholesale - so
    // copying one table mid-stream must put back exactly what it found, or the
    // tables this operation was supposed to leave alone fail to start with
    // "polling checkpoint cannot start CDC". Measured: the control-plane gate
    // passes at 138 checks without this and fails four with it.
    let preserved_checkpoint = metadata.snapshot_checkpoint(database_id).map_err(display)?;
    let mut store = snapshot::open_tracked_store(
        &mut metadata,
        database_id,
        &mut source,
        directory,
        true,
        Some(snapshot::TableCopy),
    )?;
    // Drop what is there before recopying, so the snapshot is the table rather
    // than the table merged onto its own stale rows. An attempt before this
    // one, which was refused, left it flagged.
    metadata
        .begin_table_resnapshot(database_id, &source.name)
        .map_err(display)?;
    store.reset_for_resnapshot().map_err(display)?;
    let copied_name = source.name.clone();
    let target = SnapshotTarget::new(source, store).map_err(display)?;
    let metadata_path = state.metadata_path().map_err(display)?.to_path_buf();
    drop(metadata);

    // Progress is published exactly as the full-database snapshot publishes
    // it: without this, a large table sat on a motionless 'snapshotting'
    // badge for minutes and the resnapshot read as unresponsive.
    let progress_state = state.clone();
    let progress_database_id = database_id.to_owned();
    let snapshot = pintail_snapshot::run_snapshot_with_progress(
        &pool,
        &metadata_path,
        database_id,
        &report,
        vec![target],
        SnapshotOptions {
            completed_by_caller: true,
            ..SnapshotOptions::default()
        },
        move |progress| {
            progress_state.publish(crate::snapshot::resnapshot_progress_event(
                &progress_database_id,
                progress,
            ));
        },
    )
    .await
    .map_err(CopyFailure::from);
    if snapshot.is_ok() {
        let metadata = state.metadata().map_err(display)?;
        snapshot::record_copied_defaults(
            &pool,
            &metadata,
            database_id,
            &database.name,
            [copied_name.as_str()],
        )
        .await?;
    }
    pool.disconnect().await.map_err(|error| CopyFailure {
        message: display(&error),
        source_unavailable: pintail_probe::source_unavailable(&error),
        changed: false,
        ..CopyFailure::default()
    })?;
    let snapshot = snapshot?;

    let rows = snapshot
        .tables
        .iter()
        .map(|outcome| outcome.rows)
        .sum::<u64>();
    pintail_failpoint::hit("snapshot.before_bookkeeping").map_err(display)?;
    let mut metadata = state.metadata().map_err(display)?;
    if let Some(checkpoint) = preserved_checkpoint
        && metadata.snapshot_checkpoint(database_id).map_err(display)? != Some(checkpoint.clone())
        // Only gtid and filepos can be restored; a 'polling' checkpoint is not
        // one a CDC stream starts from anyway, so there is nothing to put back.
        && matches!(checkpoint.kind.as_str(), "gtid" | "filepos")
    {
        metadata
            .upsert_snapshot_checkpoint(
                database_id,
                &checkpoint.kind,
                checkpoint.gtid_set.as_deref(),
                checkpoint.binlog_file.as_deref(),
                checkpoint.binlog_pos,
                &Utc::now().to_rfc3339(),
            )
            .map_err(display)?;
    }
    let streamed = snapshot::running_mode(&database) == Some("cdc");
    snapshot::fence_table_after_copy(
        &metadata,
        database_id,
        table_name,
        &snapshot.captured_position,
        streamed,
    )?;
    if streamed {
        let copied = [table_name.to_owned()];
        let captured = &snapshot.captured_position;
        snapshot::settle_cascades(&mut metadata, database_id, &report, &copied, captured)?;
    }
    Ok(rows)
}

#[allow(clippy::too_many_lines)] // one arm per way a copy ends
fn finish_table_resnapshot(
    state: &ApiState,
    database_id: &str,
    table_name: &str,
    run_id: &str,
    result: Result<u64, CopyFailure>,
    elapsed_ms: u64,
) {
    match result {
        Ok(rows) => {
            copy_outages().remove(&(database_id.to_owned(), table_name.to_owned()));
            snapshot::table_copy_landed(database_id, table_name);
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "completed", rows, 0, elapsed_ms, None);
                let state_name = metadata
                    .database(database_id)
                    .ok()
                    .flatten()
                    .and_then(|database| snapshot::running_mode(&database))
                    .map_or("streaming", |mode| {
                        if mode == "polling" {
                            "polling"
                        } else {
                            "streaming"
                        }
                    });
                // Not swallowed: if the table never leaves 'needs_resync'
                // the copy might as well not have happened, and the
                // operator watching the row is entitled to know the
                // difference between a resnapshot that failed and one that
                // succeeded without clearing the flag.
                match metadata.finish_table_resnapshot(database_id, table_name, state_name) {
                    Ok(()) => {
                        crate::stream_charsets::copied(database_id, table_name);
                        // Only a table that actually left 'needs_resync' has
                        // its dead letters superseded by the recopy. Clearing
                        // before (or despite) a failed transition would lose
                        // the diagnostic evidence while the problem stands -
                        // the DLQ contract is that nothing drops silently, so
                        // a failed purge is surfaced too.
                        if let Err(failure) = metadata.clear_dlq_for_table(database_id, table_name)
                        {
                            state.publish(ApiEvent {
                                kind: "resnapshot.error".to_owned(),
                                database_id: Some(database_id.to_owned()),
                                table: Some(table_name.to_owned()),
                                message: format!(
                                    "{table_name} recopied but its dead letters were not \
                                     cleared: {failure}"
                                ),
                                rows: Some(rows),
                                bytes: Some(0),
                                eta_seconds: None,
                                at: Utc::now().to_rfc3339(),
                            });
                        }
                    }
                    Err(failure) => {
                        state.publish(ApiEvent {
                            kind: "resnapshot.error".to_owned(),
                            database_id: Some(database_id.to_owned()),
                            table: Some(table_name.to_owned()),
                            message: format!("{table_name} recopied but stayed flagged: {failure}"),
                            rows: Some(rows),
                            bytes: Some(0),
                            eta_seconds: None,
                            at: Utc::now().to_rfc3339(),
                        });
                    }
                }
            }
            state.publish(ApiEvent {
                kind: "resnapshot.completed".to_owned(),
                database_id: Some(database_id.to_owned()),
                table: Some(table_name.to_owned()),
                message: format!("{table_name} resnapshot completed"),
                rows: Some(rows),
                bytes: Some(0),
                eta_seconds: None,
                at: Utc::now().to_rfc3339(),
            });
        }
        Err(CopyFailure {
            message: error,
            source_unavailable,
            unbegun: Some(unbegun),
            ..
        }) => {
            // The table is as it was, and answers as it did.
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "error", 0, 0, elapsed_ms, Some(&error));
                if unbegun == Unbegun::Owed {
                    // It was asked for, and is made once it can be.
                    let _ = metadata.owe_table_copy(database_id, table_name, &error);
                }
            }
            let spent = Duration::from_millis(elapsed_ms);
            snapshot::table_copy_failed(database_id, table_name, spent, source_unavailable);
            report_copy_failure(state, database_id, table_name, error, source_unavailable);
        }
        Err(CopyFailure {
            message: error,
            source_unavailable,
            ..
        }) => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "error", 0, 0, elapsed_ms, Some(&error));
                // Back to needs_resync, not to streaming: the store was
                // emptied before the copy, so a failed resnapshot leaves the
                // table incomplete and it must not be read as current.
                let retry = metadata
                    .database(database_id)
                    .ok()
                    .flatten()
                    .and_then(|database| database.probe_json)
                    .and_then(|json| serde_json::from_str::<ProbeReport>(&json).ok())
                    .is_none_or(|report| {
                        report
                            .tables
                            .iter()
                            .any(|table| report.names().same(&table.name, table_name))
                    });
                if retry {
                    // A worker can fail after publishing its last chunk but
                    // before its source transaction/fence completes. Re-arm
                    // intent even if complete_snapshot_table cleared it.
                    let _ = metadata.fail_table_copy(database_id, table_name, &error, true);
                } else {
                    // The probe this copy just refreshed has no such table:
                    // it was dropped, or renamed while its copy was cut
                    // short. Quarantining it for another copy would retry a
                    // table nobody can copy on every cooldown and leave the
                    // database looking unrepaired, so it is retained as a
                    // dropped table is - readable as it stands, never
                    // streamed, and removable by an operator.
                    let _ = metadata.mark_table_orphaned(
                        database_id,
                        table_name,
                        pintail_meta::SOURCE_LACKS_TABLE,
                        &Utc::now().to_rfc3339(),
                    );
                }
            }
            let spent = Duration::from_millis(elapsed_ms);
            snapshot::table_copy_failed(database_id, table_name, spent, source_unavailable);
            report_copy_failure(state, database_id, table_name, error, source_unavailable);
        }
    }
}

fn report_copy_failure(
    state: &ApiState,
    database_id: &str,
    table_name: &str,
    error: String,
    source_unavailable: bool,
) {
    if source_unavailable {
        report_copy_cut_short(state, database_id, table_name, &error);
        return;
    }
    state.publish(ApiEvent {
        kind: "resnapshot.error".to_owned(),
        database_id: Some(database_id.to_owned()),
        table: Some(table_name.to_owned()),
        message: error,
        rows: None,
        bytes: None,
        eta_seconds: None,
        at: Utc::now().to_rfc3339(),
    });
}

/// Tables whose copy a source outage cut short, keyed by database and table.
fn copy_outages() -> std::sync::MutexGuard<'static, std::collections::HashSet<(String, String)>> {
    static OUTAGES: OnceLock<Mutex<std::collections::HashSet<(String, String)>>> = OnceLock::new();
    OUTAGES
        .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Forgets the copies cut short in `database_id`: its source answered a cycle,
/// so the next one cut short is another outage's, or it was deleted.
pub(crate) fn forget_copy_outages(database_id: &str) {
    snapshot::source_is_back(database_id);
    copy_outages().retain(|(database, _)| database != database_id);
}

/// A copy the source cut short by going away is not an error: the job slot
/// is already released, so the other tables go on streaming the moment the
/// source is back, and the table - re-armed above, its chunk journal cleared
/// when the next attempt begins - is copied again by the automatic repair on
/// a later cycle. The outage itself is reported by the stream, once, with its
/// recovery. Here the first cut-short copy says so (which also ends its
/// progress bar), and every later attempt during the same outage is logged
/// at debug.
///
/// An attempt that got as far as copying rows met a source that was back, so
/// losing it again is said again, and ends the bar that attempt drew.
fn report_copy_cut_short(state: &ApiState, database_id: &str, table_name: &str, error: &str) {
    let first = copy_outages().insert((database_id.to_owned(), table_name.to_owned()));
    if first || state.table_progress(database_id, table_name).is_some() {
        state.publish(ApiEvent {
            kind: "resnapshot.interrupted".to_owned(),
            database_id: Some(database_id.to_owned()),
            table: Some(table_name.to_owned()),
            message: format!(
                "source unavailable; {table_name} is copied again from the start once it is \
                 back: {error}"
            ),
            rows: None,
            bytes: None,
            eta_seconds: None,
            at: Utc::now().to_rfc3339(),
        });
    } else {
        pintail_log::log_debug!(
            "resnapshot.deferred db={database_id} table={table_name} source still unavailable: \
             {error}"
        );
    }
}

pub(crate) async fn reconcile(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path((database_id, table_name)): Path<(String, String)>,
) -> Result<(StatusCode, Json<AcceptedReconcile>), ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    let table_name = require_table(&state, &database_id, &table_name)?;
    state.require_replicated(&database_id, "a table reconciliation")?;
    state.require_current_source(&database_id, "a table reconciliation")?;
    let claim = state
        .acquire_operator_job(
            &database_id,
            "a table reconciliation",
            crate::state::Preempt::Yield,
        )
        .await?;

    let run_id = crate::state::random_identifier("run_", 16);
    state
        .metadata()?
        .start_sync_run(
            &run_id,
            &database_id,
            Some(&table_name),
            "reconcile",
            &Utc::now().to_rfc3339(),
        )
        .map_err(ApiError::internal)?;

    let job_state = state.clone();
    let job_database_id = database_id.clone();
    let job_table_name = table_name.clone();
    let job_run_id = run_id.clone();
    if let Err((error, _claim)) = spawn_job("reconcile", claim, move |claim| {
        let started = Instant::now();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let job = run_reconcile_job(&job_state, &job_database_id, &job_table_name);
        let result = run_job(runtime, job).and_then(|result| result);
        finish_reconcile(
            &job_state,
            &job_database_id,
            &job_table_name,
            &job_run_id,
            result,
            duration_ms(started),
        );
        drop(claim);
    }) {
        let message = format!("could not start reconcile worker: {error}");
        finish_reconcile(
            &state,
            &database_id,
            &table_name,
            &run_id,
            Err(message.clone()),
            0,
        );
        return Err(ApiError::unavailable(message));
    }

    audit::record(
        &state,
        &principal,
        "reconcile.start",
        Some(("database", &database_id)),
        Some(serde_json::json!({"table": table_name.clone()})),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(AcceptedReconcile {
            run_id,
            state: "reconciling",
            table: table_name,
        }),
    ))
}

pub(crate) async fn run_reconcile_job(
    state: &ApiState,
    database_id: &str,
    table_name: &str,
) -> Result<u64, String> {
    panic_point("reconcile", database_id);
    let metadata = state.metadata().map_err(display)?;
    let database = metadata
        .database(database_id)
        .map_err(display)?
        .ok_or_else(|| "database does not exist".to_owned())?;
    if database.mode == "paused" {
        return Err("resume the database before reconciling a table".to_owned());
    }
    drop(metadata);
    let origin = state
        .admitted_source(&database, None)
        .await
        .map_err(CopyFailure::from)?;
    let pool = origin.pool().clone();
    let defaults = crate::dsn::source_defaults(&origin).await?;
    let report = refreshed_probe(state, database_id, &pool, &database.name, table_name).await?;
    let source = report
        .tables
        .iter()
        .find(|source| report.names().same(&source.name, table_name))
        .cloned()
        .ok_or_else(|| format!("table {table_name} is absent from the latest probe"))?;
    let directory = snapshot::table_directory(
        &state
            .data_dir()
            .map_err(display)?
            .join("databases")
            .join(database_id)
            .join("tables"),
        &source.name,
    );
    let mut metadata = state.metadata().map_err(display)?;
    let mut source = source;
    // Reconcile repairs rows in place and never wipes, so a schema mismatch
    // here must fail loudly and point at resync rather than rebuild the store.
    let store = snapshot::open_tracked_store(
        &mut metadata,
        database_id,
        &mut source,
        directory,
        false,
        None,
    )?;
    let target = PollTarget::new(source, store).map_err(display)?;
    let metadata_path = state.metadata_path().map_err(display)?.to_path_buf();
    drop(metadata);

    let rows = match snapshot::running_mode(&database) {
        Some("cdc") => run_cdc_reconciliation(
            &pool,
            &metadata_path,
            database_id,
            &report,
            vec![target],
            CdcReconcileScope::Full,
            10_000,
        )
        .await
        .map_err(display)?
        .tables
        .into_iter()
        .map(|outcome| outcome.ingested + outcome.tombstones)
        .sum::<usize>(),
        Some("polling") => {
            let options = PollOptions {
                force: true,
                reconcile: true,
                source_defaults_agree: defaults
                    .as_ref()
                    .is_some_and(crate::dsn::SourceDefaults::agree),
                ..PollOptions::default()
            };
            let polled = run_poll_cycle(
                &pool,
                &metadata_path,
                database_id,
                &report,
                vec![target],
                options,
            )
            .await
            .map_err(display)?;
            if !polled.gone.is_empty() {
                return Err(pintail_meta::SOURCE_LACKS_TABLE.to_owned());
            }
            polled
                .tables
                .into_iter()
                .map(|outcome| outcome.ingested + outcome.tombstones)
                .sum::<usize>()
        }
        _ => return Err("database has no active replication mode".to_owned()),
    };
    pool.disconnect().await.map_err(display)?;
    u64::try_from(rows).map_err(display)
}

fn finish_reconcile(
    state: &ApiState,
    database_id: &str,
    table_name: &str,
    run_id: &str,
    result: Result<u64, String>,
    elapsed_ms: u64,
) {
    match result {
        Ok(rows) => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "completed", rows, 0, elapsed_ms, None);
            }
            state.publish(ApiEvent {
                kind: "reconcile.completed".to_owned(),
                database_id: Some(database_id.to_owned()),
                table: Some(table_name.to_owned()),
                message: format!("{table_name} reconciliation completed"),
                rows: Some(rows),
                bytes: Some(0),
                eta_seconds: None,
                at: Utc::now().to_rfc3339(),
            });
        }
        Err(error) => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "error", 0, 0, elapsed_ms, Some(&error));
            }
            state.publish(ApiEvent {
                kind: "reconcile.error".to_owned(),
                database_id: Some(database_id.to_owned()),
                table: Some(table_name.to_owned()),
                message: error,
                rows: None,
                bytes: None,
                eta_seconds: None,
                at: Utc::now().to_rfc3339(),
            });
        }
    }
}

/// One table's pause switch, as the API answers it.
#[derive(Serialize)]
pub(crate) struct TablePause {
    pub(crate) table: String,
    pub(crate) paused: bool,
    /// Resuming found changes skipped while paused, so the table is being
    /// recopied rather than resumed stale.
    pub(crate) recopy: bool,
}

/// Holds one table still: CDC passes its row events over and polling
/// leaves it alone until `resume`. Metadata only, so it takes no job slot
/// and applies from the next supervisor cycle.
pub(crate) async fn pause(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path((database_id, table_name)): Path<(String, String)>,
) -> Result<Json<TablePause>, ApiError> {
    let table = table_for_pause(&principal, &state, &database_id, &table_name)?;
    state
        .metadata()?
        .pause_table(&database_id, &table)
        .map_err(ApiError::internal)?;
    audit::record(
        &state,
        &principal,
        "table.pause",
        Some(("database", &database_id)),
        Some(serde_json::json!({"table": table.clone()})),
    );
    state.publish(ApiEvent::database(
        "table.pause",
        &database_id,
        format!("{table} is {}", snapshot::PAUSED),
    ));
    Ok(Json(TablePause {
        table,
        paused: true,
        recopy: false,
    }))
}

/// Lets a paused table move again from the next supervisor cycle. Changes
/// the stream passed over while the table was paused are gone, so a table
/// that had any is flagged for a recopy instead of resuming stale.
pub(crate) async fn resume(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path((database_id, table_name)): Path<(String, String)>,
) -> Result<Json<TablePause>, ApiError> {
    let table = table_for_pause(&principal, &state, &database_id, &table_name)?;
    let recopy = state
        .metadata()?
        .resume_table(&database_id, &table)
        .map_err(ApiError::internal)?;
    snapshot::forget_failed_copies(&database_id);
    audit::record(
        &state,
        &principal,
        "table.resume",
        Some(("database", &database_id)),
        Some(serde_json::json!({"table": table.clone(), "recopy": recopy})),
    );
    state.publish(ApiEvent::database(
        "table.resume",
        &database_id,
        if recopy {
            format!(
                "{table} is resumed; changes were skipped while it was paused, so it is recopied"
            )
        } else {
            format!("{table} is resumed: replication picks it up on the next cycle")
        },
    ));
    Ok(Json(TablePause {
        table,
        paused: false,
        recopy,
    }))
}

/// Forgets a table the source no longer has: its files and every
/// control-plane row keyed by it. A table the source still has is refused -
/// replication would only bring it back, and excluding it is the way to stop
/// mirroring one. The source is re-probed first, so the refusal and the
/// removal both rest on what the source says now.
pub(crate) async fn remove(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path((database_id, table_name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let table = table_for_pause(&principal, &state, &database_id, &table_name)?;
    // Holding the job slot keeps a replication cycle, which holds the
    // table's store open, from running while its files go.
    let claim = state
        .acquire_operator_job(
            &database_id,
            "a table removal",
            crate::state::Preempt::Yield,
        )
        .await?;
    caught(remove_absent_table(&state, &database_id, &table))
        .await
        .map_err(ApiError::internal)??;
    drop(claim);
    audit::record(
        &state,
        &principal,
        "table.remove",
        Some(("database", &database_id)),
        Some(serde_json::json!({"table": table.clone()})),
    );
    state.publish(ApiEvent::database(
        "table.remove",
        &database_id,
        format!("{table} is removed: the source no longer has it"),
    ));
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_absent_table(
    state: &ApiState,
    database_id: &str,
    table: &str,
) -> Result<(), ApiError> {
    panic_point("removal", database_id);
    let database = state
        .metadata()?
        .database(database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("database does not exist"))?;
    let source = state
        .admitted_source(&database, None)
        .await
        .map_err(|refused| refused.refuses("a table removal"))?;
    let report = refreshed_probe(state, database_id, source.pool(), &database.name, table).await;
    let _ = source.disconnect().await;
    let report = report.map_err(|error| {
        ApiError::unavailable(format!(
            "could not confirm the source no longer has {table}: {error}"
        ))
    })?;
    if report
        .tables
        .iter()
        .any(|source| report.names().same(&source.name, table))
    {
        return Err(ApiError::conflict(format!(
            "{table} still exists on the source; exclude it from replication instead"
        )));
    }
    // Files first: a row whose files are gone can be removed again, while
    // files whose row is gone are invisible and never reclaimed.
    let root = state
        .data_dir()?
        .join("databases")
        .join(database_id)
        .join("tables");
    let directory = snapshot::table_directory(&root, table);
    if directory.exists() {
        let retired = root.join(format!(
            ".removed-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        pintail_store::stop_merges_under(&directory);
        std::fs::rename(&directory, &retired).map_err(ApiError::internal)?;
        pintail_store::publish_changes_under(&directory);
        std::fs::remove_dir_all(&retired).map_err(ApiError::internal)?;
        pintail_store::sync_directory(&root).map_err(ApiError::internal)?;
    }
    let metadata = state.metadata()?;
    metadata
        .remove_table(database_id, table)
        .map_err(ApiError::internal)?;
    // While it was tracked the stored probe kept it, marked as missed.
    pintail_cdc::forget_missed_table(&metadata, database_id, table).map_err(ApiError::internal)
}

/// The tracked table a pause or resume names, spelled as metadata has it.
fn table_for_pause(
    principal: &AuthPrincipal,
    state: &ApiState,
    database_id: &str,
    table_name: &str,
) -> Result<String, ApiError> {
    principal.require_operator()?;
    principal.authorize_database(database_id)?;
    crate::databases::load_database(state, principal, database_id)?;
    let table = require_table(state, database_id, table_name)?;
    state.require_replicated(database_id, "a table pause")?;
    Ok(table)
}

/// The catalog's own spelling of `table_name`.
fn require_table(
    state: &ApiState,
    database_id: &str,
    table_name: &str,
) -> Result<String, ApiError> {
    let metadata = state.metadata()?;
    if metadata
        .database(database_id)
        .map_err(ApiError::internal)?
        .is_none()
    {
        return Err(ApiError::not_found("database does not exist"));
    }
    let tables = metadata.tables(database_id).map_err(ApiError::internal)?;
    asked_for(&tables, |table| &table.name, table_name)
        .map(|table| table.name.clone())
        .ok_or_else(|| ApiError::not_found("table does not exist"))
}

/// Re-probes the source and persists the fresh report before a repair job
/// uses the definition of `table_name`.
///
/// The stored probe describes the source as it was at the last full
/// snapshot. A resync or reconcile exists to repair drift - and schema
/// drift is drift too: copying with the stale column list dies on the
/// source's own "Unknown column" error, and since every retry reads the
/// same stale probe, the failure repeats forever. The forced full snapshot
/// already re-probes for exactly this reason; the per-table repairs were
/// the only copy paths that did not.
async fn refreshed_probe(
    state: &ApiState,
    database_id: &str,
    pool: &Pool,
    database_name: &str,
    table_name: &str,
) -> Result<ProbeReport, CopyFailure> {
    // Shapes only: a copy that keeps failing must not count every table of
    // the source each time.
    let counts = pintail_probe::RowCounts::Estimated;
    let begun = {
        let metadata = state.metadata().map_err(display)?;
        pintail_cdc::ProbeStart::now(&metadata, database_id).map_err(display)?
    };
    let report = pintail_probe::probe_with(pool, database_name, counts)
        .await
        .map_err(|error| CopyFailure {
            message: display(&error),
            source_unavailable: error.source_unavailable(),
            changed: false,
            ..CopyFailure::default()
        })?;
    let probe = begun.found(report);
    let own = probe
        .report
        .tables
        .iter()
        .find(|source| probe.report.names().same(&source.name, table_name))
        .map_or(pintail_cdc::Own::None, pintail_cdc::Own::Table);
    let metadata = state.metadata().map_err(display)?;
    pintail_cdc::store_live_probe(&metadata, database_id, &probe, own).map_err(display)?;
    Ok(probe.report)
}

fn duration_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn display(error: impl std::fmt::Display) -> String {
    crate::source::in_words(error.to_string())
}

#[cfg(test)]
mod resync_tests {
    use crate::{events::ApiEvent, test_support::Node};

    /// The endpoint takes a table's name in any letter case. The progress a
    /// copy draws is kept under the source's spelling, and a copy that is cut
    /// short has to take that one down.
    #[tokio::test]
    async fn a_resync_in_another_letter_case_takes_its_progress_down() {
        let node = Node::new().await;
        let id = node.database(&node.admin, "shop").await;
        let dsn = node
            .state
            .encrypt_dsn("mysql://pintail:secret@127.0.0.1:1/shop")
            .expect("a source nobody listens at");
        let metadata = node.metadata();
        metadata
            .upsert_database(&id, "shop", &dsn, "2026-07-30T00:00:00Z")
            .expect("database");
        metadata
            .upsert_snapshot_table(&id, "Orders", Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("register");
        node.state.publish(ApiEvent {
            table: Some("Orders".to_owned()),
            rows: Some(10),
            ..ApiEvent::database("resnapshot.progress", &id, "copying")
        });
        assert!(node.state.table_progress(&id, "Orders").is_some());
        let path = format!("/api/databases/{id}/tables/orders/resync");
        let (status, accepted) = node.call("POST", &path, Some(&node.admin), None).await;
        assert_eq!(status, axum::http::StatusCode::ACCEPTED, "{accepted}");
        assert_eq!(accepted["table"], "Orders");
        let started = std::time::Instant::now();
        while node.state.job_holder(&id).is_some() {
            assert!(started.elapsed().as_secs() < 30, "the copy never ended");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(node.state.table_progress(&id, "Orders").is_none());
    }
}
