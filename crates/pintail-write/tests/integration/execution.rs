//! The write path end to end: publish a table, commit rows, and prove they
//! survive a reopen. These run entirely in process — no docker, no server —
//! so the ordering rules in `docs/design/writable-mode.md` are testable at
//! unit speed.

use pintail_meta::MetaStore;
use pintail_sql::parse_statement;
use pintail_store::{TableSnapshot, table_directory};
use pintail_types::Value;
use pintail_write::{LocalDatabase, WriteOutcome};

struct Fixture {
    _directory: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    metadata_path: std::path::PathBuf,
    database: LocalDatabase,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().expect("temporary data directory");
    let data_dir = directory.path().to_path_buf();
    let metadata_path = data_dir.join("pintail-meta.db");
    let metadata = MetaStore::open(&metadata_path).expect("metadata");
    metadata
        .create_local_database("db-local", "scratch", "2026-08-24T00:00:00Z")
        .expect("create local database");
    drop(metadata);
    let database = LocalDatabase::new(&data_dir, &metadata_path, "db-local");
    Fixture {
        _directory: directory,
        data_dir,
        metadata_path,
        database,
    }
}

fn run(fixture: &Fixture, sql: &str) -> Result<WriteOutcome, pintail_write::WriteError> {
    fixture
        .database
        .execute(&parse_statement(sql).expect("parses"))
}

/// Reads the table back through the ordinary snapshot reader, which is what
/// a query would use — not through the writer's own state.
fn stored_rows(fixture: &Fixture, table: &str) -> Vec<Vec<Value>> {
    let catalog = fixture.database.catalog().expect("catalog");
    let source = catalog
        .iter()
        .find(|candidate| candidate.name == table)
        .unwrap_or_else(|| panic!("{table} is published"));
    let schema = source.table_schema_with_version(1).expect("schema");
    let root = fixture
        .data_dir
        .join("databases")
        .join("db-local")
        .join("tables");
    let snapshot =
        TableSnapshot::open(table_directory(&root, table), schema).expect("open snapshot");
    let mut rows = snapshot
        .scan()
        .expect("scan")
        .into_iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| format!("{left:?}").cmp(&format!("{right:?}")));
    rows
}

#[test]
fn a_table_is_created_and_rows_committed_survive_a_reopen() {
    let fixture = fixture();

    let created = run(
        &fixture,
        "CREATE TABLE notes (id BIGINT UNSIGNED NOT NULL, body VARCHAR(64) NOT NULL, \
         PRIMARY KEY (id))",
    )
    .expect("create");
    assert_eq!(
        created,
        WriteOutcome::TableCreated {
            table: "notes".to_owned(),
            existed: false
        }
    );

    let inserted = run(
        &fixture,
        "INSERT INTO notes (id, body) VALUES (1, 'first'), (2, 'second')",
    )
    .expect("insert");
    let WriteOutcome::RowsInserted { rows, version } = inserted else {
        panic!("expected an insert outcome");
    };
    assert_eq!(rows, 2);
    assert_eq!(version, 1, "the first commit is version 1");

    // A second statement is its own transaction and its own version.
    let WriteOutcome::RowsInserted {
        version: second, ..
    } = run(&fixture, "INSERT INTO notes (id, body) VALUES (3, 'third')").expect("insert")
    else {
        panic!("expected an insert outcome");
    };
    assert_eq!(second, 2);

    // Re-open everything from disk, exactly as a restarted process would.
    let reopened = LocalDatabase::new(&fixture.data_dir, &fixture.metadata_path, "db-local");
    let catalog = reopened.catalog().expect("catalog survives");
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].name, "notes");
    assert_eq!(catalog[0].key.columns, ["id"]);

    assert_eq!(
        stored_rows(&fixture, "notes"),
        [
            vec![Value::UInt64(1), Value::Utf8("first".to_owned())],
            vec![Value::UInt64(2), Value::Utf8("second".to_owned())],
            vec![Value::UInt64(3), Value::Utf8("third".to_owned())],
        ]
    );
}

#[test]
fn a_key_already_stored_is_refused_as_1062() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE notes (id BIGINT UNSIGNED, body TEXT, PRIMARY KEY (id))",
    )
    .expect("create");
    run(&fixture, "INSERT INTO notes (id, body) VALUES (1, 'first')").expect("insert");

    // The duplicate is against a COMMITTED row, not another row in the same
    // statement - the binder catches that case, this one needs the store.
    let error = run(&fixture, "INSERT INTO notes (id, body) VALUES (1, 'again')")
        .expect_err("duplicate refused");
    assert_eq!(error.mysql_code(), 1062);

    // The refused statement committed nothing.
    assert_eq!(
        stored_rows(&fixture, "notes"),
        [vec![Value::UInt64(1), Value::Utf8("first".to_owned())]]
    );
}

#[test]
fn a_partly_duplicate_batch_commits_nothing() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE notes (id BIGINT UNSIGNED, body TEXT, PRIMARY KEY (id))",
    )
    .expect("create");
    run(&fixture, "INSERT INTO notes (id, body) VALUES (1, 'first')").expect("insert");

    // Row 2 is new and row 1 collides: the whole statement must fail, or an
    // autocommit INSERT would be partially applied.
    let error = run(
        &fixture,
        "INSERT INTO notes (id, body) VALUES (2, 'new'), (1, 'collides')",
    )
    .expect_err("refused");
    assert_eq!(error.mysql_code(), 1062);
    assert_eq!(
        stored_rows(&fixture, "notes").len(),
        1,
        "the new row must not have landed either"
    );
}

#[test]
fn creating_the_same_table_twice_is_1050_unless_if_not_exists() {
    let fixture = fixture();
    let create = "CREATE TABLE notes (id BIGINT PRIMARY KEY, body TEXT)";
    run(&fixture, create).expect("create");

    let error = run(&fixture, create).expect_err("second create");
    assert_eq!(error.mysql_code(), 1050);

    let repeated = run(
        &fixture,
        "CREATE TABLE IF NOT EXISTS notes (id BIGINT PRIMARY KEY, body TEXT)",
    )
    .expect("if not exists");
    assert_eq!(
        repeated,
        WriteOutcome::TableCreated {
            table: "notes".to_owned(),
            existed: true
        }
    );
    assert_eq!(fixture.database.catalog().unwrap().len(), 1);
}

/// One connection creates tables while every CREATE of another fails: each
/// table the first was told of is there, with its row and its files.
#[test]
fn failing_creates_beside_another_connections_take_none_of_its_tables() {
    const TABLES: usize = 60;
    let fixture = fixture();
    let root = fixture
        .data_dir
        .join("databases")
        .join("db-local")
        .join("tables");
    let done = std::sync::atomic::AtomicBool::new(false);
    let connection = || LocalDatabase::new(&fixture.data_dir, &fixture.metadata_path, "db-local");
    let create = |database: &LocalDatabase, name: &str| {
        let sql = format!("CREATE TABLE {name} (id BIGINT PRIMARY KEY)");
        database.execute(&parse_statement(&sql).expect("parses"))
    };
    std::thread::scope(|threads| {
        threads.spawn(|| {
            let failing = connection();
            let blocked = table_directory(&root, "blocked");
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                std::fs::create_dir_all(&blocked).expect("directory in the way");
                std::fs::write(blocked.join("manifest.ptm"), b"not a manifest").expect("file");
                create(&failing, "blocked").expect_err("the create fails");
            }
        });
        let ours = connection();
        let outcomes = (0..TABLES)
            .map(|index| create(&ours, &format!("ours_{index}")))
            .collect::<Vec<_>>();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        for outcome in outcomes {
            outcome.expect("a create beside failing ones");
        }
    });
    for index in 0..TABLES {
        let name = format!("ours_{index}");
        run(&fixture, &format!("INSERT INTO {name} VALUES (1)")).expect("insert");
        assert_eq!(stored_rows(&fixture, &name), [[Value::Int64(1)]]);
    }
}

/// Several connections create tables at once: once all are told of theirs,
/// every table is in the catalog, whichever connection wrote it last. Each
/// round is looked at by itself, because the next one's writes would bring
/// back a table this one lost.
#[test]
fn creates_running_together_all_reach_the_catalog() {
    const CONNECTIONS: usize = 8;
    const TABLES: usize = 25;
    let fixture = fixture();
    let start = std::sync::Barrier::new(CONNECTIONS);
    std::thread::scope(|threads| {
        for connection in 0..CONNECTIONS {
            let (fixture, start) = (&fixture, &start);
            threads.spawn(move || {
                let database =
                    LocalDatabase::new(&fixture.data_dir, &fixture.metadata_path, "db-local");
                for table in 0..TABLES {
                    let sql = format!("CREATE TABLE t{connection}_{table} (id BIGINT PRIMARY KEY)");
                    start.wait();
                    database
                        .execute(&parse_statement(&sql).expect("parses"))
                        .expect("create");
                    start.wait();
                    let catalog = database.catalog().expect("catalog");
                    assert_eq!(catalog.len(), CONNECTIONS * (table + 1));
                }
            });
        }
    });
    let catalog = fixture.database.catalog().expect("catalog");
    assert_eq!(catalog.len(), CONNECTIONS * TABLES);
    for table in catalog {
        run(&fixture, &format!("INSERT INTO {} VALUES (1)", table.name)).expect("insert");
    }
}

/// Two connections create one table at once, spelled alike or not: it is
/// created once and stays, and the second is told what it would be told a
/// moment later.
#[test]
fn one_table_created_twice_at_once_is_created_once() {
    for (names, if_not_exists) in [
        (["notes", "Notes"], ""),
        (["notes", "notes"], ""),
        (["notes", "NOTES"], "IF NOT EXISTS "),
        (["notes", "notes"], "IF NOT EXISTS "),
    ] {
        for _ in 0..10 {
            let fixture = fixture();
            let start = std::sync::Barrier::new(2);
            let outcomes = std::thread::scope(|threads| {
                names
                    .map(|name| {
                        let (fixture, start) = (&fixture, &start);
                        threads.spawn(move || {
                            let sql = format!(
                                "CREATE TABLE {if_not_exists}{name} (id BIGINT PRIMARY KEY)"
                            );
                            let statement = parse_statement(&sql).expect("parses");
                            let database = LocalDatabase::new(
                                &fixture.data_dir,
                                &fixture.metadata_path,
                                "db-local",
                            );
                            start.wait();
                            database.execute(&statement)
                        })
                    })
                    .map(|thread| thread.join().expect("a connection"))
            });
            let created = outcomes
                .iter()
                .filter(|outcome| {
                    matches!(
                        outcome,
                        Ok(WriteOutcome::TableCreated { existed: false, .. })
                    )
                })
                .count();
            assert_eq!(created, 1, "{outcomes:?}");
            for outcome in outcomes {
                match outcome {
                    Ok(WriteOutcome::TableCreated { existed, .. }) => {
                        assert!(!existed || !if_not_exists.is_empty());
                    }
                    Ok(other) => panic!("{other:?}"),
                    Err(error) => {
                        assert!(if_not_exists.is_empty(), "{error}");
                        assert_eq!(error.mysql_code(), 1050);
                    }
                }
            }
            assert_eq!(fixture.database.catalog().expect("catalog").len(), 1);
            run(&fixture, "INSERT INTO notes VALUES (1)").expect("the table is there");
        }
    }
}

/// The control plane stops taking writes late in a CREATE TABLE, so that
/// not even the clean-up lands, and then recovers: the statement can be made
/// again in the same process, under any spelling of the name.
#[test]
fn a_create_the_control_plane_cut_short_can_be_made_again() {
    let refused_writes = [
        "BEFORE INSERT ON schema_history",
        "BEFORE UPDATE OF state ON tables",
        "BEFORE UPDATE OF probe_json ON databases",
    ];
    let cases = refused_writes.map(|write| [(write, "notes"), (write, "NOTES")]);
    for (refused_write, spelling) in cases.into_iter().flatten() {
        let fixture = fixture();
        run(&fixture, "CREATE TABLE kept (id BIGINT PRIMARY KEY)").expect("create");
        let control = rusqlite::Connection::open(&fixture.metadata_path).expect("control plane");
        control
            .execute_batch(&format!(
                "CREATE TRIGGER late {refused_write} BEGIN SELECT RAISE(ABORT, 'full'); END; \
                 CREATE TRIGGER clean_up BEFORE DELETE ON tables \
                 BEGIN SELECT RAISE(ABORT, 'full'); END;"
            ))
            .expect("refuse writes");
        let refused = run(&fixture, "CREATE TABLE notes (id BIGINT PRIMARY KEY)")
            .expect_err("the control plane is full");
        assert_ne!(refused.mysql_code(), 1050, "{refused_write}");
        run(&fixture, "INSERT INTO notes VALUES (1)").expect_err("no such table");

        control
            .execute_batch("DROP TRIGGER late; DROP TRIGGER clean_up;")
            .expect("take writes again");
        let again = format!("CREATE TABLE {spelling} (id BIGINT PRIMARY KEY)");
        let created = run(&fixture, &again).expect("again");
        assert!(matches!(
            created,
            WriteOutcome::TableCreated { existed: false, .. }
        ));
        run(&fixture, "INSERT INTO notes VALUES (1)").expect("insert");
        run(&fixture, "INSERT INTO kept VALUES (1)").expect("insert");
        let names = fixture.database.catalog().expect("catalog");
        assert_eq!(names.len(), 2);
        assert!(names.iter().any(|table| table.name == spelling));
    }
}

/// An earlier release could leave `Notes` finished and `notes` half created
/// beside it. Where the file system ignores case both have one directory,
/// with the finished table's rows in it: only the half-made row goes, by
/// recovery and by the next CREATE alike.
#[test]
fn a_half_made_table_does_not_take_the_files_of_a_finished_one() {
    for recovery in [true, false] {
        let fixture = fixture();
        run(&fixture, "CREATE TABLE Notes (id BIGINT PRIMARY KEY)").expect("create");
        run(&fixture, "INSERT INTO Notes VALUES (7)").expect("insert");
        let metadata = MetaStore::open(&fixture.metadata_path).expect("metadata");
        metadata
            .begin_local_table("db-local", "notes", r#"["id"]"#)
            .expect("row");
        let root = fixture
            .data_dir
            .join("databases")
            .join("db-local")
            .join("tables");
        // The other table's directory where case is ignored, and one that
        // stands for it where it is not.
        let shared = table_directory(&root, "notes");
        std::fs::create_dir_all(&shared).expect("directory");
        if recovery {
            fixture.database.recover().expect("recover");
        } else {
            let refused = run(&fixture, "CREATE TABLE notes (id BIGINT PRIMARY KEY)")
                .expect_err("the table exists");
            assert_eq!(refused.mysql_code(), 1050);
        }
        assert!(shared.exists());
        assert!(
            metadata
                .incomplete_local_tables("db-local")
                .expect("incomplete")
                .is_empty()
        );
        assert_eq!(stored_rows(&fixture, "Notes"), [[Value::Int64(7)]]);
    }
}

/// `./data` and `/srv/data` are one database: whoever changes its tables
/// under the one waits for whoever does under the other.
#[test]
fn a_table_being_created_is_safe_from_recovery_under_another_spelling() {
    let fixture = fixture();
    let link = fixture.data_dir.with_extension("link");
    std::os::unix::fs::symlink(&fixture.data_dir, &link).expect("another spelling");
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            let spelled = LocalDatabase::new(&link, &fixture.metadata_path, "db-local");
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                spelled.recover().expect("recover");
            }
        });
        let outcomes = (0..40)
            .map(|table| {
                run(
                    &fixture,
                    &format!("CREATE TABLE t{table} (id BIGINT PRIMARY KEY)"),
                )
            })
            .collect::<Vec<_>>();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        for outcome in outcomes {
            outcome.expect("create");
        }
    });
    std::fs::remove_file(&link).expect("remove the link");
    assert_eq!(fixture.database.catalog().expect("catalog").len(), 40);
}

#[test]
fn a_table_left_mid_creation_is_removed_by_recovery() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE kept (id BIGINT PRIMARY KEY, body TEXT)",
    )
    .expect("create");

    // Simulate a crash between the catalog row and its publication: the row
    // exists as 'creating' and nothing else does.
    let metadata = MetaStore::open(&fixture.metadata_path).expect("metadata");
    metadata
        .begin_local_table("db-local", "half_built", r#"["id"]"#)
        .expect("register");
    drop(metadata);

    let removed = fixture.database.recover().expect("recover");
    assert_eq!(removed, ["half_built"]);

    let catalog = fixture.database.catalog().expect("catalog");
    assert_eq!(catalog.len(), 1, "only the published table survives");
    assert_eq!(catalog[0].name, "kept");
    // Recovery is idempotent.
    assert!(
        fixture
            .database
            .recover()
            .expect("recover again")
            .is_empty()
    );
}

#[test]
fn a_local_database_starts_with_no_tables() {
    let fixture = fixture();
    assert!(fixture.database.catalog().expect("catalog").is_empty());
    // Inserting into a table that was never created is 1146, not a panic.
    let error = run(&fixture, "INSERT INTO nothing (id) VALUES (1)").expect_err("no table");
    assert_eq!(error.mysql_code(), 1146);
}

#[test]
fn statements_a_local_database_does_not_accept_are_refused() {
    let fixture = fixture();
    for sql in [
        "UPDATE notes SET body = 'x' WHERE id = 1",
        "DELETE FROM notes WHERE id = 1",
        "DROP TABLE notes",
    ] {
        // Phases 3 and 4 add these; until then they must refuse rather than
        // silently do nothing.
        assert!(run(&fixture, sql).is_err(), "must refuse: {sql}");
    }
}

#[test]
fn temporal_writes_round_once_at_declared_precision_or_truncate() {
    for (mode, duration, moment) in [
        ("", "-00:00:00.111112", "1960-01-01 00:00:01.000000"),
        (
            "TIME_TRUNCATE_FRACTIONAL",
            "-00:00:00.111111",
            "1960-01-01 00:00:00.999999",
        ),
    ] {
        let fixture = fixture();
        pintail_sql::with_parse_mode(pintail_sql::ParseMode::from_sql_mode(mode), || {
            run(&fixture, "CREATE TABLE clocks (id BIGINT PRIMARY KEY, duration TIME(6), short_duration TIME(3), moment DATETIME(6))").unwrap();
            run(&fixture, "INSERT INTO clocks VALUES (1, '-00:00:00.1111115', '00:00:00.123499999', '1960-01-01 00:00:00.9999995')").unwrap();
        });
        assert_eq!(
            stored_rows(&fixture, "clocks"),
            vec![vec![
                Value::Int64(1),
                Value::Utf8(duration.into()),
                Value::Utf8("00:00:00.123".into()),
                Value::Utf8(moment.into())
            ]]
        );
    }
}

#[test]
fn enum_and_set_store_labels_with_the_declared_case() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE labels (choice ENUM('Alpha','Beta'), choices SET('Alpha','Beta'))",
    )
    .unwrap();
    run(&fixture, "INSERT INTO labels VALUES ('alpha','beta,alpha')").unwrap();
    assert_eq!(
        stored_rows(&fixture, "labels"),
        vec![vec![
            Value::Utf8("Alpha".into()),
            Value::Utf8("Alpha,Beta".into())
        ]]
    );
}

/// A hex literal in a numeric column is its big-endian value, not the text
/// its bytes spell: X'31' is 49 everywhere, and a DECIMAL is a numeric
/// column even though its storage carries canonical text.
#[test]
fn a_hex_literal_in_a_numeric_column_is_its_value() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE amounts (id BIGINT UNSIGNED NOT NULL, whole BIGINT NOT NULL, \
         exact DECIMAL(10,2) NOT NULL, label VARCHAR(8) NOT NULL, PRIMARY KEY (id))",
    )
    .expect("create");
    run(
        &fixture,
        "INSERT INTO amounts (id, whole, exact, label) VALUES (1, X'31', X'31', X'31')",
    )
    .expect("insert");
    assert_eq!(
        stored_rows(&fixture, "amounts"),
        vec![vec![
            Value::UInt64(1),
            Value::Int64(49),
            Value::Utf8("49.00".to_owned()),
            // A text column reads the same literal as the characters its
            // bytes spell, which is the other half of MySQL's rule.
            Value::Utf8("1".to_owned()),
        ]]
    );
}

#[test]
fn float_bit_precision_selects_single_or_double_storage() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE readings (narrow FLOAT(24), wide FLOAT(52))",
    )
    .unwrap();
    run(&fixture, "INSERT INTO readings VALUES (1e-150, 1e-150)").unwrap();
    assert_eq!(
        stored_rows(&fixture, "readings"),
        vec![vec![Value::float64(0.0), Value::float64(1e-150)]]
    );
    let catalog = fixture.database.catalog().unwrap();
    assert_eq!(
        catalog[0].columns[1].pintail_type,
        pintail_types::DataType::Float64
    );
    assert_eq!(catalog[0].columns[1].mysql_data_type, "double");
}

#[test]
fn scientific_number_literals_choose_text_that_fits_the_column() {
    let fixture = fixture();
    run(&fixture, "CREATE TABLE readings (label CHAR(6))").unwrap();
    run(
        &fixture,
        "INSERT INTO readings VALUES (2e5),(2e6),(2e-4),(2e-5)",
    )
    .unwrap();
    assert_eq!(
        stored_rows(&fixture, "readings"),
        ["0.0002", "200000", "2e-5", "2e6"]
            .map(|text| vec![Value::Utf8(text.into())])
            .to_vec()
    );
}

#[test]
fn permissive_float_writes_clamp_to_declared_ranges() {
    let fixture = fixture();
    pintail_sql::with_parse_mode(pintail_sql::ParseMode::from_sql_mode(""), || {
        run(
            &fixture,
            "CREATE TABLE readings (narrow FLOAT, fixed DOUBLE(4,3), positive DOUBLE UNSIGNED)",
        )
        .unwrap();
        run(&fixture, "INSERT INTO readings VALUES (1e150, -11, -2)").unwrap();
    });
    assert_eq!(
        stored_rows(&fixture, "readings"),
        vec![vec![
            Value::float64(f64::from(f32::MAX)),
            Value::float64(-9.999),
            Value::float64(0.0)
        ]]
    );
    pintail_sql::with_parse_mode(
        pintail_sql::ParseMode::from_sql_mode("STRICT_ALL_TABLES"),
        || {
            assert!(run(&fixture, "INSERT INTO readings VALUES (1e150, 0, 0)").is_err());
            assert!(run(&fixture, "INSERT INTO readings VALUES (0, 11, 0)").is_err());
            assert!(run(&fixture, "INSERT INTO readings VALUES (0, 0, -1)").is_err());
        },
    );
}

#[test]
fn wide_fixed_float_bounds_use_correctly_rounded_decimal_powers() {
    let fixture = fixture();
    pintail_sql::with_parse_mode(pintail_sql::ParseMode::from_sql_mode(""), || {
        run(&fixture, "CREATE TABLE readings (reading DOUBLE(200,0))").unwrap();
        run(&fixture, "INSERT INTO readings VALUES (2e200),(-2e200)").unwrap();
    });
    let rows = stored_rows(&fixture, "readings");
    assert!(rows.contains(&vec![Value::float64(1e200)]));
    assert!(rows.contains(&vec![Value::float64(-1e200)]));
}

#[test]
fn binary_enum_and_set_members_keep_case_distinct() {
    let fixture = fixture();
    run(&fixture, "CREATE TABLE labels (choice ENUM('a','A') COLLATE utf8mb4_bin, choices SET('a','A') COLLATE utf8mb4_bin)").unwrap();
    run(&fixture, "INSERT INTO labels VALUES ('A','A,a'),('a','A')").unwrap();
    assert_eq!(
        stored_rows(&fixture, "labels"),
        vec![
            vec![Value::Utf8("A".into()), Value::Utf8("a,A".into())],
            vec![Value::Utf8("a".into()), Value::Utf8("A".into())]
        ]
    );
}

/// Exponent form reaches a DECIMAL exactly. Routed through a double it
/// rounded at the seventeenth digit, inside the range a DECIMAL(30,0) holds.
#[test]
fn an_exponent_form_decimal_keeps_every_digit() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE wide (id BIGINT UNSIGNED NOT NULL, big DECIMAL(30,0) NOT NULL, \
         small DECIMAL(10,4) NOT NULL, PRIMARY KEY (id))",
    )
    .expect("create");
    run(
        &fixture,
        "INSERT INTO wide (id, big, small) VALUES (1, 12345678901234567890e3, 15e-2)",
    )
    .expect("insert");
    assert_eq!(
        stored_rows(&fixture, "wide"),
        vec![vec![
            Value::UInt64(1),
            Value::Utf8("12345678901234567890000".to_owned()),
            Value::Utf8("0.1500".to_owned()),
        ]]
    );
}

/// An unquoted number in an ENUM or SET column is a position, never a
/// label. The fixture declares labels that are themselves digits, so a
/// label-first reading answers differently from MySQL's.
#[test]
fn an_unquoted_number_in_an_enum_is_a_position() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE choices (id BIGINT UNSIGNED NOT NULL, pick ENUM('2','1') NOT NULL, \
         flags SET('a','b','c') NOT NULL, PRIMARY KEY (id))",
    )
    .expect("create");
    run(
        &fixture,
        "INSERT INTO choices (id, pick, flags) VALUES (1, 2, 5), (2, '2', 'b')",
    )
    .expect("insert");
    assert_eq!(
        stored_rows(&fixture, "choices"),
        vec![
            // Position 2 is '1'; bitmask 5 is the first and third members.
            vec![
                Value::UInt64(1),
                Value::Utf8("1".to_owned()),
                Value::Utf8("a,c".to_owned())
            ],
            // Quoted, the same digit is the label '2'.
            vec![
                Value::UInt64(2),
                Value::Utf8("2".to_owned()),
                Value::Utf8("b".to_owned())
            ],
        ]
    );
}

#[test]
fn stored_text_obeys_column_repertoires_and_strict_inserts_are_atomic() {
    let fixture = fixture();
    run(&fixture, "CREATE TABLE labels (id INT PRIMARY KEY, western VARCHAR(20) CHARACTER SET latin1, plain TEXT CHARACTER SET ascii, basic CHAR(8) CHARACTER SET utf8mb3, full TEXT CHARACTER SET utf8mb4)").unwrap();
    pintail_sql::with_parse_mode(pintail_sql::ParseMode::from_sql_mode(""), || {
        run(
            &fixture,
            "INSERT INTO labels VALUES (1, 'café €�😀', 'café😀', 'x😀  ', 'x😀')",
        )
        .unwrap();
    });
    let expected = vec![vec![
        Value::Int64(1),
        Value::Utf8("café €??".into()),
        Value::Utf8("caf??".into()),
        Value::Utf8("x?".into()),
        Value::Utf8("x😀".into()),
    ]];
    assert_eq!(stored_rows(&fixture, "labels"), expected);
    pintail_sql::with_parse_mode(
        pintail_sql::ParseMode::from_sql_mode("STRICT_TRANS_TABLES"),
        || {
            for values in [
                "'bad�', 'ok', 'ok'",
                "'ok', 'badé', 'ok'",
                "'ok', 'ok', 'bad😀'",
            ] {
                let error = run(&fixture, &format!("INSERT INTO labels VALUES (2, 'café €', 'ok', 'ok', '😀'), (3, {values}, '😀')")).unwrap_err();
                assert_eq!(error.mysql_code(), 1366);
                assert_eq!(error.sqlstate(), "HY000");
                assert!(error.to_string().ends_with("at row 2"));
                assert_eq!(stored_rows(&fixture, "labels"), expected);
            }
        },
    );
}

#[test]
fn binary_character_set_declarations_store_bytes_and_padding() {
    let fixture = fixture();
    run(&fixture, "CREATE TABLE labels (fixed_payload CHAR(4) CHARACTER SET binary, variable_payload VARCHAR(4) CHARACTER SET binary, large_payload TEXT CHARACTER SET binary)").unwrap();
    run(&fixture, "INSERT INTO labels VALUES ('é ', 'é ', 'é ')").unwrap();
    assert_eq!(
        stored_rows(&fixture, "labels"),
        vec![vec![
            Value::Binary(vec![0xc3, 0xa9, b' ', 0]),
            Value::Binary(vec![0xc3, 0xa9, b' ']),
            Value::Binary(vec![0xc3, 0xa9, b' ']),
        ]]
    );
    let catalog = fixture.database.catalog().unwrap();
    for (column, expected_type) in catalog[0]
        .columns
        .iter()
        .zip(["binary", "varbinary", "blob"])
    {
        assert_eq!(column.mysql_data_type, expected_type);
        assert_eq!(column.pintail_type, pintail_types::DataType::Binary);
        assert_eq!(column.character_set, None);
        assert_eq!(column.collation, None);
    }
}

/// A label holding a backslash survives the declaration round trip. Left
/// unescaped when the type was written down, it came back without the
/// backslash and no insert into the column could match a label.
#[test]
fn an_enum_label_with_a_backslash_round_trips() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE paths (id BIGINT UNSIGNED NOT NULL, \
         root ENUM('C:\\\\dev','D:\\\\data') NOT NULL, PRIMARY KEY (id))",
    )
    .expect("create");
    run(
        &fixture,
        "INSERT INTO paths (id, root) VALUES (1, 'C:\\\\dev')",
    )
    .expect("insert");
    assert_eq!(
        stored_rows(&fixture, "paths"),
        vec![vec![Value::UInt64(1), Value::Utf8(r"C:\dev".to_owned())]]
    );
}

/// A charset is read from the definition, not swept out of its text: a
/// column named `charset` declares nothing, and a comment that happens to
/// say "collate" is a comment.
#[test]
fn an_identifier_is_not_read_as_a_character_set() {
    let fixture = fixture();
    run(
        &fixture,
        "CREATE TABLE encodings (id BIGINT UNSIGNED NOT NULL, charset VARCHAR(16) NOT NULL, \
         PRIMARY KEY (id)) COMMENT 'collate these carefully'",
    )
    .expect("a column may be named charset");
    run(
        &fixture,
        "INSERT INTO encodings (id, charset) VALUES (1, 'utf8mb4')",
    )
    .expect("insert");
    assert_eq!(
        stored_rows(&fixture, "encodings"),
        vec![vec![Value::UInt64(1), Value::Utf8("utf8mb4".to_owned())]]
    );
    // A real declaration is still refused.
    assert!(
        run(
            &fixture,
            "CREATE TABLE cyrillic (id BIGINT UNSIGNED NOT NULL, \
             body VARCHAR(16) CHARACTER SET cp1251 NOT NULL, PRIMARY KEY (id))",
        )
        .is_err()
    );
}
