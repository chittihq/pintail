use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use anyhow::Context as _;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::Utc;
use pintail_backup::{
    BackupSource, S3Destination, SegmentCheck, SourceSegment, SourceTable, build_s3,
    create_backup_checked, load_manifest, restore_backup, validate_prefix,
};
use pintail_meta::{
    BackupConfigRecord, BackupRecord, NewBackup, NewBackupConfig, PolledSource, RestoredCheckpoint,
    RestoredDatabase, RestoredSchemaVersion, RestoredTable, SourceMark, TableRecord,
};
use pintail_probe::ProbeReport;
use pintail_store::{BackupSegment, StoreOptions, TableSnapshot, TableStore};
use serde::{Deserialize, Serialize};

use crate::{
    ApiState, audit,
    auth::AuthPrincipal,
    error::ApiError,
    events::ApiEvent,
    snapshot::table_directory,
    state::{JobClaim, panic_point, run_job, spawn_job},
};

type EncryptedCredentials = (Option<Vec<u8>>, Option<Vec<u8>>);

#[derive(Serialize)]
#[allow(clippy::struct_excessive_bools)] // serialization DTO mirrors the API contract
pub(crate) struct BackupConfigResponse {
    configured: bool,
    bucket: String,
    prefix: String,
    endpoint: Option<String>,
    region: String,
    schedule_minutes: u64,
    enabled: bool,
    retain_count: u64,
    verify_restore: bool,
    full_every: u64,
    credentials_configured: bool,
    updated_at: String,
}

#[derive(Deserialize)]
pub(crate) struct BackupConfigRequest {
    bucket: String,
    prefix: String,
    endpoint: Option<String>,
    #[serde(default = "default_region")]
    region: String,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    #[serde(default)]
    clear_credentials: bool,
    #[serde(default = "default_schedule")]
    schedule_minutes: u64,
    #[serde(default = "enabled")]
    enabled: bool,
    /// Restore each completed backup into a scratch directory and record
    /// the checksum-verified outcome on the backup row.
    #[serde(default)]
    verify_restore: bool,
    /// Force a full backup every Nth scheduled run; zero chains
    /// incrementals after the first full indefinitely.
    #[serde(default)]
    full_every: u64,
    /// Completed backups to keep; zero keeps everything.
    #[serde(default)]
    retain_count: u64,
}

#[derive(Deserialize)]
pub(crate) struct StartBackupRequest {
    #[serde(default)]
    full: bool,
}

#[derive(Serialize)]
pub(crate) struct AcceptedBackup {
    id: String,
    kind: String,
    state: &'static str,
}

#[derive(Serialize)]
pub(crate) struct BackupResponse {
    id: String,
    database_id: String,
    kind: String,
    parent_id: Option<String>,
    object_prefix: String,
    status: String,
    bytes: u64,
    object_count: u64,
    error: Option<String>,
    started_at: String,
    completed_at: Option<String>,
    verified_at: Option<String>,
    verify_error: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct RestoreRequest {
    backup_id: String,
    name: String,
}

#[derive(Serialize)]
pub(crate) struct RestoreResponse {
    database_id: String,
    backup_id: String,
    state: &'static str,
    restored_bytes: u64,
    restored_objects: u64,
    restored_backup_created_at: String,
    data_age_seconds: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct ControlPlane {
    database: ControlDatabase,
    tables: Vec<ControlTable>,
    checkpoint: Option<ControlCheckpoint>,
    /// What the server the rows came from calls itself: a restored database
    /// asks before it goes on with another. Absent in a backup made by a
    /// release before 0.1.9.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_server: Option<String>,
    /// What is kept about it for the position, by the name of the mark: how
    /// its log files began among it, by which a server without a UUID is known.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    source_marks: BTreeMap<String, String>,
    /// The other servers a polled database is known to be the same on, and
    /// the transactions seen there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_also: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_seen: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct ControlDatabase {
    name: String,
    effective_mode: String,
    probe_json: String,
}

#[derive(Deserialize, Serialize)]
struct ControlTable {
    name: String,
    primary_key_json: Option<String>,
    cursor_column: Option<String>,
    sort_key_json: Option<String>,
    rows_synced: u64,
    schema_version: u32,
    soft_delete_column: Option<String>,
    /// Every schema generation the table has been through, oldest first.
    /// The store's segments are written under these shapes, so a restore
    /// without them cannot open a table that has seen DDL. Empty in
    /// backups taken before the history was carried.
    #[serde(default)]
    schema_history: Vec<ControlSchemaVersion>,
}

#[derive(Deserialize, Serialize)]
struct ControlSchemaVersion {
    version: u32,
    ddl_text: Option<String>,
    columns_json: String,
    applied_at: String,
}

#[derive(Deserialize, Serialize)]
struct ControlCheckpoint {
    kind: String,
    gtid_set: Option<String>,
    binlog_file: Option<String>,
    binlog_pos: Option<u64>,
}

pub(crate) async fn get_config(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
) -> Result<Json<BackupConfigResponse>, ApiError> {
    principal.require_scope("read")?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    ensure_database(&state, &database_id)?;
    let config = state
        .metadata()?
        .backup_config(&database_id)
        .map_err(ApiError::internal)?;
    Ok(Json(
        config.map_or_else(BackupConfigResponse::default, Into::into),
    ))
}

pub(crate) async fn put_config(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
    Json(request): Json<BackupConfigRequest>,
) -> Result<Json<BackupConfigResponse>, ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    ensure_database(&state, &database_id)?;
    validate_prefix(&request.prefix).map_err(bad_request)?;
    if request.schedule_minutes == 0 {
        return Err(ApiError::bad_request(
            "backup schedule must be at least one minute",
        ));
    }
    if request.access_key_id.is_some() != request.secret_access_key.is_some() {
        return Err(ApiError::bad_request(
            "backup access key ID and secret must be provided together",
        ));
    }
    let metadata = state.metadata()?;
    let existing = metadata
        .backup_config(&database_id)
        .map_err(ApiError::internal)?;
    let (access_key, secret) = encrypted_credentials(&state, &request, existing.as_ref())?;
    let now = Utc::now().to_rfc3339();
    metadata
        .upsert_backup_config(&NewBackupConfig {
            database_id: &database_id,
            bucket: request.bucket.trim(),
            prefix: &request.prefix,
            endpoint: request.endpoint.as_deref(),
            region: request.region.trim(),
            encrypted_access_key_id: access_key.as_deref(),
            encrypted_secret_access_key: secret.as_deref(),
            schedule_minutes: request.schedule_minutes,
            enabled: request.enabled,
            retain_count: request.retain_count,
            verify_restore: request.verify_restore,
            full_every: request.full_every,
            now: &now,
        })
        .map_err(bad_request)?;
    let saved = metadata
        .backup_config(&database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::internal("saved backup configuration disappeared"))?;
    audit::record(
        &state,
        &principal,
        "backup_config.update",
        Some(("database", &database_id)),
        Some(serde_json::json!({"bucket": saved.bucket, "enabled": saved.enabled})),
    );
    Ok(Json(saved.into()))
}

pub(crate) async fn list(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
) -> Result<Json<Vec<BackupResponse>>, ApiError> {
    principal.require_scope("read")?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    ensure_database(&state, &database_id)?;
    let backups = state
        .metadata()?
        .backups(&database_id, 100)
        .map_err(ApiError::internal)?
        .into_iter()
        .map(BackupResponse::from)
        .collect();
    Ok(Json(backups))
}

pub(crate) async fn start(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
    payload: Option<Json<StartBackupRequest>>,
) -> Result<(StatusCode, Json<AcceptedBackup>), ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    let force_full = payload.is_some_and(|Json(request)| request.full);
    let claim = state
        .acquire_operator_job(&database_id, "a backup", crate::state::Preempt::Yield)
        .await?;
    let accepted = start_job(&state, &database_id, force_full, claim)?;
    audit::record(
        &state,
        &principal,
        "backup.start",
        Some(("database", &database_id)),
        Some(serde_json::json!({"kind": accepted.kind})),
    );
    Ok((StatusCode::ACCEPTED, Json(accepted)))
}

pub(crate) fn start_scheduled_if_due(
    state: &ApiState,
    database_id: &str,
) -> Result<bool, ApiError> {
    let metadata = state.metadata()?;
    let Some(config) = metadata
        .backup_config(database_id)
        .map_err(ApiError::internal)?
        .filter(|config| config.enabled)
    else {
        return Ok(false);
    };
    let last_started = metadata
        .backups(database_id, 1)
        .map_err(ApiError::internal)?
        .into_iter()
        .next()
        .and_then(|backup| chrono::DateTime::parse_from_rfc3339(&backup.started_at).ok())
        .map(|started| started.with_timezone(&Utc));
    let due = last_started.is_none_or(|started| {
        Utc::now().signed_duration_since(started).num_minutes()
            >= i64::try_from(config.schedule_minutes).unwrap_or(i64::MAX)
    });
    if !due {
        return Ok(false);
    }
    // Force a full every Nth scheduled run: the completed chain since (and
    // including) the last full reaching the cadence resets it.
    let force_full = config.full_every > 0 && {
        let mut chain = 0_u64;
        let mut saw_full = false;
        for backup in metadata
            .backups(database_id, 1_000)
            .map_err(ApiError::internal)?
        {
            if backup.status != "completed" {
                continue;
            }
            chain += 1;
            if backup.kind == "full" {
                saw_full = true;
                break;
            }
        }
        saw_full && chain >= config.full_every
    };
    drop(metadata);
    // Not while an operator action waits for the slot.
    let claim = state.acquire_automatic_job(database_id, "a scheduled backup")?;
    start_job(state, database_id, force_full, claim).map(|_| true)
}

/// Journals a backup and detaches its worker, which holds the job slot from
/// here on.
fn start_job(
    state: &ApiState,
    database_id: &str,
    force_full: bool,
    claim: JobClaim,
) -> Result<AcceptedBackup, ApiError> {
    let metadata = state.metadata()?;
    let configured = metadata
        .backup_config(database_id)
        .map_err(ApiError::internal)?;
    if configured.is_none() {
        return Err(ApiError::conflict(
            "configure a backup destination before starting a backup",
        ));
    }
    let parent = metadata
        .latest_completed_backup(database_id)
        .map_err(ApiError::internal)?;
    let kind = if force_full || parent.is_none() {
        "full"
    } else {
        "incremental"
    };
    let parent_id = (kind == "incremental")
        .then(|| parent.as_ref().map(|record| record.id.clone()))
        .flatten();
    let id = crate::state::random_identifier("backup_", 16);
    let config = metadata
        .backup_config(database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::internal("backup configuration disappeared"))?;
    let object_prefix = format!("{}/{database_id}/{id}", config.prefix);
    metadata
        .start_backup(&NewBackup {
            id: &id,
            database_id,
            kind,
            parent_id: parent_id.as_deref(),
            object_prefix: &object_prefix,
            started_at: &Utc::now().to_rfc3339(),
        })
        .map_err(ApiError::internal)?;

    let job_state = state.clone();
    let job_database = database_id.to_owned();
    let job_id = id.clone();
    let job_kind = kind.to_owned();
    spawn_job("backup", claim, move |claim| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let job = complete_backup_job(&job_state, &job_database, &job_id, &job_kind);
        if let Err(error) = run_job(runtime, job) {
            finish_backup_error(&job_state, &job_database, &job_id, &error);
        }
        drop(claim);
    })
    .map_err(|(error, _claim)| {
        finish_backup_error(state, database_id, &id, &error);
        ApiError::unavailable(format!("could not start backup worker: {error}"))
    })?;
    Ok(AcceptedBackup {
        id,
        kind: kind.to_owned(),
        state: "running",
    })
}

pub(crate) async fn restore(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(database_id): Path<String>,
    Json(request): Json<RestoreRequest>,
) -> Result<(StatusCode, Json<RestoreResponse>), ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&database_id)?;
    crate::databases::load_database(&state, &principal, &database_id)?;
    ensure_database(&state, &database_id)?;
    let name = request.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "restored database name cannot be empty",
        ));
    }
    // Checked before anything is downloaded, so a caller with no workspace
    // leaves no restored files behind.
    let workspace_id = principal.require_workspace()?;
    let metadata = state.metadata()?;
    let record = metadata
        .backups(&database_id, 1_000)
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|backup| backup.id == request.backup_id && backup.status == "completed")
        .ok_or_else(|| ApiError::not_found("completed backup does not exist"))?;
    let config = metadata
        .backup_config(&database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::conflict("backup configuration does not exist"))?;
    let destination = destination(&state, &config)?;
    let store = build_s3(&destination).map_err(bad_request)?;
    let manifest = load_manifest(store.as_ref(), &config.prefix, &database_id, &record.id)
        .await
        .map_err(unavailable)?;
    let backup_created_at = chrono::DateTime::parse_from_rfc3339(&manifest.created_at)
        .map_err(unavailable)?
        .to_rfc3339();
    let control: ControlPlane =
        serde_json::from_value(manifest.control_plane.clone()).map_err(ApiError::internal)?;
    let restored_id = crate::state::random_identifier("db_", 12);
    let target = state.data_dir()?.join("databases").join(&restored_id);
    let restored = restore_backup(store.as_ref(), manifest, &target)
        .await
        .map_err(unavailable)?;
    // Without a workspace the restored row would keep a NULL workspace_id,
    // and every dashboard listing filters on `workspace_id = ?`: a database
    // nothing could ever show, with no UI to assign it afterwards. It joins
    // the workspace of the backup it was restored from, which is the one
    // the caller is scoped to, in the same transaction that registers it.
    register_restore(
        &metadata,
        &restored_id,
        name,
        workspace_id,
        &control,
        &backup_created_at,
    )
    .map_err(ApiError::internal)?;
    state.publish(ApiEvent::database(
        "backup.restored",
        &restored_id,
        format!("restored backup {} side-by-side", record.id),
    ));
    audit::record(
        &state,
        &principal,
        "backup.restore",
        Some(("database", &restored_id)),
        Some(serde_json::json!({"source_database_id": database_id, "backup_id": record.id})),
    );
    Ok((
        StatusCode::CREATED,
        Json(RestoreResponse {
            database_id: restored_id,
            backup_id: record.id,
            state: "restored",
            restored_bytes: restored.restored_bytes,
            restored_objects: restored.restored_objects,
            data_age_seconds: restored_data_age(Some(&backup_created_at), "restored", Utc::now()),
            restored_backup_created_at: backup_created_at,
        }),
    ))
}

async fn complete_backup_job(state: &ApiState, database_id: &str, backup_id: &str, kind: &str) {
    panic_point("backup", database_id);
    let started = Instant::now();
    let result = run_backup_job(state, database_id, backup_id, kind).await;
    match result {
        Ok(summary) => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.finish_backup(
                    backup_id,
                    "completed",
                    summary.uploaded_bytes,
                    summary.uploaded_objects,
                    None,
                    &Utc::now().to_rfc3339(),
                );
            }
            state.publish(ApiEvent::database(
                "backup.completed",
                database_id,
                format!(
                    "{kind} backup {backup_id} uploaded {} objects in {} ms",
                    summary.uploaded_objects,
                    elapsed_ms(started)
                ),
            ));
            if let Err(error) = apply_backup_retention(state, database_id).await {
                state.publish(ApiEvent::database(
                    "backup.retention.error",
                    database_id,
                    error,
                ));
            }
            verify_backup_if_configured(state, database_id, backup_id).await;
        }
        Err(error) => finish_backup_error(state, database_id, backup_id, &error),
    }
}

/// Restores a just-completed backup into a scratch directory when the
/// configuration asks for validation — a full download with every object
/// checksummed — recording the outcome on the backup row. Failures never
/// fail the backup itself.
async fn verify_backup_if_configured(state: &ApiState, database_id: &str, backup_id: &str) {
    let outcome = run_backup_verification(state, database_id, backup_id).await;
    match outcome {
        Ok(false) => {}
        Ok(true) => {
            if let Ok(metadata) = state.metadata() {
                let _ =
                    metadata.record_backup_verification(backup_id, None, &Utc::now().to_rfc3339());
            }
            state.publish(ApiEvent::database(
                "backup.verified",
                database_id,
                format!("backup {backup_id} restore-validated"),
            ));
        }
        Err(error) => {
            if let Ok(metadata) = state.metadata() {
                let _ = metadata.record_backup_verification(
                    backup_id,
                    Some(&error),
                    &Utc::now().to_rfc3339(),
                );
            }
            state.publish(ApiEvent::database(
                "backup.verify.error",
                database_id,
                error,
            ));
        }
    }
}

/// Returns Ok(false) when validation is not configured, Ok(true) on a
/// checksum-clean scratch restore.
async fn run_backup_verification(
    state: &ApiState,
    database_id: &str,
    backup_id: &str,
) -> Result<bool, String> {
    fn display(error: impl std::fmt::Display) -> String {
        error.to_string()
    }
    let metadata = state.metadata().map_err(display)?;
    let Some(config) = metadata
        .backup_config(database_id)
        .map_err(display)?
        .filter(|config| config.verify_restore)
    else {
        return Ok(false);
    };
    let destination = destination(state, &config).map_err(display)?;
    let store = build_s3(&destination).map_err(display)?;
    let manifest = load_manifest(store.as_ref(), &config.prefix, database_id, backup_id)
        .await
        .map_err(display)?;
    let scratch = state
        .data_dir()
        .map_err(display)?
        .join("verify")
        .join(backup_id);
    if scratch.exists() {
        std::fs::remove_dir_all(&scratch).map_err(display)?;
    }
    let result = restore_backup(store.as_ref(), manifest, &scratch)
        .await
        .map_err(display);
    let _cleanup = std::fs::remove_dir_all(&scratch);
    result.map(|_| true)
}

/// Prunes completed backups beyond the configured retention, keeping every
/// ancestor a retained incremental depends on and every object a retained
/// manifest still references. Children delete before parents so the
/// `parent_id` foreign key never blocks the sweep.
async fn apply_backup_retention(state: &ApiState, database_id: &str) -> Result<(), String> {
    fn display(error: impl std::fmt::Display) -> String {
        error.to_string()
    }
    let metadata = state.metadata().map_err(display)?;
    let Some(config) = metadata.backup_config(database_id).map_err(display)? else {
        return Ok(());
    };
    if config.retain_count == 0 {
        return Ok(());
    }
    let mut completed: Vec<_> = metadata
        .backups(database_id, 100_000)
        .map_err(display)?
        .into_iter()
        .filter(|backup| backup.status == "completed")
        .collect();
    // backups() already orders newest first.
    let retain = usize::try_from(config.retain_count).unwrap_or(usize::MAX);
    if completed.len() <= retain {
        return Ok(());
    }
    let by_id: std::collections::HashMap<String, Option<String>> = completed
        .iter()
        .map(|backup| (backup.id.clone(), backup.parent_id.clone()))
        .collect();
    let mut keep: std::collections::HashSet<String> = std::collections::HashSet::new();
    for backup in completed.iter().take(retain) {
        let mut cursor = Some(backup.id.clone());
        while let Some(id) = cursor {
            if !keep.insert(id.clone()) {
                break;
            }
            cursor = by_id.get(&id).cloned().flatten();
        }
    }
    completed.retain(|backup| !keep.contains(&backup.id));
    if completed.is_empty() {
        return Ok(());
    }
    let destination = destination(state, &config).map_err(|error| error.to_string())?;
    let store = pintail_backup::build_s3(&destination).map_err(display)?;
    let mut retained_keys = std::collections::HashSet::new();
    for id in &keep {
        let manifest =
            pintail_backup::load_manifest(store.as_ref(), &config.prefix, database_id, id)
                .await
                .map_err(display)?;
        retained_keys.extend(pintail_backup::manifest_object_keys(&manifest));
    }
    // Newest pruned first: a pruned child always deletes before its pruned
    // parent.
    let mut pruned = 0_usize;
    for backup in &completed {
        pintail_backup::delete_backup(
            store.as_ref(),
            &config.prefix,
            database_id,
            &backup.id,
            &retained_keys,
        )
        .await
        .map_err(display)?;
        metadata.delete_backup_record(&backup.id).map_err(display)?;
        pruned += 1;
    }
    state.publish(ApiEvent::database(
        "backup.retention",
        database_id,
        format!(
            "retention pruned {pruned} backups, keeping {} completed",
            keep.len()
        ),
    ));
    Ok(())
}

async fn run_backup_job(
    state: &ApiState,
    database_id: &str,
    backup_id: &str,
    kind: &str,
) -> Result<pintail_backup::BackupSummary, ApiError> {
    let metadata = state.metadata()?;
    let database = metadata
        .database(database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("database does not exist"))?;
    let report: ProbeReport = serde_json::from_str(
        database
            .probe_json
            .as_deref()
            .ok_or_else(|| ApiError::conflict("database has not been probed"))?,
    )
    .map_err(ApiError::internal)?;
    let records = metadata.tables(database_id).map_err(ApiError::internal)?;
    let checkpoint = metadata
        .snapshot_checkpoint(database_id)
        .map_err(ApiError::internal)?;
    let control = control_plane(&metadata, &database, &records, checkpoint.as_ref())?;
    let config = metadata
        .backup_config(database_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::conflict("backup configuration does not exist"))?;
    let destination = destination(state, &config)?;
    let object_store = build_s3(&destination).map_err(bad_request)?;
    let parent_record = (kind == "incremental")
        .then(|| {
            metadata
                .latest_completed_backup(database_id)
                .map_err(ApiError::internal)
        })
        .transpose()?
        .flatten();
    let parent = if let Some(parent) = &parent_record {
        Some(
            load_manifest(
                object_store.as_ref(),
                &config.prefix,
                database_id,
                &parent.id,
            )
            .await
            .map_err(unavailable)?,
        )
    } else {
        None
    };
    drop(metadata);

    let PinnedTables {
        tables,
        pins: _pins,
        segments,
    } = pinned_tables(state, database_id, &report, &records, &control)?;
    let source = BackupSource {
        database_id: database_id.to_owned(),
        backup_id: backup_id.to_owned(),
        parent_id: parent_record.map(|record| record.id),
        control_plane: serde_json::to_value(control).map_err(ApiError::internal)?,
        tables,
    };
    let (_, summary) = create_backup_checked(
        object_store,
        &config.prefix,
        source,
        parent.as_ref(),
        segment_check(segments),
    )
    .await
    .map_err(unavailable)?;
    Ok(summary)
}

/// The tables a backup copies, each pinned at one generation.
#[derive(Default)]
struct PinnedTables {
    tables: Vec<SourceTable>,
    /// Keeps the segments from being reclaimed while they are copied.
    pins: Vec<TableSnapshot>,
    segments: HashMap<PathBuf, BackupSegment>,
}

impl PinnedTables {
    fn pin(
        &mut self,
        name: &str,
        directory_name: String,
        mut store: TableStore,
    ) -> Result<(), ApiError> {
        store.flush().map_err(unavailable)?;
        let snapshot = store.snapshot();
        let artifacts = snapshot.backup_artifacts().map_err(ApiError::internal)?;
        let segments = artifacts
            .segments()
            .iter()
            .map(|segment| SourceSegment {
                file_name: segment.file_name().to_owned(),
                path: segment.path().to_path_buf(),
            })
            .collect();
        self.segments.extend(
            artifacts
                .segments()
                .iter()
                .map(|segment| (segment.path().to_path_buf(), segment.clone())),
        );
        self.tables.push(SourceTable {
            name: name.to_owned(),
            directory_name,
            manifest: artifacts.manifest().to_vec(),
            segments,
        });
        self.pins.push(snapshot);
        Ok(())
    }
}

/// Has every segment a backup copies read in full and held to its own
/// checksums. Opening the table does not do that: it checks no block, and
/// passes over a file it checked before.
fn segment_check(segments: HashMap<PathBuf, BackupSegment>) -> SegmentCheck {
    Arc::new(move |path| {
        let segment = segments
            .get(path)
            .with_context(|| format!("{} was not pinned for this backup", path.display()))?;
        Ok(segment.check()?)
    })
}

fn pinned_tables(
    state: &ApiState,
    database_id: &str,
    report: &ProbeReport,
    records: &[TableRecord],
    control: &ControlPlane,
) -> Result<PinnedTables, ApiError> {
    let history_by_name = control
        .tables
        .iter()
        .map(|table| (report.names().key(&table.name), &table.schema_history))
        .collect::<BTreeMap<_, _>>();
    let by_name = records
        .iter()
        .map(|record| (report.names().key(&record.name), record))
        .collect::<BTreeMap<_, _>>();
    let root = state
        .data_dir()?
        .join("databases")
        .join(database_id)
        .join("tables");
    let mut pinned = PinnedTables::default();
    for source in &report.tables {
        if !by_name.contains_key(&report.names().key(&source.name)) {
            continue;
        }
        let directory = table_directory(&root, &source.name);
        let directory_name = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| ApiError::internal("table directory is not valid UTF-8"))?
            .to_owned();
        // The store is opened under the table's current schema generation,
        // as the query path opens it: the probe's columns at version 1 do
        // not describe a table that has seen DDL.
        let mut source = source.clone();
        let latest = history_by_name
            .get(&report.names().key(&source.name))
            .and_then(|history| history.last());
        let version = latest.map_or(1, |record| record.version);
        if let Some(record) = latest {
            source.columns =
                serde_json::from_str(&record.columns_json).map_err(ApiError::internal)?;
        }
        let store = TableStore::open(
            &directory,
            source
                .table_schema_with_version(version)
                .map_err(ApiError::internal)?,
            StoreOptions::default(),
        )
        .map_err(unavailable)?;
        pinned.pin(&source.name, directory_name, store)?;
    }
    Ok(pinned)
}

fn control_plane(
    metadata: &pintail_meta::MetaStore,
    database: &pintail_meta::DatabaseRecord,
    tables: &[TableRecord],
    checkpoint: Option<&pintail_meta::SnapshotCheckpointRecord>,
) -> Result<ControlPlane, ApiError> {
    let mut control_tables = Vec::with_capacity(tables.len());
    for table in tables {
        let schema_history = metadata
            .schema_history(&database.id, &table.name)
            .map_err(ApiError::internal)?
            .into_iter()
            .map(|record| ControlSchemaVersion {
                version: record.version,
                ddl_text: record.ddl_text,
                columns_json: record.columns_json,
                applied_at: record.applied_at,
            })
            .collect();
        control_tables.push(ControlTable {
            name: table.name.clone(),
            primary_key_json: table.primary_key_json.clone(),
            cursor_column: table.cursor_column.clone(),
            sort_key_json: table.sort_key_json.clone(),
            rows_synced: table.rows_synced,
            schema_version: table.schema_version,
            soft_delete_column: table.soft_delete_column.clone(),
            schema_history,
        });
    }
    let polled = metadata
        .polled_source(&database.id)
        .map_err(ApiError::internal)?;
    let mut source_marks = BTreeMap::new();
    for mark in SourceMark::ALL {
        if let Some(value) = metadata
            .source_mark(mark, &database.id)
            .map_err(ApiError::internal)?
        {
            source_marks.insert(mark.name().to_owned(), value);
        }
    }
    Ok(ControlPlane {
        database: ControlDatabase {
            name: database.name.clone(),
            effective_mode: database
                .effective_mode
                .clone()
                .filter(|mode| matches!(mode.as_str(), "cdc" | "polling"))
                .ok_or_else(|| ApiError::conflict("database is not ready for backup"))?,
            probe_json: database
                .probe_json
                .clone()
                .ok_or_else(|| ApiError::conflict("database has not been probed"))?,
        },
        tables: control_tables,
        checkpoint: checkpoint.map(|checkpoint| ControlCheckpoint {
            kind: checkpoint.kind.clone(),
            gtid_set: checkpoint.gtid_set.clone(),
            binlog_file: checkpoint.binlog_file.clone(),
            binlog_pos: checkpoint.binlog_pos,
        }),
        source_server: metadata
            .source_server(&database.id)
            .map_err(ApiError::internal)?,
        source_marks,
        source_also: polled.also,
        source_seen: polled.seen,
    })
}

fn register_restore(
    metadata: &pintail_meta::MetaStore,
    database_id: &str,
    name: &str,
    workspace_id: &str,
    control: &ControlPlane,
    backup_created_at: &str,
) -> anyhow::Result<()> {
    let tables = control
        .tables
        .iter()
        .map(|table| RestoredTable {
            name: &table.name,
            primary_key_json: table.primary_key_json.as_deref(),
            cursor_column: table.cursor_column.as_deref(),
            sort_key_json: table.sort_key_json.as_deref(),
            rows_synced: table.rows_synced,
            schema_version: table.schema_version,
            soft_delete_column: table.soft_delete_column.as_deref(),
            // The restored segments were written under these generations;
            // without them the restored tables open at version 1 and cannot
            // read their own files once the source has seen DDL.
            schema_history: table
                .schema_history
                .iter()
                .map(|record| RestoredSchemaVersion {
                    version: record.version,
                    ddl_text: record.ddl_text.as_deref(),
                    columns_json: &record.columns_json,
                    applied_at: &record.applied_at,
                })
                .collect(),
        })
        .collect::<Vec<_>>();
    let checkpoint = control
        .checkpoint
        .as_ref()
        .map(|checkpoint| RestoredCheckpoint {
            kind: &checkpoint.kind,
            gtid_set: checkpoint.gtid_set.as_deref(),
            binlog_file: checkpoint.binlog_file.as_deref(),
            binlog_pos: checkpoint.binlog_pos,
        });
    metadata.register_restored_database(&RestoredDatabase {
        backup_created_at,
        id: database_id,
        name,
        probe_json: &control.database.probe_json,
        effective_mode: &control.database.effective_mode,
        tables: &tables,
        checkpoint,
        now: &Utc::now().to_rfc3339(),
        workspace_id: Some(workspace_id),
    })?;
    if let Some(server) = &control.source_server {
        metadata.set_source_server(database_id, server)?;
    }
    let polled = PolledSource {
        also: control.source_also.clone(),
        seen: control.source_seen.clone(),
        // That was for the connection it had.
        any_host: None,
    };
    metadata.set_polled_source(database_id, &polled)?;
    for mark in SourceMark::ALL {
        if let Some(value) = control.source_marks.get(mark.name()) {
            metadata.set_source_mark(mark, database_id, Some(value))?;
        }
    }
    Ok(())
}

fn destination(state: &ApiState, config: &BackupConfigRecord) -> Result<S3Destination, ApiError> {
    let access_key_id = config
        .encrypted_access_key_id
        .as_deref()
        .map(|secret| state.decrypt_secret(secret))
        .transpose()?;
    let secret_access_key = config
        .encrypted_secret_access_key
        .as_deref()
        .map(|secret| state.decrypt_secret(secret))
        .transpose()?;
    Ok(S3Destination {
        bucket: config.bucket.clone(),
        prefix: config.prefix.clone(),
        endpoint: config.endpoint.clone(),
        region: config.region.clone(),
        access_key_id,
        secret_access_key,
    })
}

fn encrypted_credentials(
    state: &ApiState,
    request: &BackupConfigRequest,
    existing: Option<&BackupConfigRecord>,
) -> Result<EncryptedCredentials, ApiError> {
    if request.clear_credentials {
        return Ok((None, None));
    }
    if let (Some(access_key), Some(secret)) = (
        request.access_key_id.as_deref(),
        request.secret_access_key.as_deref(),
    ) {
        return Ok((
            Some(state.encrypt_secret(access_key)?),
            Some(state.encrypt_secret(secret)?),
        ));
    }
    Ok(existing.map_or((None, None), |config| {
        (
            config.encrypted_access_key_id.clone(),
            config.encrypted_secret_access_key.clone(),
        )
    }))
}

fn ensure_database(state: &ApiState, database_id: &str) -> Result<(), ApiError> {
    if state
        .metadata()?
        .database(database_id)
        .map_err(ApiError::internal)?
        .is_some()
    {
        Ok(())
    } else {
        Err(ApiError::not_found("database does not exist"))
    }
}

fn finish_backup_error(
    state: &ApiState,
    database_id: &str,
    backup_id: &str,
    error: &impl std::fmt::Display,
) {
    let message = error.to_string();
    if let Ok(metadata) = state.metadata() {
        let _ = metadata.finish_backup(
            backup_id,
            "error",
            0,
            0,
            Some(&message),
            &Utc::now().to_rfc3339(),
        );
    }
    state.publish(ApiEvent::database("backup.error", database_id, message));
}

impl From<BackupConfigRecord> for BackupConfigResponse {
    fn from(config: BackupConfigRecord) -> Self {
        Self {
            configured: true,
            credentials_configured: config.encrypted_access_key_id.is_some(),
            bucket: config.bucket,
            prefix: config.prefix,
            endpoint: config.endpoint,
            region: config.region,
            schedule_minutes: config.schedule_minutes,
            enabled: config.enabled,
            retain_count: config.retain_count,
            verify_restore: config.verify_restore,
            full_every: config.full_every,
            updated_at: config.updated_at,
        }
    }
}

impl Default for BackupConfigResponse {
    fn default() -> Self {
        Self {
            configured: false,
            bucket: String::new(),
            prefix: "pintail".to_owned(),
            endpoint: None,
            region: default_region(),
            schedule_minutes: default_schedule(),
            enabled: false,
            retain_count: 0,
            verify_restore: false,
            full_every: 0,
            credentials_configured: false,
            updated_at: String::new(),
        }
    }
}

impl From<BackupRecord> for BackupResponse {
    fn from(backup: BackupRecord) -> Self {
        Self {
            id: backup.id,
            database_id: backup.database_id,
            kind: backup.kind,
            parent_id: backup.parent_id,
            object_prefix: backup.object_prefix,
            status: backup.status,
            bytes: backup.bytes,
            object_count: backup.object_count,
            error: backup.error,
            started_at: backup.started_at,
            completed_at: backup.completed_at,
            verified_at: backup.verified_at,
            verify_error: backup.verify_error,
        }
    }
}

fn default_region() -> String {
    "us-east-1".to_owned()
}

const fn default_schedule() -> u64 {
    1_440
}

const fn enabled() -> bool {
    true
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn bad_request(error: impl std::fmt::Display) -> ApiError {
    ApiError::bad_request(error.to_string())
}

fn unavailable(error: impl std::fmt::Display) -> ApiError {
    ApiError::unavailable(error.to_string())
}

/// Age of the installed backup, available only while the copy is restored.
pub(crate) fn restored_data_age(
    created_at: Option<&str>,
    state: &str,
    now: chrono::DateTime<Utc>,
) -> Option<u64> {
    if state != "restored" {
        return None;
    }
    let created = chrono::DateTime::parse_from_rfc3339(created_at?).ok()?;
    u64::try_from(now.signed_duration_since(created).num_seconds().max(0)).ok()
}

#[cfg(test)]
mod segment_check_tests {
    use std::sync::Mutex;

    use axum::{
        body::Bytes,
        http::{Method, Uri, header},
        response::IntoResponse as _,
    };
    use pintail_probe::{
        RecommendedMode, ServerIdentity, SourceCapabilities, SourceColumn, SourceFlavor, SourceKey,
        SourceTable as ProbedTable,
    };
    use pintail_types::{DataType, KeyMode, KeyPart, PrimaryKey, StoredRow, Value};

    use super::*;

    const DATABASE: &str = "db";

    type Objects = Arc<Mutex<BTreeMap<String, Bytes>>>;

    /// As much of an object store as a backup writes to. Returns where it
    /// listens and what it was given.
    async fn object_store() -> (String, Objects) {
        let objects = Objects::default();
        let given = Arc::clone(&objects);
        let app = axum::Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let given = Arc::clone(&given);
            async move {
                let mut given = given.lock().expect("objects");
                let headers = [
                    (header::ETAG, "\"stored\""),
                    (header::LAST_MODIFIED, "Fri, 11 Sep 2026 00:00:00 GMT"),
                ];
                if method == Method::PUT {
                    given.insert(uri.path().to_owned(), body);
                    return (StatusCode::OK, headers).into_response();
                }
                match given.get(uri.path()) {
                    Some(stored) if method == Method::GET => {
                        (StatusCode::OK, headers, stored.clone()).into_response()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let endpoint = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        (endpoint, objects)
    }

    fn column(id: u32, name: &str, data_type: DataType, mysql_type: &str) -> SourceColumn {
        SourceColumn {
            id,
            name: name.to_owned(),
            mysql_data_type: mysql_type.to_owned(),
            mysql_column_type: mysql_type.to_owned(),
            pintail_type: data_type,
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
        }
    }

    fn probed() -> ProbeReport {
        let notes = ProbedTable {
            name: "notes".to_owned(),
            engine: Some("InnoDB".to_owned()),
            estimated_rows: Some(0),
            rows_are_exact: false,
            columns: vec![
                column(1, "id", DataType::UInt64, "bigint unsigned"),
                column(2, "note", DataType::Utf8, "text"),
            ],
            key: SourceKey {
                mode: KeyMode::Primary,
                index_name: Some("PRIMARY".to_owned()),
                columns: vec!["id".to_owned()],
            },
            unique_keys: Vec::new(),
            requires_reconciliation: false,
            foreign_keys: Vec::new(),
            secondary_indexes: Vec::new(),
            warnings: Vec::new(),
            source_column_count: 0,
        };
        ProbeReport {
            database: "inventory".to_owned(),
            server: ServerIdentity {
                version: "8.4.0".to_owned(),
                version_comment: "MySQL Community Server".to_owned(),
                flavor: SourceFlavor::Mysql,
                time_zone: None,
            },
            variables: BTreeMap::new(),
            grants: Vec::new(),
            capabilities: SourceCapabilities {
                log_bin: true,
                row_binlog: true,
                full_row_image: true,
                full_row_metadata: false,
                replication_grants: true,
                global_read_lock: true,
                gtid_available: false,
                recommended_mode: RecommendedMode::Cdc,
                reasons: Vec::new(),
            },
            tables: vec![notes],
            warnings: Vec::new(),
        }
    }

    /// A replicated database with one table, backed up to `endpoint`.
    fn configured(data: &std::path::Path, endpoint: &str) -> ApiState {
        let state = ApiState::new(data, data.join("meta.db"), b"jwt-secret", &"11".repeat(32))
            .expect("state");
        let metadata = state.metadata().expect("metadata");
        let now = "2026-09-11T00:00:00Z";
        metadata
            .upsert_database(DATABASE, "inventory", b"unused", now)
            .expect("database");
        let report = serde_json::to_string(&probed()).expect("report");
        metadata
            .update_database_probe(DATABASE, &report, "cdc", now)
            .expect("probe");
        metadata
            .upsert_snapshot_table(DATABASE, "notes", Some(r#"["id"]"#), Some(r#"["id"]"#))
            .expect("table");
        metadata
            .set_database_replication_state(DATABASE, "cdc", now)
            .expect("replicating");
        let key = state.encrypt_secret("key").expect("key");
        let secret = state.encrypt_secret("secret").expect("secret");
        metadata
            .upsert_backup_config(&NewBackupConfig {
                database_id: DATABASE,
                bucket: "backups",
                prefix: "nightly",
                endpoint: Some(endpoint),
                region: "us-east-1",
                encrypted_access_key_id: Some(&key),
                encrypted_secret_access_key: Some(&secret),
                schedule_minutes: 1_440,
                enabled: true,
                retain_count: 0,
                verify_restore: false,
                full_every: 1,
                now,
            })
            .expect("configuration");
        state
    }

    /// A restored database asks before it goes on with another server than
    /// the one its rows came from.
    #[test]
    fn a_backup_carries_the_name_of_the_source() {
        let data = tempfile::tempdir().expect("data directory");
        let state = configured(data.path(), "http://127.0.0.1:1");
        let metadata = state.metadata().expect("metadata");
        metadata
            .create_workspace("workspace", "stock", "stock", "2026-12-24T00:00:00Z")
            .expect("a workspace");
        let several = PolledSource {
            also: vec!["mariadb-1:3306/2".to_owned(), "mariadb-2:3306/3".to_owned()],
            seen: Some("0-1-5".to_owned()),
            any_host: None,
        };
        for server in [None, Some("mariadb-0:3306/1")] {
            if let Some(server) = server {
                metadata
                    .set_source_server(DATABASE, server)
                    .expect("its server");
                metadata
                    .upsert_snapshot_checkpoint(
                        DATABASE,
                        "filepos",
                        None,
                        Some("bin.000007"),
                        Some(500),
                        "2026-12-24T00:00:00Z",
                    )
                    .expect("a position");
                metadata
                    .set_polled_source(DATABASE, &several)
                    .expect("the others");
                for mark in SourceMark::ALL {
                    metadata
                        .set_source_mark(mark, DATABASE, Some(mark.name()))
                        .expect("a mark");
                }
            }
            let database = metadata.database(DATABASE).expect("read").expect("there");
            let tables = metadata.tables(DATABASE).expect("tables");
            let at = metadata.snapshot_checkpoint(DATABASE).expect("read");
            let control = control_plane(&metadata, &database, &tables, at.as_ref());
            let manifest = serde_json::to_string(&control.expect("control plane")).expect("json");
            // A manifest from before 0.1.9 has no such entry.
            assert_eq!(manifest.contains("source_server"), server.is_some());
            let control = serde_json::from_str(&manifest).expect("read");
            let restored = format!("restored-{}", server.is_some());
            register_restore(
                &metadata,
                &restored,
                &restored,
                "workspace",
                &control,
                "2026-12-24T00:00:00Z",
            )
            .expect("restored");
            let of = metadata.source_server(&restored).expect("read");
            assert_eq!(of.as_deref(), server);
            let polled = metadata.polled_source(&restored).expect("read");
            let expected = server.map(|_| several.clone()).unwrap_or_default();
            assert_eq!(polled, expected);
            for mark in SourceMark::ALL {
                let kept = metadata.source_mark(mark, &restored).expect("read");
                assert_eq!(kept.as_deref(), server.map(|_| mark.name()));
            }
        }
    }

    /// The process holds the table's lock from the first check of its
    /// segments on, so the backup's own open looks at none of them again.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one table's history, step by step
    async fn a_backup_refuses_a_segment_damaged_since_the_table_was_opened() {
        pintail_store::retain_writer_locks();
        let data = tempfile::tempdir().expect("data directory");
        let (endpoint, objects) = object_store().await;
        let state = configured(data.path(), &endpoint);
        let root = data.path().join("databases").join(DATABASE).join("tables");
        let directory = table_directory(&root, "notes");
        let open = || {
            let schema = probed().tables[0].table_schema().expect("schema");
            TableStore::open(&directory, schema, StoreOptions::default()).expect("store")
        };
        let mut store = open();
        for id in 0..3 {
            let key = PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key");
            let note = Value::Utf8("a note of some length".repeat(20));
            store
                .ingest(vec![StoredRow::new(
                    key,
                    vec![Value::UInt64(id), note],
                    1,
                    false,
                )])
                .expect("ingest");
            store.flush().expect("flush");
        }
        let artifacts = store.snapshot().backup_artifacts().expect("artifacts");
        drop(store);
        drop(open());

        let published = |id: &str| {
            let manifest = format!("/backups/nightly/{DATABASE}/{id}/backup.json");
            objects.lock().expect("objects").contains_key(&manifest)
        };
        run_backup_job(&state, DATABASE, "healthy", "full")
            .await
            .expect("a healthy table");
        assert!(published("healthy"));

        let segment = &artifacts.segments()[1];
        let whole = std::fs::read(segment.path()).expect("segment");
        let mut flipped = whole.clone();
        // In a block, which only its own checksum covers.
        flipped[whole.len() / 3] ^= 1;
        for (id, damaged) in [
            ("truncated", &whole[..whole.len() / 2]),
            ("flipped", &flipped),
        ] {
            std::fs::write(segment.path(), damaged).expect("damage");
            let refused = run_backup_job(&state, DATABASE, id, "full")
                .await
                .expect_err("refused");
            let refused = format!("{refused:?}");
            assert!(refused.contains(segment.file_name()), "{refused}");
            assert!(!published(id), "no backup is published");
            std::fs::write(segment.path(), &whole).expect("repair");
        }
        run_backup_job(&state, DATABASE, "repaired", "full")
            .await
            .expect("a table made whole");
        assert!(published("repaired"));

        // An earlier release copied a damaged segment as it was. The next
        // backup finds the file its parent has, and does not take it over.
        let name = format!("/backups/nightly/{DATABASE}/repaired/backup.json");
        let digest = |bytes: &[u8]| {
            use sha2::Digest as _;
            let digest = sha2::Sha256::digest(bytes);
            digest.iter().fold(String::new(), |mut hex, byte| {
                use std::fmt::Write as _;
                write!(hex, "{byte:02x}").expect("write to a string");
                hex
            })
        };
        {
            let mut objects = objects.lock().expect("objects");
            let parent = std::str::from_utf8(&objects[&name])
                .expect("JSON")
                .to_owned();
            assert!(parent.contains(&digest(&whole)));
            let parent = parent.replace(&digest(&whole), &digest(&flipped));
            objects.insert(name, Bytes::from(parent));
        }
        let metadata = state.metadata().expect("metadata");
        let (now, later) = ("2026-09-11T01:00:00Z", "2026-09-11T01:00:01Z");
        metadata
            .start_backup(&pintail_meta::NewBackup {
                id: "repaired",
                database_id: DATABASE,
                kind: "full",
                parent_id: None,
                object_prefix: "nightly",
                started_at: now,
            })
            .expect("started");
        metadata
            .finish_backup("repaired", "completed", 1, 1, None, later)
            .expect("finished");
        std::fs::write(segment.path(), &flipped).expect("damage");
        let refused = run_backup_job(&state, DATABASE, "next", "incremental")
            .await
            .expect_err("refused");
        let refused = format!("{refused:?}");
        assert!(refused.contains(segment.file_name()), "{refused}");
        assert!(!published("next"));
        std::fs::write(segment.path(), &whole).expect("repair");
        let whole_again = run_backup_job(&state, DATABASE, "next", "incremental")
            .await
            .expect("a table made whole");
        assert!(published("next"));
        assert!(
            whole_again.uploaded_objects > 0,
            "the damaged copy is not kept"
        );
    }
}

#[cfg(test)]
mod restored_age_tests {
    use super::*;

    #[test]
    fn a_backup_from_before_schema_history_still_reads_and_a_new_one_carries_it() {
        let old = serde_json::json!({
            "name": "orders",
            "primary_key_json": null,
            "cursor_column": null,
            "sort_key_json": null,
            "rows_synced": 3,
            "schema_version": 1,
            "soft_delete_column": null,
        });
        let table: ControlTable = serde_json::from_value(old).expect("old control table");
        assert!(table.schema_history.is_empty());
        let mut new = serde_json::to_value(&table).expect("serialize");
        new["schema_history"] = serde_json::json!([{
            "version": 2,
            "ddl_text": "ALTER TABLE orders ADD COLUMN note TEXT",
            "columns_json": "[]",
            "applied_at": "2026-01-01T00:00:00Z",
        }]);
        let table: ControlTable = serde_json::from_value(new).expect("new control table");
        assert_eq!(table.schema_history.len(), 1);
        assert_eq!(table.schema_history[0].version, 2);
    }

    #[test]
    fn age_uses_backup_time_and_clamps_clock_skew() {
        let now = chrono::DateTime::parse_from_rfc3339("2024-02-03T02:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            restored_data_age(Some("2024-02-03T00:00:00Z"), "restored", now),
            Some(7200)
        );
        assert_eq!(
            restored_data_age(Some("2024-02-03T03:00:00Z"), "restored", now),
            Some(0)
        );
        assert_eq!(restored_data_age(None, "restored", now), None);
        assert_eq!(restored_data_age(Some("invalid"), "restored", now), None);
        assert_eq!(
            restored_data_age(Some("2024-02-03T00:00:00Z"), "streaming", now),
            None
        );
    }
}
