//! A database's job slot, and what is recorded, when the job in it panics.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use pintail_meta::{DatabaseRecord, MetaStore};
use serde_json::Value;

use crate::{state::PANIC_IN, supervisor, test_support::Node};

const NOW: &str = "2026-07-30T00:00:00Z";

/// A streaming database with one copied table, whose source refuses every
/// connection: a job that is not made to panic fails at once instead.
async fn streaming(node: &Node, mode: &str) -> String {
    let id = node.database(&node.admin, mode).await;
    let dsn = node
        .state
        .encrypt_dsn("mysql://pintail:secret@127.0.0.1:1/shop")
        .expect("a source nobody listens at");
    let metadata = node.metadata();
    metadata.upsert_database(&id, mode, &dsn, NOW).expect("DSN");
    let report = supervisor::baskets("CASCADE");
    let report = serde_json::to_string(&report).expect("report");
    metadata
        .update_database_probe(&id, &report, mode, NOW)
        .expect("probe");
    metadata.set_database_mode(&id, mode, NOW).expect("mode");
    metadata
        .upsert_snapshot_table(&id, "baskets", Some("[\"id\"]"), Some("[\"id\"]"))
        .expect("register");
    metadata
        .complete_snapshot_table(&id, "baskets")
        .expect("copy");
    metadata
        .set_database_replication_state(&id, mode, NOW)
        .expect("live");
    id
}

fn record(metadata: &MetaStore, id: &str) -> DatabaseRecord {
    metadata.database(id).expect("read").expect("database")
}

fn inject(job: &'static str) {
    PANIC_IN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(job);
}

/// Waits for the slot to come free, and checks that the panic was reached.
async fn wait_until_free(node: &Node, id: &str) {
    let started = Instant::now();
    while node.state.job_holder(id).is_some() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the slot is still held by {:?}",
            node.state.job_holder(id)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let left = PANIC_IN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    assert_eq!(left, 0, "the job never got to its panic");
}

/// A panic in a task or on a thread that a job had started comes back as the
/// runtime's error. It is as much a panic as the job's own.
#[tokio::test]
async fn a_job_failed_by_a_panic_is_reported_as_one_wherever_it_was() {
    static REPORTS: std::sync::Mutex<Vec<pintail_log::Report>> = std::sync::Mutex::new(Vec::new());
    pintail_log::set_sink(|line| {
        if let Some(report) = line.report {
            REPORTS.lock().unwrap().push(report.clone());
        }
    });
    let node = Node::new().await;
    let blocking = tokio::task::spawn_blocking(|| panic!("in a worker"));
    let elsewhere = blocking.await.expect_err("it panicked").to_string();
    let own = crate::state::caught(async { panic!("in the job") }).await;
    let own: String = own.map(|()| String::new()).expect_err("it panicked");
    for (database, error, panicked) in [
        ("db_own", own, true),
        (
            "db_elsewhere",
            format!("storing a batch: {elsewhere}"),
            true,
        ),
        ("db_other", "source refused the query".to_owned(), false),
    ] {
        let event = crate::events::ApiEvent::database("replication.error", database, &error);
        node.state.publish(event);
        let resource = pintail_log::Report::new(pintail_log::ERROR, "", "")
            .hashed("database", database)
            .resource();
        let reports = REPORTS.lock().unwrap();
        let mut of_it = reports
            .iter()
            .filter(|report| report.resource() == resource);
        let report = of_it.next().expect("a report that names the database");
        assert_eq!(report.code(), "replication.error");
        assert_eq!(report.is_of_a_panic(), panicked, "{error}");
        assert!(of_it.next().is_none());
    }
}

/// The one run of `kind`, which has to say that it panicked.
fn panicked_run(node: &Node, id: &str, kind: &str) {
    let runs = node.metadata().sync_runs(Some(id), 20).expect("runs");
    let run = runs.iter().find(|run| run.kind == kind).expect(kind);
    assert_eq!(run.status, "error", "{run:?}");
    let error = run.error.as_deref().unwrap_or_default();
    assert!(error.starts_with("panicked: injected into"), "{run:?}");
}

#[tokio::test]
async fn a_cycle_that_panics_is_a_failed_cycle_and_the_next_one_runs() {
    for mode in ["cdc", "polling"] {
        let node = Node::new().await;
        let id = streaming(&node, mode).await;
        let (resume, mut resumed) = tokio::sync::mpsc::unbounded_channel();
        inject("cycle");
        supervisor::supervise_once(&node.state, &resume, None);
        wait_until_free(&node, &id).await;
        panicked_run(&node, &id, mode);
        // Not "streaming": nothing follows the source until a cycle succeeds.
        assert_eq!(record(&node.metadata(), &id).state, "error");
        let tables = node.metadata().tables(&id).expect("tables");
        assert_eq!(tables[0].state, "error");
        let error = tables[0].last_error.as_deref().unwrap_or_default();
        assert!(error.contains("panicked"), "{tables:?}");
        assert!(resumed.try_recv().is_err(), "it waits for the cadence");
        // The next tick starts the next cycle by itself.
        supervisor::supervise_once(&node.state, &resume, None);
        wait_until_free(&node, &id).await;
        let runs = node.metadata().sync_runs(Some(&id), 20).expect("runs");
        let cycles = runs.iter().filter(|run| run.kind == mode).count();
        assert_eq!(cycles, 2, "{runs:?}");
    }
}

#[tokio::test]
async fn a_cycle_that_panics_after_the_database_was_paused_leaves_it_paused() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let started_on = record(&node.metadata(), &id);
    node.metadata()
        .set_database_mode(&id, "paused", NOW)
        .expect("pause");
    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    let claim = node.state.acquire_job(&id).expect("claim");
    inject("cycle");
    supervisor::start_cycle(&node.state, &resume, started_on, claim);
    wait_until_free(&node, &id).await;
    assert_eq!(record(&node.metadata(), &id).state, "paused");
}

#[tokio::test]
async fn an_operators_job_that_panics_gives_the_slot_up_and_says_so() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let post = async |job: &'static str, path: &str, body: Option<&str>| -> (StatusCode, Value) {
        inject(job);
        let uri = format!("/api/databases/{id}{path}");
        let answer = node.call("POST", &uri, Some(&node.admin), body).await;
        wait_until_free(&node, &id).await;
        answer
    };

    let (status, _) = post("resnapshot", "/tables/baskets/resync", None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    panicked_run(&node, &id, "resnapshot");
    // Its store was to be emptied first, so it is not read as current.
    let table = &node.metadata().tables(&id).expect("tables")[0];
    assert_eq!(table.state, "needs_resync", "{table:?}");
    assert!(table.copy_pending, "{table:?}");

    let (status, _) = post("reconcile", "/tables/baskets/reconcile", None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    panicked_run(&node, &id, "reconcile");

    let (status, _) = post("snapshot", "/snapshot", Some(r#"{"force":false}"#)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    panicked_run(&node, &id, "snapshot");
    assert_eq!(record(&node.metadata(), &id).state, "error");
}

#[tokio::test]
async fn an_automatic_recopy_that_panics_is_owed_again() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    node.metadata()
        .mark_table_needs_resync(&id, "baskets", "its storage failed")
        .expect("quarantine");
    inject("resnapshot");
    crate::controls::auto_resync_quarantined(&node.state, &id);
    wait_until_free(&node, &id).await;
    panicked_run(&node, &id, "resnapshot");
    let table = &node.metadata().tables(&id).expect("tables")[0];
    assert!(
        table.state == "needs_resync" && table.copy_pending,
        "{table:?}"
    );
}

#[tokio::test]
async fn a_backup_that_panics_is_a_failed_backup() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let config = r#"{"enabled":false,"bucket":"b","prefix":"p","region":"auto",
        "endpoint":"http://127.0.0.1:1","schedule_minutes":60}"#;
    let path = format!("/api/databases/{id}/backup-config");
    let (status, answer) = node
        .call("PUT", &path, Some(&node.admin), Some(config))
        .await;
    assert!(status.is_success(), "{status} {answer}");
    inject("backup");
    let path = format!("/api/databases/{id}/backups");
    let (status, answer) = node.call("POST", &path, Some(&node.admin), None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    wait_until_free(&node, &id).await;
    let backup = &node.metadata().backups(&id, 1).expect("backups")[0];
    assert_eq!(backup.status, "error");
    let error = backup.error.as_deref().unwrap_or_default();
    assert!(error.contains("panicked"), "{error}");
}

/// The jobs an operator waits for in the request: each is answered.
#[tokio::test]
async fn a_request_whose_job_panics_is_answered_and_gives_the_slot_up() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    inject("removal");
    let path = format!("/api/databases/{id}/tables/baskets");
    let (status, answer) = node.call("DELETE", &path, Some(&node.admin), None).await;
    assert!(status.is_server_error(), "{status} {answer}");
    wait_until_free(&node, &id).await;

    node.metadata()
        .record_dlq("letter", &id, Some("baskets"), "{}", "unreadable", NOW)
        .expect("dead letter");
    inject("reconcile");
    let path = "/api/dlq/letter/retry";
    let (status, answer) = node.call("POST", path, Some(&node.admin), None).await;
    assert!(status.is_server_error(), "{status} {answer}");
    wait_until_free(&node, &id).await;
}

/// A request that ends early - refused, or its client gone - was one more way
/// to keep the slot.
#[tokio::test]
async fn a_claim_dropped_anywhere_gives_the_slot_up() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let state = node.state.clone();
    let holder = {
        let id = id.clone();
        tokio::spawn(async move {
            let claim = state.acquire_job(&id).expect("claim");
            let () = std::future::pending().await;
            drop(claim);
        })
    };
    while node.state.job_holder(&id).is_none() {
        tokio::task::yield_now().await;
    }
    holder.abort();
    wait_until_free(&node, &id).await;
}
