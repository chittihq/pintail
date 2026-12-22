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
use serde::Serialize;

use crate::{ApiState, audit, auth::AuthPrincipal, error::ApiError, events::ApiEvent, snapshot};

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
    let signal = state
        .acquire_operator_job(
            &database_id,
            "a table resnapshot",
            crate::state::Preempt::Yield,
        )
        .await?;

    let run_id = crate::state::random_identifier("run_", 16);
    let metadata = match state.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            state.release_job(&database_id);
            return Err(ApiError::internal(error));
        }
    };
    let started = metadata
        .start_sync_run(
            &run_id,
            &database_id,
            Some(&table_name),
            "resnapshot",
            &Utc::now().to_rfc3339(),
        )
        .and_then(|()| metadata.begin_table_resnapshot(&database_id, &table_name));
    drop(metadata);
    if let Err(error) = started {
        state.release_job(&database_id);
        return Err(ApiError::internal(error));
    }

    let job_state = state.clone();
    let job_database_id = database_id.clone();
    let job_table_name = table_name.clone();
    let job_run_id = run_id.clone();
    if let Err(error) = std::thread::Builder::new()
        .name(format!("pintail-resnapshot-{database_id}"))
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => complete_table_resnapshot_job(
                    runtime,
                    &signal,
                    &job_state,
                    &job_database_id,
                    &job_table_name,
                    &job_run_id,
                ),
                Err(error) => finish_table_resnapshot(
                    &job_state,
                    &job_database_id,
                    &job_table_name,
                    &job_run_id,
                    Err(error.to_string().into()),
                    0,
                ),
            }
        })
    {
        let message = format!("could not start resnapshot worker: {error}");
        finish_table_resnapshot(
            &state,
            &database_id,
            &table_name,
            &run_id,
            Err(message.clone().into()),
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
        .any(|table| table.name.eq_ignore_ascii_case(name))
}

fn auto_resync_candidate(
    metadata: &pintail_meta::MetaStore,
    database: &DatabaseRecord,
) -> Option<(String, bool, bool)> {
    let database_id = &database.id;
    let mut quarantined = metadata
        .tables_needing_auto_resync_under(database_id, database.keyless_policy == "auto_resync")
        .ok()?
        .into_iter()
        .collect::<Vec<_>>();
    // A successful probe may retire an old name after RENAME/DROP. Keep
    // its visible quarantine record, but do not let it monopolize repairs:
    // names the last probe knows go first. A name it does not know is still
    // repaired after them - a table created since that probe, whose CREATE
    // could not be read, is otherwise never copied. The repair probes the
    // source afresh and records a table that is really gone as such.
    if let Some(report) = database
        .probe_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<ProbeReport>(json).ok())
    {
        quarantined.sort_by_key(|name| !probed(&report, name));
    }
    let pending = quarantined
        .iter()
        .find(|name| {
            metadata
                .table_copy_pending(database_id, name)
                .unwrap_or(false)
        })
        .cloned();
    let copy_pending = pending.is_some();
    let table_name = pending.or_else(|| quarantined.into_iter().next())?;
    let known = database
        .probe_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<ProbeReport>(json).ok())
        .is_none_or(|report| probed(&report, &table_name));
    Some((table_name, copy_pending, known))
}

/// Why the control plane last flagged `table_name`, if it recorded a reason.
fn table_last_error(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    table_name: &str,
) -> Option<String> {
    metadata
        .tables(database_id)
        .ok()?
        .into_iter()
        .find(|table| table.name.eq_ignore_ascii_case(table_name))?
        .last_error
}

/// Whether the control plane records `table_name` with no source key.
fn table_is_keyless(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    table_name: &str,
) -> bool {
    metadata
        .tables(database_id)
        .ok()
        .and_then(|tables| {
            tables
                .into_iter()
                .find(|table| table.name.eq_ignore_ascii_case(table_name))
        })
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
    let Some((table_name, copy_pending, known)) = auto_resync_candidate(&metadata, &database)
    else {
        return;
    };
    // Only while the source still has it: a keyless name the last probe no
    // longer knows would otherwise be retried every cycle.
    let keyless = known && table_is_keyless(&metadata, database_id, &table_name);
    let reason = table_last_error(&metadata, database_id, &table_name);
    if database.mode == "paused" {
        return;
    }
    {
        let mut cooldown = auto_resync_cooldown()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Expired entries leave on every pass, including entries for
        // dropped tables and deleted databases - the map is
        // process-lifetime and must not grow monotonically.
        cooldown.retain(|_, (stamped, _)| stamped.elapsed() < Duration::from_secs(300));
        let key = (database_id.to_owned(), table_name.clone());
        // A failed copy is unfinished work, not repeated source drift.
        // Resume it at supervisor cadence, including under keyless quarantine.
        // A keyless table reaches here only under the auto_resync policy, and
        // each quarantine is a new source change the operator chose to have
        // repaired, not drift recurring - so it is repaired at cadence too.
        let same_cause = cooldown
            .get(&key)
            .is_some_and(|(_, answered)| *answered == reason);
        if !copy_pending && !keyless && same_cause {
            return;
        }
    }
    let Ok(signal) = state.acquire_automatic_job(database_id, "an automatic table resnapshot")
    else {
        // Another job holds the database; the next cycle tries again. The
        // cooldown is deliberately NOT stamped on this path - it records
        // attempts actually started, and stamping a suppressed one would
        // silence retries for the whole window.
        return;
    };
    let run_id = crate::state::random_identifier("run_", 16);
    let started = metadata
        .start_sync_run(
            &run_id,
            database_id,
            Some(&table_name),
            "resnapshot",
            &Utc::now().to_rfc3339(),
        )
        .and_then(|()| metadata.begin_table_resnapshot(database_id, &table_name));
    drop(metadata);
    if started.is_err() {
        // Bookkeeping never started, so no attempt did: leave the cooldown
        // unstamped and let the next cycle retry.
        state.release_job(database_id);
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
    // cycle ends - and because finish_table_resnapshot is what releases
    // the job slot, the dropped task leaks the claim and freezes the
    // database's replication permanently. Measured: the e2e gate's
    // post-storm reads never converged with the spawn-on-caller shape.
    let job_state = state.clone();
    let job_database_id = database_id.to_owned();
    let job_table_name = table_name.clone();
    let job_run_id = run_id.clone();
    if let Err(error) = std::thread::Builder::new()
        .name(format!("pintail-auto-resync-{database_id}"))
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => complete_table_resnapshot_job(
                    runtime,
                    &signal,
                    &job_state,
                    &job_database_id,
                    &job_table_name,
                    &job_run_id,
                ),
                Err(error) => finish_table_resnapshot(
                    &job_state,
                    &job_database_id,
                    &job_table_name,
                    &job_run_id,
                    Err(error.to_string().into()),
                    0,
                ),
            }
        })
    {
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

fn complete_table_resnapshot_job(
    runtime: tokio::runtime::Runtime,
    signal: &crate::state::JobSignal,
    state: &ApiState,
    database_id: &str,
    table_name: &str,
    run_id: &str,
) {
    let started = Instant::now();
    let result = runtime
        .block_on(signal.until_cancelled(run_table_resnapshot_job(state, database_id, table_name)))
        .unwrap_or_else(|| {
            Err("cancelled: a reset took this database's job slot"
                .to_owned()
                .into())
        });
    // Whatever the copy left running ends with its runtime, before the slot
    // passes to the next job.
    drop(runtime);
    finish_table_resnapshot(
        state,
        database_id,
        table_name,
        run_id,
        result,
        duration_ms(started),
    );
}

/// A table copy's failure, and whether the source being unreachable was all
/// that went wrong.
struct CopyFailure {
    message: String,
    source_unavailable: bool,
}

impl From<String> for CopyFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            source_unavailable: false,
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
    // The metadata handle cannot be held across the probe's await, so it is
    // released here and reopened once the fresh report is in hand.
    drop(metadata);
    let dsn = state
        .decrypt_dsn(&database.encrypted_dsn)
        .map_err(display)?;
    let pool = Pool::new(crate::dsn::source_opts(&dsn)?);
    let report = refreshed_probe(state, database_id, &pool, &database.name).await?;
    let mut source = report
        .tables
        .iter()
        .find(|source| source.name.eq_ignore_ascii_case(table_name))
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
    let mut store =
        snapshot::open_tracked_store(&mut metadata, database_id, &mut source, directory, true)?;
    // Drop what is there before recopying, so the snapshot is the table rather
    // than the table merged onto its own stale rows.
    store.reset_for_resnapshot().map_err(display)?;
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
        SnapshotOptions::default(),
        move |progress| {
            progress_state.publish(crate::snapshot::resnapshot_progress_event(
                &progress_database_id,
                progress,
            ));
        },
    )
    .await
    .map_err(|error| CopyFailure {
        message: display(&error),
        source_unavailable: error.source_unavailable(),
    });
    pool.disconnect().await.map_err(|error| CopyFailure {
        message: display(&error),
        source_unavailable: pintail_probe::source_unavailable(&error),
    })?;
    let snapshot = snapshot?;

    let rows = snapshot
        .tables
        .iter()
        .map(|outcome| outcome.rows)
        .sum::<u64>();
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
    snapshot::fence_table_after_copy(
        &metadata,
        database_id,
        table_name,
        &snapshot.captured_position,
        effective_mode(&database) == "cdc",
    )?;
    if effective_mode(&database) == "cdc" {
        snapshot::queue_child_sweeps(&mut metadata, database_id, &report, table_name)?;
    }
    Ok(rows)
}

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
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_sync_run(run_id, "completed", rows, 0, elapsed_ms, None);
                let state_name = metadata
                    .database(database_id)
                    .ok()
                    .flatten()
                    .and_then(|database| database.effective_mode)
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
                            .any(|table| table.name.eq_ignore_ascii_case(table_name))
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
                        "the source no longer has this table",
                        &Utc::now().to_rfc3339(),
                    );
                }
            }
            report_copy_failure(state, database_id, table_name, error, source_unavailable);
        }
    }
    state.release_job(database_id);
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
    require_table(&state, &database_id, &table_name)?;
    state.require_replicated(&database_id, "a table reconciliation")?;
    state
        .acquire_operator_job(
            &database_id,
            "a table reconciliation",
            crate::state::Preempt::Yield,
        )
        .await?;

    let run_id = crate::state::random_identifier("run_", 16);
    if let Err(error) = state.metadata()?.start_sync_run(
        &run_id,
        &database_id,
        Some(&table_name),
        "reconcile",
        &Utc::now().to_rfc3339(),
    ) {
        state.release_job(&database_id);
        return Err(ApiError::internal(error));
    }

    let job_state = state.clone();
    let job_database_id = database_id.clone();
    let job_table_name = table_name.clone();
    let job_run_id = run_id.clone();
    if let Err(error) = std::thread::Builder::new()
        .name(format!("pintail-reconcile-{database_id}"))
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => runtime.block_on(complete_reconcile_job(
                    job_state,
                    job_database_id,
                    job_table_name,
                    job_run_id,
                )),
                Err(error) => finish_reconcile(
                    &job_state,
                    &job_database_id,
                    &job_table_name,
                    &job_run_id,
                    Err(error.to_string()),
                    0,
                ),
            }
        })
    {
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

async fn complete_reconcile_job(
    state: ApiState,
    database_id: String,
    table_name: String,
    run_id: String,
) {
    let started = Instant::now();
    let result = run_reconcile_job(&state, &database_id, &table_name).await;
    finish_reconcile(
        &state,
        &database_id,
        &table_name,
        &run_id,
        result,
        duration_ms(started),
    );
}

pub(crate) async fn run_reconcile_job(
    state: &ApiState,
    database_id: &str,
    table_name: &str,
) -> Result<u64, String> {
    let metadata = state.metadata().map_err(display)?;
    let database = metadata
        .database(database_id)
        .map_err(display)?
        .ok_or_else(|| "database does not exist".to_owned())?;
    if database.mode == "paused" {
        return Err("resume the database before reconciling a table".to_owned());
    }
    drop(metadata);
    let dsn = state
        .decrypt_dsn(&database.encrypted_dsn)
        .map_err(display)?;
    let pool = Pool::new(crate::dsn::source_opts(&dsn)?);
    let report = refreshed_probe(state, database_id, &pool, &database.name).await?;
    let source = report
        .tables
        .iter()
        .find(|source| source.name.eq_ignore_ascii_case(table_name))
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
    let store =
        snapshot::open_tracked_store(&mut metadata, database_id, &mut source, directory, false)?;
    let target = PollTarget::new(source, store).map_err(display)?;
    let metadata_path = state.metadata_path().map_err(display)?.to_path_buf();
    drop(metadata);

    let mode = effective_mode(&database);
    let rows = match mode {
        "cdc" => run_cdc_reconciliation(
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
        "polling" => run_poll_cycle(
            &pool,
            &metadata_path,
            database_id,
            &report,
            vec![target],
            PollOptions {
                force: true,
                reconcile: true,
                ..PollOptions::default()
            },
        )
        .await
        .map_err(display)?
        .tables
        .into_iter()
        .map(|outcome| outcome.ingested + outcome.tombstones)
        .sum::<usize>(),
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
    state.release_job(database_id);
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
        format!("{table} is paused: its changes are skipped, not kept, until it is resumed"),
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
    state
        .acquire_operator_job(
            &database_id,
            "a table removal",
            crate::state::Preempt::Yield,
        )
        .await?;
    let removed = remove_absent_table(&state, &database_id, &table).await;
    state.release_job(&database_id);
    removed?;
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
    let database = state
        .metadata()?
        .database(database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("database does not exist"))?;
    let dsn = state.decrypt_dsn(&database.encrypted_dsn)?;
    let pool = Pool::new(crate::dsn::source_opts(&dsn).map_err(ApiError::bad_request)?);
    let report = refreshed_probe(state, database_id, &pool, &database.name).await;
    let _ = pool.disconnect().await;
    let report = report.map_err(|error| {
        ApiError::unavailable(format!(
            "could not confirm the source no longer has {table}: {error}"
        ))
    })?;
    if report
        .tables
        .iter()
        .any(|source| source.name.eq_ignore_ascii_case(table))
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
        std::fs::rename(&directory, &retired).map_err(ApiError::internal)?;
        pintail_store::publish_changes_under(&directory);
        std::fs::remove_dir_all(&retired).map_err(ApiError::internal)?;
        pintail_store::sync_directory(&root).map_err(ApiError::internal)?;
    }
    state
        .metadata()?
        .remove_table(database_id, table)
        .map_err(ApiError::internal)?;
    Ok(())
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
    require_table(state, database_id, table_name)?;
    state.require_replicated(database_id, "a table pause")?;
    state
        .metadata()?
        .tables(database_id)
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|table| table.name.eq_ignore_ascii_case(table_name))
        .map(|table| table.name)
        .ok_or_else(|| ApiError::not_found("table does not exist"))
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
    metadata
        .tables(database_id)
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|table| table.name)
        .find(|name| name.eq_ignore_ascii_case(table_name))
        .ok_or_else(|| ApiError::not_found("table does not exist"))
}

/// Re-probes the source and persists the fresh report before a repair job
/// uses a table definition.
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
) -> Result<ProbeReport, CopyFailure> {
    let refreshed = pintail_probe::probe(pool, database_name)
        .await
        .map_err(|error| CopyFailure {
            message: display(&error),
            source_unavailable: error.source_unavailable(),
        })?;
    let encoded = serde_json::to_string(&refreshed).map_err(display)?;
    state
        .metadata()
        .map_err(display)?
        .refresh_database_probe_json(database_id, &encoded, &Utc::now().to_rfc3339())
        .map_err(display)?;
    Ok(refreshed)
}

fn effective_mode(database: &DatabaseRecord) -> &str {
    database
        .effective_mode
        .as_deref()
        .unwrap_or(database.mode.as_str())
}

fn duration_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn display(error: impl std::fmt::Display) -> String {
    error.to_string()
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
