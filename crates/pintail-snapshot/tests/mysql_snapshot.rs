use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mysql_async::{Opts, Pool, prelude::Queryable};
use pintail_meta::MetaStore;
use pintail_probe::{SourceFlavor, probe};
use pintail_snapshot::{
    SnapshotOptions, SnapshotPosition, SnapshotTarget, run_snapshot, run_snapshot_with_progress,
};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{DataType, KeyMode, Value};

const DATABASE_ID: &str = "m3-source";
const FACT_ROWS: u64 = 100_000;
const RESUME_ROWS: u64 = 100_000;

struct MysqlContainer {
    name: String,
    host: String,
    port: u16,
    client: String,
}

impl MysqlContainer {
    fn start() -> Result<Self, String> {
        Self::start_variant(
            "mysql84-gtid",
            "mysql:8.4",
            "mysql",
            &[
                "--server-id=84",
                "--log-bin=mysql-bin",
                "--binlog-format=ROW",
                "--binlog-row-image=FULL",
                "--binlog-row-metadata=FULL",
                "--gtid-mode=ON",
                "--enforce-gtid-consistency=ON",
                "--default-time-zone=+00:00",
                "--sql-mode=NO_ENGINE_SUBSTITUTION",
            ],
        )
    }

    fn start_variant(
        label: &str,
        image: &str,
        client: &str,
        server_arguments: &[&str],
    ) -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let name = format!("pintail-m3-{label}-{}-{nonce}", std::process::id());
        let mut command = Command::new("docker");
        command.args([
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
            image,
        ]);
        command.args(server_arguments);
        checked_output(&mut command, &format!("start {label} snapshot source"))?;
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
        let container = Self {
            name,
            host,
            port,
            client: client.to_owned(),
        };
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
        Err(format!("{label} did not become ready within 120 seconds"))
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
                &self.client,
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
async fn m3_snapshot_basic_resume_type_fidelity_and_pk_matrix() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    assert!(report.capabilities.log_bin);
    assert!(report.capabilities.row_binlog);
    assert!(report.capabilities.full_row_image);
    assert!(report.capabilities.full_row_metadata);
    assert!(report.capabilities.replication_grants);
    assert!(report.capabilities.global_read_lock);
    assert_key_modes(&report);
    assert_type_mapping(&report);

    let workspace = tempfile::tempdir().expect("snapshot workspace");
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

    let resume_directory = workspace.path().join("resume_rows");
    let resume_source = report
        .tables
        .iter()
        .find(|table| table.name == "resume_rows")
        .expect("resume table")
        .clone();
    kill_snapshot_worker(&mysql.dsn(), &metadata_path, &resume_directory, DATABASE_ID);
    let resumed_target = target(&resume_source, &resume_directory);
    let resumed = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![resumed_target],
        SnapshotOptions {
            workers: 1,
            chunk_rows: 1_000,
            ..SnapshotOptions::default()
        },
    )
    .await
    .expect("resume snapshot");
    assert!(resumed.globally_consistent);
    assert_eq!(resumed.tables[0].chunks, 100);
    assert_eq!(resumed.tables[0].rows, RESUME_ROWS);
    assert_eq!(
        resumed.targets[0]
            .store()
            .snapshot()
            .scan()
            .expect("resumed rows")
            .len() as u64,
        RESUME_ROWS
    );
    drop(resumed);

    let targets = report
        .tables
        .iter()
        .filter(|table| table.name != "resume_rows" && table.name != "digits")
        .map(|source| {
            let directory = workspace.path().join(format!("table-{}", source.name));
            target(source, &directory)
        })
        .collect();
    let result = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        targets,
        SnapshotOptions {
            workers: 4,
            chunk_rows: 25_000,
            ..SnapshotOptions::default()
        },
    )
    .await
    .expect("complete M3 snapshot");
    assert!(result.globally_consistent);
    assert!(result.consistency_warning.is_none());
    for target in &result.targets {
        if target.source().name.starts_with("fact_") {
            assert_fact_checksum(&pool, target).await;
        }
    }
    assert_type_values(&result.targets);
    assert_pk_counts(&result.targets);
    pool.disconnect().await.expect("disconnect source pool");
}

/// Global `Com_select` on the source: how many SELECTs every session has
/// issued since the server started.
/// Rows the server has read from its own tables, the catalogue's left out.
async fn source_rows_read(pool: &Pool) -> u64 {
    let mut connection = pool.get_conn().await.expect("status connection");
    connection
        .query_first::<(String, String), _>("SHOW GLOBAL STATUS LIKE 'Innodb_rows_read'")
        .await
        .expect("read Innodb_rows_read")
        .expect("Innodb_rows_read row")
        .1
        .parse()
        .expect("Innodb_rows_read value")
}

async fn source_selects(pool: &Pool) -> u64 {
    let mut connection = pool.get_conn().await.expect("status connection");
    let row: Option<(String, String)> = connection
        .query_first("SHOW GLOBAL STATUS LIKE 'Com_select'")
        .await
        .expect("Com_select");
    row.expect("Com_select row")
        .1
        .parse()
        .expect("Com_select value")
}

/// A resumed table advances past its journaled chunks by their upper keys:
/// the source answers one empty tail page per table, not every chunk again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_resumed_snapshot_does_not_reread_the_chunks_it_already_holds() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-09-05T00:00:00Z",
        )
        .expect("register database");
    let source = report
        .tables
        .iter()
        .find(|table| table.name == "resume_rows")
        .expect("resume table")
        .clone();
    let directory = workspace.path().join("resume_rows");
    let options = SnapshotOptions {
        workers: 1,
        chunk_rows: 1_000,
        ..SnapshotOptions::default()
    };
    let first = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![target(&source, &directory)],
        options.clone(),
    )
    .await
    .expect("first copy");
    assert_eq!(first.tables[0].chunks, 100);
    drop(first);

    let before = source_selects(&pool).await;
    let rows_before = source_rows_read(&pool).await;
    let resumed = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![target(&source, &directory)],
        options,
    )
    .await
    .expect("resume over a complete journal");
    let rows_read = source_rows_read(&pool).await - rows_before;
    let selects = source_selects(&pool).await - before;
    assert_eq!(resumed.tables[0].chunks, 100);
    assert_eq!(resumed.tables[0].rows, RESUME_ROWS);
    // Not one chunk's worth of its hundred thousand rows.
    assert!(
        rows_read < 1_000,
        "a resume over a complete journal read {rows_read} rows at the source"
    );
    // The tail page that proves the table ended, the status reads around
    // it, the six that make sure it is still the same table, and the one that
    // says in whose log the position is; a hundred and more means the chunks
    // were read again.
    assert!(
        selects <= 4 + 6 + 1,
        "a resume over a complete journal issued {selects} SELECTs against the source"
    );
    pool.disconnect().await.expect("disconnect source pool");
}

/// A keyless table pages by offset: its journal carries no cursor, so a
/// resume skips its completed pages by number and asks the source only for
/// the page after the last one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_resumed_keyless_table_skips_its_completed_pages() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-09-05T00:00:00Z",
        )
        .expect("register database");
    let source = report
        .tables
        .iter()
        .find(|table| table.name == "append_table")
        .expect("keyless table")
        .clone();
    assert_eq!(source.key.mode, KeyMode::AppendRowId);
    let directory = workspace.path().join("append_table");
    let options = SnapshotOptions {
        workers: 1,
        chunk_rows: 1,
        ..SnapshotOptions::default()
    };
    let first = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![target(&source, &directory)],
        options.clone(),
    )
    .await
    .expect("first copy");
    assert_eq!(first.tables[0].chunks, 3);
    drop(first);
    let before = source_selects(&pool).await;
    let resumed = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![target(&source, &directory)],
        options,
    )
    .await
    .expect("resume over a complete journal");
    let selects = source_selects(&pool).await - before;
    assert_eq!(resumed.tables[0].rows, 3);
    // Six of these make sure it is still the same table, and one says in whose
    // log the position is; its three pages read again would be three more.
    assert!(
        selects <= 4 + 6 + 1,
        "a keyless resume issued {selects} SELECTs"
    );
    pool.disconnect().await.expect("disconnect source pool");
}

/// A run that pauses on its own chunk budget stops as a run: the table it
/// was copying is not flagged as a failure, because nothing about the table
/// failed, and the next run continues it from the journal.
/// The seek predicate for a composite key is spelled as ordered prefixes
/// rather than a row comparison. Ten thousand rows over seven tenants in
/// 128-row pages walk about eighty seeks, a copy killed after two pages
/// resumes through the journal, and the store ends with exactly the
/// source's rows in exactly the source's order.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_composite_key_table_pages_and_resumes_exactly() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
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
    let source = report
        .tables
        .iter()
        .find(|table| table.name == "composite_pages")
        .expect("composite table")
        .clone();

    let expected: Vec<(i64, u64, String)> = pool
        .get_conn()
        .await
        .expect("source connection")
        .query("SELECT tenant, id, payload FROM composite_pages ORDER BY tenant, id")
        .await
        .expect("source rows");
    assert_eq!(expected.len(), 10_000);

    let directory = workspace.path().join("composite_pages");
    kill_snapshot_worker_on(
        &mysql.dsn(),
        &metadata_path,
        &directory,
        DATABASE_ID,
        "composite_pages",
        128,
    );
    let completed_before = MetaStore::open(&metadata_path)
        .expect("metadata")
        .snapshot_chunks(DATABASE_ID, "composite_pages")
        .expect("journal")
        .into_iter()
        .filter(|chunk| chunk.status == pintail_meta::SnapshotChunkStatus::Completed)
        .count();
    assert!(
        completed_before >= 2,
        "the killed copy left {completed_before} chunks"
    );

    let resumed = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![target(&source, &directory)],
        SnapshotOptions {
            workers: 1,
            chunk_rows: 128,
            ..SnapshotOptions::default()
        },
    )
    .await
    .expect("resumed composite snapshot");
    assert_eq!(
        resumed.failed,
        [] as [pintail_snapshot::TableSnapshotFailure; 0]
    );
    let outcome = &resumed.tables[0];
    assert_eq!(outcome.rows, 10_000);
    assert!(outcome.chunks >= 79, "{} chunks", outcome.chunks);

    let actual: Vec<(i64, u64, String)> = resumed.targets[0]
        .store()
        .snapshot()
        .scan()
        .expect("scan")
        .into_iter()
        .map(|row| {
            let [
                Value::Int64(tenant),
                Value::UInt64(id),
                Value::Utf8(payload),
            ] = row.values()
            else {
                panic!("unexpected composite row {:?}", row.values());
            };
            (*tenant, *id, payload.clone())
        })
        .collect();
    assert_eq!(actual, expected);
}

/// A `TINYINT(1)` key column with other numbers than 0 and 1 in it: the
/// source orders its rows by those numbers and the store by a truth value,
/// and a copy in many pages has every row, one after the other or resumed. Two
/// rows that differ in the number alone are one row here.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn other_numbers_in_a_boolean_key_are_copied() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let rows =
        "WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < 100) SELECT";
    mysql
        .query_batch(&format!(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT ALL ON *.* TO 'pintail'@'%';\
             CREATE TABLE flag_first (k TINYINT(1), l INT, PRIMARY KEY (k, l));\
             INSERT INTO flag_first {rows} ELT(n % 4 + 1, -1, 0, 1, 2), n FROM d;\
             CREATE TABLE flag_last (k TINYINT(1), l INT, PRIMARY KEY (l, k));\
             INSERT INTO flag_last {rows} ELT(n % 4 + 1, -1, 0, 1, 2), n DIV 2 FROM d;\
             CREATE TABLE flag_between (g INT, k TINYINT(1), l INT, PRIMARY KEY (g, k, l));\
             INSERT INTO flag_between {rows} n DIV 40, ELT(n % 4 + 1, -1, 0, 1, 2), n FROM d;"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    for resumed in [false, true] {
        let workspace = tempfile::tempdir().expect("snapshot workspace");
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
        for name in ["flag_first", "flag_last", "flag_between"] {
            let source = report
                .tables
                .iter()
                .find(|table| table.name == name)
                .expect("probed table");
            let directory = workspace.path().join(name);
            let copy = |max_new_chunks| {
                run_snapshot(
                    &pool,
                    &metadata_path,
                    DATABASE_ID,
                    &report,
                    vec![target(source, &directory)],
                    SnapshotOptions {
                        workers: 1,
                        chunk_rows: 9,
                        max_new_chunks,
                        ..SnapshotOptions::default()
                    },
                )
            };
            if resumed {
                // Stops after four pages, as an interrupted copy does.
                let _stopped = copy(Some(4)).await;
            }
            let copied = copy(None).await.expect("copy");
            assert!(
                copied.failed.is_empty(),
                "{name} resumed={resumed}: {:?}",
                copied.failed
            );
            let columns = if name == "flag_between" {
                "g, k <> 0, l"
            } else {
                "k <> 0, l"
            };
            let source_rows = mysql
                .query_batch(&format!(
                    "SELECT DISTINCT CONCAT_WS('|', {columns}) FROM {name};"
                ))
                .expect("source rows");
            let mut expected = source_rows.lines().map(str::to_owned).collect::<Vec<_>>();
            expected.sort();
            let mut actual = copied.targets[0]
                .store()
                .snapshot()
                .scan()
                .expect("scan")
                .iter()
                .map(|row| {
                    row.values()
                        .iter()
                        .map(|value| match value {
                            Value::Boolean(value) => u8::from(*value).to_string(),
                            Value::Int64(value) => value.to_string(),
                            other => panic!("{other:?}"),
                        })
                        .collect::<Vec<_>>()
                        .join("|")
                })
                .collect::<Vec<_>>();
            actual.sort();
            assert_eq!(actual, expected, "{name} resumed={resumed}");
        }
    }
}

/// A copy that is taken up again after the source lost the rows with other
/// numbers: what it copied before stands where they were, and it goes on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn other_numbers_gone_before_a_copy_goes_on_take_no_row_with_them() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let rows = |name: &str, parts: &[(i8, u32)]| {
        let values = parts
            .iter()
            .flat_map(|(k, count)| (1..=*count).map(move |l| format!("({k},{l})")))
            .collect::<Vec<_>>();
        format!(
            "CREATE TABLE {name} (k TINYINT(1), l INT, PRIMARY KEY (k, l));\
             INSERT INTO {name} VALUES {};",
            values.join(",")
        )
    };
    mysql
        .query_batch(&format!(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT ALL ON *.* TO 'pintail'@'%';{}{}",
            rows("later", &[(0, 10), (1, 20), (2, 10)]),
            rows("earlier", &[(-1, 10), (0, 10), (1, 10)])
        ))
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-30T00:00:00Z")
        .expect("register database");
    let mut wrong = Vec::new();
    for (name, chunk_rows, chunks) in [("later", 5, 7), ("earlier", 10, 1)] {
        let source = report.tables.iter().find(|table| table.name == name);
        let source = source.expect("probed");
        let directory = workspace.path().join(name);
        let copy = |max_new_chunks| {
            run_snapshot(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                vec![target(source, &directory)],
                SnapshotOptions {
                    workers: 1,
                    chunk_rows,
                    max_new_chunks,
                    ..SnapshotOptions::default()
                },
            )
        };
        assert!(
            copy(Some(chunks)).await.is_err(),
            "{name}: the copy was cut short"
        );
        mysql
            .query_batch(&format!("DELETE FROM {name} WHERE k NOT IN (0, 1);"))
            .expect("delete");
        match copy(None).await {
            Ok(copied) if copied.failed.is_empty() => {
                let rows = copied.targets[0].store().snapshot().scan().expect("scan");
                let kept = rows
                    .iter()
                    .filter(|row| row.values()[0] == Value::Boolean(true))
                    .count();
                let wanted = if name == "later" { 20 } else { 10 };
                if kept != wanted {
                    wrong.push(format!("{name}: {kept} of {wanted} rows"));
                }
            }
            Ok(copied) => wrong.push(format!("{name}: {:?}", copied.failed)),
            Err(error) => wrong.push(format!("{name}: {error}")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A copy that a release before 0.1.9 left unfinished went by the labels'
/// text: its journal has no number beside them, and it may have passed over
/// rows. It starts over.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_copy_that_went_by_the_text_of_labels_starts_over() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    let rows = "(SELECT ROW_NUMBER() OVER () - 1 AS n FROM information_schema.COLLATIONS LIMIT 80)";
    mysql
        .query_batch(&format!(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT ALL ON *.* TO 'pintail'@'%';\
             CREATE TABLE ranked (k ENUM('c','a','b','d'), l INT, PRIMARY KEY (k, l));\
             INSERT INTO ranked SELECT 1 + n DIV 20, n FROM {rows} AS d;\
             CREATE TABLE picked (l INT, k SET('y','x'), PRIMARY KEY (l, k));\
             INSERT INTO picked SELECT n DIV 4, n % 4 FROM {rows} AS d;"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    let mut metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-30T00:00:00Z")
        .expect("register database");
    let mut wrong = Vec::new();
    for source in &report.tables {
        let name = &source.name;
        let directory = workspace.path().join(name);
        let copy = |max_new_chunks| {
            run_snapshot(
                &pool,
                &metadata_path,
                DATABASE_ID,
                &report,
                vec![target(source, &directory)],
                SnapshotOptions {
                    workers: 1,
                    chunk_rows: 7,
                    max_new_chunks,
                    ..SnapshotOptions::default()
                },
            )
        };
        assert!(copy(Some(2)).await.is_err(), "{name}: was not cut short");
        // The journal as such a release has it: the key's values alone.
        let chunks = metadata.snapshot_chunks(DATABASE_ID, name).expect("chunks");
        metadata
            .forget_snapshot_chunks(DATABASE_ID, name)
            .expect("forget");
        for chunk in chunks {
            let plain = |json: Option<String>| {
                let mut values: Vec<serde_json::Value> =
                    serde_json::from_str(&json?).expect("a cursor");
                values.truncate(2);
                for value in &mut values {
                    value.as_object_mut().expect("a value").remove("number");
                }
                Some(serde_json::to_string(&values).expect("encode"))
            };
            let (from, mut to) = (plain(chunk.lo_key_json), plain(chunk.hi_key_json));
            if name == "ranked" && chunk.chunk_id.ends_with('1') {
                // After 'c' it asked for what is past it as text: the 'd' rows.
                to = Some(r#"[{"bytes_hex":"64"},{"int":62}]"#.to_owned());
            }
            metadata
                .start_snapshot_chunk(
                    DATABASE_ID,
                    name,
                    &chunk.chunk_id,
                    from.as_deref(),
                    to.as_deref(),
                )
                .expect("start");
            metadata
                .complete_snapshot_chunk(DATABASE_ID, name, &chunk.chunk_id, chunk.rows)
                .expect("complete");
        }
        mysql
            .query_batch(&format!("DELETE FROM {name} WHERE l = 1;"))
            .expect("delete a row it has");
        // A source that does not answer takes nothing from it, and once its
        // rows are gone it is no whole table, whatever it was before.
        metadata
            .complete_snapshot_table(DATABASE_ID, name)
            .expect("one that was whole");
        let rows = || {
            let target = target(source, &directory);
            target.store().snapshot().scan().expect("scan").len()
        };
        let before = rows();
        let nowhere = Pool::new(
            Opts::from_url("mysql://pintail:pintail@127.0.0.1:1/app").expect("an address"),
        );
        let options = SnapshotOptions::default();
        let targets = vec![target(source, &directory)];
        let refused = run_snapshot(
            &nowhere,
            &metadata_path,
            DATABASE_ID,
            &report,
            targets,
            options,
        );
        assert!(refused.await.is_err(), "{name}: nothing answers there");
        if rows() != before {
            wrong.push(format!("{name}: {} of {before} rows left", rows()));
        }
        assert!(copy(Some(1)).await.is_err(), "{name}: was not cut short");
        let tracked = || metadata.table(DATABASE_ID, name).expect("read");
        if tracked().expect("a table").copy_complete {
            wrong.push(format!("{name}: whole with {} rows", rows()));
        }
        let copied = copy(None).await.expect("copy");
        let held = copied.targets[0].store().snapshot().scan().expect("scan");
        let synced = tracked().expect("a table").rows_synced;
        if synced != held.len() as u64 {
            wrong.push(format!("{name}: {synced} rows counted of {}", held.len()));
        }
        let there = mysql
            .query_batch(&format!("SELECT COUNT(*) FROM {name};"))
            .expect("count");
        if held.len().to_string() != there.trim() || copied.tables[0].rows != held.len() as u64 {
            wrong.push(format!(
                "{name}: {} of {} rows, {:?}",
                held.len(),
                there.trim(),
                copied.tables[0]
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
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

/// Every page of a copy begins where the source's own order goes on: a table
/// under an ENUM, a SET or a BIT is copied whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn keys_the_source_sorts_by_number_are_copied_whole() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&format!(
            "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT ALL ON *.* TO 'pintail'@'%';\
             {SORTED_BY_NUMBER}"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(DATABASE_ID, "app", b"dsn", "2026-07-30T00:00:00Z")
        .expect("register database");
    let mut wrong = Vec::new();
    for source in &report.tables {
        let copy = run_snapshot(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            vec![target(source, &workspace.path().join(&source.name))],
            SnapshotOptions {
                workers: 1,
                chunk_rows: 2,
                ..SnapshotOptions::default()
            },
        );
        let k = if source.name == "switched" {
            "k + 0"
        } else {
            "k"
        };
        let expected = mysql
            .query_batch(&format!(
                "SELECT CONCAT_WS('|', {k}, l) FROM {};",
                source.name
            ))
            .expect("source rows");
        let mut expected = expected.lines().map(str::to_owned).collect::<Vec<_>>();
        expected.sort();
        match tokio::time::timeout(Duration::from_secs(20), copy).await {
            Ok(copied) => {
                let copied = copied.expect("copy");
                let rows = copied.targets[0].store().snapshot().scan().expect("scan");
                let mut rows = rows
                    .iter()
                    .map(|row| {
                        let [k, Value::Int64(l)] = row.values() else {
                            panic!("{row:?}");
                        };
                        match k {
                            Value::Utf8(k) => format!("{k}|{l}"),
                            Value::UInt64(k) => format!("{k}|{l}"),
                            other => panic!("{other:?}"),
                        }
                    })
                    .collect::<Vec<_>>();
                rows.sort();
                if rows != expected {
                    wrong.push(format!("{}: {rows:?} of {expected:?}", source.name));
                }
            }
            Err(_) => wrong.push(format!("{}: the copy did not end", source.name)),
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_paused_run_flags_no_table() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-09-05T00:00:00Z",
        )
        .expect("register database");
    let source = report
        .tables
        .iter()
        .find(|table| table.name == "resume_rows")
        .expect("resume table")
        .clone();
    let directory = workspace.path().join("resume_rows");
    let paused = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![target(&source, &directory)],
        SnapshotOptions {
            workers: 1,
            chunk_rows: 1_000,
            max_new_chunks: Some(5),
            ..SnapshotOptions::default()
        },
    )
    .await;
    assert!(
        matches!(
            paused,
            Err(pintail_snapshot::SnapshotError::Paused {
                completed_chunks: 5
            })
        ),
        "a budgeted run pauses as a run: {:?}",
        paused.as_ref().err().map(ToString::to_string)
    );
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    assert!(
        metadata
            .tables_needing_resync(DATABASE_ID)
            .expect("flagged")
            .is_empty(),
        "a pause is not a table failure"
    );
    assert_eq!(
        metadata
            .completed_snapshot_chunks(DATABASE_ID, "resume_rows")
            .expect("journal")
            .len(),
        5
    );
    let finished = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![target(&source, &directory)],
        SnapshotOptions {
            workers: 1,
            chunk_rows: 1_000,
            ..SnapshotOptions::default()
        },
    )
    .await
    .expect("the next run continues from the journal");
    assert_eq!(finished.tables[0].chunks, 100);
    assert_eq!(finished.tables[0].rows, RESUME_ROWS);
    assert_eq!(
        finished.failed,
        [] as [pintail_snapshot::TableSnapshotFailure; 0]
    );
    pool.disconnect().await.expect("disconnect source pool");
}

/// One table that cannot be copied is flagged for a resync; the others
/// complete and the run reports the failure instead of becoming one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_that_cannot_be_copied_is_flagged_and_the_rest_complete() {
    use std::os::unix::fs::PermissionsExt as _;

    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-09-05T00:00:00Z",
        )
        .expect("register database");
    let find = |name: &str| {
        report
            .tables
            .iter()
            .find(|table| table.name == name)
            .expect("probed table")
            .clone()
    };
    let healthy = target(
        &find("primary_table"),
        &workspace.path().join("primary_table"),
    );
    let broken_directory = workspace.path().join("composite_table");
    let broken = target(&find("composite_table"), &broken_directory);
    // The store is open; its directory is now read-only, so the first
    // segment the copy writes fails as a storage error of this table alone.
    std::fs::set_permissions(&broken_directory, std::fs::Permissions::from_mode(0o555))
        .expect("read-only table directory");

    let result = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![healthy, broken],
        SnapshotOptions {
            workers: 1,
            chunk_rows: 1_000,
            ..SnapshotOptions::default()
        },
    )
    .await;
    std::fs::set_permissions(&broken_directory, std::fs::Permissions::from_mode(0o755))
        .expect("restore permissions");
    let result = result.expect("the run completes despite one table");
    assert_eq!(
        result
            .failed
            .iter()
            .map(|failure| failure.table.as_str())
            .collect::<Vec<_>>(),
        vec!["composite_table"]
    );
    assert_eq!(
        result
            .tables
            .iter()
            .map(|table| table.table.as_str())
            .collect::<Vec<_>>(),
        vec!["primary_table"]
    );
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    let states = metadata
        .tables(DATABASE_ID)
        .expect("tables")
        .into_iter()
        .map(|table| (table.name, table.state, table.copy_complete))
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        vec![
            (
                "composite_table".to_owned(),
                "needs_resync".to_owned(),
                false
            ),
            ("primary_table".to_owned(), "pending".to_owned(), true),
        ]
    );
    pool.disconnect().await.expect("disconnect source pool");
}

/// A keyless table's rows are identified by where they arrived in the
/// stream, so a copy that starts after the captured position holds rows the
/// replay will insert again - two rows where the source has one, with
/// nothing able to tell afterwards. Without the global read lock that gap
/// is exactly what opens, so such a table is left uncopied and flagged;
/// keyed tables are copied as before, since the replay only upserts them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_keyless_table_is_not_copied_without_the_global_read_lock() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-09-05T00:00:00Z",
        )
        .expect("register database");
    let find = |name: &str| {
        report
            .tables
            .iter()
            .find(|table| table.name == name)
            .expect("probed table")
            .clone()
    };
    let keyless_source = find("append_table");
    assert_eq!(keyless_source.key.mode, KeyMode::AppendRowId);
    let keyless = target(&keyless_source, &workspace.path().join("append_table"));
    let keyed = target(&find("primary_table"), &workspace.path().join("primary"));

    // A session holding a table keeps the source's open-table count above
    // zero, which is the condition under which the global read lock is not
    // attempted: taking it then would queue every write on the source.
    let mut holder = pool.get_conn().await.expect("holding connection");
    holder
        .query_drop("LOCK TABLES digits READ")
        .await
        .expect("hold a table");

    let result = run_snapshot(
        &pool,
        &metadata_path,
        DATABASE_ID,
        &report,
        vec![keyless, keyed],
        SnapshotOptions {
            workers: 1,
            chunk_rows: 1_000,
            ..SnapshotOptions::default()
        },
    )
    .await;
    holder
        .query_drop("UNLOCK TABLES")
        .await
        .expect("release the table");
    drop(holder);
    let result = result.expect("the keyed table still copies");
    assert!(
        !result.globally_consistent,
        "the held table must make this the degraded path the finding is about"
    );
    assert_eq!(
        result
            .failed
            .iter()
            .map(|failure| failure.table.as_str())
            .collect::<Vec<_>>(),
        vec!["append_table"]
    );
    assert_eq!(
        result
            .tables
            .iter()
            .map(|table| table.table.as_str())
            .collect::<Vec<_>>(),
        vec!["primary_table"]
    );
    let states = MetaStore::open(&metadata_path)
        .expect("metadata")
        .tables(DATABASE_ID)
        .expect("tables")
        .into_iter()
        .map(|table| (table.name, table.state, table.copy_complete))
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        vec![
            ("append_table".to_owned(), "needs_resync".to_owned(), false),
            ("primary_table".to_owned(), "pending".to_owned(), true),
        ]
    );
    pool.disconnect().await.expect("disconnect source pool");
}

struct CompatibilityVariant {
    label: &'static str,
    image: &'static str,
    client: &'static str,
    arguments: &'static [&'static str],
    flavor: SourceFlavor,
    log_bin: bool,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires MySQL 5.7/8.4 and MariaDB 11 on the configured Docker host"]
#[allow(clippy::too_many_lines)]
async fn snapshot_compatibility_matrix_covers_file_position_mariadb_and_polling_sources() {
    let variants = [
        CompatibilityVariant {
            label: "mysql84-filepos",
            image: "mysql:8.4",
            client: "mysql",
            arguments: &[
                "--server-id=841",
                "--log-bin=mysql-bin",
                "--binlog-format=ROW",
                "--binlog-row-image=FULL",
                "--binlog-row-metadata=FULL",
                "--default-time-zone=+00:00",
                "--sql-mode=NO_ENGINE_SUBSTITUTION",
            ],
            flavor: SourceFlavor::Mysql,
            log_bin: true,
        },
        CompatibilityVariant {
            label: "mysql57-filepos",
            image: "mysql:5.7",
            client: "mysql",
            arguments: &[
                "--server-id=57",
                "--log-bin=mysql-bin",
                "--binlog-format=ROW",
                "--binlog-row-image=FULL",
                "--default-time-zone=+00:00",
                "--sql-mode=NO_ENGINE_SUBSTITUTION",
            ],
            flavor: SourceFlavor::Mysql,
            log_bin: true,
        },
        CompatibilityVariant {
            label: "mariadb11-gtid",
            image: "mariadb:11",
            client: "mariadb",
            arguments: &[
                "--server-id=110",
                "--log-bin=mysql-bin",
                "--binlog-format=ROW",
                "--binlog-row-image=FULL",
                "--gtid-strict-mode=ON",
                "--default-time-zone=+00:00",
                "--sql-mode=NO_ENGINE_SUBSTITUTION",
            ],
            flavor: SourceFlavor::MariaDb,
            log_bin: true,
        },
        CompatibilityVariant {
            label: "mysql84-polling",
            image: "mysql:8.4",
            client: "mysql",
            arguments: &[
                "--skip-log-bin",
                "--default-time-zone=+00:00",
                "--sql-mode=NO_ENGINE_SUBSTITUTION",
            ],
            flavor: SourceFlavor::Mysql,
            log_bin: false,
        },
    ];

    for variant in variants {
        let mysql = MysqlContainer::start_variant(
            variant.label,
            variant.image,
            variant.client,
            variant.arguments,
        )
        .unwrap_or_else(|error| panic!("{}: {error}", variant.label));
        mysql
            .query_batch(compatibility_source_schema())
            .unwrap_or_else(|error| panic!("{}: {error}", variant.label));
        let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("compatibility DSN"));
        let report = probe(&pool, "app")
            .await
            .unwrap_or_else(|error| panic!("{} probe: {error}", variant.label));
        assert_eq!(report.server.flavor, variant.flavor, "{}", variant.label);
        assert_eq!(
            report.capabilities.log_bin, variant.log_bin,
            "{}",
            variant.label
        );

        let workspace = tempfile::tempdir().expect("compatibility workspace");
        let metadata_path = workspace.path().join("pintail-meta.db");
        MetaStore::open(&metadata_path)
            .expect("compatibility metadata")
            .upsert_database(
                variant.label,
                "app",
                mysql.dsn().as_bytes(),
                "2026-07-30T00:00:00Z",
            )
            .expect("register compatibility source");
        let targets = report
            .tables
            .iter()
            .map(|source| target(source, &workspace.path().join(&source.name)))
            .collect();
        let result = run_snapshot(
            &pool,
            &metadata_path,
            variant.label,
            &report,
            targets,
            SnapshotOptions {
                workers: 2,
                chunk_rows: 2,
                ..SnapshotOptions::default()
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{} snapshot: {error}", variant.label));
        assert!(result.globally_consistent, "{}", variant.label);
        if variant.log_bin {
            assert!(
                !matches!(result.position, SnapshotPosition::Unavailable),
                "{}",
                variant.label
            );
        } else {
            assert_eq!(result.position, SnapshotPosition::Unavailable);
        }
        for target in &result.targets {
            let source_count: u64 = pool
                .get_conn()
                .await
                .expect("compatibility connection")
                .query_first(format!("SELECT COUNT(*) FROM `{}`", target.source().name))
                .await
                .expect("compatibility count")
                .expect("compatibility count row");
            assert_eq!(
                target
                    .store()
                    .snapshot()
                    .scan()
                    .expect("compatibility scan")
                    .len() as u64,
                source_count,
                "{} {}",
                variant.label,
                target.source().name
            );
        }
        let fidelity = result
            .targets
            .iter()
            .find(|target| target.source().name == "compat_types")
            .expect("compatibility type table");
        let rows = fidelity
            .store()
            .snapshot()
            .scan()
            .expect("compat type scan");
        let date_index = fidelity
            .source()
            .columns
            .iter()
            .position(|column| column.name == "date_value")
            .expect("date column");
        // The all-zero date is a value every one of these sources returns,
        // not an absence; the replica preserves it.
        assert_eq!(
            rows[0].values()[date_index],
            Value::Utf8("0000-00-00".to_owned()),
            "{}",
            variant.label
        );
        assert_eq!(
            rows[1].values()[date_index],
            Value::Utf8("1000-01-01".to_owned()),
            "{}",
            variant.label
        );
        pool.disconnect()
            .await
            .expect("disconnect compatibility pool");
        drop(mysql);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "helper process for the snapshot-resume crash gate"]
async fn snapshot_crash_worker() {
    let Ok(dsn) = std::env::var("PINTAIL_SNAPSHOT_CRASH_DSN") else {
        return;
    };
    let metadata_path = std::env::var("PINTAIL_SNAPSHOT_CRASH_META").expect("crash metadata path");
    let table_directory = std::env::var("PINTAIL_SNAPSHOT_CRASH_TABLE").expect("crash table path");
    let database_id = std::env::var("PINTAIL_SNAPSHOT_CRASH_DATABASE").expect("crash database ID");
    let acknowledgement_address =
        std::env::var("PINTAIL_SNAPSHOT_CRASH_ACK").expect("crash acknowledgement address");
    let acknowledgement = Arc::new(Mutex::new(
        TcpStream::connect(acknowledgement_address).expect("connect acknowledgement socket"),
    ));
    let pool = Pool::new(Opts::from_url(&dsn).expect("crash worker DSN"));
    let report = probe(&pool, "app").await.expect("crash worker probe");
    let source_table =
        std::env::var("PINTAIL_SNAPSHOT_CRASH_SOURCE").unwrap_or_else(|_| "resume_rows".to_owned());
    let chunk_rows = std::env::var("PINTAIL_SNAPSHOT_CRASH_CHUNK_ROWS")
        .ok()
        .and_then(|rows| rows.parse().ok())
        .unwrap_or(1_000);
    let source = report
        .tables
        .iter()
        .find(|table| table.name == source_table)
        .expect("crash worker source table");
    let snapshot_target = target(source, Path::new(&table_directory));
    let _result = run_snapshot_with_progress(
        &pool,
        Path::new(&metadata_path),
        &database_id,
        &report,
        vec![snapshot_target],
        SnapshotOptions {
            workers: 1,
            chunk_rows,
            ..SnapshotOptions::default()
        },
        move |_| {
            let mut acknowledgement = acknowledgement.lock().expect("acknowledgement socket lock");
            acknowledgement
                .write_all(&[1])
                .and_then(|()| acknowledgement.flush())
                .expect("acknowledge snapshot chunk");
            thread::sleep(Duration::from_millis(10));
        },
    )
    .await;
}

fn kill_snapshot_worker(
    dsn: &str,
    metadata_path: &Path,
    table_directory: &Path,
    database_id: &str,
) {
    kill_snapshot_worker_on(
        dsn,
        metadata_path,
        table_directory,
        database_id,
        "resume_rows",
        1_000,
    );
}

/// Starts a one-table copy of `source_table` in a child process and kills it
/// after two durable chunks, leaving a journal for the caller to resume.
fn kill_snapshot_worker_on(
    dsn: &str,
    metadata_path: &Path,
    table_directory: &Path,
    database_id: &str,
    source_table: &str,
    chunk_rows: usize,
) {
    let acknowledgement =
        TcpListener::bind(("127.0.0.1", 0)).expect("bind snapshot acknowledgement socket");
    let acknowledgement_address = acknowledgement
        .local_addr()
        .expect("snapshot acknowledgement address");
    acknowledgement
        .set_nonblocking(true)
        .expect("nonblocking acknowledgement listener");
    let executable = std::env::current_exe().expect("current integration test binary");
    let mut child = Command::new(executable)
        .args(["--exact", "snapshot_crash_worker", "--ignored"])
        .env("PINTAIL_SNAPSHOT_CRASH_DSN", dsn)
        .env("PINTAIL_SNAPSHOT_CRASH_META", metadata_path)
        .env("PINTAIL_SNAPSHOT_CRASH_TABLE", table_directory)
        .env("PINTAIL_SNAPSHOT_CRASH_DATABASE", database_id)
        .env("PINTAIL_SNAPSHOT_CRASH_SOURCE", source_table)
        .env("PINTAIL_SNAPSHOT_CRASH_CHUNK_ROWS", chunk_rows.to_string())
        .env(
            "PINTAIL_SNAPSHOT_CRASH_ACK",
            acknowledgement_address.to_string(),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn snapshot crash worker");
    let mut acknowledgement_stream = None;
    for _ in 0..3_000 {
        if let Some(status) = child.try_wait().expect("poll snapshot worker") {
            panic!("snapshot worker exited before it could be killed: {status}");
        }
        match acknowledgement.accept() {
            Ok((stream, _)) => {
                acknowledgement_stream = Some(stream);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("accept snapshot acknowledgement: {error}"),
        }
        thread::sleep(Duration::from_millis(10));
    }
    let mut acknowledgement_stream = acknowledgement_stream.unwrap_or_else(|| {
        let _kill = child.kill();
        panic!("snapshot worker did not connect its acknowledgement socket")
    });
    acknowledgement_stream
        .set_nonblocking(false)
        .expect("blocking acknowledgement stream");
    acknowledgement_stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("snapshot acknowledgement timeout");
    acknowledgement_stream
        .read_exact(&mut [0_u8; 2])
        .expect("read two durable chunk acknowledgements");
    child.kill().expect("kill snapshot worker");
    let status = child.wait().expect("reap snapshot worker");
    assert!(
        !status.success(),
        "killed worker must not exit successfully"
    );
}

fn target(source: &pintail_probe::SourceTable, directory: &Path) -> SnapshotTarget {
    let store = TableStore::open(
        directory,
        source.table_schema().expect("source schema"),
        StoreOptions::default(),
    )
    .expect("open target store");
    SnapshotTarget::new(source.clone(), store).expect("snapshot target")
}

async fn assert_fact_checksum(pool: &Pool, target: &SnapshotTarget) {
    let sql = format!(
        "SELECT COUNT(*), CAST(SUM(id) AS UNSIGNED), \
         CAST(SUM(CRC32(CONCAT_WS('#', id, payload))) AS UNSIGNED) \
         FROM `{}`",
        target.source().name
    );
    let (source_count, source_sum, source_crc): (u64, u64, u64) = pool
        .get_conn()
        .await
        .expect("source connection")
        .query_first(sql)
        .await
        .expect("source checksum")
        .expect("checksum row");
    let rows = target.store().snapshot().scan().expect("fact scan");
    let mut id_sum = 0_u64;
    let mut crc_sum = 0_u64;
    for row in &rows {
        let [Value::UInt64(id), Value::Utf8(payload)] = row.values() else {
            panic!("unexpected fact row");
        };
        id_sum = id_sum.saturating_add(*id);
        crc_sum = crc_sum.saturating_add(u64::from(crc32fast::hash(
            format!("{id}#{payload}").as_bytes(),
        )));
    }
    assert_eq!(source_count, FACT_ROWS);
    assert_eq!(rows.len() as u64, source_count);
    assert_eq!(id_sum, source_sum);
    assert_eq!(crc_sum, source_crc);
}

fn assert_key_modes(report: &pintail_probe::ProbeReport) {
    let modes = report
        .tables
        .iter()
        .map(|table| (table.name.as_str(), table.key.mode))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(modes["primary_table"], KeyMode::Primary);
    assert_eq!(modes["composite_table"], KeyMode::Primary);
    assert_eq!(modes["unique_table"], KeyMode::Unique);
    assert_eq!(modes["append_table"], KeyMode::AppendRowId);
    assert_eq!(modes["gipk_table"], KeyMode::Primary);
}

fn assert_type_mapping(report: &pintail_probe::ProbeReport) {
    let table = report
        .tables
        .iter()
        .find(|table| table.name == "type_fidelity")
        .expect("type table");
    let types = table
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column.pintail_type))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(types["i8_signed"], DataType::Int8);
    assert_eq!(types["i8_unsigned"], DataType::UInt8);
    assert_eq!(types["i16_signed"], DataType::Int16);
    assert_eq!(types["i32_unsigned"], DataType::UInt32);
    assert_eq!(
        types["decimal_exact"],
        DataType::Decimal {
            precision: 38,
            scale: 10
        }
    );
    assert_eq!(types["date_value"], DataType::Date32);
    assert_eq!(types["datetime_value"], DataType::DateTime64 { fsp: 6 });
    assert_eq!(types["time_value"], DataType::Time64 { fsp: 6 });
    assert_eq!(types["json_value"], DataType::Json);
    // MySQL writes a VIRTUAL generated column into its row images, so the
    // probe keeps it and the snapshot copies its computed value.
    assert_eq!(types["virtual_value"], DataType::Int64);
    assert!(types.contains_key("stored_value"));
}

fn assert_type_values(targets: &[SnapshotTarget]) {
    let target = targets
        .iter()
        .find(|target| target.source().name == "type_fidelity")
        .expect("type target");
    let rows = target.store().snapshot().scan().expect("type scan");
    assert_eq!(rows.len(), 2);
    let columns = target
        .source()
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| (column.name.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    for row in &rows {
        let Value::Int64(base) = row.values()[columns["i64_signed"]] else {
            panic!("i64_signed is a signed integer: {:?}", row.values());
        };
        assert_eq!(
            row.values()[columns["virtual_value"]],
            Value::Int64(base + 2),
            "the virtual column's computed value is copied: {:?}",
            row.values()
        );
    }
    let columns = target
        .source()
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| (column.name.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        rows[0].values()[columns["date_value"]],
        Value::Utf8("1000-01-01".to_owned())
    );
    assert_eq!(
        rows[0].values()[columns["datetime_value"]],
        Value::Utf8("2024-02-29 12:34:56.123456".to_owned())
    );
    assert_eq!(
        rows[0].values()[columns["time_value"]],
        Value::Utf8("-51:04:05.600000".to_owned())
    );
    assert_eq!(
        rows[0].values()[columns["json_value"]],
        Value::Utf8("{\"a\": 1, \"b\": [true, null]}".to_owned())
    );
    assert_eq!(
        rows[0].values()[columns["latin_value"]],
        Value::Utf8("café".to_owned())
    );
    // MySQL returns the all-zero date from a SELECT, does not match it with
    // IS NULL, and counts it in COUNT(column); the replica preserves it
    // rather than inverting all three.
    assert_eq!(
        rows[1].values()[columns["date_value"]],
        Value::Utf8("0000-00-00".to_owned())
    );
    assert_eq!(
        rows[1].values()[columns["datetime_value"]],
        Value::Utf8("0000-00-00 00:00:00.000000".to_owned())
    );
    assert_eq!(
        rows[1].values()[columns["timestamp_value"]],
        Value::Utf8("0000-00-00 00:00:00.000000".to_owned())
    );
}

fn assert_pk_counts(targets: &[SnapshotTarget]) {
    for (table, expected) in [
        ("primary_table", 2),
        ("composite_table", 3),
        ("unique_table", 2),
        ("append_table", 3),
        ("gipk_table", 2),
    ] {
        let target = targets
            .iter()
            .find(|target| target.source().name == table)
            .expect("PK matrix target");
        assert_eq!(
            target.store().snapshot().scan().expect("PK scan").len(),
            expected,
            "{table}"
        );
    }
}

fn compatibility_source_schema() -> &'static str {
    "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail';\
     GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT \
       ON *.* TO 'pintail'@'%';\
     CREATE TABLE primary_table (id BIGINT PRIMARY KEY, value VARCHAR(32));\
     INSERT INTO primary_table VALUES (1,'one'),(2,'two'),(3,'three');\
     CREATE TABLE composite_table (tenant INT NOT NULL, id INT NOT NULL, value VARCHAR(32), \
       PRIMARY KEY (tenant,id));\
     INSERT INTO composite_table VALUES (1,1,'a'),(1,2,'b'),(2,1,'c');\
     CREATE TABLE unique_table (email VARCHAR(64) NOT NULL UNIQUE, value VARCHAR(32));\
     INSERT INTO unique_table VALUES ('a@example.com','a'),('b@example.com','b');\
     CREATE TABLE append_table (value VARCHAR(32));\
     INSERT INTO append_table VALUES ('same'),('same'),('different');\
     CREATE TABLE compat_types (\
       id BIGINT UNSIGNED PRIMARY KEY,\
       decimal_value DECIMAL(38,10),\
       date_value DATE,\
       datetime_value DATETIME(6),\
       latin_value VARCHAR(32) CHARACTER SET latin1,\
       binary_value VARBINARY(8)\
     );\
     INSERT INTO compat_types VALUES \
       (1,0.0000000000,'0000-00-00','0000-00-00 00:00:00.000000','plain',0x00),\
       (2,1234567890123456789012345678.1234567890,'1000-01-01',\
        '2024-02-29 12:34:56.123456',_latin1 0x636166E9,0x00FF);"
}

#[allow(clippy::too_many_lines)]
fn source_schema() -> String {
    let mut sql = String::from(
        "CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail';\
         GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT \
           ON *.* TO 'pintail'@'%';\
         CREATE TABLE digits (d TINYINT UNSIGNED PRIMARY KEY);\
         INSERT INTO digits VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9);\
         CREATE TABLE resume_rows (id BIGINT UNSIGNED PRIMARY KEY, payload VARCHAR(32));\
         INSERT INTO resume_rows \
           SELECT n, CONCAT('resume-', n) FROM (\
             SELECT d0.d + d1.d*10 + d2.d*100 + d3.d*1000 + d4.d*10000 AS n \
             FROM digits d0 CROSS JOIN digits d1 CROSS JOIN digits d2 \
             CROSS JOIN digits d3 CROSS JOIN digits d4\
           ) numbers;\
         CREATE TABLE primary_table (id BIGINT PRIMARY KEY, value VARCHAR(32));\
         INSERT INTO primary_table VALUES (1,'one'),(2,'two');\
         CREATE TABLE composite_table (tenant INT NOT NULL, id INT NOT NULL, value VARCHAR(32), \
           PRIMARY KEY (tenant,id));\
         INSERT INTO composite_table VALUES (1,1,'a'),(1,2,'b'),(2,1,'c');\
         CREATE TABLE composite_pages (tenant INT NOT NULL, id BIGINT UNSIGNED NOT NULL, \
           payload VARCHAR(32) NOT NULL, PRIMARY KEY (tenant,id));\
         INSERT INTO composite_pages \
           SELECT n MOD 7, n, CONCAT('page-', n) FROM (\
             SELECT d0.d + d1.d*10 + d2.d*100 + d3.d*1000 AS n \
             FROM digits d0 CROSS JOIN digits d1 CROSS JOIN digits d2 CROSS JOIN digits d3\
           ) numbers;\
         CREATE TABLE unique_table (email VARCHAR(64) NOT NULL UNIQUE, value VARCHAR(32));\
         INSERT INTO unique_table VALUES ('a@example.com','a'),('b@example.com','b');\
         CREATE TABLE append_table (value VARCHAR(32));\
         INSERT INTO append_table VALUES ('same'),('same'),('different');\
         SET SESSION sql_generate_invisible_primary_key=ON;\
         CREATE TABLE gipk_table (value VARCHAR(32));\
         SET SESSION sql_generate_invisible_primary_key=OFF;\
         INSERT INTO gipk_table (value) VALUES ('generated-a'),('generated-b');\
         CREATE TABLE type_fidelity (\
           id BIGINT UNSIGNED PRIMARY KEY,\
           bool_value BOOLEAN,\
           i8_signed TINYINT,\
           i8_unsigned TINYINT UNSIGNED,\
           i16_signed SMALLINT,\
           i32_unsigned INT UNSIGNED,\
           i64_signed BIGINT,\
           decimal_exact DECIMAL(38,10),\
           decimal_text DECIMAL(65,20),\
           float_value FLOAT,\
           double_value DOUBLE,\
           bit_value BIT(9),\
           date_value DATE,\
           datetime_value DATETIME(6),\
           timestamp_value TIMESTAMP(6) NULL,\
           time_value TIME(6),\
           year_value YEAR,\
           latin_value VARCHAR(32) CHARACTER SET latin1,\
           enum_value ENUM('alpha','βeta'),\
           set_value SET('red','green','blue'),\
           json_value JSON,\
           binary_value VARBINARY(8),\
           blob_value BLOB,\
           geometry_value POINT,\
           stored_value BIGINT GENERATED ALWAYS AS (i64_signed + 1) STORED,\
           virtual_value BIGINT GENERATED ALWAYS AS (i64_signed + 2) VIRTUAL\
         );\
         INSERT INTO type_fidelity (\
           id,bool_value,i8_signed,i8_unsigned,i16_signed,i32_unsigned,i64_signed,\
           decimal_exact,decimal_text,float_value,double_value,bit_value,date_value,\
           datetime_value,timestamp_value,time_value,year_value,latin_value,enum_value,\
           set_value,json_value,binary_value,blob_value,geometry_value\
         ) VALUES (\
           1,TRUE,-128,255,-32768,4294967295,-9223372036854775808,\
           1234567890123456789012345678.1234567890,\
           123456789012345678901234567890123456789012345.12345678901234567890,\
           1.25,2.5,b'101010101','1000-01-01','2024-02-29 12:34:56.123456',\
           '1970-01-01 00:00:01.000001','-51:04:05.600000',1901,_latin1 0x636166E9,\
           'βeta','red,blue',JSON_OBJECT('b',JSON_ARRAY(TRUE,NULL),'a',1),\
           0x00FF10,0xDEADBEEF,ST_GeomFromText('POINT(1 2)')\
         ),(\
           2,FALSE,0,0,0,0,0,0.0000000000,0.00000000000000000000,\
           0,0,b'0','0000-00-00','0000-00-00 00:00:00.000000',\
           '0000-00-00 00:00:00.000000','00:00:00.000000',2024,'plain',\
           'alpha','green',JSON_OBJECT(),X'',X'',ST_GeomFromText('POINT(0 0)')\
         );",
    );
    for index in 0..10 {
        write!(
            sql,
            "CREATE TABLE fact_{index:02} (id BIGINT UNSIGNED PRIMARY KEY, payload VARCHAR(64));\
             INSERT INTO fact_{index:02} \
               SELECT n, CONCAT('fact_{index:02}-', n) FROM (\
                 SELECT d0.d + d1.d*10 + d2.d*100 + d3.d*1000 + d4.d*10000 AS n \
                 FROM digits d0 CROSS JOIN digits d1 CROSS JOIN digits d2 \
                 CROSS JOIN digits d3 CROSS JOIN digits d4\
               ) numbers;"
        )
        .expect("writing source schema cannot fail");
    }
    sql
}

fn checked_output(command: &mut Command, action: &str) -> Result<Output, String> {
    let output = command
        .output()
        .map_err(|error| format!("{action}: {error}"))?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(format_output_error(action, &output))
    }
}

fn format_output_error(action: &str, output: &Output) -> String {
    format!(
        "{action} failed with {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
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

/// A host as a DSN authority: an IPv6 literal bracketed, anything else as is.
fn dsn_host(host: &str) -> String {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        format!("[{bare}]")
    } else {
        bare.to_owned()
    }
}

/// A session holding LOCK TABLES keeps the global read lock from being
/// granted for as long as it holds them. The copy must not wait that out -
/// a pending global lock queues every write on the source - so it proceeds
/// on per-worker snapshots and records the weaker guarantee.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_lock_held_elsewhere_does_not_stall_the_copy() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-09-13T00:00:00Z",
        )
        .expect("register database");
    let source = report
        .tables
        .iter()
        .find(|table| table.name == "resume_rows")
        .expect("resume table")
        .clone();
    let mut holder = pool.get_conn().await.expect("lock holder");
    holder
        .query_drop("LOCK TABLES resume_rows READ")
        .await
        .expect("hold a table lock");

    let started = std::time::Instant::now();
    let copied = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        run_snapshot(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            vec![target(&source, &workspace.path().join("resume_rows"))],
            SnapshotOptions {
                workers: 1,
                chunk_rows: 10_000,
                ..SnapshotOptions::default()
            },
        ),
    )
    .await
    .expect("the copy waited on the table lock")
    .expect("copy beside a table lock");
    assert!(!copied.globally_consistent);
    assert!(copied.consistency_warning.is_some());
    assert_eq!(copied.tables[0].rows, RESUME_ROWS);
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    holder.query_drop("UNLOCK TABLES").await.expect("unlock");
    drop(holder);
    pool.disconnect().await.expect("disconnect source pool");
}

/// A table another session holds under LOCK TABLES ... WRITE past the copy's
/// bounded wait costs that table alone: it is flagged for a resync, and the
/// run completes the tables beside it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_locked_past_the_copy_wait_is_flagged_and_the_rest_complete() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(&source_schema())
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("snapshot DSN"));
    let report = probe(&pool, "app").await.expect("probe source");
    let workspace = tempfile::tempdir().expect("snapshot workspace");
    let metadata_path = workspace.path().join("pintail-meta.db");
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .upsert_database(
            DATABASE_ID,
            "app",
            mysql.dsn().as_bytes(),
            "2026-09-25T00:00:00Z",
        )
        .expect("register database");
    let find = |name: &str| {
        report
            .tables
            .iter()
            .find(|table| table.name == name)
            .expect("probed table")
            .clone()
    };
    let mut holder = pool.get_conn().await.expect("lock holder");
    holder
        .query_drop("LOCK TABLES composite_table WRITE")
        .await
        .expect("hold a write lock");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        run_snapshot(
            &pool,
            &metadata_path,
            DATABASE_ID,
            &report,
            vec![
                target(
                    &find("composite_table"),
                    &workspace.path().join("composite_table"),
                ),
                target(
                    &find("primary_table"),
                    &workspace.path().join("primary_table"),
                ),
            ],
            SnapshotOptions {
                workers: 1,
                chunk_rows: 1_000,
                ..SnapshotOptions::default()
            },
        ),
    )
    .await
    .expect("the copy waited on the write lock without bound");
    holder.query_drop("UNLOCK TABLES").await.expect("unlock");
    drop(holder);
    let result = result.expect("the run completes despite the locked table");
    assert_eq!(
        result
            .failed
            .iter()
            .map(|failure| failure.table.as_str())
            .collect::<Vec<_>>(),
        vec!["composite_table"]
    );
    assert_eq!(
        result
            .tables
            .iter()
            .map(|table| table.table.as_str())
            .collect::<Vec<_>>(),
        vec!["primary_table"]
    );
    let states = MetaStore::open(&metadata_path)
        .expect("metadata")
        .tables(DATABASE_ID)
        .expect("tables")
        .into_iter()
        .map(|table| (table.name, table.state, table.copy_complete))
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        vec![
            (
                "composite_table".to_owned(),
                "needs_resync".to_owned(),
                false
            ),
            ("primary_table".to_owned(), "pending".to_owned(), true),
        ]
    );
    pool.disconnect().await.expect("disconnect source pool");
}
