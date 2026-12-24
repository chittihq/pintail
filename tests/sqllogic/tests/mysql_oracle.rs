use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    io::Write as _,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};

#[path = "support/oracle_boundaries.rs"]
mod oracle_boundaries;
#[path = "support/oracle_calendar.rs"]
mod oracle_calendar;
#[path = "support/oracle_candidates.rs"]
mod oracle_candidates;
#[path = "support/oracle_column_types.rs"]
mod oracle_column_types;
#[path = "support/oracle_json_review.rs"]
mod oracle_json_review;
#[path = "support/oracle_json_table.rs"]
mod oracle_json_table;
#[path = "support/oracle_json_truth.rs"]
mod oracle_json_truth;
#[path = "support/oracle_lateral.rs"]
mod oracle_lateral;
#[path = "support/oracle_ledger.rs"]
mod oracle_ledger;
#[path = "support/oracle_operators.rs"]
mod oracle_operators;
#[path = "support/oracle_physical.rs"]
mod oracle_physical;
#[path = "support/oracle_prepared.rs"]
mod oracle_prepared;
#[path = "support/oracle_transport.rs"]
mod oracle_transport;
#[path = "support/oracle_versions.rs"]
mod oracle_versions;

use pintail_catalog::{
    CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
};
use pintail_exec::collation::Collation;
use pintail_exec::{Execution, LogicalPlanner, Optimizer, PhysicalPlanner, SnapshotScanProvider};
use pintail_sql::{Binder, parse_statement};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

const DATABASE_ID: DatabaseId = DatabaseId::new(1);
const EVENTS_ID: TableId = TableId::new(1);
const USERS_ID: TableId = TableId::new(2);
const ORDERS_ID: TableId = TableId::new(3);
/// Dates no calendar holds; see `oracle_calendar`.
const CALENDAR_ID: TableId = TableId::new(5);
const NUMS_ID: TableId = TableId::new(9);
const MEMORY_LIMIT: usize = 8 * 1024 * 1024;
/// Keep each mysql-client stdin/stdout exchange below pipe backpressure.
/// The database instance remains shared; only the lightweight client process
/// is restarted between chunks.
const FUZZ_MYSQL_BATCH_CASES: usize = 1_000;
/// Generated parametric loops + hand-written edges + typed multi-table diversify cases.
/// Prefer `bun run scripts/oracle-coverage.ts` over this count when judging diversity.
const EXPECTED_CASES: usize = 4509;
/// orders.status declaration order - deliberately disagrees with the
/// alphabetical order at every adjacent pair.
const ENUM_LABELS: [&str; 5] = ["pending", "processing", "shipped", "delivered", "cancelled"];

/// One fixture, two consumers: the corpus oracle and the grammar fuzzer
/// must interrogate identical data on both sides.
const FIXTURE_SQL: &str = "CREATE TABLE events (\
           id BIGINT UNSIGNED PRIMARY KEY,\
           name VARCHAR(32) NOT NULL,\
           score BIGINT NOT NULL,\
           active BOOLEAN NOT NULL,\
           note VARCHAR(32) NULL,\
           tag VARCHAR(24) CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci NOT NULL,\
           label VARCHAR(24) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL\
         ) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;\
         CREATE TABLE users (\
           id BIGINT PRIMARY KEY,\
           name VARCHAR(32) NOT NULL\
         ) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;\
         CREATE TABLE orders (\
           id BIGINT UNSIGNED PRIMARY KEY,\
           user_id BIGINT NOT NULL,\
           total DECIMAL(12,2) NOT NULL,\
           placed_at DATETIME NOT NULL,\
           status ENUM('pending','processing','shipped','delivered','cancelled') NOT NULL,\
           meta JSON NULL\
         ) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;\
         INSERT INTO events VALUES\
           (1,'event-01',10,0,'Alpha','red','strasse'),(2,'event-02',20,1,'alpha','RED','stra\u{df}e'),\
           (3,'event-03',30,0,NULL,'red ','STRASSE'),(4,'event-04',40,1,'Beta','blue','\u{c4}rger'),\
           (5,'event-05',50,0,'beta','BLUE','arger'),(6,'event-06',60,1,NULL,'blue','a'),\
           (7,'event-07',70,0,'Alpha','Green','a '),(8,'event-08',80,1,'alpha','green','\u{e6}ther'),\
           (9,'event-09',90,0,NULL,'RED','\u{4e00}'),(10,'event-10',100,1,'Beta','Blue','\u{e1}');\
         INSERT INTO users VALUES\
           (1,'user-01'),(2,'user-02'),(3,'user-03'),(4,'user-04'),\
           (5,'user-05'),(6,'user-06'),(7,'user-07'),(8,'user-08');\
         INSERT INTO orders VALUES\
           (1,1,10.50,'2024-01-15 10:00:00','shipped','{\"tags\":[\"premium\"],\"score\":1.5,\"items\":[1,2,3,4]}'),\
           (2,1,198.82,'2024-02-29 12:34:56','shipped','{\"tags\":[\"bulk\"],\"score\":2.0,\"items\":[1]}'),\
           (3,2,0.01,'2024-03-01 00:00:00','pending',NULL),\
           (4,2,99999999.99,'2024-03-08 06:30:00','cancelled','{\"tags\":[],\"score\":0,\"items\":[]}'),\
           (5,3,12.35,'2024-06-15 18:00:00','shipped','{\"tags\":[\"premium\",\"rush\"],\"score\":9.9,\"items\":[1,2,3,4,5]}'),\
           (6,3,50.00,'2024-07-04 09:15:00','pending','{\"tags\":[\"gift\"],\"score\":3,\"items\":[7,8]}'),\
           (7,4,7.00,'2024-11-01 01:30:00','shipped',NULL),\
           (8,5,100.00,'2025-01-01 00:00:00','delivered','{\"tags\":[\"premium\"],\"score\":1,\"items\":[1,2]}'),\
           (9,9,25.25,'2025-02-01 12:00:00','pending','{\"tags\":[\"orphan\"],\"score\":0.5,\"items\":[9]}'),\
           (10,1,0.00,'2025-02-28 23:59:59','cancelled',NULL),\
           (11,6,33.33,'2025-03-01 08:00:00','shipped','{\"tags\":[\"a\"],\"score\":4.25,\"items\":[1,2,3]}'),\
           (12,7,64.00,'2025-04-01 16:45:00','delivered','{\"tags\":[\"premium\"],\"score\":8,\"items\":[2,4,6,8]}'),\
           (13,8,949.86,'2025-05-01 12:00:00','processing','{\"tags\":[\"rounding\"],\"score\":9.5,\"items\":[5]}');";

#[derive(Clone)]
struct OracleCase {
    sql_mode: &'static str,
    family: &'static str,
    sql: String,
    ordered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum OracleValue {
    Null,
    Binary(Vec<u8>),
    Exact(String),
    Float(String),
}

struct MysqlContainer {
    name: String,
    image: String,
    password: String,
}

impl MysqlContainer {
    fn start() -> Result<Self, String> {
        let requested =
            std::env::var("PINTAIL_ORACLE_MYSQL_IMAGE").unwrap_or_else(|_| "mysql:8.4".to_owned());
        let image = oracle_transport::pinned_image(&requested)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let password = oracle_transport::hash(&rand::random::<[u8; 32]>());
        let name = format!("pintail-mysql-oracle-{}-{nonce}", std::process::id());
        checked_output(
            Command::new("docker").args([
                "run",
                "--detach",
                "--name",
                &name,
                "--tmpfs",
                "/var/lib/mysql:rw,size=2g",
                "--publish",
                "3306",
                "--env",
                "MYSQL_ROOT_HOST=%",
                "--env",
                &format!("MYSQL_ROOT_PASSWORD={password}"),
                "--env",
                "MYSQL_DATABASE=app",
                &image,
                "--skip-log-bin",
                "--default-time-zone=+00:00",
            ]),
            &format!("start {image} oracle"),
        )?;

        let container = Self {
            name,
            image,
            password,
        };
        let mut consecutive_connections = 0;
        for _ in 0..120 {
            let connected = Command::new("docker")
                .args([
                    "exec",
                    "--env",
                    &format!("MYSQL_PWD={}", container.password),
                    &container.name,
                    "mysql",
                    "--user=root",
                    "--database=app",
                    "--default-character-set=utf8mb4",
                    "--execute=SELECT 1",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            if connected {
                consecutive_connections += 1;
            } else {
                consecutive_connections = 0;
            }
            if consecutive_connections == 5 {
                // Named time zones (CONVERT_TZ) need the mysql.time_zone
                // tables, which the stock image leaves empty.
                checked_output(
                    Command::new("docker").args([
                        "exec",
                        "--env",
                        &format!("MYSQL_PWD={}", container.password),
                        &container.name,
                        "sh",
                        "-c",
                        "mysql_tzinfo_to_sql /usr/share/zoneinfo 2>/dev/null \
                         | mysql --user=root mysql",
                    ]),
                    "load MySQL time zone tables",
                )?;
                return Ok(container);
            }
            thread::sleep(Duration::from_millis(500));
        }

        Err(format!(
            "{} did not become ready within 60 seconds",
            container.image
        ))
    }

    fn query_batch(&self, sql: &str) -> Result<String, String> {
        let mut child = Command::new("docker")
            .args([
                "exec",
                "--interactive",
                "--env",
                &format!("MYSQL_PWD={}", self.password),
                &self.name,
                "mysql",
                "--user=root",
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
            .ok_or_else(|| "MySQL client stdin was not piped".to_owned())?
            .write_all(sql.as_bytes())
            .map_err(|error| format!("write MySQL query batch: {error}"))?;
        let output = child
            .wait_with_output()
            .map_err(|error| format!("wait for MySQL query batch: {error}"))?;
        if !output.status.success() {
            return Err(format_output_error("execute MySQL query batch", &output));
        }
        String::from_utf8(output.stdout)
            .map_err(|error| format!("MySQL emitted non-UTF-8 output: {error}"))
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

#[test]
#[ignore = "requires Docker and the mysql:8.4 image; run explicitly as documented"]
fn matches_configured_mysql_for_fixed_corpus() {
    run_oracle().unwrap_or_else(|error| panic!("{error}"));
}

#[test]
#[ignore = "requires Docker; compares storage layouts and spill execution against MySQL"]
fn matches_mysql_across_storage_layouts() {
    oracle_physical::run().unwrap_or_else(|error| panic!("{error}"));
}

#[test]
#[ignore = "requires an explicitly supplied candidate file and Docker"]
fn validates_generated_candidates() {
    oracle_candidates::run().unwrap_or_else(|e| panic!("{e}"));
}

#[test]
#[ignore = "private bounded candidate subprocess"]
fn validates_generated_candidates_worker() {
    oracle_candidates::worker().unwrap();
}

#[test]
fn generated_candidates_are_read_only_and_reducible() {
    for sql in [
        "SELECT id, COUNT(*) OVER (ORDER BY 1 ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM bounds",
        "SELECT id FROM bounds LIMIT 1",
        "DELETE FROM bounds",
        "SELECT SLEEP(1)",
        "SELECT LOAD_FILE('/etc/passwd')",
        "SELECT * FROM mysql.user",
        "SELECT * FROM bounds FOR UPDATE",
        "SELECT 1; SELECT 2",
        "SELECT 1 INTO OUTFILE '/tmp/a'",
    ] {
        assert!(oracle_candidates::validate(sql).is_err(), "{sql}");
    }
    assert!(
        oracle_candidates::validate(
            "WITH x AS (SELECT id FROM bounds) SELECT * FROM x ORDER BY id"
        )
        .is_ok()
    );
    let variants =
        oracle_candidates::reductions("SELECT id, n, frac FROM bounds WHERE id > 0 ORDER BY id");
    assert_ne!(variants, [] as [std::string::String; 0]);
    assert!(
        variants
            .iter()
            .all(|s| oracle_candidates::validate(s).is_ok())
    );
}

#[test]
fn oracle_applies_tolerance_only_to_float_results() {
    assert!(!oracle_values_equal(
        &OracleValue::Exact("9007199254740993".to_owned()),
        &OracleValue::Exact("9007199254740992".to_owned()),
    ));
    assert!(!oracle_values_equal(
        &OracleValue::Exact("01".to_owned()),
        &OracleValue::Exact("1".to_owned()),
    ));
    assert!(oracle_values_equal(
        &OracleValue::Float("0.30000000000000004".to_owned()),
        &OracleValue::Float("0.3".to_owned()),
    ));
}

#[test]
fn oracle_preserves_null_bytes_and_expected_numeric_types() {
    let text = OracleValue::Exact("NULL".into());
    assert!(!oracle_values_equal(&OracleValue::Null, &text));
    assert!(!oracle_values_equal(&text, &OracleValue::Null));
    assert!(!oracle_values_equal(
        &OracleValue::Binary(vec![0xff]),
        &OracleValue::Binary(vec![0xfe])
    ));
    assert!(!oracle_values_equal(
        &OracleValue::Float("9007199254740992".into()),
        &OracleValue::Exact("9007199254740993".into())
    ));
    assert!(!oracle_values_equal(
        &OracleValue::Float("1".into()),
        &OracleValue::Exact("1".into())
    ));
    for bytes in [
        b"a\tb".as_slice(),
        b"a\nb",
        b"\0",
        b"",
        b"__PINTAIL_CASE_1__",
    ] {
        let value = OracleValue::Binary(bytes.to_vec());
        assert!(oracle_values_equal(&value, &value));
    }
    let one = vec![OracleValue::Null];
    let literal = vec![text];
    assert!(!oracle_rows_equal(
        &[one.clone(), one.clone()],
        &[one.clone(), literal.clone()],
        false
    ));
    assert!(oracle_rows_equal(
        &[one.clone(), literal.clone()],
        &[literal, one],
        false
    ));
}

/// The documents that state how many cases the fixed corpus holds say the
/// number it holds. They disagreed with it, and with each other, for as
/// long as nothing compared them.
#[test]
fn documents_state_the_size_of_the_fixed_corpus() {
    let thousands = EXPECTED_CASES / 1000;
    let stated = format!("{thousands},{:03}", EXPECTED_CASES % 1000);
    for (document, text) in [
        ("parity.md", include_str!("../../../parity.md")),
        ("README.md", include_str!("../../../README.md")),
        (
            "docs/verification.md",
            include_str!("../../../docs/verification.md"),
        ),
        (
            "docs/mysql-parity/coverage-results.md",
            include_str!("../../../docs/mysql-parity/coverage-results.md"),
        ),
        ("tests/sqllogic/README.md", include_str!("../README.md")),
    ] {
        assert!(
            text.contains(&stated),
            "{document} does not state the fixed corpus's {stated} cases"
        );
    }
}

#[test]
fn oracle_case_inventory_matches_the_declared_gate() {
    let cases = oracle_cases();
    assert_eq!(cases.len(), EXPECTED_CASES);
    oracle_transport::export_inventory(&cases).expect("export runtime inventory");
}

#[allow(clippy::too_many_lines)]
fn run_oracle() -> Result<(), String> {
    // The server does this at startup; a test binary has no startup, so
    // without it the workers here keep the platform's smaller stacks and
    // this runs a different engine from the one that ships. Already-built
    // is not an error: another test in this binary got there first.
    let _ = pintail_exec::init_parallel_pool();
    let evidence = std::env::var("PINTAIL_ORACLE_EVIDENCE")
        .ok()
        .map(|path| {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            OracleRunProvenance::capture(root).map(|provenance| (path, provenance))
        })
        .transpose()?;
    let mysql = MysqlContainer::start()?;
    mysql.query_batch(FIXTURE_SQL)?;
    mysql.query_batch(oracle_boundaries::SQL)?;
    mysql.query_batch(&oracle_calendar::sql())?;

    let events_directory =
        tempfile::tempdir().map_err(|error| format!("events tempdir: {error}"))?;
    let users_directory = tempfile::tempdir().map_err(|error| format!("users tempdir: {error}"))?;
    let orders_directory =
        tempfile::tempdir().map_err(|error| format!("orders tempdir: {error}"))?;
    let events_schema = events_schema()?;
    let users_schema = users_schema()?;
    let orders_schema = orders_schema()?;
    let mut events = TableStore::open(
        events_directory.path(),
        events_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open events: {error}"))?;
    let mut users = TableStore::open(
        users_directory.path(),
        users_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open users: {error}"))?;
    let mut orders = TableStore::open(
        orders_directory.path(),
        orders_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open orders: {error}"))?;
    events
        .ingest((1..=10).map(event_row).collect())
        .map_err(|error| format!("ingest events: {error}"))?;
    users
        .ingest((1..=8).map(user_row).collect())
        .map_err(|error| format!("ingest users: {error}"))?;
    orders
        .ingest(order_rows())
        .map_err(|error| format!("ingest orders: {error}"))?;
    let bounds_directory = tempfile::tempdir().expect("boundary directory");
    let mut bounds = TableStore::open(
        bounds_directory.path(),
        oracle_boundaries::schema(),
        StoreOptions::default(),
    )
    .expect("boundary store");
    bounds
        .ingest(oracle_boundaries::rows())
        .expect("boundary rows");
    let calendar_directory = tempfile::tempdir().expect("calendar directory");
    let mut calendar = TableStore::open(
        calendar_directory.path(),
        oracle_calendar::schema(),
        StoreOptions::default(),
    )
    .expect("calendar store");
    calendar
        .ingest(oracle_calendar::rows())
        .expect("calendar rows");
    let calendar_snapshot = calendar.snapshot();
    let bounds_snapshot = bounds.snapshot();
    let events_snapshot = events.snapshot();
    let users_snapshot = users.snapshot();
    let orders_snapshot = orders.snapshot();
    let catalog = catalog(events_schema, users_schema, orders_schema)?;
    let provider = SnapshotScanProvider::new([
        (DATABASE_ID, EVENTS_ID, &events_snapshot),
        (DATABASE_ID, USERS_ID, &users_snapshot),
        (DATABASE_ID, ORDERS_ID, &orders_snapshot),
        (DATABASE_ID, TableId::new(4), &bounds_snapshot),
        (DATABASE_ID, CALENDAR_ID, &calendar_snapshot),
    ])
    .map_err(|error| format!("create snapshot provider: {error}"))?;

    let cases = oracle_cases();
    if cases.len() != EXPECTED_CASES {
        return Err(format!(
            "oracle generator produced {} cases, expected {EXPECTED_CASES}",
            cases.len()
        ));
    }
    let mysql_results = oracle_transport::execute_all(&mysql, &cases)?;
    let older = oracle_versions::older(&mysql)?;
    oracle_versions::check_all_named(&cases)?;
    let known = oracle_ledger::load()?;
    let mut listed = BTreeSet::new();
    let mut warnings = Vec::new();
    let mut known_failed = BTreeSet::new();
    let mut held_to_84 = BTreeSet::new();
    let mut failures = Vec::new();
    let mut outcomes = Vec::new();
    for (index, (case, expected)) in cases.iter().zip(&mysql_results).enumerate() {
        let expected = match expected {
            Ok(rows) => rows,
            Err(error) => {
                failures.push(error.clone());
                outcomes.push(serde_json::json!({"id":oracle_transport::case_id(case),"family":case.family,"sql":case.sql,"status":"MYSQL_REJECTED","error":error}));
                continue;
            }
        };
        let changed = oracle_versions::changed(case);
        let expected = &match changed.map(|changed| changed.expected(case, expected, older)) {
            Some(Ok(answer)) => answer,
            Some(Err(error)) => {
                outcomes.push(serde_json::json!({"id":oracle_transport::case_id(case),"family":case.family,"sql":case.sql,"status":"MYSQL_CHANGED","error":error}));
                failures.push(error);
                continue;
            }
            None => expected.clone(),
        };
        let held = changed.filter(|_| older);
        if let Some(changed) = held {
            held_to_84.insert(oracle_transport::case_id(case));
            println!("held to MySQL 8.4, {}: {}", changed.reason, case.sql);
        }
        assert!(
            pintail_exec::set_session_time_zone(Some(oracle_calendar::session_zone(case.family))),
            "session zone of {}",
            case.family
        );
        let actual = pintail_sql::with_parse_mode(
            pintail_sql::ParseMode::from_sql_mode(case.sql_mode),
            || execute_pintail(&case.sql, &catalog, &provider),
        );
        assert!(pintail_exec::set_session_time_zone(None));
        let id = oracle_transport::case_id(case);
        let entry = known.get(&id);
        if let Some(entry) = entry {
            listed.insert(id.clone());
            if entry.sql != case.sql {
                failures.push(format!(
                    "known failure {id} lists different SQL than case {index}: {}",
                    entry.sql
                ));
            }
        }
        let pass = actual
            .as_ref()
            .is_ok_and(|a| oracle_rows_equal(a, expected, case.ordered));
        outcomes.push(serde_json::json!({
            "id": id, "family": case.family, "sql": case.sql,
            "status": match (pass, entry.is_some()) {
                (true, false) if held.is_some() => oracle_versions::HELD,
                (true, false) => "PASS",
                (false, false) => "FAIL",
                (false, true) => "KNOWN_FAILURE",
                (true, true) => "STALE_KNOWN_FAILURE",
            },
            "expected": expected, "actual": actual.as_ref().ok(), "error": actual.as_ref().err(),
        }));
        if let Some(entry) = entry {
            if pass {
                failures.push(format!(
                    "case {index} ({})\nSQL: {}\nnow matches MySQL but is listed as a known failure; \
                     remove {id} from oracle_known_failures.json",
                    case.family, case.sql
                ));
            } else {
                known_failed.insert(id.clone());
                warnings.push(format!(
                    "case {index} ({}): {} [{}]\nSQL: {}",
                    case.family, entry.reason, entry.limitation, case.sql
                ));
            }
            continue;
        }
        match actual {
            Err(error) => failures.push(format!(
                "case {index} ({})\nSQL: {}\nPintail execution error: {error}",
                case.family, case.sql
            )),
            Ok(actual) if !oracle_rows_equal(&actual, expected, case.ordered) => {
                failures.push(format!(
                    "case {index} ({})\nSQL: {}\nMySQL: {expected:?}\nPintail: {actual:?}",
                    case.family, case.sql
                ));
            }
            Ok(_) => {}
        }
    }
    for id in known.keys().filter(|id| !listed.contains(*id)) {
        failures.push(format!("known failure {id} names no case in the corpus"));
    }
    for warning in &warnings {
        println!("WARN known failure, {warning}");
    }
    oracle_transport::write_outcomes(&mysql, &cases, &outcomes)?;
    if failures.is_empty() {
        export_oracle_evidence(
            &mysql,
            &cases,
            &known_failed,
            &held_to_84,
            evidence.as_ref(),
        )?;
        println!(
            "{} of {EXPECTED_CASES} generated and hand-written queries matched {}; {} reviewed known failure(s) warned, {} held to MySQL 8.4",
            EXPECTED_CASES - warnings.len() - held_to_84.len(),
            mysql.image,
            warnings.len(),
            held_to_84.len()
        );
        Ok(())
    } else {
        Err(format!(
            "{} of {EXPECTED_CASES} differential case(s) failed, showing at most 40:\n{}",
            failures.len(),
            failures[..failures.len().min(40)].join("\n\n")
        ))
    }
}

struct OracleRunProvenance {
    root: std::path::PathBuf,
    commit: String,
}

impl OracleRunProvenance {
    fn git(&self, args: &[&str]) -> Result<String, String> {
        let output = checked_output(
            Command::new("git").current_dir(&self.root).args(args),
            "oracle provenance",
        )?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn capture(root: std::path::PathBuf) -> Result<Self, String> {
        let mut provenance = Self {
            root,
            commit: String::new(),
        };
        provenance.commit = provenance.git(&["rev-parse", "HEAD"])?;
        provenance.verify()?;
        Ok(provenance)
    }

    fn verify(&self) -> Result<(), String> {
        if !self.git(&["status", "--porcelain"])?.is_empty()
            || self.git(&["rev-parse", "HEAD"])? != self.commit
        {
            return Err(
                "oracle evidence requires a clean, unchanged checkout throughout the run".into(),
            );
        }
        Ok(())
    }
}

#[test]
fn oracle_evidence_rejects_dirty_starts_and_changes_during_the_run() {
    let directory = tempfile::tempdir().expect("repository");
    let setup = OracleRunProvenance {
        root: directory.path().to_owned(),
        commit: String::new(),
    };
    setup.git(&["init", "--quiet"]).expect("init");
    setup
        .git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ])
        .expect("commit");
    let run = OracleRunProvenance::capture(directory.path().to_owned()).expect("clean start");
    std::fs::write(directory.path().join("engine.rs"), "changed").expect("edit");
    assert!(OracleRunProvenance::capture(directory.path().to_owned()).is_err());
    assert!(run.verify().is_err());
    setup.git(&["add", "engine.rs"]).expect("add");
    setup
        .git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "changed engine",
        ])
        .expect("commit");
    assert!(
        run.verify().is_err(),
        "a newly clean commit is not the measured revision"
    );
}

/// Written only after every fixed-corpus comparison succeeds. The compiled-in
/// source hash ties generated SQL and fixture data to the exact test source.
fn export_oracle_evidence(
    mysql: &MysqlContainer,
    cases: &[OracleCase],
    known_failed: &BTreeSet<String>,
    held_to_84: &BTreeSet<String>,
    evidence: Option<&(String, OracleRunProvenance)>,
) -> Result<(), String> {
    let Some((path, provenance)) = evidence else {
        return Ok(());
    };
    provenance.verify()?;
    let version = mysql.query_batch("SELECT VERSION();")?;
    let mut corpus_hash = String::with_capacity(64);
    for byte in Sha256::digest(include_str!("mysql_oracle.rs").as_bytes()) {
        write!(corpus_hash, "{byte:02x}").expect("write digest to string");
    }
    let report = serde_json::json!({
        "schemaVersion": 1,
        "verdict": "PASS",
        "commit": provenance.commit,
        "cleanTree": true,
        "measuredAt": chrono::Utc::now().to_rfc3339(),
        "source": format!("MySQL {} ({})", version.trim(), mysql.image),
        "corpusSha256": corpus_hash,
        "expectedCases": EXPECTED_CASES,
        "comparator": "typed NULL and bytes; approximate types on both sides only: tolerance 16 * f64::EPSILON * max(1, abs(actual), abs(expected)); ordered rows compared in order, otherwise as bags",
        "cases": cases.iter().enumerate().map(|(index, case)| serde_json::json!({
            "name": format!("{index:04}:{}", case.family),
            "sql": case.sql,
            "ordered": case.ordered,
            // A reviewed known failure is recorded as one, never as a pass,
            // and so is an answer that is not this server's.
            "status": match oracle_transport::case_id(case) {
                id if known_failed.contains(&id) => "KNOWN_FAILURE",
                id if held_to_84.contains(&id) => oracle_versions::HELD,
                _ => "PASS",
            },
        })).collect::<Vec<_>>(),
    });
    let text = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
    std::fs::write(path, format!("{text}\n"))
        .map_err(|error| format!("write oracle evidence: {error}"))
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

/// The optimizer settings a family's `MySQL` side runs under, where the
/// defaults answer the question wrongly.
///
/// A correlated `IN` or `EXISTS` in an outer join's ON condition: `MySQL`
/// 8.4 with semi-join transformations on materializes the subquery without
/// its own non-correlated filters, so the join matches rows the subquery
/// excludes - a subquery keeping one of a user's three orders matched all
/// three. With `semijoin=off` the source answers the statement as written,
/// and that answer is the reference.
fn mysql_optimizer_switch(family: &str) -> Option<&'static str> {
    (family == "outer join-condition subquery").then_some("semijoin=off")
}

fn execute_mysql_cases(
    mysql: &MysqlContainer,
    cases: &[OracleCase],
) -> Result<Vec<Vec<Vec<OracleValue>>>, String> {
    oracle_transport::execute(mysql, cases)
}

/// The names and type classes (see `oracle_transport::type_class`) of the
/// columns Pintail answers `sql` with, as the wire would describe them.
fn pintail_shape(
    sql: &str,
    catalog: &CatalogSnapshot,
) -> Result<Vec<(String, &'static str)>, String> {
    let statement = parse_statement(sql).map_err(|error| format!("parse: {error}"))?;
    let bound = pintail_sql::with_source_indexes(catalog, &oracle_calendar::indexes(), || {
        Binder::new(catalog, Some("app")).bind(&statement)
    })
    .map_err(|error| format!("bind: {error}"))?;
    let visible = bound.projection.len() - bound.hidden_sort_columns;
    Ok(bound.projection[..visible]
        .iter()
        .map(|column| {
            let class = match column.expr.data_type {
                Some(
                    DataType::Boolean
                    | DataType::Int8
                    | DataType::Int16
                    | DataType::Int32
                    | DataType::Int64,
                ) => "integer",
                Some(DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64) => {
                    "unsigned integer"
                }
                Some(DataType::Year) => "year",
                Some(DataType::Decimal { .. }) => "decimal",
                Some(DataType::Float32 | DataType::Float64) => "double",
                Some(DataType::Json) => "json",
                Some(DataType::Date32) => "date",
                Some(DataType::DateTime64 { .. }) => "datetime",
                Some(DataType::Time64 { .. }) => "time",
                None => "null",
                _ => "text",
            };
            (column.name.clone(), class)
        })
        .collect())
}

fn execute_pintail(
    sql: &str,
    catalog: &CatalogSnapshot,
    provider: &SnapshotScanProvider<'_>,
) -> Result<Vec<Vec<OracleValue>>, String> {
    let statement = parse_statement(sql).map_err(|error| format!("parse: {error}"))?;
    // The fixture's one secondary index, as the probe reports the source's.
    let bound = pintail_sql::with_source_indexes(catalog, &oracle_calendar::indexes(), || {
        Binder::new(catalog, Some("app")).bind(&statement)
    })
    .map_err(|error| format!("bind: {error}"))?;
    let logical = Optimizer::optimize(LogicalPlanner::plan(bound));
    let physical = PhysicalPlanner::plan(logical, Collation::default())
        .map_err(|error| format!("physical plan: {error}"))?;
    let mut execution = Execution::start(physical, provider, MEMORY_LIMIT, Collation::default())
        .map_err(|error| format!("start execution: {error}"))?;
    let mut rows = Vec::new();
    while let Some(batch) = execution
        .next_batch()
        .map_err(|error| format!("execute: {error}"))?
    {
        for row in batch.selection().selected_rows() {
            let values = batch
                .columns()
                .iter()
                .map(|column| {
                    column
                        .value(row)
                        .map(canonical_value)
                        .ok_or_else(|| "result row falls outside a column vector".to_owned())
                })
                .collect::<Result<Vec<_>, _>>()?;
            rows.push(values);
        }
    }
    Ok(rows)
}

fn oracle_rows_equal(
    actual: &[Vec<OracleValue>],
    expected: &[Vec<OracleValue>],
    ordered: bool,
) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    if ordered {
        return actual
            .iter()
            .zip(expected)
            .all(|(actual, expected)| oracle_row_equal(actual, expected));
    }
    let mut matched = vec![false; expected.len()];
    actual.iter().all(|actual| {
        let Some(index) = expected
            .iter()
            .enumerate()
            .find(|(index, expected)| !matched[*index] && oracle_row_equal(actual, expected))
            .map(|(index, _)| index)
        else {
            return false;
        };
        matched[index] = true;
        true
    })
}

fn oracle_row_equal(actual: &[OracleValue], expected: &[OracleValue]) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected)
            .all(|(a, e)| oracle_values_equal(a, e))
}

fn oracle_values_equal(actual: &OracleValue, expected: &OracleValue) -> bool {
    match (actual, expected) {
        (OracleValue::Null, OracleValue::Null) => true,
        (OracleValue::Binary(a), OracleValue::Binary(e)) => a == e,
        (OracleValue::Exact(a), OracleValue::Exact(e)) => a == e,
        // The text and binary carriers share byte identity, not lossy decoding.
        (OracleValue::Exact(a), OracleValue::Binary(e)) => a.as_bytes() == e,
        (OracleValue::Binary(a), OracleValue::Exact(e)) => a == e.as_bytes(),
        (OracleValue::Float(a), OracleValue::Float(e)) => {
            if a == e {
                return true;
            }
            let (Ok(a), Ok(e)) = (a.parse::<f64>(), e.parse::<f64>()) else {
                return false;
            };
            let scale = a.abs().max(e.abs()).max(1.0);
            (a - e).abs() <= f64::EPSILON * 16.0 * scale
        }
        _ => false,
    }
}

fn canonical_value(value: &Value) -> OracleValue {
    match value {
        Value::Null => OracleValue::Null,
        Value::Boolean(value) => OracleValue::Exact(u8::from(*value).to_string()),
        Value::Int64(value) => OracleValue::Exact(value.to_string()),
        Value::UInt64(value) => OracleValue::Exact(value.to_string()),
        Value::Float64(value) => OracleValue::Float(value.get().to_string()),
        // The oracle compares what MySQL displays, and MySQL displays an
        // ENUM as its label.
        Value::Utf8(value) | Value::Enum { label: value, .. } => OracleValue::Exact(value.clone()),
        Value::DecimalAverage(average) => {
            let value = &average.label;
            OracleValue::Exact(value.clone())
        }
        Value::Binary(value) => OracleValue::Binary(value.clone()),
    }
}

#[allow(clippy::too_many_lines)]
fn oracle_cases() -> Vec<OracleCase> {
    let mut cases = Vec::with_capacity(EXPECTED_CASES);
    for value in 0..90 {
        cases.push(OracleCase {
            sql_mode: "",
            family: "arithmetic and predicates",
            sql: format!(
                "SELECT {value} + 7, {value} * 3, {value} % 7, \
                 {value} BETWEEN 10 AND 80, {value} IN (3, 17, 42, 88)"
            ),
            ordered: true,
        });
    }
    for value in 0..90 {
        cases.push(OracleCase {
            sql_mode: "",
            family: "strings",
            sql: format!(
                "SELECT CONCAT(LOWER('MiXeD'), '-', {value}), \
                 SUBSTRING('abcdef', 2, 3), TRIM('  pintail  '), \
                 REPLACE('a-b-c', '-', '_'), LEFT('abcdef', 3), \
                 RIGHT('abcdef', 2), LOCATE('tail', 'pintail'), \
                 CONVERT({value}, CHAR), CONVERT('MiXeD' USING utf8mb4)"
            ),
            ordered: true,
        });
    }
    for value in 0..90 {
        cases.push(OracleCase {
            sql_mode: "",
            family: "conditionals and nulls",
            sql: format!(
                "SELECT IF({value} % 2 = 0, 'even', 'odd'), \
                 CASE WHEN {value} < 25 THEN 'low' \
                      WHEN {value} < 75 THEN 'mid' ELSE 'high' END, \
                 IFNULL(NULL, {value}), COALESCE(NULL, NULL, {value} + 1), \
                 NULLIF({value} % 5, 0)"
            ),
            ordered: true,
        });
    }
    for value in 0..90 {
        let days = value % 28;
        cases.push(OracleCase {
            sql_mode: "",
            family: "date and time",
            sql: format!(
                "SELECT DATE_ADD('2024-01-01', INTERVAL {days} DAY), \
                 DATE_SUB('2024-03-01', INTERVAL {days} DAY), \
                 DATEDIFF(DATE_ADD('2024-01-01', INTERVAL {days} DAY), '2024-01-01'), \
                 YEAR('2024-02-29'), MONTH('2024-02-29'), DAY('2024-02-29'), \
                 DATE_FORMAT('2024-02-29 12:34:56', '%Y-%m-%d %H:%i:%s')"
            ),
            ordered: true,
        });
    }
    for value in 0..50 {
        cases.push(OracleCase {
            sql_mode: "",
            family: "constant subqueries",
            sql: format!(
                "SELECT (SELECT {value} + 1), \
                 {value} IN (SELECT 1 UNION ALL SELECT 50 UNION ALL SELECT 99), \
                 {value} NOT IN (SELECT 101 UNION ALL SELECT 102), \
                 (SELECT NULL)"
            ),
            ordered: true,
        });
    }
    for value in 0..25 {
        let threshold = value % 10 + 1;
        let limit = value % 4 + 1;
        let sql = if value % 2 == 0 {
            format!(
                "SELECT id, (SELECT MAX(id) FROM users), \
                 id IN (SELECT id FROM users WHERE id >= {threshold}) \
                 FROM events WHERE id = {threshold} ORDER BY id"
            )
        } else {
            format!(
                "SELECT id, name FROM events \
                 WHERE id IN (SELECT id FROM users WHERE id >= {threshold}) \
                 ORDER BY id LIMIT {limit}"
            )
        };
        cases.push(OracleCase {
            sql_mode: "",
            family: "relational subqueries",
            sql,
            ordered: true,
        });
    }
    for value in 0..25 {
        let threshold = value % 8 + 1;
        cases.push(OracleCase {
            sql_mode: "",
            family: "common table expressions",
            sql: format!(
                "WITH recent (event_id, label, flag) AS (\
                   SELECT id, name, active FROM events WHERE id >= {threshold}\
                 ) \
                 SELECT flag, COUNT(*), MIN(label), MAX(label) FROM recent \
                 GROUP BY flag HAVING COUNT(*) >= 1 ORDER BY flag"
            ),
            ordered: true,
        });
    }
    for value in 0..25 {
        let threshold = value % 10 + 1;
        let limit = value % 4 + 1;
        cases.push(OracleCase {
            sql_mode: "",
            family: "filter and sort",
            sql: format!(
                "SELECT id, name, score FROM events \
                 WHERE id >= {threshold} ORDER BY name DESC LIMIT {limit}"
            ),
            ordered: true,
        });
    }
    for value in 0..25 {
        let threshold = value % 8 + 1;
        cases.push(OracleCase {
            sql_mode: "",
            family: "hash aggregate",
            sql: format!(
                "SELECT active, COUNT(*), SUM(score), AVG(score), \
                 COUNT(DISTINCT score), MIN(name), MAX(name), GROUP_CONCAT(name) \
                 FROM events WHERE id >= {threshold} \
                 GROUP BY active HAVING COUNT(*) >= 1 ORDER BY active"
            ),
            ordered: true,
        });
    }
    for value in 0..25 {
        let threshold = value % 10 + 1;
        let limit = value % 5 + 1;
        cases.push(OracleCase {
            sql_mode: "",
            family: "hash join",
            sql: format!(
                "SELECT e.id, e.name, u.name FROM events AS e \
                 INNER JOIN users AS u ON e.id = u.id \
                 WHERE e.id >= {threshold} ORDER BY e.id LIMIT {limit}"
            ),
            ordered: true,
        });
    }
    for value in 0..22 {
        let limit = value % 3 + 1;
        cases.push(OracleCase {
            sql_mode: "",
            family: "union all",
            sql: format!(
                "SELECT {value} AS value UNION ALL SELECT {} UNION ALL SELECT {} \
                 ORDER BY value LIMIT {limit}",
                value + 2,
                value + 1
            ),
            ordered: true,
        });
    }
    // ENUM semantics, generated over every label and operator: MySQL sorts
    // an ENUM by its declared ordinal but COMPARES it - ranges, BETWEEN,
    // MIN/MAX - as its label string. The declaration order and the
    // alphabetical order disagree everywhere here, so a path applying the
    // wrong rule cannot pass by luck (found live by the e2e gate; the
    // oracle's status column was plain VARCHAR and never saw it).
    for label in ENUM_LABELS {
        for op in [">", ">=", "<", "<=", "=", "<>"] {
            cases.push(OracleCase {
                sql_mode: "",
                family: "enum semantics",
                sql: format!(
                    "SELECT COUNT(*), MIN(status), MAX(status) FROM orders \
                     WHERE status {op} '{label}'"
                ),
                ordered: true,
            });
        }
    }
    for limit in 1..=12 {
        cases.push(OracleCase {
            sql_mode: "",
            family: "enum semantics",
            sql: format!("SELECT id, status FROM orders ORDER BY status, id LIMIT {limit}"),
            ordered: true,
        });
        cases.push(OracleCase {
            sql_mode: "",
            family: "enum semantics",
            sql: format!("SELECT id, status FROM orders ORDER BY status DESC, id LIMIT {limit}"),
            ordered: true,
        });
    }
    for low in ENUM_LABELS {
        for high in ENUM_LABELS {
            cases.push(OracleCase {
                sql_mode: "",
                family: "enum semantics",
                sql: format!(
                    "SELECT COUNT(*) FROM orders WHERE status BETWEEN '{low}' AND '{high}'"
                ),
                ordered: true,
            });
        }
    }
    for sql in [
        "SELECT status, COUNT(*) FROM orders GROUP BY status ORDER BY COUNT(*) DESC, status",
        "SELECT status, COUNT(*) FROM orders GROUP BY status ORDER BY status",
        "SELECT DISTINCT status FROM orders ORDER BY status",
        "SELECT DISTINCT status FROM orders ORDER BY status DESC",
        "SELECT COUNT(*) FROM orders WHERE status IN ('pending', 'delivered')",
        "SELECT COUNT(*) FROM orders WHERE status NOT IN ('shipped')",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "enum semantics",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // Mixed-collation grouping: events.note is general_ci next to the
    // orders columns' 0900_ai_ci, so these fold each key by its own rules.
    // Projections stay spelling-independent (counts only): the reported
    // spelling of a case-insensitively equal group follows scan order,
    // which differs between engines by design (documented gap #10).
    for floor in 1..=12 {
        cases.push(OracleCase {
            sql_mode: "",
            family: "mixed collation grouping",
            sql: format!(
                "SELECT COUNT(*) FROM (SELECT tag, status FROM events e \
                 JOIN orders o ON o.user_id = e.id WHERE o.id >= {floor} \
                 GROUP BY tag, status) g"
            ),
            ordered: true,
        });
    }
    for sql in [
        "SELECT COUNT(DISTINCT tag) FROM events",
        "SELECT COUNT(*) FROM (SELECT tag FROM events GROUP BY tag) g",
        "SELECT COUNT(*) FROM (SELECT tag, status, COUNT(*) AS c FROM events e \
         JOIN orders o ON o.user_id = e.id GROUP BY tag, status HAVING COUNT(*) > 1) g",
        "SELECT COUNT(DISTINCT tag), COUNT(DISTINCT status) FROM events e \
         JOIN orders o ON o.user_id = e.id",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "mixed collation grouping",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // The twelve binder-callable names the coverage report shows no oracle
    // SQL ever exercised - mostly aliases, which is exactly where a rename
    // slips through untested. Over typed columns, not constants, and the
    // two time-of-day names in shapes whose OUTPUT is deterministic.
    for sql in [
        "SELECT id, LEFT(name, 5), RIGHT(name, 2), SUBSTR(name, 3, 4) FROM events ORDER BY id",
        "SELECT id, LCASE(note), UCASE(note), CHARACTER_LENGTH(name) FROM events ORDER BY id",
        "SELECT id, CEILING(total), POW(user_id, 2), CEILING(total / 7) FROM orders ORDER BY id",
        "SELECT id, DAYOFMONTH(placed_at), CHAR(65, 66, 67) FROM orders ORDER BY id",
        "SELECT CURRENT_TIME() >= '00:00:00', CURTIME() <= '24:00:00'",
        "SELECT id, LEFT(note, 2), RIGHT(note, 1) FROM events ORDER BY id",
        "SELECT LCASE(LEFT(status, 4)), COUNT(*) FROM orders GROUP BY LCASE(LEFT(status, 4)) \
         ORDER BY LCASE(LEFT(status, 4))",
        "SELECT id, SUBSTR(name, CHARACTER_LENGTH(name) - 1) FROM users ORDER BY id",
        "SELECT CEILING(AVG(total)), POW(COUNT(*), 2) FROM orders",
        "SELECT id, UCASE(SUBSTR(tag, 1, 3)), CHARACTER_LENGTH(tag) FROM events ORDER BY id",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "alias functions",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // Window functions over the typed tables: no oracle family covered
    // them at all, while the e2e corpus leans on them.
    for sql in [
        "SELECT id, ROW_NUMBER() OVER (ORDER BY total, id) AS r FROM orders ORDER BY r",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY user_id ORDER BY placed_at, id) AS r \
         FROM orders ORDER BY id",
        "SELECT id, status, ROW_NUMBER() OVER (ORDER BY status, id) AS r FROM orders ORDER BY r",
        "SELECT id, SUM(total) OVER (PARTITION BY user_id) AS s FROM orders ORDER BY id",
        "SELECT id, COUNT(*) OVER (PARTITION BY status) AS c FROM orders ORDER BY id",
        "SELECT id, AVG(score) OVER (PARTITION BY active) AS a FROM events ORDER BY id",
        "SELECT id, MIN(placed_at) OVER (PARTITION BY user_id) AS first_order \
         FROM orders ORDER BY id",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY active ORDER BY score DESC, id) AS r \
         FROM events ORDER BY id",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "window functions",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // Typed multi-table diversify: several types and features interacting
    // in one statement, which is what the coverage report asks to grow -
    // JSON next to ENUM next to DECIMAL, correlated subqueries over joins,
    // mixed-collation text riding through aggregation.
    for sql in [
        "SELECT o.id, o.status, e.tag, o.total FROM orders o \
         JOIN events e ON e.id = o.user_id \
         WHERE o.status >= 'pending' AND o.total > 5.00 ORDER BY o.id",
        "SELECT u.id, (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id \
         AND o.status <> 'cancelled') AS live_orders FROM users u ORDER BY u.id",
        "SELECT o.status, COUNT(DISTINCT e.tag), SUM(o.total) FROM orders o \
         JOIN events e ON e.id = o.user_id GROUP BY o.status ORDER BY o.status",
        "SELECT o.id, JSON_EXTRACT(o.meta, '$.score'), o.status FROM orders o \
         WHERE o.meta IS NOT NULL AND o.status IN ('shipped', 'delivered') ORDER BY o.id",
        "SELECT e.tag, MIN(o.placed_at), MAX(o.total) FROM events e \
         JOIN orders o ON o.user_id = e.id GROUP BY e.tag \
         ORDER BY MIN(o.placed_at), MAX(o.total)",
        "SELECT e.name, MIN(o.placed_at), MAX(o.total) FROM events e \
         JOIN orders o ON o.user_id = e.id GROUP BY e.name \
         ORDER BY MIN(o.placed_at), MAX(o.total)",
        "SELECT o.id, o.total, CASE WHEN o.status = 'cancelled' THEN 0.00 ELSE o.total END \
         FROM orders o WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = o.user_id) \
         ORDER BY o.id",
        "SELECT DATE(o.placed_at), COUNT(*), SUM(o.total) FROM orders o \
         WHERE o.status BETWEEN 'delivered' AND 'shipped' \
         GROUP BY DATE(o.placed_at) ORDER BY DATE(o.placed_at)",
        "SELECT u.name, COALESCE((SELECT MAX(o.total) FROM orders o \
         WHERE o.user_id = u.id), 0) FROM users u ORDER BY u.id",
        "SELECT u.name, COUNT(*) FROM orders o JOIN users u ON u.id = o.user_id \
         GROUP BY u.name ORDER BY u.name",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "typed diversify",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // Row-constructor IN, the natural predicate for composite-key tables
    // (a customer needed it to address one; MySQL n=2, Pintail rejected).
    // Desugars to OR-of-AND equalities in the binder; these pin the
    // semantics across types, NOT IN, misses, and single-column tuples.
    for floor in 0..6 {
        cases.push(OracleCase {
            sql_mode: "",
            family: "row constructor IN",
            sql: format!(
                "SELECT COUNT(*) FROM orders WHERE (user_id, status) IN \
                 (({floor}, 'shipped'), ({}, 'pending'), (9, 'nope'))",
                floor + 1
            ),
            ordered: true,
        });
    }
    for sql in [
        "SELECT id, name FROM events WHERE (id, tag) IN ((1, 'red'), (4, 'blue'), (7, 'zzz')) \
         ORDER BY id",
        "SELECT COUNT(*) FROM events WHERE (id, tag) NOT IN ((1, 'red'), (2, 'RED'))",
        "SELECT COUNT(*) FROM orders WHERE (id, user_id, status) IN \
         ((1, 1, 'shipped'), (4, 2, 'cancelled'), (4, 2, 'shipped'))",
        "SELECT COUNT(*) FROM users WHERE (id) IN ((1), (3), (99))",
        "SELECT o.id FROM orders o JOIN users u ON u.id = o.user_id \
         WHERE (o.user_id, o.status) IN ((1, 'shipped'), (3, 'pending')) ORDER BY o.id",
        "SELECT COUNT(*) FROM events WHERE (id, note) IN ((1, 'Alpha'), (3, 'missing'))",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "row constructor IN",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // Date-function predicates the optimizer rewrites into column ranges
    // (`DATE(c) = d` becomes `c >= d AND c < d + 1 day`). Every shape is
    // checked against MySQL on both the rewritten path and the shapes the
    // rewrite deliberately leaves alone: a literal with a time part, an
    // impossible date, a NULL-producing outer join, and midnight rows that
    // sit exactly on a boundary (order 3 is placed at 2024-03-01 00:00:00).
    for sql in [
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) = '2024-03-01' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) <> '2024-03-01' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) < '2024-03-01' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) <= '2024-03-01' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) > '2024-03-01' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) >= '2024-03-01' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE '2024-03-01' >= DATE(o.placed_at) ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) BETWEEN '2024-02-29' AND '2024-03-01' \
         ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) NOT BETWEEN '2024-02-29' AND '2024-03-08' \
         ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) IN ('2024-01-15', '2024-03-01', '2024-12-25') \
         ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) NOT IN ('2024-01-15', '2024-03-01') \
         ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE CAST(o.placed_at AS DATE) = '2024-02-29' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE YEAR(o.placed_at) = 2024 ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE YEAR(o.placed_at) > 2023 AND YEAR(o.placed_at) <= 2024 \
         ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE YEAR(o.placed_at) BETWEEN 2020 AND 2023 ORDER BY o.id",
        "SELECT COUNT(*), COUNT(o.meta), SUM(o.total) FROM orders o \
         WHERE 1 = 1 AND DATE(o.placed_at) BETWEEN '2024-01-01' AND '2024-06-30'",
        "SELECT COUNT(DISTINCT o.status) FROM orders o \
         WHERE DATE(o.placed_at) BETWEEN '2024-01-01' AND '2024-06-30' AND o.status IS NOT NULL",
        "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.id > 3 \
         WHERE DATE(o.placed_at) = '2024-06-15' OR o.id IS NULL ORDER BY u.id, o.id",
        "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.id > 3 \
         WHERE DATE(o.placed_at) <> '2024-06-15' ORDER BY u.id, o.id",
        "SELECT u.id, COUNT(o.id) FROM users u LEFT JOIN orders o \
         ON o.user_id = u.id AND DATE(o.placed_at) >= '2024-03-01' GROUP BY u.id ORDER BY u.id",
        "SELECT o.id FROM orders o WHERE NOT (DATE(o.placed_at) BETWEEN '2024-02-01' AND '2024-06-30') \
         ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) = '2024-03-01 00:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) <> '2024-03-01 00:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) BETWEEN '2024-02-29 00:00:00' \
         AND '2024-03-01 00:00:00.000' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) IN ('2024-03-01 00:00:00', '2024-06-15') \
         ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) = '2024-01-15 10:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) <> '2024-01-15 10:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) < '2024-03-01 10:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) <= '2024-03-01 10:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) > '2024-03-01 10:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) >= '2024-03-01 10:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) BETWEEN '2024-02-29 10:00:00' \
         AND '2024-03-08 10:00:00' ORDER BY o.id",
        "SELECT o.id FROM orders o WHERE DATE(o.placed_at) = DATE('2024-03-01 18:30:00') ORDER BY o.id",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "temporal predicate rewrites",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // Literals carried across join equalities so the other side's scan can
    // prune: `WHERE u.id = 2 ... JOIN orders o ON o.user_id = u.id` derives
    // `o.user_id = 2`. Every direction rule has a case that would answer
    // wrongly if the rule were relaxed: a LEFT join must keep and null-extend
    // its preserved rows, an ON-clause constant on the null-supplying side
    // must not filter the preserved side, ANTI must not gain matches, a
    // self-join must not confuse its two instances, and mismatched types
    // must not share a literal.
    for sql in [
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id WHERE u.id = 2 ORDER BY o.id",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id WHERE o.user_id = 2 ORDER BY o.id",
        "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id WHERE u.id = 8 ORDER BY o.id",
        "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id WHERE u.id IN (2, 8) \
         ORDER BY u.id, o.id",
        "SELECT u.id, COUNT(o.id) FROM users u LEFT JOIN orders o \
         ON o.user_id = u.id AND o.user_id = 2 GROUP BY u.id ORDER BY u.id",
        "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id WHERE o.user_id = 2 \
         ORDER BY o.id",
        "SELECT u.id, o.id, e.id FROM users u JOIN orders o ON o.user_id = u.id \
         LEFT JOIN events e ON e.id = u.id WHERE u.id = 4 ORDER BY o.id, e.id",
        "SELECT a.id, b.id FROM orders a JOIN orders b ON b.user_id = a.user_id \
         WHERE a.user_id = 2 AND a.id < b.id ORDER BY a.id, b.id",
        "SELECT u.id FROM users u WHERE u.id = 3 AND EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id)",
        "SELECT u.id FROM users u WHERE u.id IN (3, 8) \
         AND NOT EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id) ORDER BY u.id",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.id = u.id WHERE u.id = 3 ORDER BY o.id",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id WHERE u.id = '2' ORDER BY o.id",
        "SELECT u.name, o.status, COUNT(*) FROM users u JOIN orders o ON o.user_id = u.id \
         JOIN events e ON e.id = o.user_id WHERE e.id = 1 GROUP BY u.name, o.status ORDER BY o.status",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "join constant propagation",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    // The derived constant must stop where pushdown stops. Each derived
    // table here holds a LIMIT, a window, an aggregate or a set operation
    // that would answer differently if a filter reached the scan beneath
    // it, and each outer join, comma join, RIGHT join and subquery shape
    // pins one rule of the propagation pass against MySQL.
    for sql in [
        "SELECT u.id, d.user_id FROM users u JOIN (SELECT user_id FROM orders ORDER BY id LIMIT 3) d \
         ON d.user_id = u.id WHERE u.id = 2 ORDER BY d.user_id",
        "SELECT u.id, d.rn FROM users u \
         JOIN (SELECT user_id, ROW_NUMBER() OVER (ORDER BY id) AS rn FROM orders) d \
         ON d.user_id = u.id WHERE u.id = 3 ORDER BY d.rn",
        "SELECT u.id, d.n FROM users u JOIN (SELECT user_id, COUNT(*) OVER () AS n FROM orders) d \
         ON d.user_id = u.id WHERE u.id = 3 ORDER BY d.n",
        "SELECT u.id, d.c FROM users u JOIN (SELECT user_id, COUNT(*) AS c FROM orders GROUP BY user_id) d \
         ON d.user_id = u.id WHERE u.id = 2",
        "SELECT u.id FROM users u JOIN (SELECT DISTINCT user_id FROM orders) d ON d.user_id = u.id \
         WHERE u.id = 2",
        "SELECT u.id, d.total FROM users u \
         JOIN (SELECT user_id, total FROM orders ORDER BY total DESC LIMIT 2) d \
         ON d.user_id = u.id WHERE u.id = 4 ORDER BY d.total",
        "WITH top AS (SELECT user_id FROM orders ORDER BY id LIMIT 2) \
         SELECT u.id FROM users u JOIN top t ON t.user_id = u.id WHERE u.id = 1",
        "SELECT u.id, d.k FROM users u \
         JOIN (SELECT user_id AS k FROM orders UNION ALL SELECT id FROM events) d ON d.k = u.id \
         WHERE u.id = 2 ORDER BY d.k",
        "SELECT u.id, d.user_id FROM users u \
         JOIN (SELECT user_id FROM orders WHERE status = 'shipped' ORDER BY id LIMIT 2) d \
         ON d.user_id = u.id WHERE u.id = 1 ORDER BY d.user_id",
        "SELECT u.id, o.id FROM users u, orders o WHERE o.user_id = u.id AND u.id = 2 ORDER BY o.id",
        "SELECT u.id, o.id FROM orders o RIGHT JOIN users u ON o.user_id = u.id WHERE u.id = 8 \
         ORDER BY o.id",
        "SELECT u.id, o.id FROM orders o RIGHT JOIN users u ON o.user_id = u.id AND o.user_id = 2 \
         ORDER BY u.id, o.id",
        "SELECT u.id, o.id, e.id FROM users u JOIN orders o ON o.user_id = u.id \
         JOIN events e ON e.id = o.user_id WHERE o.user_id = 3 ORDER BY o.id, e.id",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id AND o.status = 'shipped' \
         WHERE u.id = 1 ORDER BY o.id",
        "SELECT u.id, o.id, e.id FROM events e JOIN users u ON u.id = e.id \
         JOIN orders o ON o.user_id = u.id WHERE e.id = 3 ORDER BY o.id",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id WHERE u.id = 2 OR u.id = 3 \
         ORDER BY u.id, o.id",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id WHERE u.id IN (2, 3) \
         ORDER BY u.id, o.id",
        "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id WHERE u.id = NULL",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id <=> u.id WHERE u.id = 2 ORDER BY o.id",
        "SELECT u.id, COUNT(*) FROM users u JOIN orders o ON o.user_id <> u.id WHERE u.id = 2 \
         GROUP BY u.id",
        "SELECT a.id, b.id FROM orders a JOIN orders b ON b.total = a.total \
         WHERE a.total = 10.50 AND a.id <> b.id ORDER BY a.id, b.id",
        "SELECT a.id, b.id FROM orders a JOIN orders b ON b.placed_at = a.placed_at \
         WHERE a.placed_at = '2024-01-15 10:00:00' ORDER BY a.id, b.id",
        "SELECT u.id, e.id FROM users u JOIN events e ON e.name = u.name WHERE u.name = 'user-01' \
         ORDER BY e.id",
        "SELECT a.id, b.id FROM orders a JOIN orders b ON b.status = a.status \
         WHERE a.status = 'shipped' AND a.id < b.id ORDER BY a.id, b.id",
        "SELECT u.id, COUNT(o.id) AS c FROM users u LEFT JOIN orders o ON o.user_id = u.id \
         WHERE u.id IN (2, 8) GROUP BY u.id HAVING c >= 0 ORDER BY u.id",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id \
         WHERE u.id = 1 AND DATE(o.placed_at) = '2024-01-15' ORDER BY o.id",
        "SELECT u.id, o.id, e.id FROM users u LEFT JOIN orders o ON o.user_id = u.id \
         JOIN events e ON e.id = u.id WHERE u.id = 5 ORDER BY o.id, e.id",
        "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id \
         WHERE u.id = 8 AND o.id IS NULL",
        "SELECT u.id FROM users u WHERE u.id = 2 \
         AND EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id AND o.status = 'shipped')",
        "SELECT u.id, (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id) FROM users u WHERE u.id = 2",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id = u.id WHERE u.id = 1 \
         ORDER BY o.id DESC LIMIT 1",
        "SELECT u.id, o.id FROM users u JOIN orders o ON o.user_id + 0 = u.id WHERE u.id = 2 ORDER BY o.id",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "join constant propagation boundaries",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    for (unit, full) in [
        ("YEAR_MONTH", "1-2"),
        ("DAY_HOUR", "1 2"),
        ("DAY_MINUTE", "1 2:3"),
        ("DAY_SECOND", "1 2:3:4"),
        ("HOUR_MINUTE", "2:3"),
        ("HOUR_SECOND", "2:3:4"),
        ("MINUTE_SECOND", "3:4"),
    ] {
        for literal in [
            full.to_owned(),
            format!("-{full}"),
            format!("+{full}"),
            "2".to_owned(),
            "1.2".to_owned(),
            format!("{full}.5"),
            String::new(),
        ] {
            cases.push(OracleCase {
        sql_mode: "",
                family: "compound interval literals",
                sql: format!("SELECT DATE_ADD('2024-02-29', INTERVAL '{literal}' {unit}), DATE_SUB('2024-02-29 12:00:00', INTERVAL '{literal}' {unit})"),
                ordered: true,
            });
        }
    }
    for (sql_mode, sql) in [
        (
            "ANSI_QUOTES",
            r#"SELECT "name" FROM events ORDER BY id LIMIT 2"#,
        ),
        (
            "PIPES_AS_CONCAT",
            "SELECT 'a' || 'b', NULL || 'x', 1 + 2 || 3",
        ),
        ("PIPES_AS_CONCAT", "SELECT 2 * 3 || 4, 'x' || 'y' || 'z'"),
        ("NO_BACKSLASH_ESCAPES", r"SELECT 'a\nb', 'it''s', '\'"),
        (
            "ANSI_QUOTES,PIPES_AS_CONCAT",
            r#"SELECT "name" || '!' FROM events WHERE id=2"#,
        ),
        (
            "ANSI_QUOTES,NO_BACKSLASH_ESCAPES",
            r#"SELECT "name", '\' FROM events WHERE id=2"#,
        ),
        (
            "PIPES_AS_CONCAT,NO_BACKSLASH_ESCAPES",
            r"SELECT 'a\' || 'b'",
        ),
        (
            "ANSI_QUOTES,PIPES_AS_CONCAT,NO_BACKSLASH_ESCAPES",
            r#"SELECT "name" || '\' FROM events WHERE id=2"#,
        ),
    ] {
        cases.push(OracleCase {
            family: "session lexical modes",
            sql_mode,
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    for function in ["ROUND", "CEIL", "FLOOR"] {
        cases.push(OracleCase { sql_mode: "", family: "exact integer rounding", sql: format!("SELECT {function}(CAST(9223372036854775807 AS SIGNED)), {function}(CAST(18446744073709551615 AS UNSIGNED))"), ordered: true });
    }
    cases.extend(hand_written_cases());
    cases.extend(oracle_boundaries::cases());
    cases.extend(oracle_calendar::cases());
    cases.extend(oracle_lateral::cases());
    cases.extend(oracle_json_table::cases());
    for corpus in [
        include_str!("support/oracle_reviewed_cases.json"),
        include_str!("support/oracle_seed_cases.json"),
    ] {
        let document: serde_json::Value =
            serde_json::from_str(corpus).expect("reviewed corpus JSON");
        for case in document["cases"].as_array().expect("case array") {
            cases.push(OracleCase {
                sql: case["sql"].as_str().expect("case SQL").into(),
                sql_mode: match case["sqlMode"].as_str().expect("case mode") {
                    "" => "",
                    "NO_UNSIGNED_SUBTRACTION" => "NO_UNSIGNED_SUBTRACTION",
                    _ => panic!("unknown reviewed SQL mode"),
                },
                family: match case["family"].as_str().expect("case family") {
                    "reviewed-nullable-decimal" => "reviewed-nullable-decimal",
                    "reviewed-quantified-subquery" => "reviewed-quantified-subquery",
                    "reviewed-collation-json" => "reviewed-collation-json",
                    "reviewed-cte-window" => "reviewed-cte-window",
                    "seed-minimized" => "seed-minimized",
                    _ => panic!("unknown reviewed family"),
                },
                ordered: case["ordered"].as_bool().expect("reviewed ordering"),
            });
        }
    }
    cases.extend(oracle_operators::cases());
    cases
}

#[allow(clippy::too_many_lines)]
fn hand_written_cases() -> Vec<OracleCase> {
    let ordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: true,
    };
    let unordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: false,
    };
    vec![
        // Nested rows beside a row subquery, compared as wholes and by =.
        ordered("row and extreme forms", "SELECT ((1, 2), 3) < ((SELECT 1, 2), 4)"),
        ordered("row and extreme forms", "SELECT ((1, 2), 3) <> ((SELECT 1, 2), 4)"),
        ordered("row and extreme forms", "SELECT ((SELECT 1, 2), 3) < ((1, 2), 4)"),
        ordered("row and extreme forms", "SELECT (1, 2) < (SELECT 1, 3)"),
        ordered("row and extreme forms", "SELECT ((1, 2), 3) = ((SELECT 1, 2), 3)"),
        ordered("row and extreme forms", "SELECT id FROM orders WHERE ((id, user_id), 1) > ((SELECT 3, 0), 0) ORDER BY id"),
        // Rows compared as wholes, with hex and bit literals, nested rows
        // and truth values; GREATEST and LEAST under an explicit utf8mb4_bin.
        ordered("row and extreme forms", "SELECT (5, 1) < (0x0A, 0)"),
        ordered("row and extreme forms", "SELECT (5, 1) > (b'1010', 0)"),
        ordered("row and extreme forms", "SELECT ((1, 2), 3) <> ((1, 3), 3)"),
        ordered("row and extreme forms", "SELECT ((1, 2), 3) < ((1, 2), 4)"),
        ordered("row and extreme forms", "SELECT id FROM orders WHERE (id, user_id) > (0x03, 0) ORDER BY id"),
        ordered("row and extreme forms", "SELECT id, (id > 1, id) < (TRUE, 5) FROM orders ORDER BY id"),
        ordered("row and extreme forms", "SELECT GREATEST('a' COLLATE utf8mb4_bin, 'B' COLLATE utf8mb4_bin)"),
        ordered("row and extreme forms", "SELECT LEAST('a' COLLATE utf8mb4_bin, 'B' COLLATE utf8mb4_bin, 'c')"),
        // An alias of a truth value - a comparison, IN, LIKE, IS NULL, AND,
        // OR, NOT - read back in HAVING (with and without GROUP BY) and in
        // ORDER BY, with no JSON anywhere.
        ordered("truth alias", "SELECT id, total > 20 AS p FROM orders HAVING p ORDER BY id"),
        ordered("truth alias", "SELECT id, total = 25.5 AS p FROM orders HAVING p > 0 ORDER BY id"),
        ordered("truth alias", "SELECT id, total < 20 AS p FROM orders HAVING p = 1 ORDER BY id"),
        ordered("truth alias", "SELECT id, user_id IN (1, 3) AS p FROM orders HAVING p ORDER BY id"),
        ordered("truth alias", "SELECT id, status LIKE 's%' AS p FROM orders HAVING NOT p ORDER BY id"),
        ordered("truth alias", "SELECT id, meta IS NULL AS p FROM orders HAVING p ORDER BY id"),
        ordered("truth alias", "SELECT id, total > 20 AND user_id > 2 AS p FROM orders HAVING p ORDER BY id"),
        ordered("truth alias", "SELECT id, total > 50 OR user_id = 1 AS p FROM orders HAVING p ORDER BY id"),
        ordered("truth alias", "SELECT id, NOT total > 20 AS p FROM orders HAVING p ORDER BY id"),
        ordered("truth alias", "SELECT id, label, label = BINARY 'stra\u{df}e' AS t FROM events HAVING t > 0 ORDER BY id"),
        ordered("truth alias", "SELECT id, label, label = 'strasse' AS t FROM events HAVING t > 0 ORDER BY id"),
        ordered("truth alias", "SELECT user_id, COUNT(*) > 1 AS p FROM orders GROUP BY user_id HAVING p ORDER BY user_id"),
        ordered("truth alias", "SELECT user_id, MAX(total) < 50 AS p FROM orders GROUP BY user_id HAVING p > 0 ORDER BY user_id"),
        ordered("truth alias", "SELECT user_id, user_id IN (1, 2) AS p FROM orders GROUP BY user_id HAVING NOT p ORDER BY user_id"),
        ordered("truth alias", "SELECT user_id, MAX(status) LIKE 'p%' AS p FROM orders GROUP BY user_id HAVING p ORDER BY user_id"),
        ordered("truth alias", "SELECT user_id, MAX(meta) IS NULL AS p FROM orders GROUP BY user_id HAVING p = 0 ORDER BY user_id"),
        ordered("truth alias", "SELECT user_id, COUNT(*) > 1 AND SUM(total) > 50 AS p FROM orders GROUP BY user_id HAVING p ORDER BY user_id"),
        ordered("truth alias", "SELECT user_id, COUNT(*) > 2 OR MIN(total) < 20 AS p FROM orders GROUP BY user_id HAVING p ORDER BY user_id"),
        ordered("truth alias", "SELECT user_id, NOT COUNT(*) > 1 AS p FROM orders GROUP BY user_id HAVING p ORDER BY user_id"),
        ordered("truth alias", "SELECT id, total > 20 AS p FROM orders ORDER BY p, id"),
        ordered("truth alias", "SELECT id, user_id IN (1, 3) AS p FROM orders ORDER BY p DESC, id"),
        ordered("truth alias", "SELECT id, status LIKE 's%' AS p FROM orders ORDER BY NOT p, id"),
        ordered("truth alias", "SELECT id, meta IS NULL AS p FROM orders ORDER BY p, id"),
        ordered("truth alias", "SELECT id, total > 20 AND user_id > 2 AS p FROM orders ORDER BY p DESC, id"),
        // JSON string results collate utf8mb4_bin in MySQL - case-SENSITIVE
        // comparison and grouping, losing only to a real column's collation.
        // The customer's repro plus the coercibility ladder, measured live.
        ordered(
            "json bin collation",
            "SELECT JSON_UNQUOTE(JSON_EXTRACT('{\\\"k\\\":\\\"A\\\"}','$.k')) = JSON_UNQUOTE(JSON_EXTRACT('{\\\"k\\\":\\\"a\\\"}','$.k'))",
        ),
        ordered(
            "json bin collation",
            "SELECT JSON_UNQUOTE(JSON_EXTRACT('{\\\"k\\\":\\\"A\\\"}','$.k')) = 'a'",
        ),
        ordered(
            "json bin collation",
            "SELECT JSON_UNQUOTE(JSON_EXTRACT('{\\\"k\\\":\\\"A\\\"}','$.k')) = 'A'",
        ),
        unordered(
            "json bin collation",
            "SELECT JSON_UNQUOTE(JSON_EXTRACT(CONCAT('{\\\"k\\\":\\\"', note, '\\\"}'), '$.k')), COUNT(*) \
             FROM events WHERE note IS NOT NULL \
             GROUP BY JSON_UNQUOTE(JSON_EXTRACT(CONCAT('{\\\"k\\\":\\\"', note, '\\\"}'), '$.k'))",
        ),
        unordered(
            "json bin collation",
            "SELECT DISTINCT JSON_UNQUOTE(JSON_EXTRACT(CONCAT('{\\\"k\\\":\\\"', note, '\\\"}'), '$.k')) \
             FROM events WHERE note IS NOT NULL",
        ),
        ordered(
            "json bin collation",
            "SELECT COUNT(*) FROM orders WHERE meta->>'$.tags[0]' = 'premium'",
        ),
        ordered(
            "json bin collation",
            "SELECT COUNT(*) FROM orders WHERE meta->>'$.tags[0]' = 'PREMIUM'",
        ),
        ordered(
            "json bin collation",
            "SELECT id, meta->>'$.tags[0]' FROM orders ORDER BY meta->>'$.tags[0]', id",
        ),
        ordered(
            "json bin collation",
            "SELECT UPPER(JSON_UNQUOTE(JSON_EXTRACT('{\\\"k\\\":\\\"alpha\\\"}','$.k'))) = 'ALPHA'",
        ),
        ordered(
            "json bin collation",
            "SELECT id, JSON_TYPE(meta) = 'object' FROM orders ORDER BY id",
        ),
        ordered(
            "json bin collation",
            "SELECT COUNT(*) FROM events WHERE JSON_UNQUOTE(JSON_EXTRACT('{\\\"k\\\":\\\"alpha\\\"}','$.k')) = note",
        ),
        ordered(
            "json bin collation",
            "SELECT COUNT(*) FROM events WHERE JSON_UNQUOTE(JSON_EXTRACT('{\\\"k\\\":\\\"alpha\\\"}','$.k')) = tag",
        ),
        ordered(
            "like default escape",
            "SELECT 'a%b' LIKE 'a\\%b', 'axb' LIKE 'a\\%b', 'a_b' LIKE 'a\\_b', \
                    'axb' LIKE 'a\\_b', 'a%b' LIKE 'a!%b' ESCAPE '!', 'C:\\\\dir' LIKE 'C:\\\\\\\\%'",
        ),
        ordered(
            "binary operator",
            "SELECT BINARY 'A' = BINARY 'a', BINARY 'a' = BINARY 'a', \
                    'a' = BINARY 'A', BINARY 'abc' < BINARY 'abd', BINARY 'a' = BINARY 'a '",
        ),
        ordered(
            "binary operator",
            "SELECT COUNT(*) FROM events WHERE BINARY note = 'Alpha'",
        ),
        ordered(
            "binary operator",
            "SELECT COUNT(*) FROM events WHERE BINARY note = 'alpha'",
        ),
        ordered(
            "null-only derived",
            "SELECT k, COUNT(*) FROM (SELECT NULL AS k) d GROUP BY k",
        ),
        ordered(
            "null-only derived",
            "SELECT COUNT(k), COUNT(*) FROM (SELECT NULL AS k UNION ALL SELECT NULL) d",
        ),
        ordered(
            "rejected constructs",
            "SELECT CAST(-1 AS UNSIGNED), CAST(1 AS UNSIGNED), CAST('7' AS UNSIGNED)",
        ),
        ordered(
            "rejected constructs",
            "SELECT TRIM(BOTH 'x' FROM 'xxaxx'), TRIM(LEADING 'x' FROM 'xxaxx'), \
                    TRIM(TRAILING 'x' FROM 'xxaxx'), TRIM('ab' FROM 'ababzab')",
        ),
        ordered(
            "rejected constructs",
            "SELECT NULL <=> NULL, 1 <=> NULL, NULL <=> 1, 1 <=> 1, 1 <=> 2, 'a' <=> 'A'",
        ),
        ordered(
            "rejected constructs",
            "SELECT COUNT(*) FROM events WHERE note <=> NULL",
        ),
        ordered(
            "rejected constructs",
            "SELECT 'A' = 'a' COLLATE utf8mb4_bin, 'A' = 'a' COLLATE utf8mb4_general_ci, \
                    'a' = 'a ' COLLATE utf8mb4_general_ci, 'a' = 'a ' COLLATE utf8mb4_0900_ai_ci",
        ),
        // utf8mb4_unicode_ci: UCA 4.0.0, the collation a schema created before
        // MySQL 8 names. It expands (ss), ignores combining marks, pads with
        // spaces, and derives CJK weights from the code point - each of which
        // orders differently from the two collations beside it.
        // A correlated subquery in a JOIN's ON condition. An INNER join's ON
        // filters the rows WHERE filters, so a correlated IN or EXISTS there
        // decorrelates; an OUTER join's does not, and a subquery there that
        // reaches the join's LEFT side is answered by widening the right
        // input with the subquery's DISTINCT pairs. These pin the ANSWERS
        // across any rewrite that changes which path they take - above all
        // the LEFT JOIN cases, where hoisting the predicate to the outer
        // scope would drop the null-extended rows the join exists to keep.
        ordered(
            "join-condition subquery",
            "SELECT u.id, COUNT(DISTINCT o.id) AS n FROM users u \
             JOIN orders o ON o.user_id = u.id \
             AND o.total IN (SELECT o2.total FROM orders o2 WHERE o2.user_id = u.id \
             AND o2.total > 50) GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "join-condition subquery",
            "SELECT u.id, COUNT(DISTINCT o.id) AS n FROM users u \
             JOIN orders o ON o.user_id = u.id \
             WHERE o.total IN (SELECT o2.total FROM orders o2 WHERE o2.user_id = u.id \
             AND o2.total > 50) GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, COUNT(o.id) AS n, SUM(o.total) AS s FROM users u \
             LEFT JOIN orders o ON o.user_id = u.id \
             AND o.total IN (SELECT o2.total FROM orders o2 WHERE o2.user_id = u.id \
             AND o2.total > 50) GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id \
             AND EXISTS (SELECT 1 FROM orders o2 WHERE o2.total = o.total \
             AND o2.user_id = u.id) ORDER BY u.id, o.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, o.id FROM users u LEFT JOIN orders o \
             ON o.id IN (SELECT o2.id FROM orders o2 WHERE o2.user_id = u.id + 1) \
             ORDER BY u.id, o.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, e.id, e.note FROM users u LEFT JOIN events e ON e.id = u.id \
             AND e.note IN (SELECT e2.note FROM events e2 WHERE e2.score = (u.id + 1) * 10) \
             ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, o.id FROM orders o RIGHT JOIN users u ON o.user_id = u.id \
             AND o.total IN (SELECT o2.total FROM orders o2 WHERE o2.user_id = u.id \
             AND o2.total < 50) ORDER BY u.id, o.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, o.id, e.id FROM users u \
             LEFT JOIN orders o ON o.user_id = u.id \
             AND o.total IN (SELECT o2.total FROM orders o2 WHERE o2.user_id = u.id \
             AND o2.total > 20) \
             LEFT JOIN events e ON e.id = u.id \
             AND e.score IN (SELECT e2.score FROM events e2 WHERE e2.id = u.id \
             AND e2.active = 1) ORDER BY u.id, o.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT t.uid, SUM(t.n) AS n FROM ( \
             SELECT u.id AS uid, COUNT(DISTINCT o.id) AS n FROM users u \
             JOIN events ev ON ev.id = u.id \
             LEFT JOIN orders o ON o.user_id = u.id \
             AND o.id IN (SELECT o2.id FROM orders o2 WHERE o2.user_id = ev.id \
             AND o2.status <> 'cancelled') GROUP BY u.id) t \
             GROUP BY t.uid ORDER BY t.uid",
        ),
        // Shapes the widening does not take run on the dependent join
        // path, which resolves the subquery per candidate pair.
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, COUNT(o.id) AS n, SUM(o.total) AS s FROM users u \
             LEFT JOIN orders o ON o.user_id = u.id \
             AND o.total NOT IN (SELECT o2.total FROM orders o2 WHERE o2.user_id = u.id \
             AND o2.total > 50) GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, e.id FROM users u LEFT JOIN events e ON e.id = u.id \
             AND e.note NOT IN (SELECT e2.note FROM events e2 WHERE e2.score > u.id * 10) \
             ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id \
             AND NOT EXISTS (SELECT 1 FROM orders o2 WHERE o2.user_id = u.id \
             AND o2.total > o.total) ORDER BY u.id, o.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, COUNT(o.id) AS n FROM users u LEFT JOIN orders o \
             ON o.user_id <> u.id AND EXISTS (SELECT 1 FROM orders o2 \
             WHERE o2.user_id = u.id AND o2.placed_at > o.placed_at) \
             GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, COUNT(o.id) AS n FROM users u LEFT JOIN orders o ON o.user_id = u.id \
             AND o.id IN (SELECT o2.id FROM orders o2 JOIN users u2 ON u2.id = o2.user_id \
             WHERE u2.id = u.id AND o2.total > 20) GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, COUNT(o.id) AS n FROM users u LEFT JOIN orders o ON o.user_id = u.id \
             AND o.total IN (SELECT MAX(o2.total) FROM orders o2 WHERE o2.user_id = u.id \
             GROUP BY o2.status) GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id \
             AND o.total > (SELECT AVG(o2.total) FROM orders o2 WHERE o2.user_id = u.id) \
             ORDER BY u.id, o.id",
        ),
        // WHERE clauses at their edges: temporal literals against DATETIME
        // (midnight, leap day, fractional and malformed literals, integer
        // dates), implicit casts on numeric and string comparison, NULL in
        // three-valued logic and IN lists, PAD SPACE against NO PAD
        // collations, LIKE escapes, ANY/ALL, JSON paths and ENUM labels.
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at = '2024-03-01' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at BETWEEN '2024-02-29' AND '2024-03-01' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at > '2024-02-29 12:34:56' AND placed_at < '2024-03-08 06:30:00' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at >= '2025-02-28 23:59:59.5' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at <= '2025-02-28 23:59:59.999999' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at < '2025-01-01' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE DATE(placed_at) = '2024-03-01' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at LIKE '2024-03%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE YEAR(placed_at) = 2024 AND MONTH(placed_at) IN (2, 3) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at IN ('2024-01-15 10:00:00', '2025-01-01') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at > 20240301 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at >= '2024-3-1' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at BETWEEN '2025-03-01' AND '2025-02-01' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at NOT BETWEEN '2024-03-01' AND '2025-01-01' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at = '2024-02-29 12:34:56.000' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at >= DATE_SUB('2025-03-01', INTERVAL 1 DAY) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at >= '2024-12-31 23:59:59' + INTERVAL 1 SECOND ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at < CAST('2024-06-15 18:00:00' AS DATETIME) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at BETWEEN '2024-11-01 01:30' AND '2025-01-01 00:00:00' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total = 10.5 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total = '10.50' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total IN (0.01, 50, 7) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total BETWEEN 0 AND 0.01 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total > 99999999.98 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total = 0 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total < 0.005 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id = '3' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id = 3.0 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id = '3abc' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id IN ('1', 2, 3.5) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id > -1 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id BETWEEN 5 AND 3 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id NOT BETWEEN 3 AND 11 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id % 4 = 1 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE -total < -100 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total * 100 = 1050 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE user_id <> 1 AND user_id != 2 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE user_id NOT IN (1, 2, 3) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE user_id IN (SELECT id FROM users WHERE name LIKE 'user-0%') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE note = NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE note <=> NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE NOT (note = 'Alpha') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE note NOT IN ('Alpha', NULL) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE note IN ('Beta', NULL) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE COALESCE(note, 'none') = 'none' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE note IS NOT NULL AND note <> 'beta' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE (note = 'Alpha') IS NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE IFNULL(note, 'x') > 'b' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE meta IS NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name = 'EVENT-01' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE note = 'Alpha ' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE tag = 'red' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE tag = 'red  ' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name LIKE 'event\\_0%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name LIKE 'event_0%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name LIKE '%1' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name NOT LIKE 'event-0%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE note LIKE 'a%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE BINARY note LIKE 'a%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name > 'event-05' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name BETWEEN 'event-02' AND 'event-04' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE label = 'straße' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE label LIKE 'stra%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE tag COLLATE utf8mb4_bin = 'red' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE name IN ('EVENT-03', 'event-04 ') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE LENGTH(note) = 5 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE SUBSTRING(name, 7) = '05' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE CONCAT(note, '') = 'beta' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE active ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE NOT active ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE active = TRUE ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE active IS TRUE ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE active IS NOT FALSE ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE score AND active ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE active XOR (score > 50) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE 1 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE 0 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE score / 0 IS NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE score % 3 = 0 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE CASE WHEN active THEN score > 50 ELSE score < 30 END ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE active = 1 OR score > 50 AND note IS NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM events WHERE (active = 1 OR score > 50) AND note IS NULL ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE (user_id, total) = (1, 10.50) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE (user_id, status) IN ((1, 'shipped'), (2, 'pending')) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE NOT (user_id = 1 OR total > 100) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id = (SELECT MAX(id) FROM orders WHERE status = 'shipped') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total > ALL (SELECT total FROM orders WHERE user_id = 1) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total >= ANY (SELECT total FROM orders WHERE user_id = 3) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total < SOME (SELECT 20) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE EXISTS (SELECT 1 FROM users WHERE id = 99) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = orders.user_id) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE user_id NOT IN (SELECT id FROM users) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total IN (SELECT total FROM orders WHERE status = 'pending') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE JSON_EXTRACT(meta, '$.score') > 2 ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE meta->>'$.tags[0]' = 'premium' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE JSON_CONTAINS(meta->'$.tags', '\"premium\"') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE JSON_LENGTH(meta, '$.items') >= 4 ORDER BY id"),
        // A subquery's GROUP BY and HAVING name its own select aliases
        // before a column of the enclosing query (`orders.user_id`,
        // `orders.total`), and a derived table may name its columns.
        ordered("subquery alias scope", "SELECT id FROM orders WHERE user_id IN (SELECT id AS user_id FROM users WHERE id > 2 GROUP BY user_id) ORDER BY id"),
        ordered("subquery alias scope", "SELECT id FROM orders WHERE (user_id, id) IN (SELECT u.id AS user_id, o.id AS id FROM users u INNER JOIN orders o ON o.user_id = u.id WHERE u.id > 2 GROUP BY user_id, o.id) ORDER BY id"),
        ordered("subquery alias scope", "SELECT id FROM orders WHERE (user_id, status) IN (SELECT o.user_id AS buyer, o.status AS state FROM orders o WHERE o.total > 20 GROUP BY buyer, state) ORDER BY id"),
        ordered("subquery alias scope", "SELECT id FROM orders WHERE EXISTS (SELECT id AS user_id FROM users GROUP BY user_id HAVING user_id = 8) ORDER BY id"),
        ordered("subquery alias scope", "SELECT id FROM orders WHERE user_id NOT IN (SELECT id + 1 AS total FROM users GROUP BY total) ORDER BY id"),
        ordered("subquery alias scope", "SELECT d.k, d.v FROM (SELECT id, total FROM orders) AS d (k, v) WHERE d.k < 5 ORDER BY d.k"),
        // An ungrouped aggregate is one row for an empty input and for many
        // rows alike; a HAVING that aggregates nothing filters that row.
        ordered("exists over an aggregate", "SELECT EXISTS (SELECT COUNT(*) FROM orders HAVING 1), EXISTS (SELECT COUNT(*) FROM orders WHERE id < 0 HAVING 1), NOT EXISTS (SELECT COUNT(*) FROM orders WHERE id < 0 HAVING 1)"),
        ordered("exists over an aggregate", "SELECT id FROM orders o WHERE EXISTS (SELECT COUNT(*) FROM orders i WHERE i.user_id = o.user_id AND i.id > 1000000 HAVING 1) ORDER BY id"),
        ordered("exists over an aggregate", "SELECT id FROM orders o WHERE NOT EXISTS (SELECT COUNT(*) FROM orders i WHERE i.user_id = o.user_id HAVING 1) ORDER BY id"),
        ordered("exists over an aggregate", "SELECT id FROM orders o WHERE EXISTS (SELECT COUNT(*) FROM users u WHERE u.id = o.user_id HAVING o.total > 20) ORDER BY id"),
        ordered("exists over an aggregate", "SELECT id FROM orders o WHERE EXISTS (SELECT COUNT(*) AS total FROM users u WHERE u.id = o.user_id AND u.id > 2 HAVING total > 0 AND COUNT(*) >= 0) ORDER BY id"),
        // A string result longer than max_allowed_packet (64 MiB) is NULL,
        // and one under it is built whole, past the old 4 KiB cap.
        ordered("string results past the packet", "SELECT REPEAT('a', 67108865) IS NULL, REPEAT('ab', 33554433) IS NULL, SPACE(67108865) IS NULL, REPEAT('a', 18446744073709551615) IS NULL, REPEAT('', 100000000) = '', LENGTH(REPEAT('ab', 3000)), LENGTH(SPACE(5000))"),
        ordered("string results past the packet", "SELECT LPAD('x', 16777217, 'y') IS NULL, RPAD('x', 16777217, 'y') IS NULL, LPAD('abc', 67108865, '') IS NULL, LPAD(CAST('x' AS BINARY), 67108865, 'y') IS NULL, LPAD('abcdef', 3, 'x'), LENGTH(LPAD('x', 5000, 'yz')), LENGTH(RPAD('x', 5000, 'yz'))"),
        ordered("string results past the packet", "SELECT CONCAT(REPEAT('a', 67108865), 'b') IS NULL, CONCAT_WS(',', 'a', SPACE(67108865)), LENGTH(CONCAT_WS(',', REPEAT('a', 3000), SPACE(3000))), LENGTH(CONCAT(REPEAT('a', 3000), REPEAT('b', 3000)))"),
        // A JSON branch beside a number, a decimal or a date in a
        // conditional: the answer is the text of whichever branch the row
        // took, never the document read as a number.
        ordered("json beside another type", "SELECT id, IFNULL(meta->'$.items', id) FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, COALESCE(JSON_EXTRACT(meta, '$.tags'), user_id) FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, IF(id > 6, JSON_EXTRACT(meta, '$.items'), total) FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, CASE WHEN user_id = 1 THEN id ELSE JSON_EXTRACT(meta, '$.tags') END FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, IFNULL(NULLIF(user_id, 1), JSON_EXTRACT(meta, '$.items')) FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, IFNULL(JSON_EXTRACT(meta, '$.score'), total) FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, LEAD(user_id, 100, JSON_EXTRACT(meta, '$.tags')) OVER (ORDER BY id) FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, LEAD(JSON_EXTRACT(meta, '$.tags'), 1, total) OVER (ORDER BY id) FROM orders ORDER BY id"),
        ordered("json beside another type", "SELECT id, COALESCE(JSON_EXTRACT(meta, '$.tags'), placed_at) FROM orders ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE status IN ('shipped', 'delivered') ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE status <> 'pending' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE status LIKE 'p%' ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id IN (1, 1, 2, 2, NULL) ORDER BY id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE id NOT IN (1, 2, NULL) ORDER BY id"),
        ordered("where edge cases", "SELECT COUNT(*) FROM orders WHERE placed_at >= '2025-01-01'"),
        ordered("where edge cases", "SELECT user_id, SUM(total) FROM orders WHERE status <> 'cancelled' GROUP BY user_id HAVING SUM(total) > 50 ORDER BY user_id"),
        ordered("where edge cases", "SELECT id FROM orders WHERE total > 10 ORDER BY placed_at DESC LIMIT 3"),
        ordered("where edge cases", "SELECT id FROM orders WHERE placed_at >= '2024-06-01' AND placed_at < '2025-03-01' AND status <> 'cancelled' AND total BETWEEN 10 AND 200 ORDER BY id"),
        ordered("batched dependent subqueries", "SELECT id FROM users u WHERE EXISTS (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id HAVING COUNT(*) > 1) ORDER BY id"),
        ordered("batched dependent subqueries", "SELECT id FROM users u WHERE NOT EXISTS (SELECT SUM(o.total) FROM orders o WHERE o.user_id = u.id HAVING SUM(o.total) > 20) ORDER BY id"),
        ordered("batched dependent subqueries", "SELECT u.id, EXISTS (SELECT MAX(o.total) FROM orders o WHERE o.user_id = u.id), NOT EXISTS (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id HAVING COUNT(*) = 0) FROM users u ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT u.id, EXISTS (SELECT 1 FROM orders o JOIN users v ON v.id = o.user_id WHERE o.user_id = u.id LIMIT 1 OFFSET 1) FROM users u WHERE u.id <= 8 ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT u.id FROM users AS u WHERE (u.id, 'pending') IN (SELECT o.user_id, o.status FROM orders AS o WHERE o.user_id = u.id) ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT u.id, (u.id, 50.00) IN (SELECT o.user_id, o.total FROM orders AS o WHERE o.user_id = u.id), (u.id, 50.00) NOT IN (SELECT o.user_id, o.total FROM orders AS o WHERE o.user_id = u.id) FROM users AS u ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT e.id, (e.id, e.note) IN (SELECT e2.id, e2.note FROM events e2 WHERE e2.score >= e.score), (e.id, e.note) NOT IN (SELECT e2.id + 1, e2.note FROM events e2 WHERE e2.score < e.score) FROM events e WHERE e.id <= 10 ORDER BY e.id"),
        ordered("batched dependent subqueries", "SELECT id, (id, note) IN (SELECT id, note FROM events WHERE id < 6), (score, note) NOT IN (SELECT score + 10, note FROM events WHERE id < 6) FROM events ORDER BY id"),
        ordered("batched dependent subqueries", "SELECT id, (user_id, status) IN (SELECT id, 'pending' FROM users WHERE id < 4), (user_id, total) NOT IN (SELECT user_id, total FROM orders WHERE id < 4) FROM orders ORDER BY id"),
        ordered("batched dependent subqueries", "SELECT e.id, e.note IN (SELECT e2.note FROM events e2 WHERE e2.active = e.active), e.note NOT IN (SELECT e2.note FROM events e2 WHERE e2.active = e.active AND e2.id <> e.id) FROM events e ORDER BY e.id"),
        ordered("batched dependent subqueries", "SELECT e.id, e.tag IN (SELECT e2.tag FROM events e2 WHERE e2.active = e.active AND e2.id <> e.id), e.tag NOT IN (SELECT e2.tag FROM events e2 WHERE e2.active = e.active AND e2.id > e.id) FROM events e WHERE e.id <= 10 ORDER BY e.id"),
        ordered("batched dependent subqueries", "SELECT u.id, u.id IN (SELECT o.user_id FROM orders o JOIN users v ON v.id = o.user_id WHERE v.id = u.id AND o.total > 20) FROM users u ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT e.id, e.note NOT IN (SELECT o.status FROM orders o WHERE o.user_id = e.id), e.id NOT IN (SELECT e2.score / 10 FROM events e2 WHERE e2.active = e.active AND e2.note IS NOT NULL) FROM events e WHERE e.id <= 10 ORDER BY e.id"),
        ordered("batched dependent subqueries", "SELECT u.id, EXISTS (SELECT 1 FROM orders o JOIN events e ON e.id = o.id WHERE o.user_id = u.id AND e.active = 1), NOT EXISTS (SELECT * FROM orders o JOIN events e ON e.id = o.id WHERE o.user_id = u.id AND e.note IS NULL) FROM users u ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT o.id, (SELECT u.name FROM users u JOIN events e ON e.id = u.id WHERE u.id = o.user_id) FROM orders o ORDER BY o.id"),
        ordered("batched dependent subqueries", "SELECT u.id, (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id) AS n, (SELECT COALESCE(SUM(o.total), 0) FROM orders o WHERE o.user_id = u.id) AS spend, (SELECT IFNULL(MAX(o.total), -1) + COUNT(*) FROM orders o WHERE o.user_id = u.id AND o.status = 'shipped') AS mix FROM users u ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT e.id, (SELECT (SELECT v.name FROM users v WHERE v.id = u.id LIMIT 1) FROM users u WHERE u.id = e.id) FROM events e ORDER BY e.id"),
        ordered("batched dependent subqueries", "SELECT e.id, (SELECT (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id AND o.id <> e.id) FROM users u WHERE u.id = e.id) FROM events e WHERE e.id <= 10 ORDER BY e.id"),
        ordered("batched dependent subqueries", "SELECT u.id, EXISTS (SELECT 1 FROM orders o JOIN users v ON v.id = o.user_id WHERE o.user_id = u.id AND RAND() >= 0) FROM users u WHERE u.id <= 8 ORDER BY u.id"),
        ordered("batched dependent subqueries", "SELECT e.id, (SELECT COUNT(o.id) FROM orders o JOIN users u ON u.id = o.user_id WHERE u.id = e.id), (SELECT COALESCE(MIN(o.total), -1) FROM orders o JOIN users u ON u.id = o.user_id WHERE u.id = e.id) FROM events e ORDER BY e.id"),
        ordered("outer join-condition subquery", "SELECT u.id, COUNT(o.id) AS n FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.id IN (SELECT o2.id FROM orders o2 JOIN users u2 ON u2.id = o2.user_id WHERE u2.id = u.id AND o2.total > 12) GROUP BY u.id ORDER BY u.id"),
        ordered("outer join-condition subquery", "SELECT u.id, e.id FROM users u LEFT JOIN events e ON e.id = u.id AND e.note NOT IN (SELECT e2.note FROM events e2 WHERE e2.active = e.active AND e2.id > u.id) WHERE u.id <= 8 ORDER BY u.id"),
        ordered("outer join-condition subquery", "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id AND EXISTS (SELECT 1 FROM orders o2 JOIN users u2 ON u2.id = o2.user_id WHERE u2.id = u.id AND o2.status = 'shipped') ORDER BY u.id, o.id"),
        ordered("review edge cases", "SELECT id FROM users u WHERE EXISTS (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id AND o.total > 1000000) ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM users u WHERE NOT EXISTS (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id AND o.total > 1000000) ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM users u WHERE EXISTS (SELECT SUM(o.total) FROM orders o WHERE o.user_id = u.id AND o.total > 1000000) ORDER BY id"),
        ordered("review edge cases", "SELECT o.id FROM orders o, orders lo, orders hi WHERE lo.id = 7 AND hi.id = 1 AND o.total BETWEEN lo.total AND hi.total ORDER BY o.id"),
        ordered("review edge cases", "SELECT o.id, o.total BETWEEN lo.total AND hi.total FROM orders o, orders lo, orders hi WHERE lo.id = 7 AND hi.id = 1 ORDER BY o.id"),
        ordered("review edge cases", "SELECT CAST('9007199254740992' AS JSON) = CAST('9007199254740993' AS JSON)"),
        ordered("review edge cases", "SELECT id, DATE(placed_at) = placed_at, DATE(placed_at) < placed_at FROM orders ORDER BY id"),
        ordered("review edge cases", "SELECT id, CAST(placed_at AS DATETIME(6)) = placed_at FROM orders ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE placed_at <=> '2024-03-01' ORDER BY id"),
        ordered("review edge cases", "SELECT 1 BETWEEN 2 AND NULL, 1 NOT BETWEEN 2 AND NULL, 3 BETWEEN 2 AND NULL, NULL BETWEEN 1 AND 2"),
        ordered("review edge cases", "SELECT id FROM events WHERE NOT (score BETWEEN 50 AND NULL) ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM events WHERE score NOT BETWEEN 50 AND NULL ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE total > '100.5x' ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM events WHERE CAST(score AS DECIMAL(8,2)) > '2e1' ORDER BY id"),
        ordered("review edge cases", "SELECT 95 < ANY (SELECT CAST(score AS CHAR) FROM events), 95 > ALL (SELECT CAST(score AS CHAR) FROM events), 95 = ANY (SELECT CAST(score AS CHAR) FROM events)"),
        ordered("review edge cases", "SELECT a.id, b.id FROM orders a JOIN orders b ON DATE(a.placed_at) = b.placed_at ORDER BY a.id, b.id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE DATE(placed_at) IN (placed_at, '2025-02-28') ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE placed_at BETWEEN DATE(placed_at) AND '2024-06-30' ORDER BY id"),
        ordered("review edge cases", "SELECT id, (DATE(placed_at), user_id) IN (('2024-03-01', 2), ('2025-01-01', 5)) FROM orders ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE total NOT BETWEEN '10x' AND 20 ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE total IN ('10.5x', '50') ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM events WHERE score BETWEEN NULL AND 50 ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM events WHERE score NOT BETWEEN NULL AND 50 ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM users u WHERE EXISTS (SELECT MAX(o.total) FROM orders o WHERE o.user_id = u.id) AND u.id < 5 ORDER BY id"),
        ordered("review edge cases", "SELECT CAST('9007199254740993' AS JSON) > CAST('9007199254740992' AS JSON), CAST('1' AS JSON) = CAST('1.0' AS JSON)"),
        ordered("review edge cases", "SELECT id FROM orders WHERE total IN ('x', 7.0, 50.0) ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE total BETWEEN '5x' AND 10.50 ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE total IN (7.0e0, 50.00, 10.5) ORDER BY id"),
        ordered("review edge cases", "SELECT 9007199254740993 = '9007199254740992', 9007199254740993 = '9007199254740992x'"),
        ordered("review edge cases", "SELECT CAST(9007199254740993 AS DECIMAL(20,0)) = '9007199254740992', CAST(9007199254740993 AS DECIMAL(20,0)) = '9007199254740992x'"),
        ordered("review edge cases", "SELECT id FROM events WHERE CAST(score AS CHAR) BETWEEN 9.5 AND 20.25 ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM events WHERE CAST(score AS CHAR) IN (10.00, 20.0) ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE DATE(placed_at) IN (SELECT placed_at FROM orders WHERE id IN (3, 8)) ORDER BY id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE DATE(placed_at) = ANY (SELECT placed_at FROM orders WHERE id IN (3, 8)) ORDER BY id"),
        ordered("review edge cases", "SELECT o.id FROM orders o WHERE DATE(o.placed_at) IN (SELECT o2.placed_at FROM orders o2 WHERE o2.user_id = o.user_id) ORDER BY o.id"),
        ordered("review edge cases", "SELECT id FROM orders WHERE placed_at NOT IN (SELECT DATE(placed_at) FROM orders WHERE id IN (3, 8)) ORDER BY id"),
        ordered(
            "unicode_ci collation",
            "SELECT id, label FROM events ORDER BY label, id",
        ),
        unordered(
            "unicode_ci collation",
            "SELECT label, COUNT(*) AS n FROM events GROUP BY label",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT COUNT(DISTINCT label) FROM events",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT COUNT(*) FROM events WHERE label = 'strasse'",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT COUNT(*) FROM events WHERE label = 'a'",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT MIN(label), MAX(label) FROM events",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT id FROM events WHERE label IN ('arger','STRASSE') ORDER BY id",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT id, label < 'b' AS below, label > 'a' AS above FROM events ORDER BY id",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT 'stra\u{00df}e' = 'strasse' COLLATE utf8mb4_unicode_ci, \
                    'a' = 'a ' COLLATE utf8mb4_unicode_ci, \
                    '\u{00e6}' = 'ae' COLLATE utf8mb4_unicode_ci, \
                    'a\u{0301}' = '\u{00e1}' COLLATE utf8mb4_unicode_ci",
        ),
        ordered(
            "unicode_ci collation",
            "SELECT 'a' > 'a\t' COLLATE utf8mb4_unicode_ci, \
                    'a' > 'a\t' COLLATE utf8mb4_general_ci, \
                    'a' = 'a ' COLLATE utf8mb4_unicode_ci",
        ),
        unordered(
            "rejected constructs",
            "SELECT note COLLATE utf8mb4_bin AS k, COUNT(*) FROM events \
             WHERE note IS NOT NULL GROUP BY note COLLATE utf8mb4_bin",
        ),
        ordered(
            "json bin collation",
            "SELECT JSON_UNQUOTE(JSON_EXTRACT(CONCAT('{\\\"k\\\":\\\"', note, '\\\"}'), '$.k')) AS t, COUNT(*) \
             FROM events WHERE note IS NOT NULL \
             GROUP BY JSON_UNQUOTE(JSON_EXTRACT(CONCAT('{\\\"k\\\":\\\"', note, '\\\"}'), '$.k')) ORDER BY t",
        ),
        // Coercion matrix: mixed types in comparison, the class where one
        // BINARY operand silently numeric-coerced everything equal.
        ordered(
            "coercion matrix",
            "SELECT '1' = 1, '1.0' = 1, ' 1' = 1, '1x' = 1, 'x' = 0, \
                    1.0 = 1, '0.5' = 0.5, TRUE = 1, TRUE = '1', FALSE = ''",
        ),
        ordered(
            "coercion matrix",
            "SELECT 1 < '2', '10' < 9, 'abc' = 0, '' = 0, NULL = '', \
                    '2025-01-01' = DATE('2025-01-01')",
        ),
        // Prefix operators against every comparison shape: the precedence
        // class that broke BINARY and the JSON arrows.
        ordered(
            "prefix precedence",
            "SELECT BINARY 'a' LIKE 'A', BINARY 'a' LIKE 'a', \
                    BINARY 'a' IS NULL, BINARY NULL IS NULL, \
                    NOT 'a' = 'a', NOT 1 > 2, -1 < 0",
        ),
        ordered(
            "prefix precedence",
            "SELECT COUNT(*) FROM events WHERE BINARY note LIKE 'Alpha'",
        ),
        ordered(
            "prefix precedence",
            "SELECT COUNT(*) FROM events WHERE BINARY note BETWEEN 'A' AND 'B'",
        ),
        // PAD SPACE across contexts: '=' folds trailing spaces per collation,
        // LIKE never does, IN follows '='.
        ordered(
            "pad space matrix",
            "SELECT 'a' = 'a ' COLLATE utf8mb4_general_ci, 'a' LIKE 'a ', \
                    'a ' LIKE 'a', 'a' IN ('a ' COLLATE utf8mb4_general_ci), \
                    'a' IN ('a ', 'b')",
        ),
        unordered(
            "pad space matrix",
            "SELECT tag, COUNT(*) FROM events GROUP BY tag",
        ),
        // LIKE escape corners: escaped escape, escape at pattern end,
        // underscore, and a custom escape that frees the backslash.
        ordered(
            "like escape corners",
            "SELECT '50%' LIKE '50\\%', '50x' LIKE '50\\%', 'a\\\\b' LIKE 'a\\\\\\\\b', \
                    '_' LIKE '\\_', 'x' LIKE '\\_', 'a\\\\' LIKE 'a%', \
                    'a%' LIKE 'a|%' ESCAPE '|', 'a\\\\b' LIKE 'a\\\\b' ESCAPE '|'",
        ),
        // Null-safe equality across type shapes and against columns.
        ordered(
            "null-safe matrix",
            "SELECT 0 <=> 0, 0 <=> NULL, '' <=> '', 'a' <=> 'A', \
                    NULL <=> '', 1.5 <=> 1.5, DATE('2025-01-01') <=> DATE('2025-01-01')",
        ),
        ordered(
            "null-safe matrix",
            "SELECT COUNT(*) FROM events WHERE NOT (note <=> NULL)",
        ),
        // COLLATE in every comparing position.
        ordered(
            "collate positions",
            "SELECT COUNT(*) FROM events WHERE note = 'ALPHA' COLLATE utf8mb4_bin",
        ),
        ordered(
            "collate positions",
            "SELECT note FROM events WHERE note IS NOT NULL \
             ORDER BY note COLLATE utf8mb4_bin, id",
        ),
        unordered(
            "collate positions",
            "SELECT DISTINCT note COLLATE utf8mb4_bin FROM events WHERE note IS NOT NULL",
        ),
        // Unsigned wrap family: strings, decimals, negatives, SIGNED back.
        ordered(
            "unsigned wrap",
            "SELECT CAST(-2 AS UNSIGNED), CAST('-3' AS UNSIGNED) + 0, \
                    CAST(18446744073709551615 AS UNSIGNED), \
                    CAST(CAST(-1 AS UNSIGNED) AS SIGNED)",
        ),
        // JSON-to-JSON comparison: MySQL's type ladder, numbers numeric
        // across integer/double spellings, objects equal whatever the member
        // order. Unequal-object ORDERING is unspecified in MySQL, so no case
        // depends on it.
        ordered(
            "json comparison",
            "SELECT JSON_EXTRACT('{\"a\":1}','$.a') = JSON_EXTRACT('{\"b\":1.0}','$.b'), \
                    JSON_EXTRACT('{\"a\":1,\"b\":2}','$') = JSON_EXTRACT('{\"b\":2,\"a\":1}','$'), \
                    JSON_EXTRACT('[1,2]','$') = JSON_EXTRACT('[1,2]','$'), \
                    JSON_EXTRACT('[1,2]','$') < JSON_EXTRACT('[1,3]','$')",
        ),
        ordered(
            "json comparison",
            "SELECT JSON_EXTRACT('[9]','$') > JSON_EXTRACT('{\"n\":99}','$.n'), \
                    JSON_EXTRACT('true','$') > JSON_EXTRACT('[9]','$'), \
                    JSON_EXTRACT('null','$') < JSON_EXTRACT('0','$'), \
                    JSON_EXTRACT('\"a\"','$') > JSON_EXTRACT('9','$'), \
                    JSON_EXTRACT('false','$') < JSON_EXTRACT('true','$')",
        ),
        ordered(
            "json comparison",
            "SELECT COUNT(*) FROM events \
             WHERE JSON_EXTRACT(CONCAT('{\"n\":', id, '}'), '$.n') \
                   IN (JSON_EXTRACT('[1,3]','$[0]'), JSON_EXTRACT('[1,3]','$[1]'))",
        ),
        ordered(
            "json comparison",
            "SELECT id FROM events \
             ORDER BY JSON_EXTRACT(CONCAT('{\"n\":', id * 7 % 5, '}'), '$.n'), id",
        ),
        // BETWEEN with an untyped NULL bound is chosen by the other bound,
        // and `CASE v WHEN json` follows the same rule as `CASE json WHEN v`.
        ordered(
            "json comparison",
            "SELECT id, meta->'$.tags[0]' BETWEEN 'a' AND NULL, meta->'$.items[0]' BETWEEN 2 AND NULL, meta->'$.items[0]' BETWEEN NULL AND 2, CAST('\"5\"' AS JSON) BETWEEN 10 AND NULL FROM orders ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id, CASE 'premium' WHEN meta->'$.tags[0]' THEN 'text' ELSE 'other' END, CASE '\"premium\"' WHEN meta->'$.tags[0]' THEN 'json text' ELSE 'other' END, CASE 1 WHEN meta->'$.items[0]' THEN 'one' ELSE 'other' END, CASE TRUE WHEN meta->'$.items[0]' THEN 'true' ELSE 'other' END FROM orders ORDER BY id",
        ),
        // BETWEEN with a JSON bound beside numbers or truth values compares
        // all three as doubles, as MySQL does.
        ordered(
            "json comparison",
            "SELECT CAST('true' AS JSON) BETWEEN CAST('false' AS JSON) AND TRUE, \
                    FALSE BETWEEN TRUE AND CAST('true' AS JSON), \
                    CAST('true' AS JSON) BETWEEN CAST('false' AS JSON) AND JSON_VALID('1'), \
                    CAST('\\\"5\\\"' AS JSON) BETWEEN CAST('1' AS JSON) AND 9, \
                    5 BETWEEN CAST('1' AS JSON) AND CAST('9' AS JSON)",
        ),
        ordered(
            "json comparison",
            "SELECT id, total BETWEEN meta->'$.items[0]' AND meta->'$.score' FROM orders ORDER BY id",
        ),
        // A truth-valued select alias in HAVING, with no JSON anywhere:
        // bare, compared, negated, combined, grouped, NULL, constant, and
        // inside an EXISTS that reads its HAVING as a value.
        ordered(
            "truth alias in having",
            "SELECT user_id, COUNT(*) > 1 AS p FROM orders GROUP BY user_id HAVING p ORDER BY user_id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, total > 20 AS big FROM orders HAVING big = 1 ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, status LIKE 's%' AS s FROM orders HAVING NOT s ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, meta IS NULL AS n, total > 50 AS t FROM orders HAVING n OR t ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, meta IS NULL AS n, total > 50 AS t FROM orders HAVING n AND NOT t ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT total > 20 AS p, COUNT(*) FROM orders GROUP BY p HAVING p ORDER BY p",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, meta->'$.score' > 2 AS p FROM orders HAVING p IS NULL ORDER BY id",
        ),
        // The collation functions read an expanded alias as its expression.
        ordered(
            "truth alias in having",
            "SELECT id, id > 1 AS p FROM orders HAVING COLLATION(p) = 'binary' ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, id > 1 AS p FROM orders HAVING COERCIBILITY(p) = 5 ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, id > 1 AS p FROM orders ORDER BY CHARSET(p), id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, id > 1 AS p FROM orders HAVING COLLATION(CONCAT(p, 'x')) = 'utf8mb4_0900_ai_ci' ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, meta->'$.score' > 2 AS p FROM orders HAVING NOT p ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, meta->'$.score' > 2 AS p FROM orders HAVING p <=> NULL OR p ORDER BY id",
        ),
        ordered(
            "truth alias in having",
            "SELECT TRUE AS p, COUNT(*) FROM orders HAVING p",
        ),
        ordered(
            "truth alias in having",
            "SELECT id, user_id > 2 AS p FROM orders ORDER BY p, id",
        ),
        ordered(
            "truth alias in having",
            "SELECT EXISTS (SELECT COUNT(*) > 1 AS p FROM orders HAVING p), \
                    EXISTS (SELECT COUNT(*) > 99 AS p FROM orders HAVING p)",
        ),
        // The IS_* predicates bind as integers and are truth values beside
        // JSON all the same.
        ordered(
            "json comparison",
            "SELECT CAST('true' AS JSON) = IS_IPV4('1.2.3.4'), CAST('1' AS JSON) = IS_IPV4('1.2.3.4'), \
                    CAST('true' AS JSON) = IS_IPV6('::1'), \
                    CAST('true' AS JSON) = IS_IPV4_COMPAT(INET6_ATON('::1.2.3.4')), \
                    CAST('true' AS JSON) = IS_IPV4_MAPPED(INET6_ATON('::ffff:1.2.3.4')), \
                    CAST('true' AS JSON) = IS_UUID('6ccd780c-baba-1026-9564-5b8c656024db'), \
                    CAST('false' AS JSON) = IS_UUID('x')",
        ),
        // A predicate that binds as an integer, reached through an alias,
        // is the integer: MySQL compares JSON 1 with it.
        ordered(
            "json comparison",
            "SELECT id, JSON_VALID(status) AS p FROM orders HAVING CAST('0' AS JSON) = p ORDER BY id",
        ),
        // The written form decides a truth value beside JSON, not the shape
        // it binds to: `x IS TRUE` and `a <=> b` are JSON booleans. (A
        // COALESCE written out to the same shape is refused, with the other
        // truth-typed forms the reject list names.)
        ordered(
            "json comparison",
            "SELECT id, JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') = (user_id > 2 IS TRUE), JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') = (user_id > 2 IS FALSE), JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') = (meta IS NOT NULL IS NOT TRUE), JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') = (user_id IS NOT FALSE) FROM orders ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id, JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') = ((meta IS NULL AND meta IS NULL) OR id = user_id), JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') = (id <=> user_id), JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') = ISNULL(meta), JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', IF(id % 3 = 1, 'false', '1')), '}'), '$.f') IN (user_id > 2 IS TRUE, 0) FROM orders ORDER BY id",
        ),
        // JSON compared with a truth value: TRUE, FALSE and every predicate
        // written beside it are JSON booleans, and so are the JSON predicate
        // functions, MEMBER OF and STRCMP; a BOOLEAN column is an integer.
        // BETWEEN and a simple CASE do not use the
        // ladder: numbers make the JSON value a double, text compares its
        // JSON text byte for byte.
        ordered(
            "json comparison",
            "SELECT status, SUM(JSON_EXTRACT(doc, '$.f') = TRUE), SUM(JSON_EXTRACT(doc, '$.f') = FALSE), COUNT(*) FROM (SELECT id, status, meta, CASE id % 7 WHEN 0 THEN CAST('{\\\"f\\\":true}' AS JSON) WHEN 1 THEN CAST('{\\\"f\\\":false}' AS JSON) WHEN 2 THEN CAST('{\\\"f\\\":1}' AS JSON) WHEN 3 THEN CAST('{\\\"f\\\":0}' AS JSON) WHEN 4 THEN CAST('{\\\"f\\\":null}' AS JSON) WHEN 5 THEN CAST('{\\\"f\\\":\\\"true\\\"}' AS JSON) ELSE CAST('{}' AS JSON) END AS doc FROM orders) w GROUP BY status ORDER BY status",
        ),
        ordered(
            "json comparison",
            "SELECT id, doc->'$.f' = TRUE, doc->'$.f' = FALSE, doc->'$.f' <> TRUE, doc->'$.f' <=> TRUE, TRUE = doc->'$.f', doc->'$.f' < TRUE, doc->'$.f' >= FALSE, doc->'$.f' = 1 FROM (SELECT id, status, meta, CASE id % 7 WHEN 0 THEN CAST('{\\\"f\\\":true}' AS JSON) WHEN 1 THEN CAST('{\\\"f\\\":false}' AS JSON) WHEN 2 THEN CAST('{\\\"f\\\":1}' AS JSON) WHEN 3 THEN CAST('{\\\"f\\\":0}' AS JSON) WHEN 4 THEN CAST('{\\\"f\\\":null}' AS JSON) WHEN 5 THEN CAST('{\\\"f\\\":\\\"true\\\"}' AS JSON) ELSE CAST('{}' AS JSON) END AS doc FROM orders) w ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id, doc->'$.f' IN (TRUE, FALSE), doc->'$.f' NOT IN (TRUE, FALSE), doc->'$.f' IN (TRUE, 1), doc->'$.f' IN (TRUE, 'true'), doc->'$.f' IN (NULL, 0) FROM (SELECT id, status, meta, CASE id % 7 WHEN 0 THEN CAST('{\\\"f\\\":true}' AS JSON) WHEN 1 THEN CAST('{\\\"f\\\":false}' AS JSON) WHEN 2 THEN CAST('{\\\"f\\\":1}' AS JSON) WHEN 3 THEN CAST('{\\\"f\\\":0}' AS JSON) WHEN 4 THEN CAST('{\\\"f\\\":null}' AS JSON) WHEN 5 THEN CAST('{\\\"f\\\":\\\"true\\\"}' AS JSON) ELSE CAST('{}' AS JSON) END AS doc FROM orders) w ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id, doc->'$.f' = (id > 6), doc->'$.f' = (id <=> 7), doc->'$.f' = (id IN (7, 8)), doc->'$.f' = (status LIKE 's%'), doc->'$.f' = (meta IS NULL), doc->'$.f' = JSON_CONTAINS(meta, '1', '$.items'), doc->'$.f' = JSON_CONTAINS_PATH(meta, 'one', '$.tags'), doc->'$.f' = JSON_VALID(status), doc->'$.f' = JSON_OVERLAPS(meta->'$.items', '[2, 9]'), doc->'$.f' = (id MEMBER OF ('[1, 7, 8]')), doc->'$.f' = STRCMP(status, 'pending') FROM (SELECT id, status, meta, CASE id % 7 WHEN 0 THEN CAST('{\\\"f\\\":true}' AS JSON) WHEN 1 THEN CAST('{\\\"f\\\":false}' AS JSON) WHEN 2 THEN CAST('{\\\"f\\\":1}' AS JSON) WHEN 3 THEN CAST('{\\\"f\\\":0}' AS JSON) WHEN 4 THEN CAST('{\\\"f\\\":null}' AS JSON) WHEN 5 THEN CAST('{\\\"f\\\":\\\"true\\\"}' AS JSON) ELSE CAST('{}' AS JSON) END AS doc FROM orders) w ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id, doc->'$.f' BETWEEN FALSE AND TRUE, CASE doc->'$.f' WHEN TRUE THEN 't' WHEN FALSE THEN 'f' ELSE 'o' END, CASE WHEN doc->'$.f' = TRUE THEN 1 ELSE 0 END, NOT (doc->'$.f' = TRUE) FROM (SELECT id, status, meta, CASE id % 7 WHEN 0 THEN CAST('{\\\"f\\\":true}' AS JSON) WHEN 1 THEN CAST('{\\\"f\\\":false}' AS JSON) WHEN 2 THEN CAST('{\\\"f\\\":1}' AS JSON) WHEN 3 THEN CAST('{\\\"f\\\":0}' AS JSON) WHEN 4 THEN CAST('{\\\"f\\\":null}' AS JSON) WHEN 5 THEN CAST('{\\\"f\\\":\\\"true\\\"}' AS JSON) ELSE CAST('{}' AS JSON) END AS doc FROM orders) w ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id FROM (SELECT id, status, meta, CASE id % 7 WHEN 0 THEN CAST('{\\\"f\\\":true}' AS JSON) WHEN 1 THEN CAST('{\\\"f\\\":false}' AS JSON) WHEN 2 THEN CAST('{\\\"f\\\":1}' AS JSON) WHEN 3 THEN CAST('{\\\"f\\\":0}' AS JSON) WHEN 4 THEN CAST('{\\\"f\\\":null}' AS JSON) WHEN 5 THEN CAST('{\\\"f\\\":\\\"true\\\"}' AS JSON) ELSE CAST('{}' AS JSON) END AS doc FROM orders) w WHERE doc->'$.f' = TRUE OR doc->'$.f' IN (FALSE) ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id, JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', id % 2), '}'), '$.f') = active, JSON_EXTRACT(CONCAT('{\"f\":', IF(id % 3 = 0, 'true', id % 2), '}'), '$.f') = (active = 1) FROM events ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT JSON_EXTRACT('true', '$') = 1, JSON_EXTRACT('1', '$') = TRUE, JSON_EXTRACT('true', '$') = TRUE, JSON_EXTRACT('false', '$') = 0, CAST('true' AS JSON) = TRUE, JSON_EXTRACT('true', '$') = (2 > 1), JSON_EXTRACT('null', '$') = FALSE, JSON_EXTRACT('true', '$') > 'z', JSON_EXTRACT('[1]', '$') > TRUE, JSON_EXTRACT('null', '$') < FALSE",
        ),
        ordered(
            "json comparison",
            "SELECT id, meta->'$.items[0]' BETWEEN '0' AND '2', meta->'$.items[0]' BETWEEN 0 AND '2', meta->'$.tags[0]' BETWEEN 'a' AND 'q', meta->'$.tags[0]' BETWEEN '\"a' AND '\"q' FROM orders ORDER BY id",
        ),
        ordered(
            "json comparison",
            "SELECT id, CASE meta->'$.tags[0]' WHEN 'premium' THEN 1 WHEN '\"premium\"' THEN 2 ELSE 0 END, CASE meta->'$.items[0]' WHEN 1 THEN 'one' WHEN '7' THEN 'seven' WHEN '9' THEN 'nine' ELSE 'other' END, CASE meta->'$.tags[0]' WHEN meta->'$.tags[0]' THEN 'same' ELSE 'differs' END FROM orders ORDER BY id",
        ),
        unordered(
            "json comparison",
            "SELECT JSON_EXTRACT(CONCAT('{\"n\":', id % 3, '}'), '$.n') AS k, COUNT(*) \
             FROM events GROUP BY JSON_EXTRACT(CONCAT('{\"n\":', id % 3, '}'), '$.n')",
        ),
        ordered(
            "json comparison",
            "SELECT COUNT(DISTINCT JSON_EXTRACT(CONCAT('{\"n\":', id % 3, '}'), '$.n')) \
             FROM events",
        ),
        // JSON path wildcards, recursive descent, ranges, last-relative
        // indexes, and the non-array autowrap rules.
        ordered(
            "json path wildcards",
            "SELECT JSON_EXTRACT('{\"b\":2,\"aa\":1}','$.*'), \
                    JSON_EXTRACT('[1,2,3]','$[*]'), \
                    JSON_EXTRACT('{\"a\":{\"b\":1},\"c\":{\"b\":2}}','$**.b'), \
                    JSON_EXTRACT('[1,2,3,4]','$[1 to 2]'), \
                    JSON_EXTRACT('[1,2,3,4]','$[last-2 to last]')",
        ),
        ordered(
            "json path wildcards",
            "SELECT JSON_EXTRACT('[1,2,3]','$[last]'), \
                    JSON_EXTRACT('[1,2,3]','$[last-1]'), \
                    JSON_EXTRACT('3','$[0]'), \
                    JSON_EXTRACT('{\"a\":1}','$[*]'), \
                    JSON_EXTRACT('{}','$.*') IS NULL",
        ),
        ordered(
            "json path wildcards",
            "SELECT JSON_CONTAINS_PATH('{\"a\":{\"b\":1}}','one','$**.b'), \
                    JSON_CONTAINS_PATH('{\"a\":{\"b\":1}}','all','$**.b','$.a.*'), \
                    JSON_CONTAINS_PATH('{\"a\":1}','one','$**.zz'), \
                    JSON_EXTRACT('{\"a\":[{\"b\":1},{\"b\":2}]}','$.a[*].b')",
        ),
        // The JSON modification family and the remaining predicates.
        ordered(
            "json modification",
            "SELECT JSON_SET('{\"a\":1}','$.b',2), \
                    JSON_SET('{\"a\":1}','$.a','x'), \
                    JSON_INSERT('{\"a\":1}','$.a',9,'$.b',2), \
                    JSON_REPLACE('{\"a\":1}','$.a',9,'$.b',2), \
                    JSON_REMOVE('{\"a\":1,\"b\":2}','$.b'), \
                    JSON_REMOVE('[1,2,3]','$[1]'), \
                    JSON_SET('[1,2]','$[5]',3), \
                    JSON_SET('1','$[1]',2)",
        ),
        ordered(
            "json modification",
            "SELECT JSON_MERGE_PATCH('{\"a\":1,\"b\":2}','{\"b\":null,\"c\":3}'), \
                    JSON_MERGE_PATCH('{\"a\":{\"x\":1}}','{\"a\":{\"y\":2}}'), \
                    JSON_MERGE_PATCH('{\"a\":1}','[1]'), \
                    JSON_SET('{}','$.s','[1]'), \
                    JSON_SET('{}','$.j',JSON_EXTRACT('[1]','$'))",
        ),
        ordered(
            "json modification",
            "SELECT JSON_DEPTH('{}'), JSON_DEPTH('[1,[2,3]]'), \
                    JSON_QUOTE('a\"b'), MD5(JSON_PRETTY('{\"b\":[1,{}],\"a\":2}')), \
                    JSON_OVERLAPS('[1,2]','[2,9]'), JSON_OVERLAPS('[1,2]','[8,9]'), \
                    JSON_OVERLAPS('{\"a\":1,\"b\":2}','{\"a\":9,\"b\":2}'), \
                    1 MEMBER OF('[1.0, 2]'), 'x' MEMBER OF('[\"x\"]'), \
                    3 MEMBER OF('[1,2]')",
        ),
        // Hash and network scalar batch (UUID is volatile and excluded:
        // nothing byte-exact can hold for it).
        ordered(
            "hash and net scalars",
            "SELECT SHA1(''), SHA1('abc'), SHA2('abc', 256), SHA2('abc', 224), \
                    SHA2('abc', 384), SHA2('abc', 512), SHA2('abc', 0), \
                    SHA2('abc', 7), MD5('abc'), CRC32('MySQL'), CRC32('')",
        ),
        ordered(
            "hash and net scalars",
            "SELECT BIN(12), BIN(-1), BIN(0), OCT(64), OCT(-1), \
                    INET_ATON('10.0.5.9'), INET_ATON('255.255.255.255'), \
                    INET_ATON('10.0.5.256'), INET_ATON('1.2.3'), \
                    INET_NTOA(167773449), INET_NTOA(0), INET_NTOA(4294967296)",
        ),
        ordered(
            "hash and net scalars",
            "SELECT SHA1(note), CRC32(note) FROM events WHERE id = 1",
        ),
        ordered(
            "soundex and trigonometric scalars",
            "SELECT SOUNDEX('Hello'), SOUNDEX('Quadratically'), SOUNDEX('a!b-2c'), \
                    SOUNDEX(NULL), SIN(0), COS(0), TAN(0), ASIN(2), ACOS(2), \
                    ATAN(1), ATAN(1, 2), ATAN2(1, 2), DEGREES(PI()), \
                    RADIANS(180)",
        ),
        // WITH ROLLUP: subtotal and grand-total rows, rolled keys NULL
        // outside aggregates (HAVING included), GROUPING() telling them
        // from stored NULLs, no rows over an empty input.
        ordered(
            "group by with rollup",
            "SELECT active, COUNT(*), SUM(score) FROM events \
             GROUP BY active WITH ROLLUP ORDER BY active",
        ),
        unordered(
            "group by with rollup",
            "SELECT active, note, COUNT(*), GROUPING(active, note), GROUPING(note) \
             FROM events GROUP BY active, note WITH ROLLUP",
        ),
        ordered(
            "group by with rollup",
            "SELECT tag, COUNT(*) AS c FROM events GROUP BY tag WITH ROLLUP \
             HAVING c > 1 ORDER BY c DESC, tag",
        ),
        unordered(
            "group by with rollup",
            "SELECT status, COUNT(*), SUM(total) FROM orders GROUP BY status WITH ROLLUP",
        ),
        ordered(
            "group by with rollup",
            "SELECT active, MAX(score) FROM events GROUP BY active WITH ROLLUP \
             ORDER BY active DESC LIMIT 2",
        ),
        unordered(
            "group by with rollup",
            "SELECT active, COUNT(*) FROM events WHERE score < 0 GROUP BY active WITH ROLLUP",
        ),
        // A constant item keeps its value in the super-aggregate rows, an
        // item that is itself a still-grouped key keeps its value while a
        // column inside it rolls up, and an aliased key rolls up its own
        // item only.
        unordered(
            "group by with rollup",
            "SELECT active, 1+1, 'k', COUNT(*) FROM events GROUP BY 1 WITH ROLLUP",
        ),
        unordered(
            "group by with rollup",
            "SELECT LEFT(name, 7), name, SUM(score) FROM events WHERE id < 4 \
             GROUP BY 1, 2 WITH ROLLUP",
        ),
        unordered(
            "group by with rollup",
            "SELECT LEFT(name, 7) AS p, name, SUM(score) FROM events WHERE id < 4 \
             GROUP BY p, name WITH ROLLUP",
        ),
        unordered(
            "group by with rollup",
            "SELECT active, note, active AS a2, COUNT(*) FROM events \
             GROUP BY active, note, a2 WITH ROLLUP",
        ),
        // An unqualified outer column whose name the select-list
        // subquery's table also has is the outer query's own.
        ordered(
            "scalar subquery leaves outer names alone",
            "SELECT id, (SELECT COUNT(*) FROM orders r WHERE r.user_id = o.id) FROM users o \
             ORDER BY id",
        ),
        ordered(
            "scalar subquery leaves outer names alone",
            "SELECT id, name, (SELECT MAX(r.total) FROM orders r WHERE r.user_id = o.id) AS m \
             FROM users o WHERE id > 2 ORDER BY id DESC",
        ),
        ordered(
            "scalar subquery leaves outer names alone",
            "SELECT id, (SELECT COUNT(*) FROM orders r WHERE r.user_id = o.id AND id > 3) AS c \
             FROM users o GROUP BY id HAVING id < 6 ORDER BY id",
        ),
        // Hex literals read as the unsigned integer their bytes spell where
        // a number is wanted, and stay bytes where a string is.
        ordered(
            "hex literals as numbers",
            "SELECT CAST(0xb3 AS SIGNED), CAST(0xfffffffffffffffe AS SIGNED), \
                    CAST(0xffffffffffffffff AS UNSIGNED), CAST(0x8fffffffffffffff AS SIGNED), \
                    CAST(X'0a' AS DECIMAL(5,1)), 0x0a + 0",
        ),
        ordered(
            "hex literals as numbers",
            "SELECT id FROM events WHERE id = 0x03 OR id IN (0x05, 7) ORDER BY id",
        ),
        ordered(
            "hex literals as numbers",
            "SELECT id FROM events WHERE score > 0x28 ORDER BY id",
        ),
        ordered(
            "hex literals as numbers",
            "SELECT id FROM events WHERE id IN (CAST(0x01 AS UNSIGNED), 0x02) ORDER BY id",
        ),
        ordered(
            "hex literals as numbers",
            "SELECT 0x61 = 'a', HEX(0x61), 0x61 < 'b'",
        ),
        ordered(
            "inequality joins",
            "SELECT o.id, p.id FROM orders AS o JOIN orders AS p ON p.placed_at > o.placed_at \
             AND p.user_id < o.user_id ORDER BY o.id, p.id",
        ),
        ordered(
            "inequality joins",
            "SELECT u.id, o.id FROM users AS u LEFT JOIN orders AS o \
             ON o.id BETWEEN u.id AND u.id + 1 ORDER BY u.id, o.id",
        ),
        ordered(
            "correlated subqueries over joins",
            "SELECT u.id FROM users AS u WHERE EXISTS (SELECT 1 FROM orders AS o JOIN users AS v \
             ON v.id = o.user_id WHERE o.user_id = u.id AND o.status = 'shipped') ORDER BY u.id",
        ),
        ordered(
            "correlated subqueries over joins",
            "SELECT u.id FROM users AS u WHERE NOT EXISTS (SELECT 1 FROM orders AS o JOIN users AS v \
             ON v.id = o.user_id WHERE o.user_id = u.id AND o.status = 'shipped') ORDER BY u.id",
        ),
        ordered(
            "correlated subqueries over joins",
            "SELECT u.id FROM users AS u WHERE u.id IN (SELECT o.user_id FROM orders AS o \
             JOIN orders AS p ON p.user_id = o.user_id WHERE p.id <> o.id AND o.id > u.id) ORDER BY u.id",
        ),
        ordered(
            "correlated subqueries over joins",
            "SELECT u.id FROM users AS u WHERE EXISTS (SELECT o.status FROM orders AS o \
             WHERE o.user_id = u.id GROUP BY o.status) ORDER BY u.id",
        ),
        // Correlated scalar aggregates over a join, answered for every
        // outer row in one execution: SUM and AVG over no rows are NULL
        // where COUNT is 0, a NULL outer value matches nothing, a nested IN
        // may be correlated to the same outer row, and HAVING and ORDER BY
        // read the same answers the select list shows.
        ordered(
            "correlated aggregates over joins",
            "SELECT u.id, (SELECT SUM(o.total) FROM orders AS o JOIN users AS v ON v.id = o.user_id \
             WHERE o.user_id = u.id AND o.status = 'shipped') AS total, (SELECT COUNT(*) FROM \
             orders AS o JOIN users AS v ON v.id = o.user_id WHERE o.user_id = u.id AND \
             o.status = 'shipped') AS n FROM users AS u ORDER BY u.id",
        ),
        ordered(
            "correlated aggregates over joins",
            "SELECT e.id, (SELECT COUNT(*) FROM events AS f JOIN users AS v ON v.id = f.id \
             WHERE f.note = e.note) AS n, (SELECT MAX(f.id) FROM events AS f LEFT JOIN users AS v \
             ON v.id = f.id WHERE f.note = e.note AND f.id <> e.id) AS other FROM events AS e \
             ORDER BY e.id",
        ),
        ordered(
            "correlated aggregates over joins",
            "SELECT u.id, (SELECT COUNT(DISTINCT o.status) FROM orders AS o WHERE o.user_id = u.id \
             AND o.id IN (SELECT p.id FROM orders AS p WHERE p.user_id = u.id AND p.total > 10)) \
             AS n FROM users AS u ORDER BY u.id",
        ),
        ordered(
            "correlated aggregates over joins",
            "SELECT u.id, (SELECT AVG(o.total) FROM orders AS o JOIN users AS v ON v.id = o.user_id \
             WHERE o.user_id = u.id) AS mean FROM users AS u HAVING mean IS NULL OR mean > 20 \
             ORDER BY mean DESC, u.id",
        ),
        ordered(
            "correlated aggregates over joins",
            "SELECT u.id, (SELECT MIN(o.total) FROM orders AS o JOIN users AS v ON v.id = o.user_id \
             WHERE o.user_id = u.id) AS least FROM users AS u ORDER BY least, u.id LIMIT 3",
        ),
        ordered(
            "correlated aggregates over joins",
            "SELECT u.id, (SELECT o.status FROM orders AS o JOIN users AS v ON v.id = o.user_id \
             WHERE o.user_id = u.id ORDER BY o.placed_at DESC, o.id DESC LIMIT 1) AS latest \
             FROM users AS u ORDER BY u.id",
        ),
        ordered(
            "correlated NOT IN over nullable columns",
            "SELECT e.id FROM events AS e WHERE e.note NOT IN (SELECT f.note FROM events AS f \
             WHERE f.id > e.id) ORDER BY e.id",
        ),
        ordered(
            "correlated NOT IN over nullable columns",
            "SELECT u.id FROM users AS u WHERE u.name NOT IN (SELECT e.note FROM events AS e \
             WHERE e.score > u.id) ORDER BY u.id",
        ),
        ordered(
            "regex position and occurrence",
            "SELECT id, REGEXP_INSTR(name, '[aeiou]', 1, 2), REGEXP_INSTR(name, '[aeiou]+', 2, 1, 1), \
             REGEXP_SUBSTR(name, '[a-z]+', 2, 1), REGEXP_SUBSTR(note, 'A', 1, 1, 'c'), \
             REGEXP_REPLACE(name, '[aeiou]', '*', 2, 2), REGEXP_REPLACE(name, 'x*', '-', 1, 3) \
             FROM events ORDER BY id",
        ),
        ordered(
            "regex position and occurrence",
            "SELECT REGEXP_REPLACE('aaa', 'a*', 'X'), REGEXP_INSTR('abcabc', 'bc', 1, 2, 1), \
                    REGEXP_SUBSTR('abc', '^b', 2), REGEXP_SUBSTR('a\\nb', '^b', 2, 1, 'm')",
        ),
        ordered(
            "compound interval expressions and microseconds",
            "SELECT id, DATE_ADD(placed_at, INTERVAL CONCAT(id, ':30') HOUR_MINUTE), \
                    DATE_SUB(placed_at, INTERVAL '1 2:3:4.5' DAY_MICROSECOND), \
                    DATE_ADD('2024-01-01 00:00:00', INTERVAL '1.000005' SECOND_MICROSECOND), \
                    DATE_ADD('2024-01-01 00:00:00', INTERVAL '1.0' SECOND_MICROSECOND) \
             FROM orders ORDER BY id",
        ),
        ordered(
            "time as a duration",
            "SELECT GROUP_CONCAT(t ORDER BY t), MIN(t), MAX(t), \
                    SUM(t > CAST('20:00:00' AS TIME)), ADDTIME('01:00:00', '00:30:00') * 2 \
             FROM (SELECT CAST(CONCAT(score * 3 - 100, ':15:00') AS TIME) t FROM events) x",
        ),
        ordered(
            "recursive cte with two members",
            "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 5 \
             UNION ALL SELECT n + 10 FROM r WHERE n < 3) SELECT n FROM r ORDER BY n",
        ),
        ordered(
            "recursive cte stopped by limit",
            "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r LIMIT 7) \
             SELECT SUM(n), COUNT(*) FROM r",
        ),
        ordered(
            "json against text and json extremes",
            "SELECT id, JSON_EXTRACT(meta, '$.tags[0]') = 'premium', \
                    JSON_EXTRACT(meta, '$.tags[0]') IN ('gift', 'bulk') \
             FROM orders ORDER BY id",
        ),
        ordered(
            "json against text over a column",
            "SELECT id FROM orders WHERE meta = 'premium' ORDER BY id",
        ),
        ordered(
            "json extremes",
            "SELECT MIN(JSON_EXTRACT(meta, '$.score')), MAX(JSON_EXTRACT(meta, '$.score')) \
             FROM orders",
        ),
        ordered(
            "week and quarter intervals",
            "SELECT DATE_ADD('2024-01-01', INTERVAL 2 WEEK), DATE_ADD('2024-01-01', INTERVAL 1.5 WEEK), \
                    DATE('2024-01-10') - INTERVAL 1 WEEK, DATE_ADD('2024-01-31', INTERVAL 1 QUARTER), \
                    DATE_SUB('2024-05-31 10:00:00', INTERVAL 1 QUARTER), TIMESTAMPADD(WEEK, 1, '2024-01-01'), \
                    TIMESTAMPADD(QUARTER, -1, '2024-03-31'), TIMESTAMPDIFF(WEEK, '2024-01-01', '2024-01-14'), \
                    TIMESTAMPDIFF(WEEK, '2024-01-14', '2024-01-01'), TIMESTAMPDIFF(QUARTER, '2024-01-15', '2024-07-14')",
        ),
        ordered(
            "week and quarter intervals",
            "SELECT id, DATE_ADD(placed_at, INTERVAL user_id WEEK), TIMESTAMPDIFF(QUARTER, placed_at, '2026-01-01') \
             FROM orders ORDER BY id",
        ),
        ordered(
            "negation of non-numeric operands",
            "SELECT -'3', -CONCAT('3', 4), -TRUE, - -TRUE, -0xf, -CAST(1 AS UNSIGNED), -'2.5e1'",
        ),
        // Row constructors: pairwise equality, lexicographic ordering, and
        // MySQL's NULL where no pair settles the answer.
        ordered(
            "row constructor comparisons",
            "SELECT (1, NULL) = (1, 2), (1, NULL) = (2, 2), ROW(1, 2) <=> ROW(1, 2), \
                    (1, 2) <=> (1, NULL), (1, 2) < (1, 3), (2, NULL) > (1, 5), \
                    (1, NULL) NOT IN ((1, 2), (3, 4)), (1, 2) IN ((3, 4), (1, 2))",
        ),
        ordered(
            "row constructor comparisons",
            "SELECT id FROM events WHERE (active, score) > (0, 50) ORDER BY id",
        ),
        ordered(
            "row constructor comparisons",
            "SELECT id FROM events WHERE (tag, active) IN (('red', 0), ('blue', 1)) ORDER BY id",
        ),
        ordered(
            "row constructor comparisons",
            "SELECT id, (note, id) <> ('Alpha', 1) FROM events \
             WHERE (id, score) <= (4, 40) ORDER BY id",
        ),
        ordered(
            "row constructor comparisons",
            "SELECT id, name FROM users WHERE (id, name) IN \
             (SELECT user_id, 'Ada' FROM orders UNION SELECT 3, name FROM users) ORDER BY id",
        ),
        ordered(
            "row constructor comparisons",
            "SELECT id, (user_id, status) IN (SELECT id, 'shipped' FROM users WHERE id < 3), \
                    (user_id, status) NOT IN (SELECT user_id, status FROM orders WHERE id < 3) \
             FROM orders ORDER BY id",
        ),
        ordered(
            "row constructor comparisons",
            "SELECT u.id FROM users AS u WHERE (u.id, 'shipped') IN \
             (SELECT o.user_id, o.status FROM orders AS o WHERE o.user_id = u.id) ORDER BY u.id",
        ),
        // Composite EXTRACT units: concatenated decimal per MySQL.
        ordered(
            "extract composite units",
            "SELECT EXTRACT(YEAR_MONTH FROM '2025-07-21 10:40:50'), \
                    EXTRACT(DAY_HOUR FROM '2025-07-21 10:40:50'), \
                    EXTRACT(DAY_MINUTE FROM '2025-07-21 10:40:50'), \
                    EXTRACT(DAY_SECOND FROM '2025-07-21 10:40:50'), \
                    EXTRACT(HOUR_MINUTE FROM '2025-07-21 10:40:50'), \
                    EXTRACT(HOUR_SECOND FROM '2025-07-21 10:40:50'), \
                    EXTRACT(MINUTE_SECOND FROM '2025-07-21 10:40:50'), \
                    EXTRACT(YEAR_MONTH FROM '2025-01-05'), \
                    EXTRACT(MINUTE_SECOND FROM '2025-01-05 00:00:07')",
        ),
        ordered(
            "extract fractional composite units",
            "SELECT EXTRACT(MICROSECOND FROM '2025-07-21 10:40:50.123456'), \
                    EXTRACT(SECOND_MICROSECOND FROM '2025-07-21 10:40:50.123456'), \
                    EXTRACT(MINUTE_MICROSECOND FROM '2025-07-21 10:40:50.123456'), \
                    EXTRACT(HOUR_MICROSECOND FROM '2025-07-21 10:40:50.123456'), \
                    EXTRACT(DAY_MICROSECOND FROM '2025-07-21 10:40:50.123456')",
        ),
        // Theta joins: range and inequality ON conditions on the nested
        // loop, plus equality+range mixes on the hash join's residual.
        unordered(
            "theta joins",
            "SELECT a.id, COUNT(b.id) FROM events a JOIN events b ON b.id < a.id \
             GROUP BY a.id",
        ),
        unordered(
            "theta joins",
            "SELECT a.id, COUNT(b.id) FROM events a LEFT JOIN events b \
             ON b.id < a.id AND b.id > 2 GROUP BY a.id",
        ),
        ordered(
            "theta joins",
            "SELECT COUNT(*) FROM events a JOIN events b ON a.id <> b.id",
        ),
        ordered(
            "theta joins",
            "SELECT COUNT(*) FROM events a JOIN events b \
             ON a.id = b.id AND b.id BETWEEN 2 AND 4",
        ),
        // Correlated subqueries with range predicates: decorrelated where a
        // comparison spans the scopes, dependent execution elsewhere - and
        // in a self-join, where table keys collapse, the predicate must
        // never sink into the scan.
        ordered(
            "correlated ranges",
            "SELECT COUNT(*) FROM events a \
             WHERE EXISTS (SELECT 1 FROM events b WHERE b.id < a.id)",
        ),
        ordered(
            "correlated ranges",
            "SELECT COUNT(*) FROM events a \
             WHERE NOT EXISTS (SELECT 1 FROM events b WHERE b.id = a.id AND b.id > 3)",
        ),
        ordered(
            "correlated ranges",
            "SELECT COUNT(*) FROM events a \
             WHERE a.id IN (SELECT b.id FROM events b WHERE b.id >= a.id AND b.id > 2)",
        ),
        ordered(
            "correlated ranges",
            "SELECT COUNT(*) FROM events e \
             WHERE EXISTS (SELECT 1 FROM users u WHERE u.id <> e.id)",
        ),
        // RIGHT JOIN in longer chains and nested join groups as right
        // inputs.
        unordered(
            "chained right joins",
            "SELECT c.id, a.id FROM events a JOIN events b ON a.id = b.id AND a.id < 3 \
             RIGHT JOIN events c ON c.id = a.id",
        ),
        unordered(
            "chained right joins",
            "SELECT e.id, u.id FROM events e \
             LEFT JOIN (users u JOIN events x ON u.id = x.id) ON e.id = u.id",
        ),
        ordered(
            "chained right joins",
            "SELECT COUNT(*) FROM events a RIGHT JOIN users u ON u.id = a.id \
             RIGHT JOIN events c ON c.id = u.id",
        ),
        // A subquery in an inner join's ON, with a RIGHT join after it: the
        // inner join becomes the right input of a left join, so the
        // subquery has to stay in the ON it was written in.
        unordered(
            "chained right joins",
            "SELECT c.id, a.id FROM events a \
             JOIN events b ON a.id = b.id AND EXISTS (SELECT 1 FROM users u WHERE u.id = b.id) \
             RIGHT JOIN events c ON c.id = a.id",
        ),
        unordered(
            "chained right joins",
            "SELECT c.id, b.id FROM events a \
             JOIN events b ON a.id = b.id AND b.id IN (SELECT u.id FROM users u WHERE u.id > 2) \
             RIGHT JOIN users c ON c.id = a.id",
        ),
        unordered("hand-written distinct", "SELECT DISTINCT note FROM events"),
        unordered(
            "hand-written distinct",
            "SELECT DISTINCT active, note FROM events",
        ),
        ordered(
            "hand-written left join",
            "SELECT e.id, u.name FROM events e LEFT JOIN users u ON e.id = u.id \
             WHERE e.id >= 7 ORDER BY e.id",
        ),
        ordered(
            "hand-written left join",
            "SELECT e.id FROM events e LEFT JOIN users u ON e.id = u.id \
             WHERE u.id IS NULL ORDER BY e.id",
        ),
        ordered(
            "hand-written cross join",
            "SELECT e.id AS event_id, u.id AS user_id FROM events e CROSS JOIN users u \
             WHERE e.id >= 9 AND u.id <= 2 ORDER BY event_id, user_id",
        ),
        ordered(
            "hand-written using join",
            "SELECT id, e.name, u.name FROM events e JOIN users u USING (id) \
             WHERE id >= 3 ORDER BY id",
        ),
        ordered(
            "hand-written using join",
            "SELECT * FROM events e JOIN users u USING (id) ORDER BY id",
        ),
        ordered(
            "hand-written using join",
            "SELECT * FROM events e LEFT JOIN users u USING (id) ORDER BY id",
        ),
        ordered(
            "hand-written using join",
            "SELECT id, u.id FROM events e LEFT JOIN users u USING (id) \
             ORDER BY e.id",
        ),
        ordered(
            "hand-written using join",
            "SELECT * FROM events RIGHT JOIN users USING (id) ORDER BY id",
        ),
        ordered(
            "hand-written using join",
            "SELECT * FROM events e JOIN users u USING (id, name) ORDER BY id",
        ),
        ordered(
            "hand-written natural join",
            "SELECT * FROM events NATURAL JOIN users ORDER BY id",
        ),
        ordered(
            "hand-written natural join",
            "SELECT id, name FROM events NATURAL LEFT JOIN users ORDER BY id",
        ),
        ordered(
            "hand-written parenthesized inner join",
            "SELECT e.id, e.name, u.name FROM \
             (events e INNER JOIN users u ON e.id = u.id) ORDER BY e.id",
        ),
        ordered(
            "hand-written scalar subquery",
            "SELECT e.id, (SELECT COUNT(*) FROM users u WHERE u.id = e.id) AS n \
             FROM events e ORDER BY e.id",
        ),
        ordered(
            "hand-written scalar subquery",
            "SELECT e.id, (SELECT COUNT(*) FROM users u WHERE u.id = e.id AND u.id >= 3) AS n \
             FROM events e ORDER BY e.id",
        ),
        ordered(
            "hand-written scalar subquery",
            "SELECT e.id, (SELECT SUM(u.id) FROM users u WHERE u.id = e.id) AS total \
             FROM events e ORDER BY e.id",
        ),
        ordered(
            "hand-written scalar subquery",
            "SELECT e.id, (SELECT MIN(u.name) FROM users u WHERE u.id = e.id) AS lo \
             FROM events e WHERE e.active = TRUE ORDER BY e.id",
        ),
        ordered(
            "hand-written scalar subquery",
            "SELECT e.id, (SELECT AVG(u.id) FROM users u WHERE u.id = e.id) AS mean \
             FROM events e ORDER BY e.id",
        ),
        ordered(
            "hand-written scalar subquery unique lookup",
            "SELECT e.id, (SELECT u.name FROM users u WHERE u.id = e.id) AS user_name \
             FROM events e ORDER BY e.id",
        ),
        ordered(
            "hand-written convert_tz",
            "SELECT CONVERT_TZ('2026-03-08 06:30:00','+00:00','+05:30'), \
             CONVERT_TZ('2026-03-08 06:30:00','+05:30','-08:00'), \
             CONVERT_TZ('2026-06-15 10:00:00.250','+00:00','+02:00')",
        ),
        ordered(
            "hand-written convert_tz",
            "SELECT CONVERT_TZ('2026-01-15 12:00:00','UTC','Asia/Kolkata'), \
             CONVERT_TZ('2026-01-15 12:00:00','Asia/Kolkata','UTC'), \
             CONVERT_TZ('2026-07-04 18:00:00','America/New_York','Europe/Paris')",
        ),
        ordered(
            "hand-written convert_tz",
            "SELECT CONVERT_TZ('2026-11-01 05:30:00','UTC','America/New_York'), \
             CONVERT_TZ('2026-11-01 01:30:00','America/New_York','UTC')",
        ),
        ordered(
            "hand-written convert_tz",
            "SELECT CONVERT_TZ('2026-06-15 10:00:00','Bad/Zone','UTC'), \
             CONVERT_TZ(NULL,'+00:00','+01:00'), \
             CONVERT_TZ('not a datetime','+00:00','+01:00')",
        ),
        ordered(
            "hand-written char and rand",
            "SELECT CHAR(77,121,83,81,76), CHAR(256), CHAR(77,NULL,121), \
             CHAR(id + 64) FROM events WHERE id <= 3 ORDER BY id",
        ),
        ordered(
            "hand-written char and rand",
            "SELECT RAND() >= 0 AND RAND() < 1, RAND() <> RAND() OR RAND() <> RAND()",
        ),
        unordered(
            "hand-written cross join",
            "SELECT e.name, u.name FROM events e, users u \
             WHERE e.id = 10 AND u.id >= 7",
        ),
        ordered(
            "hand-written null predicates",
            "SELECT id FROM events WHERE note IS NULL OR active = TRUE ORDER BY id",
        ),
        ordered(
            "hand-written null predicates",
            "SELECT id FROM events WHERE NOT (note = 'alpha') ORDER BY id",
        ),
        ordered(
            "hand-written null predicates",
            "SELECT id FROM events WHERE note = 'alpha' OR note IS NULL ORDER BY id",
        ),
        ordered(
            "hand-written null predicates",
            "SELECT id FROM events WHERE note <> 'alpha' AND note IS NOT NULL ORDER BY id",
        ),
        ordered(
            "hand-written logic",
            "SELECT TRUE OR NULL, FALSE AND NULL, NOT NULL, NULL XOR TRUE",
        ),
        ordered(
            "hand-written logic",
            "SELECT id, (id = 1 AND active) OR id = 3 FROM events \
             WHERE id <= 3 ORDER BY id",
        ),
        ordered(
            "hand-written strings",
            "SELECT UPPER('Pintáil'), LOWER('MiXeD'), LENGTH('Pintáil'), \
             CHAR_LENGTH('Pintáil')",
        ),
        ordered(
            "hand-written hashes",
            "SELECT MD5(''), MD5('abc'), MD5(42), MD5(NULL)",
        ),
        ordered(
            "hand-written strings",
            "SELECT 'Pintail' LIKE 'pin%', 'Pintail' NOT LIKE '%sql', \
             'a_b' LIKE 'a_b'",
        ),
        ordered(
            "hand-written date and time",
            "SELECT HOUR('2024-02-29 12:34:56'), \
             MINUTE('2024-02-29 12:34:56'), SECOND('2024-02-29 12:34:56')",
        ),
        ordered(
            "hand-written date and time",
            "SELECT UNIX_TIMESTAMP(FROM_UNIXTIME(1704067200)), \
             FROM_UNIXTIME(UNIX_TIMESTAMP('2024-01-01 12:34:56'))",
        ),
        ordered(
            "hand-written date and time",
            "SELECT DATE(NOW()) = CURDATE(), LENGTH(NOW()), CHAR_LENGTH(CURDATE())",
        ),
        ordered(
            "hand-written date and time",
            "SELECT DATE_FORMAT('2024-02-29 12:34:56', '%c/%e/%Y %k:%i:%s'), \
             DATE('2024-02-29 12:34:56')",
        ),
        // Every DATE_FORMAT directive MySQL defines, adjudicated by MySQL
        // itself. The previous coverage used only %c %e %Y %k %i %s — exactly
        // the directives that were either mapped or coincided with chrono's
        // dialect — which is why %W returning a week number and %v returning
        // a formatted date went unnoticed. Two dates: a leap day mid-year and
        // a January 1st that belongs to the previous week-year.
        ordered(
            "hand-written date format directives",
            "SELECT DATE_FORMAT('2024-02-29 12:34:56', \
             '%a|%b|%c|%D|%d|%e|%H|%h|%I|%i|%j|%k|%l|%M|%m|%p|%r|%S|%s|%T|%W|%w|%Y|%y')",
        ),
        ordered(
            "hand-written date format week numbering",
            "SELECT DATE_FORMAT('2024-02-29 12:34:56', '%U|%u|%V|%v|%X|%x'), \
             DATE_FORMAT('2021-01-01 00:00:00', '%U|%u|%V|%v|%X|%x'), \
             DATE_FORMAT('2023-01-01 00:00:00', '%U|%u|%V|%v|%X|%x'), \
             DATE_FORMAT('2019-12-30 00:00:00', '%U|%u|%V|%v|%X|%x')",
        ),
        ordered(
            "hand-written date format edges",
            "SELECT DATE_FORMAT('2024-01-01 00:05:00', '%h %l %p %k %H'), \
             DATE_FORMAT('2024-01-11 12:00:00', '%D %p'), \
             DATE_FORMAT('2024-01-21 23:59:59', '%D %r'), \
             DATE_FORMAT('2024-02-29 12:34:56', '%q'), \
             DATE_FORMAT('2024-02-29 12:34:56', '100%%'), \
             DATE_FORMAT('2024-02-29 12:34:56', 'no directives')",
        ),
        // The aggregates added for BI parity. MySQL adjudicates the edge
        // semantics that are easy to assume wrongly: BIT_AND over an empty
        // group is the fold identity (all ones) rather than NULL, and the
        // sample forms divide by n-1 so a single row is NULL while the
        // population forms are 0.
        ordered(
            "hand-written statistical aggregates",
            "SELECT STDDEV(score), STDDEV_POP(score), STDDEV_SAMP(score), \
             VARIANCE(score), VAR_POP(score), VAR_SAMP(score), STD(score) FROM events",
        ),
        ordered(
            "hand-written statistical aggregates grouped",
            "SELECT active, STDDEV_POP(score), VAR_SAMP(score) FROM events \
             GROUP BY active ORDER BY active",
        ),
        ordered(
            "hand-written statistical aggregate single row",
            "SELECT STDDEV_POP(score), STDDEV_SAMP(score), VAR_POP(score), VAR_SAMP(score) \
             FROM events WHERE id = 1",
        ),
        ordered(
            "hand-written statistical aggregate empty group",
            "SELECT STDDEV_POP(score), STDDEV_SAMP(score), VARIANCE(score) \
             FROM events WHERE id > 1000",
        ),
        ordered(
            "hand-written bit aggregates",
            "SELECT BIT_AND(score), BIT_OR(score), BIT_XOR(score) FROM events",
        ),
        ordered(
            "hand-written bit aggregates grouped",
            "SELECT active, BIT_AND(id), BIT_OR(id), BIT_XOR(id) FROM events \
             GROUP BY active ORDER BY active",
        ),
        ordered(
            "hand-written bit aggregates empty group",
            "SELECT BIT_AND(score), BIT_OR(score), BIT_XOR(score) FROM events WHERE id > 1000",
        ),
        // ANY_VALUE is nondeterministic in MySQL, so it can only be compared
        // where the column is functionally dependent on the grouping key —
        // which is also the only shape clients emit it in.
        ordered(
            "hand-written any_value",
            "SELECT id, ANY_VALUE(name), ANY_VALUE(score) FROM events GROUP BY id ORDER BY id",
        ),
        // ANY_VALUE is not an aggregate: with no GROUP BY and no other
        // aggregate, the query is not aggregated, so an empty filter returns
        // no rows rather than one NULL row, and an unfiltered scan returns
        // every row rather than one.
        ordered(
            "hand-written any_value empty group",
            "SELECT ANY_VALUE(name) FROM events WHERE id > 1000",
        ),
        ordered(
            "hand-written any_value ungrouped",
            "SELECT ANY_VALUE(name) FROM events ORDER BY 1",
        ),
        ordered(
            "hand-written any_value ungrouped expression",
            "SELECT ANY_VALUE(score) + 1 FROM events WHERE id <= 3 ORDER BY 1",
        ),
        // CAST to a temporal target must convert, not relabel: DATE has to
        // drop the time, and an uninterpretable value is NULL rather than an
        // error. Before this, DATETIME reached neither the CHAR nor the INT
        // branch of the target table and rejected outright.
        ordered(
            "hand-written cast temporal",
            "SELECT CAST('2024-02-29 12:34:56' AS DATE), \
             CAST('2024-02-29' AS DATETIME), \
             CAST('2024-02-29 12:34:56' AS DATETIME), \
             CAST('2024-02-29 12:34:56.789' AS DATETIME(3)), \
             CAST('12:34:56.7896' AS TIME(3)), \
             CAST('-12:34:56.123456' AS TIME(6)), \
             CAST('1 02:03:04' AS TIME), CAST('1112' AS TIME), \
             CAST('101112' AS TIME), TIME('101112'), \
             CAST('2026-08-06 07:08:09.987654' AS TIME(3)), \
             CAST('850:00:00' AS TIME)",
        ),
        ordered(
            "hand-written cast binary width",
            "SELECT LENGTH(CAST(1 AS BINARY(100))), \
             CAST(1 AS BINARY(2000000000)), \
             LENGTH(CAST('ab' AS BINARY(1)))",
        ),
        ordered(
            "hand-written cast temporal invalid",
            "SELECT CAST('not-a-date' AS DATE), CAST('' AS DATE), \
             CAST('2024-13-45' AS DATE)",
        ),
        ordered(
            "hand-written cast targets",
            "SELECT CAST(42 AS CHAR), CAST('42' AS SIGNED), CAST('42' AS UNSIGNED), \
             CAST(-1 AS SIGNED), CAST('3.7' AS DECIMAL(10,2)), CAST(1 AS CHAR(4)), \
             CAST('{\"aa\":1,\"b\":[true,null]}' AS JSON), \
             JSON_TYPE(CAST('[1,2]' AS JSON)), \
             CAST(0 AS YEAR), CAST('0' AS YEAR), CAST(69 AS YEAR), \
             CAST(70 AS YEAR), CAST(1944.5 AS YEAR), CAST(2156 AS YEAR), \
             CAST(CAST('2024-02-29' AS DATE) AS YEAR), CAST('11:35:00' AS YEAR), \
             CAST('1979aaa' AS YEAR), CAST('not-a-year' AS YEAR)",
        ),
        // JSON containment is asymmetric and recursive, which is the part
        // most likely to be subtly wrong: an array contains a bare scalar
        // when any element does, an object contains an object when every
        // candidate key matches, and scalars must be equal.
        ordered(
            "hand-written json contains",
            "SELECT JSON_CONTAINS('[1,2,3]', '2'), JSON_CONTAINS('[1,2,3]', '[1,3]'), \
             JSON_CONTAINS('[1,2,3]', '[1,4]'), JSON_CONTAINS('{\"a\":1,\"b\":2}', '{\"a\":1}'), \
             JSON_CONTAINS('{\"a\":1}', '{\"a\":2}'), JSON_CONTAINS('1', '1'), \
             JSON_CONTAINS('[[1,2]]', '[[1]]')",
        ),
        ordered(
            "hand-written json contains path",
            "SELECT JSON_CONTAINS_PATH('{\"a\":1,\"b\":2}', 'one', '$.a', '$.z'), \
             JSON_CONTAINS_PATH('{\"a\":1,\"b\":2}', 'all', '$.a', '$.z'), \
             JSON_CONTAINS_PATH('{\"a\":1,\"b\":2}', 'all', '$.a', '$.b')",
        ),
        ordered(
            "hand-written json length keys type",
            "SELECT JSON_LENGTH('[1,2,3]'), JSON_LENGTH('{\"a\":1,\"b\":2}'), \
             JSON_LENGTH('7'), JSON_LENGTH('{\"a\":[1,2,3]}', '$.a'), \
             JSON_KEYS('{\"b\":1,\"a\":2}'), JSON_KEYS('[1,2]'), \
             JSON_TYPE('[1]'), JSON_TYPE('{}'), JSON_TYPE('\"x\"'), \
             JSON_TYPE('1'), JSON_TYPE('1.5'), JSON_TYPE('true'), JSON_TYPE('null')",
        ),
        ordered(
            "hand-written json valid",
            "SELECT JSON_VALID('{\"a\":1}'), JSON_VALID('not json'), JSON_VALID('[1,2]'), \
             JSON_VALID('')",
        ),
        // SUBSTRING_INDEX counts from the right for a negative count and
        // returns the whole subject when the delimiter appears fewer times
        // than asked, which is what makes it usable for URL splitting.
        ordered(
            "hand-written substring_index",
            "SELECT SUBSTRING_INDEX('a/b/c', '/', 1), SUBSTRING_INDEX('a/b/c', '/', 2), \
             SUBSTRING_INDEX('a/b/c', '/', -1), SUBSTRING_INDEX('a/b/c', '/', -2), \
             SUBSTRING_INDEX('a/b/c', '/', 9), SUBSTRING_INDEX('a/b/c', '/', -9), \
             SUBSTRING_INDEX('a/b/c', '/', 0), SUBSTRING_INDEX('abc', '/', 1), \
             SUBSTRING_INDEX('a::b::c', '::', 2), SUBSTRING_INDEX('', '/', 1)",
        ),
        ordered(
            "hand-written conv",
            "SELECT CONV('a', 16, 2), CONV('6E', 18, 8), CONV(-17, 10, -18), \
             CONV('ff', 16, 10), CONV('1111', 2, 16), CONV('zz', 36, 10), \
             CONV('0', 10, 10), CONV('7fffffffffffffff', 16, 10)",
        ),
        ordered(
            "hand-written maketime",
            "SELECT MAKETIME(12, 15, 30), MAKETIME(0, 0, 0), MAKETIME(-1, 30, 0), \
             MAKETIME(1, 60, 0), MAKETIME(1, 0, 60)",
        ),
        // The offset window functions. LAST_VALUE is the case worth pinning:
        // under MySQL's default frame it reads the last row of the CURRENT
        // PEER GROUP, not of the partition, so with a unique ORDER BY key it
        // returns the current row's own value. Reading it as "last row of the
        // partition" is the common mistake and these cases would catch it.
        ordered(
            "hand-written lag lead",
            "SELECT id, LAG(score) OVER (ORDER BY id), LEAD(score) OVER (ORDER BY id) \
             FROM events ORDER BY id",
        ),
        ordered(
            "hand-written lag lead offset default",
            "SELECT id, LAG(score, 2, -1) OVER (ORDER BY id), \
             LEAD(score, 3, -1) OVER (ORDER BY id), \
             LAG(score, 0) OVER (ORDER BY id) FROM events ORDER BY id",
        ),
        ordered(
            "hand-written lag lead partitioned",
            "SELECT id, active, LAG(score) OVER (PARTITION BY active ORDER BY id), \
             LEAD(score) OVER (PARTITION BY active ORDER BY id) FROM events ORDER BY id",
        ),
        ordered(
            "hand-written ntile",
            "SELECT id, NTILE(3) OVER (ORDER BY id), NTILE(4) OVER (ORDER BY id), \
             NTILE(1) OVER (ORDER BY id), NTILE(20) OVER (ORDER BY id) \
             FROM events ORDER BY id",
        ),
        ordered(
            "hand-written first last value unique order",
            "SELECT id, FIRST_VALUE(score) OVER (ORDER BY id), \
             LAST_VALUE(score) OVER (ORDER BY id) FROM events ORDER BY id",
        ),
        ordered(
            "hand-written first last value peer groups",
            "SELECT id, active, FIRST_VALUE(score) OVER (ORDER BY active), \
             LAST_VALUE(score) OVER (ORDER BY active) FROM events ORDER BY id",
        ),
        ordered(
            "hand-written first last value no order",
            "SELECT id, FIRST_VALUE(score) OVER (PARTITION BY active), \
             LAST_VALUE(score) OVER (PARTITION BY active) FROM events ORDER BY id",
        ),
        // Explicit ROWS frames: running totals and moving windows.
        ordered(
            "hand-written window rows frames",
            "SELECT id, \
             SUM(score) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW), \
             SUM(score) OVER (ORDER BY id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW), \
             SUM(score) OVER (ORDER BY id ROWS 2 PRECEDING), \
             SUM(score) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) \
             FROM events ORDER BY id",
        ),
        ordered(
            "hand-written window rows frames unbounded",
            "SELECT id, \
             MAX(score) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW), \
             COUNT(score) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW), \
             SUM(score) OVER (ORDER BY id ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING) \
             FROM events ORDER BY id",
        ),
        // The four divergences repaired this batch.
        ordered(
            "repaired trim whitespace class",
            "SELECT HEX(TRIM(CHAR(9))), HEX(TRIM(' a ')), HEX(TRIM(CONCAT(CHAR(9), 'a')))",
        ),
        // The wrapped value carries a newline at column 76, which the
        // comparison harness cannot represent — it parses MySQL's output one
        // line per row, so a value containing a newline splits into two. The
        // length and the substituted form pin the same behaviour without
        // tripping over that.
        ordered(
            "repaired base64 wrapping",
            "SELECT LENGTH(TO_BASE64(REPEAT('a', 58))), \
             REPLACE(TO_BASE64(REPEAT('a', 58)), CHAR(10), '|'), \
             LENGTH(TO_BASE64(REPEAT('a', 10))), TO_BASE64(REPEAT('a', 10))",
        ),
        ordered(
            "repaired sec_to_time fraction",
            "SELECT SEC_TO_TIME(1.5), SEC_TO_TIME(1), SEC_TO_TIME(90)",
        ),
        // A named window must resolve to exactly what the inline form means.
        // An explicit RANGE frame with offsetless bounds differs from ROWS
        // only in treating CURRENT ROW as the whole peer group. The tied
        // ORDER BY key is what distinguishes the two readings.
        ordered(
            "hand-written window range frames",
            "SELECT id, \
             SUM(score) OVER (ORDER BY id RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW), \
             SUM(score) OVER (ORDER BY id RANGE BETWEEN UNBOUNDED PRECEDING \
             AND UNBOUNDED FOLLOWING) FROM events ORDER BY id",
        ),
        ordered(
            "hand-written window range peer groups",
            "SELECT id, active, \
             SUM(score) OVER (ORDER BY active RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW), \
             SUM(score) OVER (ORDER BY active RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) \
             FROM events ORDER BY id",
        ),
        ordered(
            "hand-written window numeric range offsets",
            "SELECT id, score, \
             SUM(score) OVER (ORDER BY score RANGE BETWEEN 10 PRECEDING AND CURRENT ROW), \
             COUNT(*) OVER (ORDER BY score DESC RANGE BETWEEN 5 PRECEDING AND 5 FOLLOWING), \
             SUM(score) OVER (ORDER BY score RANGE BETWEEN 0.5 PRECEDING AND CURRENT ROW) \
             FROM events ORDER BY id",
        ),
        ordered(
            "hand-written window temporal range offsets",
            "SELECT id, COUNT(*) OVER (ORDER BY \
             CAST(CONCAT('2024-01-', LPAD(id, 2, '0')) AS DATE) \
             RANGE BETWEEN INTERVAL 2 DAY PRECEDING AND CURRENT ROW) \
             FROM events ORDER BY id",
        ),
        ordered(
            "hand-written named windows",
            "SELECT id, SUM(score) OVER w, ROW_NUMBER() OVER w FROM events \
             WINDOW w AS (ORDER BY id) ORDER BY id",
        ),
        ordered(
            "hand-written named windows with frame",
            "SELECT id, SUM(score) OVER w FROM events \
             WINDOW w AS (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) ORDER BY id",
        ),
        ordered(
            "hand-written named windows partitioned",
            "SELECT id, active, SUM(score) OVER w, LAG(score) OVER w FROM events \
             WINDOW w AS (PARTITION BY active ORDER BY id) ORDER BY id",
        ),
        ordered(
            "hand-written named window extension",
            "SELECT id, active, SUM(score) OVER (w ORDER BY id \
             ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM events \
             WINDOW w AS (PARTITION BY active) ORDER BY id",
        ),
        ordered(
            "hand-written chained named windows",
            "SELECT id, active, SUM(score) OVER rolling FROM events \
             WINDOW base AS (PARTITION BY active), \
             ordered AS (base ORDER BY id), \
             rolling AS (ordered ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) \
             ORDER BY id",
        ),
        // The isolation that found this: CHAR and CONCAT both agreed with
        // MySQL, so the decoder's whitespace set was the only suspect left.
        ordered(
            "repaired from_base64 whitespace set",
            "SELECT HEX(CHAR(11)), HEX(CONCAT('YQ==', CHAR(11))), \
             HEX(FROM_BASE64('YQ==')), HEX(FROM_BASE64(CONCAT('YQ==', CHAR(11)))), \
             HEX(FROM_BASE64('YQ== ')), HEX(FROM_BASE64(CONCAT('YQ==', CHAR(9))))",
        ),
        ordered(
            "repaired exact literal rounding",
            "SELECT ROUND(1.005, 2), ROUND(25E-1), ROUND(2.5), ROUND(-2.5), \
             ROUND(1.005E0, 2), CEIL(1.2), FLOOR(-1.2), 1 + 2.5, \
             ROUND(12.345, 2), TRUNCATE(1.999, 2)",
        ),
        // Defects a robustness review found in this batch, each adjudicated
        // rather than assumed. The two inferred claims are here too: CONV's
        // saturation on overflow, and JSON_KEYS's key ordering.
        ordered(
            "reviewed conv edges",
            "SELECT CONV('10000000000000000', 16, 10), CONV('ff', 16, 10), \
             CONV('zz', 36, 10), CONV('-17', 10, -18), CONV('1', 1, 10), CONV('1', 37, 10)",
        ),
        ordered(
            "reviewed maketime fraction",
            "SELECT MAKETIME(12, 15, 30.5), MAKETIME(12, 15, 30), MAKETIME(1, 60, 0)",
        ),
        // JSON_SEARCH: MySQL answers NULL for no match, a bare path for one
        // hit under 'one', and an array once several match under 'all'.
        ordered(
            "json search",
            "SELECT JSON_SEARCH('{\"a\":\"x\",\"b\":\"y\"}', 'one', 'x'), \
             JSON_SEARCH('{\"a\":\"x\",\"b\":\"x\"}', 'all', 'x'), \
             JSON_SEARCH('{\"a\":\"x\"}', 'one', 'zzz'), \
             JSON_SEARCH('[\"abc\",\"abd\"]', 'all', 'ab%'), \
             JSON_SEARCH('{\"a\":{\"b\":\"deep\"}}', 'one', 'deep'), \
             JSON_SEARCH('{\"a\":1}', 'one', '1')",
        ),
        ordered(
            "json value",
            "SELECT JSON_VALUE('{\"a\":\"x\"}', '$.a'), \
             JSON_VALUE('{\"a\":42}', '$.a'), \
             JSON_VALUE('{\"a\":42}', '$.zz'), \
             JSON_VALUE('{\"a\":\"7\"}', '$.a' RETURNING SIGNED), \
             JSON_VALUE('{\"a\":[1,2]}', '$.a[1]')",
        ),
        ordered(
            "json objectagg",
            "SELECT JSON_OBJECTAGG(name, score) FROM events",
        ),
        ordered(
            "json objectagg grouped",
            "SELECT active, JSON_OBJECTAGG(name, score), JSON_ARRAYAGG(score) FROM events \
             GROUP BY active ORDER BY active",
        ),
        ordered(
            "reviewed json keys ordering",
            "SELECT JSON_KEYS('{\"aa\":1,\"b\":2}'), JSON_KEYS('{\"b\":1,\"aa\":2}'), \
             JSON_KEYS('{\"c\":1,\"a\":2,\"bb\":3}')",
        ),
        ordered(
            "reviewed frame on extremes",
            "SELECT id, \
             LAST_VALUE(score) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING \
             AND UNBOUNDED FOLLOWING), \
             FIRST_VALUE(score) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) \
             FROM events ORDER BY id",
        ),
        ordered(
            "reviewed named window in arguments",
            "SELECT id, COALESCE(LAG(score) OVER w, 0) FROM events \
             WINDOW w AS (ORDER BY id) ORDER BY id",
        ),
        ordered(
            "reviewed grouped statistical aggregates",
            "SELECT active, STDDEV_POP(score), VAR_POP(score), BIT_OR(id), ANY_VALUE(active) \
             FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "repaired binary case sensitivity",
            "SELECT LOWER(CAST('ABC' AS BINARY)), UPPER(CAST('abc' AS BINARY)), \
             INSTR(CAST('A' AS BINARY), 'a'), LOCATE('a', CAST('A' AS BINARY)), \
             INSTR('A', 'a'), LOCATE('a', 'A'), INSTR(CAST('Aa' AS BINARY), 'a')",
        ),
        ordered(
            "repaired regexp unicode classes",
            "SELECT REGEXP_LIKE('\u{e9}', '[[:alpha:]]'), REGEXP_LIKE('a', '[[:alpha:]]'), \
             REGEXP_LIKE('1', '[[:alpha:]]'), REGEXP_LIKE('1', '[[:digit:]]')",
        ),
        ordered(
            "hand-written conditionals",
            "SELECT IF(NULL, 'yes', 'no'), COALESCE(NULL, 'first', 'second'), \
             NULLIF('Alpha', 'alpha'), \
             IF(1, CAST('1.25' AS DECIMAL(3,2)), 0), \
             CASE WHEN 0 THEN 0 ELSE CAST('2.50' AS DECIMAL(3,2)) END, \
             IFNULL(NULL, CAST('3.75' AS DECIMAL(3,2))), \
             COALESCE(NULL, CAST('4.50' AS DECIMAL(3,2)), 0), \
             NULLIF(CAST('9007199254740993' AS DECIMAL(16,0)), 9007199254740992), \
             NULLIF(CAST('9007199254740993' AS DECIMAL(16,0)), 9007199254740993)",
        ),
        ordered(
            "hand-written derived table",
            "SELECT d.active, COUNT(*) FROM \
             (SELECT id, active FROM events WHERE id >= 5) d \
             GROUP BY d.active ORDER BY d.active",
        ),
        ordered(
            "hand-written common table expression",
            "WITH missing AS (SELECT e.id FROM events e LEFT JOIN users u ON e.id = u.id \
             WHERE u.id IS NULL) SELECT id FROM missing ORDER BY id",
        ),
        ordered(
            "hand-written distinct aggregate",
            "SELECT COUNT(note), COUNT(DISTINCT note), COUNT(DISTINCT active, note), \
             GROUP_CONCAT(note), \
             GROUP_CONCAT(id, ':', name ORDER BY id SEPARATOR '|') FROM events",
        ),
        ordered(
            "hand-written null membership",
            "SELECT id FROM events WHERE note NOT IN ('missing', NULL) ORDER BY id",
        ),
        ordered(
            "hand-written null membership",
            "SELECT id FROM events WHERE note IN ('alpha', NULL) ORDER BY id",
        ),
        ordered(
            "hand-written null membership",
            "SELECT 1 IN (1, NULL), 2 IN (1, NULL), 2 NOT IN (1, NULL), \
             NULL IN (1, 2)",
        ),
        ordered(
            "hand-written grouping",
            "SELECT note, COUNT(*), MIN(name), MAX(name) FROM events \
             GROUP BY note ORDER BY note",
        ),
        ordered(
            "hand-written collation",
            "SELECT MIN(note), MAX(note), 'a' = 'a ', \
             'a' COLLATE utf8mb4_0900_ai_ci = 'A' FROM events",
        ),
        ordered(
            "collation unicode equality",
            "SELECT 'A' = 'a', 'É' = 'e', 'é' = 'e\u{301}', 'ß' = 'ss'",
        ),
        ordered(
            "collation locale-sensitive equality",
            "SELECT 'İ' = 'i', 'ı' = 'i', 'Æ' = 'ae', 'Œ' = 'oe'",
        ),
        ordered(
            "collation supplementary equality and order",
            "SELECT '😀' < '😁', '🪿' = '🪿', '𝔄' = 'A'",
        ),
        ordered(
            "collation no-pad and binary",
            "SELECT 'a' = 'a ', CAST('A' AS BINARY) = CAST('a' AS BINARY), \
             CAST('é' AS BINARY) = CAST('e' AS BINARY)",
        ),
        ordered(
            "collation explicit profile",
            "SELECT 'É' COLLATE utf8mb4_0900_ai_ci = \
             'e' COLLATE utf8mb4_0900_ai_ci",
        ),
        ordered(
            "collation grouping",
            "SELECT value, COUNT(*) FROM \
             (SELECT 'É' AS value UNION ALL SELECT 'e' UNION ALL SELECT 'z') c \
             GROUP BY value ORDER BY value",
        ),
        ordered(
            "collation distinct",
            "SELECT COUNT(DISTINCT value) FROM \
             (SELECT 'É' AS value UNION ALL SELECT 'e' UNION ALL SELECT 'z') c",
        ),
        ordered(
            "collation join",
            "SELECT COUNT(*) FROM (SELECT 'É' AS value) l \
             JOIN (SELECT 'e' AS value) r ON l.value = r.value",
        ),
        ordered(
            "collation membership",
            "SELECT 'É' IN ('e', 'z'), 'ß' IN ('ss'), 'x' IN ('y')",
        ),
        ordered(
            "collation pattern matching",
            "SELECT 'Éclair' LIKE 'e%', LOCATE('SS', 'straße'), \
             'straße' LIKE 'stra_e'",
        ),
        ordered(
            "collation extrema",
            "SELECT MIN(value), MAX(value) FROM \
             (SELECT 'Zulu' AS value UNION ALL SELECT 'alpha') c",
        ),
        ordered(
            "collation ordering",
            "SELECT value FROM \
             (SELECT 'éclair' AS value UNION ALL SELECT 'Elephant' UNION ALL SELECT 'zebra') c \
             ORDER BY value",
        ),
        ordered(
            "hand-written left join aggregate",
            "SELECT u.id IS NULL, COUNT(*) FROM events e LEFT JOIN users u ON e.id = u.id \
             GROUP BY u.id IS NULL ORDER BY u.id IS NULL",
        ),
        ordered(
            "hand-written relational subquery",
            "SELECT id FROM events WHERE id NOT IN (SELECT id FROM users) ORDER BY id",
        ),
        ordered(
            "hand-written relational subquery",
            "SELECT (SELECT MAX(id) FROM users), \
             10 IN (SELECT id FROM users), 8 IN (SELECT id FROM users)",
        ),
        unordered(
            "hand-written union all",
            "SELECT 3 AS value UNION ALL SELECT 1 UNION ALL SELECT 2",
        ),
        ordered(
            "hand-written union all",
            "SELECT note FROM events WHERE id <= 2 UNION ALL \
             SELECT note FROM events WHERE id >= 9 ORDER BY note",
        ),
        unordered(
            "hand-written left join distinct",
            "SELECT DISTINCT u.name FROM events e LEFT JOIN users u ON e.id = u.id",
        ),
        ordered(
            "hand-written limit offset",
            "SELECT id, name FROM events ORDER BY id LIMIT 3 OFFSET 4",
        ),
        // A limit in a table's own key order: past the end, at the end,
        // and of no rows.
        ordered(
            "limit in key order",
            "SELECT id, name FROM users ORDER BY id LIMIT 2 OFFSET 7",
        ),
        ordered(
            "limit in key order",
            "SELECT name, id * 2 FROM events ORDER BY id LIMIT 3 OFFSET 20",
        ),
        ordered(
            "limit in key order",
            "SELECT id FROM events ORDER BY id LIMIT 0",
        ),
        // Membership in a subquery's keys under a limit: the limit's last
        // row beside a key the subquery lacks, an offset running off the
        // end, no member at all, other conjuncts beside it.
        ordered(
            "limited membership",
            "SELECT id, name FROM events WHERE id IN (SELECT id FROM users WHERE id <> 3) \
             ORDER BY id LIMIT 3",
        ),
        ordered(
            "limited membership",
            "SELECT id, name FROM events WHERE id IN (SELECT id FROM users) \
             ORDER BY id LIMIT 3 OFFSET 6",
        ),
        ordered(
            "limited membership",
            "SELECT id FROM events WHERE id IN (SELECT id FROM users WHERE id > 100) \
             ORDER BY id LIMIT 2",
        ),
        ordered(
            "limited membership",
            "SELECT id FROM events WHERE active = 1 AND id IN (SELECT id FROM users) AND id > 2 \
             ORDER BY id LIMIT 2",
        ),
        ordered(
            "limited membership",
            "SELECT id FROM events WHERE id IN (SELECT id FROM users WHERE name > 'user-05') \
             ORDER BY id LIMIT 2 OFFSET 1",
        ),
        // The tested column is not a key: values many rows share, NULL,
        // and values outside the other key's range, which match nothing
        // whatever their bits read as in its type.
        ordered(
            "limited membership",
            "SELECT id, user_id FROM orders WHERE user_id IN (SELECT id FROM users WHERE id >= 2) \
             ORDER BY id LIMIT 4",
        ),
        ordered(
            "limited membership",
            "SELECT id, user_id FROM orders WHERE user_id IN (SELECT id FROM users WHERE id >= 2) \
             ORDER BY id LIMIT 3 OFFSET 2",
        ),
        ordered(
            "limited membership",
            "SELECT id, n FROM bounds WHERE n IN (SELECT id FROM events) ORDER BY id LIMIT 3",
        ),
        ordered(
            "limited membership",
            "SELECT id, u FROM bounds WHERE u IN (SELECT id FROM users) ORDER BY id LIMIT 3",
        ),
        ordered(
            "limited membership",
            "SELECT id, u FROM bounds WHERE u IN (SELECT id FROM bounds) ORDER BY id LIMIT 5",
        ),
        // Every row is returned, so the rows are fixed without an order.
        unordered(
            "limited membership",
            "SELECT id FROM events WHERE id IN (SELECT id FROM users WHERE id >= 7) LIMIT 50",
        ),
        // A row is kept for what the set lacks, which no lookup shows.
        ordered(
            "limited membership",
            "SELECT id FROM events WHERE id NOT IN (SELECT id FROM users WHERE id <> 3) \
             ORDER BY id LIMIT 2",
        ),
        ordered(
            "limited membership",
            "SELECT id FROM bounds WHERE n NOT IN (SELECT id FROM users) ORDER BY id LIMIT 3",
        ),
        // A constant tested for membership: present, absent, outside the
        // column's range on either side, NULL against rows and against
        // none, a decimal, and under NOT.
        ordered(
            "constant membership",
            "SELECT 8 IN (SELECT id FROM users), 9 IN (SELECT id FROM users), \
             3 IN (SELECT id FROM users WHERE name <> 'user-03'), \
             8 NOT IN (SELECT id FROM users), 9 NOT IN (SELECT id FROM users)",
        ),
        ordered(
            "constant membership",
            "SELECT -1 IN (SELECT id FROM events), 18446744073709551615 IN (SELECT id FROM users), \
             18446744073709551615 IN (SELECT u FROM bounds WHERE u IS NOT NULL), \
             -1 NOT IN (SELECT id FROM events)",
        ),
        ordered(
            "constant membership",
            "SELECT NULL IN (SELECT id FROM users), NULL IN (SELECT id FROM users WHERE id > 100), \
             3.0 IN (SELECT id FROM users), '3' IN (SELECT id FROM users), \
             3 IN (SELECT n FROM bounds), 1 IN (SELECT n FROM bounds)",
        ),
        ordered(
            "constant membership",
            "SELECT 2 IN (SELECT DISTINCT id FROM users), 2 IN (SELECT MAX(id) FROM users), \
             2 IN (SELECT u.id FROM users u JOIN orders o ON o.user_id = u.id), \
             2 IN (SELECT id FROM users UNION ALL SELECT id FROM events)",
        ),
        // A row pinned to one key asks about that key.
        ordered(
            "constant membership",
            "SELECT id, id IN (SELECT id FROM users WHERE id <> 5), \
             id NOT IN (SELECT id FROM users) FROM events WHERE id = 5 ORDER BY id",
        ),
        ordered(
            "constant membership",
            "SELECT id, id IN (SELECT id FROM users), id NOT IN (SELECT id FROM users) \
             FROM events WHERE id = 9 ORDER BY id",
        ),
        ordered(
            "constant membership",
            "SELECT id, id IN (SELECT id FROM users) FROM events WHERE id = 3 OR id = 9 ORDER BY id",
        ),
        // A limit through a join read by key: an offset past the matches,
        // the preserved side's unmatched rows, keys many rows share.
        ordered(
            "limit through a key join",
            "SELECT e.id, u.name FROM events e JOIN users u ON e.id = u.id \
             ORDER BY e.id LIMIT 3 OFFSET 6",
        ),
        ordered(
            "limit through a key join",
            "SELECT e.id, u.name FROM events e LEFT JOIN users u ON e.id = u.id \
             ORDER BY e.id LIMIT 4 OFFSET 6",
        ),
        ordered(
            "limit through a key join",
            "SELECT o.id, u.name FROM orders o JOIN users u ON o.user_id = u.id \
             ORDER BY o.id LIMIT 5 OFFSET 2",
        ),
        ordered(
            "limit through a key join",
            "SELECT b.id, e.name FROM bounds b LEFT JOIN events e ON b.n = e.id \
             ORDER BY b.id LIMIT 4 OFFSET 4",
        ),
        ordered(
            "hand-written reversed comparison",
            "SELECT id FROM events WHERE 8 <= id AND 10 > id ORDER BY id",
        ),
        ordered(
            "hand-written between",
            "SELECT id, id NOT BETWEEN 3 AND 7 FROM events \
             WHERE id IN (1, 3, 7, 10) ORDER BY id",
        ),
        ordered(
            "hand-written arithmetic",
            "SELECT -7 DIV 3, -7 % 3, 7 / 2, 7 DIV 2, \
             CAST(18446744073709551615 AS UNSIGNED) DIV 1.0, \
             CAST(18446744073709551615 AS UNSIGNED) DIV 2.5",
        ),
        ordered(
            "hand-written aggregate empty input",
            "SELECT COUNT(*), SUM(score), AVG(score), MIN(note), MAX(note) \
             FROM events WHERE id > 100",
        ),
        ordered(
            "hand-written scalar subquery",
            "SELECT id, (SELECT name FROM users WHERE id = 8) \
             FROM events WHERE id IN (1, 8) ORDER BY id",
        ),
        ordered(
            "hand-written case expression",
            "SELECT id, CASE WHEN note IS NULL THEN 'none' \
             WHEN note = 'alpha' THEN 'a' ELSE 'b' END \
             FROM events WHERE id >= 7 ORDER BY id",
        ),
        ordered(
            "hand-written exact mixed integers",
            "SELECT CAST(9007199254740993 AS UNSIGNED) > \
                    CAST(9007199254740992 AS SIGNED), \
                    CAST(-1 AS SIGNED) < CAST(0 AS UNSIGNED)",
        ),
        ordered(
            "hand-written mixed scalar join",
            "SELECT e.id AS event_id, u.id AS user_id \
             FROM events e INNER JOIN users u \
             ON CAST(e.id AS DOUBLE) = CAST(u.id AS CHAR) \
             ORDER BY event_id, user_id",
        ),
        ordered(
            "hand-written large mixed scalar join",
            "SELECT l.id, r.id FROM \
             (SELECT CAST(9007199254740993 AS UNSIGNED) AS id) l \
             INNER JOIN \
             (SELECT CAST(9007199254740993 AS CHAR) AS id) r \
             ON l.id = r.id",
        ),
        // Window functions (issue #4): rankings, aggregate windows with
        // MySQL default frames, windows nested in expressions, and windows
        // over grouped output — all differentially checked against MySQL.
        ordered(
            "window ranking",
            "SELECT id, ROW_NUMBER() OVER (ORDER BY score DESC) AS rn FROM events ORDER BY id",
        ),
        ordered(
            "window ranking",
            "SELECT id, RANK() OVER (ORDER BY note) AS r, DENSE_RANK() OVER (ORDER BY note) AS d \
             FROM events ORDER BY id",
        ),
        ordered(
            "window ranking",
            "SELECT id, ROW_NUMBER() OVER (PARTITION BY active ORDER BY score DESC) AS rn \
             FROM events ORDER BY id",
        ),
        ordered(
            "window ranking",
            "SELECT id, RANK() OVER (PARTITION BY note ORDER BY id) AS r FROM events ORDER BY id",
        ),
        ordered(
            "window aggregate",
            "SELECT id, SUM(score) OVER (PARTITION BY active) AS t FROM events ORDER BY id",
        ),
        ordered(
            "window aggregate",
            "SELECT id, COUNT(*) OVER (PARTITION BY note) AS n FROM events ORDER BY id",
        ),
        ordered(
            "window aggregate",
            "SELECT id, AVG(score) OVER (PARTITION BY active) AS a FROM events ORDER BY id",
        ),
        ordered(
            "window aggregate",
            "SELECT id, MIN(score) OVER (PARTITION BY note) AS lo, \
             MAX(score) OVER (PARTITION BY note) AS hi FROM events ORDER BY id",
        ),
        ordered(
            "window running frame",
            "SELECT id, SUM(score) OVER (ORDER BY id) AS running FROM events ORDER BY id",
        ),
        ordered(
            "window running frame",
            "SELECT id, SUM(score) OVER (ORDER BY note) AS peers FROM events ORDER BY id",
        ),
        ordered(
            "window running frame",
            "SELECT id, COUNT(*) OVER (PARTITION BY active ORDER BY id) AS c \
             FROM events ORDER BY id",
        ),
        ordered(
            "window nested in expression",
            "SELECT id, ROUND(score * 100 / SUM(score) OVER (PARTITION BY active), 2) AS share \
             FROM events ORDER BY id",
        ),
        ordered(
            "window nested in expression",
            "SELECT id, CASE WHEN ROW_NUMBER() OVER (ORDER BY score DESC) <= 3 \
             THEN 'top' ELSE 'rest' END AS bucket FROM events ORDER BY id",
        ),
        ordered(
            "window nested in expression",
            "SELECT id, score - AVG(score) OVER (PARTITION BY active) AS deviation \
             FROM events ORDER BY id",
        ),
        ordered(
            "window over grouped output",
            "SELECT note, SUM(score) AS total, \
             SUM(SUM(score)) OVER () AS grand, \
             ROW_NUMBER() OVER (ORDER BY SUM(score) DESC, note) AS heaviest \
             FROM events GROUP BY note ORDER BY heaviest",
        ),
        ordered(
            "window over grouped output",
            "SELECT active, COUNT(*) AS n, \
             COUNT(*) * 100 / SUM(COUNT(*)) OVER () AS pct \
             FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "window over grouped output",
            "SELECT note, MAX(score) AS best, \
             RANK() OVER (ORDER BY MAX(score) DESC) AS r \
             FROM events GROUP BY note HAVING COUNT(*) >= 1 ORDER BY r, note",
        ),
        ordered(
            "window in cte",
            "WITH seq AS (\
               SELECT id, active, score, \
               ROW_NUMBER() OVER (PARTITION BY active ORDER BY id) AS pos, \
               MIN(score) OVER (PARTITION BY active) AS floor_score \
             FROM events) \
             SELECT active, COUNT(*) AS n, SUM(CASE WHEN pos > 1 THEN 1 ELSE 0 END) AS repeats, \
             MIN(floor_score) AS lo FROM seq GROUP BY active ORDER BY active",
        ),
        ordered(
            "window in cte",
            "WITH ranked AS (\
               SELECT id, note, score, \
               ROW_NUMBER() OVER (PARTITION BY note ORDER BY score DESC) AS rn, \
               COUNT(*) OVER (PARTITION BY note) AS n \
             FROM events) \
             SELECT id, note, rn, n FROM ranked WHERE rn <= 2 ORDER BY id",
        ),
        ordered(
            "window multiple in one query",
            "SELECT id, \
             ROW_NUMBER() OVER (ORDER BY score) AS by_score, \
             ROW_NUMBER() OVER (ORDER BY id DESC) AS by_id, \
             SUM(score) OVER (PARTITION BY active) AS group_total \
             FROM events ORDER BY id",
        ),
        ordered(
            "decimal division",
            "SELECT id, score / 7, score / 3, id / score FROM events ORDER BY id",
        ),
        ordered(
            "decimal division",
            "SELECT active, SUM(CASE WHEN score > 40 THEN 1 ELSE 0 END) / COUNT(*) \
             FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "decimal division",
            "SELECT id, score * 100 / SUM(score) OVER () FROM events ORDER BY id",
        ),
        ordered(
            "decimal division",
            "SELECT score / 0, 100 / 7, 10 / 4 FROM events WHERE id = 1",
        ),
        ordered(
            "decimal division intermediates",
            "SELECT (14620 / 9432456) / (24250 / 9432456), \
             (1 / 3) * 3, 1 / 3 / 3",
        ),
        ordered(
            "json",
            r#"SELECT JSON_EXTRACT('{"a": {"b": [10, 20]}, "c": "x"}', '$.a.b[1]'), JSON_EXTRACT('{"c": "x"}', '$.c'), JSON_EXTRACT('{"c": "x"}', '$.missing'), JSON_UNQUOTE(JSON_EXTRACT('{"c": "x"}', '$.c'))"#,
        ),
        ordered(
            "json",
            r#"SELECT JSON_EXTRACT('[1, 2, 3]', '$[2]'), JSON_UNQUOTE(JSON_EXTRACT('{"b": "two"}', '$.b')), JSON_EXTRACT('{"a": {"deep key": true}}', '$.a."deep key"')"#,
        ),
        ordered(
            "json",
            "SELECT id, JSON_OBJECT('name', name, 'score', score, 'note', note) \
             FROM events ORDER BY id",
        ),
        ordered(
            "json",
            "SELECT id, JSON_ARRAY(id, name, active, note, score + 5) \
             FROM events ORDER BY id",
        ),
        ordered(
            "json",
            "SELECT JSON_OBJECT('bb', 1, 'a', 2, 'a', 3), JSON_OBJECT(), JSON_ARRAY(), \
             JSON_ARRAY(NULL, 'x')",
        ),
        ordered(
            "json aggregate",
            "SELECT id, JSON_ARRAYAGG(score) FROM events GROUP BY id ORDER BY id",
        ),
        unordered(
            "json aggregate",
            "SELECT active, JSON_ARRAYAGG(note) FROM events GROUP BY active",
        ),
        ordered(
            "json aggregate",
            "SELECT JSON_ARRAYAGG(name) FROM events WHERE id > 100",
        ),
        ordered("json aggregate", "SELECT JSON_ARRAYAGG(note) FROM events"),
        ordered(
            "json",
            r#"SELECT JSON_EXTRACT('{"a": {"b": [10, 20], "c": "x"}}', '$.a'), JSON_EXTRACT('[{"k": 1}, {"k": 2}]', '$[1]')"#,
        ),
        ordered(
            "right join",
            "SELECT u.id, u.name, e.name FROM events e RIGHT JOIN users u ON e.id = u.id \
             ORDER BY u.id",
        ),
        ordered(
            "right join",
            "SELECT e.id, u.name FROM users u RIGHT JOIN events e ON e.id = u.id \
             WHERE u.id IS NULL ORDER BY e.id",
        ),
        ordered(
            "bushy outer join",
            "SELECT e.id, u.name, marker.name FROM events e \
             LEFT JOIN (users u LEFT JOIN \
               (SELECT 1 AS id, 'flag' AS name) marker ON marker.id = u.id) \
             ON u.id = e.id ORDER BY e.id",
        ),
        ordered(
            "join predicate subquery",
            "SELECT e.id, u.name FROM events e LEFT JOIN users u \
             ON u.id = e.id AND EXISTS \
                (SELECT 1 FROM users probe WHERE probe.id > u.id) \
             ORDER BY e.id",
        ),
        // Four tables and the shapes between them. The corpus keyed almost
        // every case to one or two tables, and the one place a third joined
        // in was a single case - which is where a RIGHT JOIN following an
        // inner join, with a subquery in its ON, was found answering too few
        // rows. These pin the join topologies rather than more scalar
        // semantics over the same pair.
        ordered(
            "multi-table join",
            "SELECT o.id, u.name, e.name FROM orders o \
             JOIN users u ON u.id = o.user_id \
             JOIN events e ON e.id = u.id ORDER BY o.id",
        ),
        ordered(
            "multi-table join",
            "SELECT o.id, u.name, e.name, b.id FROM orders o \
             JOIN users u ON u.id = o.user_id \
             JOIN events e ON e.id = u.id \
             JOIN bounds b ON b.id = e.id ORDER BY o.id, b.id",
        ),
        // The shape the RIGHT JOIN defect wore: an inner join first, then a
        // right join whose ON carries a subquery.
        ordered(
            "multi-table join",
            "SELECT o.id, u.name, e.id FROM orders o \
             JOIN users u ON u.id = o.user_id \
             RIGHT JOIN events e ON e.id = u.id AND EXISTS \
                (SELECT 1 FROM users probe WHERE probe.id = e.id) \
             ORDER BY e.id, o.id",
        ),
        ordered(
            "multi-table join",
            "SELECT e.id, u.name, o.total FROM events e \
             LEFT JOIN users u ON u.id = e.id \
             LEFT JOIN orders o ON o.user_id = u.id AND o.total > 50 \
             ORDER BY e.id, o.total",
        ),
        // Bushy: two joined pairs joined to each other, which is a different
        // plan shape from a left-deep chain of the same four tables.
        ordered(
            "multi-table join",
            "SELECT l.id, l.name, r.id FROM \
               (SELECT u.id, u.name FROM users u JOIN events e ON e.id = u.id) l \
             JOIN \
               (SELECT o.user_id AS id, o.total FROM orders o JOIN bounds b ON b.id = o.user_id) r \
             ON r.id = l.id ORDER BY l.id, r.id",
        ),
        ordered(
            "multi-table join",
            "SELECT u.id, COUNT(o.id), MAX(e.score) FROM users u \
             LEFT JOIN orders o ON o.user_id = u.id \
             LEFT JOIN events e ON e.id = u.id \
             GROUP BY u.id ORDER BY u.id",
        ),
        // A chain where the middle table contributes no column, so a planner
        // is free to reorder it and must not drop the rows it filters.
        ordered(
            "multi-table join",
            "SELECT o.id, e.name FROM orders o \
             JOIN users u ON u.id = o.user_id \
             JOIN events e ON e.id = u.id \
             WHERE u.name LIKE 'user-0%' ORDER BY o.id",
        ),
        ordered(
            "multi-table join",
            "SELECT o.id, u.name FROM orders o \
             JOIN users u ON u.id = o.user_id \
             WHERE o.user_id IN (SELECT e.id FROM events e JOIN bounds b ON b.id = e.id) \
             ORDER BY o.id",
        ),
        // Outer join above an inner one, with the outer side's NULLs
        // reaching a predicate that has to treat them as unknown.
        ordered(
            "multi-table join",
            "SELECT e.id, o.id, u.name FROM events e \
             LEFT JOIN (orders o JOIN users u ON u.id = o.user_id) ON o.user_id = e.id \
             WHERE u.name IS NULL OR u.name <> 'user-01' ORDER BY e.id, o.id",
        ),
        unordered(
            "multi-table join",
            "SELECT COUNT(*) FROM orders o \
             JOIN users u ON u.id = o.user_id \
             JOIN events e ON e.id = u.id \
             JOIN bounds b ON b.id = e.id",
        ),
        unordered(
            "set operations",
            "SELECT id FROM events WHERE id <= 6 INTERSECT SELECT id FROM events WHERE id >= 4",
        ),
        unordered(
            "set operations",
            "SELECT id FROM events WHERE id <= 6 EXCEPT SELECT id FROM events WHERE id >= 4",
        ),
        unordered(
            "set operations",
            // The representative spelling of a case-insensitive set member
            // differs between MySQL 8.0 and 8.4 and is undefined in both.
            // Fold the projection so this asserts membership, not scan order.
            "SELECT UPPER(note) FROM events INTERSECT SELECT UPPER(note) FROM events WHERE active = 1",
        ),
        unordered(
            "set operations",
            "SELECT note FROM events EXCEPT SELECT note FROM events WHERE active = 1",
        ),
        unordered(
            "set operations",
            "SELECT active FROM events INTERSECT SELECT active FROM events WHERE id <= 3",
        ),
        unordered(
            "set operations",
            "SELECT active FROM events INTERSECT ALL SELECT active FROM events WHERE id <= 3",
        ),
        unordered(
            "set operations",
            "SELECT active FROM events EXCEPT ALL SELECT active FROM events WHERE id <= 3",
        ),
        unordered(
            "set operations",
            "SELECT id % 3 FROM events INTERSECT ALL SELECT id % 4 FROM events WHERE id <= 8",
        ),
        unordered(
            "set operations",
            "SELECT id % 3 FROM events EXCEPT ALL SELECT id % 4 FROM events WHERE id <= 8",
        ),
        ordered(
            "set operation scoping",
            "SELECT 1 AS n UNION SELECT 1 UNION ALL SELECT 1 ORDER BY n",
        ),
        ordered(
            "set operation scoping",
            "(SELECT 2 AS n ORDER BY n DESC LIMIT 1) \
             UNION ALL SELECT 9 AS n ORDER BY n",
        ),
        ordered(
            "set operation precedence",
            "SELECT 1 AS n EXCEPT SELECT 1 UNION ALL SELECT 2 ORDER BY n",
        ),
        ordered(
            "set operation precedence",
            "SELECT 1 AS n UNION ALL SELECT 2 INTERSECT SELECT 2 ORDER BY n",
        ),
        ordered(
            "set operation scoping",
            "SELECT 1 AS n UNION ALL (SELECT 2 UNION SELECT 2) ORDER BY n",
        ),
        unordered(
            "union mixed numeric",
            "SELECT id FROM events UNION SELECT id FROM users",
        ),
        unordered(
            "union mixed numeric",
            "SELECT score - 100 FROM events UNION ALL SELECT id FROM events WHERE id <= 3",
        ),
        unordered(
            "union mixed numeric",
            "SELECT CAST(score AS DECIMAL(7,2)) FROM events WHERE id <= 5 \
             UNION SELECT score FROM events",
        ),
        unordered(
            "union mixed numeric",
            "SELECT id FROM events INTERSECT SELECT id FROM users",
        ),
        ordered(
            "regexp",
            "SELECT id, name REGEXP '^event-0[1-5]$', name NOT REGEXP '0[89]', \
             note REGEXP 'alpha' FROM events ORDER BY id",
        ),
        ordered(
            "regexp",
            "SELECT id, REGEXP_LIKE(name, 'EVENT'), REGEXP_SUBSTR(name, '[0-9]+'), \
             REGEXP_INSTR(name, '-'), REGEXP_REPLACE(name, '-0', '#') \
             FROM events ORDER BY id",
        ),
        ordered(
            "regexp match type",
            "SELECT REGEXP_LIKE('Abc', 'abc', 'c'), REGEXP_LIKE('Abc', 'abc', 'ci'), \
             REGEXP_LIKE(CONCAT('a', CONVERT(CHAR(10) USING utf8mb4), 'b'), '^b$', 'm'), \
             REGEXP_LIKE(CONCAT('a', CONVERT(CHAR(10) USING utf8mb4), 'b'), 'a.b', 'n')",
        ),
        ordered(
            "json extract multiple paths",
            "SELECT JSON_EXTRACT('{\"a\":1,\"b\":\"x\"}', '$.a', '$.b')",
        ),
        ordered(
            "json typed constructor input",
            "SELECT JSON_OBJECT('json', JSON_EXTRACT('{\"x\":1}', '$'), \
             'text', '{\"x\":1}'), JSON_ARRAY(JSON_EXTRACT('{\"x\":1}', '$'), '{\"x\":1}')",
        ),
        ordered(
            "json typed aggregate input",
            "SELECT id, JSON_ARRAYAGG(JSON_EXTRACT('{\"x\":1}', '$')) \
             FROM events GROUP BY id ORDER BY id",
        ),
        ordered(
            "json null distinction",
            "SELECT JSON_EXTRACT('null', '$'), JSON_EXTRACT(NULL, '$'), \
             JSON_ARRAY(JSON_EXTRACT('null', '$'), NULL)",
        ),
        unordered(
            "union distinct",
            "SELECT note FROM events UNION SELECT note FROM events",
        ),
        unordered(
            "union distinct",
            "SELECT id FROM events WHERE id <= 3 UNION DISTINCT SELECT id FROM events WHERE id <= 5",
        ),
        ordered(
            "union distinct",
            "SELECT name FROM users WHERE id <= 2 \
             UNION ALL SELECT name FROM users WHERE id <= 2 \
             UNION SELECT name FROM users WHERE id = 3 ORDER BY name",
        ),
        ordered(
            "exists subqueries",
            "SELECT e.id, e.name FROM events e \
             WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = e.id) ORDER BY e.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT e.id FROM events e \
             WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = e.id) ORDER BY e.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT e.id, e.score FROM events e \
             WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = e.id) AND e.score > 30 \
             ORDER BY e.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT u.id, u.name FROM users u \
             WHERE EXISTS (SELECT 1 FROM events e WHERE e.id = u.id AND e.active = 1) \
             ORDER BY u.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT u.id FROM users u \
             WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.id = u.id AND e.score >= 50) \
             ORDER BY u.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT u.id, u.name FROM users u \
             WHERE EXISTS (SELECT 1 FROM events e \
             WHERE e.active = 0 AND e.id = u.id AND e.note IS NOT NULL) \
             ORDER BY u.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT e.id FROM events e \
             WHERE EXISTS (SELECT 1 FROM users u WHERE u.name <> 'user-05' AND e.id = u.id) \
             ORDER BY e.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT e.id, e.name FROM events e \
             WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = e.id AND u.id = e.score DIV 10) \
             ORDER BY e.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT e.id FROM events e \
             WHERE NOT EXISTS (SELECT 1 FROM users u \
             WHERE u.id = e.id AND u.id = e.score DIV 10 AND u.name <> 'user-03') \
             ORDER BY e.id",
        ),
        ordered(
            "in subqueries",
            "SELECT u.id, u.name FROM users u \
             WHERE u.id IN (SELECT e.id FROM events e WHERE e.score = u.id * 10) \
             ORDER BY u.id",
        ),
        ordered(
            "in subqueries",
            "SELECT u.id FROM users u \
             WHERE u.id IN (SELECT e.id FROM events e \
             WHERE e.score = u.id * 10 AND e.active = 1) ORDER BY u.id",
        ),
        ordered(
            "in subqueries",
            "SELECT u.id FROM users u \
             WHERE u.id NOT IN (SELECT e.id FROM events e \
             WHERE e.score = u.id * 10 AND e.active = 1) ORDER BY u.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id, (SELECT u.name FROM users u WHERE u.id >= e.id \
             ORDER BY u.id LIMIT 1) FROM events e ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id FROM events e WHERE EXISTS \
             (SELECT 1 FROM users u WHERE u.id > e.id) ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id FROM events e WHERE e.id + 1 IN \
             (SELECT u.id FROM users u WHERE u.id > e.id) ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id, COUNT(*) FROM events e GROUP BY e.id HAVING EXISTS \
             (SELECT 1 FROM users u WHERE u.id > e.id) ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id, (WITH candidates AS (SELECT id, name FROM users) \
             SELECT name FROM candidates WHERE candidates.id >= e.id \
             ORDER BY candidates.id LIMIT 1) FROM events e ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id, (SELECT (SELECT u2.name FROM users u2 \
             WHERE u2.id >= u1.id AND u2.id >= e.id ORDER BY u2.id LIMIT 1) \
             FROM users u1 WHERE u1.id = e.id) FROM events e ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id, (SELECT (SELECT e.name FROM users e WHERE e.id = u.id) \
             FROM users u WHERE u.id = e.id) FROM events e ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id, IF(e.id > 0, 'chosen', \
             (SELECT u.name FROM users u WHERE u.id >= e.id)) \
             FROM events e ORDER BY e.id",
        ),
        ordered(
            "dependent correlated subqueries",
            "SELECT e.id, COALESCE('chosen', \
             (SELECT u.name FROM users u WHERE u.id >= e.id)) \
             FROM events e ORDER BY e.id",
        ),
        ordered(
            "recursive cte",
            "WITH RECURSIVE seq (n) AS (\
             SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 10) \
             SELECT n FROM seq ORDER BY n",
        ),
        unordered(
            "recursive cte",
            "WITH RECURSIVE r (n) AS (\
             SELECT 1 UNION SELECT n * 2 % 7 FROM r) SELECT n FROM r",
        ),
        ordered(
            "recursive cte",
            "WITH RECURSIVE chain (id) AS (\
             SELECT id FROM events WHERE id = 1 \
             UNION ALL SELECT e.id FROM events e JOIN chain c ON e.id = c.id + 1 \
             WHERE e.id <= 5) \
             SELECT c.id, e.name FROM chain c JOIN events e ON e.id = c.id ORDER BY c.id",
        ),
        ordered(
            "recursive cte",
            "WITH RECURSIVE t (n, s) AS (\
             SELECT 1, CAST('x' AS CHAR(20)) \
             UNION ALL SELECT n + 1, CONCAT(s, 'y') FROM t WHERE n < 5) \
             SELECT n, s FROM t ORDER BY n",
        ),
        ordered(
            "decimal round",
            "SELECT ROUND(CAST(322.905 AS DECIMAL(9,3)), 2), \
             ROUND(CAST(-322.905 AS DECIMAL(9,3)), 2), \
             ROUND(CAST(2.5 AS DECIMAL(4,1))), ROUND(CAST(-2.5 AS DECIMAL(4,1)))",
        ),
        ordered(
            "decimal round",
            "SELECT ROUND(CAST(1234.567 AS DECIMAL(10,3)), -2), \
             ROUND(CAST(9.99 AS DECIMAL(4,2)), 1), \
             ROUND(CAST(1.005 AS DECIMAL(6,3)), 2), \
             ROUND(CAST(322.905 AS DECIMAL(9,3)), 5)",
        ),
        unordered(
            "decimal round",
            "SELECT active, ROUND(AVG(score), 2), ROUND(AVG(id) / 7, 2) \
             FROM events GROUP BY active",
        ),
        ordered(
            "decimal round",
            "SELECT CEIL(CAST(2.5 AS DECIMAL(4,1))), CEIL(CAST(-2.5 AS DECIMAL(4,1))), \
             FLOOR(CAST(2.5 AS DECIMAL(4,1))), FLOOR(CAST(-2.5 AS DECIMAL(4,1))), \
             CEIL(CAST(3.0 AS DECIMAL(4,1))), FLOOR(CAST(-3.0 AS DECIMAL(4,1)))",
        ),
        ordered(
            "decimal round",
            "SELECT TRUNCATE(CAST(322.905 AS DECIMAL(9,3)), 2), \
             TRUNCATE(CAST(-322.905 AS DECIMAL(9,3)), 2), \
             TRUNCATE(CAST(1234.567 AS DECIMAL(10,3)), -2), \
             TRUNCATE(CAST(9.99 AS DECIMAL(4,2)), 5), TRUNCATE(CAST(1.005 AS DECIMAL(6,3)), 2)",
        ),
        ordered(
            "div precedence",
            "SELECT id, id DIV 2 + 1, id DIV 3 IS NULL, score DIV 10 AND active \
             FROM events ORDER BY id",
        ),
        ordered(
            "div precedence",
            "SELECT id FROM events WHERE id = score DIV 10 AND active = 1 ORDER BY id",
        ),
        ordered(
            "multi-key join",
            "SELECT e.id, u.name FROM events e \
             JOIN users u ON u.id = e.id AND u.id = e.score DIV 10 ORDER BY e.id",
        ),
        ordered(
            "exists subqueries",
            "SELECT id, name FROM events \
             WHERE EXISTS (SELECT 1 FROM users WHERE users.id > 6) ORDER BY id",
        ),
        ordered(
            "exists subqueries",
            "SELECT id FROM events \
             WHERE NOT EXISTS (SELECT 1 FROM users WHERE users.id > 100) ORDER BY id",
        ),
        ordered(
            "exists subqueries",
            "SELECT EXISTS (SELECT 1 FROM users WHERE name = 'user-03'), \
             EXISTS (SELECT 1 FROM users WHERE name = 'nobody'), \
             NOT EXISTS (SELECT 1 FROM events WHERE score > 90)",
        ),
        ordered(
            "datetime calendar",
            "SELECT QUARTER('2024-05-15'), DAYOFWEEK('2024-05-15'), WEEKDAY('2024-05-15'), \
             DAYOFYEAR('2024-05-15'), WEEK('2024-01-01'), WEEK('2024-01-07'), \
             WEEK('2024-12-31'), WEEKOFYEAR('2024-01-01'), WEEK('2024-06-15', 3)",
        ),
        ordered(
            "datetime week modes",
            "SELECT WEEK('2008-02-20', 0), WEEK('2008-02-20', 1), \
             WEEK('2008-02-20', 2), WEEK('2008-02-20', 3), \
             WEEK('2008-02-20', 4), WEEK('2008-02-20', 5), \
             WEEK('2008-02-20', 6), WEEK('2008-02-20', 7)",
        ),
        ordered(
            "datetime calendar",
            "SELECT YEARWEEK('2024-01-01'), YEARWEEK('2023-01-01'), YEARWEEK('2024-06-15'), \
             LAST_DAY('2024-02-10'), LAST_DAY('2023-02-10'), DAYNAME('2024-05-15'), \
             MONTHNAME('2024-05-15')",
        ),
        ordered(
            "datetime calendar",
            "SELECT TO_DAYS('1970-01-01'), TO_DAYS('2024-05-15'), FROM_DAYS(719528), \
             TIME_TO_SEC('01:01:01'), SEC_TO_TIME(3661), SEC_TO_TIME(0 - 3661), \
             SEC_TO_TIME(9999999)",
        ),
        ordered(
            "datetime calendar",
            "SELECT MAKEDATE(2024, 60), MAKEDATE(2024, 0), MAKEDATE(2023, 365), \
             EXTRACT(QUARTER FROM '2024-05-15'), EXTRACT(WEEK FROM '2024-01-07'), \
             TIMESTAMPADD(DAY, 10, '2024-05-15'), TIMESTAMPADD(HOUR, 0 - 5, '2024-05-15 03:00:00')",
        ),
        ordered(
            "datetime calendar",
            "SELECT STR_TO_DATE('15,5,2024', '%d,%m,%Y'), \
             STR_TO_DATE('2024-05-15 10:20:30', '%Y-%m-%d %H:%i:%s'), \
             STR_TO_DATE('nope', '%Y-%m-%d')",
        ),
        ordered(
            "group concat",
            "SELECT active, GROUP_CONCAT(name ORDER BY id DESC SEPARATOR '|') \
             FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "group concat",
            "SELECT GROUP_CONCAT(DISTINCT note ORDER BY note), \
             GROUP_CONCAT(score ORDER BY score DESC SEPARATOR ';') FROM events",
        ),
        ordered(
            "group concat",
            // MySQL truncates at group_concat_max_len (default 1024 bytes).
            "SELECT active, LENGTH(GROUP_CONCAT(REPEAT(name, 40) ORDER BY id)) \
             FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "numeric scalars",
            "SELECT id, ABS(CAST(id AS SIGNED) - 5), SIGN(CAST(id AS SIGNED) - 5), \
             ABS(0 - score / 7) FROM events ORDER BY id",
        ),
        ordered(
            "numeric scalars",
            "SELECT id, POWER(id, 2), ROUND(SQRT(score), 6), ROUND(EXP(id / 100), 6) \
             FROM events ORDER BY id",
        ),
        ordered(
            "numeric scalars",
            "SELECT ROUND(LN(score), 6), ROUND(LOG(2, score), 6), ROUND(LOG2(score), 6), \
             ROUND(LOG10(score), 6), LN(0), SQRT(0 - 1), LOG(1, 5) FROM events WHERE id = 4",
        ),
        ordered(
            "numeric scalars",
            "SELECT id, TRUNCATE(score / 7, 2), MOD(score, 7), score % 7, MOD(score, 0) \
             FROM events ORDER BY id",
        ),
        ordered(
            "numeric scalars",
            "SELECT id, GREATEST(id, score, 25), LEAST(id, score, 25), \
             GREATEST(score / 7, id), LEAST(name, note), GREATEST('10', '9') \
             FROM events ORDER BY id",
        ),
        ordered(
            "numeric scalars",
            "SELECT id, IFNULL(note, 'none'), IFNULL(NULL, id) FROM events ORDER BY id",
        ),
        ordered(
            "string scalars",
            "SELECT id, CONCAT_WS('-', name, note, NULL), CONCAT_WS(NULL, name, note) \
             FROM events ORDER BY id",
        ),
        ordered(
            "string scalars",
            "SELECT id, REVERSE(name), REPEAT(note, 2), SPACE(3), LPAD(id, 6, '0'), \
             RPAD(name, 12, '.') FROM events ORDER BY id",
        ),
        ordered(
            "string scalars",
            "SELECT id, INSTR(name, 'event'), INSTR(name, 'zzz'), FIND_IN_SET('b', 'a,b,c'), \
             FIND_IN_SET('d', 'a,b,c'), FIND_IN_SET(note, 'Alpha,beta') \
             FROM events ORDER BY id",
        ),
        ordered(
            "string scalars",
            "SELECT id, ASCII(name), ORD(name), HEX(name), HEX(id), UNHEX('414243'), \
             UNHEX('zz') FROM events WHERE id <= 3 ORDER BY id",
        ),
        ordered(
            "string scalars",
            "SELECT id, ELT(2, 'a', 'b', 'c'), ELT(9, 'a'), FIELD('b', 'a', 'b'), \
             FIELD('z', 'a', 'b'), FORMAT(1234567.8915, 2), FORMAT(score * 1000.4, 0) \
             FROM events ORDER BY id",
        ),
        ordered(
            "string scalars",
            "SELECT id, TO_BASE64(name), FROM_BASE64(TO_BASE64(name)), FROM_BASE64('!!') \
             FROM events ORDER BY id",
        ),
        ordered(
            "decimal arithmetic",
            "SELECT CAST(12.50 AS DECIMAL(10, 2)) + 1, \
             CAST(12.50 AS DECIMAL(10, 2)) - CAST(0.75 AS DECIMAL(10, 2)), \
             CAST(1.25 AS DECIMAL(10, 2)) * 3, \
             CAST(1.25 AS DECIMAL(10, 2)) * CAST(0.5 AS DECIMAL(10, 1)), \
             CAST(99999999.99 AS DECIMAL(10, 2)) + CAST(0.01 AS DECIMAL(10, 2))",
        ),
        ordered(
            "decimal arithmetic",
            "SELECT CAST(12.567 AS DECIMAL(10, 2)), CAST(12.565 AS DECIMAL(10, 2)), \
             CAST(0 - 12.565 AS DECIMAL(10, 2)), CAST(score AS DECIMAL(10, 3)), \
             CAST('88.4499' AS DECIMAL(6, 2)) FROM events WHERE id = 1",
        ),
        ordered(
            "decimal exact comparison",
            "SELECT CAST('9007199254740993' AS DECIMAL(16,0)) > \
             CAST('9007199254740992' AS DECIMAL(16,0)), \
             CAST('1.00' AS DECIMAL(3,2)) = CAST('1.0' AS DECIMAL(2,1)), \
             CAST('9007199254740993' AS DECIMAL(16,0)) > 9007199254740992",
        ),
        ordered(
            "decimal exact set and modulo",
            "SELECT CAST('9007199254740993' AS DECIMAL(16,0)) \
                 IN (9007199254740992), \
             CAST('9007199254740993' AS DECIMAL(16,0)) % 2, \
             CAST('12.50' AS DECIMAL(4,2)) % CAST('0.70' AS DECIMAL(3,2)), \
             CAST('12.50' AS DECIMAL(4,2)) % 0",
        ),
        ordered(
            "decimal ordering",
            // Lexical text ordering would put 8.5714 above 14.2857.
            "SELECT id, score / 7 AS share FROM events ORDER BY share DESC, id",
        ),
        ordered(
            "decimal ordering",
            "SELECT name, SUM(score) AS total, \
             ROW_NUMBER() OVER (ORDER BY SUM(score) / 7 DESC) AS heaviest \
             FROM events GROUP BY name ORDER BY name",
        ),
        ordered(
            "decimal average",
            "SELECT AVG(score), AVG(id), AVG(active) FROM events",
        ),
        ordered(
            "decimal average",
            "SELECT active, AVG(score), COUNT(*) FROM events \
             GROUP BY active ORDER BY active",
        ),
        ordered(
            "decimal mixed precision boundaries",
            "SELECT CAST('999.99' AS DECIMAL(5,2)) + CAST('0.01' AS DECIMAL(3,2)), \
             CAST('-5.50' AS DECIMAL(3,2)) + CAST('2.125' AS DECIMAL(4,3)), \
             CAST('-12.34' AS DECIMAL(4,2)) * CAST('1.50' AS DECIMAL(3,2)), \
             CAST('12.34' AS DECIMAL(5,2)) / CAST('1.234' AS DECIMAL(4,3))",
        ),
        ordered(
            "decimal exact grouping distinct and extremes",
            "SELECT CAST(active AS DECIMAL(20,0)) + \
                    CAST('9007199254740992' AS DECIMAL(20,0)) AS amount, \
                    COUNT(*), MIN(CAST(id AS DECIMAL(20,0)) + \
                    CAST('9007199254740992' AS DECIMAL(20,0))), \
                    MAX(CAST(id AS DECIMAL(20,0)) + \
                    CAST('9007199254740992' AS DECIMAL(20,0))) \
             FROM events GROUP BY amount ORDER BY amount",
        ),
        ordered(
            "decimal exact distinct ordering",
            "SELECT DISTINCT CAST(active AS DECIMAL(20,0)) + \
                    CAST('9007199254740992' AS DECIMAL(20,0)) AS amount \
             FROM events ORDER BY amount",
        ),
        ordered(
            "decimal mixed comparison and join keys",
            "SELECT e.id, u.id, \
                    CAST('9007199254740993' AS DECIMAL(16,0)) = \
                        CAST('9007199254740993' AS CHAR), \
                    CAST('9007199254740993' AS DECIMAL(16,0)) = 9007199254740992e0 \
             FROM events e JOIN users u ON \
                  CAST(e.id AS DECIMAL(20,0)) + \
                      CAST('9007199254740992' AS DECIMAL(20,0)) = \
                  CAST(u.id AS DECIMAL(21,1)) + \
                      CAST('9007199254740992.0' AS DECIMAL(21,1)) \
             ORDER BY e.id",
        ),
        ordered(
            "datetime helpers",
            "SELECT TIMESTAMPDIFF(SECOND, '2024-01-01 00:00:00', '2024-01-01 00:05:30'), \
             TIMESTAMPDIFF(MINUTE, '2024-01-01 00:00:00', '2024-01-02 03:04:00'), \
             TIMESTAMPDIFF(HOUR, '2024-01-02 03:00:00', '2024-01-01 00:00:00'), \
             TIMESTAMPDIFF(DAY, '2024-01-01 12:00:00', '2024-03-01 11:59:59')",
        ),
        ordered(
            "datetime helpers",
            "SELECT TIMESTAMPDIFF(MONTH, '2020-01-31', '2020-02-29'), \
             TIMESTAMPDIFF(MONTH, '2020-01-31', '2020-03-01'), \
             TIMESTAMPDIFF(MONTH, '2020-03-01', '2020-01-31'), \
             TIMESTAMPDIFF(YEAR, '2020-02-29', '2024-02-28'), \
             TIMESTAMPDIFF(YEAR, '2020-02-29', '2024-02-29')",
        ),
        ordered(
            "datetime helpers",
            "SELECT CEIL(7 / 2), FLOOR(7 / 2), CEIL(-7 / 2), FLOOR(-7 / 2), \
             CEIL(10 * 0.95), CEIL(4 / 2)",
        ),
        ordered(
            "datetime helpers",
            "SELECT '2024-01-31' + INTERVAL 1 DAY, '2024-01-31' + INTERVAL 1 MONTH, \
             '2024-03-31' - INTERVAL 1 MONTH, '2024-02-29' + INTERVAL 1 YEAR, \
             '2024-01-01 23:30:00' + INTERVAL 45 MINUTE",
        ),
        ordered(
            "datetime helpers",
            "SELECT id, CEIL(score / 3) AS c, FLOOR(score / 3) AS f FROM events ORDER BY id",
        ),
        // Functions that are another expression under a second name.
        ordered(
            "string function spellings",
            "SELECT id, CONCAT('[', LTRIM(tag), ']'), CONCAT('[', RTRIM(tag), ']'), \
             CONCAT('[', LTRIM(RTRIM(label)), ']') FROM events ORDER BY id",
        ),
        ordered(
            "string function spellings",
            "SELECT LTRIM(NULL), LTRIM(5), RTRIM(12.50), HEX(LTRIM(x'202041')), \
             CONCAT('[', LTRIM('\\t x'), ']'), CONCAT('[', RTRIM('x \\n'), ']'), \
             CONCAT('[', LTRIM('  a  '), ']'), CONCAT('[', RTRIM('  a  '), ']')",
        ),
        ordered(
            "string function spellings",
            "SELECT id, MID(name, 3, 4), MID(name, 7), MID(label, -2, 1), \
             POSITION('e' IN note), POSITION(tag IN CONCAT('a red blue', tag)) \
             FROM events ORDER BY id",
        ),
        ordered(
            "string function spellings",
            "SELECT id, BIT_LENGTH(label), OCTET_LENGTH(label), BIT_LENGTH(note), \
             OCTET_LENGTH(score), ISNULL(note), 1 + ISNULL(note) FROM events ORDER BY id",
        ),
        ordered(
            "string function spellings",
            "SELECT POSITION('B' IN 'abc'), POSITION(NULL IN 'a'), POSITION('' IN 'abc'), \
             POSITION(2 IN 123), ISNULL(NULL), ISNULL(0), ISNULL(1 / 0), BIT_LENGTH(NULL), \
             BIT_LENGTH(12), MID('abcdef', -3, 2), MID('abc', 0)",
        ),
        ordered(
            "string function spellings",
            "SELECT id, STRCMP(note, 'alpha'), STRCMP(tag, 'red'), STRCMP(label, 'strasse'), \
             STRCMP(score, 50), STRCMP(id, '3'), STRCMP(active, 1) FROM events ORDER BY id",
        ),
        ordered(
            "string function spellings",
            "SELECT STRCMP('a', 'A'), STRCMP('a' COLLATE utf8mb4_bin, 'A'), STRCMP('abc', 'abd'), \
             STRCMP(NULL, 'a'), STRCMP(9, 10), STRCMP(1.50, '1.5'), STRCMP(1e0, 1), \
             STRCMP('a', 'a '), STRCMP('a ', 'a')",
        ),
        ordered(
            "string function spellings",
            "SELECT o.id, STRCMP(o.total, 50), STRCMP(o.total, '12.35'), STRCMP(o.status, 'pending') \
             FROM orders o ORDER BY o.id",
        ),
        ordered(
            "string function spellings",
            "SELECT u.id, STRCMP(MAX(o.status), 'shipped'), ISNULL(MAX(o.total)), \
             BIT_LENGTH(MIN(u.name)) FROM users u LEFT JOIN orders o ON o.user_id = u.id \
             GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "string function spellings",
            "SELECT id FROM events WHERE LTRIM(RTRIM(tag)) = 'red' OR STRCMP(note, 'beta') = 0 \
             ORDER BY STRCMP(label, 'b') DESC, id",
        ),
        unordered(
            "string function spellings",
            "SELECT RTRIM(tag) AS t, COUNT(*) FROM events GROUP BY RTRIM(tag)",
        ),
        // Modifiers that ask for a priority, a join order or a result copy.
        ordered(
            "advisory select modifiers",
            "SELECT STRAIGHT_JOIN u.id, COUNT(o.id) FROM users u LEFT JOIN orders o \
             ON o.user_id = u.id GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "advisory select modifiers",
            "SELECT HIGH_PRIORITY SQL_BUFFER_RESULT id, name FROM users WHERE id < 4 ORDER BY id",
        ),
        // An amount of a whole-number unit rounds: a decimal half away from
        // zero, a float half to even, and text stops at its integer.
        ordered(
            "fractional interval amounts",
            "SELECT '2024-01-01' + INTERVAL 1.5 DAY, '2024-01-01' + INTERVAL '1.5' DAY, \
             '2024-01-01' + INTERVAL 2.5 DAY, '2024-01-01' + INTERVAL -1.5 DAY, \
             '2024-01-01' + INTERVAL 1.5 YEAR, '2024-01-01' + INTERVAL 1.5 MONTH, \
             '2024-01-01' + INTERVAL 1.4 QUARTER, '2024-01-01' + INTERVAL 1.5 WEEK, \
             '2024-01-01' + INTERVAL 1.5 HOUR, '2024-01-01' + INTERVAL 0.5 MINUTE, \
             '2024-01-01' - INTERVAL 0.5 DAY, '2024-01-01' + INTERVAL 0.4 DAY, \
             '2024-01-01' + INTERVAL 2.5e0 DAY, '2024-01-01' + INTERVAL -0.5e0 DAY",
        ),
        ordered(
            "fractional interval amounts",
            "SELECT id, day + INTERVAL frac DAY, day + INTERVAL approx DAY, \
             dt3 - INTERVAL frac HOUR, day + INTERVAL approx MONTH, \
             TIMESTAMPADD(WEEK, approx, day), TIMESTAMPADD(MINUTE, frac, dt0), \
             ADDDATE(day, frac), SUBDATE(day, approx), dt3 + INTERVAL frac SECOND \
             FROM bounds WHERE id BETWEEN 2 AND 5 ORDER BY id",
        ),
        ordered(
            "fractional interval amounts",
            "SELECT o.id, DATE_ADD(o.placed_at, INTERVAL o.total / 7 DAY), \
             o.placed_at - INTERVAL o.total MINUTE FROM orders o WHERE o.id <> 4 ORDER BY o.id",
        ),
        ordered(
            "microsecond intervals",
            "SELECT '2024-01-01 00:00:00' + INTERVAL 1.5 MICROSECOND, \
             '2024-01-01 00:00:00' + INTERVAL '1.5' MICROSECOND, \
             '2024-01-01' + INTERVAL 2.5 MICROSECOND, '2024-01-01' + INTERVAL -3 MICROSECOND, \
             '2024-01-01' + INTERVAL NULL MICROSECOND, '2024-01-01' + INTERVAL 'abc' MICROSECOND, \
             '2024-01-01' + INTERVAL 86400000000 MICROSECOND, '2024-01-01' + INTERVAL 1e3 MICROSECOND",
        ),
        ordered(
            "microsecond intervals",
            "SELECT '2024-01-01 00:00:00.5' + INTERVAL 500000 MICROSECOND, \
             TIME '10:00:00' + INTERVAL 1 MICROSECOND, DATE '2024-01-01' - INTERVAL 1 MICROSECOND, \
             INTERVAL 9 MICROSECOND + '2024-01-01', \
             '2024-01-01' + INTERVAL MICROSECOND('00:00:00.000123') MICROSECOND, \
             '9999-12-31 23:59:59.999999' + INTERVAL 1 MICROSECOND, \
             '2024-01-01' + INTERVAL 0 MICROSECOND, DATE '2024-01-01' + INTERVAL 0 MICROSECOND",
        ),
        ordered(
            "microsecond intervals",
            "SELECT id, day + INTERVAL 5 MICROSECOND, DATE_ADD(dt3, INTERVAL 1500 MICROSECOND), \
             DATE_SUB(dt6, INTERVAL 1 MICROSECOND), dt0 - INTERVAL n MICROSECOND, \
             dt3 + INTERVAL frac MICROSECOND, dt3 + INTERVAL approx MICROSECOND, \
             dt3 + INTERVAL txt MICROSECOND, ADDDATE(dt0, INTERVAL 3 MICROSECOND), \
             SUBDATE(day, INTERVAL 3 MICROSECOND) FROM bounds WHERE id BETWEEN 3 AND 5 OR id = 8 \
             ORDER BY id",
        ),
        ordered(
            "microsecond intervals",
            "SELECT id, clock + INTERVAL 250 MICROSECOND, TIMESTAMPADD(MICROSECOND, 7, dt3), \
             TIMESTAMPADD(MICROSECOND, id, day), TIMESTAMPADD(MICROSECOND, -1, stamp) \
             FROM bounds WHERE id BETWEEN 2 AND 6 ORDER BY id",
        ),
        ordered(
            "microsecond intervals",
            "SELECT o.id FROM orders o WHERE o.placed_at + INTERVAL o.id MICROSECOND \
             > '2025-01-01 00:00:00.000007' ORDER BY o.id",
        ),
        ordered(
            "window distribution and nth value",
            "SELECT id, CUME_DIST() OVER (ORDER BY score), PERCENT_RANK() OVER (ORDER BY score), \
             CUME_DIST() OVER (PARTITION BY active ORDER BY note), \
             PERCENT_RANK() OVER (PARTITION BY active ORDER BY note DESC), \
             CUME_DIST() OVER (), PERCENT_RANK() OVER () FROM events ORDER BY id",
        ),
        ordered(
            "window distribution and nth value",
            "SELECT o.id, CUME_DIST() OVER w, PERCENT_RANK() OVER w, \
             ROUND(100 * PERCENT_RANK() OVER (ORDER BY o.total), 1), \
             PERCENT_RANK() OVER (PARTITION BY o.id ORDER BY o.total) \
             FROM orders o WINDOW w AS (PARTITION BY o.user_id ORDER BY o.total) ORDER BY o.id",
        ),
        ordered(
            "window distribution and nth value",
            "SELECT status, SUM(total), CUME_DIST() OVER (ORDER BY SUM(total)), \
             PERCENT_RANK() OVER (ORDER BY SUM(total)), \
             NTH_VALUE(status, 2) OVER (ORDER BY SUM(total), status) \
             FROM orders GROUP BY status ORDER BY status",
        ),
        ordered(
            "window distribution and nth value",
            "SELECT * FROM (SELECT id, CUME_DIST() OVER (ORDER BY note) AS cd, \
             PERCENT_RANK() OVER (ORDER BY note) AS pr FROM events) t WHERE cd > 0.5 ORDER BY id",
        ),
        ordered(
            "window distribution and nth value",
            "SELECT id, NTH_VALUE(score, 2) OVER (ORDER BY id), NTH_VALUE(name, 3) OVER (ORDER BY id), \
             NTH_VALUE(score, 99) OVER (), \
             NTH_VALUE(id, 2) OVER (PARTITION BY active ORDER BY note, id), \
             NTH_VALUE(id, 4) OVER (ORDER BY note, id), \
             NTH_VALUE(note, 4) OVER (PARTITION BY active ORDER BY id DESC), \
             NTH_VALUE(id, 1) OVER (ORDER BY id DESC) FROM events ORDER BY id",
        ),
        ordered(
            "window distribution and nth value",
            "SELECT id, NTH_VALUE(id, 2) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING), \
             NTH_VALUE(id, 3) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING), \
             NTH_VALUE(id, 2) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING), \
             NTH_VALUE(id, 3) OVER (ORDER BY score RANGE BETWEEN 20 PRECEDING AND CURRENT ROW), \
             NTH_VALUE(id, 2) OVER (ORDER BY id ROWS BETWEEN 3 FOLLOWING AND 5 FOLLOWING) \
             FROM events ORDER BY id",
        ),
        // A frame written on a ranking or offset function is accepted and
        // not used.
        ordered(
            "window distribution and nth value",
            "SELECT id, RANK() OVER (ORDER BY note ROWS BETWEEN 1 PRECEDING AND CURRENT ROW), \
             ROW_NUMBER() OVER (ORDER BY id ROWS UNBOUNDED PRECEDING), \
             DENSE_RANK() OVER (ORDER BY note RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW), \
             NTILE(3) OVER (ORDER BY id ROWS UNBOUNDED PRECEDING), \
             LAG(id) OVER (ORDER BY id ROWS 1 PRECEDING), \
             LEAD(id) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING), \
             CUME_DIST() OVER (ORDER BY note ROWS 1 PRECEDING), \
             PERCENT_RANK() OVER (ORDER BY note ROWS 1 PRECEDING) FROM events ORDER BY id",
        ),
        // Each window key compares under its own collation - the column's
        // or a written COLLATE - whatever else the statement reads: a
        // trailing space is a peer under a PAD SPACE collation, and case
        // separates rows under utf8mb4_bin.
        ordered(
            "window key collations",
            "SELECT id, RANK() OVER (ORDER BY tag), DENSE_RANK() OVER (ORDER BY tag DESC), \
             COUNT(*) OVER (ORDER BY tag), COUNT(*) OVER (PARTITION BY tag), \
             CUME_DIST() OVER (ORDER BY tag) FROM events ORDER BY id",
        ),
        ordered(
            "window key collations",
            "SELECT id, note, RANK() OVER (ORDER BY tag), COUNT(*) OVER (PARTITION BY tag), \
             COUNT(*) OVER (PARTITION BY tag, note), MIN(note) OVER (PARTITION BY tag), \
             SUM(id) OVER (ORDER BY tag RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) \
             FROM events ORDER BY id",
        ),
        ordered(
            "window key collations",
            "SELECT id, RANK() OVER (ORDER BY note COLLATE utf8mb4_bin), RANK() OVER (ORDER BY note), \
             RANK() OVER (ORDER BY tag COLLATE utf8mb4_bin), \
             COUNT(*) OVER (PARTITION BY note COLLATE utf8mb4_bin), \
             COUNT(*) OVER (PARTITION BY note), \
             ROW_NUMBER() OVER (PARTITION BY tag ORDER BY note COLLATE utf8mb4_bin, id), \
             SUM(id) OVER (PARTITION BY note COLLATE utf8mb4_bin ORDER BY tag, id) \
             FROM events ORDER BY id",
        ),
        ordered(
            "window key collations",
            "SELECT id, RANK() OVER (ORDER BY label), COUNT(*) OVER (PARTITION BY label), \
             DENSE_RANK() OVER (ORDER BY CONCAT(tag, 'x')), RANK() OVER (ORDER BY UPPER(tag)), \
             COUNT(*) OVER (PARTITION BY CONCAT(tag, '')), \
             LAG(id) OVER (PARTITION BY tag ORDER BY id), \
             FIRST_VALUE(id) OVER (PARTITION BY tag ORDER BY note, id) FROM events ORDER BY id",
        ),
        ordered(
            "window key collations",
            "SELECT e.id, COUNT(*) OVER (PARTITION BY e.tag), \
             RANK() OVER (ORDER BY e.tag, u.name COLLATE utf8mb4_bin) \
             FROM events e JOIN users u ON u.id = e.id ORDER BY e.id",
        ),
        // DISTINCT sums key decimals by their units, a concatenation holds
        // each row once, TIME parts read packed units, several JSON readers
        // share one parse, and a window orders text by its weights.
        ordered(
            "distinct totals and concatenations",
            "SELECT id > 4 AS k, SUM(DISTINCT frac), AVG(DISTINCT frac), COUNT(DISTINCT frac), \
             SUM(DISTINCT whole), SUM(DISTINCT n) FROM bounds GROUP BY id > 4 ORDER BY k",
        ),
        ordered(
            "distinct totals and concatenations",
            "SELECT user_id, SUM(DISTINCT total), COUNT(DISTINCT total), AVG(DISTINCT total), \
             GROUP_CONCAT(DISTINCT total ORDER BY total DESC SEPARATOR ';'), \
             GROUP_CONCAT(status ORDER BY id) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "distinct totals and concatenations",
            "SELECT active, GROUP_CONCAT(DISTINCT LOWER(tag) ORDER BY LOWER(tag)), \
             GROUP_CONCAT(score ORDER BY score DESC, id SEPARATOR ''), \
             GROUP_CONCAT(note ORDER BY id), GROUP_CONCAT(DISTINCT score ORDER BY score) \
             FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "distinct totals and concatenations",
            "SELECT SUM(DISTINCT total), AVG(DISTINCT total), GROUP_CONCAT(total), \
             GROUP_CONCAT(DISTINCT total ORDER BY total), COUNT(DISTINCT total) \
             FROM orders WHERE id > 1000000",
        ),
        ordered(
            "time parts and second counts",
            "SELECT id, HOUR(clock), MINUTE(clock), SECOND(clock), TIME_TO_SEC(clock), \
             MICROSECOND(clock) FROM bounds ORDER BY id",
        ),
        ordered(
            "time parts and second counts",
            "SELECT SUM(TIME_TO_SEC(clock)), SUM(HOUR(clock)), MAX(MINUTE(clock)), \
             MIN(SECOND(clock)), COUNT(TIME_TO_SEC(clock)) FROM bounds",
        ),
        ordered(
            "json readers of one document",
            "SELECT id, JSON_EXTRACT(meta, '$.a'), JSON_LENGTH(meta), JSON_TYPE(meta), \
             JSON_KEYS(meta), JSON_DEPTH(meta), JSON_EXTRACT(meta, '$.*') \
             FROM orders ORDER BY id",
        ),
        ordered(
            "json readers of one document",
            "SELECT id, JSON_VALID(note), JSON_VALID(name), \
             JSON_EXTRACT(IF(JSON_VALID(note), note, '{\"k\": [1, 2]}'), '$.k'), \
             JSON_LENGTH(IF(JSON_VALID(note), note, '{\"k\": [1, 2]}')) \
             FROM events ORDER BY id",
        ),
        ordered(
            "window key collations",
            "SELECT id, ROW_NUMBER() OVER (PARTITION BY tag ORDER BY label, id), \
             DENSE_RANK() OVER (ORDER BY tag), RANK() OVER (ORDER BY label DESC), \
             COUNT(*) OVER (PARTITION BY label ORDER BY tag) FROM events ORDER BY id",
        ),
        // SUM and AVG read a temporal value as its number and a JSON
        // value as the float its scalar converts to.
        ordered(
            "sum and average of temporal and json values",
            "SELECT SUM(clock), AVG(clock), SUM(day), AVG(day), SUM(dt0), AVG(dt0), SUM(dt3), \
             AVG(dt3), SUM(dt6), AVG(stamp), SUM(DISTINCT day), COUNT(clock) FROM bounds",
        ),
        ordered(
            "sum and average of temporal and json values",
            "SELECT id > 4 AS k, SUM(clock), AVG(clock), SUM(dt3), AVG(day) FROM bounds \
             GROUP BY id > 4 ORDER BY k",
        ),
        ordered(
            "sum and average of temporal and json values",
            "SELECT id, SUM(clock) OVER (ORDER BY id), AVG(day) OVER (), \
             SUM(dt3) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) \
             FROM bounds ORDER BY id",
        ),
        ordered(
            "sum and average of temporal and json values",
            "SELECT status, SUM(placed_at), AVG(placed_at), SUM(TIME(placed_at)), \
             AVG(DATE(placed_at)), SUM(TIMEDIFF(placed_at, '2024-01-01 00:00:00')) \
             FROM orders GROUP BY status ORDER BY status",
        ),
        ordered(
            "sum and average of temporal and json values",
            "SELECT SUM(CAST('10:11:12.345' AS TIME(3))), AVG(CAST('10:11:12.345' AS TIME(3))), \
             SUM(TIME '00:00:01'), AVG(DATE '2024-01-15'), SUM(TIMESTAMP '2024-01-15 10:00:00.5')",
        ),
        ordered(
            "sum and average of temporal and json values",
            "SELECT SUM(meta->'$.score'), AVG(meta->'$.score'), SUM(meta->'$.tags'), SUM(meta), \
             AVG(meta->'$.items[0]'), SUM(DISTINCT meta->'$.items[1]'), SUM(meta->'$.tags[0]'), \
             COUNT(meta->'$.score') FROM orders",
        ),
        ordered(
            "sum and average of temporal and json values",
            "SELECT user_id, SUM(meta->'$.score'), AVG(meta->'$.items[0]'), \
             SUM(SUM(JSON_EXTRACT(meta, '$.score'))) OVER (ORDER BY user_id) FROM orders \
             GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "sum and average of temporal and json values",
            "SELECT CAST(CAST('true' AS JSON) AS DOUBLE), CAST(CAST('false' AS JSON) AS SIGNED), \
             CAST(CAST('null' AS JSON) AS DOUBLE), CAST(CAST('\\\"1e2x\\\"' AS JSON) AS DOUBLE), \
             CAST(CAST('\\\"12\\\"' AS JSON) AS SIGNED), CAST(CAST('\\\" 7.5\\\"' AS JSON) AS DECIMAL(10,2)), \
             CAST(CAST('-0.5' AS JSON) AS DOUBLE), CAST(CAST('[5]' AS JSON) AS DOUBLE), \
             CAST(JSON_OBJECT('a', 1) AS DOUBLE)",
        ),
        // DISTINCT applies to the rows the windows were computed over.
        ordered(
            "distinct over window results",
            "SELECT DISTINCT status, COUNT(*) OVER (PARTITION BY status), \
             SUM(total) OVER (PARTITION BY status) FROM orders ORDER BY status",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT active, ROW_NUMBER() OVER (ORDER BY active, id) FROM events ORDER BY 1, 2",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT RANK() OVER (ORDER BY note) FROM events ORDER BY 1",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT user_id, AVG(total) OVER (PARTITION BY user_id) AS a, \
             FIRST_VALUE(id) OVER (PARTITION BY user_id ORDER BY id) FROM orders \
             ORDER BY a DESC, user_id LIMIT 3 OFFSET 1",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT user_id % 2, SUM(SUM(total)) OVER (PARTITION BY user_id % 2) \
             FROM orders GROUP BY user_id ORDER BY 1",
        ),
        ordered(
            "distinct over window results",
            "SELECT COUNT(*) FROM (SELECT DISTINCT note, COUNT(*) OVER (PARTITION BY note) \
             FROM events) t",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT u.name, COUNT(o.id) OVER (PARTITION BY u.id) FROM users u \
             LEFT JOIN orders o ON o.user_id = u.id ORDER BY 1",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT total FROM orders WHERE total IN (SELECT DISTINCT MAX(total) \
             OVER (PARTITION BY status) FROM orders) ORDER BY total",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT user_id, SUM(total) OVER (PARTITION BY user_id) FROM orders \
             UNION SELECT 0, 0 ORDER BY 1",
        ),
        ordered(
            "distinct over window results",
            "SELECT DISTINCT UPPER(note), LAG(note) OVER (ORDER BY id) FROM events ORDER BY 1, 2",
        ),
        ordered(
            "uuid functions",
            "SELECT IS_UUID('6ccd780c-baba-1026-9564-5b8c656024db'), \
             IS_UUID('6CCD780CBABA102695645B8C656024DB'), \
             IS_UUID('{6ccd780c-baba-1026-9564-5b8c656024db}'), \
             IS_UUID('6ccd780c-baba-1026-9564-5b8c6560'), \
             IS_UUID(' 6ccd780c-baba-1026-9564-5b8c656024db'), IS_UUID(NULL), IS_UUID(''), \
             IS_UUID('6ccd780cbaba-1026-9564-5b8c656024db-'), \
             IS_UUID('{6ccd780cbaba102695645b8c656024db}'), \
             IS_UUID('6ccd780c-baba-1026-9564-5b8c656024dg'), IS_UUID(12), \
             IS_UUID('6ccd780c-baba-1026-95645b8c656024db0')",
        ),
        ordered(
            "uuid functions",
            "SELECT HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db')), \
             HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 1)), \
             HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 0)), \
             HEX(UUID_TO_BIN('{6CCD780C-BABA-1026-9564-5B8C656024DB}', TRUE)), \
             HEX(UUID_TO_BIN('6ccd780cbaba102695645b8c656024db')), UUID_TO_BIN(NULL), \
             HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 2)), \
             HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', NULL)), \
             HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', '1')), \
             HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 0.4))",
        ),
        ordered(
            "uuid functions",
            "SELECT BIN_TO_UUID(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db')), \
             BIN_TO_UUID(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 1), 1), \
             BIN_TO_UUID(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 1)), \
             BIN_TO_UUID(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db'), 1), \
             BIN_TO_UUID(x'6CCD780CBABA102695645B8C656024DB'), BIN_TO_UUID(NULL), \
             BIN_TO_UUID('0123456789abcdef'), \
             BIN_TO_UUID(x'6CCD780CBABA102695645B8C656024DB', NULL)",
        ),
        ordered(
            "uuid functions",
            "SELECT id, IS_UUID(name), IS_UUID(CONCAT('6ccd780c-baba-1026-9564-5b8c656024d', id)), \
             BIN_TO_UUID(UUID_TO_BIN(CONCAT('6ccd780c-baba-1026-9564-5b8c656024d', id), id % 2), \
             id % 2), HEX(UUID_TO_BIN(CONCAT('0000000', id, '-0000-0000-0000-000000000000'), 1)) \
             FROM events WHERE id < 10 ORDER BY id",
        ),
        ordered(
            "uuid functions",
            "SELECT id FROM events WHERE id < 10 \
             AND UUID_TO_BIN(CONCAT('0000000', id, '-0000-0000-0000-000000000000')) \
             >= x'00000007000000000000000000000000' \
             ORDER BY BIN_TO_UUID(UUID_TO_BIN(CONCAT('0000000', id, '-0000-0000-0000-00000000000', \
             10 - id))) DESC",
        ),
        // A date followed by other text is read up to that text: the ISO
        // form with a zone letter, a zone name, anything after the digits.
        ordered(
            "date text followed by other text",
            "SELECT DATE('2024-01-05T10:11:12Z'), CAST('2024-01-05T10:11:12Z' AS DATETIME), \
             CAST('2024-01-05T10:11:12.123Z' AS DATETIME(3)), TIMESTAMP('2024-01-05T10:11:12Z'), \
             YEAR('2024-01-05T10:11:12Z'), DATE_FORMAT('2024-01-05T10:11:12Z', '%Y-%m'), \
             '2024-01-05T10:11:12Z' + INTERVAL 1 DAY, DATEDIFF('2024-01-05T10:11:12Z', '2024-01-01'), \
             UNIX_TIMESTAMP('2024-01-05T10:11:12Z'), DATE('2024-01-05 10:11:12 UTC'), \
             TIMESTAMPDIFF(DAY, '2024-01-01T00:00:00Z', '2024-01-05T10:11:12Z'), \
             MONTH('2024-01-05Z'), DATE('2024-01-05 10:11:12.5Z')",
        ),
        ordered(
            "date text followed by other text",
            "SELECT DATE('2024-01-05abc'), CAST('2024-01-05abc' AS DATETIME), DATE('2024-01-05 abc'), \
             TIMESTAMP('2024-01-05 10:11:12abc'), CAST('2024-01-05 10:11:12 abc' AS DATETIME), \
             YEAR('2024-01-05abc'), DATE_ADD('2024-01-05abc', INTERVAL 1 DAY), \
             DATEDIFF('2024-01-05abc', '2024-01-01'), DATE('2024-01-05T'), \
             CAST('2024-01-05T' AS DATETIME), CAST('2024-01-05abc' AS DATE)",
        ),
        ordered(
            "date text followed by other text",
            "SELECT DATE('abc'), DATE('2024-01'), DATE('x2024-01-05'), DATE('2024-01-05 xyz9'), \
             DATE('2024-13-05Z'), DATE('20240105Z'), TIMESTAMP('20240105101112Z'), \
             DATE('2024-01-05-abc'), DATE(''), DATE('Z'), \
             DATE('2024-01-05 10:11:12.123456789Z'), CAST('2024-01-05T10:11Z' AS DATETIME), \
             LAST_DAY('2024-02-10T00:00:00Z'), WEEK('2024-01-05T10:11:12Z'), \
             DAYNAME('2024-01-05 UTC'), TO_DAYS('2024-01-05Z'), QUARTER('2024-05-05T00:00:00.000Z'), \
             DATE_SUB('2024-01-05T10:11:12Z', INTERVAL 1 HOUR)",
        ),
        ordered(
            "date text followed by other text",
            "SELECT UNIX_TIMESTAMP('2024-01-05T10:11:12.5Z'), \
             UNIX_TIMESTAMP('2024-01-05 10:11:12.250 UTC'), UNIX_TIMESTAMP('2024-01-05Z'), \
             '2024-01-05T10:11:12.5Z' + INTERVAL 1 SECOND, \
             '2024-01-05T10:11:12Z' - INTERVAL 1 MICROSECOND, TIMESTAMP('2024-01-05T10:11:12.25Z'), \
             CAST('2024-01-05T10:11:12.25Z' AS DATETIME(6)), \
             TIMEDIFF('2024-01-05 10:11:12Z', '2024-01-05 09:00:00Z'), \
             DATE_FORMAT('2024-01-05T10:11:12.5Z', '%f'), FROM_DAYS(TO_DAYS('2024-01-05Z')), \
             TIMESTAMPADD(DAY, 1, '2024-01-05T10:11:12Z')",
        ),
        ordered(
            "date text followed by other text",
            "SELECT id, DATE(CONCAT(placed_at, 'Z')), YEAR(CONCAT(DATE(placed_at), 'T00:00:00Z')), \
             DATEDIFF(CONCAT(DATE(placed_at), ' UTC'), '2024-01-01'), \
             CAST(CONCAT(status, placed_at) AS DATE), \
             CAST(JSON_UNQUOTE(JSON_EXTRACT(JSON_OBJECT('t', CONCAT(DATE(placed_at), 'T08:00:00Z')), \
             '$.t')) AS DATETIME) FROM orders ORDER BY id",
        ),
        // The forms of a date and of a date and time, as text and as numbers.
        ordered(
            "date text forms",
            "SELECT DATE('2024-1-5'), DATE('20240105'), DATE('24-01-05'), DATE('2024/01/05'), \
             DATE('2024.01.05 10:11:12'), DATE('240105'), DATE('70-1-5'), DATE('69-1-5'), \
             DATE('2024-01-05T10:11:12'), DATE('2024-01-05 10'), DATE('2024@01@05'), \
             DATE(20240105), DATE(240105), DATE(20240105101112)",
        ),
        ordered(
            "date text forms",
            "SELECT TIMESTAMP('20240105101112'), TIMESTAMP('240105101112'), \
             TIMESTAMP('2024-1-5 3:4:5'), TIMESTAMP('2024-01-05 10:11'), TIMESTAMP('2024-01-05 10'), \
             TIMESTAMP('2024-01-05T10:11:12.5'), TIMESTAMP('2024-01-05 10:11:12.1234567'), \
             TIMESTAMP(20240105101112), TIMESTAMP('2024-01-05  10:11:12'), \
             TIMESTAMP('  2024-01-05 10:11:12')",
        ),
        ordered(
            "date text forms",
            "SELECT CAST('2024-1-5 3:4:5' AS DATETIME), CAST(20240105 AS DATE), \
             CAST('2024-01-05 10:11:12+02:00' AS DATETIME), CAST('2024-13-05' AS DATE), \
             CAST('10:11' AS TIME), CAST('1 10:11:12' AS TIME), CAST('101112' AS TIME), \
             CAST(101112 AS TIME), CAST('10:11:12.5' AS TIME(1)), CAST('-1:2:3' AS TIME), \
             CAST('2024-01-05 10:11:12' AS TIME)",
        ),
        ordered(
            "date text forms",
            "SELECT DATEDIFF('2024-1-5', '2023-12-31'), DATEDIFF('20240105', '231231'), \
             YEAR('24-1-5'), MONTH('20240105'), DAYOFWEEK('2024/01/05'), \
             DATE_FORMAT('2024-1-5 3:4:5', '%Y-%m-%d %H:%i:%s'), LAST_DAY('2024-2-1'), \
             '2024-1-5' + INTERVAL 1 DAY, DATE_ADD('20240105', INTERVAL 1 MONTH), \
             UNIX_TIMESTAMP('2024-1-5 3:4:5'), TO_DAYS('24-1-5'), WEEK('2024.01.05')",
        ),
        ordered(
            "date text forms",
            "SELECT id FROM orders WHERE placed_at > '2025-1-1' OR placed_at = '20240301' \
             OR DATE(placed_at) = '24-2-29' OR placed_at BETWEEN '2024/06/01' AND '2024.06.30' \
             ORDER BY id",
        ),
        ordered(
            "json array append insert and merge preserve",
            "SELECT JSON_ARRAY_APPEND('[1,2]', '$', 3), JSON_ARRAY_APPEND('[1,[2,3]]', '$[1]', 4), \
             JSON_ARRAY_APPEND('{\\\"a\\\":1}', '$.a', 2), JSON_ARRAY_APPEND('{\\\"a\\\":1}', '$', 2), \
             JSON_ARRAY_APPEND('[1]', '$[0]', 'x', '$[0]', 2.5), JSON_ARRAY_APPEND('[1]', '$.missing', 2), \
             JSON_ARRAY_APPEND('[1]', '$', NULL), JSON_ARRAY_APPEND(NULL, '$', 1), \
             JSON_ARRAY_APPEND('[1]', NULL, 1), JSON_ARRAY_APPEND('5', '$', 6), \
             JSON_ARRAY_APPEND('[1]', '$', CAST('{\\\"k\\\":[1]}' AS JSON)), \
             JSON_ARRAY_APPEND('[1]', '$', '{\\\"k\\\":1}'), JSON_ARRAY_APPEND('[[1],2]', '$[last]', 9), \
             JSON_ARRAY_APPEND('[1]', '$', TRUE, '$', DATE '2024-01-05')",
        ),
        ordered(
            "json array append insert and merge preserve",
            "SELECT JSON_ARRAY_INSERT('[1,2]', '$[0]', 0), JSON_ARRAY_INSERT('[1,2]', '$[1]', 'x'), \
             JSON_ARRAY_INSERT('[1,2]', '$[9]', 3), JSON_ARRAY_INSERT('{\\\"a\\\":[1,2]}', '$.a[1]', 9), \
             JSON_ARRAY_INSERT('{\\\"a\\\":1}', '$.a[0]', 9), JSON_ARRAY_INSERT('[1,2,3]', '$[last]', 9), \
             JSON_ARRAY_INSERT('[1,2,3]', '$[last-1]', 9), \
             JSON_ARRAY_INSERT('[1,2]', '$[0]', 'a', '$[0]', 'b'), \
             JSON_ARRAY_INSERT('[1,[2]]', '$[1][0]', NULL), JSON_ARRAY_INSERT(NULL, '$[0]', 1), \
             JSON_ARRAY_INSERT('[]', '$[0]', 1), JSON_ARRAY_INSERT('[1]', '$[last-5]', 0), \
             JSON_ARRAY_INSERT('5', '$[0]', 1)",
        ),
        ordered(
            "json array append insert and merge preserve",
            "SELECT JSON_MERGE_PRESERVE('[1]', '{\\\"a\\\":1}'), JSON_MERGE('[1]', '[2]'), \
             JSON_MERGE_PRESERVE('{\\\"a\\\":1,\\\"b\\\":2}', '{\\\"a\\\":3,\\\"c\\\":4}'), \
             JSON_MERGE_PRESERVE('1', '2'), \
             JSON_MERGE_PRESERVE('{\\\"a\\\":[1]}', '{\\\"a\\\":{\\\"x\\\":1}}'), \
             JSON_MERGE_PRESERVE('{\\\"a\\\":{\\\"x\\\":1}}', '{\\\"a\\\":{\\\"x\\\":2,\\\"y\\\":3}}'), \
             JSON_MERGE_PRESERVE('[1]', '2', '\\\"x\\\"', 'null'), JSON_MERGE_PRESERVE(NULL, '[1]'), \
             JSON_MERGE_PRESERVE('[1]', NULL), \
             JSON_MERGE_PRESERVE('{\\\"a\\\":null}', '{\\\"a\\\":null}'), \
             JSON_MERGE_PRESERVE('true', '{\\\"z\\\":1,\\\"aa\\\":2}'), JSON_MERGE_PRESERVE('{}', '[]'), \
             JSON_TYPE(JSON_MERGE_PRESERVE('1', '2'))",
        ),
        ordered(
            "json array append insert and merge preserve",
            "SELECT id, JSON_ARRAY_APPEND(meta, '$.tags', id), JSON_ARRAY_INSERT(meta, '$.items[0]', status), \
             JSON_MERGE_PRESERVE(meta, JSON_OBJECT('score', user_id, 'extra', id)), \
             JSON_LENGTH(JSON_ARRAY_APPEND(meta, '$', 1)) FROM orders ORDER BY id",
        ),
        // A NULL value written into a document is the JSON null, and an
        // exact decimal a JSON number.
        ordered(
            "json array append insert and merge preserve",
            "SELECT JSON_SET('{\\\"a\\\":1}', '$.a', NULL), JSON_INSERT('[1]', '$[1]', NULL), \
             JSON_REPLACE('{\\\"a\\\":1}', '$.a', NULL), JSON_SET('{}', '$.a', 2.5), \
             JSON_SET('{}', '$.a', 'x', '$.b', 2.5), JSON_REPLACE('{\\\"a\\\":1,\\\"b\\\":2}', '$.a', 0.5, '$.b', 1.5), \
             JSON_ARRAY_APPEND('[1]', '$', 1, '$', 2.5)",
        ),
        // FORMAT's third argument; `format_locale_cases` covers every locale.
        ordered(
            "format locales",
            "SELECT o.id, FORMAT(o.total, 1, 'de_DE'), FORMAT(o.total * 1000, 0, 'en_IN'), \
             FORMAT(o.total, 2, NULL), FORMAT(o.total, 3, IF(o.id > 6, 'sv_SE', NULL)), \
             FORMAT(NULL, 2, 'de_DE'), FORMAT(o.total, NULL, 'de_DE'), \
             FORMAT(o.total, 2, o.status) FROM orders o ORDER BY o.id",
        ),
        // A set operation, a subquery, a window function and ANY_VALUE hand an ENUM on as a string.
        ordered(
            "enum read as text",
            "SELECT status AS s FROM orders UNION ALL SELECT name FROM users ORDER BY s",
        ),
        ordered(
            "enum read as text",
            "SELECT status AS s FROM orders UNION SELECT 'placed' ORDER BY s",
        ),
        ordered(
            "enum read as text",
            "SELECT status AS s FROM orders UNION SELECT status FROM orders ORDER BY s DESC",
        ),
        ordered(
            "enum read as text",
            "SELECT status AS s FROM orders WHERE id < 5 UNION ALL SELECT status FROM orders WHERE id > 9 ORDER BY s LIMIT 4",
        ),
        ordered(
            "enum read as text",
            "SELECT status AS s FROM orders EXCEPT SELECT 'shipped' ORDER BY s",
        ),
        ordered(
            "enum read as text",
            "SELECT status AS s FROM orders WHERE user_id < 3 INTERSECT SELECT status FROM orders WHERE user_id > 3 ORDER BY s",
        ),
        ordered(
            "enum read as text",
            "SELECT s, COUNT(*) FROM (SELECT status AS s FROM orders UNION ALL SELECT name FROM users) d GROUP BY s ORDER BY s",
        ),
        ordered(
            "enum read as text",
            "SELECT MIN(s), MAX(s) FROM (SELECT status AS s FROM orders UNION ALL SELECT status FROM orders) d",
        ),
        ordered(
            "enum read as text",
            "SELECT s + 0, s FROM (SELECT status AS s FROM orders UNION ALL SELECT status FROM orders) d ORDER BY s, 1",
        ),
        ordered(
            "enum read as text",
            "SELECT s FROM (SELECT status AS s FROM orders UNION SELECT status FROM orders) d WHERE s BETWEEN 'delivered' AND 'pending' ORDER BY s",
        ),
        ordered(
            "enum read as text",
            "SELECT status, COUNT(*) FROM orders GROUP BY status UNION ALL SELECT name, 0 FROM users WHERE id < 3 ORDER BY 1, 2",
        ),
        ordered(
            "enum read as text",
            "SELECT d.s, o.id FROM (SELECT status AS s FROM orders UNION SELECT 'placed') d JOIN orders o ON o.status = d.s ORDER BY d.s, o.id",
        ),
        ordered(
            "enum read as text",
            "WITH RECURSIVE r AS (SELECT id, status AS s FROM orders WHERE id <= 4 UNION ALL SELECT id + 20, s FROM r WHERE id < 20) SELECT id, s, s + 0 FROM r ORDER BY s, id",
        ),
        ordered(
            "enum read as text",
            "SELECT o.id, (SELECT p.status FROM orders p WHERE p.id = o.id + 1) AS nxt FROM orders o ORDER BY nxt, o.id",
        ),
        ordered(
            "enum read as text",
            "SELECT id FROM orders ORDER BY (SELECT p.status FROM orders p WHERE p.id = orders.id), id",
        ),
        ordered(
            "enum read as text",
            "SELECT (SELECT status FROM orders WHERE id = 4) + 0, (SELECT status FROM orders WHERE id = 4), (SELECT status FROM orders WHERE id = 4) = 5",
        ),
        ordered(
            "enum read as text",
            "SELECT id, LAG(status) OVER (ORDER BY id) AS l, LEAD(status, 1, 'none') OVER (ORDER BY id) AS n FROM orders ORDER BY l, id",
        ),
        ordered(
            "enum read as text",
            "SELECT id, FIRST_VALUE(status) OVER (PARTITION BY user_id ORDER BY id) + 0, MAX(status) OVER (PARTITION BY user_id) AS m FROM orders ORDER BY m, id",
        ),
        ordered(
            "enum read as text",
            "SELECT id, ANY_VALUE(status) AS c, ANY_VALUE(status) + 0 FROM orders GROUP BY id ORDER BY c, id",
        ),
        // IF, CASE and NULLIF over an ENUM answer the chosen branch's position as a number; an ENUM's truth is its position's.
        ordered(
            "enum choice as number",
            "SELECT id, IF(user_id < 3, status, 'shipped') + 0, CASE WHEN total > 50 THEN status END + 0, NULLIF(status, 'shipped') + 0 FROM orders ORDER BY id",
        ),
        ordered(
            "enum choice as number",
            "SELECT id FROM orders WHERE IF(user_id < 4, status, status) = 3 ORDER BY id",
        ),
        ordered(
            "enum choice as number",
            "SELECT id FROM orders WHERE CASE WHEN total > 20 THEN status ELSE 'pending' END >= 4 ORDER BY id",
        ),
        ordered(
            "enum choice as number",
            "SELECT id, IF(id > 5, status, status) IN (1, 5), NULLIF(status, 'pending') BETWEEN 2 AND 4, IF(id > 5, status, status) <=> 3 FROM orders ORDER BY id",
        ),
        ordered(
            "enum choice as number",
            "SELECT id, -IF(id > 5, status, status), ROUND(IF(id > 5, status, status) / 2, 1), IF(id > 5, status, status) | 8, CAST(IF(id > 5, status, status) AS DECIMAL(4,1)), CAST(IF(id > 5, status, status) AS SIGNED) FROM orders ORDER BY id",
        ),
        ordered(
            "enum choice as number",
            "SELECT user_id, SUM(IF(total > 20, status, status)), AVG(CASE WHEN total > 20 THEN status END), MAX(IF(total > 20, status, status)) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "enum choice as number",
            "SELECT id, NOT status, status AND 1, IF(status, 'y', 'n'), NOT IF(id > 5, status, status) FROM orders ORDER BY id",
        ),
        ordered(
            "enum choice as number",
            "SELECT IF(id > 5, status, status) AS s, COUNT(*) FROM orders GROUP BY s ORDER BY s",
        ),
        ordered(
            "enum choice as number",
            "SELECT id, IF(id > 5, status, status) AS s FROM orders ORDER BY s, id",
        ),
        ordered(
            "enum choice as number",
            "SELECT id, +status AS a, +IF(id > 5, status, status) AS b, +status + 1 FROM orders ORDER BY id",
        ),
        ordered(
            "enum choice as number",
            "SELECT u.id, (SELECT o.status FROM orders o WHERE o.id = u.id) AS s, COUNT(*) FROM users u GROUP BY u.id ORDER BY s, u.id",
        ),
        ordered(
            "enum choice as number",
            "SELECT u.id, (SELECT MAX(o.status) FROM orders o WHERE o.user_id = u.id) AS s FROM users u ORDER BY s, u.id",
        ),
        ordered(
            "enum choice as number",
            "SELECT u.id, (SELECT MIN(o.status) FROM orders o WHERE o.user_id = u.id) AS s, COUNT(*) FROM users u GROUP BY u.id ORDER BY s DESC, u.id",
        ),
        // A condition on a derived set operation is tested inside its branches, where an ENUM compares by position.
        ordered(
            "condition inside set branches",
            "SELECT s FROM (SELECT status AS s FROM orders UNION ALL SELECT status FROM orders WHERE id < 4) d WHERE s = 3 ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT s FROM (SELECT status AS s FROM orders UNION SELECT status FROM orders WHERE id < 4) d WHERE s > 3 ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT COUNT(*) FROM (SELECT status AS s FROM orders UNION ALL SELECT name FROM users) d WHERE s IN (1, 5)",
        ),
        ordered(
            "condition inside set branches",
            "SELECT s, COUNT(*) FROM (SELECT status AS s FROM orders UNION ALL SELECT 'shipped') d WHERE s <> 3 GROUP BY s ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT d.id, d.s FROM (SELECT id, status AS s FROM orders WHERE id < 7 UNION ALL SELECT id, status FROM orders WHERE id > 9) d WHERE d.s BETWEEN 2 AND 4 AND d.id <> 11 ORDER BY d.id",
        ),
        ordered(
            "condition inside set branches",
            "SELECT s FROM (SELECT status AS s FROM orders INTERSECT SELECT status FROM orders WHERE user_id < 3) d WHERE s = 5 ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT s FROM (SELECT status AS s FROM orders EXCEPT SELECT 'pending') d WHERE NOT (s = 3) ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT u.id, d.s FROM users u JOIN (SELECT user_id, status AS s FROM orders UNION SELECT user_id, status FROM orders) d ON d.user_id = u.id WHERE d.s = 1 ORDER BY u.id, d.s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT s FROM (SELECT IF(total > 20, status, status) AS s FROM orders UNION ALL SELECT status FROM orders WHERE id = 1) d WHERE s = 4 ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT s FROM (SELECT status AS s FROM orders UNION ALL SELECT status FROM orders LIMIT 50) d WHERE s = 3 ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT s FROM (SELECT status AS s FROM orders UNION ALL SELECT status FROM orders) d WHERE s = 3 OR s = 'pending' ORDER BY s",
        ),
        ordered(
            "condition inside set branches",
            "SELECT u.id, d.s FROM users u LEFT JOIN (SELECT user_id, status AS s FROM orders UNION ALL SELECT user_id, status FROM orders) d ON d.user_id = u.id AND d.s = 3 ORDER BY u.id, d.s",
        ),
        // Without GROUP BY an expression around MIN or MAX of an ENUM reads the label's text.
        ordered(
            "ungrouped enum extreme as text",
            "SELECT MIN(status) + 0, MAX(status) + 0, MIN(status), MAX(status) FROM orders",
        ),
        ordered(
            "ungrouped enum extreme as text",
            "SELECT MIN(status) + 0, MAX(status) = 3, MAX(status) = 'shipped' FROM orders WHERE user_id < 4",
        ),
        ordered(
            "ungrouped enum extreme as text",
            "SELECT MIN(o.status) + 0, -MAX(o.status) FROM orders o JOIN users u ON u.id = o.user_id",
        ),
        ordered(
            "ungrouped enum extreme as text",
            "SELECT MAX(status) FROM orders WHERE id > 2 HAVING MAX(status) = 3",
        ),
        // A window function in a correlated scalar subquery is computed over the rows of each outer row; one in a SELECT without FROM is computed over its single row.
        ordered(
            "window function in a scalar subquery",
            "SELECT u.id, (SELECT SUM(o.total) OVER () FROM orders o WHERE o.id = u.id) AS s FROM users u ORDER BY u.id",
        ),
        ordered(
            "window function in a scalar subquery",
            "SELECT (SELECT ROW_NUMBER() OVER (ORDER BY o.total) FROM orders o WHERE o.id = u.id + 3) AS r, COUNT(*) FROM users u GROUP BY r ORDER BY r",
        ),
        ordered(
            "window function in a scalar subquery",
            "SELECT u.id, (SELECT COUNT(*) OVER () FROM orders o WHERE o.id = u.id AND o.total > 20) AS c FROM users u ORDER BY u.id",
        ),
        ordered(
            "window function in a scalar subquery",
            "SELECT id, (SELECT ROW_NUMBER() OVER ()), (SELECT SUM(score) OVER ()), (SELECT AVG(score) OVER ()), (SELECT RANK() OVER (ORDER BY NULL)) FROM events ORDER BY id",
        ),
        ordered(
            "window function in a scalar subquery",
            "SELECT SUM(DISTINCT score) FROM events GROUP BY score HAVING score / 10 IN ((SELECT ROW_NUMBER() OVER ())) ORDER BY 1",
        ),
        ordered(
            "window function in a scalar subquery",
            "SELECT id FROM events WHERE id IN ((SELECT DENSE_RANK() OVER (ORDER BY NULL))) ORDER BY id",
        ),
        // A JSON double prints as the DOUBLE does, with a fraction where it would read as an integer.
        ordered(
            "json double text",
            "SELECT CAST(1e0 AS JSON), CAST(score * 1e0 AS JSON), CAST(1e15 AS JSON), CAST(1.5e-7 AS JSON), JSON_ARRAY(1e20, 2.5e-10, 1e15, 123456789012345e0) FROM events WHERE id = 1",
        ),
        ordered(
            "json double text",
            "SELECT id, CAST(SUM(score * 1e0) OVER (ORDER BY id) AS JSON) FROM events ORDER BY id",
        ),
        ordered(
            "json double text",
            "SELECT JSON_EXTRACT('[1e20, 1E+2, 1.0e-7]', '$[0]', '$[1]', '$[2]'), CAST('[1e15, 1e2, 0.1e1, -0.0]' AS JSON)",
        ),
        // Date and time text is read to the microsecond: a seventh fractional digit rounds the sixth.
        ordered(
            "datetime text rounds to microseconds",
            "SELECT SECOND('2024-01-01 00:00:01.9999995'), MICROSECOND('2024-01-01 00:00:01.1234565'), MICROSECOND('2024-01-01 00:00:01.12345649'), TIMESTAMPDIFF(MICROSECOND, '2024-01-01 00:00:00', '2024-01-01 00:00:00.9999995'), DATE('2024-01-01 23:59:59.9999995'), DAYOFMONTH('2024-01-31 23:59:59.9999995')",
        ),
        ordered(
            "datetime text rounds to microseconds",
            "SELECT EXTRACT(SECOND FROM '2024-01-01 00:00:00.9999995'), EXTRACT(DAY_MICROSECOND FROM '2024-01-01 23:59:59.9999995'), EXTRACT(HOUR FROM '2024-01-01 23:59:59.9999995'), EXTRACT(DAY FROM '2024-01-31 23:59:59.9999995'), HOUR('2024-01-01 23:59:59.9999995')",
        ),
        ordered(
            "datetime text rounds to microseconds",
            "SELECT CAST('2024-01-01 00:00:01.1234995' AS DATETIME(3)), CAST('2024-01-01 00:00:01.4999995' AS DATETIME(0)), CONVERT_TZ('2024-01-01 23:59:59.9999995', '+00:00', '+01:00'), DATE_ADD('2024-01-01 00:00:00.9999995', INTERVAL 0 SECOND), TO_SECONDS('2024-01-01 00:00:00.9999995')",
        ),
        ordered(
            "datetime text rounds to microseconds",
            "SELECT id, TIMESTAMPDIFF(MICROSECOND, placed_at, '2025-06-01 00:00:00.0000005'), DATEDIFF('2025-01-01', CONCAT(DATE(placed_at), ' 23:59:59.9999995')) FROM orders ORDER BY id",
        ),
        // Beside a whole number a bit literal is a signed BIGINT; a remainder takes its sign from the dividend.
        ordered(
            "bit literal arithmetic",
            "SELECT b'1' - 2, 2 - b'101', b'101' * -1, b'101' DIV -2, b'101' % -3, 0 - b'1', b'1111111111111111111111111111111111111111111111111111111111111111' + 0, b'1111111111111111111111111111111111111111111111111111111111111111' * 2, b'1000000000000000000000000000000000000000000000000000000000000000' + 1",
        ),
        ordered(
            "bit literal arithmetic",
            "SELECT id, id + b'1111111111111111111111111111111111111111111111111111111111111111', id - b'10', b'1111111111111111111111111111111111111111111111111111111111111111' % 7, b'1111111111111111111111111111111111111111111111111111111111111111' + 1.0, b'1111111111111111111111111111111111111111111111111111111111111111' DIV 2, 0xFFFFFFFFFFFFFFFF + 0, b'1111111111111111111111111111111111111111111111111111111111111111' + 0 = -1 FROM users ORDER BY id",
        ),
        // A window orders a TIME key by its duration, and a RANGE frame over one is measured in clock intervals.
        ordered(
            "window over a time key",
            "SELECT id, clock, ROW_NUMBER() OVER (ORDER BY clock) AS rn, RANK() OVER (ORDER BY clock DESC) AS rd, LAG(clock) OVER (ORDER BY clock, id) AS l FROM bounds ORDER BY id",
        ),
        ordered(
            "window over a time key",
            "SELECT id, clock, COUNT(*) OVER (ORDER BY clock RANGE BETWEEN INTERVAL 100 HOUR PRECEDING AND INTERVAL 30 MINUTE FOLLOWING) AS c, FIRST_VALUE(id) OVER (ORDER BY clock RANGE INTERVAL 1 SECOND PRECEDING) AS f FROM bounds ORDER BY id",
        ),
        ordered(
            "window over a time key",
            "SELECT id, COUNT(*) OVER (ORDER BY clock DESC RANGE BETWEEN INTERVAL 1 HOUR PRECEDING AND CURRENT ROW) AS c FROM bounds ORDER BY id",
        ),
        ordered(
            "window over a time key",
            "SELECT id, dt6, COUNT(*) OVER (ORDER BY dt6 RANGE BETWEEN INTERVAL 1 SECOND PRECEDING AND INTERVAL 1 SECOND FOLLOWING) AS c, COUNT(*) OVER (ORDER BY dt3 RANGE INTERVAL 30 DAY PRECEDING) AS d FROM bounds ORDER BY id",
        ),
        // Two bounds on one side written the wrong way round make an empty frame: a count is 0 and a value NULL.
        ordered(
            "empty window frame",
            "SELECT id, COUNT(*) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 2 PRECEDING) AS c, SUM(score) OVER (ORDER BY id ROWS BETWEEN 2 FOLLOWING AND 1 FOLLOWING) AS s, MAX(score) OVER (ORDER BY score RANGE BETWEEN 10 PRECEDING AND 20 PRECEDING) AS m, FIRST_VALUE(name) OVER (ORDER BY id ROWS BETWEEN 3 PRECEDING AND 4 PRECEDING) AS f, LAG(score, 1, 0) OVER (ORDER BY id ROWS BETWEEN 5 FOLLOWING AND 1 FOLLOWING) AS l FROM events ORDER BY id",
        ),
        // A window orders a JSON key by the JSON ladder.
        ordered(
            "window ordered by json",
            "SELECT id, ROW_NUMBER() OVER (ORDER BY JSON_EXTRACT(meta, '$.score'), id) AS rn, RANK() OVER (ORDER BY JSON_EXTRACT(meta, '$.score') DESC) AS rd FROM orders ORDER BY id",
        ),
        ordered(
            "window ordered by json",
            "SELECT id, ROW_NUMBER() OVER (PARTITION BY user_id ORDER BY JSON_EXTRACT(meta, '$.tags[0]') DESC, id) AS rn FROM orders ORDER BY id",
        ),
        // RESPECT NULLS is what the value window functions do unasked.
        ordered(
            "respect nulls",
            "SELECT id, LEAD(score, 1) RESPECT NULLS OVER (ORDER BY id), LAG(note) RESPECT NULLS OVER (ORDER BY id), FIRST_VALUE(note) RESPECT NULLS OVER (ORDER BY id), LAST_VALUE(note) RESPECT NULLS OVER (), NTH_VALUE(score, 2) RESPECT NULLS OVER (ORDER BY id) FROM events ORDER BY id",
        ),
        // EXPORT_SET reads a count that is not a written whole number as an integer, row by row.
        ordered(
            "export_set with a computed count",
            "SELECT id, EXPORT_SET(score, 'Y', 'N', ',', id), EXPORT_SET(5, '1', '0', '', CAST(id AS SIGNED) - 3), EXPORT_SET(id, 'on', 'off', '-', score / 40), EXPORT_SET(5, 'Y', 'N', ',', '3'), EXPORT_SET(5, '1', '0', '', 2.5), EXPORT_SET(5, '1', '0', '', 2.5e0), EXPORT_SET(6, '1', '0', '', NULLIF(id, 2)) FROM events ORDER BY id",
        ),
        // A row is looked up in a table value constructor as in any other subquery.
        ordered(
            "row in a table value constructor",
            "SELECT id FROM orders WHERE (user_id, status) IN (VALUES ROW(1, 'shipped'), ROW(2, 'pending'), ROW(9, 'nothing')) ORDER BY id",
        ),
        ordered(
            "row in a table value constructor",
            "SELECT id, (user_id, id) IN (VALUES ROW(1, 1), ROW(3, 5), ROW(NULL, 7)) AS m, (user_id, id) NOT IN (VALUES ROW(1, 2), ROW(2, NULL)) AS n FROM orders ORDER BY id",
        ),
        // A JSON value is a DOUBLE in arithmetic; as a truth value only a zero number is false.
        ordered(
            "json arithmetic and truth",
            "SELECT id, JSON_EXTRACT(meta, '$.score') + 1, JSON_EXTRACT(meta, '$.score') * 2, -JSON_EXTRACT(meta, '$.score'), JSON_EXTRACT(meta, '$.items[0]') - 1, JSON_EXTRACT(meta, '$.tags[0]') + 0, JSON_EXTRACT(meta, '$.tags') + 1, JSON_EXTRACT(meta, '$.score') DIV 2, JSON_EXTRACT(meta, '$.score') % 2 FROM orders ORDER BY id",
        ),
        ordered(
            "json arithmetic and truth",
            "SELECT id, ABS(JSON_EXTRACT(meta, '$.score')), ROUND(JSON_EXTRACT(meta, '$.score')), JSON_EXTRACT(meta, '$.score') BETWEEN 1 AND 4, JSON_EXTRACT(meta, '$.tags[0]') BETWEEN 0 AND 1 FROM orders ORDER BY id",
        ),
        ordered(
            "json arithmetic and truth",
            "SELECT id FROM orders WHERE JSON_EXTRACT(meta, '$.score') ORDER BY id",
        ),
        ordered(
            "json arithmetic and truth",
            "SELECT id, JSON_EXTRACT(meta, '$.score') IS TRUE, NOT JSON_EXTRACT(meta, '$.tags'), JSON_EXTRACT(meta, '$.tags[0]') AND 1, IF(JSON_EXTRACT(meta, '$.score'), 'y', 'n'), JSON_EXTRACT(meta, '$.items') OR 0 FROM orders ORDER BY id",
        ),
        // A value is looked up in a subquery as `=` compares the two: text beside a DECIMAL as doubles, a TIME beside a number as a time.
        ordered(
            "in subquery compares as equality",
            "SELECT id, CAST(id AS CHAR) IN (SELECT total FROM orders) AS t, CONCAT(id, '.00') IN (SELECT total FROM orders) AS u, id IN (SELECT CAST(total AS CHAR) FROM orders) AS v FROM users ORDER BY id",
        ),
        ordered(
            "in subquery compares as equality",
            "SELECT id FROM orders WHERE total IN (SELECT CONCAT(score, '') FROM events) ORDER BY id",
        ),
        ordered(
            "in subquery compares as equality",
            "SELECT id, clock IN (SELECT id - 4 FROM bounds) AS m, clock IN ((SELECT 0)) AS z, frac IN ((SELECT '1.5')) AS f FROM bounds ORDER BY id",
        ),
        ordered(
            "in subquery compares as equality",
            "SELECT SUM(DISTINCT score) FROM events GROUP BY score HAVING CAST(score AS CHAR) IN ((SELECT AVG(10) OVER ())) ORDER BY 1",
        ),
        // SUM(DISTINCT) and AVG(DISTINCT) over text add each distinct number once.
        ordered(
            "distinct sum over text",
            "SELECT SUM(DISTINCT note), COUNT(DISTINCT note), SUM(DISTINCT CONCAT(score DIV 20, '.0')), SUM(DISTINCT CONCAT(score DIV 20)), AVG(DISTINCT CONCAT('0', score DIV 40)) FROM events",
        ),
        ordered(
            "distinct sum over text",
            "SELECT CONCAT(score DIV 30) AS k, SUM(DISTINCT CONCAT(score DIV 30)), AVG(DISTINCT CONCAT(score DIV 30, '.0')), COUNT(*) FROM events GROUP BY k ORDER BY k",
        ),
        ordered(
            "bit literal arithmetic",
            "SELECT CAST(255 AS UNSIGNED) % -7, 0xFF % -7, CAST(5 AS UNSIGNED) % -3, CAST(18446744073709551615 AS UNSIGNED) % -10",
        ),
        ordered(
            "bit literal arithmetic",
            "SELECT id, id + b'1111111111111111111111111111111111111111111111111111111111111111', id % -3 FROM events ORDER BY id",
        ),
        // IPv4 and IPv6 text to bytes and back, as MySQL reads and prints them.
        ordered(
            "network addresses",
            "SELECT HEX(INET6_ATON('::1')), HEX(INET6_ATON('10.0.5.9')), HEX(INET6_ATON('fdfe::5a55:caff:fefa:9089')), HEX(INET6_ATON('::ffff:10.0.5.9')), HEX(INET6_ATON('1:2:3:4:5:6:1.2.3.4')), HEX(INET6_ATON('1:2:3:4:5:6:7::')), HEX(INET6_ATON('01.2.3.004')), LENGTH(INET6_ATON('1.2.3.4')), LENGTH(INET6_ATON('::'))",
        ),
        ordered(
            "network addresses",
            "SELECT INET6_ATON('x'), INET6_ATON(''), INET6_ATON(NULL), INET6_ATON('1.2.3'), INET6_ATON('1.2.3.256'), INET6_ATON('0001.2.3.4'), INET6_ATON(':::'), INET6_ATON('1::2::3'), INET6_ATON('12345::'), INET6_ATON('::00001'), INET6_ATON('1:2:3:4:5:6:7'), INET6_ATON('1:2:3:4:5:6:7:1.2.3.4'), INET6_ATON(' ::1'), INET6_ATON('1.2.3.4 '), INET6_ATON(127)",
        ),
        ordered(
            "network addresses",
            "SELECT INET6_NTOA(INET6_ATON('fdfe::5a55:caff:fefa:9089')), INET6_NTOA(INET6_ATON('10.0.5.9')), INET6_NTOA(UNHEX('00000000000000000000000000000001')), INET6_NTOA(INET6_ATON('::ffff:10.0.5.9')), INET6_NTOA(INET6_ATON('::10.0.5.9')), INET6_NTOA(INET6_ATON('::')), INET6_NTOA(INET6_ATON('::ffff:0:1')), INET6_NTOA(INET6_ATON('::fffe:1.2.3.4'))",
        ),
        ordered(
            "network addresses",
            "SELECT INET6_NTOA(INET6_ATON('1:0:0:2:0:0:0:3')), INET6_NTOA(INET6_ATON('1:0:0:0:2:0:0:3')), INET6_NTOA(INET6_ATON('0:0:1:0:0:0:0:0')), INET6_NTOA(INET6_ATON('1:2:3:4:5:6:7:0')), INET6_NTOA(INET6_ATON('0:2:3:4:5:6:7:8')), INET6_NTOA(INET6_ATON('1:0:3:4:5:6:7:8')), INET6_NTOA(INET6_ATON('ABCD:EF01::')), INET6_NTOA(INET6_ATON('::0.1.0.0'))",
        ),
        ordered(
            "network addresses",
            "SELECT INET6_NTOA(NULL), INET6_NTOA('abc'), INET6_NTOA(''), INET6_NTOA(UNHEX('0102030405')), INET6_NTOA('1234'), INET6_NTOA('1234567890123456'), INET6_NTOA(1234), INET6_NTOA(x'01020304'), INET6_NTOA(CAST('abcd' AS BINARY)), INET6_NTOA(CAST('1234567890123456' AS BINARY))",
        ),
        ordered(
            "network addresses",
            "SELECT IS_IPV4('10.0.5.9'), IS_IPV4('10.0.5.256'), IS_IPV4('::1'), IS_IPV4(NULL), IS_IPV4(''), IS_IPV4('01.02.03.04'), IS_IPV4(' 1.2.3.4'), IS_IPV4(1234), IS_IPV4('1.2.3.4.'), IS_IPV6('10.0.5.9'), IS_IPV6('::1'), IS_IPV6(NULL), IS_IPV6('::ffff:1.2.3.4'), IS_IPV6('1:2:3:4:5:6:7'), IS_IPV6(':'), IS_IPV6('fe80::1%eth0')",
        ),
        ordered(
            "network addresses",
            "SELECT IS_IPV4_COMPAT(INET6_ATON('::10.0.5.9')), IS_IPV4_COMPAT(INET6_ATON('::ffff:10.0.5.9')), IS_IPV4_MAPPED(INET6_ATON('::10.0.5.9')), IS_IPV4_MAPPED(INET6_ATON('::ffff:10.0.5.9')), IS_IPV4_COMPAT(NULL), IS_IPV4_MAPPED('x'), IS_IPV4_COMPAT(INET6_ATON('::1')), IS_IPV4_COMPAT(INET6_ATON('::0.0.1.0')), IS_IPV4_COMPAT(INET6_ATON('1.2.3.4'))",
        ),
        ordered(
            "network addresses",
            "SELECT id, INET6_NTOA(INET6_ATON(CONCAT('10.0.', id, '.', score))), IS_IPV4(CONCAT(score, '.1.1.', id)), HEX(INET6_ATON(CONCAT('fe80::', id, ':', HEX(score)))), IS_IPV6(note), INET6_ATON(note) IS NULL FROM events ORDER BY id",
        ),
        ordered(
            "network addresses",
            "SELECT id FROM events WHERE INET6_ATON(CONCAT('10.0.0.', score)) > INET6_ATON('10.0.0.50') ORDER BY INET6_ATON(CONCAT('::', 100 - score)), id",
        ),
        // 0b digits are a bit literal, the value b'...' spells.
        ordered(
            "bit literals",
            "SELECT 0b101 + 0, 0b0 + 0, HEX(0b0100000101000010), 0b01000001 = 'A', CONCAT(0b01000001, 'x'), 0b1 + 0b1, LENGTH(0b111111111), b'101' + 0, 0b101 | 0, 0b1111 & 0b1010, 0b01000001 = 65",
        ),
        ordered(
            "bit literals",
            "SELECT CAST(0b01000001 AS CHAR), CAST(0b101 AS UNSIGNED), 0b01100001 LIKE 'a', -0b11, 0b11 * 2.5, BIT_COUNT(0b10110), HEX(0b1), HEX(0b100000000)",
        ),
        ordered(
            "bit literals",
            "SELECT id, score & 0b11, score > 0b101000, score + 0b1 FROM events WHERE score <> 0b110010 ORDER BY id",
        ),
        ordered(
            "bit literals",
            "SELECT id FROM events WHERE id IN (0b1, 0b11, 0b1010) AND score >= 0b1 ORDER BY id",
        ),
        // A row against a subquery is compared with the subquery's one row.
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (id, score) = (SELECT 1, 10)",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (id, score) = (SELECT user_id, 10 FROM orders WHERE id = 1)",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (id, score) = (SELECT user_id, 10 FROM orders WHERE id = 99)",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (id, score) <> (SELECT 1, 10) ORDER BY id",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id, (id, score) = (SELECT 1, 10), (id, score) = (SELECT 1, NULL), (id, score) = (SELECT 2, NULL), (id, score) <=> (SELECT 1, 10), (id, score) > (SELECT 1, 5), (id, score) = (SELECT user_id, 10 FROM orders WHERE id = 99) FROM events ORDER BY id",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE ROW(id, score) = (SELECT 1, 10)",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (SELECT 2, 20) = (id, score)",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT e.id FROM events e WHERE (e.id, 'shipped') = (SELECT o.id, o.status FROM orders o WHERE o.id = e.id) ORDER BY e.id",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT e.id FROM events e WHERE (e.id, e.score) < (SELECT o.user_id, o.total FROM orders o WHERE o.id = e.id + 1) ORDER BY e.id",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (id, score) = (SELECT user_id, 10 FROM orders ORDER BY id LIMIT 1)",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (id, score) = (SELECT DISTINCT user_id, 10 FROM orders WHERE user_id = 1)",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT id FROM events WHERE (id, score) >= (SELECT MIN(user_id), MAX(total) FROM orders WHERE id > 4 AND id < 9) ORDER BY id",
        ),
        ordered(
            "row compared with a subquery",
            "SELECT u.id, (u.id, u.name) = (SELECT o.user_id, 'user-01' FROM orders o WHERE o.id = u.id) FROM users u ORDER BY u.id",
        ),
        // VALUES ROW(...) as a statement, a derived table, a CTE and a set operand.
        ordered(
            "table value constructor",
            "VALUES ROW(1, 'a'), ROW(2, 'b'), ROW(3, NULL)",
        ),
        ordered(
            "table value constructor",
            "VALUES ROW(3, 'c'), ROW(1, 'a'), ROW(2, 'b') ORDER BY column_0",
        ),
        ordered(
            "table value constructor",
            "VALUES ROW(3, 'c'), ROW(1, 'a'), ROW(2, 'b') LIMIT 1 OFFSET 1",
        ),
        ordered(
            "table value constructor",
            "VALUES ROW(1 + 1, CONCAT('a', 'b'), NULL, 2.50)",
        ),
        ordered(
            "table value constructor",
            "SELECT * FROM (VALUES ROW(1, 'a'), ROW(2, 'b'), ROW(3, NULL)) AS v ORDER BY 1",
        ),
        ordered(
            "table value constructor",
            "SELECT column_0, column_1 FROM (VALUES ROW(1, 'a'), ROW(2, 'b')) AS v ORDER BY column_0 DESC",
        ),
        ordered(
            "table value constructor",
            "SELECT v.n, v.t FROM (VALUES ROW(1, 'a'), ROW(2, 'b')) AS v (n, t) ORDER BY v.n",
        ),
        ordered(
            "table value constructor",
            "SELECT e.id, v.t FROM events e JOIN (VALUES ROW(1, 'one'), ROW(4, 'four'), ROW(99, 'none')) AS v (n, t) ON v.n = e.id ORDER BY e.id",
        ),
        ordered(
            "table value constructor",
            "SELECT u.id, COALESCE(v.t, '-') FROM users u LEFT JOIN (VALUES ROW(1, 'one'), ROW(4, 'four')) AS v (n, t) ON v.n = u.id ORDER BY u.id",
        ),
        ordered(
            "table value constructor",
            "SELECT * FROM (VALUES ROW(1, 1.5), ROW(2, 2), ROW(-3, NULL)) AS v (a, b) WHERE a > 0 ORDER BY b DESC",
        ),
        ordered(
            "table value constructor",
            "SELECT * FROM (VALUES ROW(1), ROW('a'), ROW(2.5)) AS v ORDER BY 1",
        ),
        ordered(
            "table value constructor",
            "SELECT a, COUNT(*), GROUP_CONCAT(t ORDER BY t) FROM (VALUES ROW(1, 'x'), ROW(2, 'y'), ROW(2, 'z')) AS v (a, t) GROUP BY a ORDER BY a",
        ),
        ordered(
            "table value constructor",
            "SELECT id FROM events WHERE id IN (SELECT column_0 FROM (VALUES ROW(1), ROW(3), ROW(30)) AS v) ORDER BY id",
        ),
        ordered(
            "table value constructor",
            "WITH v (n, t) AS (VALUES ROW(1, 'a'), ROW(2, 'b')) SELECT n, t FROM v ORDER BY n DESC",
        ),
        ordered(
            "table value constructor",
            "VALUES ROW(1), ROW(2) UNION VALUES ROW(2), ROW(3) ORDER BY 1",
        ),
        ordered(
            "table value constructor",
            "VALUES ROW(1, 2.5, 'x'), ROW(NULL, 3, 'yy') UNION ALL SELECT 7, 8, 'z' ORDER BY 3",
        ),
        // INTERVAL(N, ...), QUOTE, MAKE_SET and EXPORT_SET, each the expression it stands for.
        ordered(
            "functions composed of others",
            "SELECT INTERVAL(23, 1, 15, 17, 30, 44, 200), INTERVAL(10, 1, 10, 100, 1000), INTERVAL(22, 23, 30, 44, 200), INTERVAL(0, 1), INTERVAL(NULL, 1, 2), INTERVAL(5, NULL, 3, NULL, 9), INTERVAL(5, 1), INTERVAL(1.5, 1, 1.4, 1.5, 1.6), INTERVAL('3', 1, '2', 4), INTERVAL(3, 5, 1, 4), INTERVAL(-1, -5, -1, 0)",
        ),
        ordered(
            "functions composed of others",
            "SELECT INTERVAL(10, 9.99, 10.0, 10.01), INTERVAL(2e0, 1, 2, 3), INTERVAL('b', 'a', 'c'), INTERVAL(18446744073709551615, 1, 9223372036854775808), INTERVAL(5, 5, 5, 5), INTERVAL(1.5, '1.4x', 2), INTERVAL(5, 3, NULL), INTERVAL(5, 7, NULL, 4)",
        ),
        ordered(
            "functions composed of others",
            "SELECT id, INTERVAL(score, 0, 25, 50, 75), INTERVAL(id, 3, score / 10, 9), placed + INTERVAL (1) DAY, INTERVAL (1 + 1) DAY + placed FROM (SELECT id, score, DATE '2024-01-30' AS placed FROM events) e ORDER BY id",
        ),
        ordered(
            "functions composed of others",
            "SELECT INTERVAL(total, 1, 10, 100, 1000) AS band, COUNT(*) FROM orders GROUP BY band ORDER BY band",
        ),
        ordered(
            "functions composed of others",
            "SELECT QUOTE('Don''t!'), QUOTE(NULL), QUOTE(''), QUOTE('a\\\\b'), QUOTE(12), QUOTE(1.50), QUOTE('e\"x'), LENGTH(QUOTE(NULL)), QUOTE(DATE '2024-01-05'), HEX(QUOTE(CONCAT('a', CHAR(0), 'b', CHAR(26), 'c', CHAR(10), CHAR(13), CHAR(9), '''', '\\\\')))",
        ),
        ordered(
            "functions composed of others",
            "SELECT id, QUOTE(name), QUOTE(note), QUOTE(score), QUOTE(label), QUOTE(tag) FROM events ORDER BY id",
        ),
        ordered(
            "functions composed of others",
            "SELECT MAKE_SET(1, 'a', 'b', 'c'), MAKE_SET(1 | 4, 'hello', 'nice', 'world'), MAKE_SET(1 | 4, 'hello', 'nice', NULL, 'world'), MAKE_SET(0, 'a', 'b', 'c'), MAKE_SET(NULL, 'a'), MAKE_SET(7, 'a', NULL, 'c'), MAKE_SET(8, 'a', 'b'), MAKE_SET(-1, 'a', 'b', 'c'), MAKE_SET(3, '', 'b'), MAKE_SET(3, 'a', ''), MAKE_SET('5', 'a', 'b', 'c'), MAKE_SET(2.6, 'a', 'b', 'c'), MAKE_SET(3, 1, 2)",
        ),
        ordered(
            "functions composed of others",
            "SELECT id, MAKE_SET(score, 'one', 'two', 'four', name, note, tag), MAKE_SET(id, note, label) FROM events ORDER BY id",
        ),
        ordered(
            "functions composed of others",
            "SELECT EXPORT_SET(5, 'Y', 'N', ',', 4), EXPORT_SET(6, '1', '0', ',', 10), EXPORT_SET(5, 'Y', 'N'), EXPORT_SET(5, 'Y', 'N', '-'), EXPORT_SET(NULL, 'Y', 'N'), EXPORT_SET(5, NULL, 'N'), EXPORT_SET(5, 'Y', NULL), EXPORT_SET(5, 'Y', 'N', NULL), EXPORT_SET(5, 'Y', 'N', ',', NULL), EXPORT_SET(5, 'Y', 'N', ',', 0), EXPORT_SET(5, 'Y', 'N', ',', -1), EXPORT_SET(5, 'Y', 'N', ',', 65), EXPORT_SET(-1, '1', '0', '', 8)",
        ),
        ordered(
            "functions composed of others",
            "SELECT id, EXPORT_SET(score, '1', '0', '', 8), EXPORT_SET(id, name, note, '/', 3), EXPORT_SET(5, 'yes', 'no', ' | ', 3), EXPORT_SET(18446744073709551615, '1', '0', '', 64) FROM events ORDER BY id",
        ),
        // TIMESTAMPDIFF counts microseconds.
        ordered(
            "microsecond differences",
            "SELECT TIMESTAMPDIFF(MICROSECOND, '2024-01-01 00:00:00', '2024-01-01 00:00:01.5'), TIMESTAMPDIFF(MICROSECOND, '2024-01-01 00:00:01.000001', '2024-01-01 00:00:00'), TIMESTAMPDIFF(MICROSECOND, '2024-01-01', '2024-01-02'), TIMESTAMPDIFF(MICROSECOND, NULL, '2024-01-02'), TIMESTAMPDIFF(MICROSECOND, 'x', '2024-01-02'), TIMESTAMPDIFF(MICROSECOND, '0001-01-01', '9999-12-31 23:59:59.999999'), TIMESTAMPDIFF(MICROSECOND, TIME '10:00:00', TIME '10:00:00.25'), TIMESTAMPDIFF(MICROSECOND, DATE '2024-01-01', TIMESTAMP '2024-01-01 00:00:00.000007'), TIMESTAMPDIFF(MICROSECOND, '2024-01-01 00:00:00.1234567', '2024-01-01 00:00:00.9')",
        ),
        ordered(
            "microsecond differences",
            "SELECT id, TIMESTAMPDIFF(MICROSECOND, placed_at, '2024-06-15 18:00:00.25'), TIMESTAMPDIFF(MICROSECOND, '2025-01-01', placed_at), TIMESTAMPDIFF(MICROSECOND, placed_at, placed_at + INTERVAL id MICROSECOND), TIMESTAMPDIFF(MICROSECOND, DATE(placed_at), placed_at) FROM orders ORDER BY id",
        ),
        ordered(
            "microsecond differences",
            "SELECT user_id, SUM(TIMESTAMPDIFF(MICROSECOND, '2024-01-01', placed_at)) DIV 1000000, MAX(TIMESTAMPDIFF(SECOND, '2024-01-01', placed_at)) FROM orders WHERE TIMESTAMPDIFF(MICROSECOND, placed_at, '2025-01-01') > 0 GROUP BY user_id ORDER BY user_id",
        ),
        // A hex or bit literal bounds BETWEEN as the number it spells.
        ordered(
            "bit literals bounding a range",
            "SELECT id FROM events WHERE score BETWEEN 0x14 AND 0x32 ORDER BY id",
        ),
        ordered(
            "bit literals bounding a range",
            "SELECT id, score BETWEEN b'1' AND b'101000', score NOT BETWEEN 0x01 AND 0x20, score BETWEEN 0x1E AND 60, 0x41 BETWEEN 'A' AND 'B', name BETWEEN 0x6576656E742D3032 AND 0x6576656E742D3034 FROM events ORDER BY id",
        ),
        ordered(
            "bit literals bounding a range",
            "SELECT o.id FROM orders o WHERE o.total BETWEEN 0x0A AND 0x64 ORDER BY o.id",
        ),
        // A filter that can keep no row, or loses a NULL operand, answers as it did row by row.
        ordered(
            "filters decided without a scan",
            "SELECT COUNT(*), MIN(id) FROM calendar_edges WHERE ts > '2040-01-01'",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT COUNT(*), MIN(id) FROM calendar_edges WHERE ts < '2040-01-01'",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM calendar_edges WHERE ts > '2040-01-01' OR id = 101 ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM calendar_edges WHERE ts < '2040-01-01' AND id > 105 ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM calendar_edges WHERE ts >= '2038-01-19 03:14:08' AND id > 105 ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM calendar_edges WHERE ts <=> '2040-01-01' OR ts IS NULL ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM calendar_edges WHERE NOT (ts > '2040-01-01') ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM calendar_edges WHERE (ts > '2040-01-01') IS NULL ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id, ts > '2040-01-01', ts < '2040-01-01', ts = '2040-01-01' FROM calendar_edges ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT e.id, (SELECT COUNT(*) FROM calendar_edges c WHERE c.ts >= '2039-06-01' AND c.id > e.id) FROM events e ORDER BY e.id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT c.id FROM calendar_edges c JOIN users u ON u.id = c.id - 100 WHERE c.ts < '1960-01-01' ORDER BY c.id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT COUNT(*) FROM calendar_edges HAVING MAX(ts) > '2040-01-01'",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM events WHERE id > 5 AND NULL ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM events WHERE id > 5 OR NULL ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id FROM events WHERE COALESCE(id > 5 AND NULL, FALSE) OR (note IS NULL AND (NULL OR id < 4)) ORDER BY id",
        ),
        ordered(
            "filters decided without a scan",
            "SELECT id, id > 5 AND NULL, id > 5 OR NULL, NOT (id > 5 AND NULL) FROM events WHERE NOT (id > 5 AND NULL) ORDER BY id",
        ),
        // STRCMP over a date or time column where MySQL compares the text it prints as.
        ordered(
            "dates compared as text",
            "SELECT id, STRCMP(placed_at, '2024-06-15 18:00:00'), STRCMP('2024-06-15 18:00:00', placed_at), STRCMP(placed_at, '2024-06-15'), STRCMP(placed_at, placed_at), STRCMP(placed_at, '2024-06-15 18:00:00.000') FROM orders ORDER BY id",
        ),
        ordered(
            "dates compared as text",
            "SELECT o.id, STRCMP(o.placed_at, u.name), STRCMP(u.name, o.placed_at) FROM orders o JOIN users u ON u.id = o.user_id ORDER BY o.id",
        ),
        ordered(
            "dates compared as text",
            "SELECT id FROM orders WHERE STRCMP(placed_at, '2025-01-01 00:00:00') > 0 ORDER BY STRCMP(placed_at, '2025-03-01 08:00:00') DESC, id",
        ),
        ordered(
            "dates compared as text",
            "SELECT id, STRCMP(d, '2024-02-29'), STRCMP(d, dt), STRCMP(dt, d), STRCMP(ts, dt), STRCMP(ts, '2024-03-10 02:30:00'), STRCMP(d, d) FROM calendar_edges ORDER BY id",
        ),
        // A subquery with no FROM is one row, and an aggregate in it is
        // taken over that row: COUNT(*) is 1 whatever the query outside
        // reads.
        ordered(
            "aggregate in a subquery with no FROM",
            "SELECT id, (SELECT COUNT(*)), (SELECT MAX(7)), (SELECT SUM(2) + COUNT(*)) FROM users ORDER BY id",
        ),
        ordered(
            "aggregate in a subquery with no FROM",
            "SELECT id FROM users WHERE 1 = (SELECT COUNT(*)) ORDER BY id",
        ),
        ordered(
            "aggregate in a subquery with no FROM",
            "SELECT id FROM users WHERE (1, 7) = (SELECT COUNT(*), 7) ORDER BY id",
        ),
        ordered(
            "aggregate in a subquery with no FROM",
            "SELECT id FROM users WHERE (0, 7) = (SELECT COUNT(*), 7 FROM orders WHERE 1 = 0) ORDER BY id",
        ),
        ordered(
            "aggregate in a subquery with no FROM",
            "SELECT id FROM users WHERE (2, 7) = (SELECT COUNT(*), 7) ORDER BY id",
        ),
    ]
    .into_iter()
    .chain(diversify_cases())
    .chain(relational_edge_cases())
    .chain(format_locale_cases())
    .chain(written_form_cases())
    .chain(conversion_edge_cases())
    .chain(collation_report_cases())
    .chain(weight_string_cases())
    .chain(regex_fold_cases())
    .chain(wide_conversion_cases())
    .chain(weight_string_width_cases())
    .chain(weight_string_default_cases())
    .chain(engine_error_cases())
    .collect()
}

/// Statements that once ended in an engine error where `MySQL` answers.
#[allow(clippy::too_many_lines)]
fn engine_error_cases() -> Vec<OracleCase> {
    let ordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: true,
    };
    vec![
        // A DISTINCT aggregate grouped by its own argument merges one state
        // per group, and a merge reads the distinct keys back as values.
        ordered(
            "distinct aggregate grouped by its argument",
            "SELECT total, SUM(DISTINCT total), AVG(DISTINCT total), MIN(DISTINCT total), \
                    MAX(DISTINCT total), COUNT(DISTINCT total) \
             FROM orders GROUP BY total ORDER BY total",
        ),
        ordered(
            "distinct aggregate grouped by its argument",
            "SELECT SUM(DISTINCT total), AVG(DISTINCT total) FROM orders GROUP BY total \
             HAVING total IN (AVG(1), 1 + total, 12.5) ORDER BY 1",
        ),
        ordered(
            "distinct aggregate grouped by its argument",
            "SELECT status, MIN(DISTINCT status), MAX(DISTINCT status), SUM(DISTINCT total), \
                    AVG(DISTINCT total) \
             FROM orders GROUP BY status ORDER BY status",
        ),
        ordered(
            "distinct aggregate grouped by its argument",
            "SELECT MAX(DISTINCT tag), MIN(DISTINCT name), SUM(DISTINCT CONCAT(score, '.50')) \
             FROM events GROUP BY tag, name, score ORDER BY 2",
        ),
        // An integer argument past the 64-bit range clamps, wraps or
        // answers NULL as each function defines; none fails the statement.
        ordered(
            "integer arguments past the 64-bit range",
            "SELECT MAKETIME(CAST(-1 AS UNSIGNED), 0, 0), MAKETIME(18446744073709551615, 59, 59), \
                    MAKETIME(1e30, 0, 0), MAKETIME('99999999999999999999', 0, 0), \
                    MAKETIME('-99999999999999999999', 0, 0), MAKETIME(99999999999999999999.5, 0, 0), \
                    MAKETIME(1, 18446744073709551615, 0), MAKETIME(1, 1e30, 0), MAKETIME('1e30', 0, 0)",
        ),
        ordered(
            "integer arguments past the 64-bit range",
            "SELECT SEC_TO_TIME(CAST(-1 AS UNSIGNED)), SEC_TO_TIME('99999999999999999999999999999'), \
                    SEC_TO_TIME('-99999999999999999999999999999'), SEC_TO_TIME(1e300), \
                    SEC_TO_TIME(99999999999999999999999999999.5), SEC_TO_TIME(9223372036854775808), \
                    SEC_TO_TIME('1e30')",
        ),
        ordered(
            "integer arguments past the 64-bit range",
            "SELECT MAKEDATE(1, 8.381922e+307), MAKEDATE(18446744073709551615, 1), \
                    MAKEDATE(2024, 18446744073709551615), MAKEDATE(1e300, 1), \
                    MAKEDATE('99999999999999999999', 1), MAKEDATE(2024, '99999999999999999999'), \
                    MAKEDATE(99999999999999999999.5, 1), MAKEDATE('1e2', 5), MAKEDATE(2000, 1.5e0)",
        ),
        ordered(
            "integer arguments past the 64-bit range",
            "SELECT LPAD('a', -9223372036854775809, 'x'), LPAD('a', 18446744073709551616, 'x'), \
                    RPAD('a', -9223372036854775809, 'x'), RPAD('a', 18446744073709551616, 'x'), \
                    RPAD('abc', '99999999999999999999', 'x'), LPAD('abc', 1e30, 'x'), \
                    LPAD('abc', 2.5, 'x'), RPAD('abc', '1e1', 'x'), \
                    REPEAT('a', 18446744073709551616), REPEAT('a', -9223372036854775809), \
                    SPACE(18446744073709551616) IS NULL",
        ),
        ordered(
            "interval amounts past the 64-bit range",
            "SELECT TIMESTAMPADD(YEAR, 1.212208e+308, '1995-01-05 06:32:20.859724'), \
                    TIMESTAMPADD(QUARTER, 1.212208e+308, '1995-01-05 06:32:20.859724'), \
                    TIMESTAMPADD(MONTH, 1.212208e+308, '1995-01-05 06:32:20.859724'), \
                    TIMESTAMPADD(WEEK, 1.212208e+308, '1995-01-05 06:32:20.859724'), \
                    TIMESTAMPADD(SECOND, 1.212208e+308, '1995-01-05 06:32:20.859724'), \
                    TIMESTAMPADD(SECOND, 18446744073709551615, '1995-01-05'), \
                    TIMESTAMPADD(MONTH, 18446744073709551615, '1995-01-05'), \
                    TIMESTAMPADD(YEAR, 18446744073709551615, '1995-01-05'), \
                    TIMESTAMPADD(DAY, 18446744073709551615, '1995-01-05'), \
                    TIMESTAMPADD(DAY, 9223372036854775808, '1995-01-05'), \
                    TIMESTAMPADD(HOUR, 18446744073709551615, '1995-01-05'), \
                    TIMESTAMPADD(WEEK, 18446744073709551615, '1995-01-05'), \
                    TIMESTAMPADD(DAY, '99999999999999999999', '1995-01-05'), \
                    TIMESTAMPADD(WEEK, 1.5, '1995-01-05'), TIMESTAMPADD(QUARTER, '2', '1995-01-05')",
        ),
        ordered(
            "interval amounts past the 64-bit range",
            "SELECT DATE_ADD('1995-01-05', INTERVAL '9223372036854775808-02' DAY), \
                    DATE_ADD('1995-01-05', INTERVAL '9223372036854775808-02' WEEK), \
                    DATE_ADD('1995-01-05', INTERVAL '9223372036854775808-02' SECOND), \
                    DATE_ADD('1995-01-05', INTERVAL '9223372036854775808-02' MONTH), \
                    DATE_ADD('1995-01-05', INTERVAL '9223372036854775808-02' YEAR), \
                    DATE_ADD('1995-01-05', INTERVAL '9223372036854775808-02' HOUR), \
                    DATE_SUB('1995-01-05', INTERVAL '9223372036854775808' DAY), \
                    DATE_ADD('1995-01-05', INTERVAL '9223372036854775807' WEEK), \
                    DATE_ADD('1995-01-05', INTERVAL '18446744073709551616' DAY), \
                    DATE_ADD('1995-01-05', INTERVAL '-99999999999999999999' DAY), \
                    DATE_ADD('1995-01-05', INTERVAL 18446744073709551615 DAY), \
                    DATE_ADD('1995-01-05', INTERVAL 18446744073709551615 SECOND), \
                    DATE_ADD('1995-01-05', INTERVAL 1e30 SECOND), \
                    DATE_ADD('1995-01-05', INTERVAL 1e30 MONTH), \
                    DATE_ADD('1995-01-05', INTERVAL '1e30' DAY), \
                    ADDDATE('2024-06-20', REPEAT('1', 32)), ADDDATE('2024-06-20', 18446744073709551615)",
        ),
        ordered(
            "interval amounts past the 64-bit range",
            "SELECT id, DATE_ADD(placed_at, INTERVAL REPEAT(id, 24) DAY), \
                    DATE_ADD(placed_at, INTERVAL CONCAT(id, 'e9') DAY), \
                    DATE_SUB(placed_at, INTERVAL CONCAT('-', REPEAT('9', 15 + id)) HOUR), \
                    MAKETIME(REPEAT('7', 15 + id), 0, 0), MAKETIME(REPEAT('1', id + 2), id, 0) \
             FROM orders ORDER BY id",
        ),
        // FORMAT writes every digit of a number an integer of its units
        // cannot hold, and text past the double range as the largest double.
        ordered(
            "format numbers with more digits than a unit count holds",
            "SELECT FORMAT(1.5e300, 1), FORMAT(-1.5e30, 31), FORMAT(1e60, 2), FORMAT('1e400', 0), \
                    FORMAT('-1e400', 2), FORMAT(-1.7976931348623157E+307, 256), \
                    FORMAT(9.999999e37, 1, 'de_DE'), FORMAT(123456789e30, 3, 'en_IN'), \
                    FORMAT(CONCAT_WS(5445796E25, 5306463, 30837), -358821)",
        ),
        ordered(
            "format numbers with more digits than a unit count holds",
            "SELECT id, FORMAT(score * 1e40, 2), FORMAT(score * -1.5e250, 0, 'sv_SE') \
             FROM events ORDER BY id",
        ),
        // FORMAT reads its decimals as 32 bits and a quotient's hidden
        // digits.
        ordered(
            "format decimals past 32 bits and quotients",
            "SELECT id, FORMAT(total, 2147483648), FORMAT(total, 4294967298), \
                    FORMAT(total, -2147483649), FORMAT(total, 18446744073709551615), FORMAT(total, 9223372036854775809), \
                    FORMAT(total, '9007199254740993'), FORMAT(total, '2.7'), \
                    FORMAT(total, '18446744073709551617'), FORMAT(total, 9007199254740993 + 0.0), \
                    FORMAT(total / 3, 30), FORMAT(total / 7, 6), FORMAT(id / 3, 3) \
             FROM orders ORDER BY id",
        ),
        ordered(
            "format decimals past 32 bits and quotients",
            "SELECT status, FORMAT(AVG(total), 8), FORMAT(SUM(total) / 7, 9) \
             FROM orders GROUP BY status ORDER BY status",
        ),
        ordered(
            "extract a clock from text with an over-long year",
            "SELECT EXTRACT(MINUTE FROM '2001000001-01-01T'), EXTRACT(HOUR FROM '2001000001-01-01'), \
                    EXTRACT(HOUR_SECOND FROM '200100-01-01'), EXTRACT(DAY_MINUTE FROM '12345-01-01'), \
                    EXTRACT(MINUTE FROM '20016100-01-01')",
        ),
        // A list that opens with a subquery is a list, not that subquery.
        ordered(
            "in list opening with a subquery",
            "SELECT id, id IN ((SELECT 1), 3), id NOT IN ((SELECT MAX(id) FROM users), 2), \
                    id IN ((SELECT NULL), 2), id IN ((SELECT 2), (SELECT 3)), \
                    status IN ((SELECT MIN(status) FROM orders), 'x'), \
                    id IN ((SELECT 1) + 1, 7), id IN (((SELECT 1)), 2), \
                    (id, 1) IN (((SELECT 1), 1), (2, 2)), \
                    (id, 1) NOT IN (((SELECT MIN(id) FROM users), (SELECT 1)), (2, 1)), \
                    (id, NULL) IN (((SELECT 7), 4), (ASCII('p'), 4), (3, 7)), \
                    id IN ((SELECT 1) + 1), id NOT IN (((SELECT 1) * 2)), \
                    (id, user_id) IN ((SELECT id, user_id FROM orders p WHERE p.id = 1) \
                                      UNION SELECT id, user_id FROM orders q WHERE q.id = 2), \
                    (id, user_id) IN ((SELECT id, user_id FROM orders p) \
                                      EXCEPT SELECT id, user_id FROM orders q WHERE q.id > 1), \
                    id IN ((SELECT id FROM orders p WHERE p.id < 3) ORDER BY id, id) \
             FROM orders WHERE id IN ((SELECT MIN(p.id) FROM orders p WHERE p.user_id = orders.user_id), \
                                      2, 3) ORDER BY id",
        ),
        // Text written with an exponent casts to DECIMAL with the point
        // moved; an exponent too large to apply answers the top of the type.
        ordered(
            "cast text with an exponent to decimal",
            "SELECT CAST('1.00000001335143196001808973960578441619873046875E-10' AS DECIMAL(30,15)), \
                    CAST('0e111111111' AS DECIMAL(38,0)), CAST('0e1111111111' AS DECIMAL(38,0)), \
                    CAST('.00000000000000000000000000000000000001e111111111111111111111' \
                         AS DECIMAL(38,0)), \
                    CAST('1.5E-10' AS DECIMAL(30,15)), CAST('1e-40' AS DECIMAL(30,15)), \
                    CAST('-1.25e-3' AS DECIMAL(10,4)), CAST('1e99999999999' AS DECIMAL(10,2)), \
                    CAST('-1e99999999999' AS DECIMAL(10,2)), CAST('1e-99999999999' AS DECIMAL(10,2)), \
                    CAST('12e2' AS DECIMAL(10,2)), CAST('0.0e400' AS DECIMAL(10,2)), \
                    CAST('1e82' AS DECIMAL(65,0)), CAST('-1e82' AS DECIMAL(65,0)), \
                    CAST('1e64' AS DECIMAL(65,0)), CAST('1e-82' AS DECIMAL(65,30)), \
                    CAST('123456789e-5' AS DECIMAL(20,10)), CAST('5e-1' AS DECIMAL(10,0)), \
                    CAST('-5e-1' AS DECIMAL(10,0)), CAST('4.9e-1' AS DECIMAL(10,0)), \
                    CAST('0e2147483647' AS DECIMAL(10,2)), CAST('1e1073741823' AS DECIMAL(10,2)), \
                    CAST('1e1073741824' AS DECIMAL(10,2)), CAST('-3e2x' AS DECIMAL(10,2)), \
                    CAST(' +7.5e+1 ' AS DECIMAL(10,2)), CAST('1e' AS DECIMAL(10,2))",
        ),
        ordered(
            "cast text with an exponent to decimal",
            "SELECT id, CAST(CONCAT(score, 'e-3') AS DECIMAL(12,4)), \
                    CAST(CONCAT('-', score, '.5E', id) AS DECIMAL(20,1)) \
             FROM events ORDER BY id",
        ),
        // A double truncated left of the point divides by the power of ten
        // and multiplies it back, so the last digit is the double's own.
        ordered(
            "truncate doubles at the ends of their range",
            "SELECT TRUNCATE(1.7e308, -12), TRUNCATE(1.79e308, -12), TRUNCATE(1.797e308, -12), \
                    TRUNCATE(1.7976931348623157E+308, -1), TRUNCATE(1.7976931348623157E+308, -300), \
                    TRUNCATE(1.7976931348623157E+308, 2), TRUNCATE(1.5e300, -308), \
                    TRUNCATE(1.5e300, -309), TRUNCATE(1.5e300, -31), TRUNCATE(123.456e0, 400), \
                    TRUNCATE(-98765.4321e0, -3), TRUNCATE(1e22, 31), TRUNCATE(5e-324, 320), \
                    TRUNCATE(2.5e15, -15), TRUNCATE(9.87e20, -19)",
        ),
        // Bytes cast to an integer read as the text they spell, past the
        // 64-bit range included.
        ordered(
            "cast binary strings to integers past the 64-bit range",
            "SELECT CAST(_binary '18446744073709551615' AS SIGNED), \
                    CAST(_binary '9223372036854775808' AS SIGNED), \
                    CAST(_binary '-9223372036854775809' AS SIGNED), \
                    CAST(_binary '99999999999999999999999' AS UNSIGNED), \
                    CAST(_binary '-1' AS UNSIGNED), CAST(_binary '12345678901234567890.7' AS SIGNED), \
                    CAST(_binary ' 12x' AS SIGNED), CAST(_binary '-12.7' AS SIGNED), \
                    CAST(_binary '3.9' AS UNSIGNED), CAST(BINARY '77' AS SIGNED)",
        ),
        ordered(
            "cast binary strings to integers past the 64-bit range",
            "SELECT id, CAST(CAST(CONCAT(REPEAT('9', 18), id) AS BINARY) AS SIGNED), \
                    CAST(CAST(CONCAT('-', id) AS BINARY) AS UNSIGNED), \
                    CAST(CAST(CONCAT(id, '.9') AS BINARY) AS UNSIGNED) \
             FROM events ORDER BY id",
        ),
        // JSON_VALUE over a path that can reach several values answers the
        // one it reaches, and NULL when it reaches none or more than one.
        ordered(
            "json_value over paths that reach several values",
            "SELECT JSON_VALUE('[{\"k\": 1},\"bar\"]', '$[*][0]'), JSON_VALUE('[\"k\"]', '$**[0]'), \
                    JSON_VALUE('{\"a\":[1,2]}', '$.a[*]'), JSON_VALUE('{\"a\":[1]}', '$.a[*]'), \
                    JSON_VALUE('[[10,20],[30,40]]', '$[0 to 1][0]'), \
                    JSON_VALUE('[[10,20]]', '$[0 to 1][0]'), JSON_VALUE('[[10,20]]', '$[*][5]'), \
                    JSON_VALUE('{\"a\":{\"b\":7},\"c\":{\"b\":8}}', '$**.b'), \
                    JSON_VALUE('{\"a\":{\"b\":7}}', '$**.b'), JSON_VALUE('{\"a\":{\"b\":7}}', '$.*'), \
                    JSON_VALUE('[1,2,3]', '$[1 to 2]'), JSON_VALUE('[1,2,3]', '$[1 to 1]'), \
                    JSON_VALUE('[[5]]', '$[*][0]' RETURNING SIGNED), \
                    JSON_VALUE('[[{\"x\":1}]]', '$[*][0]')",
        ),
        ordered(
            "json_value over paths that reach several values",
            "SELECT id, JSON_VALUE(JSON_ARRAY(JSON_ARRAY(id, status)), '$[*][1]'), \
                    JSON_VALUE(JSON_ARRAY(id, total), '$[*]'), \
                    JSON_VALUE(JSON_OBJECT('a', JSON_OBJECT('n', id)), '$**.n') \
             FROM orders ORDER BY id",
        ),
        // Patterns whose match depends on an earlier capture or on text
        // they do not consume run on the backtracking matcher.
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_LIKE('abcabc','(abc)\\\\1'), \
                    REGEXP_LIKE('x','(a)|\\\\1'), \
                    REGEXP_LIKE('aaaaaaaaaa','^(a\\\\1?){4}$')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_LIKE('aaaaaaaaa','^(a\\\\1?){4}$'), \
                    REGEXP_LIKE('abad','a(?!b).'), \
                    REGEXP_LIKE('cb','(?<=a)b')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_LIKE('dbcb','(?<![cd])b'), \
                    REGEXP_LIKE('aaab','(?>a+)b'), \
                    REGEXP_LIKE('abc','a(?>bc|b)c')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_LIKE('aaac','^a(?#three){3}c'), \
                    REGEXP_LIKE('aaa','a++a'), \
                    REGEXP_LIKE('aaXbX','\\\\GX.*X')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_LIKE('a0-za','^a[\\\\d-z]+$'), \
                    REGEXP_LIKE('aa','(a)\\\\g1'), \
                    REGEXP_LIKE('Oo','(?i)^(o)(?!.*\\\\1)')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_LIKE('abc', 'a(?=b)(?!c)')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_REPLACE('a5b ab a5b','(?<=a)5*(?=b)','x'), \
                    REGEXP_REPLACE('aaaa','(?<=.)a(?=.)','b'), \
                    REGEXP_INSTR('aaaa','(?<=a)a')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_INSTR('a_kollision', 'o([lm])\\\\1'), \
                    REGEXP_SUBSTR('xx abab yy', '(ab)\\\\1'), \
                    REGEXP_REPLACE('aXbXc', '(?<=X)(.)', '[$1]')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_REPLACE('abcabc', '(b)(?=c)', '<$1>', 1, 2), \
                    REGEXP_INSTR('one two two three', '\\\\b(\\\\w+) \\\\1\\\\b', 1, 1, 1), \
                    REGEXP_SUBSTR('foo.bar.baz', '(?<=\\\\.)[a-z]+(?=\\\\.)')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_REPLACE('2024-01-05', '(\\\\d+)-(\\\\d+)-(\\\\d+)(?!\\\\d)', '$3/$2/$1'), \
                    REGEXP_SUBSTR('aaa bbb', '(.)\\\\1\\\\1', 2), \
                    REGEXP_LIKE('a\\nxb\\n','(?m)(?!\\\\A)x')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT REGEXP_SUBSTR('a\\nb', '(?<=\\\\n)b$')",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT id, \
                    REGEXP_REPLACE(name, '(?<=-)0(?=\\\\d)', ''), \
                    REGEXP_LIKE(tag, '(?i)^(.).*\\\\1$') \
            FROM events ORDER BY id",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT id, \
                    REGEXP_SUBSTR(name, '(e)v\\\\1'), \
                    REGEXP_INSTR(name, '(\\\\d)(?!\\\\1)\\\\d') \
            FROM events ORDER BY id",
        ),
        ordered(
            "regex back-references, assertions and atomic groups",
            "SELECT id, \
                    REGEXP_REPLACE(label, '(?<!^)(?=[A-Z])', '_') \
            FROM events ORDER BY id",
        ),
        // An unsigned constant negates exactly past the signed range; an
        // unsigned value negates from its own range.
        ordered(
            "negated unsigned values",
            "SELECT -~1, -~0, -(~1), -~-1, -~18446744073709551615, -CAST(5 AS UNSIGNED), \
                    -CAST(18446744073709551615 AS UNSIGNED), -(1 << 63), -BIT_COUNT(7), \
                    -(5 | 2), -(~0 >> 1), -((~0 >> 1) + 1), -((~0 >> 1) + 2), \
                    -(-9223372036854775808), --9223372036854775808, ---9223372036854775808",
        ),
        ordered(
            "negated unsigned values",
            "SELECT id, -(u >> 1), -(u & 255), -BIT_COUNT(u) FROM bounds ORDER BY id",
        ),
        // A date or a time negates as the number it reads as.
        ordered(
            "negated dates and times",
            "SELECT -DATE '2024-03-05', -TIME '12:34:56', -TIMESTAMP '2024-03-05 12:34:56', \
                    -TIME '-01:02:03.5', -TIMESTAMP '2024-03-05 12:34:56.123456', \
                    -TIME '10:00:00' * 2, -(-TIME '10:00:00'), ABS(-DATE '2024-03-05'), \
                    -DATE '2024-03-05' + 1",
        ),
        ordered(
            "negated dates and times",
            "SELECT id, -day, -dt0, -dt3, -dt6, -clock, -day + 1 FROM bounds ORDER BY id",
        ),
        ordered(
            "negated dates and times",
            "SELECT id, -placed_at, -DATE(placed_at), -TIME(placed_at) FROM orders \
             WHERE -placed_at < -20200101000000 ORDER BY id",
        ),
        // A remainder is as signed as its dividend, whatever divides it.
        ordered(
            "remainder of a signed dividend by an unsigned divisor",
            "SELECT -255 % CAST(7 AS UNSIGNED), MOD(-255, CAST(7 AS UNSIGNED)), \
                    -255 MOD CAST(7 AS UNSIGNED), CAST(255 AS UNSIGNED) % -7, \
                    -9223372036854775808 % CAST(18446744073709551615 AS UNSIGNED), \
                    CAST(18446744073709551615 AS UNSIGNED) % -9223372036854775808, \
                    -1 % CAST(18446744073709551615 AS UNSIGNED), -7 % CAST(0 AS UNSIGNED), \
                    -9223372036854775808 % CAST(9223372036854775808 AS UNSIGNED), \
                    -9223372036854775808 % CAST(9223372036854775809 AS UNSIGNED), \
                    -9223372036854775808 MOD -1, -9223372036854775808 % -1, MOD(-7, -1)",
        ),
        ordered(
            "remainder of a signed dividend by an unsigned divisor",
            "SELECT id, n % u, MOD(n, u), n MOD u, u % n, MOD(u, n), id % u, \
                    n % CAST(id AS UNSIGNED) FROM bounds ORDER BY id",
        ),
        ordered(
            "remainder of a signed dividend by an unsigned divisor",
            "SELECT id FROM bounds WHERE n % u < 0 ORDER BY id",
        ),
        // A TIME literal rounds to microseconds and stays inside the range.
        ordered(
            "time literals at the ends of the range",
            "SELECT TIME '838:59:59', TIME '-838:59:59.0000004', TIME '838:59:59.00000040', \
                    TIME '838:59:58.9999995', TIME '837:59:59.9999995', TIME '34 22:59:59', \
                    TIME '8385959', TIME '-838:59:59.000000'",
        ),
        // A stored or literal double read as an integer stops at the end of
        // the range; a computed one inside the range reads as it rounds.
        ordered(
            "computed doubles read as integers",
            "SELECT MAKETIME(1e30, 0, 0), MAKETIME(-9.2e18, 0, 0), MAKETIME(-(1e18), 0, 0), \
                    RPAD('a', -(2.5e0), 'x'), REPEAT('a', -1e10), LPAD('abc', 2e0 + 3e0, 'x'), \
                    CAST(-1.5e0 AS SIGNED), CAST(2.5e0 * 3 AS SIGNED), LEFT('abcdef', 1.5e0 * 2), \
                    SEC_TO_TIME(-1e30), CAST(1e30 AS SIGNED)",
        ),
        ordered(
            "computed doubles read as integers",
            "SELECT id, MAKETIME(-approx, 0, 0), LEFT('abcdefgh', approx * 2), \
                    CAST(-approx AS SIGNED) FROM bounds WHERE ABS(approx) < 100 ORDER BY id",
        ),
        // A literal matches across a case folding of more than one
        // character on the backtracking matcher as on the automaton, and a
        // back-reference repeats its capture across one.
        ordered(
            "regex case folding beside look-around and back-references",
            "SELECT REGEXP_LIKE('STRASSE', '(?=s)straße'), REGEXP_LIKE('Straße', '(?=s)strasse'), \
                    REGEXP_LIKE('Straße', 'stra(?!x)sse')",
        ),
        ordered(
            "regex case folding beside look-around and back-references",
            "SELECT REGEXP_LIKE('ssß', '(ss)\\\\1'), REGEXP_LIKE('ßss', '(ß)\\\\1'), \
                    REGEXP_SUBSTR('aßa', '(a)ss\\\\1')",
        ),
        ordered(
            "regex case folding beside look-around and back-references",
            "SELECT REGEXP_LIKE('ß', '(?=.)s{2}'), REGEXP_LIKE('ss', '(?=.)[ß]'), \
                    REGEXP_LIKE('Straße', '(?=s)strasse', 'c')",
        ),
        ordered(
            "regex case folding beside look-around and back-references",
            "SELECT REGEXP_REPLACE('Straße STRASSE', '(?<= )strasse|stra(?=ß)', '_'), \
                    REGEXP_INSTR('xxß', '(?!x)ss'), REGEXP_REPLACE('ßass', '(?=.)ss', '[$0]')",
        ),
        // A counted repetition is a loop that counts, so its count costs
        // nothing to compile; a count past 16,777,215 is refused.
        ordered(
            "regex counted repetition",
            "SELECT REGEXP_LIKE('a', '(?=a)a{1,100000}'), REGEXP_LIKE('a', '(?=a)(?:a|b){0,50000}'), \
                    REGEXP_LIKE('aaaaaaa', '(?=a)(?:a{3,5}){2,}$')",
        ),
        ordered(
            "regex counted repetition",
            "SELECT REGEXP_LIKE('a', '(?:a{1000}){1000}'), REGEXP_LIKE('a', '(a){70000}'), \
                    REGEXP_LIKE('a', 'a{16777215}')",
        ),
        ordered(
            "regex counted repetition",
            "SELECT id, REGEXP_LIKE(name, '(?=e)(?:[a-z]{2,3}){2}-\\\\d{1,50000}$'), \
                    REGEXP_SUBSTR(name, '(?<=-)\\\\d{2,1000}') FROM events ORDER BY id",
        ),
        // A loop over a character or a fixed run of them reads a long text
        // without a saved alternative for every turn.
        ordered(
            "regex loops over long subjects",
            "SELECT REGEXP_LIKE(REPEAT('a', 5000), '(?=a)a+'), \
                    REGEXP_LIKE(REPEAT('a', 100000), '(?=a)a+'), \
                    REGEXP_LIKE(REPEAT('a', 5000), '(?=a)(?:a)+$', 'c')",
        ),
        ordered(
            "regex loops over long subjects",
            "SELECT REGEXP_LIKE(REPEAT('ab', 50000), '(?=a)(?:ab)+$')",
        ),
        ordered(
            "regex loops over long subjects",
            "SELECT REGEXP_LIKE(REPEAT('ab', 50000), '(?=a)(?:a|b)+$')",
        ),
        ordered(
            "regex loops over long subjects",
            "SELECT REGEXP_INSTR(CONCAT(REPEAT('ab', 30000), 'c'), '(?<=b)c'), \
                    LENGTH(REGEXP_SUBSTR(REPEAT('ab', 20000), '(?=a)(?:ab){2,}'))",
        ),
        ordered(
            "regex loops over long subjects",
            "SELECT REGEXP_LIKE(REPEAT('abc', 100000), '(?=a)[a-c]+$')",
        ),
        ordered(
            "regex loops over long subjects",
            "SELECT REGEXP_LIKE(REPEAT('abc', 100000), '(?=a).*c$')",
        ),
        // A search that fails after backtracking less often than the limit
        // answers; the same search over a longer text is in the rejects.
        ordered(
            "regex searches inside the backtracking limit",
            "SELECT REGEXP_LIKE(REPEAT('x', 700), '(?=x)x+y'), \
                    REGEXP_LIKE(REPEAT('x', 60), '^(?=x)x*x*x*y'), \
                    REGEXP_LIKE(REPEAT('x', 12), '^(?=x)(x+x+)+y')",
        ),
        // A back-reference without regard to case compares case foldings:
        // a final sigma repeats a sigma, and `İ` does not repeat `i`.
        ordered(
            "regex back-references compare case foldings",
            "SELECT REGEXP_LIKE('σς', '(σ)\\\\1'), REGEXP_LIKE('ςσ', '(ς)\\\\1'), \
                    REGEXP_LIKE('Σς', '(σ)\\\\1')",
        ),
        ordered(
            "regex back-references compare case foldings",
            "SELECT REGEXP_LIKE('σς', '(σ)\\\\1', 'c'), REGEXP_LIKE('ǅǆ', '(ǆ)\\\\1'), \
                    REGEXP_LIKE('ſs', '(s)\\\\1')",
        ),
        ordered(
            "regex back-references compare case foldings",
            "SELECT REGEXP_LIKE('ŉʼn', '(ŉ)\\\\1'), REGEXP_LIKE('İi', '(i)\\\\1'), \
                    REGEXP_LIKE('iİ', '(i)\\\\1')",
        ),
        // A run of literals folds across several characters wherever it is
        // written - in a group, after a flag, beside a comment - and
        // whichever matcher the rest of the pattern is run by.
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_LIKE('straße', '(?:ss)e'), REGEXP_LIKE('straße', 'sse'), \
                    REGEXP_LIKE('straße', '(ss)e'), REGEXP_LIKE('straße', 'stra(?:ss|x)e')",
        ),
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_LIKE('STRASSE', '(?:ß)e'), REGEXP_LIKE('STRASSE', '(ß)e'), \
                    REGEXP_LIKE('straße', 's(?:s)e'), REGEXP_LIKE('straße', '(?:s)(?:s)e')",
        ),
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_LIKE('straße', '(?i)sse'), REGEXP_LIKE('straße', '(?i:ss)e'), \
                    REGEXP_LIKE('straße', '(?-i)sse')",
        ),
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_LIKE('straße', '(?i)sse', 'c'), REGEXP_LIKE('straße', 'ss?e'), \
                    REGEXP_LIKE('straße', 's{2}e'), REGEXP_LIKE('straße', '(?:ss)+e')",
        ),
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_LIKE('straße', 'a(?:ss|tt)e'), REGEXP_LIKE('STRASSE', 'a(?:ß|tt)e'), \
                    REGEXP_LIKE('ﬁn', '(?:fi)n'), REGEXP_LIKE('FIN', '(?:ﬁ)n')",
        ),
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_LIKE('straße', '(?m)sse'), REGEXP_LIKE('straße', '(?s:ss)e'), \
                    REGEXP_LIKE('straße', '(?x) s s e')",
        ),
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_LIKE('straße', 'S(?#c)Se'), REGEXP_LIKE('straße', '(?=s)(?:ss)e'), \
                    REGEXP_SUBSTR('xstraßex', '(?:ss)e')",
        ),
        ordered(
            "regex literal runs fold in any syntax",
            "SELECT REGEXP_REPLACE('straße', '(ss)', '[$1]'), REGEXP_INSTR('straße', '(?:ss)'), \
                    REGEXP_SUBSTR('STRASSE', '(?:ß)')",
        ),
    ]
}

/// Conversions an operator applies to an operand before it works: a
/// fraction entering a bit operation, a TIME beside a DATE, a replacement
/// string's escapes, and the JSON functions' reading of NULL and numbers.
#[allow(clippy::too_many_lines)]
fn conversion_edge_cases() -> Vec<OracleCase> {
    let ordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: true,
    };
    vec![
        ordered(
            "fractional bit operands",
            "SELECT 18446744073709551615.0 ^ 1, 18446744073709551615 & 18446744073709551615.0, 0 | 18446744073709551615.0, ~18446744073709551615.0, BIT_COUNT(18446744073709551615.0)",
        ),
        ordered(
            "fractional bit operands",
            "SELECT CAST(CAST(18446744073709551615 AS UNSIGNED) AS DECIMAL(32)) << 0, 1.5 | 0, 2.5 | 0, -1.5 | 0, -9999999999999999999999.0 | 0, 3.7 >> 1, 1 << 2.5, BIT_COUNT(-1.0), ~1.5",
        ),
        ordered(
            "fractional bit operands",
            "SELECT 1.8446744073709552e19 | 0, 1e30 | 0, ~1e30, 2.5e0 | 0, 3.5e0 | 0, -2.5e0 | 0, '18446744073709551615' | 0",
        ),
        ordered(
            "fractional bit operands",
            "SELECT id, whole | 0, whole & 255, whole ^ 1, ~whole, frac | 0, frac << 1, BIT_COUNT(frac), approx | 0, ~approx, BIT_COUNT(approx) FROM bounds ORDER BY id",
        ),
        ordered(
            "fractional bit operands",
            "SELECT id FROM bounds WHERE whole | 0 = 9223372036854775807 OR frac & 3 = 2 ORDER BY id",
        ),
        ordered(
            "regexp replacement escapes",
            r"SELECT REGEXP_REPLACE('Ada Byron', '(.*) (.*)', '\\2, \\1 \\2'), REGEXP_REPLACE('abc', 'b', '\\\\'), REGEXP_REPLACE('abc', '(b)', '[$1]'), REGEXP_REPLACE('abc', '(b)', '\\$1')",
        ),
        ordered(
            "regexp replacement escapes",
            r"SELECT REGEXP_REPLACE('abc', '(b)', '[$10]'), REGEXP_REPLACE('abc', '(?<n>b)', '[${n}]'), REGEXP_REPLACE('abc', '(b)(c)?', '[$2]'), REGEXP_REPLACE('abc', '(b)', '\\u0041\\n'), REGEXP_REPLACE('abc', '(b)', 'x\\'), REGEXP_REPLACE('abc', 'x', '$'), REGEXP_REPLACE('abc', '(b)', '[$0]')",
        ),
        ordered(
            "regexp replacement escapes",
            r"SELECT id, REGEXP_REPLACE(name, '^(.)(.*)$', '\\2-$1'), REGEXP_REPLACE(name, '(?<head>.)', '${head}\\.', 1, 1) FROM users ORDER BY id",
        ),
        ordered(
            "json null and numbers",
            r#"SELECT JSON_VALUE('{"n": null}', '$.n'), 1 + JSON_VALUE('{"n": null}', '$.n'), JSON_VALUE('{"n": null}', '$.n') IS NULL, JSON_VALUE('{"n": "null"}', '$.n'), JSON_VALUE('{"n": [null]}', '$.n')"#,
        ),
        ordered(
            "json null and numbers",
            r#"SELECT JSON_MERGE_PATCH(NULL, '[1,2,3]'), JSON_MERGE_PATCH('{"a":"b"}', NULL, '[1,2,3]', '{"c":null,"d":"e"}'), JSON_MERGE_PATCH(NULL, '{"a":1}'), JSON_MERGE_PATCH('{"a":1}', NULL), JSON_MERGE_PATCH(NULL, '[1]', '{"a":1}'), JSON_MERGE_PATCH(NULL, NULL), JSON_MERGE_PATCH('1', NULL, '2')"#,
        ),
        ordered(
            "json null and numbers",
            "SELECT id, JSON_MERGE_PATCH(meta, NULL, '[1]'), JSON_MERGE_PATCH(NULL, meta), JSON_MERGE_PATCH(NULL, '7', meta) FROM orders ORDER BY id",
        ),
        ordered(
            "json null and numbers",
            r#"SELECT JSON_SEARCH('{"c":["hand","foot"]}', 'all', 'foot'), JSON_SEARCH('{"c":["foot","foot"]}', 'all', 'foot'), JSON_SEARCH('{"": "a"}', 'one', 'a'), JSON_SEARCH('{"a b": "a"}', 'one', 'a'), JSON_SEARCH('{"c":["hand","foot"]}', 'all', 'f%'), JSON_SEARCH('{"c":["hand","foot"]}', 'all', 'x')"#,
        ),
        ordered(
            "json null and numbers",
            r#"SELECT JSON_CONTAINS('10.0', '10', '$'), JSON_CONTAINS('[10.0]', '10'), JSON_CONTAINS('10', '10.0'), JSON_CONTAINS('{"a":1.0}', '{"a":1}'), JSON_CONTAINS('[1, 2.5]', '2.50'), JSON_CONTAINS('1', '"1"'), JSON_CONTAINS('[1, 2]', '3.0')"#,
        ),
        ordered(
            "json null and numbers",
            "SELECT JSON_ARRAY(1, 'text', FALSE, NULL, TRUE), JSON_OBJECT('k', TRUE, 'f', FALSE), JSON_OBJECT('k', COALESCE(TRUE, FALSE)), JSON_ARRAY(1 = 1, NOT TRUE, TRUE AND FALSE)",
        ),
        ordered(
            "json null and numbers",
            "SELECT JSON_ARRAY(1 = 1, 1 <=> 1, 1 IN (1), 1 BETWEEN 0 AND 2, 'a' LIKE 'a', 1 IS NULL, NOT 1, 1 AND 1, 1 OR 0, 1 XOR 1, IF(1, TRUE, FALSE), 1 = NULL, IFNULL(TRUE, 1), CASE WHEN 1 THEN TRUE END, COALESCE(1 = 1), TRUE + 0)",
        ),
        ordered(
            "json null and numbers",
            "SELECT id, JSON_ARRAY(score > 10, note IS NULL, score IN (1, 2)), JSON_OBJECT('big', score > 10, 'none', note IS NULL) FROM events ORDER BY id",
        ),
        ordered(
            "json null and numbers",
            r#"SELECT JSON_EXTRACT('[1]', '$**[0]'), JSON_EXTRACT('[1]', '$**[0][0]'), JSON_EXTRACT('[[1]]', '$**[0]'), JSON_EXTRACT('{"a":[1,2]}', '$**[0]'), JSON_EXTRACT('[1]', '$[0]', '$[0]'), JSON_EXTRACT('{"a":{"b":1}}', '$**.b', '$**.b')"#,
        ),
        ordered(
            "json null and numbers",
            r#"SELECT JSON_EXTRACT('{"":7}', '$.""'), JSON_EXTRACT('{"a b":1}', '$."a b"'), JSON_EXTRACT('{"a":{"":{"b":2}}}', '$.a."".b')"#,
        ),
        ordered(
            "rollup over every column",
            "SELECT * FROM (SELECT * FROM users GROUP BY id, name WITH ROLLUP) x ORDER BY id, name",
        ),
        ordered(
            "rollup over every column",
            "SELECT (SELECT COUNT(*) FROM (SELECT users.* FROM users GROUP BY id, name WITH ROLLUP) x WHERE x.name IS NULL), (SELECT COUNT(*) FROM (SELECT *, COUNT(*) AS c FROM users u GROUP BY id, name WITH ROLLUP) y WHERE y.id IS NULL)",
        ),
        ordered(
            "time beside a date",
            "SELECT id, clock = TIMESTAMP'2001-01-01 00:00:00', clock < TIMESTAMP'2001-01-01 00:00:01', clock <=> DATE'2001-01-01', clock IN (TIMESTAMP'2001-01-01 00:00:00'), clock IN (TIMESTAMP'2001-01-01 00:00:00', TIMESTAMP'2001-01-01 00:00:00'), clock BETWEEN TIMESTAMP'2001-01-01 00:00:00' AND TIMESTAMP'2001-01-01 00:00:01' FROM bounds ORDER BY id",
        ),
        ordered(
            "time beside a date",
            "SELECT TIME'10:20:30' IN (102030, TIME'10:20:31', TIMESTAMP'2001-01-01 10:20:32'), TIME'10:20:30' IN (TIME'10:20:31', TIMESTAMP'2001-01-01 10:20:30')",
        ),
        ordered(
            "convert_tz as a datetime",
            "SELECT CONVERT_TZ('2001-03-21','+00:00','+01:00'), CONVERT_TZ('2001-03-21','+00:00','+01:00') + 0, CONVERT_TZ('2001-03-21','+00:00','+01:00') MOD 4, CONVERT_TZ('2001-03-21 10:00:00.5','+00:00','+01:00'), CONVERT_TZ(20010321101112,'+00:00','+01:00'), CONVERT_TZ(20010321101112.5,'+00:00','+01:00')",
        ),
        ordered(
            "convert_tz as a datetime",
            "SELECT id, CONVERT_TZ(dt0,'+00:00','+01:00'), CONVERT_TZ(dt3,'+00:00','+01:00') + 0, CONVERT_TZ(day,'+00:00','+01:00'), ROUND(CONVERT_TZ(dt3,'+00:00','+01:00')), LENGTH(CONVERT_TZ(dt0,'+00:00','+01:00')) FROM bounds ORDER BY id",
        ),
        ordered(
            "temporal arguments of numeric functions",
            "SELECT id, ROUND(dt0), ROUND(dt3), ROUND(dt3, 1), CEIL(dt3), FLOOR(dt3), ROUND(day), ROUND(clock), SIGN(clock), CEIL(day), ROUND(dt0, -2) FROM bounds ORDER BY id",
        ),
        ordered(
            "temporal arguments of numeric functions",
            "SELECT ROUND(TIMESTAMP'2001-01-01 10:20:30.5'), ROUND(DATE'2001-01-01'), ROUND(TIME'10:20:30.5'), ROUND(GREATEST('1', CAST('2020-12-12' AS DATE))), SQRT(DATE'2001-01-01'), ROUND(TIME'10:20:30.5', 1), TRUNCATE(TIME'10:20:30.999', 2)",
        ),
        ordered(
            "mixed conditional and extremum types",
            "SELECT id, IF(id > 4, dt0, 1), IFNULL(day, 1.5), COALESCE(dt3, n), CASE WHEN id < 3 THEN clock ELSE 2 END, IF(id > 4, 1, day) FROM bounds ORDER BY id",
        ),
        ordered(
            "mixed conditional and extremum types",
            "SELECT id, LEAST(dt0, day), GREATEST(dt3, day), GREATEST(dt6, dt0), GREATEST(n, day), GREATEST(txt, day), GREATEST(20240101, day), GREATEST('2024-06-01 10:00:00', dt0), GREATEST(clock, day) >= day FROM bounds ORDER BY id",
        ),
        ordered(
            "a cte named like a table",
            "WITH RECURSIVE users AS (SELECT id FROM events WHERE id = 3 UNION SELECT e.id FROM users, events e WHERE users.id + 1 = e.id AND e.id < 9) SELECT * FROM users ORDER BY id",
        ),
        ordered(
            "a cte named like a table",
            "WITH RECURSIVE users AS (SELECT id FROM events WHERE id = 3) SELECT COUNT(*) FROM users",
        ),
        ordered(
            "json null and numbers",
            "SELECT id, JSON_ARRAYAGG(score > 10), JSON_OBJECTAGG(name, note IS NULL), JSON_ARRAYAGG(TRUE), JSON_OBJECTAGG(name, FALSE) FROM events GROUP BY id ORDER BY id",
        ),
        ordered(
            "text beside a calendar value",
            "SELECT id FROM bounds WHERE CONCAT('2024-02-28 23:59:59.9999999', LEFT(txt, 0)) = day OR CONCAT('2024-03-30 23:59:59.9999999', LEFT(txt, 0)) = dt0 ORDER BY id",
        ),
        ordered(
            "text beside a calendar value",
            "SELECT id, CONCAT('2024-03-31 10:00:00', LEFT(txt, 0)) = day, CONCAT('2024-03-31 10:00:00', LEFT(txt, 0)) = dt0, CONCAT('2024-03-31 10:00:00', LEFT(txt, 0)) = DATE'2024-03-31', CONCAT('2024-03-31', LEFT(txt, 0)) < day FROM bounds ORDER BY id",
        ),
        ordered(
            "fractional numbers as dates and times",
            "SELECT CAST(20001231235959.9999999 AS DATE), CAST(20001231235959.9999999 AS TIME), CAST(20001231235959.9999999 AS TIME(6)), HOUR(20001231235959.9999999), MINUTE(20001231235959.9999999), SECOND(20001231235959.9999999), TIME_TO_SEC(20001231235959.9999999), CAST(20001231235959.9999994 AS DATE), HOUR(235959.9999999), CAST(20001231235959.5 AS DATE)",
        ),
        ordered(
            "computed text beside a calendar column",
            "SELECT id FROM bounds WHERE day >= CONCAT('2024-03-31', ' 00:00:01') ORDER BY id",
        ),
        ordered(
            "computed text beside a calendar column",
            "SELECT id, day = CONCAT('2024-02-29', ' 00:00:00'), day = CONCAT('2024-02-29', ' 12:00:00'), day < CONCAT('2024-3-31', ''), dt3 = CONCAT('2024-02-29 00:00:00.125', ''), dt0 >= DATE_FORMAT('2024-11-03 10:00:00', '%Y-%m-%d'), dt6 <= CONCAT('2024-03-31 00:00:00.125001', ''), day <=> CONCAT('2024-02-28 23:59:59.9999999', ''), day <> CONCAT('2024-02-29', '') FROM bounds ORDER BY id",
        ),
        ordered(
            "computed text beside a calendar column",
            "SELECT id FROM bounds WHERE DATE(dt6) = DATE_FORMAT('2024-03-31 09:00:00', '%Y-%m-%d') OR day IN (CONCAT('2025-01-01', ''), 'no date') ORDER BY id",
        ),
        ordered(
            "computed text beside a calendar column",
            "SELECT id FROM bounds WHERE dt0 BETWEEN CONCAT('2024-02-29', '') AND CONCAT('2024-11-03', ' 00:00:00') AND day NOT IN (CONCAT('2024-03-31', ' 00:00:00'), CONCAT('2024-02-29', ' 00:00:01')) ORDER BY id",
        ),
        ordered(
            "time beside a date",
            "SELECT TIME'10:20:30' < TIMESTAMP'2001-01-01 00:00:00', TIME'10:20:30' > DATE'2001-01-01', TIME'10:20:30' < TIMESTAMP'9999-01-01 00:00:00', TIME'10:20:30' = DATE'2001-01-01', TIME'10:20:30' <=> DATE'2001-01-01'",
        ),
        ordered(
            "time beside a date",
            "SELECT id, clock < day, clock >= dt0, clock <=> dt6, day <> clock, clock < stamp FROM bounds ORDER BY id",
        ),
        ordered(
            "time beside a date",
            "SELECT id FROM bounds WHERE dt0 > TIME'00:00:00' ORDER BY id",
        ),
        ordered(
            "time beside a date",
            "SELECT id FROM bounds WHERE TIME'10:20:30' BETWEEN dt0 AND day OR TIME'10:20:30' BETWEEN day AND dt3 ORDER BY id",
        ),
        ordered(
            "time beside a date",
            "SELECT id FROM bounds WHERE COALESCE(clock) > DATE'2001-01-01' AND day IN (TIME'10:20:30', DATE'2024-02-29', DATE'2038-01-19') ORDER BY id",
        ),
        ordered(
            "time beside a date",
            "SELECT a.id, b.id FROM bounds a JOIN bounds b ON a.clock > b.dt0 AND b.id < 4 WHERE a.id > 5 ORDER BY a.id, b.id",
        ),
    ]
}

/// `FORMAT(number, decimals, locale)` for every locale `MySQL` knows, then
/// the edges - zero, rounding into a new group, a short number, text, a
/// name in another case, an unknown and an empty name - in each family of
/// separators.
fn format_locale_cases() -> Vec<OracleCase> {
    const LOCALES: &[&str] = &[
        "en_US", "en_GB", "ja_JP", "sv_SE", "de_DE", "fr_FR", "ar_AE", "ar_BH", "ar_JO", "ar_SA",
        "ar_SY", "be_BY", "bg_BG", "ca_ES", "cs_CZ", "da_DK", "de_AT", "es_ES", "et_EE", "eu_ES",
        "fi_FI", "fo_FO", "gl_ES", "gu_IN", "he_IL", "hi_IN", "hr_HR", "hu_HU", "id_ID", "is_IS",
        "it_CH", "ko_KR", "lt_LT", "lv_LV", "mk_MK", "mn_MN", "ms_MY", "nb_NO", "nl_NL", "pl_PL",
        "pt_BR", "pt_PT", "ro_RO", "ru_RU", "ru_UA", "sk_SK", "sl_SI", "sq_AL", "sr_RS", "ta_IN",
        "te_IN", "th_TH", "tr_TR", "uk_UA", "ur_PK", "vi_VN", "zh_CN", "zh_TW", "ar_DZ", "ar_EG",
        "ar_IN", "ar_IQ", "ar_KW", "ar_LB", "ar_LY", "ar_MA", "ar_OM", "ar_QA", "ar_SD", "ar_TN",
        "ar_YE", "de_BE", "de_CH", "de_LU", "en_AU", "en_CA", "en_IN", "en_NZ", "en_PH", "en_ZA",
        "en_ZW", "es_AR", "es_BO", "es_CL", "es_CO", "es_CR", "es_DO", "es_EC", "es_GT", "es_HN",
        "es_MX", "es_NI", "es_PA", "es_PE", "es_PR", "es_PY", "es_SV", "es_US", "es_UY", "es_VE",
        "fr_BE", "fr_CA", "fr_CH", "fr_LU", "it_IT", "nl_BE", "no_NO", "sv_FI", "zh_HK", "el_GR",
        "rm_CH",
    ];
    let every = LOCALES
        .iter()
        .map(|locale| format!("HEX(FORMAT(-1234567890123.5, 1, '{locale}'))"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut edges = Vec::new();
    for locale in [
        "de_DE", "fr_FR", "en_IN", "sv_SE", "de_CH", "DE_de", "xx_XX", "",
    ] {
        for (number, decimals) in [
            ("0", 2),
            ("999.999", 2),
            ("-99999.5", 0),
            ("12345678", 0),
            ("'1234.5678'", 1),
            ("0.004", 2),
        ] {
            edges.push(format!("FORMAT({number}, {decimals}, '{locale}')"));
        }
    }
    [every, edges.join(", ")]
        .into_iter()
        .map(|projection| OracleCase {
            sql_mode: "",
            family: "format locales",
            sql: format!("SELECT {projection}"),
            ordered: true,
        })
        .collect()
}

/// `COLLATION`, `CHARSET` and `COERCIBILITY` of one expression each: every
/// rung of the ladder the binder models and every rule that combines them.
#[allow(clippy::too_many_lines)]
fn collation_report_cases() -> Vec<OracleCase> {
    const EVENTS: &[&str] = &[
        // Columns, literals and explicit collations.
        "name",
        "tag",
        "label",
        "note",
        "score",
        "active",
        "id",
        "'lit'",
        "1",
        "1.5",
        "1e0",
        "NULL",
        "TRUE",
        "x'41'",
        "b'1'",
        "N'x'",
        "_utf8mb4'x'",
        "_binary'x'",
        "name COLLATE utf8mb4_bin",
        "'x' COLLATE utf8mb4_general_ci",
        "tag COLLATE utf8mb4_unicode_ci",
        "name COLLATE utf8mb4_0900_as_cs",
        "(name COLLATE utf8mb4_bin)",
        "((name))",
        "+name",
        "-(score)",
        // Functions whose first argument decides.
        "UPPER(name)",
        "LOWER(tag)",
        "TRIM(label)",
        "LTRIM(name)",
        "RTRIM('x')",
        "TRIM('x' FROM name)",
        "TRIM(name FROM 'x')",
        "TRIM(tag FROM name)",
        "SUBSTRING(name, 1, 1)",
        "MID(name, 1, 1)",
        "LEFT(tag, 1)",
        "RIGHT(name, 1)",
        "REPLACE(name, 'a', 'b')",
        "REPLACE('x', 'y', name)",
        "REPLACE(name, tag, 'x')",
        "REVERSE(tag)",
        "REPEAT(name, 2)",
        "REPEAT('x', score)",
        "LPAD(name, 3, 'x')",
        "LPAD(name, 3, tag)",
        "LPAD('x', 3, name)",
        "RPAD(score, 3, name)",
        "SUBSTRING_INDEX(name, ',', 1)",
        "SUBSTRING_INDEX('x', name, 1)",
        "INSERT(name, 1, 1, 'x')",
        "INSERT('x', 1, 1, name)",
        "SOUNDEX(name)",
        "SOUNDEX('x')",
        "QUOTE(name)",
        "QUOTE('x')",
        "LOWER(score)",
        "REVERSE(score)",
        "LEFT(score, 1)",
        "REPLACE(score, 1, 2)",
        "UPPER(name COLLATE utf8mb4_bin)",
        "LOWER(NULL)",
        // Functions every string argument weighs into.
        "CONCAT(name, 'x')",
        "CONCAT('x', 'y')",
        "CONCAT(name, name)",
        "CONCAT(tag, 'x')",
        "CONCAT('x', tag)",
        "CONCAT(name, score)",
        "CONCAT(score, score)",
        "CONCAT(1, 2)",
        "CONCAT(name, NULL)",
        "CONCAT(NULL, NULL)",
        "CONCAT(name, 'x' COLLATE utf8mb4_bin)",
        "CONCAT(tag, label COLLATE utf8mb4_bin)",
        "CONCAT(name COLLATE utf8mb4_0900_ai_ci, tag)",
        "CONCAT(name COLLATE utf8mb4_bin, name COLLATE utf8mb4_bin)",
        "CONCAT(x'41', 'x')",
        "CONCAT(x'41', name)",
        "CONCAT('x', x'41')",
        "CONCAT(TRUE)",
        "CONCAT(1.5)",
        "CONCAT_WS(',', name, 'x')",
        "CONCAT_WS(',', 'x', 'y')",
        "CONCAT_WS(name, 'x', 'y')",
        "CONCAT_WS(',', score, score)",
        "ELT(1, name, 'x')",
        "ELT(1, 'x', 'y')",
        "ELT(1, score, score)",
        "MAKE_SET(1, name)",
        "REGEXP_REPLACE(name, 'a', 'b')",
        "REGEXP_REPLACE('x', 'y', name)",
        "REGEXP_REPLACE('x', name, 'y')",
        "REGEXP_SUBSTR(name, 'a')",
        "REGEXP_SUBSTR('x', name)",
        "REGEXP_REPLACE(tag, 'a', 'b')",
        // Functions that return one of their arguments.
        "IF(score = 10, name, 'x')",
        "IF(score = 10, 'x', 'y')",
        "IF(score = 10, 'x', 1)",
        "IF(score = 10, 1, 'x')",
        "IF(score = 10, 1, 2)",
        "IF(score = 10, NULL, 2)",
        "IF(score = 10, NULL, NULL)",
        "IF(score = 10, name, 1)",
        "IF(score = 10, name, NULL)",
        "IF(score = 10, 'x', NULL)",
        "IF(score = 10, name, tag COLLATE utf8mb4_0900_ai_ci)",
        "IFNULL(note, 'x')",
        "IFNULL(NULL, 'x')",
        "COALESCE(note, 'x')",
        "COALESCE('x', 'y')",
        "COALESCE(note, score)",
        "COALESCE(score, 1)",
        "COALESCE(NULL, 1)",
        "COALESCE(score, 'x')",
        "NULLIF(name, 'x')",
        "NULLIF('x', 'y')",
        "NULLIF(score, 1)",
        "NULLIF(name, score)",
        "NULLIF(score, name)",
        "CASE WHEN score = 10 THEN name ELSE 'x' END",
        "CASE WHEN score = 10 THEN 'x' ELSE 'y' END",
        "CASE WHEN score = 10 THEN 'x' END",
        "CASE WHEN score = 10 THEN score ELSE 2.5 END",
        "CASE score WHEN 10 THEN name WHEN 20 THEN tag COLLATE utf8mb4_0900_ai_ci ELSE 'z' END",
        "GREATEST(name, 'x')",
        "LEAST('x', 'y')",
        "GREATEST(1, 2)",
        "GREATEST(score, 'x')",
        "GREATEST(name, score)",
        "GREATEST(name, tag COLLATE utf8mb4_0900_ai_ci)",
        // Text a function writes itself, bytes, and the server's own text.
        "HEX(name)",
        "HEX(score)",
        "HEX(NULL)",
        "MD5(name)",
        "SHA1(name)",
        "SHA2(name, 256)",
        "BIN(score)",
        "OCT(score)",
        "CONV(score, 10, 2)",
        "TO_BASE64(name)",
        "FORMAT(score, 2)",
        "INET_NTOA(1)",
        "SPACE(2)",
        "UNHEX('41')",
        "FROM_BASE64('YQ==')",
        "CHAR(65)",
        "CHAR(65, 66)",
        "INET6_ATON('::1')",
        "UUID()",
        "COLLATION(name)",
        "CHARSET(name)",
        "COERCIBILITY(name)",
        "COLLATION(COLLATION(name))",
        // Casts and conversions.
        "CAST(name AS CHAR)",
        "CAST(score AS CHAR)",
        "CAST(1 AS CHAR)",
        "CAST(name AS CHAR(5))",
        "CAST(name COLLATE utf8mb4_bin AS CHAR)",
        "CAST(name AS BINARY)",
        "CAST(name AS BINARY(4))",
        "CAST(score AS BINARY)",
        "CAST(name AS SIGNED)",
        "CAST(name AS UNSIGNED)",
        "CAST(name AS DECIMAL(5,2))",
        "CAST(name AS DOUBLE)",
        "CAST(name AS DATE)",
        "CAST(name AS DATETIME)",
        "CAST(name AS TIME)",
        "CAST(name AS JSON)",
        "CONVERT(name USING utf8mb4)",
        "CONVERT(score USING utf8mb4)",
        "CONVERT(name USING binary)",
        "CONVERT(score, CHAR)",
        "CONVERT(name, BINARY)",
        "CAST(name AS CHAR) COLLATE utf8mb4_bin",
        // Numbers.
        "score + 1",
        "score = 10",
        "name = name",
        "name LIKE 'x'",
        "name NOT LIKE 'x'",
        "note IS NULL",
        "note IS NOT NULL",
        "NOT score",
        "score IS TRUE",
        "score IN (1, 2)",
        "name BETWEEN 'a' AND 'b'",
        "name <=> name",
        "score DIV 2",
        "score % 7",
        "score / 2",
        "ABS(score)",
        "ROUND(score)",
        "LENGTH(name)",
        "CHAR_LENGTH(name)",
        "OCTET_LENGTH(name)",
        "BIT_LENGTH(name)",
        "ASCII(name)",
        "ORD(name)",
        "FIND_IN_SET(name, 'x')",
        "STRCMP(name, 'x')",
        "CRC32(name)",
        "BIT_COUNT(score)",
        "SIGN(score)",
        "FLOOR(1.5)",
        "CEIL(1.5)",
        "TRUNCATE(1.5, 1)",
        "MOD(score, 2)",
        "POW(score, 2)",
        "SQRT(score)",
        "EXP(1)",
        "LN(2)",
        "LOG(2)",
        "LOG2(2)",
        "LOG10(2)",
        "SIN(1)",
        "COS(1)",
        "TAN(1)",
        "COT(1)",
        "ASIN(1)",
        "ACOS(1)",
        "ATAN(1)",
        "ATAN2(1, 2)",
        "DEGREES(1)",
        "RADIANS(1)",
        "PI()",
        "RAND()",
        "ISNULL(note)",
        "INET_ATON('1.1.1.1')",
        "IS_IPV4(name)",
        "IS_IPV6(name)",
        "IS_UUID(name)",
        "UUID_SHORT()",
        "JSON_VALID(name)",
        "UNIX_TIMESTAMP()",
        // JSON text.
        "JSON_UNQUOTE('\"x\"')",
        "JSON_UNQUOTE(name)",
        "JSON_TYPE('1')",
        "JSON_QUOTE(name)",
        "JSON_QUOTE('x')",
        "JSON_OBJECT('a', 1)",
        "JSON_ARRAY(1)",
        "JSON_ARRAY()",
        "JSON_EXTRACT('{\"k\":1}', '$.k')",
        "CONCAT(JSON_UNQUOTE('\"x\"'), 'x')",
        "CONCAT('x', JSON_UNQUOTE('\"x\"'))",
        "CONCAT(JSON_UNQUOTE('\"x\"'), name)",
        "CONCAT(JSON_UNQUOTE('\"x\"'), tag)",
        "CONCAT(JSON_UNQUOTE('\"x\"'), score)",
        "CONCAT(JSON_UNQUOTE('\"x\"'), NULL)",
        "UPPER(JSON_UNQUOTE('\"x\"'))",
        "IF(score = 10, JSON_UNQUOTE('\"x\"'), 'x')",
        "COALESCE(JSON_UNQUOTE('\"x\"'), name)",
        "CONCAT(JSON_EXTRACT('{\"k\":1}', '$.k'), 'x')",
        "CONCAT(JSON_EXTRACT('{\"k\":1}', '$.k'), tag)",
        "CONCAT(JSON_TYPE('1'), name)",
        "CONCAT(JSON_TYPE('1'), 'x')",
    ];
    const ORDERS: &[&str] = &[
        "total",
        "placed_at",
        "status",
        "meta",
        "user_id",
        "CONCAT(status, 'x')",
        "CONCAT(placed_at, 'x')",
        "CONCAT(total, 'x')",
        "CONCAT(status, placed_at)",
        "CONCAT(placed_at, placed_at)",
        "UPPER(placed_at)",
        "UPPER(meta)",
        "CONCAT(status, meta)",
        "COALESCE(meta, 'x')",
        "IF(user_id = 1, meta, status)",
        "IF(user_id = 1, status, placed_at)",
        "IF(user_id = 1, placed_at, 'x')",
        "IFNULL(placed_at, 'x')",
        "IF(user_id = 1, total, 1)",
        "NOW()",
        "CURDATE()",
        "CURTIME()",
        "UTC_TIMESTAMP()",
        "SYSDATE()",
        "DATE(placed_at)",
        "TIME(placed_at)",
        "TIME('10:00')",
        "DATE('2024-01-01')",
        "TIMESTAMP(placed_at)",
        "TIMESTAMP('2024-01-01')",
        "LAST_DAY(placed_at)",
        "LAST_DAY('2024-01-01')",
        "MAKEDATE(2024, 1)",
        "MAKETIME(1, 2, 3)",
        "SEC_TO_TIME(1)",
        "STR_TO_DATE('2024', '%Y')",
        "FROM_UNIXTIME(1)",
        "FROM_DAYS(700000)",
        "TIMEDIFF('10:00', '09:00')",
        "CONVERT_TZ(placed_at, '+00:00', '+01:00')",
        "DATE_ADD(placed_at, INTERVAL 1 DAY)",
        "DATE_ADD('2024-01-01', INTERVAL 1 DAY)",
        "DATE_SUB(placed_at, INTERVAL 1 HOUR)",
        "ADDDATE(placed_at, 1)",
        "ADDDATE('2024-01-01', 1)",
        "ADDTIME(placed_at, '1:00')",
        "ADDTIME('10:00', '1:00')",
        "SUBTIME('10:00', '1:00')",
        "TIMESTAMPADD(DAY, 1, placed_at)",
        "TIMESTAMPADD(DAY, 1, '2024-01-01')",
        "DATE_FORMAT(placed_at, '%Y')",
        "DATE_FORMAT(placed_at, status)",
        "DATE_FORMAT('2024-01-01', '%Y')",
        "TIME_FORMAT(placed_at, '%H')",
        "DAYNAME(placed_at)",
        "MONTHNAME(placed_at)",
        "YEAR(placed_at)",
        "MONTH(placed_at)",
        "DAY(placed_at)",
        "HOUR(placed_at)",
        "MINUTE(placed_at)",
        "SECOND(placed_at)",
        "MICROSECOND(placed_at)",
        "QUARTER(placed_at)",
        "WEEK(placed_at)",
        "WEEKDAY(placed_at)",
        "DAYOFWEEK(placed_at)",
        "DAYOFYEAR(placed_at)",
        "WEEKOFYEAR(placed_at)",
        "YEARWEEK(placed_at)",
        "TO_DAYS(placed_at)",
        "TO_SECONDS(placed_at)",
        "TIME_TO_SEC('10:00')",
        "DATEDIFF(placed_at, placed_at)",
        "TIMESTAMPDIFF(DAY, placed_at, placed_at)",
        "PERIOD_ADD(202401, 1)",
        "PERIOD_DIFF(202401, 202301)",
        "EXTRACT(YEAR FROM placed_at)",
        "JSON_LENGTH(meta)",
        "JSON_DEPTH(meta)",
        "JSON_CONTAINS(meta, '1')",
        "JSON_OVERLAPS(meta, meta)",
        "JSON_UNQUOTE(meta)",
        "JSON_TYPE(meta)",
        "JSON_PRETTY(meta)",
        "JSON_KEYS(meta)",
        "JSON_EXTRACT(meta, '$.tags')",
        "JSON_SEARCH(meta, 'one', 'premium')",
        "JSON_SET(meta, '$.a', 1)",
        "JSON_INSERT(meta, '$.a', 1)",
        "JSON_REPLACE(meta, '$.a', 1)",
        "JSON_REMOVE(meta, '$.a')",
        "JSON_MERGE_PATCH(meta, meta)",
        "JSON_MERGE_PRESERVE(meta, meta)",
        "JSON_ARRAY_APPEND(meta, '$', 1)",
        "CONCAT(JSON_UNQUOTE(meta), status)",
    ];
    let report = |table: &str, key: &str, expression: &&str| OracleCase {
        sql_mode: "",
        family: "collation reports",
        sql: format!(
            "SELECT COLLATION({expression}), CHARSET({expression}), COERCIBILITY({expression}) \
             FROM {table} WHERE {key} = 1"
        ),
        ordered: true,
    };
    let mut cases = EVENTS
        .iter()
        .map(|expression| report("events", "id", expression))
        .chain(
            ORDERS
                .iter()
                .map(|expression| report("orders", "id", expression)),
        )
        .collect::<Vec<_>>();
    // The report is a constant of the expression: one per row, a value to
    // compare and group by, and usable wherever an expression is.
    for sql in [
        "SELECT id, COLLATION(tag), COERCIBILITY(CONCAT(tag, id)) FROM events ORDER BY id",
        "SELECT COLLATION(label), COUNT(*) FROM events GROUP BY COLLATION(label)",
        "SELECT id FROM events WHERE COLLATION(tag) = 'UTF8MB4_GENERAL_CI' AND COERCIBILITY(tag) = 2 ORDER BY id",
        "SELECT CONCAT(CHARSET(name), '/', COLLATION(name), '/', COERCIBILITY(name)) FROM users WHERE id = 1",
        "SELECT UPPER(COLLATION(u.name)), CHARSET(o.status) FROM users u JOIN orders o ON o.user_id = u.id WHERE o.id = 1",
        "SELECT COT(1), COT(-0.5), COT(NULL), ROUND(COT(score), 6) FROM events ORDER BY id",
        "SELECT ROUND(COT(0.25), 12), ROUND(COT(3), 12), COT('1.5'), COT(1e-3)",
        "SELECT GET_FORMAT(DATE, 'EUR'), GET_FORMAT(DATE, 'USA'), GET_FORMAT(DATE, 'JIS'), GET_FORMAT(DATE, 'ISO'), GET_FORMAT(DATE, 'INTERNAL'), GET_FORMAT(TIME, 'EUR'), GET_FORMAT(TIME, 'USA'), GET_FORMAT(TIME, 'JIS'), GET_FORMAT(TIME, 'ISO'), GET_FORMAT(TIME, 'INTERNAL'), GET_FORMAT(DATETIME, 'EUR'), GET_FORMAT(DATETIME, 'USA'), GET_FORMAT(DATETIME, 'JIS'), GET_FORMAT(DATETIME, 'ISO'), GET_FORMAT(DATETIME, 'INTERNAL'), GET_FORMAT(TIMESTAMP, 'EUR'), GET_FORMAT(TIMESTAMP, 'USA'), GET_FORMAT(TIMESTAMP, 'JIS'), GET_FORMAT(TIMESTAMP, 'ISO'), GET_FORMAT(TIMESTAMP, 'INTERNAL')",
        "SELECT GET_FORMAT(DATE, 'usa'), GET_FORMAT(date, 'Usa'), GET_FORMAT(DATE, NULL), GET_FORMAT(DATE, 'xx'), GET_FORMAT(DATE, 'USA '), GET_FORMAT(DATE, ' USA'), GET_FORMAT(DATE, '\u{d9}SA'), GET_FORMAT(DATE, 'US'), GET_FORMAT(DATE, 'USAX'), DATE_FORMAT(placed_at, GET_FORMAT(DATETIME, 'EUR')), STR_TO_DATE('15.01.2024', GET_FORMAT(DATE, 'EUR')), COLLATION(GET_FORMAT(DATE, 'EUR')), COERCIBILITY(GET_FORMAT(TIME, 'ISO')) FROM orders ORDER BY id",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "collation reports",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    cases
}

/// A case-insensitive pattern's literal text matches across a case folding
/// of more than one character, in both directions, and nothing but literal
/// text does.
fn regex_fold_cases() -> Vec<OracleCase> {
    [
        "SELECT id, label REGEXP 'ss', label REGEXP '\u{df}', label REGEXP 'SS', label REGEXP '^stra(ss|x)e$', REGEXP_LIKE(label, 'ss', 'c') FROM events ORDER BY id",
        "SELECT id, label REGEXP 's{2}', label REGEXP '[s]s', label REGEXP 'a[\u{df}]', REGEXP_REPLACE(label, 'ss', 'X'), REGEXP_INSTR(label, 'ss'), REGEXP_SUBSTR(label, 'ss') FROM events ORDER BY id",
        "SELECT id, label FROM events WHERE label REGEXP 'ss' ORDER BY id",
        "SELECT 'stra\u{df}e' REGEXP 'ss', 'stra\u{df}e' COLLATE utf8mb4_unicode_ci REGEXP 'ss', 'stra\u{df}e' COLLATE utf8mb4_general_ci REGEXP 'ss', 'stra\u{df}e' COLLATE utf8mb4_bin REGEXP 'ss', 'stra\u{df}e' COLLATE utf8mb4_0900_as_cs REGEXP 'ss'",
        "SELECT REGEXP_LIKE('stra\u{df}e', 'ss', 'c'), REGEXP_LIKE('stra\u{df}e' COLLATE utf8mb4_bin, 'ss', 'i'), 'STRASSE' REGEXP '\u{df}', 'strasse' REGEXP '\u{df}', 'stra\u{df}e' REGEXP 'sS'",
        "SELECT '\u{df}' REGEXP '^ss$', '\u{df}' REGEXP '^s', '\u{df}' REGEXP 's$', '\u{df}' REGEXP 's{2}', '\u{df}' REGEXP '[s]s'",
        "SELECT '\u{df}' REGEXP 's.', '\u{df}' REGEXP '(s)(s)', '\u{df}' REGEXP 's+', 'a\u{df}b' REGEXP 'assb', 'assb' REGEXP 'a\u{df}b'",
        "SELECT 'ass' REGEXP 'a[\u{df}]', '\u{df}' REGEXP 'ss|x', '\u{df}' REGEXP '^(ss)$', '\u{fb01}' REGEXP 'fi', 'fi' REGEXP '\u{fb01}'",
        "SELECT '\u{fb03}' REGEXP 'ffi', '\u{130}' REGEXP 'i', '\u{149}' REGEXP '\u{2bc}n', '\u{1e9e}' REGEXP 'ss', '\u{1e9e}' REGEXP '\u{df}'",
        "SELECT '\u{df}' REGEXP '\u{1e9e}', '\u{17f}' REGEXP 's', '\u{212a}' REGEXP 'k', '\u{e9}' REGEXP 'e', '\u{c9}' REGEXP '\u{e9}'",
        "SELECT REGEXP_REPLACE('stra\u{df}e', 'ss', 'X'), REGEXP_INSTR('stra\u{df}e', 'ss'), REGEXP_SUBSTR('stra\u{df}e', 'ss'), REGEXP_REPLACE('stra\u{df}e', 's', 'X'), REGEXP_INSTR('a\u{df}b', 'sb')",
        "SELECT REGEXP_SUBSTR('a\u{df}b', 'as'), REGEXP_REPLACE('STRASSE', '\u{df}', 'x'), REGEXP_SUBSTR('a\u{df}b', 'a.b'), REGEXP_SUBSTR('a\u{df}b', 'a..b'), REGEXP_SUBSTR('assb', 'a.b')",
        "SELECT REGEXP_REPLACE('\u{df}\u{df}', 'ss', 'X'), REGEXP_REPLACE('\u{df}\u{df}', 'sss', 'X'), REGEXP_INSTR('\u{df}', 'ss', 1, 1, 1)",
    ]
    .into_iter()
    .map(|sql| OracleCase {
        sql_mode: "",
        family: "regex case folds",
        sql: sql.to_owned(),
        ordered: true,
    })
    .collect()
}

/// A conversion into a character set of wide units that meets a unit which
/// is no character: NULL when the session is strict, the characters before
/// it when it is not.
fn wide_conversion_cases() -> Vec<OracleCase> {
    const LOOSE: &str = "NO_ENGINE_SUBSTITUTION";
    const STRICT: &str = "STRICT_TRANS_TABLES";
    [
        (LOOSE, "SELECT HEX(CONVERT(0x0000004101020304 USING utf32)), HEX(CONVERT(0x0102030400000041 USING utf32)), HEX(CONVERT(0x000000410000 USING utf32)), HEX(CONVERT(0x41 USING utf32)), HEX(CONVERT(0x0000004100110000 USING utf32)), HEX(CONVERT(0x000000410000D80000000042 USING utf32))"),
        (LOOSE, "SELECT HEX(CONVERT(0x0041D800 USING utf16)), HEX(CONVERT(0xD8000041 USING utf16)), HEX(CONVERT(0x004100 USING utf16)), HEX(CONVERT(0x0041DC000042 USING utf16)), HEX(CONVERT(0x0041D800DC00 USING utf16)), HEX(CONVERT(0x410000D8 USING utf16le)), HEX(CONVERT(0x4100DC USING utf16le)), HEX(CONVERT(0x004100 USING ucs2))"),
        (LOOSE, "SELECT HEX(CHAR(0x01020304 USING utf32)), HEX(CHAR(0x0000004101020304 USING utf32)), HEX(CHAR(65, 0x01020304 USING utf32)), HEX(CHAR(0x0041D800 USING utf16)), HEX(CHAR(0x41FF USING utf8mb4)), HEX(CHAR(0xFF41 USING utf8mb4))"),
        (LOOSE, "SELECT CHAR(0x01020304 USING utf32) IS NULL, CONVERT(0x01020304 USING utf32) IS NULL, CHAR(NULL USING utf32) IS NULL, LENGTH(CHAR(0x01020304 USING utf32)), HEX(CAST(0x0000004101020304 AS CHAR CHARACTER SET utf32))"),
        (STRICT, "SELECT HEX(CHAR(0x01020304 USING utf32)), HEX(CONVERT(0x0000004101020304 USING utf32)), HEX(CHAR(65, 0x01020304 USING utf32)), HEX(CAST(0x0000004101020304 AS CHAR CHARACTER SET utf32)), HEX(CONVERT(0x0041D800 USING utf16)), HEX(CONVERT(0x41 USING utf32)), HEX(CONVERT(0x004100 USING ucs2)), HEX(CHAR(0x0010FFFF USING utf32))"),
    ]
    .into_iter()
    .map(|(sql_mode, sql)| OracleCase {
        sql_mode,
        family: "wide conversions",
        sql: sql.to_owned(),
        ordered: true,
    })
    .collect()
}

/// `WEIGHT_STRING` under each collation whose weights are carried: ASCII,
/// accents, an expansion, an ignorable mark, CJK, a supplementary character,
/// trailing spaces, and both length clauses.
#[allow(clippy::too_many_lines)]
fn weight_string_cases() -> Vec<OracleCase> {
    const TEXTS: &[&str] = &[
        "'a'",
        "'A'",
        "'Ab '",
        "''",
        "'a b'",
        "'abc xyz 019 !?-_'",
        "'  x  '",
        "'a\\t\\0-'",
        "'~{|}[]^`@'",
    ];
    const WIDE: &[&str] = &[
        "'\u{e9}\u{df}\u{4e00}\u{1f600}'",
        "'\u{c4}rger \u{e6}ther'",
        "'a\u{301}e\u{308}'",
        "'\u{3b1}\u{3b2}\u{3b3} \u{416}\u{436}'",
        "'\u{ac00}\u{3042}\u{ff21}'",
        "'\u{a0}x\u{a0}'",
    ];
    let mut projections = Vec::new();
    for text in TEXTS {
        projections.push(format!("HEX(WEIGHT_STRING({text}))"));
    }
    for collation in ["utf8mb4_general_ci", "utf8mb4_unicode_ci", "utf8mb4_bin"] {
        for text in TEXTS.iter().chain(WIDE) {
            projections.push(format!("HEX(WEIGHT_STRING({text} COLLATE {collation}))"));
        }
        for (text, length) in [
            ("'ab'", 4),
            ("'abcdef'", 4),
            ("'\u{df}bcdef'", 4),
            ("'\u{df}'", 1),
            ("''", 2),
            ("'\u{e9}\u{1f600}'", 3),
            ("'a '", 1),
            ("'a'", 300),
        ] {
            projections.push(format!(
                "HEX(WEIGHT_STRING({text} COLLATE {collation} AS CHAR({length})))"
            ));
            projections.push(format!(
                "HEX(WEIGHT_STRING({text} COLLATE {collation} AS BINARY({length})))"
            ));
        }
    }
    for projection in [
        "HEX(WEIGHT_STRING('ab' AS CHAR(4)))",
        "HEX(WEIGHT_STRING('abcdef' AS CHAR(4)))",
        "HEX(WEIGHT_STRING('ab' AS CHAR(1)))",
        "HEX(WEIGHT_STRING('' AS CHAR(2)))",
        "HEX(WEIGHT_STRING(NULL AS CHAR(2)))",
        "HEX(WEIGHT_STRING(NULL))",
        "HEX(WEIGHT_STRING(NULL AS BINARY(2)))",
        "HEX(WEIGHT_STRING('ab' AS BINARY(4)))",
        "HEX(WEIGHT_STRING('abcdef' AS BINARY(4)))",
        "HEX(WEIGHT_STRING('\u{e9}' AS BINARY(4)))",
        "HEX(WEIGHT_STRING(x'00FF41'))",
        "HEX(WEIGHT_STRING(x'4142' AS CHAR(4)))",
        "HEX(WEIGHT_STRING(x'4142' AS CHAR(1)))",
        "HEX(WEIGHT_STRING(x'4142' AS BINARY(4)))",
        "HEX(WEIGHT_STRING(_binary'Ab '))",
        "HEX(WEIGHT_STRING(CAST('\u{e9}' AS BINARY)))",
        "HEX(WEIGHT_STRING(UNHEX('00FF')))",
        "LENGTH(WEIGHT_STRING(REPEAT('a', 5000)))",
        "HEX(WEIGHT_STRING(UPPER('ab')))",
        "HEX(WEIGHT_STRING(CONCAT('a', 1)))",
        "HEX(WEIGHT_STRING(CAST(12 AS CHAR)))",
        "HEX(WEIGHT_STRING(HEX('a')))",
        "WEIGHT_STRING('a') = x'1C47'",
        "WEIGHT_STRING('b') > WEIGHT_STRING('A')",
    ] {
        projections.push(projection.to_owned());
    }
    let mut cases = projections
        .chunks(8)
        .map(|chunk| OracleCase {
            sql_mode: "",
            family: "weight string",
            sql: format!("SELECT {}", chunk.join(", ")),
            ordered: true,
        })
        .collect::<Vec<_>>();
    for sql in [
        "SELECT id, HEX(WEIGHT_STRING(name)), HEX(WEIGHT_STRING(tag)), HEX(WEIGHT_STRING(label)) FROM events ORDER BY id",
        "SELECT id, HEX(WEIGHT_STRING(note)), HEX(WEIGHT_STRING(note AS CHAR(3))), HEX(WEIGHT_STRING(note AS BINARY(7))) FROM events ORDER BY id",
        "SELECT id, HEX(WEIGHT_STRING(tag AS CHAR(6))), HEX(WEIGHT_STRING(label AS CHAR(3))), HEX(WEIGHT_STRING(label AS BINARY(5))) FROM events ORDER BY id",
        "SELECT id, HEX(WEIGHT_STRING(tag COLLATE utf8mb4_bin)), HEX(WEIGHT_STRING(CONCAT(tag, '-', id))), HEX(WEIGHT_STRING(UPPER(label))) FROM events ORDER BY id",
        "SELECT id, HEX(WEIGHT_STRING(CAST(tag AS BINARY))), HEX(WEIGHT_STRING(CAST(name AS CHAR) COLLATE utf8mb4_general_ci)) FROM events ORDER BY id",
        "SELECT id FROM events ORDER BY WEIGHT_STRING(label), id",
        "SELECT HEX(MIN(WEIGHT_STRING(tag))), COUNT(*) FROM events GROUP BY WEIGHT_STRING(tag) ORDER BY 1",
        "SELECT a.id, b.id FROM events a JOIN events b ON WEIGHT_STRING(a.tag) = WEIGHT_STRING(b.tag) AND a.id < b.id ORDER BY a.id, b.id",
        "SELECT id, HEX(WEIGHT_STRING(name)) FROM users WHERE WEIGHT_STRING(name) > WEIGHT_STRING('USER-05') ORDER BY id",
    ] {
        cases.push(OracleCase {
            sql_mode: "",
            family: "weight string",
            sql: sql.to_owned(),
            ordered: true,
        });
    }
    cases
}

/// `WEIGHT_STRING(str, width, count, flags)`: the weights of the first
/// `count` characters cut to `width` bytes, and filled out to that width
/// under flag 0x80, across every width that cuts a weight in two.
fn weight_string_width_cases() -> Vec<OracleCase> {
    const WIDTHS: [u32; 7] = [1, 2, 3, 4, 5, 7, 25];
    const COUNTS: [u32; 5] = [1, 2, 3, 4, 6];
    const FLAGS: [&str; 4] = ["0xC0", "0x40", "0x80", "0"];
    let mut subjects = Vec::new();
    for collation in ["utf8mb4_general_ci", "utf8mb4_unicode_ci", "utf8mb4_bin"] {
        for text in [
            "'a'",
            "'abc'",
            "'a\u{df}\u{4e00}\u{1f600}x'",
            "''",
            "'ab  '",
        ] {
            subjects.push(format!("{text} COLLATE {collation}"));
        }
    }
    for text in [
        "'a'",
        "'abc'",
        "''",
        "'ab  '",
        "x'4142'",
        "x'41424344'",
        "_binary'a '",
    ] {
        subjects.push(text.to_owned());
    }
    let mut cases = Vec::new();
    for subject in &subjects {
        for flags in FLAGS {
            let projection = WIDTHS
                .iter()
                .flat_map(|width| COUNTS.iter().map(move |count| (width, count)))
                .map(|(width, count)| {
                    format!("HEX(WEIGHT_STRING({subject}, {width}, {count}, {flags}))")
                })
                .collect::<Vec<_>>()
                .join(", ");
            cases.push(format!("SELECT {projection}"));
        }
    }
    cases.push(
        "SELECT id, HEX(WEIGHT_STRING(tag, 5, 3, 0xC0)), HEX(WEIGHT_STRING(label, 25, 4, 0xC0)), \
         HEX(WEIGHT_STRING(name, 4, 2, 0xC0)), HEX(WEIGHT_STRING(note, 6, 2, 0x80)), \
         HEX(WEIGHT_STRING(CAST(tag AS BINARY), 3, 2, 192)) FROM events ORDER BY id"
            .to_owned(),
    );
    cases.push(
        "SELECT HEX(WEIGHT_STRING(NULL, 4, 2, 0xC0)), LENGTH(WEIGHT_STRING('abc', 100000, 2, 0xC0)), \
         LENGTH(WEIGHT_STRING('abc' COLLATE utf8mb4_general_ci, 70000, 3, 0xC0)), \
         LENGTH(WEIGHT_STRING('abc', 100000, 100000, 0x40))"
            .to_owned(),
    );
    cases
        .into_iter()
        .map(|sql| OracleCase {
            sql_mode: "",
            family: "weight string",
            sql,
            ordered: true,
        })
        .collect()
}

/// `WEIGHT_STRING` under the default collation across the whole character
/// space: runs of consecutive characters from every script and symbol
/// block, ignorable marks, expansions, ideographs, Hangul syllables,
/// characters above the basic plane and ones no table names.
fn weight_string_default_cases() -> Vec<OracleCase> {
    // `(first, last, step, width)`: a text of `width` consecutive
    // characters at every `step` from `first` to `last`.
    const BLOCKS: [(u32, u32, u32, u32); 11] = [
        (0xa0, 0x30ff, 32, 32),
        (0x3100, 0x33ff, 64, 16),
        (0x4e00, 0x4e40, 64, 16),
        (0xa000, 0xabff, 64, 16),
        (0xac00, 0xd7a3, 997, 4),
        (0xf900, 0xffef, 64, 16),
        (0x10000, 0x1efff, 256, 16),
        (0x1f000, 0x1faff, 64, 16),
        (0x20000, 0x20010, 64, 8),
        (0xe0000, 0xe01ff, 128, 8),
        (0x0010_fff0, 0x0010_ffff, 16, 16),
    ];
    let mut texts = Vec::new();
    for (first, last, step, width) in BLOCKS {
        let mut start = first;
        while start <= last {
            texts.push(
                (start..start + width)
                    .filter_map(char::from_u32)
                    .collect::<String>(),
            );
            start += step;
        }
    }
    let mut cases = texts
        .chunks(8)
        .map(|chunk| {
            let projection = chunk
                .iter()
                .map(|text| format!("HEX(WEIGHT_STRING('{text}'))"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("SELECT {projection}")
        })
        .collect::<Vec<_>>();
    cases.push(
        "SELECT HEX(WEIGHT_STRING('\u{e9}\u{df}\u{4e00}\u{1f600}' AS CHAR(3))), \
         HEX(WEIGHT_STRING('a\u{df}\u{4e00}\u{1f600}x', 7, 3, 0xC0)), \
         HEX(WEIGHT_STRING('a\u{df}\u{4e00}\u{1f600}x', 25, 6, 0x80)), \
         HEX(WEIGHT_STRING('e\u{301}\u{ac01}\u{1100}\u{1161}\u{11a8}', 9, 4, 0)), \
         HEX(WEIGHT_STRING('\u{c4}rger \u{e6}ther \u{3b1}\u{3b2} \u{416}\u{436}'))"
            .to_owned(),
    );
    cases.push(
        "SELECT id, HEX(WEIGHT_STRING(label COLLATE utf8mb4_0900_ai_ci)), \
         HEX(WEIGHT_STRING(CONCAT(name, '\u{4e00}\u{e9}'))), \
         HEX(WEIGHT_STRING(label COLLATE utf8mb4_0900_ai_ci, 6, 4, 0xC0)) FROM events ORDER BY id"
            .to_owned(),
    );
    cases.push(
        "SELECT id FROM events ORDER BY WEIGHT_STRING(label COLLATE utf8mb4_0900_ai_ci), id"
            .to_owned(),
    );
    // utf8mb3 text weighs as its utf8mb4 namesake does, the binary
    // collation in two bytes a character.
    cases.push(
        "SELECT HEX(WEIGHT_STRING(CONVERT('a\u{c9}\u{df}\u{4e00} ' USING utf8mb3))), \
         HEX(WEIGHT_STRING(CONVERT('ab' USING utf8mb3) AS CHAR(4))), \
         HEX(WEIGHT_STRING(CONVERT('a\u{c9}\u{df}\u{4e00}' USING utf8mb3), 7, 3, 0xC0)), \
         HEX(WEIGHT_STRING(CONVERT('' USING utf8mb3), 5, 3, 0x80)), \
         HEX(WEIGHT_STRING(CONVERT(tag USING utf8mb3))), \
         HEX(WEIGHT_STRING(CONVERT(label USING utf8mb3), 9, 4, 0xC0)) FROM events ORDER BY id"
            .to_owned(),
    );
    cases
        .into_iter()
        .map(|sql| OracleCase {
            sql_mode: "",
            family: "weight string",
            sql,
            ordered: true,
        })
        .collect()
}

/// Typed multi-table cases on the `orders` seed — DECIMAL / DATETIME / JSON
/// columns and joins against `users`. These raise template entropy without
/// another parametric 0..90 loop.
#[allow(clippy::too_many_lines)]
fn diversify_cases() -> Vec<OracleCase> {
    let ordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: true,
    };
    let unordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: false,
    };
    vec![
        ordered(
            "diversify decimal column aggregates",
            "SELECT COUNT(*), SUM(total), AVG(total), MIN(total), MAX(total), \
             ROUND(AVG(total), 2) FROM orders",
        ),
        ordered(
            "diversify decimal column aggregates",
            "SELECT status, COUNT(*), SUM(total), ROUND(AVG(total), 2) \
             FROM orders GROUP BY status HAVING COUNT(*) >= 1 ORDER BY status",
        ),
        ordered(
            "diversify decimal column math",
            "SELECT id, total, total * 2, total + 0.50, ROUND(total / 3, 4), \
             TRUNCATE(total, 1) FROM orders WHERE id <= 6 ORDER BY id",
        ),
        ordered(
            "diversify decimal beyond float64",
            "SELECT id, total FROM orders \
             WHERE total = CAST('99999999.99' AS DECIMAL(12,2)) ORDER BY id",
        ),
        ordered(
            "diversify decimal join key",
            "SELECT o.id, u.name, o.total FROM orders o \
             JOIN users u ON o.user_id = u.id \
             WHERE o.total > CAST('20.00' AS DECIMAL(12,2)) \
             ORDER BY o.total DESC, o.id",
        ),
        ordered(
            "diversify outer join nullability",
            "SELECT u.id, u.name, COUNT(o.id) AS n, \
             COALESCE(SUM(o.total), 0) AS spend \
             FROM users u LEFT JOIN orders o ON o.user_id = u.id \
             GROUP BY u.id, u.name ORDER BY spend DESC, u.id",
        ),
        ordered(
            "diversify outer join unmatched orders",
            "SELECT o.id, o.user_id, u.name FROM orders o \
             LEFT JOIN users u ON u.id = o.user_id \
             WHERE u.id IS NULL ORDER BY o.id",
        ),
        ordered(
            "diversify temporal column",
            "SELECT id, YEAR(placed_at), MONTH(placed_at), DAY(placed_at), \
             DATE(placed_at), DATE_FORMAT(placed_at, '%Y-%m-%d %H:%i:%s') \
             FROM orders ORDER BY id",
        ),
        ordered(
            "diversify temporal bucketing",
            "SELECT YEAR(placed_at) AS yr, MONTH(placed_at) AS mo, COUNT(*), SUM(total) \
             FROM orders GROUP BY yr, mo ORDER BY yr, mo",
        ),
        ordered(
            "diversify convert_tz on column",
            "SELECT id, CONVERT_TZ(placed_at, '+00:00', '+05:30'), \
             CONVERT_TZ(placed_at, 'UTC', 'America/New_York') \
             FROM orders WHERE id IN (1, 2, 7) ORDER BY id",
        ),
        ordered(
            "diversify json column extract",
            "SELECT id, JSON_EXTRACT(meta, '$.score'), JSON_UNQUOTE(JSON_EXTRACT(meta, '$.tags[0]')), \
             meta -> '$.score', meta ->> '$.tags[0]' \
             FROM orders WHERE meta IS NOT NULL ORDER BY id",
        ),
        ordered(
            "diversify json contains and length",
            "SELECT id, JSON_CONTAINS(meta, '\"premium\"', '$.tags'), \
             JSON_LENGTH(meta, '$.items'), JSON_TYPE(JSON_EXTRACT(meta, '$.score')) \
             FROM orders WHERE meta IS NOT NULL ORDER BY id",
        ),
        ordered(
            "diversify json null rows",
            "SELECT id, meta IS NULL, COALESCE(JSON_LENGTH(meta), -1) \
             FROM orders ORDER BY id",
        ),
        ordered(
            "diversify window on decimal",
            "SELECT id, status, total, \
             ROUND(SUM(total) OVER (PARTITION BY status ORDER BY id), 2) AS running, \
             ROW_NUMBER() OVER (PARTITION BY status ORDER BY total DESC, id) AS rank_in_status \
             FROM orders ORDER BY status, rank_in_status, id",
        ),
        ordered(
            "diversify correlated scalar on orders",
            "SELECT u.id, u.name, \
             (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id) AS n, \
             (SELECT COALESCE(SUM(o.total), 0) FROM orders o WHERE o.user_id = u.id) AS spend \
             FROM users u ORDER BY u.id",
        ),
        ordered(
            "diversify correlated exists",
            "SELECT u.id, u.name FROM users u \
             WHERE EXISTS (SELECT 1 FROM orders o \
                           WHERE o.user_id = u.id AND o.status = 'shipped') \
             ORDER BY u.id",
        ),
        ordered(
            "diversify in subquery",
            "SELECT id, name FROM users \
             WHERE id IN (SELECT user_id FROM orders WHERE total > 50) \
             ORDER BY id",
        ),
        ordered(
            "diversify set ops with columns",
            "SELECT user_id AS id FROM orders WHERE status = 'shipped' \
             UNION \
             SELECT id FROM users WHERE id <= 3 \
             ORDER BY id",
        ),
        ordered(
            "diversify set ops except",
            "SELECT id FROM users \
             EXCEPT \
             SELECT user_id FROM orders \
             ORDER BY id",
        ),
        ordered(
            "diversify three table join",
            "SELECT o.id, u.name, e.name, o.total \
             FROM orders o \
             JOIN users u ON o.user_id = u.id \
             JOIN events e ON e.id = u.id \
             WHERE o.status <> 'cancelled' \
             ORDER BY o.id",
        ),
        ordered(
            "diversify case on status and decimal",
            "SELECT CASE WHEN total >= 100 THEN 'high' \
                         WHEN total >= 20 THEN 'mid' ELSE 'low' END AS bucket, \
                    COUNT(*), SUM(total) \
             FROM orders GROUP BY bucket ORDER BY bucket",
        ),
        ordered(
            "diversify group_concat statuses",
            "SELECT user_id, GROUP_CONCAT(status ORDER BY id) AS statuses, \
             COUNT(*) AS n FROM orders GROUP BY user_id \
             HAVING COUNT(*) >= 2 ORDER BY user_id",
        ),
        ordered(
            "diversify filter null json and temporal range",
            "SELECT id, total, placed_at FROM orders \
             WHERE meta IS NULL AND placed_at >= '2024-07-01' \
             ORDER BY id",
        ),
        ordered(
            "diversify distinct status total pairs",
            "SELECT DISTINCT status, ROUND(total, 0) AS whole \
             FROM orders ORDER BY status, whole",
        ),
        ordered(
            "diversify decimal average by user",
            "SELECT user_id, AVG(total), COUNT(*) FROM orders \
             GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "diversify date_add on column",
            "SELECT id, placed_at, DATE_ADD(placed_at, INTERVAL 1 DAY), \
             DATE_SUB(placed_at, INTERVAL 1 MONTH) \
             FROM orders WHERE id <= 4 ORDER BY id",
        ),
        ordered(
            "diversify like and string on status",
            "SELECT id, UPPER(status), status LIKE '%ship%' \
             FROM orders ORDER BY id",
        ),
        ordered(
            "diversify multi-key style equality join",
            "SELECT o.id, u.id, o.status, u.name \
             FROM orders o JOIN users u \
               ON o.user_id = u.id AND u.name = CONCAT('user-0', u.id) \
             WHERE o.id <= 5 ORDER BY o.id",
        ),
        unordered(
            "diversify distinct user ids with orders",
            "SELECT DISTINCT user_id FROM orders",
        ),
        ordered(
            "diversify having on decimal sum",
            "SELECT user_id, SUM(total) AS spend FROM orders \
             GROUP BY user_id HAVING SUM(total) >= 50 ORDER BY spend DESC, user_id",
        ),
        ordered(
            "diversify order by decimal column",
            "SELECT id, total FROM orders ORDER BY total DESC, id LIMIT 5",
        ),
        ordered(
            "diversify coalesce meta length",
            "SELECT id, COALESCE(JSON_LENGTH(meta, '$.tags'), 0) AS tag_n \
             FROM orders ORDER BY id",
        ),
        ordered(
            "diversify between on decimal",
            "SELECT id, total FROM orders \
             WHERE total BETWEEN 10 AND 100 ORDER BY id",
        ),
        ordered(
            "diversify not in statuses",
            "SELECT id, status FROM orders \
             WHERE status NOT IN ('cancelled', 'pending') ORDER BY id",
        ),
        ordered(
            "diversify derived table on orders",
            "SELECT status, AVG(total) AS avg_total FROM ( \
               SELECT status, total FROM orders WHERE total > 0 \
             ) d GROUP BY status ORDER BY status",
        ),
        ordered(
            "diversify cte spend",
            "WITH spend AS ( \
               SELECT user_id, SUM(total) AS lifetime FROM orders GROUP BY user_id \
             ) \
             SELECT u.id, u.name, ROUND(s.lifetime, 2) AS lifetime \
             FROM users u JOIN spend s ON s.user_id = u.id \
             ORDER BY lifetime DESC, u.id",
        ),
        ordered(
            "diversify lag lead on totals",
            "SELECT id, total, \
             LAG(total, 1) OVER (ORDER BY id) AS prev_total, \
             LEAD(total, 1) OVER (ORDER BY id) AS next_total \
             FROM orders WHERE user_id = 1 ORDER BY id",
        ),
        ordered(
            "diversify json object constructor with column",
            "SELECT id, JSON_OBJECT('id', id, 'total', total, 'status', status) \
             FROM orders WHERE id <= 3 ORDER BY id",
        ),
        ordered(
            "diversify unsigned order id filter",
            "SELECT id, user_id, total FROM orders WHERE id >= 10 ORDER BY id",
        ),
        ordered(
            "diversify min max datetime",
            "SELECT MIN(placed_at), MAX(placed_at), COUNT(*) FROM orders",
        ),
        ordered(
            "null truth tables",
            "SELECT id, note = NULL, note <> NULL, note <=> NULL, NOT (note = NULL) FROM events ORDER BY id",
        ),
        ordered(
            "null truth tables",
            "SELECT id, (note = 'Alpha') AND NULL, (note = 'Alpha') OR NULL, NOT (note = 'Alpha') FROM events ORDER BY id",
        ),
        ordered(
            "null truth tables",
            "SELECT id, note IN ('Alpha', NULL), note NOT IN ('Alpha', NULL) FROM events ORDER BY id",
        ),
        ordered(
            "null truth tables",
            "SELECT id, note IN (SELECT note FROM events WHERE id < 0), note NOT IN (SELECT note FROM events WHERE id < 0) FROM events ORDER BY id",
        ),
        ordered(
            "null truth tables",
            "SELECT id, note IN (SELECT note FROM events WHERE id <= 3), note NOT IN (SELECT note FROM events WHERE id <= 3) FROM events ORDER BY id",
        ),
        ordered(
            "null truth tables",
            "SELECT id, CASE note WHEN NULL THEN 'null' WHEN 'Alpha' THEN 'match' ELSE 'other' END, CASE WHEN note IS NULL THEN 'null' ELSE note END FROM events ORDER BY id",
        ),
        ordered(
            "null truth tables",
            "SELECT id FROM events WHERE NOT (note = 'Alpha' OR note IS NULL) ORDER BY id",
        ),
        ordered(
            "null truth tables",
            "SELECT id, COALESCE(NULLIF(note, 'Alpha'), 'missing'), IFNULL(NULLIF(score, 30), -1) FROM events ORDER BY id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.total > 100 ORDER BY u.id, o.id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id WHERE o.total > 100 ORDER BY u.id, o.id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT u.id, COUNT(*), COUNT(o.id), SUM(o.total), MIN(o.total), MAX(o.total) FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.total > 100 GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT u.id FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.total > 100 WHERE o.id IS NULL ORDER BY u.id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT u.id, COALESCE(SUM(o.total), 0), SUM(CASE WHEN o.id IS NULL THEN 1 ELSE 0 END) FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.total > 100 GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT u.id, COUNT(o.id) FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.total > 100 GROUP BY u.id HAVING COUNT(o.id) = 0 ORDER BY u.id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT o.id, u.id, e.note FROM orders o LEFT JOIN users u ON u.id = o.user_id LEFT JOIN events e ON e.id = u.id AND e.note IS NOT NULL ORDER BY o.id",
        ),
        ordered(
            "outer join null interactions",
            "SELECT u.id, o.id FROM users u LEFT JOIN orders o ON o.user_id = u.id AND 1 = 0 ORDER BY u.id",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT COUNT(*), COUNT(note), COUNT(DISTINCT note), SUM(score), AVG(score), MIN(score), MAX(score) FROM events WHERE id < 0",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT COUNT(*), SUM(total), AVG(total), MIN(placed_at), MAX(status) FROM orders WHERE total < 0",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT note, COUNT(*), SUM(score) FROM events WHERE id < 0 GROUP BY note",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT COUNT(*) FROM orders WHERE id < 0 HAVING COUNT(*) = 0",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT COUNT(*) FROM orders WHERE id < 0 HAVING SUM(total) > 0",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT COUNT(note), SUM(LENGTH(note)), MIN(note), MAX(note) FROM events WHERE note IS NULL",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT active, COUNT(*), COUNT(note), COUNT(DISTINCT note) FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "empty aggregate interactions",
            "SELECT COALESCE(SUM(total), 0), IFNULL(AVG(total), -1) FROM orders WHERE id < 0",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT user_id, SUM(CASE WHEN status = 'shipped' THEN total ELSE 0 END), SUM(CASE WHEN status = 'pending' THEN total END) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT user_id, SUM(DISTINCT total), COUNT(DISTINCT total), MIN(NULLIF(total, 0)) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT id, ROUND(total, -1), TRUNCATE(total, 1), ROUND(-total, 1) FROM orders ORDER BY id",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT id, total BETWEEN 0.01 AND 50.00, total IN (0.00, 0.01, 50.00, NULL) FROM orders ORDER BY id",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT user_id, SUM(total) AS amount FROM orders GROUP BY user_id HAVING SUM(total) BETWEEN 25 AND 1000 ORDER BY amount, user_id",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT id, CASE WHEN total = 0 THEN NULL ELSE total END, COALESCE(NULLIF(total, 0), 1.25) FROM orders ORDER BY id",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT id, CAST(total AS DECIMAL(14,3)), CAST(-total AS DECIMAL(14,1)) FROM orders ORDER BY id",
        ),
        ordered(
            "decimal conditional aggregates",
            "SELECT user_id, ROUND(SUM(total), 1), SUM(ROUND(total, 1)) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, COUNT(note) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM events ORDER BY id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, COUNT(*) OVER (ORDER BY id ROWS BETWEEN 1 FOLLOWING AND 1 FOLLOWING), COUNT(note) OVER (ORDER BY id ROWS BETWEEN 1 FOLLOWING AND 1 FOLLOWING) FROM events ORDER BY id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, MIN(note) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW), MAX(note) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) FROM events ORDER BY id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, LAG(note, 1, 'edge') OVER (ORDER BY id), LEAD(note, 1, 'edge') OVER (ORDER BY id) FROM events ORDER BY id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, FIRST_VALUE(note) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW), LAST_VALUE(note) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) FROM events ORDER BY id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, SUM(total) OVER (PARTITION BY user_id ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM orders ORDER BY id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, SUM(total) OVER (ORDER BY id ROWS BETWEEN 1 FOLLOWING AND 1 FOLLOWING) FROM orders ORDER BY id",
        ),
        ordered(
            "nullable window frames",
            "SELECT id, COUNT(note) OVER (PARTITION BY active), ROW_NUMBER() OVER (PARTITION BY active ORDER BY id DESC) FROM events ORDER BY id",
        ),
        ordered(
            "subquery aggregate interactions",
            "SELECT u.id, (SELECT SUM(o.total) FROM orders o WHERE o.user_id = u.id AND o.total > 100) FROM users u ORDER BY u.id",
        ),
        ordered(
            "subquery aggregate interactions",
            "SELECT u.id, (SELECT COUNT(*) FROM orders o WHERE o.user_id = u.id AND o.total > 100) FROM users u ORDER BY u.id",
        ),
        ordered(
            "subquery aggregate interactions",
            "SELECT u.id FROM users u WHERE NOT EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id AND o.total > 100) ORDER BY u.id",
        ),
        ordered(
            "subquery aggregate interactions",
            "SELECT o.id FROM orders o WHERE o.total > (SELECT AVG(p.total) FROM orders p WHERE p.user_id = o.user_id) ORDER BY o.id",
        ),
        ordered(
            "subquery aggregate interactions",
            "SELECT id FROM users WHERE id NOT IN (SELECT user_id FROM orders WHERE total > 100) ORDER BY id",
        ),
        ordered(
            "subquery aggregate interactions",
            "SELECT u.id FROM users u WHERE EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id AND o.total > 0) AND NOT EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id AND o.status = 'cancelled') ORDER BY u.id",
        ),
        ordered(
            "subquery aggregate interactions",
            "WITH totals AS (SELECT user_id, SUM(total) AS amount FROM orders GROUP BY user_id) SELECT u.id, t.amount FROM users u LEFT JOIN totals t ON t.user_id = u.id AND t.amount > 100 ORDER BY u.id",
        ),
        ordered(
            "subquery aggregate interactions",
            "SELECT d.user_id, d.amount FROM (SELECT user_id, SUM(total) AS amount FROM orders GROUP BY user_id) d WHERE d.amount > 100 ORDER BY d.amount DESC, d.user_id LIMIT 3",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT id, DATE_ADD(placed_at, INTERVAL 1 MONTH), DATE_SUB(placed_at, INTERVAL 1 MONTH) FROM orders ORDER BY id",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT id, LAST_DAY(placed_at), DAYOFMONTH(placed_at), DAYOFYEAR(placed_at) FROM orders ORDER BY id",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT id, DATE(placed_at) = LAST_DAY(placed_at), YEAR(placed_at), QUARTER(placed_at) FROM orders ORDER BY id",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT YEAR(placed_at), MONTH(placed_at), COUNT(*), SUM(total) FROM orders GROUP BY YEAR(placed_at), MONTH(placed_at) ORDER BY YEAR(placed_at), MONTH(placed_at)",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT id FROM orders WHERE placed_at >= '2024-02-29' AND placed_at < DATE_ADD('2024-02-29', INTERVAL 1 DAY) ORDER BY id",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT id, TIMESTAMPDIFF(DAY, placed_at, DATE_ADD(placed_at, INTERVAL 1 MONTH)) FROM orders ORDER BY id",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT id, DATEDIFF(LAST_DAY(placed_at), placed_at) FROM orders ORDER BY id",
        ),
        ordered(
            "calendar boundary interactions",
            "SELECT DATE_ADD('2000-02-29', INTERVAL 100 YEAR), DATE_ADD('2024-01-31', INTERVAL 1 MONTH), DATE_SUB('2024-03-31', INTERVAL 1 MONTH)",
        ),
        ordered(
            "collation expression interactions",
            "SELECT active, COUNT(DISTINCT LOWER(note)), COUNT(DISTINCT UPPER(tag)) FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "collation expression interactions",
            "SELECT id, NULLIF(note, 'ALPHA'), note <=> 'ALPHA' FROM events ORDER BY id",
        ),
        ordered(
            "collation expression interactions",
            "SELECT id FROM events WHERE COALESCE(note, 'Alpha') = 'ALPHA' ORDER BY id",
        ),
        ordered(
            "collation expression interactions",
            "SELECT id, tag = 'red', tag LIKE 'red', tag IN ('red') FROM events ORDER BY id",
        ),
        ordered(
            "collation expression interactions",
            "SELECT a.id, b.id FROM events a JOIN events b ON a.note <=> b.note WHERE a.id <= 3 AND b.id <= 3 ORDER BY a.id, b.id",
        ),
        ordered(
            "collation expression interactions",
            "SELECT id, label = 'STRASSE', label IN ('strasse', 'arger') FROM events ORDER BY id",
        ),
        ordered(
            "collation expression interactions",
            "SELECT id, CONCAT_WS(':', note, tag), CHARACTER_LENGTH(note), LENGTH(note) FROM events ORDER BY id",
        ),
        ordered(
            "collation expression interactions",
            "SELECT id, CASE WHEN note = 'ALPHA' THEN LOWER(note) ELSE UPPER(note) END FROM events ORDER BY id",
        ),
    ]
}

/// Forms that are another way to write something the engine already runs.
#[allow(clippy::too_many_lines)]
fn written_form_cases() -> Vec<OracleCase> {
    let ordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: true,
    };
    vec![
        ordered(
            "mod written as a word",
            "SELECT id, score MOD 7, score MOD -7, id MOD 3 MOD 2, 2 * id MOD 4, id MOD 4 * 2, 1 + id MOD 4, score MOD NULL, (score MOD 0) IS NULL, 0xFF ^ 0xF0 MOD 0x20 FROM events ORDER BY id",
        ),
        ordered(
            "mod written as a word",
            "SELECT id, total MOD 7, total MOD 2.5, -total MOD 4, user_id MOD -2 FROM orders WHERE total MOD 2 < 1 ORDER BY id",
        ),
        ordered(
            "sounds like",
            "SELECT id, name SOUNDS LIKE 'evant-01', note SOUNDS LIKE 'alfa', note SOUNDS LIKE NULL, tag SOUNDS LIKE 'reed' = 1 FROM events ORDER BY id",
        ),
        ordered(
            "sounds like",
            "SELECT e.id, f.id FROM events e JOIN events f ON e.note SOUNDS LIKE f.note AND e.id < f.id ORDER BY 1, 2",
        ),
        ordered(
            "char in a named character set",
            "SELECT id, HEX(CHAR(64 + id USING latin1)), CHAR(64 + id, 97 USING utf8mb4), HEX(CHAR(65, 64 + id USING ucs2)), HEX(CHAR(id, 300 USING utf32)), HEX(CHAR(14990752 USING utf8mb4)) FROM events ORDER BY id",
        ),
        ordered(
            "char over a hex literal",
            "SELECT HEX(CHAR(0x41)), HEX(CHAR(0x4142, 67, b'1000100')), CHAR(0xE4BDA0 USING utf8mb4), HEX(CHAR(0x41 USING ucs2)), HEX(CHAR(0x0102 USING utf32))",
        ),
        ordered(
            "cast to a character set",
            "SELECT id, HEX(CAST(name AS CHAR CHARACTER SET latin1)), HEX(CAST(label AS CHAR(3) CHARSET utf8mb4)), HEX(CAST(name AS CHAR(2) ASCII)), HEX(CAST(label AS CHAR(4) CHARSET binary)), HEX(CAST(name AS CHAR CHARSET binary)), HEX(CAST(id AS CHAR(3) BYTE)) FROM events ORDER BY id",
        ),
        ordered(
            "cast to a character set",
            "SELECT id, CAST(note AS CHAR(4) BINARY) = 'ALPH', CAST(note AS CHAR(4)) = 'ALPH', CAST(note AS CHAR CHARACTER SET latin1 BINARY) = 'BETA', CONVERT(note, CHAR(2) BINARY) = 'al', CAST(tag AS CHAR CHARACTER SET utf8mb4 BINARY) = 'red' FROM events ORDER BY id",
        ),
        ordered(
            "cast to a character set",
            "SELECT id, HEX(CAST(name AS NCHAR)), HEX(CAST(label AS NATIONAL CHAR(2))), HEX(CONVERT(name, CHAR(3) UNICODE)), HEX(CAST(label AS CHAR UNICODE)) FROM events ORDER BY id",
        ),
        ordered(
            "cast to a signed int",
            "SELECT id, CAST(total / 3 AS SIGNED INT), CAST(user_id AS UNSIGNED INTEGER), CONVERT(total, SIGNED INT), CONVERT(user_id, UNSIGNED INT) FROM orders ORDER BY id",
        ),
        ordered(
            "trim with no remove string",
            "SELECT id, CONCAT(':', TRIM(LEADING FROM CONCAT('  ', tag, '  ')), ':', TRIM(TRAILING FROM tag), ':', TRIM(BOTH FROM CONCAT(' ', note, ' ')), ':') FROM events ORDER BY id",
        ),
        ordered("table statement", "TABLE users ORDER BY id"),
        ordered(
            "table statement",
            "SELECT d.id, f.name FROM (TABLE users) AS d JOIN (TABLE users) AS f ON f.id = d.id + 1 WHERE d.id IN (SELECT user_id FROM orders) ORDER BY d.id",
        ),
        ordered(
            "table statement",
            "SELECT 0, 'none' UNION ALL TABLE users ORDER BY 1",
        ),
        ordered(
            "parenthesized table list",
            "SELECT u.id, o.id, e.id FROM users u LEFT JOIN (orders o, events e) ON o.user_id = u.id AND e.id = o.id ORDER BY u.id, o.id",
        ),
        ordered(
            "parenthesized table list",
            "SELECT u.id, v.id, o.id, e.id FROM (users u, users v) JOIN (orders o, events e) ON o.user_id = u.id AND e.id = o.id AND v.id = u.id + 1 ORDER BY 1, 2, 3, 4",
        ),
        ordered(
            "parenthesized table list",
            "SELECT u.id, o.id, e.id, v.id FROM users u LEFT JOIN (orders o, events e, users v) ON o.user_id = u.id AND e.id = o.id AND v.id = e.id ORDER BY 1, 2",
        ),
        ordered(
            "parenthesized table list",
            "SELECT u.id, o.id, e.id FROM users u JOIN (orders o JOIN events e ON e.id = o.id, users v) ON o.user_id = u.id AND v.id = u.id ORDER BY 1, 2",
        ),
        ordered(
            "parenthesized table list",
            "SELECT u.id, o.id FROM users u JOIN (users v, orders o JOIN events e ON e.id = o.id) ON o.user_id = u.id AND v.id = u.id ORDER BY 1, 2",
        ),
        ordered(
            "parentheses around one table",
            "SELECT x.id, x.name FROM (users x) ORDER BY x.id",
        ),
        ordered(
            "parentheses around one table",
            "SELECT u.id, y.id FROM users u JOIN ((orders y)) ON y.user_id = u.id ORDER BY 1, 2",
        ),
        ordered(
            "join condition after a later join",
            "SELECT u.id, o.id, e.id FROM users u LEFT JOIN orders o LEFT JOIN events e ON e.id = o.id ON o.user_id = u.id ORDER BY 1, 2",
        ),
        ordered(
            "join condition after a later join",
            "SELECT u.id, o.id, e.id FROM users u LEFT JOIN orders o JOIN events e ON e.id = o.id ON o.user_id = u.id AND e.score > 40 ORDER BY 1, 2",
        ),
        ordered(
            "join condition after a later join",
            "SELECT COUNT(*), SUM(e.score) FROM users u JOIN orders o JOIN events e JOIN users v ON v.id = e.id ON e.id = o.id ON o.user_id = u.id",
        ),
    ]
}

/// Distinct query shapes covering interactions over the shared typed fixtures.
#[allow(clippy::too_many_lines)]
fn relational_edge_cases() -> Vec<OracleCase> {
    let ordered = |family, sql: &str| OracleCase {
        sql_mode: "",
        family,
        sql: sql.to_owned(),
        ordered: true,
    };
    let unordered = |family, sql: &str| OracleCase {
        ordered: false,
        ..ordered(family, sql)
    };
    vec![
        // EXTRACT keeps a negative time's sign on the microsecond field;
        // the MICROSECOND function does not.
        ordered(
            "negative time microseconds",
            "SELECT EXTRACT(MICROSECOND FROM -111213.5), EXTRACT(MICROSECOND FROM TIME '-00:00:00.5'), MICROSECOND(TIME '-00:00:00.5'), EXTRACT(MICROSECOND FROM '-11:12:13.000001'), EXTRACT(MICROSECOND FROM '-0:0:0.0'), EXTRACT(MICROSECOND FROM -0.5), EXTRACT(MICROSECOND FROM '2001-01-01 00:00:00.5')",
        ),
        ordered(
            "negative time microseconds",
            "SELECT EXTRACT(MICROSECOND FROM '-11:12:13.000001'), EXTRACT(SECOND FROM '-11:12:13'), EXTRACT(HOUR_SECOND FROM TIME '-11:12:13'), EXTRACT(DAY_MICROSECOND FROM '-11:12:13.5')",
        ),
        // A duration's text keeps six fraction digits and rounds on the
        // last digit written, not the seventh; a date and time rounds on
        // the seventh.
        ordered(
            "duration text fraction rounding",
            "SELECT TIME '1:0:0.2323049640' a, CAST('1:0:0.2323049640' AS TIME(6)) b, TIME('1:0:0.2323049640') c, ADDTIME('1:0:0.2323049640', '0') d, MICROSECOND('1:0:0.2323049640') e, TIME '1:0:0.23230449' f, CAST('1:0:0.23230449' AS TIME(6)) g, MICROSECOND('1:0:0.23230449') h",
        ),
        ordered(
            "duration text fraction rounding",
            "SELECT TIME '1:0:0.23230450' a, TIME '1:0:0.23230405' b, TIME '1:0:0.232304999994' c, TIME '1:0:0.2323044' d, TIME '10000.23230405' e, TIME '1 1:0:0.23230405' f, CAST('1:0:0.23230449' AS TIME(3)) g, CAST('1:0:0.23250009' AS TIME(3)) h, CAST('1:0:0.23250009' AS TIME) i, TIME '1:0:0.99999905' j",
        ),
        ordered(
            "duration text fraction rounding",
            "SELECT TIMESTAMP '2001-01-01 1:0:0.23230449' a, TIMESTAMP '2001-01-01 1:0:0.2323049640' b, CAST('2001-01-01 1:0:0.23230405' AS DATETIME(6)) c, TIME('2001-01-01 1:0:0.23230405') d, CAST('2001-01-01 1:0:0.23230405' AS TIME(6)) e",
        ),
        ordered(
            "duration text fraction rounding",
            "SELECT CAST(101.23230405 AS TIME(6)) a, CAST('101.23230405' AS TIME(6)) b, SEC_TO_TIME('1.23230405') c, TIMEDIFF('1:0:0.23230405', '0:0:0') d, TIME_TO_SEC('1:0:0.99999905') e, HOUR('1:59:59.99999905') f",
        ),
        ordered(
            "duration text fraction rounding",
            "SELECT CAST('1:0:0.2324995' AS TIME(3)) a, CAST('1:0:0.23249950' AS TIME(3)) b, CAST('1:0:0.23249905' AS TIME(3)) c, CAST('1:0:0.2324995' AS TIME) d, CAST('1:0:0.49999995' AS TIME) e, CAST('1:0:0.4999995' AS TIME(1)) f, TIME '1:59:59.99999995' i, TIME '-1:59:59.99999995' j",
        ),
        ordered(
            "duration text fraction rounding",
            "SELECT CAST('-0:0:0.9999995' AS TIME(2)) g, CAST('1:0:0.2324994' AS TIME(3)) h, CAST('838:59:58.9999995' AS TIME(2)) i, CAST('2001-01-01 1:0:0.2324995' AS TIME(3)) j, CAST('1:0:0.2325' AS TIME(3)) k, CAST('1:0:0.99949995' AS TIME(3)) l",
        ),
        // A clock with a fraction and text after a space is a duration,
        // not a date whose year, month and day are its fields.
        ordered(
            "duration text with trailing text",
            "SELECT ADDTIME('-01:01:01.01 GGG', '-23:59:59.1') a, ADDTIME('01:01:01.01 GGG', '23:59:59.1') b, SUBTIME('-01:01:01.01 GGG', '23:59:59.1') c, TIMEDIFF('-01:01:01.01 GGG', '23:59:59.1') d, ADDTIME('2001-01-01 01:01:01.01 GGG', '23:59:59.1') e, TIME('01:01:01.01 GGG') f, TIME('01:01:01 01:01:01') g",
        ),
        // A DECIMAL in a bit operator is read as a signed integer.
        ordered(
            "decimal bit operands",
            "SELECT 9999999999999999999999999999999999999999999 | 0, 99999999999999999999 | 0, 9999999999999999999999999999999999999999999 ^ 0, ~9999999999999999999999999999999999999999999, 9999999999999999999999999999999999999999999 << 0, BIT_COUNT(9999999999999999999999999999999999999999999), -9999999999999999999999999999999999999999999 | 0, 18446744073709551615.0 | 0, 9223372036854775808.0 | 0",
        ),
        ordered(
            "decimal bit operands",
            "SELECT 1.5 | 0, 2.5 | 0, -1.5 | 0, 1.5 ^ 1, ~1.5, 1.5 << 1, 1 << 1.5, BIT_COUNT(7.5), BIT_COUNT(99999999999999999999.5), 9223372036854775807.4 | 0, 9223372036854775807.5 | 0, -9223372036854775808.5 | 0, (1.5 + 99999999999999999999) | 0, 99999999999999999999 >> 1, 1 | 99999999999999999999, 99999999999999999999 & 99999999999999999999",
        ),
        // A decimal literal holds nine groups of nine digits: past them the
        // whole part is the largest DECIMAL and the fraction is cut.
        ordered(
            "decimal literal capacity",
            "SELECT 1234567890123456789012345678901234567890123456789012345678901234567890123456789012 AS x, -1234567890123456789012345678901234567890123456789012345678901234567890123456789012 AS y, 123456789012345678901234567890123456789012345678901234567890123456789012345678901 AS z",
        ),
        ordered(
            "decimal literal capacity",
            "SELECT 0.1234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890 AS a, 1234567890.1234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890 AS b, 12345678901234567890123456789012345678901234567890.12345678901234567890123456789012345678901234567890 AS c, 1234567890123456789012345678901234567890123456789012345678901234567890123.5 AS d",
        ),
        // CHAR reads an unintroduced hex or bit literal as a number.
        ordered(
            "char of hex and bit literals",
            "SELECT HEX(CHAR(0x41)), HEX(CHAR(0x41, 0x4243)), HEX(CHAR(0x41, 66, '67', 0x00)), HEX(CHAR(0xff,0x8f)), HEX(CHAR(b'1000001')), HEX(CHAR(x'41')), HEX(CHAR(_binary 0x41)), HEX(CHAR(0x4142434445464748)), HEX(CHAR(x'4142'))",
        ),
        // Two text keys: a group shows the spellings of its own first row,
        // not the first spelling met of each key's collation class.
        ordered(
            "two text keys keep each group's spelling",
            "SELECT note, name, COUNT(*) FROM events GROUP BY note, name ORDER BY name",
        ),
        ordered(
            "two text keys keep each group's spelling",
            "SELECT DISTINCT note, name FROM events ORDER BY name",
        ),
        ordered(
            "two text keys keep each group's spelling",
            "SELECT name, note, SUM(score) FROM events WHERE note IS NOT NULL GROUP BY name, note ORDER BY name",
        ),
        ordered(
            "two text keys keep each group's spelling",
            "SELECT note, name, MIN(score), MAX(id) FROM events WHERE id > 1 GROUP BY note, name ORDER BY name",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT id, JSON_EXTRACT(meta, '$.missing'), JSON_TYPE(JSON_EXTRACT(meta, '$.missing')), JSON_LENGTH(meta, '$.missing') FROM orders ORDER BY id",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT id, meta IS NULL, JSON_EXTRACT(meta, '$.tags') IS NULL, JSON_LENGTH(meta, '$.tags') FROM orders ORDER BY id",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT id, JSON_CONTAINS_PATH(meta, 'one', '$.tags', '$.missing'), JSON_CONTAINS_PATH(meta, 'all', '$.tags', '$.missing') FROM orders ORDER BY id",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT id, JSON_EXTRACT(meta, '$.items[0]'), JSON_EXTRACT(meta, '$.items[99]') FROM orders ORDER BY id",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT user_id, COUNT(meta), COUNT(JSON_EXTRACT(meta, '$.missing')), SUM(JSON_LENGTH(meta, '$.items')) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT id FROM orders WHERE JSON_LENGTH(meta, '$.items') = 0 OR meta IS NULL ORDER BY id",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT id, COALESCE(JSON_UNQUOTE(JSON_EXTRACT(meta, '$.tags[0]')), 'empty') FROM orders ORDER BY id",
        ),
        ordered(
            "json missing and null interactions",
            "SELECT JSON_TYPE('null'), JSON_EXTRACT('null', '$') IS NULL, JSON_EXTRACT('{}', '$.x') IS NULL, JSON_UNQUOTE(JSON_EXTRACT('{\"x\":null}', '$.x'))",
        ),
        // `note` holds 'Alpha' and 'alpha' deliberately, and the column
        // collates them equal. A set operation that DEDUPES or MATCHES them
        // therefore has to return one of two spellings, and which one is the
        // engine's business: MySQL answers 8.0 one way and 8.4 the other, so
        // comparing the raw column here asks a question with two right
        // answers. LOWER leaves the multiplicity and the NULL handling these
        // cases exist for, and removes the choice. UNION ALL below keeps the
        // raw column: it returns every row as written and picks nothing.
        unordered(
            "set multiplicity and null interactions",
            "SELECT LOWER(note) FROM events WHERE id <= 3 UNION SELECT LOWER(note) FROM events WHERE id >= 8",
        ),
        unordered(
            "set multiplicity and null interactions",
            "SELECT note FROM events WHERE id <= 3 UNION ALL SELECT note FROM events WHERE id >= 8",
        ),
        unordered(
            "set multiplicity and null interactions",
            "SELECT LOWER(note) FROM events WHERE id <= 6 INTERSECT ALL SELECT LOWER(note) FROM events WHERE id >= 3",
        ),
        unordered(
            "set multiplicity and null interactions",
            "SELECT note FROM events WHERE id <= 6 EXCEPT ALL SELECT note FROM events WHERE id >= 3",
        ),
        unordered(
            "set multiplicity and null interactions",
            "SELECT note FROM events WHERE id < 0 UNION SELECT note FROM events WHERE note IS NULL",
        ),
        unordered(
            "set multiplicity and null interactions",
            "SELECT note FROM events WHERE note IS NULL INTERSECT SELECT note FROM events WHERE id = 3",
        ),
        unordered(
            "set multiplicity and null interactions",
            "SELECT note FROM events WHERE note IS NULL EXCEPT ALL SELECT note FROM events WHERE id = 3",
        ),
        unordered(
            "set multiplicity and null interactions",
            "SELECT COUNT(*), COUNT(d.note) FROM (SELECT note FROM events UNION ALL SELECT note FROM events WHERE note IS NULL) d",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT id, note FROM events ORDER BY note IS NULL, note, id LIMIT 3 OFFSET 2",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT id FROM events ORDER BY id LIMIT 0",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT id FROM events ORDER BY id LIMIT 3 OFFSET 10",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT d.id FROM (SELECT id FROM events ORDER BY id DESC LIMIT 4) d ORDER BY d.id",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT d.id FROM (SELECT id FROM events ORDER BY id LIMIT 4 OFFSET 3) d WHERE d.id % 2 = 0 ORDER BY d.id",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT COUNT(*), SUM(d.total) FROM (SELECT total FROM orders ORDER BY total DESC, id LIMIT 3) d",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT user_id, COUNT(*) AS n FROM orders GROUP BY user_id ORDER BY n DESC, user_id LIMIT 3 OFFSET 1",
        ),
        ordered(
            "derived limit boundaries",
            "SELECT DISTINCT active FROM events ORDER BY active DESC LIMIT 1 OFFSET 1",
        ),
        ordered(
            "cte reuse and composition",
            "WITH selected AS (SELECT id, active FROM events WHERE id <= 4) SELECT a.id, b.id FROM selected a JOIN selected b ON a.active = b.active ORDER BY a.id, b.id",
        ),
        ordered(
            "cte reuse and composition",
            "WITH grouped AS (SELECT user_id, SUM(total) AS amount FROM orders GROUP BY user_id), selected AS (SELECT user_id FROM grouped WHERE amount > 100) SELECT u.id FROM users u JOIN selected s ON s.user_id = u.id ORDER BY u.id",
        ),
        ordered(
            "cte reuse and composition",
            "WITH empty_rows AS (SELECT id FROM events WHERE id < 0) SELECT COUNT(*) FROM empty_rows",
        ),
        ordered(
            "cte reuse and composition",
            "WITH empty_rows AS (SELECT id FROM events WHERE id < 0) SELECT u.id, e.id FROM users u LEFT JOIN empty_rows e ON e.id = u.id ORDER BY u.id",
        ),
        ordered(
            "cte reuse and composition",
            "WITH totals AS (SELECT user_id, SUM(total) AS amount FROM orders GROUP BY user_id) SELECT MAX(amount), MIN(amount), COUNT(*) FROM totals",
        ),
        ordered(
            "cte reuse and composition",
            "WITH notes AS (SELECT id, note FROM events WHERE note IS NULL) SELECT id FROM notes UNION ALL SELECT id FROM notes ORDER BY id",
        ),
        ordered(
            "cte reuse and composition",
            "WITH ranked AS (SELECT id, user_id, ROW_NUMBER() OVER (PARTITION BY user_id ORDER BY total DESC, id) AS rn FROM orders) SELECT id, user_id FROM ranked WHERE rn = 1 ORDER BY user_id",
        ),
        ordered(
            "cte reuse and composition",
            "WITH subset AS (SELECT id, note FROM events ORDER BY id DESC LIMIT 3) SELECT COUNT(*), COUNT(note) FROM subset",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT active, GROUP_CONCAT(note ORDER BY id SEPARATOR '|') FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT user_id, GROUP_CONCAT(id, ':', status ORDER BY total DESC, id SEPARATOR '|') FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT GROUP_CONCAT(note ORDER BY id), GROUP_CONCAT(COALESCE(note, 'missing') ORDER BY id) FROM events WHERE note IS NULL",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT GROUP_CONCAT(name ORDER BY id) FROM events WHERE id < 0",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT user_id, GROUP_CONCAT(CASE WHEN total > 100 THEN id END ORDER BY id) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT u.id, GROUP_CONCAT(o.id ORDER BY o.id) FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.total > 100 GROUP BY u.id ORDER BY u.id",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT active, GROUP_CONCAT(DISTINCT score ORDER BY score DESC SEPARATOR ':') FROM events GROUP BY active ORDER BY active",
        ),
        ordered(
            "ordered concatenation interactions",
            "SELECT GROUP_CONCAT(name ORDER BY id DESC SEPARATOR '') FROM events WHERE id <= 3",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT id, RANK() OVER (ORDER BY active), DENSE_RANK() OVER (ORDER BY active) FROM events ORDER BY id",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT id, COUNT(*) OVER (ORDER BY active RANGE BETWEEN CURRENT ROW AND CURRENT ROW) FROM events ORDER BY id",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT id, SUM(score) OVER (ORDER BY active RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM events ORDER BY id",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT id, NTILE(3) OVER (PARTITION BY active ORDER BY id) FROM events ORDER BY id",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT id, LAG(total, 2, -1) OVER (PARTITION BY user_id ORDER BY id), LEAD(total, 2, -1) OVER (PARTITION BY user_id ORDER BY id) FROM orders ORDER BY id",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT id, COUNT(*) OVER (PARTITION BY user_id), MIN(total) OVER (PARTITION BY user_id), MAX(total) OVER (PARTITION BY user_id) FROM orders ORDER BY id",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT id, ROW_NUMBER() OVER (ORDER BY id) FROM orders WHERE total > 100 ORDER BY id",
        ),
        ordered(
            "window peer and partition interactions",
            "SELECT user_id, COUNT(*) AS n, RANK() OVER (ORDER BY COUNT(*) DESC) FROM orders GROUP BY user_id ORDER BY user_id",
        ),
        ordered(
            "enum relational interactions",
            "SELECT status, COUNT(*), MIN(id), MAX(id) FROM orders GROUP BY status ORDER BY status DESC",
        ),
        ordered(
            "enum relational interactions",
            "SELECT id, status = 'shipped', status = 3, status IN ('pending', 'delivered', NULL) FROM orders ORDER BY id",
        ),
        ordered(
            "enum relational interactions",
            "SELECT id, CAST(status AS CHAR), CAST(status AS UNSIGNED), status + 0 FROM orders ORDER BY id",
        ),
        ordered(
            "enum relational interactions",
            "SELECT a.id, b.id FROM orders a JOIN orders b ON a.status = b.status WHERE a.id <= 4 AND b.id <= 4 ORDER BY a.id, b.id",
        ),
        ordered(
            "enum relational interactions",
            "SELECT u.id, o.status, o.status IS NULL FROM users u LEFT JOIN orders o ON o.user_id = u.id AND o.total > 100 ORDER BY u.id, o.id",
        ),
        ordered(
            "enum relational interactions",
            "SELECT id FROM orders WHERE status <> 'pending' AND status NOT IN ('cancelled', 'delivered') ORDER BY status, id",
        ),
        ordered(
            "enum relational interactions",
            "SELECT COUNT(DISTINCT status), COUNT(DISTINCT CAST(status AS CHAR)) FROM orders",
        ),
        ordered(
            "enum relational interactions",
            "SELECT id, ROW_NUMBER() OVER (PARTITION BY status ORDER BY id) FROM orders ORDER BY id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id, b.id FROM events a JOIN events b ON a.note = b.note WHERE a.id <= 3 AND b.id <= 3 ORDER BY a.id, b.id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id, b.id FROM events a LEFT JOIN events b ON a.note = b.note AND b.id <= 3 WHERE a.id <= 3 ORDER BY a.id, b.id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id, b.id FROM events a LEFT JOIN events b ON a.note <=> b.note AND b.id <= 3 WHERE a.id <= 3 ORDER BY a.id, b.id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id, COUNT(b.id) FROM events a LEFT JOIN events b ON a.note <=> b.note GROUP BY a.id ORDER BY a.id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id FROM events a WHERE EXISTS (SELECT 1 FROM events b WHERE b.note <=> a.note AND b.id <> a.id) ORDER BY a.id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id, b.id FROM events a JOIN events b ON a.note <=> b.note AND a.active = b.active WHERE a.id <= 3 ORDER BY a.id, b.id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id, b.id FROM events a CROSS JOIN events b WHERE a.id <= 2 AND b.id <= 3 AND NOT (a.note <=> b.note) ORDER BY a.id, b.id",
        ),
        ordered(
            "null safe relational joins",
            "SELECT a.id FROM events a WHERE NOT EXISTS (SELECT 1 FROM events b WHERE b.note = a.note) ORDER BY a.id",
        ),
        ordered(
            "string boundary composition",
            "SELECT id, SUBSTRING(note, -2), SUBSTRING(note, 0), SUBSTRING(note, 2, 0) FROM events ORDER BY id",
        ),
        ordered(
            "string boundary composition",
            "SELECT id, LOCATE('a', note), INSTR(note, 'a'), REPLACE(note, 'a', 'X') FROM events ORDER BY id",
        ),
        ordered(
            "string boundary composition",
            "SELECT id, LEFT(note, 2), RIGHT(note, 2), REVERSE(note) FROM events ORDER BY id",
        ),
        ordered(
            "string boundary composition",
            "SELECT id, LPAD(note, 3, 'xy'), RPAD(note, 7, 'xy') FROM events ORDER BY id",
        ),
        ordered(
            "string boundary composition",
            "SELECT id, CONCAT(note, ':', tag), CONCAT_WS(':', note, NULL, tag) FROM events ORDER BY id",
        ),
        ordered(
            "string boundary composition",
            "SELECT id, CHAR_LENGTH(label), LENGTH(label), HEX(label) FROM events ORDER BY id",
        ),
        ordered(
            "string boundary composition",
            "SELECT id, TRIM(tag), LENGTH(tag), LENGTH(TRIM(tag)) FROM events ORDER BY id",
        ),
        ordered(
            "string boundary composition",
            "SELECT SUBSTRING('abc', -9), SUBSTRING('abc', 9), LPAD('abc', 5, ''), RPAD('abc', 0, 'x')",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT ABS(NULL), ROUND(NULL, 2), TRUNCATE(NULL, 2), MOD(NULL, 3), POWER(NULL, 2)",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT DATE(NULL), YEAR(NULL), MONTH(NULL), LAST_DAY(NULL), DATEDIFF(NULL, '2024-01-01')",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT DATE_ADD(NULL, INTERVAL 1 DAY), DATE_SUB('2024-01-01', INTERVAL NULL DAY), TIMESTAMPDIFF(DAY, NULL, '2024-01-01')",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT id, ABS(-total), SIGN(total), NULLIF(total, 0) IS NULL FROM orders ORDER BY id",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT id, MOD(score, 30), MOD(-score, 30), MOD(score, -30) FROM events ORDER BY id",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT id, IF(note IS NULL, score, NULL), COALESCE(NULL, note, name), NULLIF(note, note) FROM events ORDER BY id",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT id, DATE_FORMAT(placed_at, '%Y-%m-%d'), EXTRACT(HOUR FROM placed_at), EXTRACT(MINUTE FROM placed_at) FROM orders ORDER BY id",
        ),
        ordered(
            "numeric and temporal null propagation",
            "SELECT id, TIMESTAMPDIFF(SECOND, placed_at, DATE_ADD(placed_at, INTERVAL 1 DAY)), DATEDIFF(DATE_ADD(placed_at, INTERVAL 1 DAY), placed_at) FROM orders ORDER BY id",
        ),
        // A join whose only link is an inequality sorts its right side and
        // searches it: decimals, date-times of unlike precision, text under
        // each collation, two bounded right columns, NULLs and duplicates
        // on both sides, a right side with no rows.
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.frac > x.frac AND y.frac <= x.frac + 2.5 ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON y.frac BETWEEN x.frac - 0.01 AND x.frac + 0.01 ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.frac > x.n AND y.frac <= x.u ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.whole < x.frac AND y.whole >= x.frac - 3 ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON y.whole > x.whole AND y.whole <= x.whole + 2 ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.frac >= x.whole ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT o.id, p.id FROM orders o JOIN orders p ON p.total > o.total AND p.total < o.total * 2 ORDER BY o.id, p.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.dt3 >= x.dt0 AND y.dt3 < x.dt0 + INTERVAL 1 DAY ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON y.dt6 > x.dt3 AND y.dt6 <= x.dt3 + INTERVAL 1 SECOND ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.dt0 >= x.day AND y.dt0 < x.day + INTERVAL 400 DAY ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.day > x.day AND y.day <= x.day + INTERVAL 1 YEAR ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.dt3 > x.dt6 ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.stamp >= x.dt6 AND y.stamp < x.dt6 + INTERVAL 1 DAY ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT o.id, p.id FROM orders o JOIN orders p ON p.placed_at > o.placed_at AND p.placed_at <= o.placed_at + INTERVAL 45 DAY ORDER BY o.id, p.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.txt > x.txt AND y.txt <= CONCAT(x.txt, 'z') ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON y.txt >= x.txt AND y.txt <= x.txt AND y.id <> x.id ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.fixed > x.fixed ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM events x JOIN events y ON y.tag >= x.tag AND y.tag <= x.tag AND y.id <> x.id ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM events x JOIN events y ON y.label > x.label AND y.label <= CONCAT(x.label, 'z') ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM events x LEFT JOIN events y ON y.note > x.note AND y.name < x.name ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM events x JOIN events y ON y.note BETWEEN x.note AND CONCAT(x.note, 'a') AND y.id > x.id ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON x.frac BETWEEN y.frac - 1 AND y.frac + 1 ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON x.n BETWEEN y.n AND y.u ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON x.dt3 BETWEEN y.dt0 AND y.dt6 ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN bounds y ON y.n < x.n AND y.frac > x.frac ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON y.txt < x.txt AND y.day > x.day ORDER BY x.id, y.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN (SELECT id, frac FROM bounds WHERE id > 100) y ON y.frac >= x.frac AND y.frac < x.frac + 1 ORDER BY x.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, y.id FROM bounds x JOIN (SELECT id, dt3 FROM bounds WHERE id > 100) y ON y.dt3 >= x.dt0 ORDER BY x.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id FROM bounds x WHERE EXISTS (SELECT 1 FROM bounds y WHERE y.frac > x.frac AND y.frac < x.frac + 1) ORDER BY x.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id FROM bounds x WHERE NOT EXISTS (SELECT 1 FROM bounds y WHERE y.dt3 > x.dt0 AND y.dt3 < x.dt0 + INTERVAL 300 DAY) ORDER BY x.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id FROM events x WHERE NOT EXISTS (SELECT 1 FROM events y WHERE y.note > x.note) ORDER BY x.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT COUNT(*) FROM bounds x JOIN bounds y ON y.frac > x.frac AND y.frac <= x.frac + 2.5",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, COUNT(y.id), COUNT(*) FROM bounds x LEFT JOIN bounds y ON y.frac >= x.frac GROUP BY x.id ORDER BY x.id",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT COUNT(*), COUNT(y.note) FROM events x JOIN events y ON y.tag > x.tag",
        ),
        ordered(
            "inequality join sorted search",
            "SELECT x.id, COUNT(y.id) FROM bounds x LEFT JOIN bounds y ON y.dt6 > x.dt6 GROUP BY x.id ORDER BY x.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT x.id, y.id FROM events x LEFT JOIN orders y ON y.user_id > x.id AND y.user_id <= x.id + 2 AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = x.id AND u.name > 'user-05') ORDER BY x.id, y.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT x.id, y.id FROM events x LEFT JOIN orders y ON y.total > x.score AND y.total < x.score * 3 AND x.id NOT IN (SELECT o.user_id FROM orders o WHERE o.total > 20) ORDER BY x.id, y.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON y.dt3 >= x.dt0 AND y.dt3 < x.dt0 + INTERVAL 400 DAY AND EXISTS (SELECT 1 FROM bounds z WHERE z.n = x.n AND z.frac < y.frac) ORDER BY x.id, y.id",
        ),
        ordered(
            "outer join-condition subquery",
            "SELECT x.id, y.id FROM bounds x LEFT JOIN bounds y ON x.frac BETWEEN y.frac - 1 AND y.frac + 1 AND y.txt NOT IN (SELECT z.txt FROM bounds z WHERE z.id > x.id AND z.txt IS NOT NULL) ORDER BY x.id, y.id",
        ),
        // A DISTINCT subquery correlated inside its own join's ON: the
        // members, the existence and the one-row value are those of the
        // rows DISTINCT keeps, with NULL members, duplicates and an inner
        // side that matches nothing.
        ordered(
            "distinct correlated subquery",
            "SELECT u.id, u.id IN (SELECT DISTINCT o.user_id FROM orders o JOIN events e ON e.id = o.id AND o.user_id = u.id) FROM users u ORDER BY u.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT u.id, u.id NOT IN (SELECT DISTINCT o.user_id FROM orders o JOIN events e ON e.id = o.id AND o.user_id = u.id + 100) FROM users u ORDER BY u.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT x.id, x.id IN (SELECT DISTINCT y.n FROM bounds y JOIN bounds z ON z.id = y.id AND y.u = x.u), x.id NOT IN (SELECT DISTINCT y.n FROM bounds y JOIN bounds z ON z.id = y.id AND y.u = x.u) FROM bounds x ORDER BY x.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT e.id, e.score NOT IN (SELECT DISTINCT b.n FROM bounds b JOIN events f ON f.id = b.id AND f.active = e.active) FROM events e ORDER BY e.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT u.id, (SELECT DISTINCT o.user_id FROM orders o JOIN events e ON e.id = o.id AND o.user_id = u.id) FROM users u ORDER BY u.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT u.id, (SELECT DISTINCT o.total - o.total FROM orders o JOIN events e ON e.id = o.id AND o.user_id = u.id) FROM users u ORDER BY u.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT u.id, DATE('2024-01-15') IN (SELECT DISTINCT DATE(o.placed_at) FROM orders o JOIN users v ON v.id = o.user_id AND o.user_id = u.id), EXISTS (SELECT DISTINCT o.status, v.name FROM orders o JOIN users v ON v.id = o.user_id AND o.user_id = u.id WHERE o.total > 20) FROM users u ORDER BY u.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT e.id, e.note IN (SELECT DISTINCT f.note FROM events f JOIN users u ON u.id = f.id AND f.active = e.active) FROM events e ORDER BY e.id",
        ),
        ordered(
            "distinct correlated subquery",
            "SELECT u.id FROM users u WHERE u.id NOT IN (SELECT DISTINCT o.user_id FROM orders o JOIN events e ON e.id = o.id AND o.user_id = u.id AND e.score > 20) ORDER BY u.id",
        ),
    ]
}

#[test]
fn documented_rejects_stay_explicit() {
    let events_schema = events_schema().expect("events schema");
    let users_schema = users_schema().expect("users schema");
    let orders_schema = orders_schema().expect("orders schema");
    let events_directory = tempfile::tempdir().expect("events dir");
    let users_directory = tempfile::tempdir().expect("users dir");
    let orders_directory = tempfile::tempdir().expect("orders dir");
    let mut events = TableStore::open(
        events_directory.path(),
        events_schema.clone(),
        StoreOptions::default(),
    )
    .expect("open events");
    let mut users = TableStore::open(
        users_directory.path(),
        users_schema.clone(),
        StoreOptions::default(),
    )
    .expect("open users");
    let mut orders = TableStore::open(
        orders_directory.path(),
        orders_schema.clone(),
        StoreOptions::default(),
    )
    .expect("open orders");
    events
        .ingest((1..=10).map(event_row).collect())
        .expect("ingest events");
    users
        .ingest((1..=8).map(user_row).collect())
        .expect("ingest users");
    orders.ingest(order_rows()).expect("ingest orders");
    let bounds_directory = tempfile::tempdir().expect("boundary directory");
    let mut bounds = TableStore::open(
        bounds_directory.path(),
        oracle_boundaries::schema(),
        StoreOptions::default(),
    )
    .expect("boundary store");
    bounds
        .ingest(oracle_boundaries::rows())
        .expect("boundary rows");
    let bounds_snapshot = bounds.snapshot();
    let events_snapshot = events.snapshot();
    let users_snapshot = users.snapshot();
    let orders_snapshot = orders.snapshot();
    let catalog = catalog(events_schema, users_schema, orders_schema).expect("catalog");
    let provider = SnapshotScanProvider::new([
        (DATABASE_ID, EVENTS_ID, &events_snapshot),
        (DATABASE_ID, USERS_ID, &users_snapshot),
        (DATABASE_ID, ORDERS_ID, &orders_snapshot),
        (DATABASE_ID, TableId::new(4), &bounds_snapshot),
    ])
    .expect("provider");

    for (family, sql, needle) in reject_cases()
        .into_iter()
        .chain(oracle_lateral::rejects())
        .chain(oracle_operators::REFUSED.iter().copied())
    {
        let error = match execute_pintail(sql, &catalog, &provider) {
            Ok(rows) => panic!(
                "{family}: expected reject for `{sql}`, got {} row(s)",
                rows.len()
            ),
            Err(error) => error,
        };
        let lower = error.to_ascii_lowercase();
        let ok = needle.is_empty()
            || needle
                .split('|')
                .any(|part| lower.contains(&part.to_ascii_lowercase()));
        assert!(
            ok,
            "{family}: error `{error}` missing needle `{needle}` for `{sql}`"
        );
    }

    // A connection whose character set is carried under another's
    // collation has no collation to report; a column still has its own.
    pintail_sql::set_session_collation_named(false);
    let literal = execute_pintail("SELECT COLLATION('a')", &catalog, &provider);
    let column = execute_pintail("SELECT CHARSET(tag) FROM events", &catalog, &provider);
    pintail_sql::set_session_collation_named(true);
    assert!(
        literal.is_err_and(|error| error.contains("carried under another name")),
        "an unnamed connection collation must not be reported"
    );
    assert_eq!(column.map(|rows| rows.len()), Ok(10));
}

/// Shapes that must fail closed (explicit error), never return a plausible
/// wrong result. Needles are matched case-insensitively on the error string.
#[allow(clippy::too_many_lines)] // one table of shapes
fn reject_cases() -> Vec<(&'static str, &'static str, &'static str)> {
    // A truth value beside JSON that is not written there as one: MySQL
    // decides its JSON type by rules not followed here, so it is refused
    // rather than compared as a JSON number. (A table-less subquery, an
    // alias and GREATEST beside JSON are answered now, held to MySQL by the
    // JSON truth sweep.)
    const JSON_TRUTH: &str = "does not accept|invalid scalar function";
    vec![
        (
            "reject json beside an indirect truth value",
            "SELECT meta = (SELECT user_id > 2 FROM orders LIMIT 1) FROM orders",
            JSON_TRUTH,
        ),
        (
            // A JSON bound beside text: MySQL's common type there is not
            // followed.
            "reject json beside an indirect truth value",
            "SELECT CAST('5' AS JSON) BETWEEN CAST('1' AS JSON) AND '9'",
            JSON_TRUTH,
        ),
        (
            // NULLIF over JSON reads its first argument twice.
            "reject json beside an indirect truth value",
            "SELECT NULLIF(CAST(RAND() > 2 AS JSON), TRUE)",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "SELECT meta = (1 = ANY (SELECT 1)) FROM orders",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "SELECT meta = (2 > ALL (SELECT 1)) FROM orders",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "SELECT meta = (id IN (SELECT user_id FROM orders)) FROM orders",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "SELECT t.j = t.f FROM (SELECT meta AS j, user_id > 2 AS f FROM orders) t",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "WITH t AS (SELECT meta AS j, user_id > 2 AS f FROM orders) SELECT j = f FROM t",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "SELECT meta = IF(user_id > 2, TRUE, FALSE) FROM orders",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "SELECT meta = COALESCE(user_id > 2, FALSE) FROM orders",
            JSON_TRUTH,
        ),
        (
            "reject json beside an indirect truth value",
            "SELECT meta = COALESCE((meta IS NULL AND meta IS NULL) OR id = user_id, FALSE) FROM orders",
            JSON_TRUTH,
        ),
        (
            // Saved and resumed alternatives past the limit, as in MySQL.
            "reject regex search past the backtracking limit",
            "SELECT REGEXP_LIKE(REPEAT('x', 2000), '(?=x)x+y')",
            "timeout exceeded in regular expression match",
        ),
        (
            "reject regex search past the backtracking limit",
            "SELECT REGEXP_LIKE(REPEAT('x', 1000), '^(?=x)x*x*x*y')",
            "timeout exceeded in regular expression match",
        ),
        (
            // Little saved, but the text read again from every position.
            "reject regex search past the step limit",
            "SELECT REGEXP_LIKE(REPEAT('x', 200000), '(?>x*)y')",
            "timeout exceeded in regular expression match",
        ),
        (
            // A count no pattern may name, whichever matcher would run it.
            "reject regex count past the limit",
            "SELECT REGEXP_LIKE('a', '(?=a)(?:(?:){2000000000}){2000000000}')",
            "decimal number in regular expression is too large",
        ),
        (
            "reject regex count past the limit",
            "SELECT REGEXP_LIKE(name, 'a{16777216}') FROM events",
            "decimal number in regular expression is too large",
        ),
        (
            "reject regex count past the limit",
            "SELECT REGEXP_LIKE(name, '^{0,2000000000}a') FROM events",
            "decimal number in regular expression is too large",
        ),
        (
            // Past the range once rounded to microseconds.
            "reject time literal past the range",
            "SELECT TIME '838:59:59.00000005'",
            "incorrect time value: '838:59:59.00000005'",
        ),
        (
            "reject time literal past the range",
            "SELECT id FROM events WHERE TIME '839:00:00' > '00:00:00'",
            "incorrect time value: '839:00:00'",
        ),
        (
            "reject time literal that is not a time",
            "SELECT TIME '10:00:00x'",
            "incorrect time value",
        ),
        (
            // A negation is a computation, and its double has no BIGINT.
            "reject computed double past the integer range",
            "SELECT MAKETIME(-1e30, 0, 0)",
            "bigint value is out of range in '-(1e30)'",
        ),
        (
            "reject computed double past the integer range",
            "SELECT CAST(0 - 1e30 AS SIGNED)",
            "bigint value is out of range",
        ),
        (
            "reject computed double past the integer range",
            "SELECT id, LEFT(name, score * 1e300) FROM events",
            "bigint value is out of range",
        ),
        (
            // A column's negation is a BIGINT, and 2^64 - 1 has none.
            "reject negated unsigned column past the signed range",
            "SELECT id, -u FROM bounds",
            "out of range",
        ),
        (
            // A look-behind has to know how far back it may read.
            "reject unbounded regex look-behind",
            "SELECT REGEXP_LIKE(name, '(?<=e*)v') FROM events",
            "look-behind assertion exceeds the limit",
        ),
        (
            // Backtracking that does not end stops at the matcher's limit.
            "reject runaway regex backtracking",
            "SELECT REGEXP_LIKE(REPEAT('a', 40), '(a+)+\\\\1b')",
            "timeout exceeded in regular expression",
        ),
        (
            "reject regex back-reference to a missing group",
            "SELECT REGEXP_LIKE(name, '(e)\\\\2') FROM events",
            "invalid back-reference",
        ),
        (
            // A grapheme cluster is not read by either matcher.
            "reject regex grapheme cluster escape",
            "SELECT REGEXP_LIKE(name, '(?=e)\\\\X') FROM events",
            "illegal argument to a regular expression",
        ),
        (
            // Answered a batch at a time, a scalar subquery of two rows is
            // still the error of the row that asked.
            "reject batched scalar subquery of two rows",
            "SELECT u.id, (SELECT o.total FROM orders o JOIN users v ON v.id = o.user_id \
             WHERE o.user_id = u.id) FROM users u ORDER BY u.id",
            "scalar subquery|more than",
        ),
        (
            // A JSON window key partitions by the JSON ladder; text that is
            // not JSON fails as it does in MySQL.
            "reject json window key over text that is not json",
            "SELECT ROW_NUMBER() OVER (PARTITION BY JSON_EXTRACT(note, '$.a')) FROM events",
            "json|invalid",
        ),
        // A table function reads the relations before it, never one after
        // it and never an enclosing query; a column type no JSON value is
        // stored into here is refused by name.
        (
            "reject json table reading a later relation",
            "SELECT * FROM JSON_TABLE(o.meta, '$.items[*]' COLUMNS (v INT PATH '$')) AS jt, orders o",
            "unknown|column|relation",
        ),
        (
            "reject json table reading an enclosing query",
            "SELECT o.id, (SELECT SUM(v) FROM JSON_TABLE(o.meta, '$.items[*]' COLUMNS (v INT PATH '$')) AS jt) FROM orders o",
            "json_table",
        ),
        (
            "reject json table inside a lateral table reading its left",
            "SELECT o.id, d.s FROM orders o, LATERAL (SELECT SUM(v) AS s FROM JSON_TABLE(o.meta, '$.items[*]' COLUMNS (v INT PATH '$')) AS jt) AS d",
            "json_table",
        ),
        (
            "reject json table column type",
            "SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (t TIME PATH '$')) AS jt",
            "json_table",
        ),
        (
            "reject json table without an alias",
            "SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (v INT PATH '$'))",
            "json_table",
        ),
        (
            "reject json table over a number",
            "SELECT * FROM JSON_TABLE(5, '$' COLUMNS (v INT PATH '$')) AS jt",
            "json_table",
        ),
        (
            "reject json table duplicate column",
            "SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (a INT PATH '$', NESTED PATH '$' COLUMNS (A INT PATH '$'))) AS jt",
            "json_table",
        ),
        (
            "reject json table invalid document",
            "SELECT * FROM JSON_TABLE('oops', '$' COLUMNS (v INT PATH '$')) AS jt",
            "json",
        ),
        (
            "reject json table invalid path",
            "SELECT * FROM JSON_TABLE('[1]', '$[' COLUMNS (v INT PATH '$')) AS jt",
            "json path",
        ),
        (
            "reject json table error on empty",
            "SELECT * FROM JSON_TABLE('[{}]', '$[*]' COLUMNS (v INT PATH '$.a' ERROR ON EMPTY)) AS jt",
            "missing value for json_table column",
        ),
        (
            "reject json table error on error",
            "SELECT * FROM JSON_TABLE('[\"x\"]', '$[*]' COLUMNS (v INT PATH '$' ERROR ON ERROR)) AS jt",
            "invalid json value for cast to integer",
        ),
        (
            "reject json table default that is not json",
            "SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (v VARCHAR(9) PATH '$.a' DEFAULT 'q' ON EMPTY)) AS jt",
            "invalid json text",
        ),
        (
            "reject recursive with aggregate",
            "WITH RECURSIVE t(n) AS (SELECT 1 UNION ALL SELECT SUM(n) FROM t) SELECT * FROM t",
            "recursive|unsupported|unknown|aggregate",
        ),
        // MySQL 8.4 refuses an impossible date compared against a DATETIME
        // column (ERROR 1525) rather than guessing what it meant.
        (
            "reject impossible date literal against a datetime",
            "SELECT id FROM orders WHERE placed_at > '2024-02-30'",
            "datetime|date|incorrect|invalid",
        ),
        (
            "reject collation of two columns with no winner",
            "SELECT COLLATION(CONCAT(tag, label)) FROM events",
            "NONE coercibility rung",
        ),
        (
            "reject coercibility of a conditional with no winner",
            "SELECT COERCIBILITY(IF(score = 10, name, tag)) FROM events",
            "NONE coercibility rung",
        ),
        (
            "reject collation of a connection value",
            "SELECT COLLATION(USER())",
            "SYSCONST coercibility rung",
        ),
        (
            "reject charset of a server value",
            "SELECT CHARSET(CONCAT(VERSION(), 'x'))",
            "SYSCONST coercibility rung",
        ),
        (
            "reject collation of a variable",
            "SELECT COLLATION(@held)",
            "variable is not modelled",
        ),
        (
            "reject collation of an aggregate",
            "SELECT COLLATION(MAX(name)) FROM events",
            "not modelled",
        ),
        (
            "reject collation of a subquery",
            "SELECT COLLATION((SELECT name FROM users LIMIT 1))",
            "not modelled",
        ),
        (
            "reject collation of a derived column",
            "SELECT COLLATION(d.x) FROM (SELECT 'a' AS x) d",
            "not modelled",
        ),
        (
            "reject collation of dates meeting in a conditional",
            "SELECT COLLATION(COALESCE(placed_at, placed_at)) FROM orders",
            "not modelled",
        ),
        (
            "reject collation of a pattern match",
            "SELECT COLLATION(LOCATE('a', name)) FROM events",
            "not modelled",
        ),
        (
            "reject mixed explicit collations",
            "SELECT COLLATION(CONCAT(name COLLATE utf8mb4_bin, tag COLLATE utf8mb4_general_ci)) FROM events",
            "explicit collations",
        ),
        (
            "reject weights under a collation that is not carried",
            "SELECT WEIGHT_STRING('a' COLLATE utf8mb4_0900_as_cs)",
            "utf8mb4_0900_as_cs are not implemented",
        ),
        (
            "reject weights of a number",
            "SELECT WEIGHT_STRING(score) FROM events",
            "not a string",
        ),
        (
            "reject weights of a date",
            "SELECT WEIGHT_STRING(placed_at AS CHAR(4)) FROM orders",
            "not a string in WEIGHT_STRING(placed_at AS CHAR(4))",
        ),
        (
            "reject weights of an enum column",
            "SELECT WEIGHT_STRING(status) FROM orders",
            "ENUM or SET",
        ),
        (
            "reject weights of two columns with no winner",
            "SELECT WEIGHT_STRING(CONCAT(tag, label)) FROM events",
            "NONE coercibility rung",
        ),
        (
            "reject weight string flags that choose a level",
            "SELECT WEIGHT_STRING('ab', 4, 4, 65)",
            "flags other than 0x40 and 0x80",
        ),
        (
            "reject a weight string width of zero",
            "SELECT WEIGHT_STRING('ab', 0, 4, 0xC0)",
            "width or count outside",
        ),
        (
            "reject a weight string count of zero",
            "SELECT WEIGHT_STRING('ab', 4, 0, 0xC0)",
            "width or count outside",
        ),
        (
            "reject a weight string level clause",
            "SELECT WEIGHT_STRING('ab' LEVEL 1)",
            "parse",
        ),
        (
            "reject get_format of a name that is not a constant",
            "SELECT GET_FORMAT(DATE, name) FROM events",
            "GET_FORMAT",
        ),
        (
            "reject get_format of a type it does not take",
            "SELECT GET_FORMAT(YEAR, 'USA')",
            "GET_FORMAT",
        ),
        ("reject found_rows", "SELECT FOUND_ROWS()", "FOUND_ROWS"),
        ("reject icu_version", "SELECT ICU_VERSION()", "ICU_VERSION"),
        ("reject cot of zero", "SELECT COT(0)", "range|overflow"),
        (
            // A language-specific collation has no approximation here.
            "reject a language-specific collate",
            "SELECT name FROM users ORDER BY name COLLATE latin2_czech_cs",
            "collat",
        ),
        (
            "reject comparing under a language-specific collate",
            "SELECT STRCMP(name COLLATE cp1250_czech_cs, 'a') FROM users",
            "collat",
        ),
        (
            "reject unknown collate",
            "SELECT name FROM users ORDER BY name COLLATE big5_chinese_ci",
            "collat",
        ),
        (
            "reject full text match",
            "SELECT id FROM events WHERE MATCH(name) AGAINST ('event')",
            "unsupported|match|parse|bind",
        ),
        (
            "reject update statement",
            "UPDATE orders SET total = 0 WHERE id = 1",
            "unsupported|update|statement|parse|bind",
        ),
        (
            "reject aliased parenthesized join group",
            "SELECT * FROM (events e JOIN users u ON e.id = u.id) AS j",
            "unsupported|alias|join|bind|parse",
        ),
    ]
}

fn catalog(
    events_schema: TableSchema,
    users_schema: TableSchema,
    orders_schema: TableSchema,
) -> Result<CatalogSnapshot, String> {
    let events = TableEntry::new(
        EVENTS_ID,
        "events",
        events_schema,
        TableStatistics::with_row_count(10),
    )
    .map_err(|error| error.to_string())?
    .with_key_columns([1])
    .map_err(|error| error.to_string())?;
    let users = TableEntry::new(
        USERS_ID,
        "users",
        users_schema,
        TableStatistics::with_row_count(8),
    )
    .map_err(|error| error.to_string())?
    .with_key_columns([1])
    .map_err(|error| error.to_string())?;
    let orders = TableEntry::new(
        ORDERS_ID,
        "orders",
        orders_schema,
        TableStatistics::with_row_count(13),
    )
    .map_err(|error| error.to_string())?
    .with_key_columns([1])
    .map_err(|error| error.to_string())?;
    let bounds = TableEntry::new(
        TableId::new(4),
        "bounds",
        oracle_boundaries::schema(),
        TableStatistics::with_row_count(8),
    )
    .map_err(|e| e.to_string())?
    .with_key_columns([1])
    .map_err(|e| e.to_string())?;
    let calendar = TableEntry::new(
        CALENDAR_ID,
        oracle_calendar::TABLE,
        oracle_calendar::schema(),
        TableStatistics::with_row_count(oracle_calendar::row_count()),
    )
    .map_err(|e| e.to_string())?
    .with_key_columns([1])
    .map_err(|e| e.to_string())?;
    let nums = TableEntry::new(
        NUMS_ID,
        "nums",
        oracle_json_truth::nums_schema(),
        TableStatistics::with_row_count(8),
    )
    .map_err(|e| e.to_string())?
    .with_key_columns([1])
    .map_err(|e| e.to_string())?;
    let database = DatabaseEntry::new(
        DATABASE_ID,
        "app",
        [events, users, orders, bounds, calendar, nums],
    )
    .map_err(|error| error.to_string())?;
    CatalogSnapshot::new([database]).map_err(|error| error.to_string())
}

fn events_schema() -> Result<TableSchema, String> {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "name", DataType::Utf8, false),
            Column::new(3, "score", DataType::Int64, false),
            Column::new(4, "active", DataType::Boolean, false),
            Column::new(5, "note", DataType::Utf8, true),
            Column::new(6, "tag", DataType::Utf8, false)
                .with_collation(Some("utf8mb4_general_ci".to_owned())),
            Column::new(7, "label", DataType::Utf8, false)
                .with_collation(Some("utf8mb4_unicode_ci".to_owned())),
        ],
    )
    .map_err(|error| error.to_string())
}

fn users_schema() -> Result<TableSchema, String> {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::Int64, false),
            Column::new(2, "name", DataType::Utf8, false),
        ],
    )
    .map_err(|error| error.to_string())
}

fn orders_schema() -> Result<TableSchema, String> {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "user_id", DataType::Int64, false),
            Column::new(
                3,
                "total",
                DataType::Decimal {
                    precision: 12,
                    scale: 2,
                },
                false,
            ),
            Column::new(4, "placed_at", DataType::DateTime64 { fsp: 0 }, false),
            Column::new(5, "status", DataType::Utf8, false)
                .with_collation(Some("utf8mb4_0900_ai_ci".to_owned()))
                .with_enum_labels(Some(
                    ["pending", "processing", "shipped", "delivered", "cancelled"]
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                )),
            Column::new(6, "meta", DataType::Json, true),
        ],
    )
    .map_err(|error| error.to_string())
}

fn order_rows() -> Vec<StoredRow> {
    // Canonical carriers must match the MySQL INSERT seed above. A JSON
    // column holds the text MySQL stores, not the text that was inserted:
    // members ordered by key length and then bytes, a space after every
    // colon and comma.
    [
        order_row(
            1,
            1,
            "10.50",
            "2024-01-15 10:00:00",
            "shipped",
            Some(r#"{"tags": ["premium"], "items": [1, 2, 3, 4], "score": 1.5}"#),
        ),
        order_row(
            2,
            1,
            "198.82",
            "2024-02-29 12:34:56",
            "shipped",
            Some(r#"{"tags": ["bulk"], "items": [1], "score": 2.0}"#),
        ),
        order_row(3, 2, "0.01", "2024-03-01 00:00:00", "pending", None),
        order_row(
            4,
            2,
            "99999999.99",
            "2024-03-08 06:30:00",
            "cancelled",
            Some(r#"{"tags": [], "items": [], "score": 0}"#),
        ),
        order_row(
            5,
            3,
            "12.35",
            "2024-06-15 18:00:00",
            "shipped",
            Some(r#"{"tags": ["premium", "rush"], "items": [1, 2, 3, 4, 5], "score": 9.9}"#),
        ),
        order_row(
            6,
            3,
            "50.00",
            "2024-07-04 09:15:00",
            "pending",
            Some(r#"{"tags": ["gift"], "items": [7, 8], "score": 3}"#),
        ),
        order_row(7, 4, "7.00", "2024-11-01 01:30:00", "shipped", None),
        order_row(
            8,
            5,
            "100.00",
            "2025-01-01 00:00:00",
            "delivered",
            Some(r#"{"tags": ["premium"], "items": [1, 2], "score": 1}"#),
        ),
        order_row(
            9,
            9,
            "25.25",
            "2025-02-01 12:00:00",
            "pending",
            Some(r#"{"tags": ["orphan"], "items": [9], "score": 0.5}"#),
        ),
        order_row(10, 1, "0.00", "2025-02-28 23:59:59", "cancelled", None),
        order_row(
            11,
            6,
            "33.33",
            "2025-03-01 08:00:00",
            "shipped",
            Some(r#"{"tags": ["a"], "items": [1, 2, 3], "score": 4.25}"#),
        ),
        order_row(
            12,
            7,
            "64.00",
            "2025-04-01 16:45:00",
            "delivered",
            Some(r#"{"tags": ["premium"], "items": [2, 4, 6, 8], "score": 8}"#),
        ),
        order_row(
            13,
            8,
            "949.86",
            "2025-05-01 12:00:00",
            "processing",
            Some(r#"{"tags": ["rounding"], "items": [5], "score": 9.5}"#),
        ),
    ]
    .into()
}

fn order_row(
    id: u64,
    user_id: i64,
    total: &str,
    placed_at: &str,
    status: &str,
    meta: Option<&str>,
) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("non-empty order key"),
        vec![
            Value::UInt64(id),
            Value::Int64(user_id),
            Value::Utf8(total.to_owned()),
            Value::Utf8(placed_at.to_owned()),
            Value::Utf8(status.to_owned()),
            match meta {
                Some(document) => Value::Utf8(document.to_owned()),
                None => Value::Null,
            },
        ],
        id,
        false,
    )
}

fn event_row(id: u64) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("non-empty event key"),
        vec![
            Value::UInt64(id),
            Value::Utf8(format!("event-{id:02}")),
            Value::Int64(i64::try_from(id * 10).expect("small seed score")),
            Value::Boolean(id.is_multiple_of(2)),
            match id {
                1 | 7 => Value::Utf8("Alpha".to_owned()),
                2 | 8 => Value::Utf8("alpha".to_owned()),
                4 | 10 => Value::Utf8("Beta".to_owned()),
                5 => Value::Utf8("beta".to_owned()),
                3 | 6 | 9 => Value::Null,
                _ => unreachable!("oracle event IDs are 1 through 10"),
            },
            Value::Utf8(
                match id {
                    1 => "red",
                    2 | 9 => "RED",
                    3 => "red ",
                    4 | 6 => "blue",
                    5 => "BLUE",
                    7 => "Green",
                    8 => "green",
                    10 => "Blue",
                    _ => unreachable!("oracle event IDs are 1 through 10"),
                }
                .to_owned(),
            ),
            Value::Utf8(
                match id {
                    1 => "strasse",
                    2 => "stra\u{df}e",
                    3 => "STRASSE",
                    4 => "\u{c4}rger",
                    5 => "arger",
                    6 => "a",
                    7 => "a ",
                    8 => "\u{e6}ther",
                    9 => "\u{4e00}",
                    10 => "\u{e1}",
                    _ => unreachable!("oracle event IDs are 1 through 10"),
                }
                .to_owned(),
            ),
        ],
        id,
        false,
    )
}

fn user_row(id: u64) -> StoredRow {
    let id = i64::try_from(id).expect("small seed id");
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::Int64(id)]).expect("non-empty user key"),
        vec![Value::Int64(id), Value::Utf8(format!("user-{id:02}"))],
        u64::try_from(id).expect("positive oracle event ID"),
        false,
    )
}

// ---------------------------------------------------------------------------
// Differential grammar fuzzing.
//
// The fixed corpus above encodes bugs someone already imagined; this
// generator asks questions nobody wrote down. It stays strictly inside the
// SUPPORTED surface (so a Pintail rejection is a finding, not noise),
// avoids the surfaces where MySQL itself is nondeterministic or
// approximate (floats, temporal rendering, mixed collations), and orders
// every projection totally so byte comparison is meaningful. The seed is
// fixed by default - every gate run fuzzes the same cases, reproducibly -
// and PINTAIL_FUZZ_SEEDS / PINTAIL_FUZZ_CASES widen the sweep for longer
// runs. Generated statements are submitted to one MySQL client batch: a
// large corpus must spend its time executing SQL, not launching `docker exec`
// once per statement.

#[test]
#[ignore = "requires Docker and the mysql:8.4 image; run explicitly as documented"]
fn fuzzes_against_configured_mysql() {
    run_fuzz().unwrap_or_else(|error| panic!("{error}"));
}

#[test]
#[ignore = "requires Docker and the mysql:8.4 image; run explicitly as documented"]
fn json_beside_truth_values_answers_as_mysql_or_refuses() {
    with_nums_fixture(run_json_truth).unwrap_or_else(|error| panic!("{error}"));
}

#[test]
#[ignore = "requires Docker and the mysql:8.4 image; run explicitly as documented"]
fn columns_have_the_type_mysql_answers_them_with() {
    with_nums_fixture(run_column_types).unwrap_or_else(|error| panic!("{error}"));
}

#[test]
#[ignore = "requires Docker and the mysql:8.4 image; run explicitly as documented"]
fn a_prepared_row_says_what_mysql_says() {
    run_prepared().unwrap_or_else(|error| panic!("{error}"));
}

/// Every statement of [`oracle_prepared`] gives a client the same rows from
/// `MySQL` and from Pintail, as text and prepared, or is refused in both
/// protocols alike.
fn run_prepared() -> Result<(), String> {
    let _ = pintail_exec::init_parallel_pool();
    let mysql = MysqlContainer::start()?;
    mysql.query_batch(oracle_prepared::WIDTHS_SQL)?;
    let cases = oracle_prepared::cases();
    let swept = oracle_prepared::sweep(oracle_transport::options(&mysql)?, &cases)?;
    let other_types = swept.types.values().map(Vec::len).sum::<usize>();
    let counts = [
        swept.same,
        swept.streamed,
        other_types,
        swept.only_here.len(),
        swept.refused.len(),
    ];
    println!(
        "prepared rows: {} statements; as MySQL, of them streamed, of them under another type, \
         answered only here, refused: {counts:?}",
        cases.len()
    );
    let types = swept
        .types
        .iter()
        .flat_map(|((theirs, ours), cases)| {
            cases
                .iter()
                .map(move |sql| format!("{theirs:?} -> {ours:?} {sql}"))
        })
        .collect::<Vec<_>>();
    let _ = std::fs::create_dir_all("../../validate-out");
    let _ = std::fs::write(
        "../../validate-out/oracle-prepared.txt",
        [&swept.wrong, &swept.refused, &swept.only_here, &types]
            .map(|list| list.join("\n"))
            .join("\n\n== next ==\n\n"),
    );
    if !swept.wrong.is_empty() {
        return Err(format!(
            "{} statements give a client other rows than MySQL, the first ten:\n{}",
            swept.wrong.len(),
            swept.wrong[..swept.wrong.len().min(10)].join("\n")
        ));
    }
    if counts != oracle_prepared::PINNED {
        return Err(format!(
            "the statements came out {counts:?}, pinned as {:?}; see \
             validate-out/oracle-prepared.txt",
            oracle_prepared::PINNED
        ));
    }
    Ok(())
}

/// Every statement of [`oracle_column_types`] answers `MySQL`'s rows under
/// `MySQL`'s kind of column, with no exception.
fn run_column_types(
    mysql: &MysqlContainer,
    catalog: &CatalogSnapshot,
    provider: &SnapshotScanProvider<'_>,
) -> Result<(), String> {
    let cases = oracle_column_types::cases()
        .into_iter()
        .map(|sql| OracleCase {
            sql_mode: "",
            family: "column types",
            sql,
            ordered: false,
        })
        .collect::<Vec<_>>();
    let expected = oracle_transport::execute_all_shaped(mysql, &cases)?;
    let mut failures = Vec::new();
    for (case, expected) in cases.iter().zip(expected) {
        let (rows, shape) = expected?;
        let types = shape.iter().map(|(_, class)| *class).collect::<Vec<_>>();
        match execute_pintail(&case.sql, catalog, provider) {
            Ok(actual) if oracle_rows_equal(&actual, &rows, false) => {
                let ours = pintail_shape(&case.sql, catalog)?;
                let ours = ours.iter().map(|(_, class)| *class).collect::<Vec<_>>();
                if ours != types {
                    failures.push(format!("{}\n  MySQL {types:?}\n  ours  {ours:?}", case.sql));
                }
            }
            actual => failures.push(format!(
                "{}\n  MySQL {rows:?}\n  ours  {actual:?}",
                case.sql
            )),
        }
    }
    println!(
        "column types: {} of {} statements answer as MySQL",
        cases.len() - failures.len(),
        cases.len()
    );
    if failures.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} statements differ, the first ten:\n{}",
        failures.len(),
        failures[..failures.len().min(10)].join("\n")
    ))
}

/// Runs `check` against a `MySQL` and a Pintail holding the same rows, the
/// `nums` table of [`oracle_json_truth`] among them.
fn with_nums_fixture(
    check: impl FnOnce(
        &MysqlContainer,
        &CatalogSnapshot,
        &SnapshotScanProvider<'_>,
    ) -> Result<(), String>,
) -> Result<(), String> {
    let _ = pintail_exec::init_parallel_pool();
    let mysql = MysqlContainer::start()?;
    mysql.query_batch(FIXTURE_SQL)?;
    mysql.query_batch(oracle_json_truth::NUMS_SQL)?;
    let directory = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
    let (events_schema, users_schema, orders_schema) =
        (events_schema()?, users_schema()?, orders_schema()?);
    let open = |name: &str, schema: &TableSchema| {
        TableStore::open(
            directory.path().join(name),
            schema.clone(),
            StoreOptions::default(),
        )
        .map_err(|error| format!("open {name}: {error}"))
    };
    let mut events = open("events", &events_schema)?;
    let mut users = open("users", &users_schema)?;
    let mut orders = open("orders", &orders_schema)?;
    let mut nums = open("nums", &oracle_json_truth::nums_schema())?;
    events
        .ingest((1..=10).map(event_row).collect())
        .map_err(|error| format!("ingest events: {error}"))?;
    users
        .ingest((1..=8).map(user_row).collect())
        .map_err(|error| format!("ingest users: {error}"))?;
    orders
        .ingest(order_rows())
        .map_err(|error| format!("ingest orders: {error}"))?;
    nums.ingest(oracle_json_truth::nums_rows())
        .map_err(|error| format!("ingest nums: {error}"))?;
    let (events_snapshot, users_snapshot, orders_snapshot, nums_snapshot) = (
        events.snapshot(),
        users.snapshot(),
        orders.snapshot(),
        nums.snapshot(),
    );
    let catalog = catalog(events_schema, users_schema, orders_schema)?;
    let provider = SnapshotScanProvider::new([
        (DATABASE_ID, EVENTS_ID, &events_snapshot),
        (DATABASE_ID, USERS_ID, &users_snapshot),
        (DATABASE_ID, ORDERS_ID, &orders_snapshot),
        (DATABASE_ID, NUMS_ID, &nums_snapshot),
    ])
    .map_err(|error| format!("create snapshot provider: {error}"))?;
    check(&mysql, &catalog, &provider)
}

/// The generated sweep of [`oracle_json_truth`]: every statement `MySQL`
/// answers is answered the same by Pintail, or refused with the documented
/// error - never answered differently. The function sweep admits no
/// refusal: it measures which functions are truth values.
fn run_json_truth(
    mysql: &MysqlContainer,
    catalog: &CatalogSnapshot,
    provider: &SnapshotScanProvider<'_>,
) -> Result<(), String> {
    let generated = oracle_json_truth::cases()
        .into_iter()
        .chain(oracle_json_truth::function_cases())
        .chain(oracle_json_truth::column_cases())
        .chain(oracle_json_review::cases())
        .map(|case| OracleCase {
            sql_mode: "",
            family: case.family,
            sql: case.sql,
            ordered: true,
        })
        .collect::<Vec<_>>();
    let mut expected = Vec::with_capacity(generated.len());
    for cases in generated.chunks(FUZZ_MYSQL_BATCH_CASES) {
        expected.extend(oracle_transport::execute_all_shaped(mysql, cases)?);
    }
    json_truth_verdict(&generated, &expected, catalog, provider)
}

/// What the sweep holds Pintail to, statement by statement: `MySQL`'s
/// values, column names and type classes; never less than rc4 answered
/// (`oracle_json_truth::RC4_MATCHED`); and exactly the refusals - Pintail's
/// and `MySQL`'s own - pinned by statement in `oracle_json_truth`.
#[allow(clippy::too_many_lines)]
fn json_truth_verdict(
    generated: &[OracleCase],
    expected: &[oracle_transport::ShapedResult],
    catalog: &CatalogSnapshot,
    provider: &SnapshotScanProvider<'_>,
) -> Result<(), String> {
    let exceptions = oracle_json_truth::pinned(oracle_json_truth::FLOOR_EXCEPTIONS);
    let rc4_matched: std::collections::BTreeSet<&str> = oracle_json_truth::rc4_matched()
        .into_iter()
        .filter(|hash| !exceptions.contains(hash))
        .collect();
    let typed = oracle_json_truth::pinned(oracle_json_truth::PINNED_TYPE_DIFFERENCES);
    let mut type_differences: BTreeMap<String, &str> = BTreeMap::new();
    let known = oracle_json_truth::as_rc4();
    let mut as_rc4: BTreeMap<String, &str> = BTreeMap::new();
    let refusal = |error: &str| {
        let error = error.to_ascii_lowercase();
        error.contains("does not accept")
            || error.contains("invalid scalar function")
            || error.contains("stored type in mysql is not known")
    };
    let (mut answered, mut rc4_kept) = (0_usize, 0_usize);
    let mut refused: BTreeMap<String, &str> = BTreeMap::new();
    let mut mysql_refused: BTreeMap<String, &str> = BTreeMap::new();
    let mut refusals = Vec::new();
    let (mut failures, mut worse, mut statements) = (Vec::new(), Vec::new(), Vec::new());
    let mut seen = std::collections::BTreeSet::new();
    for (case, expected) in generated.iter().zip(expected) {
        let hash = oracle_json_truth::statement_hash(&case.sql);
        seen.insert(hash.clone());
        statements.push(serde_json::json!({"hash": hash, "family": case.family, "sql": case.sql}));
        let rc4 = rc4_matched.contains(hash.as_str());
        let (expected, shape) = match expected {
            Ok(answer) => answer,
            Err(error) => {
                if rc4 {
                    worse.push(format!(
                        "{}: rc4 answered as MySQL, and MySQL now refuses it\nSQL: {}\n{error}",
                        case.family, case.sql
                    ));
                }
                mysql_refused.insert(hash, case.family);
                continue;
            }
        };
        let strict = case.family == "json beside every function";
        let actual = execute_pintail(&case.sql, catalog, provider);
        let values = actual
            .as_ref()
            .is_ok_and(|actual| oracle_rows_equal(actual, expected, true));
        if rc4 {
            if values {
                rc4_kept += 1;
            } else {
                worse.push(format!(
                    "{}: rc4 answered as MySQL\nSQL: {}\nMySQL: {expected:?}\nPintail: {actual:?}",
                    case.family, case.sql
                ));
                continue;
            }
        }
        match actual {
            Ok(_) if values => {
                // Same values: the columns' kinds must agree too (a JSON `2`
                // and a BIGINT 2 print alike). Names are compared over the
                // wire by json-truth-baseline.ts: the wire names a column by
                // its written text, which the bound statement here no longer
                // holds.
                let ours = pintail_shape(&case.sql, catalog)?;
                let same = ours.len() == shape.len()
                    && ours
                        .iter()
                        .zip(shape)
                        .all(|((_, class), (_, their_class))| {
                            class == their_class || *class == "null" || *their_class == "null"
                        });
                if same {
                    answered += 1;
                } else if typed.contains(hash.as_str()) {
                    // A documented difference of kind, values the same.
                    answered += 1;
                    type_differences.insert(hash, case.family);
                } else {
                    failures.push(format!(
                        "{}: a different column type or name\nSQL: {}\nMySQL: {shape:?}\nPintail: {ours:?}",
                        case.family, case.sql
                    ));
                }
            }
            Ok(actual)
                if known.get(hash.as_str()).is_some_and(|rc4| {
                    *rc4 == oracle_json_truth::rows_text(actual.iter().map(|row| {
                        row.iter()
                            .map(|value| match value {
                                OracleValue::Null => None,
                                OracleValue::Exact(text) | OracleValue::Float(text) => {
                                    Some(text.clone())
                                }
                                OracleValue::Binary(bytes) => Some(format!("{bytes:x?}")),
                            })
                            .collect()
                    }))
                }) =>
            {
                // Answered exactly as rc4 answers it, by a documented
                // limitation (rc4's rows are pinned beside the statement).
                as_rc4.insert(hash, case.family);
            }
            Ok(actual) => failures.push(format!(
                "{}: a different answer\nSQL: {}\nMySQL: {expected:?}\nPintail: {actual:?}",
                case.family, case.sql
            )),
            Err(error) if !strict && refusal(&error) => {
                refusals.push(format!("{hash} {}: {}\n  {error}", case.family, case.sql));
                refused.insert(hash, case.family);
            }
            Err(error) => failures.push(format!(
                "{}: MySQL answered\nSQL: {}\nPintail: {error}",
                case.family, case.sql
            )),
        }
    }
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../validate-out");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let write =
        |name: &str, text: String| std::fs::write(out.join(name), text).map_err(|e| e.to_string());
    write(
        "oracle-json-truth.txt",
        worse
            .iter()
            .chain(&failures)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n"),
    )?;
    write("oracle-json-truth-refusals.txt", refusals.join("\n"))?;
    let listing = |set: &BTreeMap<String, &str>| {
        set.iter().fold(String::new(), |mut text, (hash, family)| {
            let _ = writeln!(text, "{hash} {family}");
            text
        })
    };
    // Written in the form the pinned lists take, so a deliberate change is
    // a copy of these files over them.
    write("oracle-json-truth-refused.txt", listing(&refused))?;
    write(
        "oracle-json-truth-mysql-refused.txt",
        listing(&mysql_refused),
    )?;
    write(
        "oracle-json-truth-type-differences.txt",
        listing(&type_differences),
    )?;
    write("oracle-json-truth-as-rc4.txt", listing(&as_rc4))?;
    // The statements and fixture, for replaying the sweep on a release
    // through the wire (tests/sqllogic/json-truth-baseline.ts).
    write(
        "oracle-json-truth-statements.json",
        serde_json::json!({
            "fixture": [FIXTURE_SQL, oracle_json_truth::NUMS_SQL],
            "statements": statements,
        })
        .to_string(),
    )?;
    println!(
        "json truth sweep: {} statements, {answered} answered as MySQL, {} refused, {} refused \
         by MySQL itself, {} divergent; rc4 answered {} as MySQL, {rc4_kept} of them still \
         answered, {} now worse",
        generated.len(),
        refused.len(),
        mysql_refused.len(),
        failures.len(),
        rc4_matched.len(),
        worse.len(),
    );
    let mut errors = Vec::new();
    // The floor's exceptions: exactly the pinned count, each a statement of
    // the sweep that uses the one number they are excepted for.
    let sql_of: BTreeMap<String, &str> = generated
        .iter()
        .map(|case| {
            (
                oracle_json_truth::statement_hash(&case.sql),
                case.sql.as_str(),
            )
        })
        .collect();
    if exceptions.len() != oracle_json_truth::FLOOR_EXCEPTION_COUNT {
        errors.push(format!(
            "the floor's exceptions hold {} statements, pinned at {}",
            exceptions.len(),
            oracle_json_truth::FLOOR_EXCEPTION_COUNT
        ));
    }
    for hash in &exceptions {
        if !sql_of
            .get(*hash)
            .is_some_and(|sql| sql.contains(oracle_json_truth::FLOOR_EXCEPTION_NUMBER))
        {
            errors.push(format!(
                "floor exception {hash} is not a statement of the sweep using {}",
                oracle_json_truth::FLOOR_EXCEPTION_NUMBER
            ));
        }
    }
    let missing = rc4_matched
        .iter()
        .filter(|hash| !seen.contains(**hash))
        .count();
    if missing > 0 {
        errors.push(format!(
            "{missing} statement(s) of the rc4 floor are no longer generated"
        ));
    }
    if !worse.is_empty() {
        errors.push(format!(
            "{} statement(s) rc4 answered as MySQL are now answered differently or refused, \
             showing at most 20:\n{}",
            worse.len(),
            worse[..worse.len().min(20)].join("\n\n")
        ));
    }
    if !failures.is_empty() {
        errors.push(format!(
            "{} statement(s) neither answered as MySQL nor refused, showing at most 20:\n{}",
            failures.len(),
            failures[..failures.len().min(20)].join("\n\n")
        ));
    }
    for (what, now, pinned) in [
        (
            "refused by Pintail",
            &refused,
            oracle_json_truth::PINNED_REFUSED,
        ),
        (
            "refused by MySQL",
            &mysql_refused,
            oracle_json_truth::PINNED_MYSQL_REFUSED,
        ),
        (
            "answered with another kind of column",
            &type_differences,
            oracle_json_truth::PINNED_TYPE_DIFFERENCES,
        ),
        (
            "answered differently from MySQL, as rc4 does",
            &as_rc4,
            oracle_json_truth::PINNED_AS_RC4,
        ),
    ] {
        let pinned = oracle_json_truth::pinned(pinned);
        let added: Vec<&String> = now
            .keys()
            .filter(|hash| !pinned.contains(hash.as_str()))
            .collect();
        let gone: Vec<&&str> = pinned
            .iter()
            .filter(|hash| !now.contains_key(**hash))
            .collect();
        if !added.is_empty() || !gone.is_empty() {
            errors.push(format!(
                "statements {what} changed: {} new ({:?}...), {} no longer ({:?}...); see \
                 validate-out/oracle-json-truth-refusals.txt",
                added.len(),
                &added[..added.len().min(5)],
                gone.len(),
                &gone[..gone.len().min(5)],
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n\n"))
    }
}

#[allow(clippy::too_many_lines)]
fn run_fuzz() -> Result<(), String> {
    let cases_per_seed: usize = std::env::var("PINTAIL_FUZZ_CASES")
        .ok()
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(400);
    if cases_per_seed == 0 {
        return Err("PINTAIL_FUZZ_CASES must be positive".to_owned());
    }
    let seeds = fuzz_seeds()?;

    let mut generated = Vec::with_capacity(cases_per_seed * seeds.len());
    for seed in &seeds {
        let mut rng = Xorshift(*seed | 1);
        for index in 0..cases_per_seed {
            let parts = generate_parts(&mut rng);
            generated.push(FuzzCase {
                seed: *seed,
                index,
                family: parts.family,
                sql: parts.render(),
            });
        }
    }
    export_fuzz_corpus(&generated)?;
    let unique = generated
        .iter()
        .map(|case| case.sql.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    let mut families = BTreeMap::new();
    for case in &generated {
        *families.entry(case.family).or_insert(0_usize) += 1;
    }

    let mysql = MysqlContainer::start()?;
    mysql.query_batch(FIXTURE_SQL)?;
    mysql.query_batch(oracle_boundaries::SQL)?;

    let events_directory =
        tempfile::tempdir().map_err(|error| format!("events tempdir: {error}"))?;
    let users_directory = tempfile::tempdir().map_err(|error| format!("users tempdir: {error}"))?;
    let orders_directory =
        tempfile::tempdir().map_err(|error| format!("orders tempdir: {error}"))?;
    let events_schema = events_schema()?;
    let users_schema = users_schema()?;
    let orders_schema = orders_schema()?;
    let mut events = TableStore::open(
        events_directory.path(),
        events_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open events: {error}"))?;
    let mut users = TableStore::open(
        users_directory.path(),
        users_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open users: {error}"))?;
    let mut orders = TableStore::open(
        orders_directory.path(),
        orders_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open orders: {error}"))?;
    events
        .ingest((1..=10).map(event_row).collect())
        .map_err(|error| format!("ingest events: {error}"))?;
    users
        .ingest((1..=8).map(user_row).collect())
        .map_err(|error| format!("ingest users: {error}"))?;
    orders
        .ingest(order_rows())
        .map_err(|error| format!("ingest orders: {error}"))?;
    let bounds_directory = tempfile::tempdir().expect("boundary directory");
    let mut bounds = TableStore::open(
        bounds_directory.path(),
        oracle_boundaries::schema(),
        StoreOptions::default(),
    )
    .expect("boundary store");
    bounds
        .ingest(oracle_boundaries::rows())
        .expect("boundary rows");
    let bounds_snapshot = bounds.snapshot();
    let events_snapshot = events.snapshot();
    let users_snapshot = users.snapshot();
    let orders_snapshot = orders.snapshot();
    let catalog = catalog(events_schema, users_schema, orders_schema)?;
    let provider = SnapshotScanProvider::new([
        (DATABASE_ID, EVENTS_ID, &events_snapshot),
        (DATABASE_ID, USERS_ID, &users_snapshot),
        (DATABASE_ID, ORDERS_ID, &orders_snapshot),
        (DATABASE_ID, TableId::new(4), &bounds_snapshot),
    ])
    .map_err(|error| format!("create snapshot provider: {error}"))?;

    let oracle_cases = generated
        .iter()
        .map(|case| OracleCase {
            sql_mode: if case.index % 2 == 0 {
                ""
            } else {
                "NO_UNSIGNED_SUBTRACTION"
            },
            family: case.family,
            sql: case.sql.clone(),
            ordered: true,
        })
        .collect::<Vec<_>>();
    // The grammar claims to emit valid supported SQL. A MySQL rejection is
    // therefore a generator defect and fails the sweep; it is never counted
    // as a skipped compatibility case.
    let mut expected = Vec::with_capacity(oracle_cases.len());
    for cases in oracle_cases.chunks(FUZZ_MYSQL_BATCH_CASES) {
        expected.extend(oracle_transport::execute_all(&mysql, cases)?);
    }
    let mut failures = Vec::new();
    let mut outcomes = Vec::new();
    for (case, expected) in generated.iter().zip(&expected) {
        let expected = match expected {
            Ok(rows) => rows,
            Err(error) => {
                failures.push(error.clone());
                outcomes.push(serde_json::json!({"seed":case.seed,"index":case.index,"family":case.family,"sql":case.sql,"status":"MYSQL_REJECTED","error":error}));
                continue;
            }
        };
        let mode = if case.index % 2 == 0 {
            ""
        } else {
            "NO_UNSIGNED_SUBTRACTION"
        };
        let actual =
            pintail_sql::with_parse_mode(pintail_sql::ParseMode::from_sql_mode(mode), || {
                execute_pintail(&case.sql, &catalog, &provider)
            });
        let minimized = if actual
            .as_ref()
            .is_ok_and(|r| oracle_rows_equal(r, expected, true))
        {
            None
        } else {
            Some(oracle_candidates::minimize(
                &mysql, &case.sql, mode, &actual,
            ))
        };
        outcomes.push(serde_json::json!({"seed":case.seed,"index":case.index,"family":case.family,"sql":case.sql,
            "status":if actual.as_ref().is_ok_and(|r| oracle_rows_equal(r,expected,true)) {"PASS"} else {"FAIL"},
            "sqlMode":mode,"minimizedSQL":minimized,"expected":expected,"actual":actual.as_ref().ok(),"error":actual.as_ref().err()}));
        match actual {
            Ok(actual) => {
                if !oracle_rows_equal(&actual, expected, true) {
                    failures.push(format!(
                        "fuzz case {} ({}, seed {})\nSQL: {}\nMySQL: {expected:?}\nPintail: {actual:?}",
                        case.index, case.family, case.seed, case.sql
                    ));
                }
            }
            Err(error) => {
                failures.push(format!(
                    "fuzz case {} ({}, seed {})\nSQL: {}\nMySQL answered; Pintail: {error}",
                    case.index, case.family, case.seed, case.sql
                ));
            }
        }
    }
    let metamorphic = mysql_metamorphic(&mysql)?;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../validate-out/oracle-fuzz.json");
    std::fs::create_dir_all(path.parent().expect("report parent")).map_err(|e| e.to_string())?;
    std::fs::write(path,serde_json::to_string_pretty(&serde_json::json!({"provenance":oracle_transport::provenance(&mysql)?,"seeds":seeds,"uniqueSQL":unique,"families":families,"metamorphic":metamorphic,"outcomes":outcomes})).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    if metamorphic.iter().any(|o| o["status"] != "PASS") {
        failures.push("MySQL rejected proposed metamorphic equivalence(s)".into());
    }
    if !failures.is_empty() {
        return Err(format!(
            "{} fuzz divergence(s), showing at most 10:\n{}",
            failures.len(),
            failures[..failures.len().min(10)].join("\n\n")
        ));
    }
    println!(
        "fuzz: {} generated queries ({} unique SQL) across {} seeds matched {} with typed comparison; 0 skipped; families={families:?}",
        generated.len(),
        unique,
        seeds.len(),
        mysql.image,
    );
    Ok(())
}

struct FuzzCase {
    seed: u64,
    index: usize,
    family: &'static str,
    sql: String,
}

fn parse_seed(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    let parsed = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .map_or_else(
            || trimmed.parse::<u64>(),
            |hex| u64::from_str_radix(hex, 16),
        );
    parsed.map_err(|error| format!("invalid fuzz seed `{trimmed}`: {error}"))
}

fn fuzz_seeds() -> Result<Vec<u64>, String> {
    let raw = std::env::var("PINTAIL_FUZZ_SEEDS")
        .or_else(|_| std::env::var("PINTAIL_FUZZ_SEED"))
        .unwrap_or_else(|_| "0xDEADBEEF".to_owned());
    let seeds = raw
        .split(',')
        .map(parse_seed)
        .collect::<Result<Vec<_>, _>>()?;
    if seeds.is_empty() {
        return Err("PINTAIL_FUZZ_SEEDS must contain at least one seed".to_owned());
    }
    if seeds.iter().copied().collect::<BTreeSet<_>>().len() != seeds.len() {
        return Err("PINTAIL_FUZZ_SEEDS contains duplicate seeds".to_owned());
    }
    Ok(seeds)
}

fn export_fuzz_corpus(cases: &[FuzzCase]) -> Result<(), String> {
    let Ok(path) = std::env::var("PINTAIL_FUZZ_CORPUS_PATH") else {
        return Ok(());
    };
    let mut corpus = String::new();
    for case in cases {
        writeln!(
            corpus,
            "-- seed={} case={} family={}\n{};",
            case.seed, case.index, case.family, case.sql
        )
        .expect("writing to an owned string cannot fail");
    }
    std::fs::write(&path, corpus).map_err(|error| format!("write fuzz corpus {path}: {error}"))
}

struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % bound as u64).expect("bound fits usize")
    }

    fn pick<'a, T>(&mut self, options: &'a [T]) -> &'a T {
        &options[self.below(options.len())]
    }
}

/// Column pools, grouped so generated comparisons never mix collations
/// (Pintail refuses what `MySQL` coerces there, by documented design).
// Cast unsigned identifiers before generated arithmetic. MySQL raises 1690
// when an unsigned subtraction goes negative; that is useful rejection
// coverage elsewhere, but here it would make a supposedly valid generated
// query disappear from the differential corpus.
const NUM_COLS_E: [&str; 2] = ["CAST(e.id AS SIGNED)", "e.score"];
const NUM_COLS_O: [&str; 3] = ["CAST(o.id AS SIGNED)", "o.user_id", "o.total"];
const AI_CI_TEXT_E: [&str; 2] = ["e.name", "e.note"];
const STR_LITERALS: [&str; 6] = ["'Alpha'", "'beta'", "'event-05'", "''", "'zz'", "'user-03'"];

fn num_literal(rng: &mut Xorshift) -> String {
    let magnitude = [0, 1, 2, 5, 7, 10, 42, 99][rng.below(8)];
    if rng.below(4) == 0 {
        format!("-{magnitude}")
    } else {
        magnitude.to_string()
    }
}

/// An integer-typed leaf: every numeric column except the DECIMAL one.
fn int_expr(rng: &mut Xorshift, table: char) -> String {
    match table {
        'e' => (*rng.pick(&NUM_COLS_E)).to_owned(),
        'o' => (*rng.pick(&["CAST(o.id AS SIGNED)", "o.user_id"])).to_owned(),
        _ => "u.id".to_owned(),
    }
}

fn num_expr(rng: &mut Xorshift, table: char, depth: usize) -> String {
    let column = |rng: &mut Xorshift| match table {
        'e' => (*rng.pick(&NUM_COLS_E)).to_owned(),
        'o' => (*rng.pick(&NUM_COLS_O)).to_owned(),
        _ => "u.id".to_owned(),
    };
    if depth == 0 {
        return if rng.below(3) == 0 {
            num_literal(rng)
        } else {
            column(rng)
        };
    }
    match rng.below(8) {
        0 => format!(
            "({} + {})",
            num_expr(rng, table, depth - 1),
            num_expr(rng, table, depth - 1)
        ),
        1 => format!(
            "({} - {})",
            num_expr(rng, table, depth - 1),
            num_expr(rng, table, depth - 1)
        ),
        2 => format!(
            "({} * {})",
            num_expr(rng, table, depth - 1),
            num_literal(rng)
        ),
        3 => format!("ABS({})", num_expr(rng, table, depth - 1)),
        4 => format!(
            "LEAST({}, {})",
            num_expr(rng, table, depth - 1),
            num_expr(rng, table, depth - 1)
        ),
        5 => format!(
            "GREATEST({}, {})",
            num_expr(rng, table, depth - 1),
            num_expr(rng, table, depth - 1)
        ),
        // CASE branches stay integer-only: a branch value with a smaller
        // scale than the unified DECIMAL type renders at the unified scale
        // in Pintail (documented release boundary), so mixing o.total with
        // integer branches would rediscover the ledger, not a bug.
        6 => format!(
            "CASE WHEN {} THEN {} ELSE {} END",
            predicate(rng, table, 0),
            int_expr(rng, table),
            int_expr(rng, table)
        ),
        _ => column(rng),
    }
}

fn str_expr(rng: &mut Xorshift, table: char, depth: usize) -> String {
    let column = |rng: &mut Xorshift| match table {
        'e' => (*rng.pick(&AI_CI_TEXT_E)).to_owned(),
        // Each shape's grammar must stay closed over the tables actually
        // in its FROM: u.name here made single-table orders queries
        // reference a missing table (MySQL skipped them differentially;
        // the metamorphic pack surfaced the bind error).
        'o' => "o.status".to_owned(),
        _ => "u.name".to_owned(),
    };
    if depth == 0 {
        return if rng.below(3) == 0 {
            (*rng.pick(&STR_LITERALS)).to_owned()
        } else {
            column(rng)
        };
    }
    match rng.below(6) {
        0 => format!("UPPER({})", str_expr(rng, table, depth - 1)),
        1 => format!("LOWER({})", str_expr(rng, table, depth - 1)),
        2 => format!(
            "CONCAT({}, {})",
            str_expr(rng, table, depth - 1),
            str_expr(rng, table, depth - 1)
        ),
        3 => format!(
            "SUBSTRING({}, {}, {})",
            str_expr(rng, table, depth - 1),
            1 + rng.below(3),
            1 + rng.below(5)
        ),
        4 => format!("IFNULL({}, 'x')", str_expr(rng, table, depth - 1)),
        _ => column(rng),
    }
}

fn predicate(rng: &mut Xorshift, table: char, depth: usize) -> String {
    if depth > 0 {
        match rng.below(4) {
            0 => {
                return format!(
                    "({} AND {})",
                    predicate(rng, table, depth - 1),
                    predicate(rng, table, depth - 1)
                );
            }
            1 => {
                return format!(
                    "({} OR {})",
                    predicate(rng, table, depth - 1),
                    predicate(rng, table, depth - 1)
                );
            }
            2 => return format!("NOT {}", predicate(rng, table, depth - 1)),
            _ => {}
        }
    }
    let comparators = ["=", "<>", "<", "<=", ">", ">=", "<=>"];
    match rng.below(6) {
        0 => format!(
            "{} {} {}",
            num_expr(rng, table, 1),
            rng.pick(&comparators),
            num_expr(rng, table, 1)
        ),
        1 => format!(
            "{} {} {}",
            str_expr(rng, table, 1),
            rng.pick(&comparators),
            str_expr(rng, table, 1)
        ),
        2 => format!(
            "{} BETWEEN {} AND {}",
            num_expr(rng, table, 0),
            num_literal(rng),
            num_literal(rng)
        ),
        3 => format!(
            "{} IN ({}, {}, {})",
            num_expr(rng, table, 0),
            num_literal(rng),
            num_literal(rng),
            num_literal(rng)
        ),
        4 => format!(
            "{} IS {}NULL",
            str_expr(rng, table, 0),
            if rng.below(2) == 0 { "" } else { "NOT " }
        ),
        _ => format!(
            "{} LIKE {}",
            str_expr(rng, table, 0),
            rng.pick(&["'A%'", "'%a%'", "'event-__'", "'%5'"])
        ),
    }
}

/// Every rewrite here is an identity under `MySQL` semantics (three-valued
/// logic included), so Pintail must answer each variant with byte-identical
/// rows. No `MySQL` container is involved - the pack checks Pintail against
/// itself, which lets it run on every plain `cargo test`.
fn metamorphic_variants(parts: &QueryParts) -> Vec<(&'static str, String)> {
    let mut variants = Vec::new();
    if parts.from.is_some() {
        // WHERE p == WHERE (p) AND (1 = 1); a missing WHERE is WHERE TRUE.
        let strengthened = match &parts.where_clause {
            Some(predicate) => format!("({predicate}) AND (1 = 1)"),
            None => "(1 = 1)".to_owned(),
        };
        variants.push((
            "tautology-and",
            parts.render_with(
                parts.from.as_deref(),
                Some(&strengthened),
                parts.having.as_deref(),
            ),
        ));
    }
    if let Some(predicate) = &parts.where_clause {
        // Filters keep only TRUE, and NOT(NOT p) preserves TRUE exactly
        // (NULL stays NULL, FALSE stays FALSE - both filtered out).
        variants.push((
            "double-negation",
            parts.render_with(
                parts.from.as_deref(),
                Some(&format!("NOT (NOT ({predicate}))")),
                parts.having.as_deref(),
            ),
        ));
    }
    if let Some(having) = &parts.having {
        variants.push((
            "having-tautology",
            parts.render_with(
                parts.from.as_deref(),
                parts.where_clause.as_deref(),
                Some(&format!("({having}) AND (1 = 1)")),
            ),
        ));
    }
    if let Some(commuted) = &parts.from_commuted {
        variants.push((
            "join-commuted",
            parts.render_with(
                Some(commuted),
                parts.where_clause.as_deref(),
                parts.having.as_deref(),
            ),
        ));
    }
    // The query as a derived table, ordering and limit owned by the outer
    // SELECT * - positional ORDER BY still lands on the same columns.
    variants.push((
        "derived-wrap",
        format!(
            "SELECT * FROM ({}) derived{}",
            parts.render_inner(parts.where_clause.as_deref()),
            parts.render_tail()
        ),
    ));
    // UNION converts ENUM to text, changing ordering even with an empty arm:
    // the query orders an ENUM column by its declaration, the union's result
    // by its labels. That holds for the ENUM family and for any query that
    // orders by the bare column, as a grouped one keyed by it does.
    let orders_by_enum = parts
        .select
        .iter()
        .take(parts.order_columns)
        .any(|item| item.trim() == "o.status");
    if parts.from.is_some() && parts.family != "enum" && !orders_by_enum {
        // q UNION ALL (q WHERE FALSE) == q: the second arm contributes
        // nothing, whatever grouping or having the arms carry.
        variants.push((
            "union-empty-arm",
            format!(
                "SELECT * FROM ({} UNION ALL {}) unioned{}",
                parts.render_inner(parts.where_clause.as_deref()),
                parts.render_inner(Some("(1 = 0)")),
                parts.render_tail()
            ),
        ));
    }
    if let Some(limit) = parts.limit {
        let mut with_offset = parts.render();
        let plain = format!(" LIMIT {limit}");
        let offset = format!(" LIMIT {limit} OFFSET 0");
        with_offset = with_offset.replace(&plain, &offset);
        variants.push(("limit-offset-zero", with_offset));
    }
    variants
}

#[allow(clippy::too_many_lines)]
fn run_metamorphic() -> Result<(), String> {
    let cases: usize = std::env::var("PINTAIL_META_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(250);
    let seed: u64 = std::env::var("PINTAIL_META_SEED")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0x00C0_FFEE);

    let events_directory =
        tempfile::tempdir().map_err(|error| format!("events tempdir: {error}"))?;
    let users_directory = tempfile::tempdir().map_err(|error| format!("users tempdir: {error}"))?;
    let orders_directory =
        tempfile::tempdir().map_err(|error| format!("orders tempdir: {error}"))?;
    let events_schema = events_schema()?;
    let users_schema = users_schema()?;
    let orders_schema = orders_schema()?;
    let mut events = TableStore::open(
        events_directory.path(),
        events_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open events: {error}"))?;
    let mut users = TableStore::open(
        users_directory.path(),
        users_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open users: {error}"))?;
    let mut orders = TableStore::open(
        orders_directory.path(),
        orders_schema.clone(),
        StoreOptions::default(),
    )
    .map_err(|error| format!("open orders: {error}"))?;
    events
        .ingest((1..=10).map(event_row).collect())
        .map_err(|error| format!("ingest events: {error}"))?;
    users
        .ingest((1..=8).map(user_row).collect())
        .map_err(|error| format!("ingest users: {error}"))?;
    orders
        .ingest(order_rows())
        .map_err(|error| format!("ingest orders: {error}"))?;
    let bounds_directory = tempfile::tempdir().expect("boundary directory");
    let mut bounds = TableStore::open(
        bounds_directory.path(),
        oracle_boundaries::schema(),
        StoreOptions::default(),
    )
    .expect("boundary store");
    bounds
        .ingest(oracle_boundaries::rows())
        .expect("boundary rows");
    let bounds_snapshot = bounds.snapshot();
    let events_snapshot = events.snapshot();
    let users_snapshot = users.snapshot();
    let orders_snapshot = orders.snapshot();
    let catalog = catalog(events_schema, users_schema, orders_schema)?;
    let provider = SnapshotScanProvider::new([
        (DATABASE_ID, EVENTS_ID, &events_snapshot),
        (DATABASE_ID, USERS_ID, &users_snapshot),
        (DATABASE_ID, ORDERS_ID, &orders_snapshot),
        (DATABASE_ID, TableId::new(4), &bounds_snapshot),
    ])
    .map_err(|error| format!("create snapshot provider: {error}"))?;

    let mut rng = Xorshift(seed | 1);
    let mut compared = 0usize;
    let mut skipped = 0usize;
    let mut failures = Vec::new();
    for index in 0..cases {
        let parts = generate_parts(&mut rng);
        let base_sql = parts.render();
        // A base the engine itself rejects (a row-wise unsigned overflow
        // the grammar could not see, say) has no answer to hold variants
        // to - skip it, but bound the rate so grammar drift fails loudly.
        let Ok(base) = execute_pintail(&base_sql, &catalog, &provider) else {
            skipped += 1;
            continue;
        };
        for (label, variant_sql) in metamorphic_variants(&parts) {
            compared += 1;
            let variant = execute_pintail(&variant_sql, &catalog, &provider)
                .map_err(|error| format!("case {index} {label} `{variant_sql}`: {error}"))?;
            if variant != base {
                failures.push(format!(
                    "case {index} (seed {seed}) {label}\nbase SQL: {base_sql}\nvariant SQL: {variant_sql}\nbase: {base:?}\nvariant: {variant:?}"
                ));
            }
        }
        if failures.len() >= 10 {
            break;
        }
    }
    if skipped * 5 > cases {
        return Err(format!(
            "metamorphic grammar drift: {skipped} of {cases} bases errored (bound: 20%)"
        ));
    }
    if failures.is_empty() {
        println!(
            "metamorphic: {compared} equivalence checks over {} generated queries agreed \
             ({skipped} bases skipped as erroring)",
            cases - skipped
        );
        Ok(())
    } else {
        Err(format!(
            "{} metamorphic divergence(s), showing at most 10:\n{}",
            failures.len(),
            failures.join("\n")
        ))
    }
}

/// Self-consistency needs no oracle, so unlike the differential packs this
/// one is not `#[ignore]`d - it runs on every plain `cargo test`.
#[test]
fn metamorphic_equivalences_hold() {
    run_metamorphic().unwrap_or_else(|error| panic!("{error}"));
}

fn order_all(columns: usize) -> String {
    let keys = (1..=columns).map(|n| n.to_string()).collect::<Vec<_>>();
    format!(" ORDER BY {}", keys.join(", "))
}

/// A generated query held as clauses, so the metamorphic pack can rewrite
/// individual clauses into provably-equivalent forms and re-render. The
/// fuzzer renders the same parts straight to SQL - one grammar, two packs.
struct QueryParts {
    family: &'static str,
    select: Vec<String>,
    /// None for scalar-only queries (no FROM at all).
    from: Option<String>,
    /// The same FROM with the inner-join sides swapped, when that is an
    /// equivalence (never for LEFT JOIN).
    from_commuted: Option<String>,
    where_clause: Option<String>,
    group_by: Option<String>,
    having: Option<String>,
    /// How many leading select positions the total order covers (0 = none).
    order_columns: usize,
    limit: Option<u32>,
}

impl QueryParts {
    fn render(&self) -> String {
        self.render_with(
            self.from.as_deref(),
            self.where_clause.as_deref(),
            self.having.as_deref(),
        )
    }

    fn render_with(
        &self,
        from: Option<&str>,
        where_clause: Option<&str>,
        having: Option<&str>,
    ) -> String {
        let mut sql = format!("SELECT {}", self.select.join(", "));
        if let Some(from) = from {
            sql.push_str(" FROM ");
            sql.push_str(from);
        }
        if let Some(predicate) = where_clause {
            sql.push_str(" WHERE ");
            sql.push_str(predicate);
        }
        if let Some(group) = &self.group_by {
            sql.push_str(" GROUP BY ");
            sql.push_str(group);
        }
        if let Some(having) = having {
            sql.push_str(" HAVING ");
            sql.push_str(having);
        }
        if self.order_columns > 0 {
            sql.push_str(&order_all(self.order_columns));
        }
        if let Some(limit) = self.limit {
            use std::fmt::Write as _;
            let _ = write!(sql, " LIMIT {limit}");
        }
        sql
    }

    /// The clause body without ORDER BY / LIMIT, for wrapping in a derived
    /// table or a UNION ALL arm where the outer query owns the ordering.
    fn render_inner(&self, where_clause: Option<&str>) -> String {
        let ordered = QueryParts {
            family: self.family,
            select: self.select.clone(),
            from: self.from.clone(),
            from_commuted: None,
            where_clause: where_clause.map(ToOwned::to_owned),
            group_by: self.group_by.clone(),
            having: self.having.clone(),
            order_columns: 0,
            limit: None,
        };
        ordered.render()
    }

    fn render_tail(&self) -> String {
        let mut tail = String::new();
        if self.order_columns > 0 {
            tail.push_str(&order_all(self.order_columns));
        }
        if let Some(limit) = self.limit {
            use std::fmt::Write as _;
            let _ = write!(tail, " LIMIT {limit}");
        }
        tail
    }
}

#[allow(clippy::too_many_lines)]
fn generate_parts(rng: &mut Xorshift) -> QueryParts {
    match rng.below(20) {
        // Scalar-only: expressions with no FROM.
        0 => {
            let picks = 1 + rng.below(3);
            let exprs = (0..picks)
                .map(|_| {
                    if rng.below(2) == 0 {
                        num_expr(rng, 'e', 2)
                            .replace("e.id", "5")
                            .replace("e.score", "30")
                            .replace("e.name", "'event-03'")
                            .replace("e.note", "NULL")
                    } else {
                        str_expr(rng, 'e', 2)
                            .replace("e.name", "'event-03'")
                            .replace("e.note", "NULL")
                    }
                })
                .collect::<Vec<_>>();
            QueryParts {
                family: "scalar",
                select: exprs,
                from: None,
                from_commuted: None,
                where_clause: None,
                group_by: None,
                having: None,
                order_columns: 0,
                limit: None,
            }
        }
        // Single-table filter + projection.
        1 => {
            let (alias, table) = *rng.pick(&[('e', "events"), ('u', "users"), ('o', "orders")]);
            let picks = 1 + rng.below(3);
            let exprs = (0..picks)
                .map(|_| {
                    if rng.below(2) == 0 || alias == 'o' {
                        num_expr(rng, alias, 2)
                    } else {
                        str_expr(rng, alias, 2)
                    }
                })
                .collect::<Vec<_>>();
            let order_columns = exprs.len();
            QueryParts {
                family: "single-table",
                select: exprs,
                from: Some(format!("{table} {alias}")),
                from_commuted: None,
                where_clause: Some(predicate(rng, alias, 1)),
                group_by: None,
                having: None,
                order_columns,
                limit: Some(50),
            }
        }
        // Grouped aggregates with HAVING.
        2 => {
            let (alias, table, group) = *rng.pick(&[
                ('e', "events", "e.active"),
                ('o', "orders", "o.status"),
                ('o', "orders", "o.user_id"),
            ]);
            let agg = *rng.pick(&["COUNT(*)", "SUM(1)", "MIN(2)", "COUNT(2)"]);
            let numeric = num_expr(rng, alias, 1);
            QueryParts {
                family: "grouped",
                select: vec![group.to_owned(), agg.to_owned(), format!("SUM({numeric})")],
                from: Some(format!("{table} {alias}")),
                from_commuted: None,
                where_clause: Some(predicate(rng, alias, 0)),
                group_by: Some(group.to_owned()),
                having: Some(format!("COUNT(*) >= {}", rng.below(3))),
                order_columns: 3,
                limit: None,
            }
        }
        // Two-table equijoin.
        3 => {
            let picks = 1 + rng.below(2);
            let mut exprs = (0..picks)
                .map(|_| num_expr(rng, 'o', 1))
                .collect::<Vec<_>>();
            exprs.push(str_expr(rng, 'u', 1));
            let join = *rng.pick(&["JOIN", "LEFT JOIN"]);
            let order_columns = exprs.len();
            let from_commuted =
                (join == "JOIN").then(|| "users u JOIN orders o ON o.user_id = u.id".to_owned());
            QueryParts {
                family: "two-table-join",
                select: exprs,
                from: Some(format!("orders o {join} users u ON o.user_id = u.id")),
                from_commuted,
                where_clause: Some(predicate(rng, 'o', 1)),
                group_by: None,
                having: None,
                order_columns,
                limit: Some(50),
            }
        }
        // Three-table chain across all fixtures.
        4 => {
            let expr_e = num_expr(rng, 'e', 1);
            let expr_o = num_expr(rng, 'o', 1);
            QueryParts {
                family: "three-table-join",
                select: vec!["e.id".to_owned(), expr_e, expr_o],
                from: Some(
                    "events e JOIN orders o ON o.id = e.id \
                     LEFT JOIN users u ON u.id = o.user_id"
                        .to_owned(),
                ),
                from_commuted: None,
                where_clause: Some(predicate(rng, 'e', 1)),
                group_by: None,
                having: None,
                order_columns: 3,
                limit: Some(50),
            }
        }
        // Exact DECIMAL operations with positive, zero and negative digit
        // counts. These are column-native rather than scalar constants so
        // every statement exercises typed vectors.
        5 => {
            let digits = *rng.pick(&[-2_i32, -1, 0, 1, 2, 3, 4]);
            let threshold = *rng.pick(&["0.00", "7.00", "10.50", "100.00"]);
            let offset = *rng.pick(&["-10.25", "-1.00", "0.00", "1.00", "10.25"]);
            let factor = 1 + rng.below(5);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "decimal",
                select: vec![
                    "o.id".to_owned(),
                    format!("ROUND(o.total + {offset}, {digits})"),
                    format!("TRUNCATE(o.total * {factor}, {digits})"),
                    "CEIL(o.total)".to_owned(),
                    "FLOOR(o.total)".to_owned(),
                ],
                from: Some("orders o".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("o.total >= {threshold} AND o.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 5,
                limit: Some(50),
            }
        }
        // Calendar and clock extraction over a native DATETIME column.
        6 => {
            let format = *rng.pick(&["%Y-%m-%d", "%x-%v", "%W %H:%i:%s", "%b %e, %Y"]);
            let floor = *rng.pick(&[
                "'2024-01-01 00:00:00'",
                "'2024-02-29 00:00:00'",
                "'2025-01-01 00:00:00'",
            ]);
            let unit = *rng.pick(&["DAY", "HOUR", "MONTH", "YEAR"]);
            let shift = rng.below(31);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "temporal",
                select: vec![
                    "o.id".to_owned(),
                    "YEAR(o.placed_at)".to_owned(),
                    "MONTH(o.placed_at)".to_owned(),
                    "DAY(o.placed_at)".to_owned(),
                    "HOUR(o.placed_at)".to_owned(),
                    format!("DATE_FORMAT(o.placed_at, '{format}')"),
                    format!("TIMESTAMPDIFF({unit}, '2024-01-01', o.placed_at)"),
                    format!("DATE_ADD(o.placed_at, INTERVAL {shift} DAY)"),
                ],
                from: Some("orders o".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("o.placed_at >= {floor} AND o.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 8,
                limit: Some(50),
            }
        }
        // JSON value, text and type carriers in one row. Ordering by the
        // unique id avoids assuming an ordering for JSON containers.
        7 => {
            let path = *rng.pick(&["$.score", "$.tags", "$.items", "$.missing"]);
            let second_path = *rng.pick(&["$.score", "$.tags[0]", "$.items[1]", "$.missing"]);
            let mode = *rng.pick(&["one", "all"]);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "json",
                select: vec![
                    "o.id".to_owned(),
                    format!("JSON_EXTRACT(o.meta, '{path}')"),
                    format!("JSON_UNQUOTE(JSON_EXTRACT(o.meta, '{path}'))"),
                    format!("JSON_TYPE(JSON_EXTRACT(o.meta, '{path}'))"),
                    format!("JSON_LENGTH(o.meta, '{second_path}')"),
                    format!("JSON_CONTAINS_PATH(o.meta, '{mode}', '{path}', '{second_path}')"),
                ],
                from: Some("orders o".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("o.meta IS NOT NULL AND o.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 1,
                limit: Some(50),
            }
        }
        // ENUM equality/range and ordinal ordering in one statement.
        8 => {
            let label = *rng.pick(&ENUM_LABELS);
            let filter = *rng.pick(&ENUM_LABELS);
            let comparator = *rng.pick(&["<", "<=", ">", ">="]);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "enum",
                select: vec![
                    "o.status".to_owned(),
                    "o.id".to_owned(),
                    format!("o.status = '{label}'"),
                    format!("o.status {comparator} '{label}'"),
                ],
                from: Some("orders o".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("o.status <> '{filter}' AND o.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 4,
                limit: Some(50),
            }
        }
        // Windows over exact DECIMAL and ENUM inputs. The explicit frame
        // makes cumulative semantics independent of the default frame.
        9 => {
            let partition = *rng.pick(&["o.status", "o.user_id"]);
            let order = *rng.pick(&["o.id", "o.total, o.id", "o.placed_at, o.id"]);
            let ranking = *rng.pick(&["ROW_NUMBER", "RANK", "DENSE_RANK"]);
            let frame = *rng.pick(&["UNBOUNDED PRECEDING", "2 PRECEDING"]);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "window",
                select: vec![
                    "o.id".to_owned(),
                    "o.status".to_owned(),
                    format!("{ranking}() OVER (PARTITION BY {partition} ORDER BY {order})"),
                    format!(
                        "SUM(o.total) OVER (PARTITION BY {partition} ORDER BY {order} ROWS BETWEEN {frame} AND CURRENT ROW)"
                    ),
                ],
                from: Some("orders o".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("o.id > 0 AND o.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 4,
                limit: Some(50),
            }
        }
        // Conditional and NULL propagation over nullable source text and
        // signed numeric values.
        10 => {
            let threshold = 10 + rng.below(91);
            let fallback = *rng.pick(&["'missing'", "'fallback'", "''"]);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "conditional-null",
                select: vec![
                    "e.id".to_owned(),
                    format!("IF(e.score >= {threshold}, e.score, -e.score)"),
                    format!("COALESCE(e.note, e.name, {fallback})"),
                    "NULLIF(e.note, e.name)".to_owned(),
                    format!(
                        "CASE WHEN e.note IS NULL THEN {fallback} WHEN e.active THEN UPPER(e.note) ELSE LOWER(e.note) END"
                    ),
                ],
                from: Some("events e".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("e.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 1,
                limit: Some(50),
            }
        }
        // MySQL string length, slicing and search semantics over nullable
        // and non-null source columns.
        11 => {
            let start = 1 + rng.below(4);
            let width = 1 + rng.below(6);
            let modulus = 2 + rng.below(7);
            let needle = *rng.pick(&["'a'", "'A'", "'-'", "'event'"]);
            QueryParts {
                family: "string",
                select: vec![
                    "e.id".to_owned(),
                    "CONCAT(e.name, ':', IFNULL(e.note, 'NULL'))".to_owned(),
                    format!("SUBSTRING(e.name, {start}, {width})"),
                    format!("LOCATE({needle}, e.name)"),
                    "REPLACE(LOWER(e.name), 'event', 'row')".to_owned(),
                    "LENGTH(e.note)".to_owned(),
                    "CHAR_LENGTH(e.note)".to_owned(),
                ],
                from: Some("events e".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("e.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 1,
                limit: Some(50),
            }
        }
        // Correlated scalar, EXISTS and IN subqueries in one projection.
        12 => {
            let floor = rng.below(8);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "correlated-subquery",
                select: vec![
                    "e.id".to_owned(),
                    "(SELECT MAX(u.id) FROM users u WHERE u.id <= e.id)".to_owned(),
                    format!(
                        "EXISTS(SELECT 1 FROM orders o WHERE o.id = e.id AND o.user_id >= {floor})"
                    ),
                    format!("e.id IN (SELECT o.id FROM orders o WHERE o.user_id >= {floor})"),
                ],
                from: Some("events e".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("e.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 1,
                limit: Some(50),
            }
        }
        // A derived UNION ALL mixes two physical sources while the outer
        // filter and order remain deterministic.
        13 => {
            let event_floor = 1 + rng.below(8);
            let user_floor = 1 + rng.below(7);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "derived-set",
                select: vec!["x.id".to_owned(), "x.label".to_owned()],
                from: Some(format!(
                    "(SELECT e.id, e.name AS label FROM events e WHERE e.id >= {event_floor} UNION ALL SELECT u.id + 100, u.name FROM users u WHERE u.id >= {user_floor}) x"
                )),
                from_commuted: None,
                where_clause: Some(format!("x.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 2,
                limit: Some(50),
            }
        }
        // Exact integer math plus domain-safe approximate functions. Float
        // results use the oracle comparator's explicit tolerance.
        14 => {
            let adjustment = rng.below(21);
            let divisor = 1 + rng.below(9);
            let exponent = 2 + rng.below(3);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "numeric-functions",
                select: vec![
                    "e.id".to_owned(),
                    format!("ABS(e.score - {adjustment})"),
                    format!("SIGN(e.score - {adjustment})"),
                    format!("MOD(e.score, {divisor})"),
                    format!("GREATEST(e.score, {adjustment})"),
                    format!("LEAST(e.score, {adjustment})"),
                    format!("POWER(e.id, {exponent})"),
                    "ROUND(SQRT(e.score), 6)".to_owned(),
                ],
                from: Some("events e".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("e.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 1,
                limit: Some(50),
            }
        }
        16..=19 => {
            let column = *rng.pick(&["n", "u", "frac", "approx"]);
            let rhs = *rng.pick(&["0", "1", "NULL", "'1'", "-1.005"]);
            let kind = rng.below(4);
            let expression = match kind {
                0 => format!(
                    "{column} {} {rhs}",
                    rng.pick(&["=", "<=>", "<", ">=", "<>"])
                ),
                1 => format!(
                    "{column} IN (SELECT n FROM bounds WHERE id <= {})",
                    rng.below(9)
                ),
                2 => format!(
                    "SUBSTRING(txt, {}, {})",
                    i64::try_from(rng.below(25)).expect("small offset") - 12,
                    rng.below(12)
                ),
                _ => format!(
                    "COUNT(txt) OVER (ORDER BY id ROWS BETWEEN {} PRECEDING AND CURRENT ROW)",
                    rng.below(4)
                ),
            };
            QueryParts {
                family: [
                    "boundary-scalar",
                    "boundary-membership",
                    "boundary-string",
                    "boundary-window",
                ][kind],
                select: vec!["id".into(), expression],
                from: Some("bounds".into()),
                from_commuted: None,
                where_clause: Some(format!("id >= {}", rng.below(8))),
                group_by: None,
                having: None,
                order_columns: 1,
                limit: Some(8),
            }
        }
        // Deterministic hashes and encodings used by BI symmetric-aggregate
        // SQL and application-generated identifiers.
        _ => {
            let sha_bits = *rng.pick(&[224, 256, 384, 512]);
            let modulus = 2 + rng.below(7);
            QueryParts {
                family: "hash-encoding",
                select: vec![
                    "e.id".to_owned(),
                    "MD5(e.name)".to_owned(),
                    "SHA1(e.name)".to_owned(),
                    format!("SHA2(e.name, {sha_bits})"),
                    "CRC32(e.name)".to_owned(),
                    "HEX(e.name)".to_owned(),
                    "BIN(e.id)".to_owned(),
                    "OCT(e.id)".to_owned(),
                ],
                from: Some("events e".to_owned()),
                from_commuted: None,
                where_clause: Some(format!("e.id % {modulus} <> 0")),
                group_by: None,
                having: None,
                order_columns: 1,
                limit: Some(50),
            }
        }
    }
}

#[test]
fn fuzz_seed_parser_accepts_decimal_and_hex() {
    assert_eq!(parse_seed("42").expect("decimal seed"), 42);
    assert_eq!(parse_seed("0xDEADBEEF").expect("hex seed"), 0xDEAD_BEEF);
    assert!(parse_seed("not-a-seed").is_err());
}

#[test]
fn generated_corpus_reaches_every_query_family() {
    let mut rng = Xorshift(0xA11C_E55E);
    let mut families = BTreeSet::new();
    let mut unique = BTreeSet::new();
    for _ in 0..1_000 {
        let parts = generate_parts(&mut rng);
        families.insert(parts.family);
        unique.insert(parts.render());
    }
    assert_eq!(
        families,
        BTreeSet::from([
            "boundary-scalar",
            "boundary-membership",
            "boundary-string",
            "boundary-window",
            "decimal",
            "conditional-null",
            "correlated-subquery",
            "derived-set",
            "enum",
            "grouped",
            "hash-encoding",
            "json",
            "numeric-functions",
            "scalar",
            "single-table",
            "string",
            "temporal",
            "three-table-join",
            "two-table-join",
            "window",
        ])
    );
    assert!(
        unique.len() >= 850,
        "only {} unique SQL strings",
        unique.len()
    );
}

fn mysql_metamorphic(mysql: &MysqlContainer) -> Result<Vec<serde_json::Value>, String> {
    let mut rng = Xorshift(0xA11C_E55E);
    let mut outcomes = Vec::new();
    for index in 0..40 {
        let parts = generate_parts(&mut rng);
        let base = OracleCase {
            sql_mode: "",
            family: parts.family,
            sql: parts.render(),
            ordered: true,
        };
        for (label, sql) in metamorphic_variants(&parts) {
            let variant = OracleCase {
                sql_mode: "",
                family: label,
                sql,
                ordered: true,
            };
            let results = oracle_transport::execute_all(mysql, &[base.clone(), variant.clone()])?;
            let pass = match (&results[0], &results[1]) {
                (Ok(a), Ok(b)) => oracle_rows_equal(a, b, true),
                _ => false,
            };
            outcomes.push(serde_json::json!({"index":index,"transformation":label,"baseSQL":base.sql,"variantSQL":variant.sql,"status":if pass {"PASS"} else {"REJECTED_EQUIVALENCE"},"results":results}));
        }
    }
    Ok(outcomes)
}

#[test]
fn candidate_worker_executes_aggregate_under_process_limits() {
    assert_eq!(
        oracle_candidates::bounded_execute("SELECT SUM(score) FROM events")
            .expect("bounded aggregate"),
        vec![vec![OracleValue::Exact("550".into())]]
    );
}

/// Each fixture copy moves its keys this far, as the corpus benchmark does.
const PROBE_KEY_STRIDE: u64 = 1_000_000;

/// A fixture row copied with its key, and `user_id` where it has one, moved
/// `offset` along.
fn probe_copy(row: &StoredRow, offset: u64, user_id: Option<usize>) -> StoredRow {
    let shift = |value: &Value| match value {
        Value::UInt64(value) => Value::UInt64(value + offset),
        Value::Int64(value) => Value::Int64(value + i64::try_from(offset).expect("offset fits")),
        other => other.clone(),
    };
    let mut values = row.values().to_vec();
    values[0] = shift(&values[0]);
    if let Some(position) = user_id {
        values[position] = shift(&values[position]);
    }
    let key = match &values[0] {
        Value::UInt64(value) => KeyPart::UInt64(*value),
        Value::Int64(value) => KeyPart::Int64(*value),
        other => panic!("fixture keys are integers, not {other:?}"),
    };
    StoredRow::new(
        PrimaryKey::new(vec![key]).expect("key"),
        values,
        row.version(),
        false,
    )
}

fn probe_csv_fields(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut quoted = false;
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' if quoted && characters.peek() == Some(&'"') => {
                characters.next();
                fields.last_mut().expect("field").push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(String::new()),
            other => fields.last_mut().expect("field").push(other),
        }
    }
    fields
}

/// Reruns, in process, the corpus cases Pintail failed at scale 10,000 in
/// `benchmark/corpus/results.csv` while `MySQL` answered them, over the
/// fixture amplified the way the benchmark amplifies it. Prints each case's
/// time or failure; asserts nothing. Run with `--ignored`; set
/// `PINTAIL_CORPUS_PROBE_SCALE` for another scale.
#[test]
#[ignore = "diagnostic probe of the corpus benchmark's failing cases"]
// One diagnostic: it loads four amplified tables, then times and prints each
// case. Splitting it would only pass the fixture between pieces.
#[allow(clippy::too_many_lines)]
fn corpus_scale_probe() {
    let scale = std::env::var("PINTAIL_CORPUS_PROBE_SCALE")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(10_000);
    let csv = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmark/corpus/results.csv"),
    )
    .expect("corpus results");
    let mut lines = csv.lines();
    let header = probe_csv_fields(lines.next().expect("header"));
    let column = |name: &str| {
        header
            .iter()
            .position(|field| field == name)
            .unwrap_or_else(|| panic!("results.csv has no {name} column"))
    };
    let (scale_at, id_at, pintail_at, mysql_at, sql_at) = (
        column("scale"),
        column("id"),
        column("pintail_status"),
        column("mysql_status"),
        column("sql"),
    );
    let mut seen = BTreeSet::new();
    let cases = lines
        .map(probe_csv_fields)
        .filter(|fields| {
            fields[scale_at] == "10000" && fields[pintail_at] != "ok" && fields[mysql_at] == "ok"
        })
        .filter(|fields| seen.insert(fields[id_at].clone()))
        .filter(|fields| {
            std::env::var("PINTAIL_CORPUS_PROBE_IDS").map_or(true, |ids| {
                ids.split(',').any(|id| fields[id_at].starts_with(id))
            })
        })
        .map(|fields| {
            (
                fields[id_at].clone(),
                fields[pintail_at].clone(),
                fields[sql_at].clone(),
            )
        })
        .collect::<Vec<_>>();

    // Ad hoc statements, separated by `;;`, replace the corpus cases.
    let cases = match std::env::var("PINTAIL_CORPUS_PROBE_SQL") {
        Ok(statements) => statements
            .split(";;")
            .enumerate()
            .map(|(index, sql)| {
                (
                    format!("adhoc-{index}"),
                    "adhoc".to_owned(),
                    sql.trim().to_owned(),
                )
            })
            .collect(),
        Err(_) => cases,
    };
    let copies = |rows: Vec<StoredRow>, user_id: Option<usize>| {
        (0..scale)
            .flat_map(|copy| {
                rows.iter()
                    .map(move |row| probe_copy(row, copy * PROBE_KEY_STRIDE, user_id))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let open = |schema: TableSchema, rows: Vec<StoredRow>| {
        let directory = tempfile::tempdir().expect("directory");
        let mut store =
            TableStore::open(directory.path(), schema, StoreOptions::default()).expect("store");
        let count = u64::try_from(rows.len()).expect("row count");
        store.bulk_ingest_snapshot(rows).expect("rows");
        (directory, store, count)
    };
    let (_events_directory, events, events_rows) = open(
        events_schema().expect("events schema"),
        copies((1..=10).map(event_row).collect(), None),
    );
    let (_users_directory, users, users_rows) = open(
        users_schema().expect("users schema"),
        copies((1..=8).map(user_row).collect(), None),
    );
    let (_orders_directory, orders, orders_rows) = open(
        orders_schema().expect("orders schema"),
        copies(order_rows(), Some(1)),
    );
    let (_bounds_directory, bounds, bounds_rows) = open(
        oracle_boundaries::schema(),
        copies(oracle_boundaries::rows(), None),
    );
    let entry = |id: TableId, name: &str, schema: TableSchema, rows: u64| {
        TableEntry::new(id, name, schema, TableStatistics::with_row_count(rows))
            .expect("entry")
            .with_key_columns([1])
            .expect("key")
    };
    let catalog = CatalogSnapshot::new([DatabaseEntry::new(
        DATABASE_ID,
        "app",
        [
            entry(
                EVENTS_ID,
                "events",
                events_schema().expect("schema"),
                events_rows,
            ),
            entry(
                USERS_ID,
                "users",
                users_schema().expect("schema"),
                users_rows,
            ),
            entry(
                ORDERS_ID,
                "orders",
                orders_schema().expect("schema"),
                orders_rows,
            ),
            entry(
                TableId::new(4),
                "bounds",
                oracle_boundaries::schema(),
                bounds_rows,
            ),
        ],
    )
    .expect("database")])
    .expect("catalog");
    let snapshots = [
        events.snapshot(),
        users.snapshot(),
        orders.snapshot(),
        bounds.snapshot(),
    ];
    let provider = SnapshotScanProvider::new([
        (DATABASE_ID, EVENTS_ID, &snapshots[0]),
        (DATABASE_ID, USERS_ID, &snapshots[1]),
        (DATABASE_ID, ORDERS_ID, &snapshots[2]),
        (DATABASE_ID, TableId::new(4), &snapshots[3]),
    ])
    .expect("provider");
    eprintln!(
        "scale {scale}: events {events_rows}, users {users_rows}, orders {orders_rows}, bounds {bounds_rows}; {} cases",
        cases.len()
    );
    let mut answered = 0;
    for (id, before, sql) in &cases {
        let started = std::time::Instant::now();
        let outcome = (|| -> Result<usize, String> {
            let bound = Binder::new(&catalog, Some("app"))
                .bind(&parse_statement(sql).map_err(|error| format!("parse: {error}"))?)
                .map_err(|error| format!("bind: {error}"))?;
            let physical = PhysicalPlanner::plan(
                Optimizer::optimize(LogicalPlanner::plan(bound)),
                Collation::default(),
            )
            .map_err(|error| format!("plan: {error}"))?;
            if std::env::var_os("PINTAIL_CORPUS_PROBE_PLAN").is_some() {
                let rendered = format!("{physical:?}");
                let shape = [
                    "KeyLookupJoin",
                    "HashJoin",
                    "NestedLoopJoin",
                    "CrossJoin",
                    "PreparedIn",
                    "InList",
                    "InSubquery",
                    "ExistsSubquery",
                    "ScalarSubquery",
                    "Semi",
                    "Anti",
                ]
                .iter()
                .map(|token| format!("{token}x{}", rendered.matches(token).count()))
                .collect::<Vec<_>>();
                eprintln!("plan {id}: {}", shape.join(" "));
            }
            let mut execution = Execution::start_with_deadline(
                physical,
                &provider,
                4 * 1024 * 1024 * 1024,
                Some(started + Duration::from_secs(10)),
                Collation::default(),
            )
            .map_err(|error| error.to_string())?;
            let mut rows = 0;
            while let Some(batch) = execution.next_batch().map_err(|error| error.to_string())? {
                if std::env::var_os("PINTAIL_CORPUS_PROBE_ROWS").is_some() {
                    for row in batch.selection().selected_rows().take(8) {
                        let values = batch
                            .columns()
                            .iter()
                            .map(|column| format!("{:?}", column.value(row)))
                            .collect::<Vec<_>>();
                        eprintln!("    row: {}", values.join(" | "));
                    }
                }
                rows += batch.visible_row_count();
            }
            // PINTAIL_PROFILE: every operator's time, rows and peak
            // reservation, as the wire engine logs them.
            if let Some(profile) = execution.profile() {
                eprintln!("{}", profile.render().trim_end());
            }
            Ok(rows)
        })();
        let elapsed = started.elapsed();
        let status = match &outcome {
            Ok(rows) => {
                answered += 1;
                format!("ok {rows} rows")
            }
            Err(error) => error.chars().take(60).collect(),
        };
        eprintln!(
            "{:>10.1} ms  {id} was {before:<7} now {status:<40} {}",
            elapsed.as_secs_f64() * 1000.0,
            sql.chars().take(110).collect::<String>()
        );
    }
    eprintln!("{answered} of {} answered", cases.len());
}
