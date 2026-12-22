use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::Utc;
use mysql_async::prelude::Queryable as _;
use pintail_meta::{DatabaseRecord, DatabaseUpdate, MetaStore};
use pintail_probe::{ProbeReport, RecommendedMode, probe};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::{ApiState, audit, auth::AuthPrincipal, error::ApiError, state::random_identifier};

#[derive(Serialize)]
pub(crate) struct DatabaseResponse {
    restored_backup_created_at: Option<String>,
    data_age_seconds: Option<u64>,
    id: String,
    name: String,
    mode: String,
    effective_mode: Option<String>,
    state: String,
    include_tables: Vec<String>,
    exclude_tables: Vec<String>,
    poll_interval_seconds: u64,
    reconcile_interval_seconds: u64,
    keyless_policy: String,
    created_at: String,
    updated_at: String,
    /// How far replication has got and which tables are incomplete. `state`
    /// alone does not say: a database streams on around a quarantined table.
    /// Present where databases are read, absent where one is changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    replication: Option<crate::outage::ReplicationStatus>,
}

#[derive(Deserialize)]
pub(crate) struct CreateDatabaseRequest {
    name: String,
    dsn: String,
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default)]
    include_tables: Vec<String>,
    #[serde(default)]
    exclude_tables: Vec<String>,
    #[serde(default = "default_keyless_policy")]
    keyless_policy: String,
    /// Seconds between polling cycles; the default when omitted.
    #[serde(default = "default_poll_interval")]
    poll_interval_seconds: u64,
    /// Seconds between reconciliations; the default when omitted.
    #[serde(default = "default_reconcile_interval")]
    reconcile_interval_seconds: u64,
}

fn default_keyless_policy() -> String {
    "quarantine".to_owned()
}

/// Rejects unknown keyless-table policies with a client error.
fn validate_keyless_policy(policy: &str) -> Result<(), ApiError> {
    if matches!(policy, "quarantine" | "auto_resync" | "reject") {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "keyless_policy must be quarantine, auto_resync, or reject",
        ))
    }
}

/// Refuses to copy tables without a usable key where the policy is `reject`,
/// for a copy that has just probed the source itself.
pub(crate) fn refuse_keyless(
    database: &DatabaseRecord,
    report: &pintail_probe::ProbeReport,
) -> Result<(), String> {
    if database.keyless_policy != "reject" {
        return Ok(());
    }
    let includes = decode_names(database.include_tables.clone());
    let excludes = decode_names(database.exclude_tables.clone());
    let keyless = included_keyless_tables(report, &includes, &excludes);
    if keyless.is_empty() {
        return Ok(());
    }
    Err(format!(
        "keyless_policy is reject and these tables have no usable key: {}",
        keyless.join(", ")
    ))
}

/// Rejects intervals the control plane's own constraint refuses, so a zero
/// is a client error naming the field rather than a failed update.
fn validate_intervals(poll_seconds: u64, reconcile_seconds: u64) -> Result<(), ApiError> {
    if poll_seconds == 0 || reconcile_seconds == 0 {
        Err(ApiError::bad_request(
            "poll_interval_seconds and reconcile_interval_seconds must be at least 1",
        ))
    } else {
        Ok(())
    }
}

/// Included tables that fall back to append-row-id identity (no primary or
/// usable unique key), honoring the include/exclude lists.
fn included_keyless_tables(
    report: &pintail_probe::ProbeReport,
    include: &[String],
    exclude: &[String],
) -> Vec<String> {
    report
        .tables
        .iter()
        .filter(|table| {
            // As the copy selects them: without regard to case.
            let named = |names: &[String]| {
                names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&table.name))
            };
            (include.is_empty() || named(include))
                && !named(exclude)
                && table.key.mode == pintail_types::KeyMode::AppendRowId
        })
        .map(|table| table.name.clone())
        .collect()
}

#[derive(Deserialize)]
pub(crate) struct UpdateDatabaseRequest {
    name: String,
    dsn: Option<String>,
    mode: String,
    /// Omitted keeps the database's current selection.
    ///
    /// This used to default to an empty vector, so a caller updating only the
    /// reconcile interval silently cleared the table selection unless it
    /// happened to resend it. An explicit empty list still clears it, because
    /// that is a caller saying "replicate everything".
    ///
    /// The store cannot express "leave this alone": its update writes every
    /// column unconditionally and `Option` there means SQL NULL. So the
    /// existing value is read and rewritten here rather than passed through as
    /// `None`.
    include_tables: Option<Vec<String>>,
    /// Omitted keeps the database's current selection.
    exclude_tables: Option<Vec<String>>,
    #[serde(default = "default_poll_interval")]
    poll_interval_seconds: u64,
    #[serde(default = "default_reconcile_interval")]
    reconcile_interval_seconds: u64,
    /// Omitted keeps the database's current policy.
    keyless_policy: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ModeRequest {
    mode: String,
}

#[derive(Serialize)]
pub(crate) struct TestConnectionResponse {
    ok: bool,
    server_version: String,
}

#[derive(Serialize)]
pub(crate) struct DatabaseStatusResponse {
    database: DatabaseResponse,
    tables: usize,
    rows: u64,
}

pub(crate) async fn list(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
) -> Result<Json<Vec<DatabaseResponse>>, ApiError> {
    principal.require_scope("read")?;
    let metadata = state.metadata()?;
    let records = if let Some(database_id) = principal.database_id.as_deref() {
        // API-key session: exactly the one database it is scoped to.
        metadata
            .database(database_id)
            .map_err(ApiError::internal)?
            .into_iter()
            .collect()
    } else {
        metadata
            .databases_in_workspace(principal.require_workspace()?)
            .map_err(ApiError::internal)?
    };
    Ok(Json(
        records
            .into_iter()
            .map(|record| DatabaseResponse::with_replication(&metadata, record))
            .collect::<Result<_, _>>()?,
    ))
}

pub(crate) async fn create(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Json(request): Json<CreateDatabaseRequest>,
) -> Result<(StatusCode, Json<DatabaseResponse>), ApiError> {
    principal.require_operator()?;
    let workspace_id = principal.require_workspace()?;
    validate_database_request(&request.name, &request.dsn, &request.mode)?;
    validate_keyless_policy(&request.keyless_policy)?;
    validate_intervals(
        request.poll_interval_seconds,
        request.reconcile_interval_seconds,
    )?;
    let id = random_identifier("db_", 16);
    let now = Utc::now().to_rfc3339();
    let encrypted = state.encrypt_dsn(request.dsn.trim())?;
    std::fs::create_dir_all(state.data_dir()?.join("databases").join(&id))
        .map_err(ApiError::internal)?;
    let includes = encode_names(&request.include_tables)?;
    let excludes = encode_names(&request.exclude_tables)?;
    let metadata = state.metadata()?;
    metadata
        .upsert_database(&id, request.name.trim(), &encrypted, &now)
        .map_err(ApiError::internal)?;
    metadata
        .set_database_workspace(&id, workspace_id)
        .map_err(ApiError::internal)?;
    metadata
        .update_database(
            &id,
            &DatabaseUpdate {
                name: request.name.trim(),
                encrypted_dsn: None,
                mode: &request.mode,
                include_tables: Some(&includes),
                exclude_tables: Some(&excludes),
                poll_interval_seconds: request.poll_interval_seconds,
                reconcile_interval_seconds: request.reconcile_interval_seconds,
                keyless_policy: &request.keyless_policy,
                now: &now,
            },
        )
        .map_err(ApiError::internal)?;
    let record = metadata
        .database(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::internal("created database disappeared"))?;
    audit::record(
        &state,
        &principal,
        "database.create",
        Some(("database", &id)),
        Some(serde_json::json!({"name": record.name, "mode": record.mode})),
    );
    Ok((StatusCode::CREATED, Json(DatabaseResponse::from(record))))
}

/// Request body for creating a local (writable) database.
#[derive(serde::Deserialize)]
pub(crate) struct CreateLocalDatabaseRequest {
    /// Display name, unique across databases.
    pub name: String,
}

/// Creates a LOCAL database: Pintail-owned and writable, with no source.
///
/// The control-plane path lands before any `CREATE DATABASE` on the wire
/// because authentication and storage-root placement already live here
/// (`docs/design/writable-mode.md`).
pub(crate) async fn create_local(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Json(request): Json<CreateLocalDatabaseRequest>,
) -> Result<(StatusCode, Json<DatabaseResponse>), ApiError> {
    principal.require_operator()?;
    let workspace_id = principal.require_workspace()?;
    let name = request.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("a database needs a name"));
    }
    let id = random_identifier("db_", 16);
    let now = Utc::now().to_rfc3339();
    let data_dir = state.data_dir()?;
    std::fs::create_dir_all(data_dir.join("databases").join(&id).join("tables"))
        .map_err(ApiError::internal)?;

    let metadata = state.metadata()?;
    metadata
        .create_local_database(&id, name, &now)
        .map_err(|error| ApiError::bad_request(format!("could not create {name}: {error}")))?;
    metadata
        .set_database_workspace(&id, workspace_id)
        .map_err(ApiError::internal)?;
    drop(metadata);

    // Publishes the empty catalog, so the read path can answer about a
    // database that has not created its first table yet.
    pintail_write::LocalDatabase::new(data_dir, state.metadata_path()?, &id)
        .recover()
        .map_err(ApiError::internal)?;

    let record = state
        .metadata()?
        .database(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::internal("created database disappeared"))?;
    audit::record(
        &state,
        &principal,
        "database.create_local",
        Some(("database", &id)),
        Some(serde_json::json!({"name": record.name, "kind": "local"})),
    );
    Ok((StatusCode::CREATED, Json(DatabaseResponse::from(record))))
}

/// Removes what a `CREATE TABLE` cut short by a crash left in each local
/// database, so its name can be used again. For the server's start, before
/// it accepts connections: a table being created looks the same. A database
/// that cannot be recovered is reported and served as it is.
pub fn recover_local_databases(state: &ApiState) {
    let recover = |id: &str| -> Result<Vec<String>, ApiError> {
        pintail_write::LocalDatabase::new(state.data_dir()?, state.metadata_path()?, id)
            .recover()
            .map_err(ApiError::internal)
    };
    let local = || -> Result<Vec<String>, ApiError> {
        let metadata = state.metadata()?;
        let mut local = Vec::new();
        for database in metadata.databases().map_err(ApiError::internal)? {
            if metadata
                .is_local_database(&database.id)
                .map_err(ApiError::internal)?
            {
                local.push(database.id);
            }
        }
        Ok(local)
    };
    let databases = match local() {
        Ok(databases) => databases,
        Err(error) => {
            pintail_log::log_error!("could not list the local databases to recover: {error:?}");
            return;
        }
    };
    for id in databases {
        match recover(&id) {
            Ok(removed) if removed.is_empty() => {}
            Ok(removed) => pintail_log::log_warn!(
                "local database {id}: removed tables a stop left half created: {}",
                removed.join(", ")
            ),
            Err(error) => {
                pintail_log::log_error!("local database {id} could not be recovered: {error:?}");
            }
        }
    }
}

pub(crate) async fn get(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<DatabaseResponse>, ApiError> {
    principal.require_scope("read")?;
    principal.authorize_database(&id)?;
    let record = load_database(&state, &principal, &id)?;
    Ok(Json(DatabaseResponse::with_replication(
        &state.metadata()?,
        record,
    )?))
}

pub(crate) async fn update(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<UpdateDatabaseRequest>,
) -> Result<Json<DatabaseResponse>, ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&id)?;
    let existing = load_database(&state, &principal, &id)?;
    let dsn = request.dsn.as_deref().unwrap_or("");
    validate_database_request(
        &request.name,
        if request.dsn.is_some() {
            dsn
        } else {
            "retained"
        },
        &request.mode,
    )?;
    let encrypted = request
        .dsn
        .as_deref()
        .map(|dsn| state.encrypt_dsn(dsn.trim()))
        .transpose()?;
    let includes = request
        .include_tables
        .as_deref()
        .map(encode_names)
        .transpose()?;
    let excludes = request
        .exclude_tables
        .as_deref()
        .map(encode_names)
        .transpose()?;
    let keyless_policy = request
        .keyless_policy
        .as_deref()
        .unwrap_or(existing.keyless_policy.as_str());
    validate_keyless_policy(keyless_policy)?;
    validate_intervals(
        request.poll_interval_seconds,
        request.reconcile_interval_seconds,
    )?;
    // Switching to reject with keyless tables already probed is refused so
    // the policy always reflects an enforceable state.
    if keyless_policy == "reject"
        && let Some(probe_json) = existing.probe_json.as_deref()
        && let Ok(report) = serde_json::from_str::<pintail_probe::ProbeReport>(probe_json)
    {
        // The selection that will be in force after this update, which is the
        // existing one when the request omits it.
        let effective_includes = request
            .include_tables
            .clone()
            .unwrap_or_else(|| decode_names(existing.include_tables.clone()));
        let effective_excludes = request
            .exclude_tables
            .clone()
            .unwrap_or_else(|| decode_names(existing.exclude_tables.clone()));
        let keyless = included_keyless_tables(&report, &effective_includes, &effective_excludes);
        if !keyless.is_empty() {
            return Err(ApiError::conflict(format!(
                "keyless_policy reject refused: tables without a usable key: {}",
                keyless.join(", ")
            )));
        }
    }
    let now = Utc::now().to_rfc3339();
    let metadata = state.metadata()?;
    metadata
        .update_database(
            &id,
            &DatabaseUpdate {
                name: request.name.trim(),
                encrypted_dsn: encrypted.as_deref(),
                mode: &request.mode,
                include_tables: includes.as_deref().or(existing.include_tables.as_deref()),
                exclude_tables: excludes.as_deref().or(existing.exclude_tables.as_deref()),
                poll_interval_seconds: request.poll_interval_seconds,
                reconcile_interval_seconds: request.reconcile_interval_seconds,
                keyless_policy,
                now: &now,
            },
        )
        .map_err(ApiError::internal)?;
    // Whatever was changed may be what a copy failed for.
    crate::snapshot::forget_failed_copies(&id);
    if request.dsn.is_some() || request.mode != existing.mode {
        crate::supervisor::forget_replication(&id);
    }
    let mut updated = metadata
        .database(&id)
        .map_err(ApiError::internal)?
        .unwrap_or(existing);
    updated.encrypted_dsn.clear();
    audit::record(
        &state,
        &principal,
        "database.update",
        Some(("database", &id)),
        Some(serde_json::json!({"name": updated.name, "mode": updated.mode})),
    );
    Ok(Json(DatabaseResponse::from(updated)))
}

pub(crate) async fn delete(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&id)?;
    load_database(&state, &principal, &id)?;
    if state
        .metadata()?
        .delete_database(&id)
        .map_err(ApiError::internal)?
    {
        crate::supervisor::forget_replication(&id);
        audit::record(
            &state,
            &principal,
            "database.delete",
            Some(("database", &id)),
            None,
        );
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("database does not exist"))
    }
}

pub(crate) async fn test_connection(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<TestConnectionResponse>, ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&id)?;
    let record = load_database(&state, &principal, &id)?;
    let dsn = state.decrypt_dsn(&record.encrypted_dsn)?;
    let pool = crate::dsn::source_pool(&dsn)
        .await
        .map_err(ApiError::bad_request)?;
    let mut connection = pool.get_conn().await.map_err(ApiError::internal)?;
    let version: Option<String> = connection
        .query_first("SELECT @@version")
        .await
        .map_err(ApiError::internal)?;
    drop(connection);
    pool.disconnect().await.map_err(ApiError::internal)?;
    Ok(Json(TestConnectionResponse {
        ok: true,
        server_version: version.unwrap_or_else(|| "unknown".to_owned()),
    }))
}

pub(crate) async fn probe_database(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<JsonValue>, ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&id)?;
    let record = load_database(&state, &principal, &id)?;
    // A local database's catalog is what CREATE TABLE wrote; there is no
    // source to inspect and its DSN is deliberately empty.
    if record.kind == "local" {
        return Err(ApiError::conflict(
            "a probe needs a replicated source; this is a local database".to_owned(),
        ));
    }
    let dsn = state.decrypt_dsn(&record.encrypted_dsn)?;
    let pool = crate::dsn::source_pool(&dsn)
        .await
        .map_err(ApiError::bad_request)?;
    let begun = Utc::now();
    let report = probe(&pool, &record.name)
        .await
        .map_err(ApiError::internal)?;
    pool.disconnect().await.map_err(ApiError::internal)?;
    // The reject policy refuses to accept a probe whose included tables
    // lack a usable key, so replication never starts against them.
    if record.keyless_policy == "reject" {
        let keyless = included_keyless_tables(
            &report,
            &decode_names(record.include_tables.clone()),
            &decode_names(record.exclude_tables.clone()),
        );
        if !keyless.is_empty() {
            return Err(ApiError::conflict(format!(
                "keyless_policy reject: tables without a usable key: {}",
                keyless.join(", ")
            )));
        }
    }
    let json = serde_json::to_value(&report).map_err(ApiError::internal)?;
    let effective_mode = match record.mode.as_str() {
        "cdc" => "cdc",
        "polling" => "polling",
        _ => match report.capabilities.recommended_mode {
            RecommendedMode::Cdc => "cdc",
            RecommendedMode::Polling => "polling",
        },
    };
    let metadata = state.metadata()?;
    store_live_probe(&metadata, &id, report, begun, Some(effective_mode))
        .map_err(ApiError::internal)?;
    crate::snapshot::forget_failed_copies(&id);
    Ok(Json(json))
}

/// Stores a probe `begun` beside the stream, which can retire a table while
/// the probe reads the source, or while it is stored. Either way the table
/// would be listed, and answered from its last rows, until the next probe:
/// what was retired since is left out, and what is tracked is read in the
/// transaction that stores the report.
pub(crate) fn store_live_probe(
    metadata: &MetaStore,
    id: &str,
    mut report: ProbeReport,
    begun: chrono::DateTime<Utc>,
    effective_mode: Option<&str>,
) -> anyhow::Result<()> {
    let now = Utc::now().to_rfc3339();
    metadata.rebuild_database_probe_json(id, &now, || {
        let retired = metadata
            .tables(id)?
            .into_iter()
            .filter(|table| {
                table.orphaned_at.as_deref().is_some_and(|at| {
                    chrono::DateTime::parse_from_rfc3339(at).is_ok_and(|at| at >= begun)
                })
            })
            .map(|table| table.name.to_ascii_lowercase())
            .collect::<std::collections::BTreeSet<_>>();
        report
            .tables
            .retain(|table| !retired.contains(&table.name.to_ascii_lowercase()));
        let encoded = pintail_cdc::live_probe_json(metadata, id, &report)?;
        if let Some(mode) = effective_mode {
            metadata.update_database_probe(id, &encoded, mode, &now)?;
        }
        Ok(encoded)
    })
}

pub(crate) async fn set_mode(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<ModeRequest>,
) -> Result<Json<DatabaseResponse>, ApiError> {
    principal.require_operator()?;
    principal.authorize_database(&id)?;
    // Before the write, not after: the identifier alone names a database in
    // any workspace, and only this lookup ties it to the caller's.
    load_database(&state, &principal, &id)?;
    state
        .metadata()?
        .set_database_mode(&id, &request.mode, &Utc::now().to_rfc3339())
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    crate::supervisor::forget_replication(&id);
    audit::record(
        &state,
        &principal,
        "database.set_mode",
        Some(("database", &id)),
        Some(serde_json::json!({"mode": request.mode})),
    );
    get(Extension(principal), State(state), Path(id)).await
}

pub(crate) async fn status(
    Extension(principal): Extension<AuthPrincipal>,
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<DatabaseStatusResponse>, ApiError> {
    principal.require_scope("read")?;
    principal.authorize_database(&id)?;
    let database = load_database(&state, &principal, &id)?;
    let metadata = state.metadata()?;
    let tables = metadata.tables(&id).map_err(ApiError::internal)?;
    let rows = tables.iter().map(|table| table.rows_synced).sum();
    Ok(Json(DatabaseStatusResponse {
        database: DatabaseResponse::with_replication(&metadata, database)?,
        tables: tables.len(),
        rows,
    }))
}

/// Loads a database, enforcing that a dashboard (JWT) session only ever
/// reaches databases in its own workspace. Also used by other handlers as a
/// combined existence + workspace-membership check for a `database_id` path
/// param, after they have already called
/// [`AuthPrincipal::authorize_database`] for API-key scoping.
pub(crate) fn load_database(
    state: &ApiState,
    principal: &AuthPrincipal,
    id: &str,
) -> Result<DatabaseRecord, ApiError> {
    let metadata = state.metadata()?;
    let record = if principal.database_id.is_some() {
        // API-key session: authorize_database already confirmed this is the
        // one database the key is scoped to.
        metadata.database(id).map_err(ApiError::internal)?
    } else {
        metadata
            .database_in_workspace(id, principal.require_workspace()?)
            .map_err(ApiError::internal)?
    };
    record.ok_or_else(|| ApiError::not_found("database does not exist"))
}

/// What [`load_database`] checks, for a handler that needs the check and
/// not the record: the database exists, in the session's workspace when
/// the caller is a session. In the server the answer is read from the
/// store once per write generation rather than once per request, so a
/// query does not read a row on the thread that serves its connection to
/// learn what the store has not been written to change.
pub(crate) fn require_database(
    state: &ApiState,
    principal: &AuthPrincipal,
    id: &str,
) -> Result<(), ApiError> {
    let workspace = if principal.database_id.is_some() {
        None
    } else {
        Some(principal.require_workspace()?)
    };
    let generation = state.metadata_generation();
    if let Some(generation) = generation
        && state.database_stands(id, workspace, generation)
    {
        return Ok(());
    }
    load_database(state, principal, id)?;
    if let Some(generation) = generation {
        state.keep_database(id, workspace, generation);
    }
    Ok(())
}

fn validate_database_request(name: &str, dsn: &str, mode: &str) -> Result<(), ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("database name is required"));
    }
    if dsn.trim().is_empty() {
        return Err(ApiError::bad_request("MySQL DSN is required"));
    }
    if !matches!(mode, "auto" | "cdc" | "polling" | "paused") {
        return Err(ApiError::bad_request(
            "mode must be auto, cdc, polling, or paused",
        ));
    }
    Ok(())
}

fn encode_names(names: &[String]) -> Result<String, ApiError> {
    serde_json::to_string(names).map_err(ApiError::internal)
}

fn decode_names(value: Option<String>) -> Vec<String> {
    value
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

fn default_mode() -> String {
    "auto".to_owned()
}

const fn default_poll_interval() -> u64 {
    5
}

const fn default_reconcile_interval() -> u64 {
    600
}

impl From<DatabaseRecord> for DatabaseResponse {
    fn from(record: DatabaseRecord) -> Self {
        Self {
            data_age_seconds: crate::backup::restored_data_age(
                record.restored_backup_created_at.as_deref(),
                &record.state,
                Utc::now(),
            ),
            restored_backup_created_at: record.restored_backup_created_at,
            id: record.id,
            name: record.name,
            mode: record.mode,
            effective_mode: record.effective_mode,
            state: record.state,
            include_tables: decode_names(record.include_tables),
            exclude_tables: decode_names(record.exclude_tables),
            poll_interval_seconds: record.poll_interval_seconds,
            reconcile_interval_seconds: record.reconcile_interval_seconds,
            keyless_policy: record.keyless_policy,
            created_at: record.created_at,
            updated_at: record.updated_at,
            replication: None,
        }
    }
}

impl DatabaseResponse {
    fn with_replication(
        metadata: &pintail_meta::MetaStore,
        record: DatabaseRecord,
    ) -> Result<Self, ApiError> {
        let replication =
            crate::outage::ReplicationStatus::of(metadata, &record).map_err(ApiError::internal)?;
        Ok(Self {
            replication,
            ..Self::from(record)
        })
    }
}

#[cfg(test)]
mod recovery_tests {
    use pintail_write::{LocalDatabase, WriteOutcome};

    use super::*;

    const NOW: &str = "2026-12-22T00:00:00Z";

    /// What a probe of `tables` found.
    fn found(tables: &[&str]) -> ProbeReport {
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
    }

    /// A live database of two whole tables, `stays` and `dropped`.
    fn with_two_tables(metadata: &MetaStore) {
        metadata
            .upsert_database("db", "shop", b"unused", NOW)
            .expect("database");
        metadata.remove_table("db", "dropped").expect("start over");
        for name in ["stays", "dropped"] {
            metadata
                .upsert_snapshot_table("db", name, Some("[\"id\"]"), None)
                .expect("table");
            metadata.complete_snapshot_table("db", name).expect("whole");
        }
        let before = serde_json::to_string(&found(&["stays", "dropped"])).expect("before");
        metadata
            .update_database_probe("db", &before, "cdc", NOW)
            .expect("stored");
    }

    fn lists_the_dropped(metadata: &MetaStore) -> bool {
        let database = metadata.database("db").expect("read").expect("database");
        database.probe_json.expect("probe").contains("dropped")
    }

    /// As the stream retires a table whose `DROP` it reads.
    fn read_the_drop(metadata: &MetaStore) {
        let now = Utc::now().to_rfc3339();
        metadata
            .mark_table_orphaned("db", "dropped", "DROP TABLE dropped", &now)
            .expect("retire");
        pintail_cdc::forget_missed_table(metadata, "db", "dropped").expect("forget");
    }

    /// How often of 300 times the table stayed listed when a probe that
    /// missed it was stored beside `other`, and its `DROP` was read `after`.
    fn kept_beside(other: impl Fn(&MetaStore) + Sync, after: impl Fn(&MetaStore)) -> usize {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("meta.db");
        let metadata = MetaStore::open(&path).expect("open");
        (0..300)
            .filter(|_| {
                with_two_tables(&metadata);
                let together = std::sync::Barrier::new(2);
                std::thread::scope(|threads| {
                    threads.spawn(|| {
                        let store = MetaStore::open(&path).expect("open");
                        together.wait();
                        other(&store);
                    });
                    threads.spawn(|| {
                        let store = MetaStore::open(&path).expect("open");
                        let begun = Utc::now();
                        together.wait();
                        store_live_probe(&store, "db", found(&["stays"]), begun, Some("cdc"))
                            .expect("store the probe");
                    });
                });
                after(&metadata);
                lists_the_dropped(&metadata)
            })
            .count()
    }

    #[test]
    fn a_probe_beside_the_stream_keeps_no_table_whose_drop_is_read() {
        assert_eq!(kept_beside(read_the_drop, |_| {}), 0);
    }

    /// The copy's position is past the `DROP`: the stream never reads it.
    #[test]
    fn a_probe_beside_a_full_copy_keeps_no_table_the_copy_retires() {
        let copied = |metadata: &MetaStore| {
            crate::snapshot::store_copys_probe(metadata, "db", &found(&["stays"]), false)
                .expect("the copy's probe");
        };
        assert_eq!(kept_beside(copied, |_| {}), 0);
    }

    /// A statement's own probe, or a repair's, still saw the table; an
    /// operator's missed it. In whichever order they are stored, it is marked.
    #[test]
    fn a_probe_beside_another_writer_loses_no_mark() {
        let seen = found(&["stays", "dropped"]);
        let other = |metadata: &MetaStore| {
            pintail_cdc::store_live_probe(metadata, "db", &seen).expect("store");
        };
        assert_eq!(kept_beside(other, read_the_drop), 0);
    }

    /// Another table leaves the stored probe while the probe is stored.
    #[test]
    fn a_probe_beside_another_tables_drop_loses_no_mark() {
        let leaves = |metadata: &MetaStore| {
            pintail_cdc::forget_missed_table(metadata, "db", "gone").expect("forget");
        };
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("meta.db");
        let metadata = MetaStore::open(&path).expect("open");
        let mut kept = 0;
        for _ in 0..300 {
            with_two_tables(&metadata);
            metadata
                .upsert_snapshot_table("db", "gone", Some("[\"id\"]"), None)
                .expect("table");
            metadata
                .complete_snapshot_table("db", "gone")
                .expect("whole");
            let mut before = found(&["stays", "dropped", "gone"]);
            pintail_cdc::store_live_probe(&metadata, "db", &before).expect("store");
            before.tables.retain(|table| table.name != "gone");
            pintail_cdc::store_live_probe(&metadata, "db", &before).expect("store");
            let now = Utc::now().to_rfc3339();
            metadata
                .mark_table_orphaned("db", "gone", "DROP TABLE gone", &now)
                .expect("retire");
            let together = std::sync::Barrier::new(2);
            std::thread::scope(|threads| {
                threads.spawn(|| {
                    let store = MetaStore::open(&path).expect("open");
                    together.wait();
                    leaves(&store);
                });
                threads.spawn(|| {
                    let store = MetaStore::open(&path).expect("open");
                    together.wait();
                    store_live_probe(&store, "db", found(&["stays"]), Utc::now(), None)
                        .expect("store the probe");
                });
            });
            read_the_drop(&metadata);
            kept += usize::from(lists_the_dropped(&metadata));
            metadata.remove_table("db", "gone").expect("start over");
        }
        assert_eq!(kept, 0);
    }

    /// Every writer of the stored probe makes it from what is stored, in one
    /// transaction: read and written in two steps, it loses what an operator's
    /// probe stored in between.
    #[test]
    fn no_other_code_writes_the_stored_probe() {
        let mut found = Vec::new();
        let mut directories = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..")];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(&directory).expect("read").flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if path.is_dir() {
                    if name != "tests" && name != "target" {
                        directories.push(path);
                    }
                    continue;
                }
                let rust = path.extension().is_some_and(|kind| kind == "rs");
                if !rust || name.ends_with("tests.rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).expect("source");
                // Up to the first test module written out here. One that is
                // only named, as `mod simulation;`, has product code after it.
                let tests = source.match_indices("#[cfg(test)]\nmod ").find(|(at, _)| {
                    let line = source[*at..].lines().nth(1).unwrap_or_default();
                    line.ends_with('{')
                });
                let code = &source[..tests.map_or(source.len(), |(at, _)| at)];
                let file = path
                    .strip_prefix(env!("CARGO_MANIFEST_DIR"))
                    .expect("a crate");
                for writes in [
                    "refresh_database_probe_json",
                    "update_database_probe",
                    "SET probe_json",
                ] {
                    let times = code.matches(writes).count();
                    if times > 0 {
                        found.push(format!("{}: {writes} x{times}", file.display()));
                    }
                }
            }
        }
        found.sort();
        assert_eq!(
            found,
            [
                // Inside the transaction, where an operator's probe settles
                // the mode as well.
                "../pintail-api/src/databases.rs: update_database_probe x1",
                // The transaction, and the two statements it can run; one
                // is named in a comment as well.
                "../pintail-meta/src/control.rs: SET probe_json x2",
                "../pintail-meta/src/control.rs: refresh_database_probe_json x3",
                "../pintail-meta/src/control.rs: update_database_probe x1",
                // A rename, in the transaction that moves the table's rows.
                "../pintail-meta/src/lib.rs: SET probe_json x1",
            ]
        );
    }

    /// A probe that counts large tables can end long after the table it saw
    /// at its start was dropped, and retired here.
    #[test]
    fn a_probe_from_before_a_drop_does_not_bring_the_table_back() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        with_two_tables(&metadata);
        let begun = Utc::now();
        read_the_drop(&metadata);
        let seen = || found(&["stays", "dropped"]);
        store_live_probe(&metadata, "db", seen(), begun, Some("cdc")).expect("store");
        assert!(!lists_the_dropped(&metadata));
        // One begun since then found a new table of that name.
        store_live_probe(&metadata, "db", seen(), Utc::now(), None).expect("store");
        assert!(lists_the_dropped(&metadata));
    }

    /// Of two probes the one that still saw the table is stored last.
    #[test]
    fn a_table_missed_by_the_earlier_of_two_probes_goes_with_its_drop() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        with_two_tables(&metadata);
        let begun = Utc::now();
        for tables in [&["stays"][..], &["stays", "dropped"]] {
            store_live_probe(&metadata, "db", found(tables), begun, None).expect("store");
            assert!(lists_the_dropped(&metadata), "until its DROP is read");
        }
        read_the_drop(&metadata);
        assert!(!lists_the_dropped(&metadata));
    }

    /// The server stopped inside a `CREATE TABLE`, with the table's row and
    /// its files written: after the next start the name can be used.
    #[test]
    fn a_table_half_created_by_a_crash_can_be_created_after_a_start() {
        let data = tempfile::tempdir().expect("data directory");
        let start = || {
            ApiState::new(
                data.path(),
                data.path().join("meta.db"),
                b"jwt-secret",
                &"11".repeat(32),
            )
            .expect("state")
        };
        let state = start();
        let metadata = state.metadata().expect("metadata");
        for id in ["db_one", "db_two"] {
            metadata
                .create_local_database(id, id, "2026-09-11T00:00:00Z")
                .expect("database");
        }
        let execute = |state: &ApiState, id: &str, sql: &str| {
            let statement = pintail_sql::parse_statement(sql).expect("parses");
            LocalDatabase::new(
                state.data_dir().expect("data directory"),
                state.metadata_path().expect("metadata path"),
                id,
            )
            .execute(&statement)
        };
        let create = "CREATE TABLE notes (id BIGINT PRIMARY KEY)";
        let insert = "INSERT INTO notes VALUES (1)";
        execute(&state, "db_one", create).expect("a table");
        execute(&state, "db_one", insert).expect("a row");
        metadata
            .begin_local_table("db_two", "notes", r#"["id"]"#)
            .expect("the row of a table being created");
        let root = data.path().join("databases/db_two/tables");
        let files = pintail_store::table_directory(&root, "notes");
        std::fs::create_dir_all(&files).expect("its directory");
        drop(metadata);
        drop(state);

        let state = start();
        recover_local_databases(&state);
        assert!(!files.exists());
        let created = execute(&state, "db_two", create).expect("the name is free");
        assert!(matches!(
            created,
            WriteOutcome::TableCreated { existed: false, .. }
        ));
        execute(&state, "db_two", insert).expect("a row");
        // What was finished before the stop is left alone.
        let refused = execute(&state, "db_one", insert).expect_err("the row is there");
        assert_eq!(refused.mysql_code(), 1062);
    }
}

#[cfg(test)]
mod reject_tests {
    /// The copy selects tables without regard to case, so the refusal does too.
    #[test]
    fn a_keyless_table_is_refused_by_any_spelling_of_its_name() {
        let mut report = crate::supervisor::baskets("CASCADE");
        for table in &mut report.tables {
            table.key.mode = pintail_types::KeyMode::AppendRowId;
        }
        let found = |include: &[&str], exclude: &[&str]| {
            let list = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
            super::included_keyless_tables(&report, &list(include), &list(exclude))
        };
        assert_eq!(found(&["BASKETS"], &[]), ["baskets"]);
        assert_eq!(found(&[], &["Baskets", "Basket_Lines"]), [""; 0]);
    }
}
