use std::{
    collections::{BTreeMap, hash_map::DefaultHasher},
    hash::{Hash as _, Hasher as _},
};

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use pintail_probe::{
    ProbeReport, RecommendedMode, ServerIdentity, SourceCapabilities, SourceColumn, SourceFlavor,
    SourceKey, SourceTable,
};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{DataType, KeyMode, KeyPart, PrimaryKey, StoredRow, Value as PintailValue};

fn configured_state(data_dir: &std::path::Path) -> pintail_api::ApiState {
    pintail_api::ApiState::new(
        data_dir,
        data_dir.join("pintail-meta.db"),
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state")
}

async fn json_response(response: axum::response::Response) -> Value {
    let body = response
        .into_body()
        .collect()
        .await
        .expect("JSON body")
        .to_bytes();
    serde_json::from_slice(&body).expect("valid JSON")
}

async fn setup_admin(app: &axum::Router) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"email":"admin@example.com","password":"correct horse battery"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    json_response(response).await["token"]
        .as_str()
        .expect("setup token")
        .to_owned()
}

async fn create_database(app: &axum::Router, authorization: &str, name: &str) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/databases")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, authorization)
                .body(Body::from(format!(
                    r#"{{"name":"{name}","dsn":"mysql://pintail:secret@db/{name}","mode":"auto"}}"#
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    json_response(response).await
}

fn test_source_table() -> SourceTable {
    SourceTable {
        name: "events".to_owned(),
        engine: Some("InnoDB".to_owned()),
        estimated_rows: Some(2),
        rows_are_exact: false,
        columns: vec![
            SourceColumn {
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
                auto_increment: true,
                default_value: None,
                default_generated: false,
                absent_fill: None,
                ordinal: 0,
            },
            SourceColumn {
                id: 2,
                name: "name".to_owned(),
                mysql_data_type: "varchar".to_owned(),
                mysql_column_type: "varchar(255)".to_owned(),
                pintail_type: DataType::Utf8,
                nullable: true,
                character_set: Some("utf8mb4".to_owned()),
                collation: Some("utf8mb4_0900_ai_ci".to_owned()),
                generated_stored: false,
                generation_expression: String::new(),
                generation_captured: true,
                extra: String::new(),
                auto_increment: false,
                default_value: None,
                default_generated: false,
                absent_fill: None,
                ordinal: 0,
            },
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
    }
}

fn test_probe_report(database_name: &str, source: SourceTable) -> ProbeReport {
    ProbeReport {
        database: database_name.to_owned(),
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
            full_row_metadata: true,
            replication_grants: true,
            global_read_lock: true,
            gtid_available: true,
            recommended_mode: RecommendedMode::Cdc,
            reasons: Vec::new(),
        },
        tables: vec![source],
        warnings: Vec::new(),
    }
}

fn seed_mirrored_table(data_dir: &std::path::Path, database_id: &str, database_name: &str) {
    let source = test_source_table();
    let report = test_probe_report(database_name, source.clone());
    let mut metadata = pintail_meta::MetaStore::open(&data_dir.join("pintail-meta.db")).unwrap();
    metadata
        .update_database_probe(
            database_id,
            &serde_json::to_string(&report).unwrap(),
            "cdc",
            "2026-07-30T00:00:00Z",
        )
        .unwrap();
    metadata
        .upsert_snapshot_table(database_id, "events", Some(r#"["id"]"#), Some(r#"["id"]"#))
        .unwrap();
    metadata
        .start_snapshot_chunk(database_id, "events", "all", None, None)
        .unwrap();
    metadata
        .complete_snapshot_chunk(database_id, "events", "all", 2)
        .unwrap();
    metadata
        .complete_snapshot_table(database_id, "events")
        .expect("copy complete");
    metadata
        .set_database_replication_state(database_id, "cdc", "2026-07-30T00:00:01Z")
        .unwrap();

    let table_root = data_dir.join("databases").join(database_id).join("tables");
    let safe = "events";
    let mut hasher = DefaultHasher::new();
    safe.hash(&mut hasher);
    let directory = table_root.join(format!("table-{safe}-{:016x}", hasher.finish()));
    let mut store = TableStore::open(
        directory,
        source.table_schema().unwrap(),
        StoreOptions::default(),
    )
    .unwrap();
    store
        .ingest(vec![
            StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(1)]).unwrap(),
                vec![
                    PintailValue::UInt64(1),
                    PintailValue::Utf8("launch".to_owned()),
                ],
                1,
                false,
            ),
            StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(2)]).unwrap(),
                vec![
                    PintailValue::UInt64(2),
                    PintailValue::Utf8("land".to_owned()),
                ],
                2,
                false,
            ),
        ])
        .unwrap();
}

#[tokio::test]
async fn health_endpoint_reports_that_pintail_is_ready() {
    let response = pintail_api::router()
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .expect("health request"),
        )
        .await
        .expect("health response");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE),
        Some(&header::HeaderValue::from_static("application/json"))
    );

    let body = response
        .into_body()
        .collect()
        .await
        .expect("health body")
        .to_bytes();
    let json: Value = serde_json::from_slice(&body).expect("health JSON");
    assert_eq!(json, serde_json::json!({ "status": "ok" }));
}

#[tokio::test]
async fn status_reports_the_live_wire_endpoint() {
    let data = tempfile::tempdir().expect("API data directory");
    let state =
        configured_state(data.path()).with_wire_bind("0.0.0.0:4406".parse().expect("wire bind"));
    let response = pintail_api::router_with_state(state)
        .oneshot(
            Request::builder()
                .uri("/status")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(response.status(), StatusCode::OK);
    let status = json_response(response).await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["wire"]["enabled"], true);
    assert_eq!(status["wire"]["bind"], "0.0.0.0:4406");
    assert_eq!(status["wire"]["host"], "0.0.0.0");
    assert_eq!(status["wire"]["port"], 4406);
    assert_eq!(status["wire"]["read_only"], true);
}

#[tokio::test]
async fn metrics_expose_prometheus_runtime_storage_and_control_plane_facts() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .expect("metrics request"),
        )
        .await
        .expect("metrics response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE),
        Some(&header::HeaderValue::from_static(
            "text/plain; version=0.0.4; charset=utf-8"
        ))
    );
    let body = response
        .into_body()
        .collect()
        .await
        .expect("metrics body")
        .to_bytes();
    let metrics = String::from_utf8(body.to_vec()).expect("UTF-8 metrics");
    for required in [
        "pintail_queries_total 0",
        "pintail_query_spill_bytes_total 0",
        "pintail_query_spill_files_total 0",
        "pintail_query_spill_quota_failures_total 0",
        "pintail_query_spill_active_bytes 0",
        "pintail_replication_cycles_total 0",
        "# TYPE pintail_settled_memo_hits_total counter",
        "# TYPE pintail_settled_memo_misses_total counter",
        "# TYPE pintail_settled_memo_stores_total counter",
        "# TYPE pintail_settled_memo_delta_merges_total counter",
        "pintail_replication_lag_seconds",
        "# TYPE pintail_replication_caught_up gauge",
        "# TYPE pintail_replication_incomplete_tables gauge",
        "# TYPE pintail_replication_pending_repair_tables gauge",
        "# TYPE pintail_replication_unverified_tables gauge",
        "# TYPE pintail_replication_source_outage_seconds gauge",
        "# TYPE pintail_replication_checkpoint_age_seconds gauge",
        "# TYPE pintail_replication_apply_lag_seconds gauge",
        "# TYPE pintail_replication_backlog_transactions gauge",
        "pintail_compaction_debt_segments",
        "pintail_process_resident_memory_bytes",
        "pintail_dead_letters",
        "pintail_backup_runs",
        "pintail_table_keyless",
        "pintail_table_needs_resync",
    ] {
        assert!(metrics.contains(required), "missing {required}");
    }
}

/// A database streams on around a quarantined table, so `streaming` alone
/// does not say that its tables are current; the fields beside it do.
#[tokio::test]
async fn a_streaming_database_with_a_quarantined_table_is_not_reported_whole() {
    let data = tempfile::tempdir().unwrap();
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let token = setup_admin(&app).await;
    let authorization = format!("Bearer {token}");
    let database = create_database(&app, &authorization, "incomplete_fixture").await;
    let id = database["id"].as_str().unwrap();
    seed_mirrored_table(data.path(), id, "incomplete_fixture");
    let read = |uri: String| {
        let request = Request::builder()
            .uri(uri)
            .header(header::AUTHORIZATION, &authorization)
            .body(Body::empty())
            .unwrap();
        let app = app.clone();
        async move { json_response(app.oneshot(request).await.unwrap()).await }
    };
    let whole = read(format!("/api/databases/{id}/snapshot/status")).await;
    assert_eq!(whole["replication"]["incomplete_tables"], 0);
    // No cycle has run in this process, so nothing has been proven.
    assert_eq!(whole["replication"]["watermark"], "unknown");
    assert_eq!(whole["replication"]["caught_up"], false);

    pintail_meta::MetaStore::open(&data.path().join("pintail-meta.db"))
        .unwrap()
        .mark_table_needs_resync(id, "events", "its storage failed")
        .unwrap();
    let status = read(format!("/api/databases/{id}/snapshot/status")).await;
    assert_eq!(status["state"], "streaming");
    let listed = read("/api/databases".to_owned()).await;
    let single = read(format!("/api/databases/{id}")).await;
    // `caught_up` is false here with or without the quarantine, since no
    // cycle has run; that the quarantine alone makes it so is tested where a
    // cycle can be recorded, beside the status itself.
    for replication in [
        &status["replication"],
        &listed[0]["replication"],
        &single["replication"],
    ] {
        assert_eq!(replication["incomplete_tables"], 1, "{replication}");
        assert_eq!(replication["quarantined_tables"], 1, "{replication}");
        assert_eq!(replication["caught_up"], false, "{replication}");
        assert!(replication.get("convergence_verified").is_none());
    }
}

#[tokio::test]
async fn restored_data_age_survives_restart_and_is_exposed_by_api_and_metrics() {
    let data = tempfile::tempdir().unwrap();
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let token = setup_admin(&app).await;
    let authorization = format!("Bearer {token}");
    let source = create_database(&app, &authorization, "age_fixture").await;
    let metadata = pintail_meta::MetaStore::open(&data.path().join("pintail-meta.db")).unwrap();
    let workspace = metadata
        .database(source["id"].as_str().unwrap())
        .unwrap()
        .unwrap()
        .workspace_id
        .unwrap();
    let backup_time = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    metadata
        .register_restored_database(&pintail_meta::RestoredDatabase {
            id: "restored-age",
            name: "age_copy",
            probe_json: "{}",
            effective_mode: "cdc",
            backup_created_at: &backup_time,
            tables: &[],
            checkpoint: None,
            now: &chrono::Utc::now().to_rfc3339(),
            workspace_id: Some(&workspace),
        })
        .unwrap();
    drop(metadata);
    drop(app);
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/databases/restored-age")
                .header(header::AUTHORIZATION, &authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let restored = json_response(response).await;
    assert_eq!(restored["restored_backup_created_at"], backup_time);
    let age = restored["data_age_seconds"].as_u64().unwrap();
    assert!((3600..3610).contains(&age));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    let sample = text
        .lines()
        .find(|line| {
            line.starts_with("pintail_restored_data_age_seconds{database=\"restored-age\"}")
        })
        .unwrap();
    let age: u64 = sample.split_whitespace().last().unwrap().parse().unwrap();
    assert!((3600..3610).contains(&age));
}

#[tokio::test]
async fn backup_configuration_encrypts_credentials_and_never_reads_them_back() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let token = setup_admin(&app).await;
    let authorization = format!("Bearer {token}");
    let database = create_database(&app, &authorization, "analytics").await;
    let database_id = database["id"].as_str().expect("database ID");

    let saved = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/databases/{database_id}/backup-config"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, &authorization)
                .body(Body::from(
                    r#"{
                      "bucket":"pintail",
                      "prefix":"production/analytics",
                      "endpoint":"http://127.0.0.1:9000",
                      "region":"us-east-1",
                      "access_key_id":"minioadmin",
                      "secret_access_key":"minio-secret",
                      "schedule_minutes":60,
                      "enabled":true
                    }"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let saved = json_response(saved).await;
    assert_eq!(saved["prefix"], "production/analytics");
    assert_eq!(saved["credentials_configured"], true);
    assert!(saved.get("access_key_id").is_none());
    assert!(saved.get("secret_access_key").is_none());

    let metadata = pintail_meta::MetaStore::open(&data.path().join("pintail-meta.db")).unwrap();
    let encrypted = metadata
        .backup_config(database_id)
        .unwrap()
        .expect("backup config");
    assert_ne!(
        encrypted.encrypted_access_key_id.as_deref(),
        Some(b"minioadmin".as_slice())
    );
    assert_ne!(
        encrypted.encrypted_secret_access_key.as_deref(),
        Some(b"minio-secret".as_slice())
    );

    let loaded = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/databases/{database_id}/backup-config"))
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(loaded.status(), StatusCode::OK);
    assert_eq!(json_response(loaded).await["credentials_configured"], true);
}

#[tokio::test]
async fn root_serves_the_embedded_dashboard() {
    let response = pintail_api::router()
        .oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .expect("dashboard request"),
        )
        .await
        .expect("dashboard response");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE),
        Some(&header::HeaderValue::from_static(
            "text/html; charset=utf-8"
        ))
    );

    let body = response
        .into_body()
        .collect()
        .await
        .expect("dashboard body")
        .to_bytes();
    let html = String::from_utf8(body.to_vec()).expect("dashboard HTML");
    assert!(html.contains("<title>Pintail</title>"));
    assert!(html.contains("Opening control plane"));
    assert!(html.contains("Pintail turns live MySQL data into fast columnar analytics."));
}

#[tokio::test]
async fn setup_login_and_protected_session_use_signed_tokens() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));

    let status = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/setup/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        json_response(status).await,
        serde_json::json!({"required": true})
    );

    let setup = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"email":"admin@example.com","password":"correct horse battery"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(setup.status(), StatusCode::OK);
    let setup_json = json_response(setup).await;
    let token = setup_json["token"].as_str().expect("setup JWT");

    let duplicate = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"email":"other@example.com","password":"correct horse battery"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);

    let unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/session")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let session = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/session")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(session.status(), StatusCode::OK);
    assert_eq!(json_response(session).await["role"], "admin");

    let login = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"email":"ADMIN@example.com","password":"correct horse battery"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    assert!(json_response(login).await["token"].is_string());
}

#[tokio::test]
async fn database_crud_encrypts_dsn_and_requires_authentication() {
    let data = tempfile::tempdir().expect("API data directory");
    let state = configured_state(data.path());
    let app = pintail_api::router_with_state(state);
    let token = setup_admin(&app).await;
    let authorization = format!("Bearer {token}");

    let created = create_database(&app, &authorization, "app").await;
    assert!(created.get("dsn").is_none());
    let id = created["id"].as_str().expect("database ID");

    let metadata =
        pintail_meta::MetaStore::open(&data.path().join("pintail-meta.db")).expect("metadata");
    let stored = metadata.database(id).unwrap().expect("stored database");
    assert_ne!(
        stored.encrypted_dsn,
        b"mysql://pintail:secret@db/app".to_vec()
    );

    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/databases")
                .header(header::AUTHORIZATION, &authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(json_response(listed).await.as_array().unwrap().len(), 1);

    let deleted = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/databases/{id}"))
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
}

/// Updating one field must not clear the table selection.
///
/// The update request used to default the two table lists to empty vectors, so
/// a caller changing the reconcile interval - the only way to shorten cascade
/// repair latency - silently replicated every table in the source instead of
/// the chosen ones. Omitted now means unchanged, matching what the metadata
/// layer always accepted and what `keyless_policy` already did.
#[tokio::test]
async fn updating_one_field_keeps_the_table_selection() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let authorization = format!("Bearer {}", setup_admin(&app).await);

    let created = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/databases")
                .header(header::AUTHORIZATION, &authorization)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "name": "app",
                        "dsn": "mysql://user:pass@127.0.0.1:3306/app",
                        "include_tables": ["orders", "users"],
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let database = json_response(created).await;
    let id = database["id"].as_str().expect("database ID").to_owned();
    assert_eq!(
        database["include_tables"].as_array().unwrap().len(),
        2,
        "the selection is stored as given"
    );

    // Change only the reconcile interval, as a dashboard control would.
    let updated = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/databases/{id}"))
                .header(header::AUTHORIZATION, &authorization)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "name": "app",
                        "mode": "cdc",
                        "reconcile_interval_seconds": 30,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let after = json_response(updated).await;
    assert_eq!(
        after["reconcile_interval_seconds"], 30,
        "the interval moved"
    );
    assert_eq!(
        after["include_tables"],
        serde_json::json!(["orders", "users"]),
        "omitting the selection must keep it, not clear it"
    );

    // Sending an explicit empty list still clears it, which is how a caller
    // says "replicate everything".
    let cleared = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/databases/{id}"))
                .header(header::AUTHORIZATION, &authorization)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "name": "app",
                        "mode": "cdc",
                        "include_tables": [],
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        json_response(cleared).await["include_tables"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "an explicit empty list is still an instruction"
    );
}

#[tokio::test]
async fn table_controls_require_authentication_and_a_known_table() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let authorization = format!("Bearer {}", setup_admin(&app).await);
    let database = create_database(&app, &authorization, "app").await;
    let database_id = database["id"].as_str().expect("database ID");

    for action in ["resync", "reconcile", "pause", "resume"] {
        let unauthorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/databases/{database_id}/tables/events/{action}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let missing = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/databases/{database_id}/tables/events/{action}"
                    ))
                    .header(header::AUTHORIZATION, &authorization)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            json_response(missing).await,
            serde_json::json!({"error": "table does not exist"})
        );
    }
}

#[tokio::test]
async fn api_key_secrets_are_shown_once_and_database_scoped() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let jwt = format!("Bearer {}", setup_admin(&app).await);
    let first = create_database(&app, &jwt, "first").await;
    let second = create_database(&app, &jwt, "second").await;
    let first_id = first["id"].as_str().unwrap();
    let second_id = second["id"].as_str().unwrap();

    let created = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/databases/{first_id}/api-keys"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, &jwt)
                .body(Body::from(
                    r#"{"name":"Metabase","scopes":["read","query"]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = json_response(created).await;
    let secret = created["secret"].as_str().expect("one-time secret");
    assert!(secret.starts_with("pk_"));
    let metadata = pintail_meta::MetaStore::open(&data.path().join("pintail-meta.db")).unwrap();
    metadata
        .start_sync_run(
            "run-first",
            first_id,
            Some("events"),
            "snapshot",
            "2026-07-30T00:00:00Z",
        )
        .unwrap();
    metadata
        .start_sync_run(
            "run-second",
            second_id,
            Some("users"),
            "snapshot",
            "2026-07-30T00:00:01Z",
        )
        .unwrap();

    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/databases/{first_id}/api-keys"))
                .header(header::AUTHORIZATION, &jwt)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let listed = json_response(listed).await;
    assert!(listed[0].get("secret").is_none());

    let own_database = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/databases/{first_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {secret}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(own_database.status(), StatusCode::OK);

    let scoped_activity = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/activity")
                .header(header::AUTHORIZATION, format!("Bearer {secret}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let scoped_activity = json_response(scoped_activity).await;
    assert_eq!(scoped_activity.as_array().unwrap().len(), 1);
    assert_eq!(scoped_activity[0]["database_id"], first_id);

    let other_database = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/databases/{second_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {secret}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(other_database.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn snapshot_jobs_reject_paused_databases_without_leaking_a_job_slot() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let authorization = format!("Bearer {}", setup_admin(&app).await);
    let database = create_database(&app, &authorization, "paused_source").await;
    let database_id = database["id"].as_str().expect("database ID");

    let paused = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/databases/{database_id}/mode"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, &authorization)
                .body(Body::from(r#"{"mode":"paused"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(paused.status(), StatusCode::OK);

    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/databases/{database_id}/snapshot"))
                    .header(header::AUTHORIZATION, &authorization)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_response(response).await,
            serde_json::json!({
                "error": "resume the database before starting a snapshot"
            })
        );
    }
}

/// A request carries its own zone and clock for its one statement.
async fn assert_request_sessions(app: &axum::Router, authorization: &str, database_id: &str) {
    let session_query = |body: String| {
        app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/query")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, authorization)
                .body(Body::from(body))
                .unwrap(),
        )
    };
    let zoned = session_query(format!(
        r#"{{"db":"{database_id}","sql":"SELECT NOW(), FROM_UNIXTIME(0)","time_zone":"+05:30","timestamp":86400}}"#
    ))
    .await
    .unwrap();
    assert_eq!(zoned.status(), StatusCode::OK);
    let zoned = json_response(zoned).await;
    assert_eq!(zoned["rows"][0][0], "1970-01-02 05:30:00");
    assert_eq!(zoned["rows"][0][1], "1970-01-01 05:30:00");
    let unpinned = session_query(format!(
        r#"{{"db":"{database_id}","sql":"SELECT UNIX_TIMESTAMP()"}}"#
    ))
    .await
    .unwrap();
    assert_eq!(unpinned.status(), StatusCode::OK);
    let now = json_response(unpinned).await["rows"][0][0].clone();
    let seconds = now
        .as_i64()
        .or_else(|| now.as_str().and_then(|text| text.parse().ok()))
        .unwrap_or_default();
    assert!(
        seconds > 1_000_000,
        "the clock does not outlive its request: {now}"
    );
    let unknown = session_query(format!(
        r#"{{"db":"{database_id}","sql":"SELECT 1","time_zone":"Mars/Olympus"}}"#
    ))
    .await
    .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_response(unknown).await["error"],
        "Unknown or incorrect time zone: 'Mars/Olympus'"
    );
}

#[tokio::test]
async fn query_and_table_routes_read_the_same_mirrored_snapshot() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let authorization = format!("Bearer {}", setup_admin(&app).await);
    let database = create_database(&app, &authorization, "analytics").await;
    let database_id = database["id"].as_str().expect("database ID");
    seed_mirrored_table(data.path(), database_id, "analytics");

    let query = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/query")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, &authorization)
                .body(Body::from(format!(
                    r#"{{"db":"{database_id}","sql":"SELECT id, name FROM events ORDER BY id"}}"#
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(query.status(), StatusCode::OK);
    let query = json_response(query).await;
    assert_eq!(
        query["rows"],
        serde_json::json!([[1, "launch"], [2, "land"]])
    );
    assert_eq!(query["fields"][0]["collation"], serde_json::Value::Null);
    assert_eq!(
        query["fields"][1]["collation"],
        serde_json::json!("utf8mb4_0900_ai_ci")
    );
    assert_eq!(query["stats"]["rows"], 2);

    let write = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/query")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, &authorization)
                .body(Body::from(format!(
                    r#"{{"db":"{database_id}","sql":"DELETE FROM events"}}"#
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(write.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_response(write).await["error"],
        "Pintail's HTTP query surface is read-only"
    );

    assert_request_sessions(&app, &authorization, database_id).await;

    let schema = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/tables/events/schema?db={database_id}"))
                .header(header::AUTHORIZATION, &authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(schema.status(), StatusCode::OK);
    let schema = json_response(schema).await;
    assert_eq!(schema["key_columns"], serde_json::json!(["id"]));
    assert_eq!(schema["columns"][1]["name"], "name");

    let count = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/tables/events/count?db={database_id}"))
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(json_response(count).await, serde_json::json!({"count": 2}));
}

#[tokio::test]
async fn storage_reports_both_volumes_and_refuses_an_anonymous_caller() {
    // Under the target directory, not the system temporary one: the check
    // below expects the data directory on the system volume, and a host
    // whose /tmp is its own filesystem (tmpfs on a server) would otherwise
    // read as a second disk. `CARGO_TARGET_TMPDIR` is on that volume and
    // outside the checkout - the crate directory satisfied the first half
    // and not the second, and a scratch directory appearing in the tree
    // raced the oracle's provenance check, which requires the checkout to
    // stay unchanged for the length of its run.
    let data = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let authorization = format!("Bearer {}", setup_admin(&app).await);

    // Free space and a mount layout describe the host: the endpoint sits
    // behind authentication, unlike /status.
    let anonymous = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/storage")
                .body(Body::empty())
                .expect("anonymous storage request"),
        )
        .await
        .expect("anonymous storage response");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/storage")
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .expect("storage request"),
        )
        .await
        .expect("storage response");
    assert_eq!(response.status(), StatusCode::OK);
    let storage = json_response(response).await;
    assert_eq!(storage["data_dir"], data.path().display().to_string());
    // The system volume always exists; the data directory's is measurable
    // because the temporary directory does. Both carry a real size, which
    // is what tells an unmeasured volume (null) from a full one (zero).
    assert!(storage["system"]["total_bytes"].as_u64().unwrap_or(0) > 0);
    assert!(storage["data"]["total_bytes"].as_u64().unwrap_or(0) > 0);
    assert!(
        storage["data"]["mount"]
            .as_str()
            .is_some_and(|mount| !mount.is_empty())
    );
    // A temporary directory is on the machine's own store, so the two
    // readings describe one volume - whatever the mount points are called.
    // (On macOS they are called `/` and `/System/Volumes/Data`, two
    // firmlinked halves of one APFS container, whose free space even drifts
    // between the two readings. That must not make them two disks.)
    assert_eq!(
        storage["data"]["total_bytes"],
        storage["system"]["total_bytes"]
    );
    assert_eq!(
        storage["separate_mount"], false,
        "one store seen under two mount points is not a second volume"
    );
    assert_eq!(
        storage["data"]["total_bytes"],
        storage["system"]["total_bytes"]
    );
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    authorization: Option<&str>,
    body: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    let body = match body {
        Some(body) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_owned())
        }
        None => Body::empty(),
    };
    app.clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

/// The upstream-tables routes answer only an authenticated operator, never
/// reach for a source a local database does not have, and refuse a request
/// they cannot act on before touching the source or the selection.
#[tokio::test]
async fn upstream_tables_routes_refuse_what_they_cannot_act_on() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let authorization = format!("Bearer {}", setup_admin(&app).await);
    let database = create_database(&app, &authorization, "app").await;
    let database_id = database["id"].as_str().expect("database ID");
    let uri = format!("/api/databases/{database_id}/upstream-tables");

    assert_eq!(
        call(&app, "GET", &uri, None, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "POST", &uri, None, Some(r#"{"tables":["events"]}"#))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/databases/db_missing/upstream-tables",
            Some(&authorization),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    let empty = call(
        &app,
        "POST",
        &uri,
        Some(&authorization),
        Some(r#"{"tables":["  "]}"#),
    )
    .await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    let local = call(
        &app,
        "POST",
        "/api/databases/local",
        Some(&authorization),
        Some(r#"{"name":"scratch"}"#),
    )
    .await;
    assert_eq!(local.status(), StatusCode::CREATED);
    let local_id = json_response(local).await["id"]
        .as_str()
        .expect("local ID")
        .to_owned();
    let local_uri = format!("/api/databases/{local_id}/upstream-tables");
    let refused = call(&app, "GET", &local_uri, Some(&authorization), None).await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(
        call(
            &app,
            "POST",
            &local_uri,
            Some(&authorization),
            Some(r#"{"tables":["events"]}"#)
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );

    // A paused database is refused before the selection changes.
    let paused = call(
        &app,
        "POST",
        &format!("/api/databases/{database_id}/mode"),
        Some(&authorization),
        Some(r#"{"mode":"paused"}"#),
    )
    .await;
    assert_eq!(paused.status(), StatusCode::OK);
    let refused = call(
        &app,
        "POST",
        &uri,
        Some(&authorization),
        Some(r#"{"tables":["events"]}"#),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_response(refused).await,
        serde_json::json!({"error": "resume the database before adding tables"})
    );
}

/// A catalog that lost an included table's row is counted where an operator
/// already looks: the metrics endpoint, one gauge per replicated database.
#[tokio::test]
async fn metrics_count_included_tables_missing_from_the_catalog() {
    let data = tempfile::tempdir().expect("API data directory");
    let app = pintail_api::router_with_state(configured_state(data.path()));
    let authorization = format!("Bearer {}", setup_admin(&app).await);
    let database = create_database(&app, &authorization, "drifted").await;
    let database_id = database["id"].as_str().expect("database ID").to_owned();
    seed_mirrored_table(data.path(), &database_id, "drifted");

    let gauge = |metrics: &str| {
        metrics
            .lines()
            .find(|line| {
                line.starts_with(&format!(
                    "pintail_catalog_missing_tables{{database=\"{database_id}\"}}"
                ))
            })
            .map(|line| line.rsplit(' ').next().unwrap_or_default().to_owned())
    };
    let scrape = || async {
        let body = call(&app, "GET", "/metrics", None, None)
            .await
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        String::from_utf8(body.to_vec()).unwrap()
    };
    assert_eq!(gauge(&scrape().await).as_deref(), Some("0"));

    // The source gains a second table in the stored probe that the catalog
    // never recorded: the shape a metadata recovery that lost rows leaves.
    let mut second = test_source_table();
    second.name = "notes".to_owned();
    let mut report = test_probe_report("drifted", test_source_table());
    report.tables.push(second);
    pintail_meta::MetaStore::open(&data.path().join("pintail-meta.db"))
        .unwrap()
        .refresh_database_probe_json(
            &database_id,
            &serde_json::to_string(&report).unwrap(),
            "2026-07-30T00:00:02Z",
        )
        .unwrap();
    assert_eq!(gauge(&scrape().await).as_deref(), Some("1"));
}
