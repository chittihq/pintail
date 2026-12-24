use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::Write as _,
    path::Path,
    process::{Command, Output, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use mysql_async::{Opts, Pool, prelude::Queryable as _};
use pintail_meta::MetaStore;
use pintail_poll::{
    CdcReconcileScope, PollOptions, PollStrategy, PollTarget, run_cdc_reconciliation,
    run_poll_cycle,
};
use pintail_probe::probe;
use pintail_snapshot::{SnapshotOptions, SnapshotTarget, run_snapshot};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{KeyPart, PrimaryKey, StoredRow, Value};

const DATABASE_ID: &str = "m5-poll-source";

struct MysqlContainer {
    name: String,
    host: String,
    port: u16,
}

impl MysqlContainer {
    fn start() -> Result<Self, String> {
        Self::start_in("+00:00")
    }

    fn start_in(time_zone: &str) -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let name = format!("pintail-m5-poll-{}-{nonce}", std::process::id());
        checked_output(
            Command::new("docker").args([
                "run",
                "--detach",
                "--name",
                &name,
                "--publish",
                "0:3306",
                "--tmpfs",
                "/var/lib/mysql:rw,size=2g",
                "--env",
                "MYSQL_ROOT_PASSWORD=pintail-root",
                "--env",
                "MYSQL_DATABASE=app",
                "mysql:8.4",
                "--skip-log-bin",
                &format!("--default-time-zone={time_zone}"),
                "--sql-mode=NO_ENGINE_SUBSTITUTION",
            ]),
            "start polling source",
        )?;
        let host = docker_host()?;
        let port_output = checked_output(
            Command::new("docker").args(["port", &name, "3306/tcp"]),
            "inspect MySQL published port",
        )?;
        let port = String::from_utf8(port_output.stdout)
            .map_err(|error| error.to_string())?
            .lines()
            .next()
            .and_then(|line| line.rsplit(':').next())
            .and_then(|port| port.parse().ok())
            .ok_or_else(|| "Docker did not report a numeric MySQL port".to_owned())?;
        let container = Self { name, host, port };
        // The official images run a temporary server during initialization
        // and then restart; require consecutive successes so a probe cannot
        // land in that window.
        let mut consecutive = 0;
        for _ in 0..240 {
            if container.query_batch("SELECT 1;").is_ok() {
                consecutive += 1;
                if consecutive >= 3 {
                    return Ok(container);
                }
            } else {
                consecutive = 0;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        Err("polling source did not become ready within 120 seconds".to_owned())
    }

    fn dsn(&self) -> String {
        format!(
            "mysql://pintail:pintail@{}:{}/app",
            dsn_host(&self.host),
            self.port
        )
    }

    fn query_batch(&self, sql: &str) -> Result<String, String> {
        let mut child = Command::new("docker")
            .args([
                "exec",
                "--interactive",
                &self.name,
                "mysql",
                "--user=root",
                "--password=pintail-root",
                "--database=app",
                "--default-character-set=utf8mb4",
                "--batch",
                "--raw",
                "--skip-column-names",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("spawn MySQL client: {error}"))?;
        child
            .stdin
            .take()
            .ok_or_else(|| "MySQL stdin was not piped".to_owned())?
            .write_all(sql.as_bytes())
            .map_err(|error| format!("write MySQL batch: {error}"))?;
        let output = child
            .wait_with_output()
            .map_err(|error| format!("wait for MySQL batch: {error}"))?;
        if output.status.success() {
            String::from_utf8(output.stdout).map_err(|error| error.to_string())
        } else {
            Err(format_output_error("execute MySQL batch", &output))
        }
    }
}

impl Drop for MysqlContainer {
    fn drop(&mut self) {
        let _status = Command::new("docker")
            .args(["rm", "--force", &self.name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn polling_crud_delete_repair_unique_reuse_cascade_and_noop_storage() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(SOURCE_SCHEMA)
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("poll DSN"));
    let report = probe(&pool, "app").await.expect("probe polling source");
    assert!(!report.capabilities.log_bin);
    let child = report
        .tables
        .iter()
        .find(|table| table.name == "cascade_child")
        .expect("cascade child metadata");
    assert!(child.requires_reconciliation);

    let workspace = tempfile::tempdir().expect("poll workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-07-30T00:00:00Z",
        )
        .expect("register database");
    let table_names = [
        "append_rows",
        "cascade_child",
        "cascade_parent",
        "composite_rows",
        "cursor_rows",
        "keyed_rows",
    ];
    let snapshot_targets = report
        .tables
        .iter()
        .filter(|table| table_names.contains(&table.name.as_str()))
        .map(|source| snapshot_target(source, &workspace.path().join(&source.name)))
        .collect();
    let snapshot = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        snapshot_targets,
        SnapshotOptions {
            workers: 2,
            chunk_rows: 2,
            ..SnapshotOptions::default()
        },
    )
    .await
    .expect("initial polling snapshot");
    let mut targets = snapshot
        .targets
        .into_iter()
        .map(|target| {
            let source = target.source().clone();
            PollTarget::new(source, target.into_store()).expect("poll target")
        })
        .collect();

    let baseline = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(false),
    )
    .await
    .expect("establish poll checkpoints");
    assert!(
        baseline
            .tables
            .iter()
            .any(|table| table.table == "cursor_rows" && table.strategy == PollStrategy::Cursor)
    );
    assert!(baseline.tables.iter().any(|table| {
        table.table == "keyed_rows" && table.strategy == PollStrategy::KeyedChecksum
    }));
    assert_eq!(outcome(&baseline, "keyed_rows").chunks_scanned, 2);
    assert_eq!(outcome(&baseline, "keyed_rows").chunks_redumped, 2);
    assert!(baseline.tables.iter().any(|table| {
        table.table == "append_rows" && table.strategy == PollStrategy::AppendRebuild
    }));
    targets = baseline.targets;

    mysql
        .query_batch(
            "UPDATE cursor_rows SET value='alpha-2',updated_at=NOW(6) WHERE id=1;\
             UPDATE cursor_rows SET deleted_at=NOW(6),updated_at=NOW(6) WHERE id=2;\
             INSERT INTO cursor_rows(email,value,updated_at) \
               VALUES ('three@example.com','gamma',NOW(6));\
             UPDATE keyed_rows SET value='one-2' WHERE id=1;\
             DELETE FROM keyed_rows WHERE id=2;\
             INSERT INTO keyed_rows VALUES (3,'three');\
             DELETE FROM composite_rows WHERE tenant_id=1 AND item_id=2;\
             UPDATE composite_rows SET value='two-one-updated' \
               WHERE tenant_id=2 AND item_id=1;\
             INSERT INTO composite_rows VALUES (2,2,'two-two');\
             INSERT INTO append_rows VALUES ('second');",
        )
        .expect("mutate polled tables");
    let changed = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(false),
    )
    .await
    .expect("poll changed rows");
    let cursor = outcome(&changed, "cursor_rows");
    assert_eq!((cursor.ingested, cursor.tombstones), (2, 1));
    let keyed = outcome(&changed, "keyed_rows");
    assert_eq!((keyed.ingested, keyed.tombstones), (2, 1));
    assert_eq!((keyed.chunks_scanned, keyed.chunks_redumped), (2, 1));
    assert_eq!(
        (
            outcome(&changed, "composite_rows").ingested,
            outcome(&changed, "composite_rows").tombstones,
        ),
        (2, 1)
    );
    // The row that was there stays as it is.
    assert_eq!(outcome(&changed, "append_rows").ingested, 1);
    targets = changed.targets;
    assert_ids(&targets, "cursor_rows", &[1, 3]);
    assert_ids(&targets, "keyed_rows", &[1, 3]);
    assert_composite_keys(&targets, "composite_rows", &[(1, 1), (2, 1), (2, 2)]);
    assert_eq!(row_count(&targets, "append_rows"), 2);

    mysql
        .query_batch(
            "DELETE FROM cursor_rows WHERE id=1;\
             INSERT INTO cursor_rows(email,value,updated_at) \
               VALUES ('one@example.com','replacement',NOW(6));",
        )
        .expect("reuse unique value");
    let repaired = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(false),
    )
    .await
    .expect("audit-triggered repair");
    assert!(!outcome(&repaired, "cursor_rows").reconciled);
    assert_eq!(outcome(&repaired, "cursor_rows").unique_repairs, 1);
    targets = repaired.targets;
    assert_ids(&targets, "cursor_rows", &[3, 4]);

    let token_before_blindspot = MetaStore::open(&metadata_path)
        .unwrap()
        .poll_state(DATABASE_ID, "cursor_rows")
        .unwrap()
        .unwrap()
        .source_token_json;
    mysql
        .query_batch(
            "SET @pintail_boundary=(SELECT MAX(updated_at) FROM cursor_rows);\
             DELETE FROM cursor_rows WHERE id=3;\
             INSERT INTO cursor_rows(email,value,updated_at) \
               VALUES ('five@example.com','epsilon',@pintail_boundary);",
        )
        .expect("create count-neutral delete blind spot");
    let blind = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(false),
    )
    .await
    .expect("cursor sync before reconcile");
    assert_eq!(outcome(&blind, "cursor_rows").ingested, 1);
    // The deleted row is still held, and nothing in this cycle can tell.
    assert!(!outcome(&blind, "cursor_rows").verified);
    assert!(outcome(&blind, "keyed_rows").verified);
    assert_eq!(
        MetaStore::open(&metadata_path)
            .unwrap()
            .poll_state(DATABASE_ID, "cursor_rows")
            .unwrap()
            .unwrap()
            .source_token_json,
        token_before_blindspot,
        "count/MAX token is intentionally unchanged in the regression window"
    );
    targets = blind.targets;
    assert_ids(&targets, "cursor_rows", &[3, 4, 5]);
    let reconciled = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(true),
    )
    .await
    .expect("scheduled delete reconciliation");
    assert_eq!(outcome(&reconciled, "cursor_rows").tombstones, 1);
    assert!(outcome(&reconciled, "cursor_rows").verified);
    targets = reconciled.targets;
    assert_ids(&targets, "cursor_rows", &[4, 5]);

    mysql
        .query_batch("DELETE FROM cascade_parent WHERE id=1;")
        .expect("cascade source delete");
    let mut cascade_options = options(false);
    cascade_options
        .reconcile_tables
        .insert("cascade_child".to_owned());
    let cascade = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        cascade_options,
    )
    .await
    .expect("CDC-mode cascade reconciliation");
    assert_eq!(outcome(&cascade, "cascade_child").tombstones, 1);
    targets = cascade.targets;
    assert_ids(&targets, "cascade_child", &[11]);

    let before = table_storage_bytes(workspace.path());
    for _ in 0..10 {
        let idle = run_poll_cycle(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            PollOptions {
                force: true,
                ..options(false)
            },
        )
        .await
        .expect("idle forced polling scan");
        assert!(
            idle.tables
                .iter()
                .all(|table| table.ingested == 0 && table.tombstones == 0)
        );
        assert_eq!(outcome(&idle, "keyed_rows").chunks_redumped, 0);
        targets = idle.targets;
    }
    assert_eq!(table_storage_bytes(workspace.path()), before);

    // Rows in the log that no cycle synchronized, as one that failed after
    // storing them leaves behind: a cycle that finds nothing changed still
    // has them on disk before it records the table as read.
    targets = targets
        .into_iter()
        .map(|target| {
            let source = target.source().clone();
            let directory = target.store().directory().to_path_buf();
            let schema = target.store().schema().clone();
            drop(target);
            let store = TableStore::open(directory, schema, StoreOptions::default())
                .expect("reopen polled table");
            PollTarget::new(source, store).expect("poll target")
        })
        .collect::<Vec<_>>();
    let left = |targets: &[PollTarget]| {
        targets
            .iter()
            .filter(|target| target.store().has_unsynced_rows())
            .count()
    };
    assert!(left(&targets) > 0, "no table has rows in its log");
    let synced = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(false),
    )
    .await
    .expect("idle cycle after a restart");
    assert_eq!(left(&synced.targets), 0);
    pool.disconnect().await.expect("disconnect polling source");
}

/// Both ways a table's rows are repaired outside its change stream, over
/// rows from a binlog numbered 32768 and left unsynchronized by the process
/// that wrote them: the rows are right and on disk, and the repair is
/// recorded although its version does not fit the control plane.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn repairs_above_the_recordable_versions_are_stored_synchronized_and_recorded() {
    const NEWEST: u64 = 32_768 << 48;
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(SOURCE_SCHEMA)
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("poll DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-07-30T00:00:00Z",
        )
        .expect("register database");
    let names = ["cascade_child", "cascade_parent"];
    let snapshot = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        report
            .tables
            .iter()
            .filter(|table| names.contains(&table.name.as_str()))
            .map(|source| snapshot_target(source, &workspace.path().join(&source.name)))
            .collect(),
        SnapshotOptions::default(),
    )
    .await
    .expect("initial snapshot");
    let mut targets = snapshot
        .targets
        .into_iter()
        .map(|target| {
            let source = target.source().clone();
            PollTarget::new(source, target.into_store()).expect("target")
        })
        .collect::<Vec<_>>();
    let due = ["cascade_child".to_owned()];
    // The source holds (10, 1) and (11, 2). A comparison corrects the first
    // of these; a cascade pass removes the second, whose parent is gone.
    for (scope, wrong, version) in [
        (CdcReconcileScope::Full, (10, 2), NEWEST),
        (CdcReconcileScope::Cascade(&due), (12, 99), NEWEST + 10),
    ] {
        targets = targets
            .into_iter()
            .map(|target| with_child_row(target, wrong, version))
            .collect();
        let repaired = run_cdc_reconciliation(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            scope,
            10,
        )
        .await
        .unwrap_or_else(|error| panic!("{scope:?}: {error}"));
        for table in &repaired.tables {
            assert!(table.error.is_none(), "{scope:?}: {:?}", table.error);
        }
        targets = repaired.targets;
        let child = table(&targets, "cascade_child").store();
        let rows = child
            .snapshot()
            .scan()
            .expect("scan child")
            .into_iter()
            .map(|row| row.values().to_vec())
            .collect::<Vec<_>>();
        let expected =
            [(10, 1), (11, 2)].map(|(id, parent)| vec![Value::UInt64(id), Value::UInt64(parent)]);
        assert_eq!(rows, expected, "{scope:?}");
        assert!(
            child.snapshot().max_row_version() > Some(version),
            "{scope:?}"
        );
        assert!(!child.has_unsynced_rows(), "{scope:?} left rows in the log");
        let state = MetaStore::open(&metadata_path)
            .unwrap()
            .poll_state(DATABASE_ID, "cascade_child")
            .unwrap()
            .expect("the repair is recorded");
        assert_eq!(state.version, 0, "{scope:?}");
        assert!(state.last_reconcile_at.is_some(), "{scope:?}");
    }
    pool.disconnect().await.expect("disconnect source");
}

/// The child table with one more row in its log, opened again by a process
/// that does not know whether the row is on disk; any other table as it is.
fn with_child_row(target: PollTarget, (id, parent): (u64, u64), version: u64) -> PollTarget {
    if target.source().name != "cascade_child" {
        return target;
    }
    let source = target.source().clone();
    let mut store = target.into_store();
    store
        .ingest_cdc(vec![StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
            vec![Value::UInt64(id), Value::UInt64(parent)],
            version,
            false,
        )])
        .expect("child row");
    let (directory, schema) = (store.directory().to_path_buf(), store.schema().clone());
    drop(store);
    let store = TableStore::open(directory, schema, StoreOptions::default()).expect("reopen");
    assert!(store.has_unsynced_rows());
    PollTarget::new(source, store).expect("target")
}

/// A pass writes the rows it found changed and no other: one that is as it
/// was keeps its version, between two that changed, and one that comes back
/// after its deletion is a row again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_pass_writes_only_the_rows_that_changed() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let columns = "id INT PRIMARY KEY, body VARCHAR(20)";
    mysql
        .query_batch(&format!(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE summed ({columns}); INSERT INTO summed VALUES (1,'a'),(2,'b'),(3,'c');\
             CREATE TABLE timed ({columns}, updated_at TIMESTAMP NOT NULL);\
             INSERT INTO timed SELECT id, body, '2026-07-01 10:00:00' FROM summed;"
        ))
        .expect("polling schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let mut targets = Vec::new();
    for source in &report.tables {
        metadata
            .upsert_snapshot_table(DATABASE_ID, &source.name, None, None)
            .expect("register the table");
        let store = TableStore::open(
            workspace.path().join(&source.name),
            source.table_schema().expect("schema"),
            StoreOptions::default(),
        )
        .expect("store");
        targets.push(PollTarget::new(source.clone(), store).expect("target"));
    }
    let steps = [
        "SELECT 1;",
        "UPDATE summed SET body = 'x' WHERE id <> 2; UPDATE timed SET body = 'x' WHERE id <> 2;",
        "DELETE FROM summed WHERE id = 1; DELETE FROM timed WHERE id = 1;",
        "INSERT INTO summed VALUES (1,'a'); INSERT INTO timed VALUES (1,'a','2026-07-01 10:00:00');",
    ];
    let mut first = BTreeMap::new();
    for (step, sql) in steps.into_iter().enumerate() {
        mysql.query_batch(sql).expect(sql);
        let polled = run_poll_cycle(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            PollOptions {
                reconcile: true,
                source_defaults_agree: true,
                ..PollOptions::default()
            },
        )
        .await
        .expect("poll");
        for name in ["summed", "timed"] {
            let outcome = outcome(&polled, name);
            assert_eq!(
                (outcome.ingested, outcome.tombstones),
                [(3, 0), (2, 0), (0, 1), (1, 0)][step],
                "{name} after {sql}"
            );
            assert!(outcome.verified, "{name} after {sql}");
            let rows = table(&polled.targets, name)
                .store()
                .snapshot()
                .scan()
                .expect("scan");
            assert_eq!(
                rows.len(),
                if step == 2 { 2 } else { 3 },
                "{name} after {sql}"
            );
            let unchanged = &rows[rows.len() - 2];
            let version = *first.entry(name).or_insert(unchanged.version());
            assert_eq!(unchanged.version(), version, "{name} row 2 after {sql}");
        }
        targets = polled.targets;
    }
    pool.disconnect().await.expect("disconnect");
}

/// The polling state as an earlier release left it: it knew no session, and
/// noted none.
fn as_left_by_an_earlier_release(metadata_path: &Path, tables: &[&str]) {
    let mut metadata = MetaStore::open(metadata_path).expect("metadata");
    for name in tables {
        let state = metadata
            .poll_state(DATABASE_ID, name)
            .expect("state")
            .expect("polled");
        let mut token: serde_json::Value =
            serde_json::from_str(state.source_token_json.as_deref().expect("token"))
                .expect("token JSON");
        token.as_object_mut().expect("object").remove("session");
        let (token, cursor) = (token.to_string(), token["maximum"].to_string());
        metadata
            .commit_poll_state(
                DATABASE_ID,
                name,
                &pintail_meta::PollStateUpdate {
                    cursor_column: state.cursor_column.as_deref(),
                    cursor_json: state.cursor_column.as_ref().map(|_| cursor.as_str()),
                    source_token_json: Some(&token),
                    source_count: state.source_count,
                    version: state.version,
                    reconciled: false,
                },
                "2026-07-01T00:00:00Z",
            )
            .expect("state of the earlier release");
    }
}

/// Every row of a table as text, in key order, from either side.
fn shown(targets: &[PollTarget], name: &str) -> Vec<String> {
    let mut rows = table(targets, name)
        .store()
        .snapshot()
        .scan()
        .expect("scan")
        .into_iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|value| match value {
                    Value::Boolean(value) => u8::from(*value).to_string(),
                    Value::Int64(value) => value.to_string(),
                    Value::UInt64(value) => value.to_string(),
                    Value::Utf8(value) => value.clone(),
                    Value::Binary(value) => value.iter().fold(String::new(), |mut hex, byte| {
                        write!(hex, "{byte:02X}").expect("write to a string");
                        hex
                    }),
                    Value::Null => "NULL".to_owned(),
                    other => panic!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

/// The one full comparison after an upgrade, in pages of two rows: for each
/// kind of key both sides order alike, with rows gone, new and changed at a
/// page's edge, before the first key and past the last. A text key and a
/// soft-delete column are compared the other way, which reads by the cursor;
/// the source's own log says which way was taken.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_comparison_streamed_by_key_ends_as_the_source_is() {
    // Name, key columns, key, how a key is shown, the first keys, the later.
    let kinds = [
        (
            "signed",
            "k INT",
            "k",
            "k",
            "(-9),(-5),(-1),(0),(3),(7),(8)",
            "(-20),(-6),(1),(2),(90)",
        ),
        (
            "large",
            "k BIGINT UNSIGNED",
            "k",
            "k",
            "(1),(5),(9223372036854775807),(9223372036854775808),(18446744073709551613)",
            "(0),(6),(9223372036854775809),(18446744073709551615)",
        ),
        (
            "pair",
            "k INT, l INT",
            "k, l",
            "k, l",
            "(1,-1),(1,5),(1,6),(2,0),(2,1),(3,9)",
            "(0,1),(1,0),(1,7),(2,-3),(4,0)",
        ),
        (
            "bytes",
            "k VARBINARY(4)",
            "k",
            "HEX(k)",
            "(x'00'),(x'0000'),(x'7F'),(x'80'),(x'FF'),(x'FF01')",
            "(x'000001'),(x'7F00'),(x'81'),(x'FFFF')",
        ),
        (
            "words",
            "k VARCHAR(8)",
            "k",
            "k",
            "('B'),('a'),('c'),('D'),('z')",
            "('A1'),('b2'),('zz')",
        ),
        // Read as a boolean, and other numbers in it all the same.
        (
            "flags",
            "k TINYINT(1), l INT",
            "k, l",
            "IF(k, 1, 0), l",
            "(-1,1),(-1,2),(0,1),(0,2),(2,3),(2,4),(2,5),(2,6)",
            "(-1,7),(0,9),(1,8)",
        ),
        (
            "marked",
            "k INT",
            "k",
            "k",
            "(1),(2),(3),(4),(5),(6)",
            "(0),(7),(8)",
        ),
    ];
    let mysql = MysqlContainer::start_in("+05:30").unwrap_or_else(|error| panic!("{error}"));
    let mut sql = "SET time_zone = '+00:00';\
         CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';"
        .to_owned();
    for (name, columns, key, _, first, _) in kinds {
        write!(
            sql,
            "CREATE TABLE {name} ({columns}, body VARCHAR(20) DEFAULT 'first', deleted_at DATETIME, \
               updated_at TIMESTAMP NOT NULL DEFAULT '2026-07-01 10:00:00', PRIMARY KEY ({key}));\
             INSERT INTO {name} ({key}) VALUES {first};"
        )
        .expect("write to a string");
    }
    mysql.query_batch(&sql).expect("polling schema");
    let before = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let now = Pool::new(
        mysql_async::OptsBuilder::from_opts(Opts::from_url(&mysql.dsn()).expect("DSN"))
            .setup(vec!["SET NAMES utf8mb4", "SET time_zone = '+00:00'"]),
    );
    let report = probe(&now, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let mut targets = Vec::new();
    for source in &report.tables {
        metadata
            .upsert_snapshot_table(DATABASE_ID, &source.name, None, None)
            .expect("register the table");
        let store = TableStore::open(
            workspace.path().join(&source.name),
            source.table_schema().expect("schema"),
            StoreOptions::default(),
        )
        .expect("store");
        targets.push(PollTarget::new(source.clone(), store).expect("target"));
    }
    let options = |source_defaults_agree, reconcile| PollOptions {
        chunk_rows: 2,
        reconcile,
        source_defaults_agree,
        soft_delete_columns: [("marked".to_owned(), "deleted_at".to_owned())]
            .into_iter()
            .collect(),
        ..PollOptions::default()
    };
    let source_rows = |name: &str, shown: &str| {
        let kept = if name == "marked" {
            "WHERE deleted_at IS NULL"
        } else {
            ""
        };
        let rows = mysql
            .query_batch(&format!(
                "SET time_zone = '+00:00'; SELECT CONCAT_WS('|', {shown}, body, \
                   IFNULL(deleted_at,'NULL'), updated_at) FROM {name} {kept};"
            ))
            .expect("source rows");
        let mut rows = rows.lines().map(str::to_owned).collect::<Vec<_>>();
        rows.sort();
        rows
    };
    let polled = run_poll_cycle(
        &before,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(true, false),
    )
    .await
    .expect("the earlier release");
    as_left_by_an_earlier_release(&metadata_path, &kinds.map(|kind| kind.0));
    // Gone: the first row, one in the middle and the last. No cursor moves.
    let mut sql = String::new();
    for (name, _, key, _, _, later) in kinds {
        for order in ["ASC", "DESC"] {
            let by = key.replace(',', &format!(" {order},"));
            write!(sql, "DELETE FROM {name} ORDER BY {by} {order} LIMIT 1;").expect("write");
        }
        write!(
            sql,
            "UPDATE {name} SET body = 'changed' ORDER BY {key} LIMIT 2; \
             INSERT INTO {name} ({key}) VALUES {later};"
        )
        .expect("write to a string");
    }
    sql.push_str(
        "UPDATE marked SET deleted_at = '2026-07-02 00:00:00' WHERE k IN (3,7);\
         SET GLOBAL log_output = 'TABLE'; SET GLOBAL general_log = ON;",
    );
    mysql
        .query_batch(&sql)
        .expect("changes while the mirror is down");
    let polled = run_poll_cycle(
        &now,
        &metadata_path,
        DATABASE_ID,
        &report,
        polled.targets,
        options(false, false),
    )
    .await
    .expect("the comparison");
    mysql
        .query_batch("SET GLOBAL general_log = OFF;")
        .expect("log");
    for (name, _, _, key, _, _) in kinds {
        assert_eq!(
            shown(&polled.targets, name),
            source_rows(name, key),
            "{name}"
        );
        assert!(outcome(&polled, name).compared_in_full, "{name}");
        let by_cursor = mysql
            .query_batch(&format!(
                "SELECT COUNT(*) FROM mysql.general_log WHERE command_type = 'Execute' \
                   AND argument LIKE '%FROM `app`.`{name}` ORDER BY `updated_at`%';"
            ))
            .expect("the source's log");
        assert_eq!(
            by_cursor.trim() != "0",
            matches!(name, "words" | "marked" | "flags"),
            "{name} was read whole by its cursor {by_cursor} times"
        );
    }
    before.disconnect().await.expect("disconnect");
    now.disconnect().await.expect("disconnect");
}

/// Rows that change while the pages are read: their cursor moves past where
/// the comparison began, so the next cycle has them, on whichever side of
/// the page they were.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn rows_that_change_during_the_comparison_are_right_after_the_next_cycle() {
    let mysql = MysqlContainer::start_in("+05:30").unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "SET time_zone = '+00:00'; SET SESSION cte_max_recursion_depth = 10000;\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE notes (id INT PRIMARY KEY, body VARCHAR(20), updated_at TIMESTAMP NOT NULL);\
             INSERT INTO notes WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < 6000)\
               SELECT n * 10, 'first', '2026-07-01 10:00:00' FROM d;",
        )
        .expect("polling schema");
    let before = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let now = Pool::new(
        mysql_async::OptsBuilder::from_opts(Opts::from_url(&mysql.dsn()).expect("DSN"))
            .setup(vec!["SET NAMES utf8mb4", "SET time_zone = '+00:00'"]),
    );
    let report = probe(&now, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    metadata
        .upsert_snapshot_table(DATABASE_ID, "notes", None, None)
        .expect("register the table");
    let source = report.tables[0].clone();
    let store = TableStore::open(
        workspace.path().join("notes"),
        source.table_schema().expect("schema"),
        StoreOptions::default(),
    )
    .expect("store");
    let targets = vec![PollTarget::new(source, store).expect("target")];
    let options = |chunk_rows, agree| PollOptions {
        chunk_rows,
        source_defaults_agree: agree,
        ..PollOptions::default()
    };
    let polled = run_poll_cycle(
        &before,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        options(10_000, true),
    )
    .await
    .expect("the earlier release");
    as_left_by_an_earlier_release(&metadata_path, &["notes"]);
    let comparing = run_poll_cycle(
        &now,
        &metadata_path,
        DATABASE_ID,
        &report,
        polled.targets,
        options(2, false),
    );
    let changing = async {
        let mut connection = mysql_async::Conn::from_url(format!(
            "mysql://root:pintail-root@{}:{}/app",
            dsn_host(&mysql.host),
            mysql.port
        ))
        .await
        .expect("root");
        let mut rounds = 0_u32;
        // From both ends towards the middle, so the reader passes them.
        for step in 0..60_u32 {
            let (low, high) = (step * 100 + 10, 60_000 - step * 100);
            for sql in [
                format!(
                    "UPDATE notes SET body = 'during', updated_at = NOW() WHERE id IN ({low},{high})"
                ),
                format!(
                    "INSERT INTO notes VALUES ({},'new',NOW()),({},'new',NOW())",
                    low + 1,
                    high + 1
                ),
            ] {
                connection.query_drop(sql).await.expect("a change");
            }
            rounds += 1;
        }
        connection.disconnect().await.expect("disconnect");
        rounds
    };
    let (polled, rounds) = tokio::join!(comparing, changing);
    assert_eq!(rounds, 60);
    let polled = run_poll_cycle(
        &now,
        &metadata_path,
        DATABASE_ID,
        &report,
        polled.expect("the comparison").targets,
        options(10_000, false),
    )
    .await
    .expect("the next cycle");
    assert!(!outcome(&polled, "notes").compared_in_full);
    let source = mysql
        .query_batch(
            "SET time_zone = '+00:00'; SELECT CONCAT_WS('|', id, body, updated_at) FROM notes;",
        )
        .expect("source rows");
    let mut source = source.lines().map(str::to_owned).collect::<Vec<_>>();
    source.sort();
    assert_eq!(source.len(), 6_120);
    assert!(shown(&polled.targets, "notes") == source, "the rows differ");
    before.disconnect().await.expect("disconnect");
    now.disconnect().await.expect("disconnect");
}

/// A release before 0.1.8 read a source in the server's own time zone, and
/// left its cursor in it. East of UTC that cursor is hours ahead: what
/// changed while the mirror was being upgraded lies behind it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_cursor_left_in_the_servers_time_zone_passes_over_nothing() {
    let mysql = MysqlContainer::start_in("+05:30").unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "SET time_zone = '+00:00';\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE notes (id INT PRIMARY KEY, body VARCHAR(20), updated_at TIMESTAMP NOT NULL);\
             CREATE TABLE plain (id INT PRIMARY KEY, at TIMESTAMP NULL);\
             INSERT INTO notes VALUES (1,'one','2026-07-01 10:00:00'),(2,'two','2026-07-01 11:00:00');\
             INSERT INTO plain VALUES (1,'2026-07-01 10:00:00');",
        )
        .expect("polling schema");
    let before = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let now = Pool::new(
        mysql_async::OptsBuilder::from_opts(Opts::from_url(&mysql.dsn()).expect("DSN"))
            .setup(vec!["SET NAMES utf8mb4, time_zone = '+00:00'"]),
    );
    let report = probe(&now, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let targets = report
        .tables
        .iter()
        .map(|source| {
            let store = TableStore::open(
                workspace.path().join(&source.name),
                source.table_schema().expect("schema"),
                StoreOptions::default(),
            )
            .expect("store");
            MetaStore::open(&metadata_path)
                .expect("metadata")
                .upsert_snapshot_table(DATABASE_ID, &source.name, None, None)
                .expect("register the table");
            PollTarget::new(source.clone(), store).expect("target")
        })
        .collect();
    let cycle = |pool: Pool, targets, source_defaults_agree| {
        let (metadata_path, report) = (metadata_path.clone(), report.clone());
        async move {
            let options = PollOptions {
                source_defaults_agree,
                ..PollOptions::default()
            };
            run_poll_cycle(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                targets,
                options,
            )
            .await
            .expect("poll")
        }
    };
    let times = |targets: &[PollTarget], name: &str| {
        table(targets, name)
            .store()
            .snapshot()
            .scan()
            .expect("scan")
            .into_iter()
            .map(|row| match row.values().last() {
                Some(Value::Utf8(time)) => time.clone(),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    let targets = cycle(before.clone(), targets, true).await.targets;
    as_left_by_an_earlier_release(&metadata_path, &["notes", "plain"]);
    assert_eq!(
        times(&targets, "notes"),
        ["2026-07-01 15:30:00", "2026-07-01 16:30:00"]
    );
    mysql
        .query_batch(
            "SET time_zone = '+00:00';\
             UPDATE notes SET body = 'changed', updated_at = '2026-07-01 12:00:00' WHERE id = 1;",
        )
        .expect("a change while the mirror is down");
    let polled = cycle(now.clone(), targets, false).await;
    assert!(outcome(&polled, "notes").compared_in_full);
    let targets = polled.targets;
    assert_eq!(
        times(&targets, "notes"),
        ["2026-07-01 12:00:00", "2026-07-01 11:00:00"]
    );
    assert_eq!(times(&targets, "plain"), ["2026-07-01 10:00:00"]);
    // What the earlier release would find, started again: no cursor, so it
    // reads the table from the start.
    let state = MetaStore::open(&metadata_path)
        .expect("metadata")
        .poll_state(DATABASE_ID, "notes")
        .expect("state")
        .expect("polled");
    assert_eq!(state.cursor_json, None);
    // And this one goes on from where it was, without a second comparison:
    // a row behind the cursor stays as it is until a reconciliation.
    mysql
        .query_batch(
            "SET time_zone = '+00:00';\
             UPDATE notes SET updated_at = '2026-07-01 09:00:00' WHERE id = 2;\
             INSERT INTO notes VALUES (3,'three','2026-07-01 13:00:00');",
        )
        .expect("changes on both sides of the cursor");
    let polled = cycle(now.clone(), targets, false).await;
    assert!(!outcome(&polled, "notes").compared_in_full);
    let targets = polled.targets;
    assert_eq!(
        times(&targets, "notes"),
        [
            "2026-07-01 12:00:00",
            "2026-07-01 11:00:00",
            "2026-07-01 13:00:00"
        ]
    );
    before.disconnect().await.expect("disconnect");
    now.disconnect().await.expect("disconnect");
}

/// Stores of the named tables, empty and registered, in the order given.
fn empty_targets(
    report: &pintail_probe::ProbeReport,
    metadata: &MetaStore,
    directory: &Path,
    names: &[&str],
) -> Vec<PollTarget> {
    names
        .iter()
        .map(|name| {
            let source = report
                .tables
                .iter()
                .find(|table| table.name == *name)
                .expect("probed table");
            metadata
                .upsert_snapshot_table(DATABASE_ID, name, None, None)
                .expect("register the table");
            let store = TableStore::open(
                directory.join(name),
                source.table_schema().expect("schema"),
                StoreOptions::default(),
            )
            .expect("store");
            PollTarget::new(source.clone(), store).expect("target")
        })
        .collect()
}

/// A `TINYINT(1)` key column with other numbers than 0 and 1 in it, which the
/// replica's key holds as one truth value: a full comparison ends, and it, a
/// cascade pass and the repair of a `UNIQUE` clash keep the rows the source
/// has and remove the others.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn other_numbers_in_a_boolean_key_are_compared_and_kept() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE flag_first (k TINYINT(1), l INT, body VARCHAR(20), PRIMARY KEY (k, l));\
             INSERT INTO flag_first VALUES (-1,1,'a'),(-1,2,'a'),(-1,3,'a'),(0,1,'a'),(0,2,'a'),\
               (1,20,'a'),(2,5,'a'),(2,6,'a'),(3,7,'a'),(3,8,'a'),(3,9,'a');\
             CREATE TABLE flag_last (k TINYINT(1), l INT, body VARCHAR(20), PRIMARY KEY (l, k));\
             INSERT INTO flag_last VALUES (-1,1,'a'),(0,1,'a'),(2,2,'a'),(0,3,'a'),(3,3,'a'),\
               (1,4,'a'),(0,5,'a'),(2,5,'a'),(2,6,'a');\
             CREATE TABLE worded (w VARCHAR(8), k TINYINT(1), body VARCHAR(20), PRIMARY KEY (k, w));\
             INSERT INTO worded VALUES ('b',-1,'a'),('C',-1,'a'),('a',0,'a'),('d',1,'a'),('E',2,'a'),\
               ('f',2,'a'),('g',3,'a');\
             CREATE TABLE alone (k TINYINT(1) PRIMARY KEY, body VARCHAR(20));\
             INSERT INTO alone VALUES (0,'a'),(2,'a');\
             CREATE TABLE tied (k TINYINT(1), l INT, body VARCHAR(20), PRIMARY KEY (k, l));\
             INSERT INTO tied SELECT k, l, CONCAT(k, ' of ', l) FROM \
               (SELECT -1 AS k UNION ALL SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2) AS k, \
               (SELECT 1 AS l UNION ALL SELECT 2 UNION ALL SELECT 3) AS l;\
             CREATE TABLE owner (id INT PRIMARY KEY); INSERT INTO owner VALUES (1),(2);\
             CREATE TABLE owned (id INT, k TINYINT(1), PRIMARY KEY (id, k),\
               FOREIGN KEY (id) REFERENCES owner (id) ON DELETE CASCADE);\
             INSERT INTO owned VALUES (1,0),(1,2),(2,-1);\
             SET foreign_key_checks = 0; DELETE FROM owner WHERE id = 1;\
             CREATE TABLE coded (k TINYINT(1), l INT, code VARCHAR(8) NOT NULL UNIQUE,\
               updated_at TIMESTAMP NOT NULL, PRIMARY KEY (k, l));\
             INSERT INTO coded VALUES (2,1,'x','2026-07-01 10:00:00'),(2,2,'y','2026-07-01 10:00:00');",
        )
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let compared = [
        ("flag_first", "IF(k, 1, 0), l, body"),
        ("flag_last", "IF(k, 1, 0), l, body"),
        ("worded", "w, IF(k, 1, 0), body"),
        ("alone", "IF(k, 1, 0), body"),
        ("owned", "id, IF(k, 1, 0)"),
        ("owner", "id"),
    ];
    let same = |targets: &[PollTarget], tables: &[(&str, &str)], when: &str| {
        for (name, columns) in tables {
            let source = mysql
                .query_batch(&format!("SELECT CONCAT_WS('|', {columns}) FROM {name};"))
                .expect("source rows");
            let mut source = source.lines().map(str::to_owned).collect::<Vec<_>>();
            source.sort();
            assert_eq!(shown(targets, name), source, "{name} {when}");
        }
    };
    let mut targets = empty_targets(
        &report,
        &metadata,
        workspace.path(),
        &compared.map(|table| table.0),
    );
    for (when, sql) in [
        ("from nothing", "SELECT 1;"),
        (
            "after changes",
            "DELETE FROM flag_first WHERE (k, l) IN ((-1,1),(0,2),(3,8));\
             UPDATE flag_first SET body = 'b' WHERE l IN (2,7); INSERT INTO flag_first VALUES (-1,30,'c'),(2,4,'c');\
             DELETE FROM flag_last WHERE (l, k) IN ((1,-1),(6,2));\
             UPDATE flag_last SET body = 'b' WHERE l IN (2,5); INSERT INTO flag_last VALUES (-1,9,'c');\
             DELETE FROM worded WHERE w IN ('C','a'); UPDATE worded SET body = 'b' WHERE w = 'f';\
             UPDATE alone SET body = 'b';",
        ),
        ("once more", "SELECT 1;"),
        (
            "with 0 and 1 only",
            "UPDATE flag_first SET k = IF(k, 1, 0); UPDATE flag_last SET k = IF(k, 1, 0);\
             DELETE FROM flag_first WHERE l = 7; UPDATE alone SET k = 1 WHERE k = 2;",
        ),
    ] {
        mysql.query_batch(sql).expect(sql);
        // A comparison that does not end holds more memory with every page.
        let compared_in = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            run_cdc_reconciliation(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                targets,
                CdcReconcileScope::Full,
                2,
            ),
        )
        .await;
        let result = compared_in
            .unwrap_or_else(|_| panic!("the comparison {when} did not end"))
            .expect("comparison");
        let removed = result
            .tables
            .iter()
            .map(|table| table.tombstones)
            .sum::<usize>();
        assert_eq!(
            removed,
            match when {
                "after changes" => 7,
                "with 0 and 1 only" => 1,
                _ => 0,
            },
            "{when}"
        );
        targets = result.targets;
        same(&targets, &compared, when);
    }

    // Rows that differ in the number alone are one here: the last of them,
    // wherever a page ends, and it is not written again.
    let mut tied = empty_targets(&report, &metadata, workspace.path(), &["tied"]);
    for (chunk_rows, written) in [(5, 6), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 0)] {
        let result = run_cdc_reconciliation(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            tied,
            CdcReconcileScope::Full,
            chunk_rows,
        )
        .await
        .expect("comparison");
        let outcome = &result.tables[0];
        assert_eq!(
            (outcome.ingested, outcome.tombstones),
            (written, 0),
            "pages of {chunk_rows}"
        );
        tied = result.targets;
        assert_eq!(
            shown(&tied, "tied"),
            [
                "0|1|0 of 1",
                "0|2|0 of 2",
                "0|3|0 of 3",
                "1|1|2 of 1",
                "1|2|2 of 2",
                "1|3|2 of 3"
            ],
            "pages of {chunk_rows}"
        );
    }

    // The replica lacks the parent of (1,2), which the source still holds.
    let passed = run_cdc_reconciliation(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        CdcReconcileScope::Cascade(&["owned".to_owned()]),
        2,
    )
    .await
    .expect("cascade pass");
    same(&passed.targets, &compared, "after a cascade pass");

    let targets = empty_targets(&report, &metadata, workspace.path(), &["coded"]);
    let cycle = |targets| {
        run_poll_cycle(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            PollOptions {
                chunk_rows: 2,
                source_defaults_agree: true,
                ..PollOptions::default()
            },
        )
    };
    let polled = cycle(targets).await.expect("first poll");
    mysql
        .query_batch(
            "DELETE FROM coded WHERE l = 1; INSERT INTO coded VALUES (3,9,'x','2026-07-01 11:00:00');",
        )
        .expect("reuse the value");
    let polled = cycle(polled.targets).await.expect("second poll");
    assert_eq!(outcome(&polled, "coded").unique_repairs, 1);
    same(
        &polled.targets,
        &[("coded", "IF(k, 1, 0), l, code, updated_at")],
        "after a clash",
    );
    pool.disconnect().await.expect("disconnect");
}

/// Tables whose key the source sorts by a number and gives as something else,
/// and how each is shown. An invalid ENUM value is the number 0 and reads as
/// nothing, as a declared empty label does; a SET has both without a mode.
const SORTED_BY_NUMBER: &str = "SET sql_mode = '';\
    CREATE TABLE ranked (k ENUM('z','b','a','m','c'), l INT, PRIMARY KEY (k, l));\
    INSERT INTO ranked SELECT ELT(1 + n DIV 3, 'a', 'b', 'c', 'm', 'z'), n FROM \
      (SELECT ROW_NUMBER() OVER () - 1 AS n FROM information_schema.COLLATIONS LIMIT 15) AS d;\
    CREATE TABLE blank (k ENUM('z','','a'), l INT, PRIMARY KEY (k, l));\
    INSERT INTO blank SELECT n DIV 5, n FROM \
      (SELECT ROW_NUMBER() OVER () - 1 AS n FROM information_schema.COLLATIONS LIMIT 20) AS d;\
    CREATE TABLE unnamed (k ENUM('z','a'), l INT, PRIMARY KEY (k, l));\
    INSERT INTO unnamed SELECT n DIV 5, n FROM \
      (SELECT ROW_NUMBER() OVER () - 1 AS n FROM information_schema.COLLATIONS LIMIT 15) AS d;\
    CREATE TABLE picked (k SET('y','x','w'), l INT, PRIMARY KEY (k, l));\
    INSERT INTO picked SELECT n DIV 3, n FROM \
      (SELECT ROW_NUMBER() OVER () - 1 AS n FROM information_schema.COLLATIONS LIMIT 24) AS d;\
    CREATE TABLE holed (k SET('y','','x'), l INT, PRIMARY KEY (k, l));\
    INSERT INTO holed SELECT n DIV 3, n FROM \
      (SELECT ROW_NUMBER() OVER () - 1 AS n FROM information_schema.COLLATIONS LIMIT 24) AS d;\
    CREATE TABLE switched (k BIT(64) PRIMARY KEY, l INT);\
    INSERT INTO switched VALUES (0,0),(1,1),(2,2),(5,5),(48,48),(49,49),(50,50),(258,258),\
      (9223372036854775808,8),(9223372036854775809,9),(18446744073709551615,15);";
const SORTED_NAMES: [&str; 6] = ["blank", "holed", "picked", "ranked", "switched", "unnamed"];

/// Every page of a comparison begins where the source's own order goes on: a
/// table under an ENUM, a SET or a BIT is read whole, and none of its rows is
/// taken for one that the source no longer has.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn keys_the_source_sorts_by_number_are_compared_whole() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&format!(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             {SORTED_BY_NUMBER}"
        ))
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let names = SORTED_NAMES;
    let mut wrong = Vec::new();
    for streamed in [true, false] {
        let directory = workspace.path().join(streamed.to_string());
        let targets = empty_targets(&report, &metadata, &directory, &names);
        let compared = async {
            if streamed {
                let scope = CdcReconcileScope::Full;
                run_cdc_reconciliation(
                    &pool,
                    &metadata_path,
                    DATABASE_ID,
                    &report,
                    targets,
                    scope,
                    2,
                )
                .await
                .expect("comparison")
                .targets
            } else {
                run_poll_cycle(
                    &pool,
                    &metadata_path,
                    DATABASE_ID,
                    &report,
                    targets,
                    options(true),
                )
                .await
                .expect("poll")
                .targets
            }
        };
        let targets = tokio::time::timeout(std::time::Duration::from_secs(20), compared)
            .await
            .unwrap_or_else(|_| panic!("streamed={streamed}: did not end"));
        for name in names {
            let k = if name == "switched" { "k + 0" } else { "k" };
            let source = mysql
                .query_batch(&format!("SELECT CONCAT_WS('|', {k}, l) FROM {name};"))
                .expect("source rows");
            let mut source = source.lines().map(str::to_owned).collect::<Vec<_>>();
            source.sort();
            let held = shown(&targets, name);
            if held != source {
                wrong.push(format!(
                    "streamed={streamed} {name}: {held:?} of {source:?}"
                ));
            }
        }
        // And once more, over rows that are there already.
        if !streamed {
            let again = run_poll_cycle(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                targets,
                options(true),
            )
            .await
            .expect("poll");
            for name in names {
                let outcome = outcome(&again, name);
                if (outcome.ingested, outcome.tombstones) != (0, 0) {
                    wrong.push(format!("{name}: {outcome:?} over an unchanged source"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
    pool.disconnect().await.expect("disconnect");
}

/// Rows change while a cursor table is read in pages, those at the front
/// first: each moves to the end, and the ones after it come one place
/// forward. All of them are read. With rows moving as fast as they are read
/// the cycle ends all the same, and the one after a quiet source has them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn rows_updated_between_two_cursor_pages_hide_no_other() {
    const ROWS: usize = 4_000;
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&format!(
            "SET SESSION cte_max_recursion_depth = 10000;\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE notes (id INT PRIMARY KEY, body VARCHAR(20), updated_at DATETIME(6) NOT NULL);\
             INSERT INTO notes WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < {ROWS})\
               SELECT n, 'first', '2026-07-01 10:00:00' + INTERVAL n SECOND FROM d;"
        ))
        .expect("polling schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let targets = empty_targets(&report, &metadata, workspace.path(), &["notes"]);
    let cycle = |targets, chunk_rows| {
        run_poll_cycle(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            PollOptions {
                chunk_rows,
                source_defaults_agree: true,
                ..PollOptions::default()
            },
        )
    };
    let done = std::sync::atomic::AtomicBool::new(false);
    let changing = async {
        let mut connection = mysql_async::Conn::from_url(format!(
            "mysql://root:pintail-root@{}:{}/app",
            dsn_host(&mysql.host),
            mysql.port
        ))
        .await
        .expect("root");
        let mut rounds = 0_usize;
        // The first quarter only: the next cycle reads whatever has moved, and
        // would hide that a row in the rest was passed over.
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            let first = rounds * 5 % (ROWS / 4) + 1;
            connection
                .query_drop(format!(
                    "UPDATE notes SET body = 'moved', updated_at = NOW(6) \
                       WHERE id BETWEEN {first} AND {}",
                    first + 4
                ))
                .await
                .expect("a change");
            rounds += 1;
        }
        connection.disconnect().await.expect("disconnect");
        rounds
    };
    let reading = async {
        let polled =
            tokio::time::timeout(std::time::Duration::from_secs(60), cycle(targets, 2)).await;
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        polled
    };
    let (polled, rounds) = tokio::join!(reading, changing);
    assert!(
        rounds > 100,
        "only {rounds} changes while the pages were read"
    );
    let polled = polled.expect("the cycle ends").expect("the first poll");
    let polled = cycle(polled.targets, 10_000).await.expect("the next poll");
    assert!(!outcome(&polled, "notes").compared_in_full);
    let source = mysql
        .query_batch("SELECT CONCAT_WS('|', id, body, updated_at) FROM notes;")
        .expect("source rows");
    let mut source = source.lines().map(str::to_owned).collect::<Vec<_>>();
    source.sort();
    let held = shown(&polled.targets, "notes");
    let differing = source.iter().filter(|row| !held.contains(row)).count();
    assert_eq!(
        (held.len(), differing),
        (ROWS, 0),
        "after {rounds} changes while the pages were read"
    );
    pool.disconnect().await.expect("disconnect");
}

/// The rows the source's handlers have read so far.
fn rows_read(mysql: &MysqlContainer) -> u64 {
    mysql
        .query_batch(
            "SELECT SUM(VARIABLE_VALUE) FROM performance_schema.global_status \
             WHERE VARIABLE_NAME IN ('Handler_read_next', 'Handler_read_rnd_next', 'Handler_read_first');",
        )
        .expect("status")
        .trim()
        .parse()
        .expect("a number")
}

/// A walk by an ENUM, a SET or a BIT finds the next page by a range: its cost
/// grows with the table and the values in it, not with the pages before.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_walk_by_a_number_does_not_read_the_pages_before_again() {
    const ROWS: u64 = 60_000;
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&format!(
            "SET SESSION cte_max_recursion_depth = 100000;\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE ranked (k ENUM('z','b','a','m') NOT NULL, id INT, PRIMARY KEY (k, id));\
             INSERT INTO ranked WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < {ROWS})\
               SELECT 1 + n % 4, n FROM d;\
             CREATE TABLE picked (k SET('y','x') NOT NULL, id INT, PRIMARY KEY (k, id));\
             INSERT INTO picked SELECT id % 4, id FROM ranked;\
             CREATE TABLE switched (k BIT(12) NOT NULL, id INT, PRIMARY KEY (k, id));\
             INSERT INTO switched SELECT id % 4096, id FROM ranked;"
        ))
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let mut read = Vec::new();
    for name in ["ranked", "picked", "switched"] {
        // A copy: the walk and nothing beside it.
        let source = report.tables.iter().find(|table| table.name == name);
        let target = snapshot_target(source.expect("probed"), &workspace.path().join(name));
        let before = rows_read(&mysql);
        let copied = run_snapshot(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            vec![target],
            SnapshotOptions {
                workers: 1,
                chunk_rows: 500,
                ..SnapshotOptions::default()
            },
        )
        .await
        .expect("copy");
        let per_row = (rows_read(&mysql) - before) / ROWS;
        let rows = copied.targets[0].store().snapshot().scan().expect("scan");
        assert_eq!(rows.len() as u64, ROWS, "{name}");
        read.push((name, per_row));
    }
    // 120 pages; with every page read from the start, 60 rows for each one.
    assert!(read.iter().all(|(_, per_row)| *per_row <= 6), "{read:?}");
    pool.disconnect().await.expect("disconnect");
}

/// The labels of a key change places at the source after the probe: a
/// reconciliation goes by the order the source has now, and ends.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn labels_reordered_since_the_probe_cost_no_row() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE ranked (k ENUM('a','b','c'), l INT, PRIMARY KEY (k, l));\
             INSERT INTO ranked SELECT 1 + n DIV 5, n FROM \
               (SELECT ROW_NUMBER() OVER () - 1 AS n FROM information_schema.COLLATIONS LIMIT 15) AS d;",
        )
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let mut targets = empty_targets(&report, &metadata, workspace.path(), &["ranked"]);
    for sql in [
        "SELECT 1;",
        "ALTER TABLE ranked MODIFY k ENUM('c','b','a') NOT NULL; DELETE FROM ranked WHERE l = 7;",
    ] {
        mysql.query_batch(sql).expect(sql);
        let cycle = run_poll_cycle(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            options(true),
        );
        targets = tokio::time::timeout(std::time::Duration::from_secs(20), cycle)
            .await
            .expect("the cycle ends")
            .expect("poll")
            .targets;
        let source = mysql
            .query_batch("SELECT CONCAT_WS('|', k, l) FROM ranked;")
            .expect("source rows");
        let mut source = source.lines().map(str::to_owned).collect::<Vec<_>>();
        source.sort();
        assert_eq!(shown(&targets, "ranked"), source, "after {sql}");
    }
    pool.disconnect().await.expect("disconnect");
}

/// An operator may name any column as the cursor. One that the source sorts
/// by a number moves nowhere when a row changes, and `MAX` takes it for text:
/// such a table is compared by its checksums.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_column_sorted_by_a_number_is_no_cursor() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE jobs (id INT PRIMARY KEY, stage ENUM('z','b','a') NOT NULL,\
               picked SET('y','x') NOT NULL, bits BIT(12) NOT NULL);\
             INSERT INTO jobs VALUES (1,'z','y',1),(2,'b','y',49),(3,'b','y',50);",
        )
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let mut wrong = Vec::new();
    for (at, cursor) in ["stage", "picked", "bits"].into_iter().enumerate() {
        let metadata_path = workspace.path().join(format!("{cursor}.db"));
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
            .expect("register the source");
        let mut targets = empty_targets(
            &report,
            &metadata,
            &workspace.path().join(cursor),
            &["jobs"],
        );
        for sql in [
            "SELECT 1;".to_owned(),
            format!(
                "INSERT INTO jobs VALUES ({},'a','x',4000),({},'z','y',52);",
                at * 2 + 10,
                at * 2 + 11
            ),
        ] {
            mysql.query_batch(&sql).expect("source");
            targets = run_poll_cycle(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                targets,
                PollOptions {
                    chunk_rows: 10,
                    source_defaults_agree: true,
                    cursor_overrides: [("jobs".to_owned(), cursor.to_owned())].into(),
                    ..PollOptions::default()
                },
            )
            .await
            .expect("poll")
            .targets;
        }
        let source =
            mysql.query_batch("SELECT CONCAT_WS('|', id, stage, picked, bits + 0) FROM jobs;");
        let mut source = source
            .expect("source rows")
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        source.sort();
        let held = shown(&targets, "jobs");
        if held != source {
            wrong.push(format!("{cursor}: {held:?} of {source:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    pool.disconnect().await.expect("disconnect");
}

/// Rows change without a pause while tables are compared in full. A table
/// without a key keeps every row that nobody deleted. None that changed in
/// the pass after the comparison, or whose walk was cut short, is taken for
/// current.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn what_changes_in_the_last_pass_is_not_taken_for_current() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "SET SESSION cte_max_recursion_depth = 10000;\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE keyed (id INT PRIMARY KEY, n INT NOT NULL);\
             INSERT INTO keyed WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < 40) SELECT n, 0 FROM d;\
             CREATE TABLE moving (id INT PRIMARY KEY, updated_at DATETIME(6) NOT NULL);\
             INSERT INTO moving VALUES (1,NOW(6)),(2,NOW(6)),(3,NOW(6));\
             CREATE TABLE loose (id INT NOT NULL, n INT NOT NULL);\
             INSERT INTO loose WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < 6000) SELECT n, 0 FROM d;",
        )
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let names = ["keyed", "loose", "moving"];
    let mut targets = empty_targets(&report, &metadata, workspace.path(), &names);
    let done = std::sync::atomic::AtomicBool::new(false);
    let root = format!(
        "mysql://root:pintail-root@{}:{}/app",
        dsn_host(&mysql.host),
        mysql.port
    );
    // Three writers, so that `moving` goes on moving between two of its pages.
    let writer = |statements: fn(u32) -> String| {
        let (root, done) = (root.clone(), &done);
        async move {
            let mut connection = mysql_async::Conn::from_url(root).await.expect("root");
            let mut round = 0_u32;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                round += 1;
                connection
                    .query_drop(statements(round))
                    .await
                    .expect("a change");
            }
            connection.disconnect().await.expect("disconnect");
        }
    };
    let reading = async {
        let (mut current, mut lost) = (BTreeMap::<&str, usize>::new(), 0);
        let mut stopped = 0;
        for _ in 0..30 {
            let polled = run_poll_cycle(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                targets,
                PollOptions {
                    chunk_rows: 1,
                    reconcile: true,
                    source_defaults_agree: true,
                    ..PollOptions::default()
                },
            )
            .await
            .expect("poll");
            for name in names {
                *current.entry(name).or_default() += usize::from(outcome(&polled, name).verified);
            }
            // Where its walk was cut short, rows are left to read.
            let moving = outcome(&polled, "moving");
            assert!(!(moving.stopped_early && moving.verified), "{moving:?}");
            stopped += usize::from(moving.stopped_early);
            let kept = shown(&polled.targets, "loose");
            let kept = kept
                .iter()
                .filter(|row| {
                    let id = row.split('|').next().and_then(|id| id.parse::<u32>().ok());
                    id.is_some_and(|id| id > 5_000)
                })
                .count();
            lost += usize::from(kept != 1_000);
            targets = polled.targets;
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (current, lost, stopped, targets)
    };
    let (((current, lost, stopped, targets), ()), ((), ())) = tokio::join!(
        async {
            tokio::join!(
                reading,
                writer(|round| format!(
                    "UPDATE keyed SET n = {round} WHERE id = {}",
                    round % 40 + 1
                )),
            )
        },
        async {
            tokio::join!(
                writer(|_| "UPDATE moving SET updated_at = NOW(6)".to_owned()),
                // The first 5,000 go one by one, and those after them move up.
                writer(|round| {
                    let id = round.min(5_001);
                    format!("DELETE FROM loose WHERE id = {id} AND id <= 5000 AND SLEEP(0.002) = 0")
                }),
            )
        }
    );
    assert_eq!(lost, 0, "cycles in which a row nobody deleted was missing");
    assert_eq!(current["keyed"], 0, "{current:?}");
    assert_eq!(current["loose"], 30, "{current:?}");
    assert!(stopped > 0, "no walk was cut short");
    // The source is quiet now: everything is brought and known to be.
    let polled = run_poll_cycle(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        PollOptions {
            reconcile: true,
            source_defaults_agree: true,
            ..PollOptions::default()
        },
    )
    .await
    .expect("poll");
    for name in names {
        assert!(outcome(&polled, name).verified, "{name}");
    }
    pool.disconnect().await.expect("disconnect");
}

/// Rows of a table can move to its end faster than its cursor walk reads
/// them. A comparison that ends there is no comparison yet: it is not recorded
/// as one, the cycles after it go on from where it stopped rather than from
/// the start, and the one that reaches the end completes it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_comparison_cut_short_goes_on_and_is_recorded_at_its_end() {
    const STILL: usize = 300;
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&format!(
            "SET SESSION cte_max_recursion_depth = 10000;\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE moving (id INT PRIMARY KEY, updated_at DATETIME(6) NOT NULL);\
             INSERT INTO moving WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < {STILL})\
               SELECT n, '2026-01-01' + INTERVAL n SECOND FROM d;\
             INSERT INTO moving VALUES (1001,NOW(6)),(1002,NOW(6)),(1003,NOW(6));\
             CREATE TABLE steady (id INT PRIMARY KEY, updated_at DATETIME(6) NOT NULL);\
             INSERT INTO steady SELECT * FROM moving WHERE id < 10;"
        ))
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let mut targets = empty_targets(&report, &metadata, workspace.path(), &["moving", "steady"]);
    let recorded = || {
        let state = metadata.poll_state(DATABASE_ID, "moving").expect("state");
        state.and_then(|state| state.last_reconcile_at)
    };
    let cycle = |targets, reconcile, chunk_rows| {
        let options = PollOptions {
            chunk_rows,
            reconcile,
            source_defaults_agree: true,
            ..PollOptions::default()
        };
        run_poll_cycle(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            options,
        )
    };
    let root = format!(
        "mysql://root:pintail-root@{}:{}/app",
        dsn_host(&mysql.host),
        mysql.port
    );
    let done = std::sync::atomic::AtomicBool::new(false);
    let writer = async {
        let mut connection = mysql_async::Conn::from_url(root).await.expect("root");
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            connection
                .query_drop("UPDATE moving SET updated_at = NOW(6) WHERE id > 1000")
                .await
                .expect("a change");
        }
        connection.disconnect().await.expect("disconnect");
    };
    let reading = async {
        for _ in 0..30 {
            // A walk that got to the end before this one has left its time.
            let before = recorded();
            let polled = cycle(targets, true, 1).await.expect("poll");
            let moving = outcome(&polled, "moving").clone();
            targets = polled.targets;
            if moving.stopped_early {
                assert!(!moving.verified, "{moving:?}");
                assert!(!moving.reconciled, "{moving:?}");
                assert_eq!(recorded(), before, "recorded as compared when it was not");
                return (targets, before);
            }
            // It got to the end this time: begin with nothing recorded again.
            let directory = tempfile::tempdir_in(workspace.path()).expect("directory");
            metadata
                .begin_table_resnapshot(DATABASE_ID, "moving")
                .expect("forget the state");
            targets = empty_targets(&report, &metadata, &directory.keep(), &["moving", "steady"]);
        }
        panic!("no walk was cut short");
    };
    let reading = async {
        let read = reading.await;
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        read
    };
    let ((targets, before), ()) = tokio::join!(reading, writer);

    // The source is quiet. Nobody asks for a comparison: the one begun goes on
    // where it stopped. The table beside it was compared cycles ago and is
    // looked at once more, so that the database is known to be current.
    let polled = cycle(targets, false, 1).await.expect("poll");
    let moving = outcome(&polled, "moving");
    assert!(outcome(&polled, "steady").verified);
    assert!(moving.reconciled && moving.verified, "{moving:?}");
    assert_ne!(recorded(), before);
    assert_eq!(row_count(&polled.targets, "moving"), STILL + 3);
    pool.disconnect().await.expect("disconnect");
}

/// The prepared statements the source has run so far.
fn statements(mysql: &MysqlContainer) -> u64 {
    mysql
        .query_batch("SHOW GLOBAL STATUS LIKE 'Com_stmt_execute';")
        .expect("status")
        .split_whitespace()
        .last()
        .expect("a value")
        .parse()
        .expect("a number")
}

/// The source sorts a key another way in the middle of a comparison, because
/// its labels changed places or because a text became one of labels. None of
/// the walks takes what it read then for the whole table.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_key_declared_anew_under_a_comparison_costs_no_row() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let rows =
        "WITH RECURSIVE d(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM d WHERE n < 1999) SELECT";
    let kinds = [
        ("labels", "ENUM('a','b')", "ENUM('b','a')"),
        ("members", "SET('a','b')", "SET('b','a')"),
        ("words", "VARCHAR(8)", "ENUM('b','a')"),
        ("bytes", "VARBINARY(8)", "ENUM('b','a')"),
    ];
    mysql
        .query_batch(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';",
        )
        .expect("user");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let workspace = tempfile::tempdir().expect("workspace");
    let root = format!(
        "mysql://root:pintail-root@{}:{}/app",
        dsn_host(&mysql.host),
        mysql.port
    );
    let mut connection = mysql_async::Conn::from_url(root).await.expect("root");
    let mut wrong = Vec::new();
    let mut refused = 0;
    for way in ["lookup", "checksums", "cursor"] {
        for (kind, declared, anew) in kinds {
            for between in [false, true] {
                let at = format!("{way} {kind} between={between}");
                let name = format!("{way}_{kind}_{between}");
                let cursor = if way == "cursor" {
                    ", updated_at DATETIME NOT NULL"
                } else {
                    ""
                };
                let value = if way == "cursor" {
                    ", '2026-01-01'"
                } else {
                    ""
                };
                mysql
                    .query_batch(&format!(
                        "SET SESSION cte_max_recursion_depth = 10000;\
                         CREATE TABLE {name} (k {declared} NOT NULL, l INT NOT NULL{cursor}, PRIMARY KEY (k, l));\
                         INSERT INTO {name} {rows} ELT(1 + n DIV 1000, 'a', 'b'), n{value} FROM d;"
                    ))
                    .expect("table");
                let report = probe(&pool, "app").await.expect("probe");
                let directory = workspace.path().join(&name);
                let metadata_path = workspace.path().join(format!("{name}.db"));
                let metadata = MetaStore::open(&metadata_path).expect("metadata");
                metadata
                    .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
                    .expect("register the source");
                let targets = empty_targets(&report, &metadata, &directory, &[&name]);
                let alter = format!("ALTER TABLE {name} MODIFY k {anew} NOT NULL;");
                let done = std::sync::atomic::AtomicBool::new(false);
                let before = statements(&mysql);
                let chunk_rows = if between { 1 } else { 100 };
                if !between {
                    mysql.query_batch(&alter).expect("alter");
                }
                let comparing = async {
                    let compared = if way == "lookup" {
                        let scope = CdcReconcileScope::Full;
                        run_cdc_reconciliation(
                            &pool,
                            &metadata_path,
                            DATABASE_ID,
                            &report,
                            targets,
                            scope,
                            chunk_rows,
                        )
                        .await
                        .map(|result| (result.targets, result.tables[0].error.clone()))
                    } else {
                        let options = PollOptions {
                            chunk_rows,
                            reconcile: true,
                            source_defaults_agree: true,
                            ..PollOptions::default()
                        };
                        run_poll_cycle(
                            &pool,
                            &metadata_path,
                            DATABASE_ID,
                            &report,
                            targets,
                            options,
                        )
                        .await
                        .map(|result| (result.targets, None))
                    };
                    done.store(true, std::sync::atomic::Ordering::Relaxed);
                    compared
                };
                let altering = async {
                    // In the middle of the first label's rows.
                    while between && !done.load(std::sync::atomic::Ordering::Relaxed) {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        let read: (String, u64) = connection
                            .query_first("SHOW GLOBAL STATUS LIKE 'Com_stmt_execute'")
                            .await
                            .expect("status")
                            .expect("a row");
                        if read.1 > before + 100 {
                            connection.query_drop(&alter).await.expect("alter");
                            break;
                        }
                    }
                };
                let (compared, ()) = tokio::join!(comparing, altering);
                match compared {
                    Ok((_, Some(error))) if error.contains("changed the key") => refused += 1,
                    Err(error) if error.to_string().contains("changed the key") => refused += 1,
                    Ok((targets, None)) => {
                        let held = row_count(&targets, &name);
                        if held != 2_000 {
                            wrong.push(format!("{at}: {held} of 2000 rows"));
                        }
                    }
                    Ok((_, Some(error))) => wrong.push(format!("{at}: {error}")),
                    Err(error) => wrong.push(format!("{at}: {error}")),
                }
                mysql
                    .query_batch(&format!("DROP TABLE {name};"))
                    .expect("drop");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(refused > 0, "no key changed under a walk");
    connection.disconnect().await.expect("disconnect");
    pool.disconnect().await.expect("disconnect");
}

/// Rows that differ only in what a key reads alike are one row here, and the
/// last in the source's order stands for them, whichever comparison looks: a
/// source that did not change has nothing repaired.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn of_rows_that_share_a_key_a_comparison_keeps_the_one_the_copy_kept() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "SET sql_mode = '';\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE holed (k SET('y','','x'), l INT, body VARCHAR(20), PRIMARY KEY (k, l));\
             INSERT INTO holed VALUES (0,1,'none'),(2,1,'empty'),(4,1,'x'),(6,1,'empty and x'),(1,1,'y'),(4,2,'x alone');\
             CREATE TABLE blank (k ENUM('z','','a'), l INT, body VARCHAR(20), PRIMARY KEY (k, l));\
             INSERT INTO blank VALUES (0,1,'invalid'),(2,1,'empty'),(0,2,'invalid alone'),(3,1,'a');\
             CREATE TABLE flagged (k TINYINT(1), name VARCHAR(20), body VARCHAR(20), PRIMARY KEY (k, name));\
             INSERT INTO flagged VALUES (1,'a','one'),(2,'a','two'),(-1,'b','minus'),(1,'b','one'),(0,'a','zero');\
             CREATE TABLE crowded (k TINYINT(1), name VARCHAR(20), body VARCHAR(20), PRIMARY KEY (k, name));\
             INSERT INTO crowded VALUES (1,'a','one'),(1,'b','one'),(1,'c','one'),(2,'a','two'),(2,'b','two'),(3,'a','three'),(3,'d','three'),(0,'d','zero');",
        )
        .expect("schema");
    let wanted = [
        ("blank", vec!["a|1|a", "|1|empty", "|2|invalid alone"]),
        // More rows can share a key here than a page has.
        (
            "crowded",
            vec!["0|d|zero", "1|a|three", "1|b|two", "1|c|one", "1|d|three"],
        ),
        ("flagged", vec!["0|a|zero", "1|a|two", "1|b|one"]),
        (
            "holed",
            vec!["x|1|empty and x", "x|2|x alone", "y|1|y", "|1|empty"],
        ),
    ];
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let mut targets = empty_targets(
        &report,
        &metadata,
        workspace.path(),
        &["blank", "crowded", "flagged", "holed"],
    );
    let mut wrong = Vec::new();
    for round in ["first", "second"] {
        let compared = run_cdc_reconciliation(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcReconcileScope::Full,
            2,
        )
        .await
        .expect("comparison");
        for table in &compared.tables {
            if round == "second"
                && table.table != "crowded"
                && table.ingested + table.tombstones > 0
            {
                wrong.push(format!("{}: {} rows repaired", table.table, table.ingested));
            }
        }
        targets = compared.targets;
        for (name, rows) in &wanted {
            let held = shown(&targets, name);
            if held != *rows {
                wrong.push(format!("{round} {name}: {held:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    pool.disconnect().await.expect("disconnect");
}

/// A comparison that was cut short goes on in another cycle, and what changed
/// meanwhile behind the place it had come to it does not see. It is no proof
/// of the table then. One that was cut short among the rows whose cursor is
/// NULL has no such place, and is not forgotten.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_comparison_in_pieces_proves_nothing_and_is_not_forgotten() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let rows =
        "WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < 300) SELECT";
    mysql
        .query_batch(&format!(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE moving (id INT PRIMARY KEY, n INT, updated_at DATETIME(6) NOT NULL);\
             INSERT INTO moving {rows} n, 0, '2026-01-01' + INTERVAL n SECOND FROM d;\
             INSERT INTO moving VALUES (1001,0,NOW(6)),(1002,0,NOW(6)),(1003,0,NOW(6));\
             CREATE TABLE undated (id INT AUTO_INCREMENT PRIMARY KEY, n INT, at DATETIME(6));\
             INSERT INTO undated (n) {rows} 0 FROM d;"
        ))
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let root = format!(
        "mysql://root:pintail-root@{}:{}/app",
        dsn_host(&mysql.host),
        mysql.port
    );
    let mut wrong = Vec::new();
    for (name, change) in [
        (
            "moving",
            "UPDATE moving SET updated_at = NOW(6) WHERE id > 1000",
        ),
        (
            // As many as the walk needs to be cut short, and no more: the keys
            // are read to their end.
            "undated",
            "INSERT INTO undated (n) SELECT 0 FROM undated \
             WHERE id <= 4 AND (SELECT MAX(id) FROM undated) < 3000",
        ),
    ] {
        let metadata_path = workspace.path().join(format!("{name}.db"));
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
            .expect("register the source");
        let cycle = |targets, reconcile, chunk_rows| {
            let options = PollOptions {
                chunk_rows,
                reconcile,
                source_defaults_agree: true,
                cursor_overrides: [("undated".to_owned(), "at".to_owned())].into(),
                ..PollOptions::default()
            };
            run_poll_cycle(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                targets,
                options,
            )
        };
        let done = std::sync::atomic::AtomicBool::new(false);
        let writer = async {
            let mut connection = mysql_async::Conn::from_url(&root).await.expect("root");
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                connection.query_drop(change).await.expect("a change");
            }
            connection.disconnect().await.expect("disconnect");
        };
        let reading = async {
            let mut cut = None;
            for _ in 0..30 {
                let directory = tempfile::tempdir_in(workspace.path()).expect("directory");
                let targets = empty_targets(&report, &metadata, &directory.keep(), &[name]);
                let polled = cycle(targets, true, 1).await.expect("poll");
                if outcome(&polled, name).stopped_early {
                    cut = Some(polled.targets);
                    break;
                }
                metadata
                    .begin_table_resnapshot(DATABASE_ID, name)
                    .expect("forget the state");
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            cut
        };
        let (cut, ()) = tokio::join!(reading, writer);
        let targets = cut.expect("no walk was cut short");
        // Read already, and its cursor stays where it is.
        mysql
            .query_batch(&format!("UPDATE {name} SET n = 7 WHERE id = 5;"))
            .expect("a change behind the walk");
        let polled = cycle(targets, false, 10_000).await.expect("poll");
        let ended = outcome(&polled, name);
        if !ended.reconciled {
            wrong.push(format!("{name}: was forgotten, {ended:?}"));
        }
        let right = table(&polled.targets, name)
            .store()
            .snapshot()
            .scan()
            .expect("scan")
            .iter()
            .any(|row| row.values()[1] == Value::Int64(7));
        if ended.verified && !right {
            wrong.push(format!("{name}: verified with a row that is not right"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    pool.disconnect().await.expect("disconnect");
}

/// A key that the source declares anew after it was looked at and before the
/// comparison that goes by that look has read a row costs no row.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_key_declared_anew_before_the_first_page_costs_no_row() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let rows =
        "WITH RECURSIVE d(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM d WHERE n < 1999) SELECT";
    mysql
        .query_batch(&format!(
            "SET SESSION cte_max_recursion_depth = 10000;\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE parts (k VARBINARY(8) NOT NULL, n INT NOT NULL, sold TINYINT(1) NOT NULL,\
               PRIMARY KEY (k, n, sold));\
             INSERT INTO parts {rows} ELT(1 + n DIV 1000, 'a', 'b'), n, 0 FROM d;"
        ))
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let compare = |targets| {
        run_cdc_reconciliation(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            CdcReconcileScope::Full,
            100,
        )
    };
    let targets = empty_targets(&report, &metadata, workspace.path(), &["parts"]);
    let copied = compare(targets).await.expect("a first comparison");
    assert_eq!(row_count(&copied.targets, "parts"), 2_000);

    let root = format!(
        "mysql://root:pintail-root@{}:{}/app",
        dsn_host(&mysql.host),
        mysql.port
    );
    let connect = || async { mysql_async::Conn::from_url(&root).await.expect("root") };
    let (mut reader, mut alterer, mut watcher) =
        (connect().await, connect().await, connect().await);
    // The change waits for this reader, and whoever reads the table next waits
    // for the change. The declaration can be looked at meanwhile.
    reader
        .query_drop("START TRANSACTION; SELECT * FROM parts LIMIT 1")
        .await
        .expect("a reader");
    let waiting = async |watcher: &mut mysql_async::Conn, threads: u64| {
        for _ in 0..2_000 {
            let found: Option<u64> = watcher
                .query_first(
                    "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
                     WHERE STATE = 'Waiting for table metadata lock'",
                )
                .await
                .expect("threads");
            if found == Some(threads) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("{threads} threads never waited");
    };
    let altering = async {
        alterer
            .query_drop("ALTER TABLE parts MODIFY k ENUM('b','a') NOT NULL")
            .await
            .expect("alter");
    };
    let comparing = async {
        waiting(&mut watcher, 1).await;
        let mut watching = connect().await;
        let (compared, ()) = tokio::join!(compare(copied.targets), async {
            waiting(&mut watching, 2).await;
            reader.query_drop("COMMIT").await.expect("commit");
        });
        compared.map(|compared| row_count(&compared.targets, "parts"))
    };
    let ((), compared) = tokio::join!(altering, comparing);
    let error = compared.expect_err("a comparison by the earlier declaration");
    assert!(error.to_string().contains("changed the key"), "{error}");
    let targets = empty_targets(&report, &metadata, workspace.path(), &["parts"]);
    assert_eq!(row_count(&targets, "parts"), 2_000);
    let compared = compare(targets).await.expect("the next one");
    assert_eq!(row_count(&compared.targets, "parts"), 2_000);
    pool.disconnect().await.expect("disconnect");
}

/// Where a comparison took more than one cycle the tables beside it are
/// compared once more at its end, and the database is known to be current
/// then: also after one that stopped among the rows without a cursor, beside a
/// table that moves on, and when the first try at it failed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn the_comparison_once_more_is_owed_until_it_is_done() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT ON *.* TO 'pintail'@'%';\
             CREATE TABLE undated (id INT PRIMARY KEY, n INT, at DATETIME(6));\
             INSERT INTO undated VALUES (1,0,NULL),(2,0,NULL),(3,0,'2026-01-01');\
             CREATE TABLE steady (id INT PRIMARY KEY, n INT, updated_at DATETIME(6) NOT NULL);\
             INSERT INTO steady VALUES (1,0,'2026-01-01'),(2,0,'2026-01-02'),(3,0,'2026-01-03');\
             CREATE TABLE busy LIKE steady; INSERT INTO busy SELECT * FROM steady;",
        )
        .expect("schema");
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let report = probe(&pool, "app").await.expect("probe");
    let workspace = tempfile::tempdir().expect("workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let mut metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-01T00:00:00Z")
        .expect("register the source");
    let names = ["busy", "steady", "undated"];
    let cycle = |targets, reconcile| {
        let options = PollOptions {
            chunk_rows: 1,
            reconcile,
            source_defaults_agree: true,
            cursor_overrides: [("undated".to_owned(), "at".to_owned())].into(),
            ..PollOptions::default()
        };
        run_poll_cycle(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            options,
        )
    };
    // As the first cycle leaves it that cuts the table's comparison short.
    let cut_short = |metadata: &mut MetaStore, name: &str, from_the_start: bool| {
        let state = metadata.poll_state(DATABASE_ID, name).expect("state");
        let state = state.expect("a polled table");
        let token = state.source_token_json.expect("a token");
        let mut token = serde_json::from_str::<serde_json::Value>(&token).expect("JSON");
        token["comparing"] = true.into();
        token["once_more"] = true.into();
        if from_the_start {
            token["maximum"] = serde_json::json!({"type": "null"});
        }
        let cursor = state.cursor_json.filter(|_| !from_the_start);
        let update = pintail_meta::PollStateUpdate {
            cursor_column: state.cursor_column.as_deref(),
            cursor_json: cursor.as_deref(),
            source_token_json: Some(&token.to_string()),
            source_count: state.source_count,
            version: state.version,
            reconciled: false,
        };
        metadata
            .commit_poll_state(DATABASE_ID, name, &update, "2026-07-01T00:00:00Z")
            .expect("commit");
    };
    let owed = |metadata: &MetaStore| {
        names.iter().any(|name| {
            let state = metadata.poll_state(DATABASE_ID, name).expect("state");
            let token = state.and_then(|state| state.source_token_json);
            token.is_some_and(|token| token.contains("once_more"))
        })
    };
    let targets = empty_targets(&report, &metadata, workspace.path(), &names);
    let mut targets = cycle(targets, true).await.expect("poll").targets;
    let mut wrong = Vec::new();

    cut_short(&mut metadata, "undated", true);
    let polled = cycle(targets, false).await.expect("poll");
    if !(polled.tables.iter().all(|table| table.verified)) {
        wrong.push(format!("without a cursor: {:?}", polled.tables));
    }
    if owed(&metadata) {
        wrong.push("done and still owed".to_owned());
    }
    // And is not repeated.
    let polled = cycle(polled.targets, false).await.expect("poll");
    assert!(!polled.tables.iter().any(|table| table.compared_in_full));
    targets = polled.targets;

    let root = format!(
        "mysql://root:pintail-root@{}:{}/app",
        dsn_host(&mysql.host),
        mysql.port
    );
    let done = std::sync::atomic::AtomicBool::new(false);
    let writer = async {
        let mut connection = mysql_async::Conn::from_url(&root).await.expect("root");
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            connection
                .query_drop("UPDATE busy SET updated_at = NOW(6)")
                .await
                .expect("a change");
        }
        connection.disconnect().await.expect("disconnect");
    };
    let reading = async {
        let mut behind = 0;
        for _ in 0..20 {
            cut_short(&mut metadata, "steady", false);
            let polled = cycle(targets, false).await.expect("poll");
            behind += usize::from(!outcome(&polled, "undated").verified);
            targets = polled.targets;
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (targets, behind)
    };
    let ((targets, behind), ()) = tokio::join!(reading, writer);
    if behind > 0 {
        wrong.push(format!("beside a table that moves on: {behind} of 20"));
    }

    // A row far behind the cursor, which only a comparison reads, is not what
    // the column was probed as.
    mysql
        .query_batch(
            "ALTER TABLE steady MODIFY n VARCHAR(8); UPDATE steady SET n = 'many' WHERE id = 1;",
        )
        .expect("break it");
    let polled = cycle(targets, false).await.expect("no row it reads broke");
    cut_short(&mut metadata, "undated", false);
    let targets = polled.targets;
    let failed = cycle(targets, false).await;
    assert!(failed.is_err(), "the comparison was to fail");
    drop(failed);
    mysql
        .query_batch("UPDATE steady SET n = '0' WHERE id = 1; ALTER TABLE steady MODIFY n INT;")
        .expect("mend it");
    let targets = empty_targets(&report, &metadata, workspace.path(), &names);
    let polled = cycle(targets, false).await.expect("poll");
    if !(polled.tables.iter().all(|table| table.verified)) {
        wrong.push(format!("after one that failed: {:?}", polled.tables));
    }
    if owed(&metadata) {
        wrong.push("done and still owed".to_owned());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    pool.disconnect().await.expect("disconnect");
}

fn options(reconcile: bool) -> PollOptions {
    PollOptions {
        chunk_rows: 2,
        reconcile,
        soft_delete_columns: [("cursor_rows".to_owned(), "deleted_at".to_owned())]
            .into_iter()
            .collect(),
        ..PollOptions::default()
    }
}

fn snapshot_target(source: &pintail_probe::SourceTable, directory: &Path) -> SnapshotTarget {
    let store = TableStore::open(
        directory,
        source.table_schema().expect("source schema"),
        StoreOptions::default(),
    )
    .expect("open polling store");
    SnapshotTarget::new(source.clone(), store).expect("snapshot target")
}

fn outcome<'a>(
    result: &'a pintail_poll::PollResult,
    table: &str,
) -> &'a pintail_poll::TablePollOutcome {
    result
        .tables
        .iter()
        .find(|outcome| outcome.table == table)
        .unwrap_or_else(|| panic!("missing {table} outcome"))
}

fn table<'a>(targets: &'a [PollTarget], name: &str) -> &'a PollTarget {
    targets
        .iter()
        .find(|target| target.source().name == name)
        .unwrap_or_else(|| panic!("missing {name} target"))
}

fn row_count(targets: &[PollTarget], name: &str) -> usize {
    table(targets, name)
        .store()
        .snapshot()
        .scan()
        .expect("scan poll table")
        .len()
}

fn assert_ids(targets: &[PollTarget], name: &str, expected: &[u64]) {
    let mut ids = table(targets, name)
        .store()
        .snapshot()
        .scan()
        .expect("scan IDs")
        .into_iter()
        .map(|row| match row.values().first() {
            Some(Value::UInt64(id)) => *id,
            value => panic!("unexpected {name} ID {value:?}"),
        })
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, expected);
}

fn assert_composite_keys(targets: &[PollTarget], name: &str, expected: &[(u64, u64)]) {
    let mut keys = table(targets, name)
        .store()
        .snapshot()
        .scan()
        .expect("scan composite keys")
        .into_iter()
        .map(|row| match row.values() {
            [Value::UInt64(left), Value::UInt64(right), ..] => (*left, *right),
            values => panic!("unexpected {name} composite values {values:?}"),
        })
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(keys, expected);
}

fn table_storage_bytes(root: &Path) -> u64 {
    [
        "append_rows",
        "cascade_child",
        "cascade_parent",
        "composite_rows",
        "cursor_rows",
        "keyed_rows",
    ]
    .iter()
    .map(|name| directory_bytes(&root.join(name)))
    .sum()
}

fn directory_bytes(path: &Path) -> u64 {
    fs::read_dir(path)
        .expect("read table directory")
        .map(|entry| {
            let entry = entry.expect("table directory entry");
            let metadata = entry.metadata().expect("table entry metadata");
            if metadata.is_dir() {
                directory_bytes(&entry.path())
            } else {
                metadata.len()
            }
        })
        .sum()
}

fn docker_host() -> Result<String, String> {
    let context = checked_output(
        Command::new("docker").args(["context", "show"]),
        "read Docker context",
    )?;
    let context = String::from_utf8(context.stdout)
        .map_err(|error| error.to_string())?
        .trim()
        .to_owned();
    let endpoint = checked_output(
        Command::new("docker").args([
            "context",
            "inspect",
            &context,
            "--format",
            "{{.Endpoints.docker.Host}}",
        ]),
        "read Docker endpoint",
    )?;
    let endpoint = String::from_utf8(endpoint.stdout)
        .map_err(|error| error.to_string())?
        .trim()
        .to_owned();
    if let Some(target) = endpoint.strip_prefix("ssh://") {
        let target = target.split('@').next_back().unwrap_or(target);
        // A bracketed IPv6 literal is the host itself; splitting it at the
        // first colon would hand SSH a fragment.
        if let Some(literal) = target.strip_prefix('[')
            && let Some((address, _)) = literal.split_once(']')
        {
            return Ok(address.to_owned());
        }
        let target = target.split(':').next().unwrap_or(target);
        let config = checked_output(
            Command::new("ssh").args(["-G", target]),
            "resolve Docker SSH host",
        )?;
        return String::from_utf8(config.stdout)
            .map_err(|error| error.to_string())?
            .lines()
            .find_map(|line| line.strip_prefix("hostname ").map(str::to_owned))
            .ok_or_else(|| "SSH configuration did not expose a hostname".to_owned());
    }
    if let Some(endpoint) = endpoint
        .strip_prefix("tcp://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .or_else(|| endpoint.strip_prefix("https://"))
    {
        return Ok(endpoint
            .trim_start_matches('[')
            .split([']', ':'])
            .next()
            .unwrap_or(endpoint)
            .to_owned());
    }
    Ok("127.0.0.1".to_owned())
}

fn checked_output(command: &mut Command, operation: &str) -> Result<Output, String> {
    let output = command
        .output()
        .map_err(|error| format!("{operation}: {error}"))?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(format_output_error(operation, &output))
    }
}

fn format_output_error(operation: &str, output: &Output) -> String {
    format!(
        "{operation} failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

const SOURCE_SCHEMA: &str = "\
CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
GRANT SELECT, RELOAD, REPLICATION CLIENT ON *.* TO 'pintail'@'%';\
CREATE TABLE cursor_rows (\
  id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,\
  email VARCHAR(128) NOT NULL UNIQUE,\
  value VARCHAR(128) NOT NULL,\
  updated_at DATETIME(6) NOT NULL,\
  deleted_at DATETIME(6) NULL\
);\
INSERT INTO cursor_rows(email,value,updated_at) VALUES\
  ('one@example.com','alpha',NOW(6)),\
  ('two@example.com','beta',NOW(6));\
CREATE TABLE keyed_rows (id BIGINT UNSIGNED NOT NULL PRIMARY KEY, value VARCHAR(128) NOT NULL);\
INSERT INTO keyed_rows VALUES (1,'one'),(2,'two');\
CREATE TABLE append_rows (value VARCHAR(128) NOT NULL);\
INSERT INTO append_rows VALUES ('first');\
CREATE TABLE composite_rows (\
  tenant_id BIGINT UNSIGNED NOT NULL,\
  item_id BIGINT UNSIGNED NOT NULL,\
  value VARCHAR(128) NOT NULL,\
  PRIMARY KEY (tenant_id,item_id)\
);\
INSERT INTO composite_rows VALUES (1,1,'one-one'),(1,2,'one-two'),(2,1,'two-one');\
CREATE TABLE cascade_parent (id BIGINT UNSIGNED NOT NULL PRIMARY KEY);\
CREATE TABLE cascade_child (\
  id BIGINT UNSIGNED NOT NULL PRIMARY KEY,\
  parent_id BIGINT UNSIGNED NOT NULL,\
  CONSTRAINT child_parent FOREIGN KEY (parent_id) REFERENCES cascade_parent(id) ON DELETE CASCADE\
);\
INSERT INTO cascade_parent VALUES (1),(2);\
INSERT INTO cascade_child VALUES (10,1),(11,2);\
";

/// A host as a DSN authority: an IPv6 literal bracketed, anything else as is.
fn dsn_host(host: &str) -> String {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        format!("[{bare}]")
    } else {
        bare.to_owned()
    }
}
