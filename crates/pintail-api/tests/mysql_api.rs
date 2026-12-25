use std::{
    fmt::Write as _,
    io::Write as _,
    process::{Command, Output, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use http_body_util::BodyExt as _;
use mysql_async::{Opts, Pool, prelude::Queryable as _};
use pintail_meta::MetaStore;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::oneshot};
use tower::ServiceExt as _;

struct MysqlContainer {
    name: String,
    host: String,
    port: u16,
}

impl MysqlContainer {
    fn start() -> Result<Self, String> {
        Self::start_with_binlog(false)
    }

    fn start_with_binlog(binlog: bool) -> Result<Self, String> {
        Self::start_image("mysql:8.4", binlog, &[])
    }

    fn start_image(image: &str, binlog: bool, options: &[&str]) -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let name = format!("pintail-m6-api-{}-{nonce}", std::process::id());
        let mut command = Command::new("docker");
        command.args([
            "run",
            "--detach",
            "--name",
            &name,
            "--publish",
            "0:3306",
            "--tmpfs",
            "/var/lib/mysql:rw,size=1g",
            "--env",
            "MYSQL_ROOT_PASSWORD=pintail-root",
            "--env",
            "MYSQL_DATABASE=analytics",
            image,
            "--default-time-zone=+00:00",
            "--sql-mode=NO_ENGINE_SUBSTITUTION",
        ]);
        if binlog {
            command.args([
                "--log-bin=mysql-bin",
                "--binlog-format=ROW",
                "--binlog-row-image=FULL",
            ]);
            // 5.7 does not know it.
            if image != "mysql:5.7" {
                command.arg("--binlog-row-metadata=FULL");
            }
        } else {
            command.arg("--skip-log-bin");
        }
        command.args(options);
        checked_output(&mut command, "start API MySQL source")?;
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
            std::thread::sleep(Duration::from_millis(500));
        }
        Err("API MySQL source did not become ready within 120 seconds".to_owned())
    }

    fn stop(&self) -> Result<(), String> {
        checked_output(
            Command::new("docker").args(["stop", "--time", "0", &self.name]),
            "stop API MySQL source",
        )
        .map(|_| ())
    }

    fn dsn(&self) -> String {
        self.dsn_for("analytics")
    }

    fn dsn_for(&self, database: &str) -> String {
        format!(
            "mysql://pintail:pintail@{}:{}/{database}",
            dsn_host(&self.host),
            self.port,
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
                "--database=analytics",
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
async fn wizard_snapshot_query_reconcile_and_resync_happy_path() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
             CREATE TABLE events (\
               id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,\
               name VARCHAR(255) NULL,\
               updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)\
                 ON UPDATE CURRENT_TIMESTAMP(6)\
             ) ENGINE=InnoDB;\
             INSERT INTO events (name) VALUES ('launch'), ('land');",
        )
        .unwrap_or_else(|error| panic!("{error}"));

    let data = tempfile::tempdir().expect("API data directory");
    let state = pintail_api::ApiState::new(
        data.path(),
        data.path().join("pintail-meta.db"),
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state);
    let setup = json_response(
        request(
            &app,
            Method::POST,
            "/api/auth/setup",
            None,
            Some(json!({
                "email": "admin@example.com",
                "password": "correct horse battery"
            })),
        )
        .await,
    )
    .await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));

    let created = request(
        &app,
        Method::POST,
        "/api/databases",
        Some(&authorization),
        Some(json!({
            "name": "analytics",
            "dsn": mysql.dsn(),
            "mode": "polling",
            "include_tables": ["events"]
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = json_response(created).await;
    let database_id = created["id"].as_str().expect("database ID");

    assert_eq!(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/test"),
            Some(&authorization),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let probe = request(
        &app,
        Method::GET,
        &format!("/api/databases/{database_id}/probe"),
        Some(&authorization),
        None,
    )
    .await;
    assert_eq!(probe.status(), StatusCode::OK);
    assert_eq!(
        json_response(probe).await["capabilities"]["recommended_mode"],
        "polling"
    );

    let snapshot = request(
        &app,
        Method::POST,
        &format!("/api/databases/{database_id}/snapshot"),
        Some(&authorization),
        Some(json!({"force": false})),
    )
    .await;
    assert_eq!(snapshot.status(), StatusCode::ACCEPTED);
    let snapshot_run = json_response(snapshot).await["run_id"]
        .as_str()
        .expect("snapshot run")
        .to_owned();
    wait_for_run(
        &app,
        &authorization,
        database_id,
        &snapshot_run,
        "completed",
    )
    .await;
    assert_query_rows(
        &app,
        &authorization,
        database_id,
        json!([[1, "launch"], [2, "land"]]),
    )
    .await;

    mysql
        .query_batch(
            "DELETE FROM events WHERE id = 1;\
             UPDATE events SET name = 'touchdown' WHERE id = 2;\
             INSERT INTO events (name) VALUES ('orbit');",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let reconcile = request(
        &app,
        Method::POST,
        &format!("/api/databases/{database_id}/tables/events/reconcile"),
        Some(&authorization),
        None,
    )
    .await;
    assert_eq!(reconcile.status(), StatusCode::ACCEPTED);
    let reconcile = json_response(reconcile).await;
    assert_eq!(reconcile["table"], "events");
    let reconcile_run = reconcile["run_id"]
        .as_str()
        .expect("reconcile run")
        .to_owned();
    wait_for_run(
        &app,
        &authorization,
        database_id,
        &reconcile_run,
        "completed",
    )
    .await;
    assert_query_rows(
        &app,
        &authorization,
        database_id,
        json!([[2, "touchdown"], [3, "orbit"]]),
    )
    .await;

    mysql
        .query_batch("INSERT INTO events (name) VALUES ('return');")
        .unwrap_or_else(|error| panic!("{error}"));
    let resync = request(
        &app,
        Method::POST,
        &format!("/api/databases/{database_id}/tables/events/resync"),
        Some(&authorization),
        None,
    )
    .await;
    assert_eq!(resync.status(), StatusCode::ACCEPTED);
    let resync_run = json_response(resync).await["run_id"]
        .as_str()
        .expect("resync run")
        .to_owned();
    wait_for_run(&app, &authorization, database_id, &resync_run, "completed").await;
    assert_query_rows(
        &app,
        &authorization,
        database_id,
        json!([[2, "touchdown"], [3, "orbit"], [4, "return"]]),
    )
    .await;
}

/// A connection starts from the server's own settings, and starts from them
/// again each time the pool hands it out. A server sends `?` for what its
/// character set lacks - latin1 on `MySQL` 5.7 unless it is configured, and on
/// a later one when it is - and a `TIMESTAMP` in its own time zone, where a
/// change read from its log is in UTC.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and the mysql:5.7 and mysql:8.4 images"]
#[allow(clippy::too_many_lines)]
async fn a_mirror_is_the_same_whatever_the_servers_defaults_are() {
    const TABLES: usize = 12;
    let expected = json!([[
        "\u{65e5}\u{672c} \u{1f642}",
        "\u{3b2}eta",
        "ab",
        "2024-07-01 12:00:00"
    ]]);
    let mut wrong = Vec::new();
    // A copy for polling takes connections its probe has used.
    for (image, mode, options) in [
        ("mysql:5.7", "polling", &["--server-id=1"][..]),
        (
            "mysql:8.4",
            "polling",
            &["--character-set-server=latin1"][..],
        ),
        (
            "mysql:8.4",
            "cdc",
            &[
                "--character-set-server=latin1",
                "--default-time-zone=+05:30",
            ][..],
        ),
        (
            "mysql:8.4",
            "polling",
            &[
                "--character-set-server=latin1",
                "--default-time-zone=-05:00",
            ][..],
        ),
        // What each new session is told, and no reset one.
        (
            "mysql:8.4",
            "polling",
            &["--init-connect=SET time_zone='+05:30'"][..],
        ),
        (
            "mysql:8.4",
            "polling",
            &["--sql-mode=ANSI_QUOTES,PAD_CHAR_TO_FULL_LENGTH"][..],
        ),
    ] {
        let mysql = MysqlContainer::start_image(image, true, options)
            .unwrap_or_else(|error| panic!("{image}: {error}"));
        let mut sql = "SET time_zone = '+00:00', sql_mode = '';\
             CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';"
            .to_owned();
        for table in 0..TABLES {
            write!(
                sql,
                "CREATE TABLE labels_{table} (id INT PRIMARY KEY, label VARCHAR(40), \
                   kind ENUM('alpha','\u{3b2}eta'), code CHAR(5), \
                   updated_at TIMESTAMP NOT NULL DEFAULT '2024-07-01 12:00:00') \
                   DEFAULT CHARACTER SET utf8mb4;\
                 INSERT INTO labels_{table} VALUES \
                   (1,'\u{65e5}\u{672c} \u{1f642}','\u{3b2}eta','ab','2024-07-01 12:00:00');"
            )
            .expect("write to a string");
        }
        mysql
            .query_batch(&sql)
            .unwrap_or_else(|error| panic!("{image}: {error}"));
        let data = tempfile::tempdir().expect("API data directory");
        let metadata_path = data.path().join("pintail-meta.db");
        let state = pintail_api::ApiState::new(
            data.path(),
            &metadata_path,
            b"test-jwt-secret-with-enough-entropy",
            &"42".repeat(32),
        )
        .expect("configured API state");
        let app = pintail_api::router_with_state(state.clone());
        let post = |path: String, authorization: Option<String>, body: Value| {
            let app = app.clone();
            async move {
                json_response(
                    request(
                        &app,
                        Method::POST,
                        &path,
                        authorization.as_deref(),
                        Some(body),
                    )
                    .await,
                )
                .await
            }
        };
        let setup = post(
            "/api/auth/setup".to_owned(),
            None,
            json!({"email": "admin@example.com", "password": "correct horse battery"}),
        )
        .await;
        let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
        let created = post(
            "/api/databases".to_owned(),
            Some(authorization.clone()),
            json!({"name": "analytics", "dsn": mysql.dsn(), "mode": mode}),
        )
        .await;
        let database_id = created["id"].as_str().expect("database ID").to_owned();
        let probed = request(
            &app,
            Method::GET,
            &format!("/api/databases/{database_id}/probe"),
            Some(&authorization),
            None,
        )
        .await;
        assert_eq!(probed.status(), StatusCode::OK);
        let agrees = options[0].starts_with("--sql-mode");
        if !agrees {
            // An earlier release's copy, cut short with a chunk stored. What
            // it read in is not known here: the copy may not go on from it.
            let mut metadata = MetaStore::open(&metadata_path).expect("metadata");
            let (table, chunk) = ("labels_5", "chunk-00000000000000000000");
            metadata
                .upsert_snapshot_table(&database_id, table, Some("[\"id\"]"), Some("[\"id\"]"))
                .expect("the table");
            metadata
                .start_snapshot_chunk(&database_id, table, chunk, None, Some("[{\"int\":1}]"))
                .expect("a chunk");
            metadata
                .complete_snapshot_chunk(&database_id, table, chunk, 1)
                .expect("a stored chunk");
            // And a table the source has made since that release's probe: the
            // copy that starts again takes a position after its CREATE.
            mysql
                .query_batch(
                    "CREATE TABLE since LIKE labels_0; INSERT INTO since SELECT * FROM labels_0;",
                )
                .unwrap_or_else(|error| panic!("{image}: {error}"));
        }
        // The second copy meets connections and shapes the first one used.
        for force in [false, true] {
            let run = post(
                format!("/api/databases/{database_id}/snapshot"),
                Some(authorization.clone()),
                json!({"force": force}),
            )
            .await;
            let run = run["run_id"].as_str().expect("snapshot run").to_owned();
            wait_for_run(&app, &authorization, &database_id, &run, "completed").await;
            let mut copied = (0..TABLES)
                .map(|table| format!("labels_{table}"))
                .collect::<Vec<_>>();
            if !agrees {
                copied.push("since".to_owned());
            }
            for table in copied {
                let answer = post(
                    "/api/query".to_owned(),
                    Some(authorization.clone()),
                    json!({"db": database_id, "sql": format!("SELECT label, kind, code, updated_at FROM {table}"), "time_zone": "+00:00"}),
                )
                .await;
                if answer["rows"] != expected {
                    wrong.push(format!(
                        "{image} {options:?} {table} force {force}: {answer}"
                    ));
                }
            }
        }
        // And a change since, streamed or polled, beside the copied rows.
        mysql
            .query_batch(
                "SET time_zone = '+00:00', sql_mode = '';\
                 UPDATE labels_0 SET code = 'cd';\
                 INSERT INTO labels_1 SELECT 2, label, kind, code, updated_at FROM labels_2;\
                 INSERT INTO labels_3 SELECT 2, label, kind, code, updated_at FROM labels_2;",
            )
            .unwrap_or_else(|error| panic!("{image}: {error}"));
        // One table as an earlier release would have left its copy.
        let earlier = |sql: &str| {
            rusqlite::Connection::open(&metadata_path)
                .expect("metadata")
                .execute(sql, [])
                .expect(sql)
        };
        earlier("UPDATE tables SET copy_generation = 1 WHERE name = 'labels_2'");
        let (shutdown, _) = tokio::sync::broadcast::channel(1);
        let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
        let row = &expected[0];
        let mut changed = row.clone();
        changed[2] = json!("cd");
        let later = json!([[changed], [row, row], [row, row]]);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let mut answers = Vec::new();
            for table in [0, 1, 3] {
                let answer = post(
                    "/api/query".to_owned(),
                    Some(authorization.clone()),
                    json!({"db": database_id, "sql": format!("SELECT label, kind, code, updated_at FROM labels_{table}"), "time_zone": "+00:00"}),
                )
                .await;
                answers.push(answer["rows"].clone());
            }
            let answers = Value::Array(answers);
            if answers == later {
                break;
            }
            if tokio::time::Instant::now() > deadline {
                wrong.push(format!("{image} {options:?} {mode} afterwards: {answers}"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        shutdown.send(()).expect("stop the supervisor");
        tokio::time::timeout(Duration::from_secs(30), supervisor)
            .await
            .expect("supervisor shutdown timeout")
            .expect("supervisor task");
        if mode == "polling" {
            // The cursor is left where an earlier release would read it right.
            let state = MetaStore::open(&metadata_path)
                .expect("metadata")
                .poll_state(&database_id, "labels_1")
                .expect("poll state")
                .expect("polled");
            assert_eq!(state.cursor_json.is_some(), agrees, "{image} {options:?}");
        } else {
            // The advice is about the copy that was made: another way to the
            // source does not take it back.
            for another_dsn in [false, true] {
                if another_dsn {
                    let updated = request(
                        &app,
                        Method::PUT,
                        &format!("/api/databases/{database_id}"),
                        Some(&authorization),
                        Some(json!({"name": "analytics", "dsn": mysql.dsn(), "mode": mode})),
                    )
                    .await;
                    assert_eq!(updated.status(), StatusCode::OK);
                }
                let status = json_response(
                    request(
                        &app,
                        Method::GET,
                        &format!("/api/databases/{database_id}/snapshot/status"),
                        Some(&authorization),
                        None,
                    )
                    .await,
                )
                .await;
                let advised = status["tables"]
                    .as_array()
                    .expect("tables")
                    .iter()
                    .filter(|table| !table["resync_advised"].is_null())
                    .map(|table| table["name"].clone())
                    .collect::<Vec<_>>();
                assert_eq!(advised, ["labels_2"], "{status}");
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// A snapshot asked of a database that already replicates copies only the
/// tables whose copy never reached its end - the shape a restart leaves -
/// and keeps every other table live; asked again with nothing to copy, it
/// completes without touching the source.
/// A text column added without a character set right after a database's
/// first copy is taken in place: the copy records its tables' first
/// generations and their defaults before it hands them to the stream, so the
/// statement past the copy is judged, not copied again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_text_column_added_after_the_first_copy_is_not_copied_again() {
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
             CREATE TABLE notes (id BIGINT UNSIGNED NOT NULL PRIMARY KEY, \
               body VARCHAR(255) NULL) ENGINE=InnoDB;\
             INSERT INTO notes VALUES (1, 'first');",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json_response(
        request(
            &app,
            Method::POST,
            "/api/auth/setup",
            None,
            Some(json!({"email": "admin@example.com", "password": "correct horse battery"})),
        )
        .await,
    )
    .await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let created = json_response(
        request(
            &app,
            Method::POST,
            "/api/databases",
            Some(&authorization),
            Some(json!({"name": "analytics", "dsn": mysql.dsn(), "mode": "cdc"})),
        )
        .await,
    )
    .await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    request(
        &app,
        Method::GET,
        &format!("/api/databases/{database_id}/probe"),
        Some(&authorization),
        None,
    )
    .await;
    let snapshot = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/snapshot"),
            Some(&authorization),
            Some(json!({"force": false})),
        )
        .await,
    )
    .await;
    let run = snapshot["run_id"]
        .as_str()
        .expect("snapshot run")
        .to_owned();
    wait_for_run(&app, &authorization, &database_id, &run, "completed").await;
    wait_for_database_state(data.path(), &database_id, "streaming").await;
    mysql
        .query_batch(
            "ALTER TABLE notes ADD COLUMN tag VARCHAR(20) NULL;\
             INSERT INTO notes VALUES (2, 'second', 'kept');",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    let mut outcome = String::new();
    for _ in 0..600 {
        let notes = metadata
            .tables(&database_id)
            .expect("tables")
            .into_iter()
            .find(|table| table.name == "notes")
            .expect("notes");
        let added = metadata
            .schema_history(&database_id, "notes")
            .expect("history")
            .last()
            .is_some_and(|generation| generation.columns_json.contains("\"tag\""));
        if notes.state != "streaming" {
            outcome = format!("{}: {}", notes.state, notes.last_error.unwrap_or_default());
            break;
        }
        if added {
            outcome = "in place".to_owned();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    shutdown.send(()).expect("stop");
    let _ = tokio::time::timeout(Duration::from_secs(30), supervisor).await;
    assert_eq!(
        outcome, "in place",
        "the ADD after the first copy was copied again"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_snapshot_on_a_live_database_copies_only_the_incomplete_table() {
    copies_only_the_incomplete_table("polling", "polling").await;
}

/// The same under change capture, where the stream will never say which rows
/// went with a parent that was deleted before the copy.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_partial_snapshot_under_change_capture_leaves_children_owed_a_sweep() {
    copies_only_the_incomplete_table("cdc", "streaming").await;
}

#[allow(clippy::too_many_lines)]
async fn copies_only_the_incomplete_table(mode: &str, live: &str) {
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
             CREATE TABLE events (id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, \
               name VARCHAR(255) NULL) ENGINE=InnoDB;\
             CREATE TABLE notes (id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, \
               body VARCHAR(255) NULL) ENGINE=InnoDB;\
             CREATE TABLE note_tags (id BIGINT UNSIGNED PRIMARY KEY, note BIGINT UNSIGNED, \
               FOREIGN KEY (note) REFERENCES notes(id) ON DELETE CASCADE) ENGINE=InnoDB;\
             INSERT INTO events (name) VALUES ('launch'), ('land');\
             INSERT INTO notes (body) VALUES ('first');",
        )
        .unwrap_or_else(|error| panic!("{error}"));

    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let restarted = state;
    let setup = json_response(
        request(
            &app,
            Method::POST,
            "/api/auth/setup",
            None,
            Some(json!({"email": "admin@example.com", "password": "correct horse battery"})),
        )
        .await,
    )
    .await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let created = json_response(
        request(
            &app,
            Method::POST,
            "/api/databases",
            Some(&authorization),
            Some(json!({"name": "analytics", "dsn": mysql.dsn(), "mode": mode})),
        )
        .await,
    )
    .await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    assert_eq!(
        request(
            &app,
            Method::GET,
            &format!("/api/databases/{database_id}/probe"),
            Some(&authorization),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let snapshot = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/snapshot"),
            Some(&authorization),
            Some(json!({"force": false})),
        )
        .await,
    )
    .await;
    let run = snapshot["run_id"]
        .as_str()
        .expect("snapshot run")
        .to_owned();
    wait_for_run(&app, &authorization, &database_id, &run, "completed").await;
    wait_for_database_state(data.path(), &database_id, live).await;

    // One table is owed a copy and still has the chunks of the last one, with
    // the source moving on meanwhile: those chunks are of an earlier position.
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .mark_table_needs_resync(&database_id, "notes", "its copy was cut short")
        .expect("an incomplete copy");
    mysql
        .query_batch(
            "ALTER TABLE notes ADD COLUMN mark INT NULL;\
             UPDATE notes SET body = 'edited', mark = 3;\
             INSERT INTO notes (body, mark) VALUES ('second', 4);",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    // Away for the copy's probe only. Under change capture the stream follows
    // the name instead.
    let away = |from: &str, to: &str| {
        if mode == "polling" {
            mysql
                .query_batch(&format!("RENAME TABLE {from} TO {to};"))
                .unwrap_or_else(|error| panic!("{error}"));
        }
    };
    away("events", "events_away");
    // It keeps the mode it runs in, though the source supports the other.
    let set_mode = |mode: &str| {
        MetaStore::open(&metadata_path)
            .expect("metadata")
            .set_database_mode(&database_id, mode, "2026-07-30T00:00:00Z")
            .expect("mode");
    };
    set_mode("auto");
    let partial = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/snapshot"),
            Some(&authorization),
            Some(json!({"force": false})),
        )
        .await,
    )
    .await;
    let partial_run = partial["run_id"].as_str().expect("partial run").to_owned();
    wait_for_run(
        &app,
        &authorization,
        &database_id,
        &partial_run,
        "completed",
    )
    .await;
    set_mode(mode);
    // A whole table that the copy's probe missed is not given up for it.
    away("events_away", "events");
    if mode == "polling" {
        // And it is still followed, though no probe has been taken since.
        let probe = MetaStore::open(&metadata_path)
            .expect("metadata")
            .database(&database_id)
            .expect("read")
            .and_then(|database| database.probe_json)
            .expect("a probe");
        assert!(probe.contains("\"events\""), "{probe}");
        assert!(probe.contains("\"mark\""), "and it is the fresh one");
    }
    let activity = json_response(
        request(
            &app,
            Method::GET,
            &format!("/api/activity?db={database_id}&limit=100"),
            Some(&authorization),
            None,
        )
        .await,
    )
    .await;
    let partial_rows = activity
        .as_array()
        .expect("activity")
        .iter()
        .find(|entry| entry["id"] == partial_run)
        .expect("partial run entry")["rows"]
        .as_u64()
        .expect("rows");
    assert_eq!(
        partial_rows, 2,
        "only notes was copied, and with the new row"
    );
    let notes = json_response(
        request(
            &app,
            Method::POST,
            "/api/query",
            Some(&authorization),
            Some(json!({"db": database_id, "sql": "SELECT body, mark FROM notes ORDER BY id"})),
        )
        .await,
    )
    .await;
    assert_eq!(
        notes["rows"],
        json!([["edited", 3], ["second", 4]]),
        "{notes}"
    );
    let tables = MetaStore::open(&metadata_path)
        .expect("metadata")
        .tables(&database_id)
        .expect("tables")
        .into_iter()
        .map(|table| (table.name, table.state, table.copy_complete))
        .collect::<Vec<_>>();
    assert_eq!(
        tables,
        vec![
            ("events".to_owned(), live.to_owned(), true),
            ("note_tags".to_owned(), live.to_owned(), true),
            ("notes".to_owned(), live.to_owned(), true),
        ]
    );

    let owed = MetaStore::open(&metadata_path)
        .expect("metadata")
        .tables_awaiting_cascade(&database_id)
        .expect("queues")
        .into_iter()
        .collect::<Vec<_>>();
    let children: &[&str] = if mode == "cdc" { &["note_tags"] } else { &[] };
    assert_eq!(owed, children);

    // Nothing left to copy: the run completes with no rows and no source read.
    let nothing = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/snapshot"),
            Some(&authorization),
            Some(json!({"force": false})),
        )
        .await,
    )
    .await;
    let nothing_run = nothing["run_id"].as_str().expect("run").to_owned();
    wait_for_run(
        &app,
        &authorization,
        &database_id,
        &nothing_run,
        "completed",
    )
    .await;
    let activity = json_response(
        request(
            &app,
            Method::GET,
            &format!("/api/activity?db={database_id}&limit=100"),
            Some(&authorization),
            None,
        )
        .await,
    )
    .await;
    let nothing_rows = activity
        .as_array()
        .expect("activity")
        .iter()
        .find(|entry| entry["id"] == nothing_run)
        .expect("run entry")["rows"]
        .as_u64()
        .expect("rows");
    assert_eq!(nothing_rows, 0);

    // Rows a poll or a reconcile wrote carry versions above a copy's. A forced
    // copy that failed before it had emptied the stores leaves them, and the
    // next copy must not go underneath, even one that nobody forced.
    mysql
        .query_batch("UPDATE notes SET body = 'polled' WHERE id = 1;")
        .unwrap_or_else(|error| panic!("{error}"));
    let run = |path: &'static str, body: Option<serde_json::Value>| {
        let uri = format!("/api/databases/{database_id}{path}");
        let (app, authorization, database_id) = (&app, &authorization, &database_id);
        async move {
            let answer = request(app, Method::POST, &uri, Some(authorization), body).await;
            assert_eq!(answer.status(), StatusCode::ACCEPTED);
            let run = json_response(answer).await["run_id"]
                .as_str()
                .expect("run")
                .to_owned();
            wait_for_run(app, authorization, database_id, &run, "completed").await;
        }
    };
    run("/tables/notes/reconcile", None).await;
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    let now = "2026-07-30T00:00:00Z";
    metadata
        .begin_resnapshot(&database_id, None, now)
        .expect("a forced copy begins");
    metadata
        .fail_database_job(&database_id, "it failed", now)
        .expect("and fails");
    mysql
        .query_batch("DELETE FROM notes WHERE id = 1;")
        .unwrap_or_else(|error| panic!("{error}"));
    run("/snapshot", Some(json!({"force": false}))).await;
    let notes = json_response(
        request(
            &app,
            Method::POST,
            "/api/query",
            Some(&authorization),
            Some(json!({"db": database_id, "sql": "SELECT body FROM notes ORDER BY id"})),
        )
        .await,
    )
    .await;
    assert_eq!(notes["rows"], json!([["second"]]), "{notes}");

    // A restart while a full copy has its position and all but one table. The
    // stored probe can be older than that copy, so it starts over.
    mysql
        .query_batch(
            "ALTER TABLE events ADD COLUMN place VARCHAR(16) NULL; UPDATE events SET place = 'pad';",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let position = metadata
        .snapshot_checkpoint(&database_id)
        .expect("read")
        .expect("a position");
    metadata
        .begin_resnapshot(&database_id, None, now)
        .expect("begin");
    metadata
        .insert_snapshot_checkpoint_if_absent(
            &database_id,
            &position.kind,
            position.gtid_set.as_deref(),
            position.binlog_file.as_deref(),
            position.binlog_pos,
            now,
        )
        .expect("position");
    metadata
        .complete_snapshot_table(&database_id, "events")
        .expect("whole");
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(restarted, shutdown.subscribe());
    let sql = json!({"db": database_id, "sql": "SELECT DISTINCT place FROM events"});
    let mut places = json!(null);
    for _ in 0..600 {
        let uri = "/api/query";
        let answer = request(
            &app,
            Method::POST,
            uri,
            Some(&authorization),
            Some(sql.clone()),
        )
        .await;
        places = json_response(answer).await["rows"].clone();
        let tables = metadata.tables(&database_id).expect("tables");
        if tables.iter().all(|table| table.copy_complete) && places == json!([["pad"]]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    shutdown.send(()).expect("stop");
    let _ = supervisor.await;
    assert_eq!(places, json!([["pad"]]), "copied with the source's columns");
}

/// A resume to `auto` clears the mode a database ran in until its next good
/// cycle. A parent table copied in between leaves its children owed all the
/// same: a key that moved behind the copy is in no change the stream applies.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_parent_copied_right_after_a_resume_to_auto_leaves_its_children_owed() {
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
             CREATE TABLE baskets (id BIGINT UNSIGNED PRIMARY KEY) ENGINE=InnoDB;\
             CREATE TABLE tags (basket BIGINT UNSIGNED, n INT, PRIMARY KEY (basket, n), \
               FOREIGN KEY (basket) REFERENCES baskets(id) ON UPDATE CASCADE) ENGINE=InnoDB;\
             INSERT INTO baskets VALUES (1), (2); INSERT INTO tags VALUES (1, 1), (2, 1);",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json!({"email": "admin@example.com", "password": "correct horse battery"});
    let setup = request(&app, Method::POST, "/api/auth/setup", None, Some(setup)).await;
    let setup = json_response(setup).await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let send = |method: Method, path: String, body: Option<Value>| {
        let (app, authorization) = (&app, &authorization);
        async move {
            let answer = request(app, method, &path, Some(authorization), body).await;
            assert!(answer.status().is_success(), "{path}: {}", answer.status());
            json_response(answer).await
        }
    };
    let body = json!({"name": "analytics", "dsn": mysql.dsn(), "mode": "auto"});
    let created = send(Method::POST, "/api/databases".to_owned(), Some(body)).await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    let path = format!("/api/databases/{database_id}");
    send(Method::GET, format!("{path}/probe"), None).await;
    let body = json!({"force": false});
    let run = send(Method::POST, format!("{path}/snapshot"), Some(body)).await;
    let run = run["run_id"].as_str().expect("run");
    wait_for_run(&app, &authorization, &database_id, run, "completed").await;
    wait_for_database_state(data.path(), &database_id, "streaming").await;

    // No supervisor runs yet, so no cycle comes between these.
    for mode in ["paused", "auto"] {
        let body = json!({"mode": mode});
        send(Method::POST, format!("{path}/mode"), Some(body)).await;
    }
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    let database = metadata.database(&database_id).expect("read");
    assert_eq!(database.expect("database").effective_mode, None);
    mysql
        .query_batch("UPDATE baskets SET id = 5 WHERE id = 2;")
        .unwrap_or_else(|error| panic!("{error}"));
    let run = send(Method::POST, format!("{path}/tables/baskets/resync"), None).await;
    let run = run["run_id"].as_str().expect("run");
    wait_for_run(&app, &authorization, &database_id, run, "completed").await;
    let owed = metadata.tables_awaiting_cascade(&database_id);
    assert!(owed.expect("queues").contains("tags"), "owed a compare");

    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    let moved = json!([["1"], ["5"]]);
    let mut baskets = json!(null);
    for _ in 0..600 {
        let sql = "SELECT CAST(basket AS CHAR) FROM tags ORDER BY basket";
        let body = json!({"db": database_id, "sql": sql});
        let answer = send(Method::POST, "/api/query".to_owned(), Some(body));
        baskets = answer.await["rows"].clone();
        if baskets == moved {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    shutdown.send(()).expect("stop");
    let _ = supervisor.await;
    assert_eq!(baskets, moved, "the row under its new key");
}

/// The copy of a table fails twice, so the next one waits half a minute. The
/// table is dropped and made again meanwhile, and the stream's own copy of the
/// new one fails too: that one is made again at the next cycle, as the first
/// failure of a new table is. Without the global read lock, which a table in
/// use keeps from being taken, no copy of a table without a key is made.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)] // one course of events
async fn a_table_made_again_does_not_wait_for_the_copies_of_the_one_before() {
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    let source = |sql: &str| {
        mysql
            .query_batch(sql)
            .unwrap_or_else(|error| panic!("{error}"));
    };
    source(
        "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
         GRANT ALL ON *.* TO 'pintail'@'%';\
         CREATE TABLE audit (n INT) ENGINE=InnoDB; INSERT INTO audit VALUES (1);\
         CREATE TABLE baskets (id INT PRIMARY KEY) ENGINE=InnoDB;\
         CREATE DATABASE elsewhere; CREATE TABLE elsewhere.held (id INT PRIMARY KEY);",
    );
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json!({"email": "admin@example.com", "password": "correct horse battery"});
    let setup = request(&app, Method::POST, "/api/auth/setup", None, Some(setup)).await;
    let setup = json_response(setup).await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let send = |method: Method, path: String, body: Option<Value>| {
        let (app, authorization) = (&app, &authorization);
        async move {
            let answer = request(app, method, &path, Some(authorization), body).await;
            assert!(answer.status().is_success(), "{path}: {}", answer.status());
            json_response(answer).await
        }
    };
    let body = json!({"name": "analytics", "dsn": mysql.dsn(), "mode": "cdc"});
    let created = send(Method::POST, "/api/databases".to_owned(), Some(body)).await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    let path = format!("/api/databases/{database_id}");
    send(Method::GET, format!("{path}/probe"), None).await;
    let body = json!({"force": false});
    let run = send(Method::POST, format!("{path}/snapshot"), Some(body)).await;
    let run = run["run_id"].as_str().expect("run");
    wait_for_run(&app, &authorization, &database_id, run, "completed").await;

    let mut holder = pool.get_conn().await.expect("holder");
    holder
        .query_drop("LOCK TABLES elsewhere.held READ")
        .await
        .expect("hold");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .fail_table_copy(&database_id, "audit", "cut short", true)
        .expect("owed a copy");
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    let failures = || {
        let runs = metadata.sync_runs(Some(&database_id), 100).expect("runs");
        runs.iter()
            .filter(|run| run.table_name.as_deref() == Some("audit") && run.status == "error")
            .count()
    };
    let audit = || {
        let mut tables = metadata.tables(&database_id).expect("tables").into_iter();
        tables.find(|table| table.name == "audit")
    };
    for _ in 0..600 {
        if failures() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(failures(), 2);
    source("DROP TABLE audit; CREATE TABLE audit (n INT, v INT); INSERT INTO audit VALUES (2, 7);");
    let refused = || {
        audit().is_some_and(|table| {
            table
                .last_error
                .is_some_and(|error| error.starts_with("its first copy failed"))
        })
    };
    for _ in 0..200 {
        if refused() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(refused(), "{:?}", audit());
    holder.query_drop("UNLOCK TABLES").await.expect("let go");
    for _ in 0..130 {
        if audit().is_some_and(|table| table.copy_complete) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        audit().is_some_and(|table| table.copy_complete),
        "{:?}",
        audit()
    );
    shutdown.send(()).expect("stop");
    let _ = supervisor.await;
    drop(holder);
    pool.disconnect().await.expect("disconnect");
}

/// The source alters a table between a copy's probe and the copy. The copy is
/// refused, and made again at once from what the table is by then: neither a
/// resync nor a full copy ends with the table refusing queries.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_table_changed_since_a_copys_probe_is_copied_again_at_once() {
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT ALL ON *.* TO 'pintail'@'%';\
             CREATE TABLE baskets (id INT PRIMARY KEY) ENGINE=InnoDB;\
             INSERT INTO baskets VALUES (1);\
             CREATE DATABASE elsewhere; CREATE TABLE elsewhere.held (id INT PRIMARY KEY);",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("DSN"));
    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state);
    let setup = json!({"email": "admin@example.com", "password": "correct horse battery"});
    let setup = request(&app, Method::POST, "/api/auth/setup", None, Some(setup)).await;
    let setup = json_response(setup).await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let send = |method: Method, path: String, body: Option<Value>| {
        let (app, authorization) = (&app, &authorization);
        async move {
            let answer = request(app, method, &path, Some(authorization), body).await;
            assert!(answer.status().is_success(), "{path}: {}", answer.status());
            json_response(answer).await
        }
    };
    let body = json!({"name": "analytics", "dsn": mysql.dsn(), "mode": "cdc"});
    let created = send(Method::POST, "/api/databases".to_owned(), Some(body)).await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    let path = format!("/api/databases/{database_id}");
    send(Method::GET, format!("{path}/probe"), None).await;
    let body = json!({"force": false});
    let run = send(Method::POST, format!("{path}/snapshot"), Some(body)).await;
    let run = run["run_id"].as_str().expect("run");
    wait_for_run(&app, &authorization, &database_id, run, "completed").await;
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    let stored = || {
        let database = metadata.database(&database_id).expect("read");
        database.and_then(|database| database.probe_json)
    };

    for (index, (what, body)) in [
        ("/tables/baskets/resync", None),
        ("/snapshot", Some(json!({"force": true}))),
    ]
    .into_iter()
    .enumerate()
    {
        // A table in use makes a copy wait before it takes its position.
        let mut holder = pool.get_conn().await.expect("holder");
        holder
            .query_drop("LOCK TABLES elsewhere.held READ")
            .await
            .expect("hold");
        let before = stored();
        let run = send(Method::POST, format!("{path}{what}"), body).await;
        while stored() == before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut writer = pool.get_conn().await.expect("writer");
        writer
            .query_drop(format!(
                "ALTER TABLE baskets ADD COLUMN c{index} INT DEFAULT 7"
            ))
            .await
            .expect("alter");
        holder.query_drop("UNLOCK TABLES").await.expect("let go");
        let run = run["run_id"].as_str().expect("run");
        wait_for_run(&app, &authorization, &database_id, run, "completed").await;
        let sql = format!("SELECT id, c{index} FROM baskets");
        let body = json!({"db": database_id, "sql": sql});
        let answer = send(Method::POST, "/api/query".to_owned(), Some(body)).await;
        assert_eq!(answer["rows"], json!([[1, 7]]), "{what}: {answer}");
    }
    pool.disconnect().await.expect("disconnect");
}

/// A table a full copy did not find at the source is retired. It is back with
/// nothing in the log that says so: a resync of it, and a full copy, follow it
/// again, and do not only show it as streaming.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
async fn a_retired_table_that_is_copied_again_is_followed_again() {
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    let source = |sql: &str| {
        mysql
            .query_batch(sql)
            .unwrap_or_else(|error| panic!("{error}"));
    };
    source(
        "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
         GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
         CREATE TABLE baskets (id INT PRIMARY KEY) ENGINE=InnoDB;\
         CREATE TABLE coupons (id INT PRIMARY KEY) ENGINE=InnoDB;\
         CREATE TABLE stays (id INT PRIMARY KEY) ENGINE=InnoDB;\
         INSERT INTO baskets VALUES (1); INSERT INTO coupons VALUES (1);",
    );
    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json!({"email": "admin@example.com", "password": "correct horse battery"});
    let setup = request(&app, Method::POST, "/api/auth/setup", None, Some(setup)).await;
    let setup = json_response(setup).await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let send = |method: Method, path: String, body: Option<Value>| {
        let (app, authorization) = (&app, &authorization);
        async move {
            let answer = request(app, method, &path, Some(authorization), body).await;
            assert!(answer.status().is_success(), "{path}: {}", answer.status());
            json_response(answer).await
        }
    };
    let body = json!({"name": "analytics", "dsn": mysql.dsn(), "mode": "cdc"});
    let created = send(Method::POST, "/api/databases".to_owned(), Some(body)).await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    let path = format!("/api/databases/{database_id}");
    send(Method::GET, format!("{path}/probe"), None).await;
    let copy = |what: &'static str, body: Option<Value>| {
        let (send, path, database_id) = (&send, &path, &database_id);
        let (app, authorization) = (&app, &authorization);
        async move {
            let run = send(Method::POST, format!("{path}{what}"), body).await;
            let run = run["run_id"].as_str().expect("run");
            wait_for_run(app, authorization, database_id, run, "completed").await;
        }
    };
    copy("/snapshot", Some(json!({"force": false}))).await;
    wait_for_database_state(data.path(), &database_id, "streaming").await;
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    let retired = || {
        let tables = metadata.tables(&database_id).expect("tables").into_iter();
        tables
            .filter(|table| table.orphaned_at.is_some())
            .map(|table| table.name)
            .collect::<Vec<_>>()
    };

    source(
        "SET sql_log_bin = 0; CREATE DATABASE elsewhere;\
         RENAME TABLE baskets TO elsewhere.baskets, coupons TO elsewhere.coupons;",
    );
    copy("/snapshot", Some(json!({"force": true}))).await;
    assert_eq!(retired(), ["baskets", "coupons"]);
    source("SET sql_log_bin = 0; RENAME TABLE elsewhere.baskets TO analytics.baskets;");
    copy("/tables/baskets/resync", None).await;
    assert_eq!(retired(), ["coupons"], "a resync");

    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    let reaches = |table: &'static str, expected: Value| {
        let (send, database_id) = (&send, &database_id);
        async move {
            let mut rows = json!(null);
            for _ in 0..400 {
                let sql = format!("SELECT id FROM {table} ORDER BY id");
                let body = json!({"db": database_id, "sql": sql});
                rows =
                    send(Method::POST, "/api/query".to_owned(), Some(body)).await["rows"].clone();
                if rows == expected {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("{table} holds {rows}, not {expected}");
        }
    };
    source("INSERT INTO baskets VALUES (2);");
    reaches("baskets", json!([[1], [2]])).await;

    source("SET sql_log_bin = 0; RENAME TABLE elsewhere.coupons TO analytics.coupons;");
    copy("/snapshot", Some(json!({"force": true}))).await;
    assert!(retired().is_empty(), "a full copy");
    source("INSERT INTO coupons VALUES (2);");
    reaches("coupons", json!([[1], [2]])).await;
    shutdown.send(()).expect("stop");
    let _ = supervisor.await;
}

/// A table converted to another character set in a way that its recorded
/// schema does not know, as under an old release or here past the binary log,
/// has new text stored garbled. The table status names it and its columns, and
/// no table that the stream converted itself, until a resync puts it right.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_table_read_in_the_character_set_it_had_is_named_until_it_is_resynced() {
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    let source = |sql: &str| {
        mysql
            .query_batch(&format!("SET NAMES utf8mb4; {sql}"))
            .unwrap_or_else(|error| panic!("{error}"));
    };
    let table = |name: &str| {
        format!(
            "CREATE TABLE {name} (id INT PRIMARY KEY, body VARCHAR(20), \
               fixed VARCHAR(20) CHARACTER SET ascii) CHARACTER SET latin1;\
             INSERT INTO {name} VALUES (1, 'caf\u{e9}', 'a');"
        )
    };
    source(&format!(
        "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
         GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
         {}{}{}{}",
        table("past_the_log"),
        table("past_and_back"),
        table("in_the_log"),
        table("left_alone"),
    ));
    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json!({"email": "admin@example.com", "password": "correct horse battery"});
    let setup = request(&app, Method::POST, "/api/auth/setup", None, Some(setup)).await;
    let setup = json_response(setup).await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let send = |method: Method, path: String, body: Option<Value>| {
        let (app, authorization) = (&app, &authorization);
        async move {
            let answer = request(app, method, &path, Some(authorization), body).await;
            assert!(answer.status().is_success(), "{path}: {}", answer.status());
            json_response(answer).await
        }
    };
    let body = json!({"name": "analytics", "dsn": mysql.dsn(), "mode": "cdc"});
    let created = send(Method::POST, "/api/databases".to_owned(), Some(body)).await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    let path = format!("/api/databases/{database_id}");
    send(Method::GET, format!("{path}/probe"), None).await;
    let copy = |what: &'static str, body: Option<Value>| {
        let (send, path, database_id) = (&send, &path, &database_id);
        let (app, authorization) = (&app, &authorization);
        async move {
            let run = send(Method::POST, format!("{path}{what}"), body).await;
            let run = run["run_id"].as_str().expect("run");
            wait_for_run(app, authorization, database_id, run, "completed").await;
        }
    };
    copy("/snapshot", Some(json!({"force": false}))).await;
    wait_for_database_state(data.path(), &database_id, "streaming").await;
    // One conversion the log has, still to be read when the source is asked.
    source(
        "SET sql_log_bin = 0; ALTER TABLE past_the_log CONVERT TO CHARACTER SET utf8mb4;\
         ALTER TABLE past_and_back CONVERT TO CHARACTER SET utf8mb4;\
         SET sql_log_bin = 1; ALTER TABLE in_the_log CONVERT TO CHARACTER SET utf8mb4;\
         INSERT INTO past_the_log VALUES (2, 'caf\u{e9}', 'a');\
         INSERT INTO in_the_log VALUES (2, 'caf\u{e9}', 'a');\
         INSERT INTO left_alone VALUES (2, 'caf\u{e9}', 'a');",
    );
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    let advice = || {
        let (send, path) = (&send, &path);
        async move {
            let status = send(Method::GET, format!("{path}/snapshot/status"), None).await;
            let tables = status["tables"].as_array().expect("tables").iter();
            tables
                .filter(|table| !table["resync_advised"].is_null())
                .map(|table| (table["name"].clone(), table["resync_advised"].clone()))
                .collect::<Vec<_>>()
        }
    };
    let garbled = json!({
        "reason": "streamed_in_another_character_set",
        "columns": [{"name": "body", "defect": "streamed_in_other_charset"}],
    });
    let text = |table: &'static str, id: u32| {
        let (send, database_id) = (&send, &database_id);
        async move {
            let sql = format!("SELECT body FROM {table} WHERE id = {id}");
            let body = json!({"db": database_id, "sql": sql});
            send(Method::POST, "/api/query".to_owned(), Some(body)).await["rows"][0][0].clone()
        }
    };
    let mut named = Vec::new();
    for _ in 0..600 {
        named = advice().await;
        if !named.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let past_the_log = (json!("past_the_log"), garbled.clone());
    assert_eq!(
        named,
        [(json!("past_and_back"), garbled), past_the_log.clone()]
    );
    assert_ne!(text("past_the_log", 2).await, json!("caf\u{e9}"));
    for table in ["in_the_log", "left_alone"] {
        assert_eq!(text(table, 2).await, json!("caf\u{e9}"), "{table}");
    }

    // A copy of a table that is by then as its recorded schema has it records
    // no other, and puts it right all the same.
    source("SET sql_log_bin = 0; ALTER TABLE past_and_back CONVERT TO CHARACTER SET latin1;");
    copy("/tables/past_and_back/resync", None).await;
    assert_eq!(advice().await, [past_the_log]);
    copy("/tables/past_the_log/resync", None).await;
    assert!(advice().await.is_empty(), "after its resync");
    source("INSERT INTO past_the_log VALUES (3, 'caf\u{e9}', 'a');");
    let mut read = json!(null);
    for _ in 0..200 {
        read = text("past_the_log", 3).await;
        if !read.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(read, json!("caf\u{e9}"));
    assert_eq!(text("past_the_log", 2).await, json!("caf\u{e9}"));
    shutdown.send(()).expect("stop");
    let _ = supervisor.await;
}

/// The upstream-tables view names a table the catalog lost as missing and
/// one outside the include list as not included; adding the latter copies
/// both, the supervisor repairs a lost row on its own, and a table the
/// source drops reads as dropped upstream.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn upstream_tables_report_drift_and_add_tables_to_the_mirror() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
             CREATE TABLE events (id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, \
               name VARCHAR(255) NULL) ENGINE=InnoDB;\
             CREATE TABLE notes (id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, \
               body VARCHAR(255) NULL) ENGINE=InnoDB;\
             CREATE TABLE extras (id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, \
               label VARCHAR(255) NULL) ENGINE=InnoDB;\
             INSERT INTO events (name) VALUES ('launch'), ('land');\
             INSERT INTO notes (body) VALUES ('first');\
             INSERT INTO extras (label) VALUES ('one'), ('two'), ('three');",
        )
        .unwrap_or_else(|error| panic!("{error}"));

    let data = tempfile::tempdir().expect("API data directory");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json_response(
        request(
            &app,
            Method::POST,
            "/api/auth/setup",
            None,
            Some(json!({"email": "admin@example.com", "password": "correct horse battery"})),
        )
        .await,
    )
    .await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let created = json_response(
        request(
            &app,
            Method::POST,
            "/api/databases",
            Some(&authorization),
            Some(json!({
                "name": "analytics",
                "dsn": mysql.dsn(),
                "mode": "polling",
                "include_tables": ["events", "notes"],
            })),
        )
        .await,
    )
    .await;
    let database_id = created["id"].as_str().expect("database ID").to_owned();
    assert_eq!(
        request(
            &app,
            Method::GET,
            &format!("/api/databases/{database_id}/probe"),
            Some(&authorization),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let snapshot = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/snapshot"),
            Some(&authorization),
            Some(json!({"force": false})),
        )
        .await,
    )
    .await;
    let run = snapshot["run_id"].as_str().expect("run").to_owned();
    wait_for_run(&app, &authorization, &database_id, &run, "completed").await;
    wait_for_database_state(data.path(), &database_id, "polling").await;

    let uri = format!("/api/databases/{database_id}/upstream-tables");
    let statuses = |view: &Value| {
        view["tables"]
            .as_array()
            .expect("tables")
            .iter()
            .map(|table| {
                (
                    table["name"].as_str().expect("name").to_owned(),
                    table["status"].as_str().expect("status").to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let pair = |name: &str, status: &str| (name.to_owned(), status.to_owned());
    let view =
        json_response(request(&app, Method::GET, &uri, Some(&authorization), None).await).await;
    assert_eq!(
        statuses(&view),
        vec![
            pair("events", "mirrored"),
            pair("extras", "not-included"),
            pair("notes", "mirrored"),
        ]
    );
    assert_eq!(view["include_all"], false);
    assert!(view["tables"][1]["estimated_rows"].is_u64());

    // A catalog that lost an included table's row.
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .remove_table(&database_id, "notes")
        .expect("catalog row removed");
    let view =
        json_response(request(&app, Method::GET, &uri, Some(&authorization), None).await).await;
    assert_eq!(statuses(&view)[2], pair("notes", "missing"));
    assert_eq!(view["counts"]["missing"], 1);

    let unknown = request(
        &app,
        Method::POST,
        &uri,
        Some(&authorization),
        Some(json!({"tables": ["no_such_table"]})),
    )
    .await;
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

    let added = request(
        &app,
        Method::POST,
        &uri,
        Some(&authorization),
        Some(json!({"tables": ["EXTRAS"]})),
    )
    .await;
    assert_eq!(added.status(), StatusCode::ACCEPTED);
    let added = json_response(added).await;
    assert_eq!(added["added_to_include"], json!(["extras"]));
    let added_run = added["run_id"].as_str().expect("added run").to_owned();
    wait_for_run(&app, &authorization, &database_id, &added_run, "completed").await;
    let view =
        json_response(request(&app, Method::GET, &uri, Some(&authorization), None).await).await;
    assert_eq!(
        statuses(&view),
        vec![
            pair("events", "mirrored"),
            pair("extras", "mirrored"),
            pair("notes", "mirrored"),
        ],
        "the snapshot copied the added table and the missing one"
    );
    let database = json_response(
        request(
            &app,
            Method::GET,
            &format!("/api/databases/{database_id}"),
            Some(&authorization),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(
        database["include_tables"],
        json!(["events", "notes", "extras"])
    );
    let counted = request(
        &app,
        Method::POST,
        "/api/query",
        Some(&authorization),
        Some(json!({"db": database_id, "sql": "SELECT COUNT(*) FROM extras"})),
    )
    .await;
    assert_eq!(counted.status(), StatusCode::OK);
    assert_eq!(json_response(counted).await["rows"], json!([[3]]));

    // Lost again, the supervisor notices and repairs it on its own.
    MetaStore::open(&metadata_path)
        .expect("metadata")
        .remove_table(&database_id, "notes")
        .expect("catalog row removed");
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    let mut repaired = false;
    for _ in 0..600 {
        let tables = MetaStore::open(&metadata_path)
            .expect("metadata")
            .tables(&database_id)
            .expect("tables");
        if tables
            .iter()
            .any(|table| table.name == "notes" && table.copy_complete)
        {
            repaired = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        repaired,
        "the supervisor did not repair the lost catalog row"
    );
    let _ = shutdown.send(());
    tokio::time::timeout(Duration::from_secs(30), supervisor)
        .await
        .expect("supervisor shutdown timeout")
        .expect("supervisor task");

    mysql
        .query_batch("DROP TABLE extras;")
        .unwrap_or_else(|error| panic!("{error}"));
    let view =
        json_response(request(&app, Method::GET, &uri, Some(&authorization), None).await).await;
    assert_eq!(statuses(&view)[1], pair("extras", "dropped-upstream"));

    // Removed while it still counts as whole: no probe keeps it for the drift
    // repair to look for.
    let gone = format!("/api/databases/{database_id}/tables/extras");
    let gone = request(&app, Method::DELETE, &gone, Some(&authorization), None).await;
    assert_eq!(gone.status(), StatusCode::NO_CONTENT);
    let probe = MetaStore::open(&metadata_path)
        .expect("metadata")
        .database(&database_id)
        .expect("read")
        .and_then(|database| database.probe_json)
        .expect("a probe");
    assert!(!probe.contains("\"extras\""), "{probe}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn one_mysql_type_matrix_reaches_http_and_wire() {
    let mysql = MysqlContainer::start().unwrap_or_else(|error| panic!("{error}"));
    mysql
        .query_batch(
            "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
             GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
             CREATE TABLE type_fidelity (\
               id BIGINT UNSIGNED NOT NULL PRIMARY KEY,\
               unsigned_max BIGINT UNSIGNED NOT NULL,\
               decimal_exact DECIMAL(38,10) NOT NULL,\
               date_value DATE NULL,\
               datetime_value DATETIME(6) NULL,\
               time_value TIME(6) NULL,\
               json_value JSON NULL,\
               text_value VARCHAR(128) CHARACTER SET utf8mb4 NULL,\
               enum_value ENUM('alpha','βeta') NULL,\
               set_value SET('red','green','blue') NULL,\
               bit_value BIT(9) NULL,\
               binary_value VARBINARY(8) NULL,\
               blob_value BLOB NULL\
             ) ENGINE=InnoDB;\
             INSERT INTO type_fidelity VALUES (\
               1,18446744073709551615,\
               1234567890123456789012345678.1234567890,\
               '1000-01-01','2024-02-29 12:34:56.123456','-51:04:05.600000',\
               JSON_OBJECT('a',1,'b',JSON_ARRAY(TRUE,NULL)),\
               'café βeta red,blue 🪿','βeta','red,blue',\
               b'101010101',0x00FF10,0xDEADBEEF\
             ),(\
               2,0,0.0000000000,\
               '0000-00-00','0000-00-00 00:00:00.000000','00:00:00.000000',\
               JSON_OBJECT(),'','alpha','',b'0',X'',X''\
             );\
             CREATE TABLE bit_widths (\
               id BIGINT UNSIGNED NOT NULL PRIMARY KEY,\
               bit1 BIT(1) NULL,\
               bit8 BIT(8) NULL,\
               bit10 BIT(10) NULL,\
               bit64 BIT(64) NULL\
             ) ENGINE=InnoDB;\
             INSERT INTO bit_widths VALUES \
               (1,b'1',X'80',b'1010101010',X'FFFFFFFFFFFFFFFF'),\
               (2,b'0',b'0',b'0',X'8000000000000001'),\
               (3,NULL,NULL,NULL,NULL);",
        )
        .unwrap_or_else(|error| panic!("{error}"));

    let data = tempfile::tempdir().expect("type-fidelity API data");
    let metadata_path = data.path().join("pintail-meta.db");
    let state = pintail_api::ApiState::new(
        data.path(),
        &metadata_path,
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state);
    let setup = json_response(
        request(
            &app,
            Method::POST,
            "/api/auth/setup",
            None,
            Some(json!({
                "email": "types@example.com",
                "password": "correct horse battery"
            })),
        )
        .await,
    )
    .await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let created = json_response(
        request(
            &app,
            Method::POST,
            "/api/databases",
            Some(&authorization),
            Some(json!({
                "name": "analytics",
                "dsn": mysql.dsn(),
                "mode": "polling",
                "include_tables": ["type_fidelity", "bit_widths"]
            })),
        )
        .await,
    )
    .await;
    let database_id = created["id"].as_str().expect("database ID");
    assert_eq!(
        request(
            &app,
            Method::GET,
            &format!("/api/databases/{database_id}/probe"),
            Some(&authorization),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let snapshot = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/snapshot"),
            Some(&authorization),
            Some(json!({"force": false})),
        )
        .await,
    )
    .await;
    wait_for_run(
        &app,
        &authorization,
        database_id,
        snapshot["run_id"].as_str().expect("snapshot run"),
        "completed",
    )
    .await;

    let http = json_response(
        request(
            &app,
            Method::POST,
            "/api/query",
            Some(&authorization),
            Some(json!({
                "db": database_id,
                "sql": "SELECT id, unsigned_max, decimal_exact, date_value, \
                        datetime_value, time_value, json_value, text_value, \
                        enum_value, set_value, bit_value, binary_value, blob_value \
                        FROM type_fidelity ORDER BY id"
            })),
        )
        .await,
    )
    .await;
    let rows = http["rows"].as_array().expect("HTTP type rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], json!(1));
    assert_eq!(rows[0][1], json!(18_446_744_073_709_551_615_u64));
    assert_eq!(rows[0][2], json!("1234567890123456789012345678.1234567890"));
    assert_eq!(rows[0][3], json!("1000-01-01"));
    assert_eq!(rows[0][4], json!("2024-02-29 12:34:56.123456"));
    assert_eq!(rows[0][5], json!("-51:04:05.600000"));
    assert_eq!(rows[0][6], json!(r#"{"a": 1, "b": [true, null]}"#));
    assert_eq!(rows[0][7], json!("café βeta red,blue 🪿"));
    assert_eq!(rows[0][8], json!("βeta"));
    assert_eq!(rows[0][9], json!("red,blue"));
    assert_eq!(rows[0][10], json!(341));
    assert_eq!(rows[0][11], json!("0x00ff10"));
    assert_eq!(rows[0][12], json!("0xdeadbeef"));
    // The all-zero date is a value MySQL returns, not an absence.
    assert_eq!(rows[1][3], json!("0000-00-00"));
    assert_eq!(rows[1][4], json!("0000-00-00 00:00:00.000000"));

    // Over HTTP a BIT column is its unsigned number at every width.
    let http_bits = json_response(
        request(
            &app,
            Method::POST,
            "/api/query",
            Some(&authorization),
            Some(json!({"db": database_id, "sql": BIT_WIDTHS_QUERY})),
        )
        .await,
    )
    .await;
    assert_eq!(
        http_bits["rows"],
        json!([
            [1, 128, 682, 18_446_744_073_709_551_615_u64],
            [0, 0, 0, 9_223_372_036_854_775_809_u64],
            [null, null, null, null]
        ])
    );

    let key = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/api-keys"),
            Some(&authorization),
            Some(json!({"name": "type gate", "scopes": ["read", "query"]})),
        )
        .await,
    )
    .await;
    let secret = key["secret"].as_str().expect("one-time query key");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("wire listener");
    let address = listener.local_addr().expect("wire address");
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let data_dir = data.path().to_path_buf();
    let server_metadata = metadata_path.clone();
    let server = tokio::spawn(async move {
        pintail_wire::serve_until(listener, data_dir, server_metadata, async {
            let _ = shutdown_rx.await;
        })
        .await
    });
    let dsn = format!("mysql://analytics:{secret}@{address}/analytics");
    let pool = Pool::new(Opts::from_url(&dsn).expect("wire DSN"));
    let mut connection = pool.get_conn().await.expect("wire connection");
    let wire = connection
        .exec_first::<mysql_async::Row, _, _>(
            "SELECT unsigned_max, decimal_exact, date_value, datetime_value, \
                    time_value, json_value, text_value, enum_value, set_value, \
                    bit_value, binary_value, blob_value \
             FROM type_fidelity WHERE id = ?",
            (1_u64,),
        )
        .await
        .expect("prepared wire query")
        .expect("wire type row")
        .unwrap();
    assert_eq!(
        wire,
        vec![
            mysql_async::Value::UInt(u64::MAX),
            mysql_async::Value::Bytes(b"1234567890123456789012345678.1234567890".to_vec()),
            mysql_async::Value::Date(1000, 1, 1, 0, 0, 0, 0),
            mysql_async::Value::Date(2024, 2, 29, 12, 34, 56, 123_456),
            mysql_async::Value::Time(true, 2, 3, 4, 5, 600_000),
            mysql_async::Value::Bytes(br#"{"a": 1, "b": [true, null]}"#.to_vec()),
            mysql_async::Value::Bytes("café βeta red,blue 🪿".as_bytes().to_vec()),
            mysql_async::Value::Bytes("βeta".as_bytes().to_vec()),
            mysql_async::Value::Bytes(b"red,blue".to_vec()),
            // A BIT column travels as its bytes, most significant first,
            // in as many bytes as its width needs - what the source sends.
            mysql_async::Value::Bytes(vec![0x01, 0x55]),
            mysql_async::Value::Bytes(vec![0, 255, 16]),
            mysql_async::Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]),
        ]
    );
    // The binary protocol carries the all-zero date as a zero-length
    // temporal, which the client decodes as the zero date itself.
    let zero_row = connection
        .exec_first::<(mysql_async::Value, mysql_async::Value), _, _>(
            "SELECT date_value, datetime_value FROM type_fidelity WHERE id = ?",
            (2_u64,),
        )
        .await
        .expect("zero dates over the wire")
        .expect("zero-date row");
    assert_eq!(
        zero_row,
        (
            mysql_async::Value::Date(0, 0, 0, 0, 0, 0, 0),
            mysql_async::Value::Date(0, 0, 0, 0, 0, 0, 0)
        )
    );
    // BIT over the wire is whatever the source itself sends for the same
    // statement: the same bytes and the same column metadata, under both
    // the prepared and the text protocol, at every width and for NULL.
    let source_pool = Pool::new(Opts::from_url(&mysql.dsn()).expect("source DSN"));
    let mut source = source_pool.get_conn().await.expect("source connection");
    let mirrored_prepared = bit_rows(&mut connection, true).await;
    assert_eq!(mirrored_prepared, bit_rows(&mut source, true).await);
    let mirrored_text = bit_rows(&mut connection, false).await;
    assert_eq!(mirrored_text, bit_rows(&mut source, false).await);
    assert_eq!(mirrored_prepared, mirrored_text);
    assert_eq!(
        mirrored_prepared[0].1,
        vec![
            mysql_async::Value::Bytes(vec![0x01]),
            mysql_async::Value::Bytes(vec![0x80]),
            mysql_async::Value::Bytes(vec![0x02, 0xaa]),
            mysql_async::Value::Bytes(vec![0xff; 8]),
        ]
    );
    assert_eq!(mirrored_prepared[2].1, vec![mysql_async::Value::NULL; 4]);
    drop(source);
    source_pool.disconnect().await.expect("disconnect source");
    drop(connection);
    pool.disconnect().await.expect("disconnect wire client");
    let _ = shutdown_tx.send(());
    server
        .await
        .expect("wire server task")
        .expect("wire server");
}

const BIT_WIDTHS_QUERY: &str = "SELECT bit1, bit8, bit10, bit64 FROM bit_widths ORDER BY id";

/// Each row of the BIT table as a client reads it: the type and declared
/// length of every column, then the values.
async fn bit_rows(
    connection: &mut mysql_async::Conn,
    prepared: bool,
) -> Vec<(
    Vec<(mysql_async::consts::ColumnType, u32)>,
    Vec<mysql_async::Value>,
)> {
    let rows: Vec<mysql_async::Row> = if prepared {
        connection.exec(BIT_WIDTHS_QUERY, ()).await
    } else {
        connection.query(BIT_WIDTHS_QUERY).await
    }
    .expect("BIT rows");
    rows.into_iter()
        .map(|row| {
            let columns = row
                .columns_ref()
                .iter()
                .map(|column| (column.column_type(), column.column_length()))
                .collect();
            (columns, row.unwrap())
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and three mysql:8.4 containers"]
#[allow(clippy::too_many_lines)]
async fn three_database_supervisor_contains_one_source_failure() {
    let cdc = MysqlContainer::start_with_binlog(true)
        .unwrap_or_else(|error| panic!("start CDC source: {error}"));
    let polling =
        MysqlContainer::start().unwrap_or_else(|error| panic!("start polling source: {error}"));
    let failing =
        MysqlContainer::start().unwrap_or_else(|error| panic!("start failing source: {error}"));
    for (schema, source) in [
        ("cdc_source", &cdc),
        ("polling_source", &polling),
        ("failing_source", &failing),
    ] {
        source
            .query_batch(&format!(
                "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail';\
                 GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
                 CREATE DATABASE `{schema}`;\
                 USE `{schema}`;\
                 CREATE TABLE events (\
                   id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,\
                   name VARCHAR(255) NULL\
                 ) ENGINE=InnoDB;\
                 INSERT INTO events (name) VALUES ('launch'), ('land');"
            ))
            .unwrap_or_else(|error| panic!("seed source: {error}"));
    }

    let data = tempfile::tempdir().expect("API data directory");
    let state = pintail_api::ApiState::new(
        data.path(),
        data.path().join("pintail-meta.db"),
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json_response(
        request(
            &app,
            Method::POST,
            "/api/auth/setup",
            None,
            Some(json!({
                "email": "admin@example.com",
                "password": "correct horse battery"
            })),
        )
        .await,
    )
    .await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let mut database_ids = Vec::new();
    for (label, source, mode) in [
        ("cdc_source", &cdc, "cdc"),
        ("polling_source", &polling, "polling"),
        ("failing_source", &failing, "polling"),
    ] {
        let created = request(
            &app,
            Method::POST,
            "/api/databases",
            Some(&authorization),
            Some(json!({
                "name": label,
                "dsn": source.dsn_for(label),
                "mode": mode,
                "include_tables": ["events"]
            })),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created = json_response(created).await;
        assert_eq!(created["include_tables"], json!(["events"]));
        let database_id = created["id"].as_str().expect("database ID").to_owned();
        let probe = request(
            &app,
            Method::GET,
            &format!("/api/databases/{database_id}/probe"),
            Some(&authorization),
            None,
        )
        .await;
        assert_eq!(probe.status(), StatusCode::OK);
        let probe = json_response(probe).await;
        assert!(
            probe["tables"]
                .as_array()
                .is_some_and(|tables| tables.iter().any(|table| table["name"] == "events")),
            "{label} probe did not discover events: {probe}"
        );
        let snapshot = request(
            &app,
            Method::POST,
            &format!("/api/databases/{database_id}/snapshot"),
            Some(&authorization),
            Some(json!({"force": false})),
        )
        .await;
        assert_eq!(snapshot.status(), StatusCode::ACCEPTED);
        let run_id = json_response(snapshot).await["run_id"]
            .as_str()
            .expect("snapshot run")
            .to_owned();
        wait_for_run(&app, &authorization, &database_id, &run_id, "completed").await;
        database_ids.push(database_id);
    }

    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    failing.stop().expect("stop failing polling source");
    let failed = wait_for_database_state(data.path(), &database_ids[2], "error").await;
    assert_eq!(failed, "error");
    wait_for_activity_kind(&app, &authorization, &database_ids[0], "cdc").await;
    wait_for_activity_kind(&app, &authorization, &database_ids[1], "polling").await;
    for database_id in &database_ids[..2] {
        assert_query_rows(
            &app,
            &authorization,
            database_id,
            json!([[1, "launch"], [2, "land"]]),
        )
        .await;
    }
    let metadata = pintail_meta::MetaStore::open(&data.path().join("pintail-meta.db"))
        .expect("metadata store");
    assert_eq!(
        metadata
            .database(&database_ids[0])
            .unwrap()
            .expect("CDC database")
            .state,
        "streaming"
    );
    assert_eq!(
        metadata
            .database(&database_ids[1])
            .unwrap()
            .expect("second polling database")
            .state,
        "polling"
    );
    assert!(
        metadata
            .sync_runs(Some(&database_ids[0]), 20)
            .unwrap()
            .iter()
            .any(|run| run.kind == "cdc" && run.status == "completed")
    );
    assert!(
        metadata
            .sync_runs(Some(&database_ids[1]), 20)
            .unwrap()
            .iter()
            .any(|run| run.kind == "polling" && run.status == "completed")
    );
    drop(metadata);
    let _ = shutdown.send(());
    tokio::time::timeout(Duration::from_secs(5), supervisor)
        .await
        .expect("supervisor shutdown timeout")
        .expect("supervisor task");
}

/// The mirror's whole path over TLS, against an account that accepts nothing
/// else. The dependencies bring two TLS implementations, and without one
/// chosen the client panicked on the first of these connections - which only
/// shows with the control plane's dependencies built in, as here.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_source_that_requires_tls_is_mirrored_by_change_capture_and_by_polling() {
    const TRUSTING: &str = "?require_ssl=true&verify_ca=false&verify_identity=false";
    let mysql = MysqlContainer::start_with_binlog(true).unwrap_or_else(|error| panic!("{error}"));
    for schema in ["cdc_source", "polling_source"] {
        mysql
            .query_batch(&format!(
                "CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail' REQUIRE SSL;\
                 GRANT SELECT, RELOAD, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
                 CREATE DATABASE `{schema}`;\
                 USE `{schema}`;\
                 CREATE TABLE events (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(255) NULL);\
                 INSERT INTO events VALUES (1, 'launch');"
            ))
            .unwrap_or_else(|error| panic!("seed source: {error}"));
    }
    let data = tempfile::tempdir().expect("API data directory");
    let state = pintail_api::ApiState::new(
        data.path(),
        data.path().join("pintail-meta.db"),
        b"test-jwt-secret-with-enough-entropy",
        &"42".repeat(32),
    )
    .expect("configured API state");
    let app = pintail_api::router_with_state(state.clone());
    let setup = json_response(
        request(
            &app,
            Method::POST,
            "/api/auth/setup",
            None,
            Some(json!({"email": "admin@example.com", "password": "correct horse battery"})),
        )
        .await,
    )
    .await;
    let authorization = format!("Bearer {}", setup["token"].as_str().expect("setup token"));
    let create = async |schema: &str, name: &str, mode: &str, query: &str| {
        let created = request(
            &app,
            Method::POST,
            "/api/databases",
            Some(&authorization),
            Some(json!({
                "name": name,
                "dsn": format!("{}{query}", mysql.dsn_for(schema)),
                "mode": mode,
                "include_tables": ["events"],
                "poll_interval_seconds": 1,
            })),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let id = json_response(created).await["id"]
            .as_str()
            .map(str::to_owned);
        let id = id.expect("database ID");
        let uri = format!("/api/databases/{id}/test");
        let tested = request(&app, Method::POST, &uri, Some(&authorization), None).await;
        (id, tested)
    };

    // What the DSN asks of the server's certificate, which this server signed
    // itself: each is an answer, and only the first two are refusals.
    for (query, reaches) in [
        ("", false),
        ("?require_ssl=true", false),
        ("?require_ssl=true&verify_identity=false", false),
        ("?require_ssl=true&verify_ca=false", true),
        (TRUSTING, true),
    ] {
        let (id, tested) = create("cdc_source", "cdc_source", "cdc", query).await;
        let reached = tested.status() == StatusCode::OK;
        let answer = json_response(tested).await;
        assert_eq!(reached, reaches, "{query}: {answer}");
        if query.starts_with("?require_ssl=true") && !reaches {
            let text = answer.to_string();
            assert!(text.contains("certificate"), "{query}: {text}");
        }
        let removed = format!("/api/databases/{id}");
        let removed = request(&app, Method::DELETE, &removed, Some(&authorization), None).await;
        assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    }

    let mut ids = Vec::new();
    for (schema, mode) in [("cdc_source", "cdc"), ("polling_source", "polling")] {
        let (id, tested) = create(schema, schema, mode, TRUSTING).await;
        assert_eq!(tested.status(), StatusCode::OK, "{schema}");
        let uri = format!("/api/databases/{id}/probe");
        let probe = request(&app, Method::GET, &uri, Some(&authorization), None).await;
        assert_eq!(probe.status(), StatusCode::OK, "{schema}");
        let uri = format!("/api/databases/{id}/snapshot");
        let body = Some(json!({"force": false}));
        let snapshot = request(&app, Method::POST, &uri, Some(&authorization), body).await;
        assert_eq!(snapshot.status(), StatusCode::ACCEPTED, "{schema}");
        let run = json_response(snapshot).await["run_id"]
            .as_str()
            .map(str::to_owned);
        wait_for_run(&app, &authorization, &id, &run.expect("run"), "completed").await;
        assert_query_rows(&app, &authorization, &id, json!([[1, "launch"]])).await;
        ids.push((id, mode));
    }

    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
    for schema in ["cdc_source", "polling_source"] {
        mysql
            .query_batch(&format!(
                "INSERT INTO `{schema}`.events VALUES (2, 'land');\
                 UPDATE `{schema}`.events SET name = 'orbit' WHERE id = 1;"
            ))
            .expect("changes");
    }
    for (id, mode) in &ids {
        let query = json!({"db": id, "sql": "SELECT id, name FROM events ORDER BY id"});
        let mut rows = Value::Null;
        for _ in 0..600 {
            let body = Some(query.clone());
            let answer = request(&app, Method::POST, "/api/query", Some(&authorization), body);
            rows = json_response(answer.await).await["rows"].take();
            if rows == json!([[1, "orbit"], [2, "land"]]) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(rows, json!([[1, "orbit"], [2, "land"]]), "{mode}");
    }
    let _ = shutdown.send(());
    tokio::time::timeout(Duration::from_secs(10), supervisor)
        .await
        .expect("supervisor shutdown timeout")
        .expect("supervisor task");
}

async fn request(
    app: &Router,
    method: Method,
    uri: &str,
    authorization: Option<&str>,
    body: Option<Value>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    let (builder, body) = if let Some(body) = body {
        (
            builder.header(header::CONTENT_TYPE, "application/json"),
            Body::from(body.to_string()),
        )
    } else {
        (builder, Body::empty())
    };
    app.clone()
        .oneshot(builder.body(body).expect("API request"))
        .await
        .expect("API response")
}

async fn json_response(response: Response) -> Value {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("{status} did not return JSON: {error}"))
}

/// A first copy that an earlier release cut short, one table of it whole and
/// one begun, and whose next attempt fails: before it has begun, and with its
/// stores already emptied. What the earlier release stored is planted by
/// moving the source away from it with no event in the log.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the configured Docker host and mysql:8.4 image"]
#[allow(clippy::too_many_lines)]
async fn a_first_copy_that_fails_again_after_an_upgrade_ends_right() {
    let mut wrong = Vec::new();
    for mode in ["polling", "cdc"] {
        for emptied in [false, true] {
            let mysql =
                MysqlContainer::start_image("mysql:8.4", true, &["--default-time-zone=+05:30"][..])
                    .unwrap_or_else(|error| panic!("{error}"));
            mysql
                .query_batch(
                    "SET time_zone = '+00:00';\
                     CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail';\
                     GRANT SELECT, REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%';\
                     CREATE TABLE a_whole (id INT PRIMARY KEY, at TIMESTAMP NOT NULL, \
                       updated_at TIMESTAMP NOT NULL);\
                     INSERT INTO a_whole VALUES (1,'2026-07-01 05:30:00','2026-07-01 05:30:00'),\
                       (2,'2026-07-01 06:30:00','2026-07-01 06:30:00');\
                     CREATE TABLE begun LIKE a_whole; INSERT INTO begun SELECT * FROM a_whole;\
                     CREATE TABLE plain (id INT PRIMARY KEY, at TIMESTAMP NOT NULL);\
                     INSERT INTO plain SELECT id, at FROM a_whole;",
                )
                .expect("source schema");
            let data = tempfile::tempdir().expect("API data directory");
            let metadata_path = data.path().join("pintail-meta.db");
            let state = pintail_api::ApiState::new(
                data.path(),
                &metadata_path,
                b"test-jwt-secret-with-enough-entropy",
                &"42".repeat(32),
            )
            .expect("configured API state");
            let app = pintail_api::router_with_state(state.clone());
            let send = |method: Method, path: String, authorization: Option<String>, body| {
                let app = app.clone();
                async move {
                    json_response(
                        request(&app, method, &path, authorization.as_deref(), body).await,
                    )
                    .await
                }
            };
            let setup = send(
                Method::POST,
                "/api/auth/setup".to_owned(),
                None,
                Some(json!({"email": "admin@example.com", "password": "correct horse battery"})),
            )
            .await;
            let authorization = format!("Bearer {}", setup["token"].as_str().expect("token"));
            let auth = || Some(authorization.clone());
            let created = send(
                Method::POST,
                "/api/databases".to_owned(),
                auth(),
                Some(json!({"name": "analytics", "dsn": mysql.dsn(), "mode": mode})),
            )
            .await;
            let id = created["id"].as_str().expect("database ID").to_owned();
            send(
                Method::GET,
                format!("/api/databases/{id}/probe"),
                auth(),
                None,
            )
            .await;
            let snapshot = || {
                send(
                    Method::POST,
                    format!("/api/databases/{id}/snapshot"),
                    auth(),
                    Some(json!({"force": false})),
                )
            };
            let run = snapshot().await["run_id"].as_str().expect("run").to_owned();
            wait_for_run(&app, &authorization, &id, &run, "completed").await;
            // As the earlier release left it: the values five and a half
            // hours late, one table whole, one with a chunk stored.
            mysql
                .query_batch(
                    "SET sql_log_bin = 0; UPDATE a_whole SET at = at - INTERVAL 330 MINUTE, \
                       updated_at = updated_at - INTERVAL 330 MINUTE;\
                     UPDATE begun SET at = at - INTERVAL 330 MINUTE, \
                       updated_at = updated_at - INTERVAL 330 MINUTE;\
                     UPDATE plain SET at = at - INTERVAL 330 MINUTE;",
                )
                .expect("the source's own values");
            {
                let meta = rusqlite::Connection::open(&metadata_path).expect("metadata");
                for sql in [
                    "UPDATE databases SET state = 'probed'",
                    "UPDATE tables SET copy_generation = 1",
                    "UPDATE tables SET state = 'snapshotting', copy_complete = 0, copy_pending = 1 \
                       WHERE name = 'begun'",
                    "DELETE FROM poll_states",
                ] {
                    meta.execute(sql, []).expect(sql);
                }
            }
            // The next attempt, which the process makes by itself, fails.
            if !emptied {
                mysql
                    .query_batch("ALTER USER 'pintail'@'%' ACCOUNT LOCK;")
                    .expect("lock the account");
            }
            let holder = if emptied {
                let mut root = mysql_async::Conn::from_url(
                    mysql
                        .dsn()
                        .replace("pintail:pintail@", "root:pintail-root@"),
                )
                .await
                .expect("root connection");
                root.query_drop("LOCK TABLES begun WRITE")
                    .await
                    .expect("lock");
                Some(root)
            } else {
                None
            };
            let (shutdown, _) = tokio::sync::broadcast::channel(1);
            let supervisor = pintail_api::spawn_supervisor(state, shutdown.subscribe());
            let mut begun = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
            loop {
                let state = rusqlite::Connection::open(&metadata_path)
                    .expect("metadata")
                    .query_row("SELECT state FROM databases", [], |row| {
                        row.get::<_, String>(0)
                    })
                    .expect("the database");
                if state == "error" {
                    assert_eq!(begun, emptied, "{mode}: where it failed");
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "{mode} {emptied}: {state}"
                );
                // The copy's own read of the table, not the probe's count.
                if emptied {
                    let waiting = mysql
                        .query_batch(
                            "SELECT id FROM information_schema.processlist WHERE user = 'pintail' \
                               AND state LIKE 'Waiting for table%' \
                               AND info LIKE 'SELECT%`begun`%' AND info NOT LIKE '%COUNT(%';",
                        )
                        .expect("connections");
                    for connection in waiting.lines() {
                        begun = true;
                        let _ = mysql.query_batch(&format!("KILL {connection};"));
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            if let Some(root) = holder {
                root.disconnect().await.expect("give the lock up");
            }
            if !emptied {
                mysql
                    .query_batch("ALTER USER 'pintail'@'%' ACCOUNT UNLOCK;")
                    .expect("unlock the account");
            }
            // Then it is left to itself, and a row changes.
            mysql
                .query_batch(
                    "SET time_zone = '+00:00'; INSERT INTO a_whole VALUES (3,NOW(),NOW());\
                     INSERT INTO begun VALUES (3,NOW(),NOW()); INSERT INTO plain VALUES (3,NOW());",
                )
                .expect("a change");
            let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
            loop {
                let mut differ = Vec::new();
                for table in ["a_whole", "begun", "plain"] {
                    let source = mysql
                        .query_batch(&format!(
                            "SET time_zone = '+00:00'; SELECT CONCAT(id, ' ', at) FROM {table} ORDER BY id;"
                        ))
                        .expect("source rows");
                    let answer = send(
                        Method::POST,
                        "/api/query".to_owned(),
                        auth(),
                        Some(json!({"db": id, "time_zone": "+00:00",
                            "sql": format!("SELECT CONCAT(id, ' ', at) FROM {table} ORDER BY id")})),
                    )
                    .await;
                    let rows = answer["rows"].as_array().map(|rows| {
                        rows.iter()
                            .filter_map(|row| row[0].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    });
                    if rows.as_deref() != Some(source.trim_end()) {
                        differ.push(format!("{table}: {answer}"));
                    }
                }
                let status = send(
                    Method::GET,
                    format!("/api/databases/{id}/snapshot/status"),
                    auth(),
                    None,
                )
                .await;
                // Under change capture a table copied whole before the
                // upgrade keeps its rows, and is named until a new copy.
                differ.retain(|table| {
                    !status["tables"].as_array().is_some_and(|tables| {
                        mode == "cdc"
                            && tables.iter().any(|entry| {
                                !entry["resync_advised"].is_null()
                                    && entry["name"]
                                        .as_str()
                                        .is_some_and(|name| table.starts_with(name))
                            })
                    })
                });
                let live = status["state"]
                    == if mode == "cdc" {
                        "streaming"
                    } else {
                        "polling"
                    };
                if differ.is_empty() && live {
                    break;
                }
                if tokio::time::Instant::now() > deadline {
                    wrong.push(format!("{mode} emptied {emptied}: {differ:?} {status}"));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            shutdown.send(()).expect("stop the supervisor");
            tokio::time::timeout(Duration::from_secs(30), supervisor)
                .await
                .expect("supervisor shutdown timeout")
                .expect("supervisor task");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn wait_for_run(
    app: &Router,
    authorization: &str,
    database_id: &str,
    run_id: &str,
    expected: &str,
) {
    for _ in 0..600 {
        let activity = json_response(
            request(
                app,
                Method::GET,
                &format!("/api/activity?db={database_id}&limit=100"),
                Some(authorization),
                None,
            )
            .await,
        )
        .await;
        if let Some(run) = activity
            .as_array()
            .expect("activity array")
            .iter()
            .find(|run| run["id"] == run_id)
        {
            if run["status"] == expected {
                tokio::time::sleep(Duration::from_millis(50)).await;
                return;
            }
            assert_ne!(run["status"], "error", "API job {run_id} failed: {run}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("API job {run_id} did not reach {expected}");
}

async fn wait_for_activity_kind(app: &Router, authorization: &str, database_id: &str, kind: &str) {
    for _ in 0..300 {
        let activity = json_response(
            request(
                app,
                Method::GET,
                &format!("/api/activity?db={database_id}&limit=20"),
                Some(authorization),
                None,
            )
            .await,
        )
        .await;
        if activity.as_array().is_some_and(|runs| {
            runs.iter()
                .any(|run| run["kind"] == kind && run["status"] == "completed")
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("database {database_id} did not complete a {kind} supervisor cycle");
}

async fn wait_for_database_state(
    data_dir: &std::path::Path,
    database_id: &str,
    expected: &str,
) -> String {
    for _ in 0..300 {
        let state = pintail_meta::MetaStore::open(&data_dir.join("pintail-meta.db"))
            .expect("metadata store")
            .database(database_id)
            .expect("database query")
            .expect("database")
            .state;
        if state == expected {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("database {database_id} did not reach {expected}");
}

async fn assert_query_rows(app: &Router, authorization: &str, database_id: &str, expected: Value) {
    let response = request(
        app,
        Method::POST,
        "/api/query",
        Some(authorization),
        Some(json!({
            "db": database_id,
            "sql": "SELECT id, name FROM events ORDER BY id"
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_response(response).await["rows"], expected);
}

fn checked_output(command: &mut Command, action: &str) -> Result<Output, String> {
    command
        .output()
        .map_err(|error| format!("{action}: {error}"))
        .and_then(|output| {
            if output.status.success() {
                Ok(output)
            } else {
                Err(format_output_error(action, &output))
            }
        })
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
