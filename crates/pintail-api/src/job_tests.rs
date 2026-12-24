//! A database's job slot, and what is recorded, when the job in it panics.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use pintail_meta::{DatabaseRecord, MetaStore};
use serde_json::Value;

use crate::{state::FAULTS, supervisor, test_support::Node};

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

fn inject(id: &str, fault: &'static str) {
    FAULTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((id.to_owned(), fault));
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
    let left = FAULTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|(database, _)| database == id);
    assert!(!left, "the job never got to its fault");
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
        inject(&id, "cycle");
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
        let counted = node.state.runtime_metrics();
        assert_eq!(counted.replication_errors, 1, "{mode}");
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
    inject(&id, "cycle");
    supervisor::start_cycle(&node.state, &resume, started_on, claim);
    wait_until_free(&node, &id).await;
    assert_eq!(record(&node.metadata(), &id).state, "paused");
}

#[tokio::test]
async fn an_operators_job_that_panics_gives_the_slot_up_and_says_so() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let post = async |job: &'static str, path: &str, body: Option<&str>| -> (StatusCode, Value) {
        inject(&id, job);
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
    inject(&id, "resnapshot");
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
    inject(&id, "backup");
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
    inject(&id, "removal");
    let path = format!("/api/databases/{id}/tables/baskets");
    let (status, answer) = node.call("DELETE", &path, Some(&node.admin), None).await;
    assert!(status.is_server_error(), "{status} {answer}");
    assert!(answer.to_string().contains("injected into"), "{answer}");
    wait_until_free(&node, &id).await;

    node.metadata()
        .record_dlq("letter", &id, Some("baskets"), "{}", "unreadable", NOW)
        .expect("dead letter");
    inject(&id, "reconcile");
    let path = "/api/dlq/letter/retry";
    let (status, answer) = node.call("POST", path, Some(&node.admin), None).await;
    assert!(status.is_server_error(), "{status} {answer}");
    assert!(answer.to_string().contains("injected into"), "{answer}");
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

/// A thread that cannot be started ends its job before it began. Nothing else
/// may take the slot until that has been recorded.
#[tokio::test]
async fn a_job_without_a_thread_is_recorded_and_gives_the_slot_up() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    inject(&id, "thread");
    let claim = node.state.acquire_job(&id).expect("claim");
    let refused = crate::state::spawn_job("test", claim, |_claim| {});
    assert!(refused.is_err());
    assert!(node.state.job_holder(&id).is_some(), "it is still held");
    drop(refused);
    wait_until_free(&node, &id).await;

    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    inject(&id, "thread");
    supervisor::supervise_once(&node.state, &resume, None);
    wait_until_free(&node, &id).await;
    assert_eq!(record(&node.metadata(), &id).state, "error");
    for path in [
        "/tables/baskets/reconcile",
        "/snapshot",
        "/tables/baskets/resync",
    ] {
        inject(&id, "thread");
        let uri = format!("/api/databases/{id}{path}");
        let body = Some(r#"{"force":false}"#);
        let (status, _) = node.call("POST", &uri, Some(&node.admin), body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        wait_until_free(&node, &id).await;
        let run = &node.metadata().sync_runs(Some(&id), 1).expect("runs")[0];
        assert_eq!(run.status, "error", "{path}: {run:?}");
    }
    let table = &node.metadata().tables(&id).expect("tables")[0];
    assert!(
        table.state == "needs_resync" && table.copy_pending,
        "{table:?}"
    );
}

/// A probed database that was asked for its first snapshot, which failed.
/// A cycle would find no tables, poll nothing and call that healthy.
#[tokio::test]
async fn a_first_snapshot_that_fails_is_started_again_and_no_cycle_runs() {
    for (mode, panics) in [("polling", true), ("polling", false), ("cdc", true)] {
        let node = Node::new().await;
        let id = streaming(&node, mode).await;
        let mut metadata = node.metadata();
        // As before the first snapshot.
        metadata.reset_database_replication(&id, NOW).expect("wipe");
        metadata.finish_database_reset(&id).expect("no reset");
        if panics {
            inject(&id, "snapshot");
        }
        crate::snapshot::begin_snapshot_job(&node.state, &id, false).expect("begin");
        wait_until_free(&node, &id).await;
        assert_eq!(record(&metadata, &id).state, "error");
        let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
        for _ in 0..3 {
            supervisor::supervise_once(&node.state, &resume, None);
            wait_until_free(&node, &id).await;
        }
        let runs = metadata.sync_runs(Some(&id), 20).expect("runs");
        assert_eq!(runs.len(), 1, "the next one waits for its time: {runs:?}");
        // Unless an operator acts: a change of mode, or the snapshot itself.
        let path = format!("/api/databases/{id}/mode");
        let body = serde_json::json!({ "mode": mode }).to_string();
        let (status, answer) = node
            .call("POST", &path, Some(&node.admin), Some(&body))
            .await;
        assert!(status.is_success(), "{status} {answer}");
        for _ in 0..3 {
            supervisor::supervise_once(&node.state, &resume, None);
            wait_until_free(&node, &id).await;
        }
        let runs = metadata.sync_runs(Some(&id), 20).expect("runs");
        let kinds = runs.iter().map(|run| run.kind.as_str()).collect::<Vec<_>>();
        assert_eq!(kinds, ["snapshot", "snapshot"], "{mode} {panics}");
        assert_eq!(record(&metadata, &id).state, "error");
    }
}

/// What an earlier version left of the same: an error and nothing else.
#[tokio::test]
async fn an_error_without_tables_or_position_is_owed_a_copy() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let mut metadata = node.metadata();
    metadata
        .fail_database_job(&id, "unreachable", NOW)
        .expect("fail");
    // A copied table is worth a cycle, even one that says what is missing.
    assert!(!metadata.full_copy_owed(&id).expect("read"));
    metadata.reset_database_replication(&id, NOW).expect("wipe");
    assert!(metadata.full_copy_owed(&id).expect("read"));
    metadata.finish_database_reset(&id).expect("no reset");
    assert!(!metadata.full_copy_owed(&id).expect("read"));
    metadata
        .fail_database_job(&id, "unreachable", NOW)
        .expect("fail");
    assert!(metadata.full_copy_owed(&id).expect("read"));
}

/// However a snapshot into a live database ends before its last table is whole
/// - by an error, or cancelled for a reset that then never came - that table is
/// owed a copy, and a pause that landed meanwhile stays.
#[tokio::test]
async fn a_snapshot_that_does_not_finish_leaves_half_a_table_owed() {
    for (paused, cancelled) in [(true, false), (false, false), (false, true), (true, true)] {
        let node = Node::new().await;
        let id = streaming(&node, "cdc").await;
        let metadata = node.metadata();
        metadata
            .upsert_snapshot_checkpoint(&id, "gtid", Some("a:1-5"), None, None, NOW)
            .expect("position");
        metadata
            .upsert_snapshot_table(&id, "basket_lines", None, None)
            .expect("half copied");
        let started_on = record(&metadata, &id);
        if paused {
            metadata
                .set_database_mode(&id, "paused", NOW)
                .expect("pause");
        }
        let failed = (!cancelled).then(|| Err("the source went away".to_owned().into()));
        crate::snapshot::finish_snapshot_job(&node.state, &started_on, "run", failed, 1);
        let state = if paused { "paused" } else { "error" };
        assert_eq!(record(&metadata, &id).state, state);
        let tables = metadata.tables(&id).expect("tables");
        let half = tables.iter().find(|table| table.name == "basket_lines");
        let half = half.expect("tracked");
        assert!(
            half.state == "needs_resync" && half.copy_pending,
            "{half:?}"
        );
        let whole = tables.iter().find(|table| table.name == "baskets");
        let state = if paused { "streaming" } else { "error" };
        assert_eq!(whole.expect("tracked").state, state);
        // It has its stream to go on with.
        assert!(!metadata.full_copy_owed(&id).expect("read"));
    }
}

/// Nothing has to have recorded the end of a copy for a cycle to keep out of
/// what it left.
#[tokio::test]
async fn a_cycle_flags_half_a_table_before_it_reads_anything() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    metadata
        .upsert_snapshot_table(&id, "basket_lines", None, None)
        .expect("half copied");
    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    supervisor::supervise_once(&node.state, &resume, None);
    wait_until_free(&node, &id).await;
    let tables = metadata.tables(&id).expect("tables");
    let half = tables.iter().find(|table| table.name == "basket_lines");
    let half = half.expect("tracked");
    assert_eq!(half.state, "needs_resync", "{half:?}");
}

/// A pause, or another mode, can land while a copy probes or reads.
#[tokio::test]
async fn a_full_copy_neither_overwrites_a_pause_nor_strands_a_switch() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    metadata
        .set_database_mode(&id, "paused", NOW)
        .expect("pause");
    let begun = metadata.begin_resnapshot(&id, None, NOW);
    assert!(begun.is_err(), "a paused database is left alone");
    assert_eq!(record(&metadata, &id).state, "paused");
    assert_eq!(metadata.tables(&id).expect("tables")[0].state, "streaming");

    metadata.set_database_mode(&id, "cdc", NOW).expect("resume");
    metadata.begin_resnapshot(&id, None, NOW).expect("begin");
    let started_on = record(&metadata, &id);
    metadata
        .set_database_mode(&id, "polling", NOW)
        .expect("switch");
    metadata
        .insert_snapshot_checkpoint_if_absent(&id, "polling", None, None, None, NOW)
        .expect("position");
    metadata
        .complete_snapshot_table(&id, "baskets")
        .expect("copy");
    // As the copy does with the mode it began in: the switch wins.
    metadata
        .set_database_replication_state(&id, "cdc", NOW)
        .expect("not a failure");
    let done = Some(Ok((1, 1, "cdc", Vec::new())));
    crate::snapshot::finish_snapshot_job(&node.state, &started_on, "run", done, 1);
    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    supervisor::supervise_once(&node.state, &resume, None);
    wait_until_free(&node, &id).await;
    let runs = metadata.sync_runs(Some(&id), 5).expect("runs");
    assert!(runs.iter().any(|run| run.kind == "polling"), "{runs:?}");
}

/// The same for a first snapshot: once resumed, the database is owed the rest
/// of it, whatever its state says.
#[tokio::test]
async fn a_first_snapshot_that_fails_after_a_pause_is_still_owed() {
    let node = Node::new().await;
    let id = streaming(&node, "polling").await;
    let mut metadata = node.metadata();
    metadata.reset_database_replication(&id, NOW).expect("wipe");
    metadata.finish_database_reset(&id).expect("no reset");
    let started_on = record(&metadata, &id);
    metadata
        .set_database_mode(&id, "paused", NOW)
        .expect("pause");
    let failed = Some(Err("the source went away".to_owned().into()));
    crate::snapshot::finish_snapshot_job(&node.state, &started_on, "run", failed, 1);
    assert_eq!(record(&metadata, &id).state, "paused");
    metadata
        .set_database_mode(&id, "polling", NOW)
        .expect("resume");
    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    supervisor::supervise_once(&node.state, &resume, None);
    wait_until_free(&node, &id).await;
    let runs = metadata.sync_runs(Some(&id), 20).expect("runs");
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].kind, "snapshot");
}

fn tick_once(node: &Node) {
    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    supervisor::supervise_once(&node.state, &resume, None);
}

async fn tick(node: &Node, id: &str, times: usize) {
    for _ in 0..times {
        tick_once(node);
        wait_until_free(node, id).await;
    }
}

/// A purge recovery copies the whole database inside a cycle, so an operator
/// action can cancel it.
#[tokio::test]
async fn a_cancelled_recovery_does_not_stop_the_database() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    // Every table the probe knows is tracked, or the drift repair would step in.
    metadata
        .upsert_snapshot_table(&id, "basket_lines", None, None)
        .expect("register");
    // Where a purge recovery stands while it copies.
    metadata.begin_resnapshot(&id, None, NOW).expect("begin");
    metadata
        .upsert_snapshot_checkpoint(&id, "gtid", Some("a:1-5"), None, None, NOW)
        .expect("position");
    let claim = node.state.acquire_job(&id).expect("claim");
    // A job that holds the slot is not an abandoned one, however it stands.
    tick_once(&node);
    assert_eq!(record(&metadata, &id).state, "snapshotting");
    claim.signal().cancel();
    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    let started_on = record(&metadata, &id);
    supervisor::start_cycle(&node.state, &resume, started_on, claim);
    wait_until_free(&node, &id).await;
    let before = metadata.sync_runs(Some(&id), 50).expect("runs").len();
    tick(&node, &id, 3).await;
    let runs = metadata.sync_runs(Some(&id), 50).expect("runs");
    let state = record(&metadata, &id).state;
    assert!(runs.len() > before, "nothing ran again, state {state}");
}

/// Or stop it after it had marked the database and before it began, and a
/// pause can land on either side of that mark.
#[tokio::test]
async fn a_database_marked_for_recovery_is_scheduled() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    metadata
        .upsert_snapshot_checkpoint(&id, "gtid", Some("a:1-5"), None, None, NOW)
        .expect("position");
    metadata
        .mark_database_needs_resync(&id, "purged")
        .expect("mark");
    tick(&node, &id, 3).await;
    assert!(!metadata.sync_runs(Some(&id), 50).expect("runs").is_empty());

    let node = Node::new().await;
    let metadata = node.metadata();
    let id = streaming(&node, "cdc").await;
    metadata
        .upsert_snapshot_checkpoint(&id, "gtid", Some("a:1-5"), None, None, NOW)
        .expect("position");
    metadata
        .set_database_mode(&id, "paused", NOW)
        .expect("pause");
    metadata
        .mark_database_needs_resync(&id, "purged")
        .expect("mark");
    tick(&node, &id, 3).await;
    assert!(metadata.sync_runs(Some(&id), 50).expect("runs").is_empty());
    metadata.set_database_mode(&id, "cdc", NOW).expect("resume");
    tick(&node, &id, 3).await;
    let runs = metadata.sync_runs(Some(&id), 50).expect("runs");
    let state = record(&metadata, &id).state;
    assert!(!runs.is_empty(), "nothing ran, state {state}");
}

/// Named when it was created, and never probed: a copy probes by itself, and
/// can fail before the database has run in any mode.
#[tokio::test]
async fn a_database_that_never_ran_is_scheduled_once_it_has_a_position() {
    let node = Node::new().await;
    for mode in ["cdc", "auto", "polling"] {
        let body = serde_json::json!({
            "name": mode, "mode": mode, "dsn": "mysql://pintail:secret@127.0.0.1:1/shop",
        });
        let (status, created) = node
            .call(
                "POST",
                "/api/databases",
                Some(&node.admin),
                Some(&body.to_string()),
            )
            .await;
        assert!(status.is_success(), "{created}");
        let id = created["id"].as_str().expect("id").to_owned();
        let metadata = node.metadata();
        let report = serde_json::to_string(&supervisor::baskets("CASCADE")).expect("report");
        metadata
            .refresh_database_probe_json(&id, &report, NOW)
            .expect("the copy's own probe");
        metadata.begin_resnapshot(&id, None, NOW).expect("begin");
        metadata
            .insert_snapshot_checkpoint_if_absent(&id, "polling", None, None, None, NOW)
            .expect("position");
        crate::snapshot::leave_unfinished(&metadata, &id, "cut short").expect("failed");
        assert_eq!(record(&metadata, &id).effective_mode, None);
        tick(&node, &id, 2).await;
        let runs = metadata.sync_runs(Some(&id), 50).expect("runs");
        let ran = |kind: &str| runs.iter().any(|run| run.kind == kind);
        // Change capture cannot start from a polling position: it is copied
        // anew, as after a switch.
        let copied = mode != "polling" && ran("snapshot") && !ran("cdc");
        assert!(copied || ran("polling"), "{mode}: {runs:?}");
    }
}

/// Every attempt probes the whole source, so one that fails is not repeated
/// on every tick.
#[tokio::test]
async fn the_copy_for_a_switch_to_cdc_waits_after_a_failure() {
    let node = Node::new().await;
    let id = streaming(&node, "polling").await;
    let metadata = node.metadata();
    metadata
        .insert_snapshot_checkpoint_if_absent(&id, "polling", None, None, None, NOW)
        .expect("position");
    metadata.set_database_mode(&id, "cdc", NOW).expect("switch");
    tick(&node, &id, 3).await;
    let runs = metadata.sync_runs(Some(&id), 50).expect("runs");
    let copies = runs.iter().filter(|run| run.kind == "snapshot").count();
    assert_eq!(copies, 1, "{runs:?}");
}

/// One table is copied at a time, and the choice is by name.
#[tokio::test]
async fn a_table_that_fails_does_not_hold_up_the_next() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    metadata
        .upsert_snapshot_table(&id, "basket_lines", None, None)
        .expect("half copied");
    metadata
        .abandon_table_copies(&id, "cut short")
        .expect("flag");
    metadata
        .fail_table_copy(&id, "baskets", "cut short", true)
        .expect("flag");
    // Set aside by the stream, so its copy never began.
    metadata
        .upsert_snapshot_table(&id, "coupons", Some("[\"id\"]"), Some("[\"id\"]"))
        .expect("register");
    metadata
        .complete_snapshot_table(&id, "coupons")
        .expect("copy");
    metadata
        .mark_table_needs_resync(&id, "coupons", "ALTER")
        .expect("flag");
    // Before the later ones every wait is over, as it is when each attempt
    // takes longer than the longest wait.
    for waited in [false, false, true, true, true] {
        if waited {
            crate::snapshot::end_waits(&id);
        }
        crate::controls::auto_resync_quarantined(&node.state, &id);
        wait_until_free(&node, &id).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut runs = metadata.sync_runs(Some(&id), 50).expect("runs");
    runs.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let tried = runs
        .iter()
        .filter_map(|run| run.table_name.as_deref())
        .collect::<Vec<_>>();
    let turns = [
        "basket_lines",
        "baskets",
        "coupons",
        "basket_lines",
        "baskets",
    ];
    assert_eq!(tried, turns);
}

/// A source that is down is one outage, however often a copy asks for it.
#[tokio::test]
async fn a_full_copy_that_cannot_reach_its_source_reports_an_outage() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let mut metadata = node.metadata();
    metadata.reset_database_replication(&id, NOW).expect("wipe");
    let mut events = node.state.subscribe().expect("events");
    for _ in 0..3 {
        crate::snapshot::begin_snapshot_job(&node.state, &id, true).expect("begin");
        wait_until_free(&node, &id).await;
    }
    let mut kinds = Vec::new();
    while let Ok(event) = events.try_recv() {
        kinds.push(event.kind);
    }
    kinds.retain(|kind| kind.starts_with("replication."));
    assert!(
        kinds.len() == 1 && kinds[0] != "replication.error",
        "{kinds:?}"
    );
}

/// A cycle with no whole table reached its source, and that is all: the
/// database mirrors nothing, and does not read as if it did.
#[test]
fn a_database_without_a_whole_table_does_not_read_as_live() {
    let directory = tempfile::tempdir().expect("data directory");
    let path = directory.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&path).expect("metadata");
    metadata
        .upsert_database("db", "shop", b"secret", NOW)
        .expect("database");
    let cycle_ends = |expected: &str| {
        metadata
            .set_database_replication_state("db", "cdc", NOW)
            .expect("a cycle ends");
        assert_eq!(record(&metadata, "db").state, expected);
        // As the stream does all the while.
        metadata
            .upsert_snapshot_checkpoint("db", "gtid", Some("a:1-5"), None, None, NOW)
            .expect("position");
        let position = metadata.snapshot_checkpoint("db").expect("read");
        MetaStore::open(&path)
            .expect("the stream's own")
            .commit_cdc_checkpoint("db", &position.expect("position"), &[], NOW)
            .expect("a checkpoint");
        assert_eq!(record(&metadata, "db").state, expected);
    };
    for name in ["baskets", "basket_lines"] {
        metadata
            .upsert_snapshot_table("db", name, None, None)
            .expect("register");
    }
    metadata.set_database_mode("db", "cdc", NOW).expect("mode");
    metadata.abandon_table_copies("db", "failed").expect("flag");
    cycle_ends("error");
    metadata
        .finish_table_resnapshot("db", "baskets", "streaming")
        .expect("one is whole");
    cycle_ends("streaming");
}

/// Whatever an operator changes may be what a copy failed for.
#[tokio::test]
async fn an_edit_ends_the_wait_after_a_copy_that_failed() {
    let node = Node::new().await;
    let id = streaming(&node, "polling").await;
    let path = format!("/api/databases/{id}");
    let edit = r#"{"name":"polling","mode":"polling","keyless_policy":"auto_resync",
        "poll_interval_seconds":5,"reconcile_interval_seconds":60}"#;
    for (method, uri, body) in [
        ("PUT", path.clone(), Some(edit)),
        ("POST", format!("{path}/tables/baskets/pause"), None),
        ("POST", format!("{path}/tables/baskets/resume"), None),
    ] {
        let hour = Duration::from_secs(3600);
        crate::snapshot::table_copy_failed(&id, "baskets", hour, false);
        let (status, answer) = node.call(method, &uri, Some(&node.admin), body).await;
        assert!(status.is_success(), "{uri}: {answer}");
        let waits = crate::snapshot::copy_has_to_wait(&id, "baskets");
        assert_eq!(waits, uri.ends_with("/pause"), "{uri}");
    }
}

/// A restart in a full copy starts it over. When the source is away just
/// then, that stays owed, and nothing the copy had finished reads as whole.
#[tokio::test]
async fn a_copy_cut_short_by_a_restart_stays_owed_while_the_source_is_away() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    // One the source dropped long ago is kept, and is no table of this copy.
    metadata
        .upsert_snapshot_table(&id, "coupons", Some("[\"id\"]"), Some("[\"id\"]"))
        .expect("register");
    metadata
        .complete_snapshot_table(&id, "coupons")
        .expect("copy");
    metadata
        .mark_table_orphaned(&id, "coupons", "dropped", NOW)
        .expect("retain");
    metadata.begin_resnapshot(&id, None, NOW).expect("begin");
    metadata
        .insert_snapshot_checkpoint_if_absent(&id, "gtid", Some("a:1-5"), None, None, NOW)
        .expect("position");
    metadata
        .complete_snapshot_table(&id, "baskets")
        .expect("whole");
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = supervisor::spawn(node.state.clone(), shutdown.subscribe());
    let started = Instant::now();
    while record(&metadata, &id).state != "error" {
        assert!(started.elapsed() < Duration::from_secs(30), "no attempt");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    shutdown.send(()).expect("stop");
    supervisor.await.expect("supervisor");
    // The failure is on the record before the wait that follows it begins.
    wait_until_free(&node, &id).await;
    assert!(metadata.full_copy_owed(&id).expect("read"));
    let tables = metadata.tables(&id).expect("tables");
    let whole =
        |table: &pintail_meta::TableRecord| table.copy_complete && table.state != "excluded";
    assert!(!tables.iter().any(whole), "{tables:?}");
    // And it is what starts next, once its wait is over.
    crate::snapshot::end_waits(&id);
    let before = metadata.sync_runs(Some(&id), 50).expect("runs").len();
    tick(&node, &id, 1).await;
    let runs = metadata.sync_runs(Some(&id), 50).expect("runs");
    assert!(
        runs.len() > before && runs.iter().all(|run| run.kind == "snapshot"),
        "{runs:?}"
    );
}

/// A table that was copied, and set aside again for the same reason, rests
/// for a while. The others are not held up by it, though it never failed.
#[tokio::test]
async fn a_table_at_rest_does_not_hold_up_the_next() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    let set_aside = |table: &str| {
        metadata
            .upsert_snapshot_table(&id, table, Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("register");
        metadata.complete_snapshot_table(&id, table).expect("copy");
        metadata
            .mark_table_needs_resync(&id, table, "ALTER")
            .expect("flag");
    };
    let hour = Duration::from_secs(3600);
    for table in ["baskets", "basket_lines"] {
        set_aside(table);
        crate::controls::auto_resync_quarantined(&node.state, &id);
        wait_until_free(&node, &id).await;
        if table == "baskets" {
            // Its copy lands after all, and it is set aside again.
            crate::snapshot::table_copy_landed(&id, table);
            set_aside(table);
        } else {
            crate::snapshot::table_copy_failed(&id, table, hour, false);
            crate::snapshot::end_waits(&id);
        }
    }
    crate::controls::auto_resync_quarantined(&node.state, &id);
    wait_until_free(&node, &id).await;
    let mut runs = metadata.sync_runs(Some(&id), 50).expect("runs");
    runs.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let tried = runs
        .iter()
        .filter_map(|run| run.table_name.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(tried, ["baskets", "basket_lines", "basket_lines"]);
}

/// The stream copies a table made again under the name of one whose copy had
/// failed. When a later change sets that table aside, it is copied at once: the
/// wait belonged to the copy that is no longer owed.
#[tokio::test]
async fn a_table_made_again_does_not_inherit_the_wait_of_a_failed_copy() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let metadata = node.metadata();
    let hour = Duration::from_secs(3600);
    let tried = || {
        let runs = metadata.sync_runs(Some(&id), 50).expect("runs");
        let of_baskets =
            |run: &&pintail_meta::SyncRunRecord| run.table_name.as_deref() == Some("baskets");
        runs.iter().filter(of_baskets).count()
    };
    metadata
        .upsert_snapshot_table(&id, "baskets", Some("[\"id\"]"), Some("[\"id\"]"))
        .expect("register");
    metadata
        .fail_table_copy(&id, "baskets", "a value it cannot map", true)
        .expect("fail");
    crate::snapshot::table_copy_failed(&id, "baskets", hour, false);
    crate::controls::auto_resync_quarantined(&node.state, &id);
    wait_until_free(&node, &id).await;
    assert_eq!(tried(), 0, "the copy that failed is still owed, and waits");

    metadata
        .complete_snapshot_table(&id, "baskets")
        .expect("the stream's own copy");
    metadata
        .mark_table_needs_resync(&id, "baskets", "UPDATE without a key")
        .expect("flag");
    crate::controls::auto_resync_quarantined(&node.state, &id);
    wait_until_free(&node, &id).await;
    assert_eq!(tried(), 1);
}

/// The source can come back between a cycle that did not find it and the copy
/// that would follow. That copy would then hold the slot, and every other
/// table would wait for it; so it does not start before a cycle has gone on.
#[tokio::test]
async fn no_copy_goes_before_the_cycle_that_finds_the_source_again() {
    let node = Node::new().await;
    for mode in ["cdc", "polling"] {
        let id = streaming(&node, mode).await;
        let metadata = node.metadata();
        // A cycle that gets as far as the source needs tables to open.
        let probe = record(&metadata, &id).probe_json.expect("probe");
        let mut probe = serde_json::from_str::<serde_json::Value>(&probe).expect("JSON");
        let columns = serde_json::json!([{
            "id": 1, "name": "id", "mysql_data_type": "bigint",
            "mysql_column_type": "bigint", "pintail_type": "int64", "nullable": false,
            "character_set": null, "collation": null, "generated_stored": false,
            "auto_increment": false, "default_generated": false, "ordinal": 0,
        }]);
        for table in probe["tables"].as_array_mut().expect("tables") {
            table["columns"] = columns.clone();
        }
        metadata
            .refresh_database_probe_json(&id, &probe.to_string(), NOW)
            .expect("probe");
        if mode == "cdc" {
            metadata
                .insert_snapshot_checkpoint_if_absent(
                    &id,
                    "gtid",
                    Some("3e11fa47-71ca-11e1-9e33-c80aa9429562:1-5"),
                    Some("bin.000001"),
                    Some(4),
                    NOW,
                )
                .expect("position");
        }
        metadata
            .upsert_snapshot_table(&id, "basket_lines", Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("register");
        metadata
            .fail_table_copy(&id, "basket_lines", "cut short", true)
            .expect("owe its copy");
        let copies = || {
            let runs = metadata.sync_runs(Some(&id), 200).expect("runs");
            runs.iter().filter(|run| run.kind == "resnapshot").count()
        };
        tick(&node, &id, 5).await;
        assert_eq!(copies(), 0, "{mode}: the source is away");
        // The outage may be of the stream alone: they get a turn all the same.
        tick(&node, &id, 55).await;
        // It starts just after the cycle has let go of the slot.
        for _ in 0..1_000 {
            if copies() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(copies(), 1, "{mode}: once in sixty cycles");
    }
}

/// A stream stores a batch on another thread while it reads on. An operator
/// who cancels the cycle, for a reset, drops the stream where it stands, but
/// not that thread: the slot stays taken until it has written its rows and
/// its position, so nothing is written behind the reset.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_cycle_keeps_its_slot_while_a_thread_of_it_still_writes() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let written = std::sync::Arc::new(AtomicBool::new(false));
    let writing = std::sync::Arc::clone(&written);
    let (began, writes) = std::sync::mpsc::channel();
    let store = move || {
        began.send(()).expect("told");
        std::thread::sleep(Duration::from_secs(8));
        writing.store(true, Ordering::Release);
    };
    crate::state::STORING
        .lock()
        .expect("asked for")
        .push((id.clone(), Box::new(store)));
    let claim = node.state.acquire_job(&id).expect("the slot");
    let (resume, _resumed) = tokio::sync::mpsc::unbounded_channel();
    let started_on = record(&node.metadata(), &id);
    supervisor::start_cycle(&node.state, &resume, started_on, claim);
    writes.recv().expect("the thread writes");
    let cancel = crate::state::Preempt::Cancel;
    let slot = node
        .state
        .acquire_operator_job(&id, "a factory reset", cancel);
    let claim = slot.await.expect("the reset gets the slot");
    assert!(written.load(Ordering::Acquire), "before the thread is done");
    drop(claim);
}

/// A source that takes the connection and says nothing: the operator is
/// answered all the same, and nothing here is touched.
#[tokio::test]
async fn a_source_that_says_nothing_holds_no_request() {
    let node = Node::new().await;
    let id = streaming(&node, "cdc").await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listen");
    let port = silent.local_addr().expect("its address").port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok(connection) = silent.accept().await {
            held.push(connection);
        }
    });
    let dsn = format!("mysql://pintail:secret@127.0.0.1:{port}/shop");
    let dsn = node.state.encrypt_dsn(&dsn).expect("DSN");
    let metadata = node.metadata();
    metadata
        .upsert_database(&id, "cdc", &dsn, NOW)
        .expect("DSN");
    let path = format!("/api/databases/{id}/snapshot");
    let body = Some(r#"{"force":true}"#);
    let asked = node.call("POST", &path, Some(&node.admin), body);
    let (status, answer) = tokio::time::timeout(Duration::from_secs(20), asked)
        .await
        .expect("answered in time");
    // The copy itself asks again, and fails by itself.
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    wait_until_free(&node, &id).await;
    let run = &metadata.sync_runs(Some(&id), 1).expect("runs")[0];
    assert_eq!(run.status, "error");
    let error = run.error.as_deref().unwrap_or_default();
    assert!(error.contains("did not say within"), "{error}");
    let table = &metadata.tables(&id).expect("tables")[0];
    assert!(table.copy_complete, "{table:?}");
}
