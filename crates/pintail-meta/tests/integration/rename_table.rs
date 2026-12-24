//! Renaming a tracked table moves every row the metadata store keys by its
//! name, in one transaction, and refuses a name already tracked.
use pintail_meta::{
    CopyMark, MetaStore, PollChunkStateUpdate, PollStateUpdate, SnapshotFence, TableRename,
};

const NOW: &str = "2026-09-07T00:00:00Z";
const RENAME: TableRename<'static> = TableRename {
    step: "server:7#1",
    probe_json: &|| Ok(String::new() + "{}"),
    old_name_followed: false,
    tells_case_apart: false,
    now: NOW,
};

/// Earlier releases could leave a fence under the name as it was typed, and
/// write the next one in lower case beside it. The later one counts.
/// A table whose fence an older release left under two spellings of its
/// name: which is right cannot be told, so none counts and the table is
/// copied - at a rename, and when the fences are loaded.
#[test]
fn two_spellings_of_a_fence_mean_a_copy() {
    for (case, spellings) in [
        ("one mixed, one lower", ["Events", "events"]),
        ("two mixed", ["Events", "EVENTS"]),
    ] {
        for at_rename in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
            meta.create_local_database("db", "scratch", NOW).unwrap();
            meta.upsert_snapshot_table("db", "Events", Some(r#"["id"]"#), Some(r#"["id"]"#))
                .unwrap();
            for (spelling, position) in spellings.iter().zip(["4", "1234"]) {
                meta.set_setting(
                    &format!("cdc_snapshot_fence:db:{spelling}"),
                    &format!("binlog.000001:{position}"),
                )
                .unwrap();
            }
            let name = if at_rename {
                // Set aside until its files move, then given the standing
                // it had once its settings moved: the spellings' copy.
                let standing = meta
                    .rename_table("db", "Events", "archive", &RENAME)
                    .unwrap_or_else(|error| panic!("{case}: {error}"));
                meta.finish_table_rename("db", "archive", &standing)
                    .unwrap();
                "archive"
            } else {
                "Events"
            };
            assert_eq!(
                meta.copy_mark(CopyMark::Holds, "db", name).unwrap(),
                None,
                "{case}"
            );
            let table = meta
                .tables("db")
                .unwrap()
                .into_iter()
                .find(|table| table.name == name)
                .unwrap();
            assert_eq!(table.state, "needs_resync", "{case}");
            assert!(table.copy_pending, "{case}: a keyless table would wait");
            assert_eq!(
                table.last_error.as_deref(),
                Some(pintail_meta::SPELLINGS_REASON),
                "{case}"
            );
        }
    }
    // One spelling is followed as it is.
    let directory = tempfile::tempdir().unwrap();
    let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.create_local_database("db", "scratch", NOW).unwrap();
    meta.upsert_snapshot_table("db", "Events", Some(r#"["id"]"#), Some(r#"["id"]"#))
        .unwrap();
    meta.set_setting("cdc_snapshot_fence:db:Events", "binlog.000001:1234")
        .unwrap();
    meta.rename_table("db", "Events", "archive", &RENAME)
        .unwrap();
    let fence = meta.copy_mark(CopyMark::Holds, "db", "archive").unwrap();
    assert_eq!(fence.map(|fence| fence.position), Some(1234));
    let table = meta
        .tables("db")
        .unwrap()
        .into_iter()
        .find(|table| table.name == "archive")
        .unwrap();
    assert_ne!(
        table.last_error.as_deref(),
        Some(pintail_meta::SPELLINGS_REASON)
    );
}

#[test]
fn a_rename_moves_the_table_its_history_and_its_fence() {
    let directory = tempfile::tempdir().unwrap();
    let mut meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.create_local_database("db", "scratch", NOW).unwrap();
    meta.upsert_snapshot_table("db", "events", Some(r#"["id"]"#), Some(r#"["id"]"#))
        .unwrap();
    meta.upsert_snapshot_table("db", "other", Some(r#"["id"]"#), Some(r#"["id"]"#))
        .unwrap();
    meta.record_schema_history(
        "db",
        "events",
        2,
        Some("ALTER TABLE events ADD COLUMN note TEXT"),
        r#"[{"id":1,"name":"id"},{"id":2,"name":"note"}]"#,
        NOW,
    )
    .unwrap();
    meta.start_snapshot_chunk("db", "events", "all", None, None)
        .unwrap();
    meta.complete_snapshot_chunk("db", "events", "all", 7)
        .unwrap();
    meta.set_setting("cdc_snapshot_fence:db:events", "binlog.000003:1234")
        .unwrap();

    meta.rename_table("db", "events", "archived_events", &RENAME)
        .unwrap();

    let names = meta
        .tables("db")
        .unwrap()
        .into_iter()
        .map(|table| table.name)
        .collect::<Vec<_>>();
    assert_eq!(names, ["archived_events", "other"]);
    assert_eq!(
        meta.schema_history("db", "events").unwrap(),
        [] as [pintail_meta::SchemaHistoryRecord; 0]
    );
    let history = meta.schema_history("db", "archived_events").unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].version, 2);
    assert_eq!(meta.setting("cdc_snapshot_fence:db:events").unwrap(), None);
    assert_eq!(
        meta.setting("cdc_snapshot_fence:db:archived_events")
            .unwrap(),
        Some("binlog.000003:1234".to_owned())
    );

    // The old name is gone, the new one is taken.
    assert!(
        meta.rename_table("db", "events", "elsewhere", &RENAME)
            .is_err()
    );
    assert!(
        meta.rename_table("db", "other", "archived_events", &RENAME)
            .is_err()
    );
    // Case-insensitive like the source: a spelling variant is the same name.
    assert!(
        meta.rename_table("db", "other", "Archived_Events", &RENAME)
            .is_err()
    );
}

/// A fence follows its table however either name is spelled, and takes
/// nothing of the table that had the new name before.
#[test]
fn a_fence_follows_a_rename_in_any_spelling() {
    let directory = tempfile::tempdir().unwrap();
    let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.create_local_database("db", "scratch", NOW).unwrap();
    let fence = SnapshotFence {
        file: "binlog.000003".to_owned(),
        position: 1234,
        gtid_set: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-9".to_owned()),
    };
    for (old, new) in [("Orders", "ArchivedOrders"), ("events", "Old_Events")] {
        meta.upsert_snapshot_table("db", old, None, None).unwrap();
        meta.set_copy_mark(CopyMark::Holds, "db", old, &fence)
            .unwrap();
        meta.set_setting(
            &format!("cdc_snapshot_fence:db:{}", new.to_ascii_lowercase()),
            "binlog.000009:9",
        )
        .unwrap();
        meta.rename_table("db", old, new, &RENAME).unwrap();
        assert_eq!(meta.copy_mark(CopyMark::Holds, "db", old).unwrap(), None);
        assert_eq!(
            meta.copy_mark(CopyMark::Holds, "db", &new.to_ascii_lowercase())
                .unwrap(),
            Some(fence.clone())
        );
        // As every release looks it up.
        let key = format!("cdc_snapshot_fence:db:{}", new.to_ascii_lowercase());
        assert_eq!(
            meta.setting(&key).unwrap().as_deref(),
            Some("binlog.000003:1234")
        );
    }
}

/// Between the rows' move and the files' the table is set aside, and it
/// gets back exactly the standing it had.
#[test]
fn a_renamed_table_is_not_whole_until_its_files_have_moved() {
    let directory = tempfile::tempdir().unwrap();
    let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.create_local_database("db", "scratch", NOW).unwrap();
    for (table, whole) in [("orders", true), ("broken", false)] {
        meta.upsert_snapshot_table("db", table, None, None).unwrap();
        meta.finish_table_resnapshot("db", table, "streaming")
            .unwrap();
        if !whole {
            meta.mark_table_needs_resync("db", table, "a change it could not take")
                .unwrap();
        }
        let named = |name: &str| {
            meta.tables("db")
                .unwrap()
                .into_iter()
                .find(|row| row.name == name)
                .map(|row| {
                    (
                        row.state,
                        row.last_error,
                        row.copy_complete,
                        row.copy_pending,
                    )
                })
                .unwrap()
        };
        let before = named(table);
        let renamed = format!("{table}_2");
        let standing = meta.rename_table("db", table, &renamed, &RENAME).unwrap();
        // Owed a copy, so that no query is answered from it, and any table
        // is repaired, a keyless one under the strictest policy too.
        let (state, _, whole, pending) = named(&renamed);
        assert_eq!(
            (state.as_str(), whole, pending),
            ("needs_resync", false, true)
        );
        assert!(
            meta.tables_needing_auto_resync_under("db", false)
                .unwrap()
                .contains(&renamed)
        );
        assert_eq!(
            meta.last_table_rename("db").unwrap().as_deref(),
            Some(RENAME.step)
        );
        meta.finish_table_rename("db", &renamed, &standing).unwrap();
        assert_eq!(named(&renamed), before);
    }
    meta.forget_table_renames("db").unwrap();
    assert_eq!(meta.last_table_rename("db").unwrap(), None);
}

/// Every setting kept about a table goes with it through a swap, of whatever
/// kind, and none of another table's, or of another database's.
#[test]
fn a_swap_moves_every_setting_kept_about_the_tables() {
    let directory = tempfile::tempdir().unwrap();
    let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.create_local_database("db", "scratch", NOW).unwrap();
    let kinds = [
        "cdc_snapshot_fence",
        "schema_statement_position",
        "schema_table_charset",
        "a_kind_of_tomorrow",
    ];
    for table in ["Live", "spare"] {
        meta.upsert_snapshot_table("db", table, None, None).unwrap();
        for kind in kinds {
            let name = table.to_ascii_lowercase();
            meta.set_setting(&format!("{kind}:db:{name}"), &format!("{kind} of {name}"))
                .unwrap();
        }
    }
    // Left by a dropped table that had the name in between.
    meta.set_setting("schema_table_charset:db:between", "stale")
        .unwrap();
    let others = [
        "cdc_version_carry:db",
        "schema_table_charset:db2:live",
        "schema_table_charset:db:alive",
        "schema_table_charset:db:x:db:live",
    ];
    for key in others {
        meta.set_setting(key, "another's").unwrap();
    }
    for (old, new) in [("Live", "Between"), ("spare", "Live"), ("Between", "spare")] {
        meta.rename_table("db", old, new, &RENAME).unwrap();
    }
    for kind in kinds {
        let of = |name: &str| meta.setting(&format!("{kind}:db:{name}")).unwrap();
        assert_eq!(of("live"), Some(format!("{kind} of spare")));
        assert_eq!(of("spare"), Some(format!("{kind} of live")));
        assert_eq!(of("between"), None);
    }
    for key in others {
        assert_eq!(
            meta.setting(key).unwrap().as_deref(),
            Some("another's"),
            "{key}"
        );
    }
}

/// A name given again in other letters keeps one row, spelled as the new table
/// is. Where an earlier release registered a second one, the rename that it
/// failed at, cycle after cycle, removes that.
#[test]
fn a_name_in_other_letters_has_one_row() {
    let directory = tempfile::tempdir().unwrap();
    let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.create_local_database("db", "scratch", NOW).unwrap();
    let names = || {
        let tables = meta.tables("db").unwrap().into_iter();
        tables.map(|table| table.name).collect::<Vec<_>>()
    };
    meta.upsert_snapshot_table("db", "Report", None, None)
        .unwrap();
    meta.finish_table_resnapshot("db", "Report", "streaming")
        .unwrap();
    meta.mark_table_orphaned("db", "Report", "DROP TABLE Report", NOW)
        .unwrap();
    let before = meta.supersede_table_generation("db", "report", true);
    assert_eq!(before.unwrap().as_deref(), Some("Report"));
    meta.upsert_snapshot_table("db", "report", None, None)
        .unwrap();
    assert_eq!(names(), ["report"]);

    // Beside it, as an earlier release left them.
    meta.upsert_snapshot_table("db", "REPORT", None, None)
        .unwrap();
    meta.finish_table_resnapshot("db", "report", "streaming")
        .unwrap();
    let whole = meta.tables("db").unwrap();
    let whole = whole.iter().filter(|table| table.copy_complete);
    assert_eq!(whole.count(), 1, "one copy is one table's");
    meta.rename_table("db", "report", "renamed", &RENAME)
        .unwrap();
    assert_eq!(names(), ["renamed"]);
}

/// On a source that tells case apart the row in other letters is another
/// table's: a rename, or a `DROP`, of the one leaves it and all it has.
#[test]
fn a_row_in_other_letters_stays_where_the_source_tells_case_apart() {
    let directory = tempfile::tempdir().unwrap();
    let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.create_local_database("db", "scratch", NOW).unwrap();
    let retired = || {
        let tables = meta.tables("db").unwrap().into_iter();
        tables
            .map(|table| (table.name, table.orphaned_at.is_some()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    for name in ["Report", "report"] {
        meta.upsert_snapshot_table("db", name, None, None).unwrap();
    }
    meta.mark_table_orphaned_as_spelled("db", "Report", "DROP TABLE Report", NOW)
        .unwrap();
    assert_eq!(
        retired(),
        [("Report".to_owned(), true), ("report".to_owned(), false)].into()
    );
    let apart = TableRename {
        tells_case_apart: true,
        ..RENAME
    };
    meta.rename_table("db", "report", "renamed", &apart)
        .unwrap();
    assert_eq!(
        retired(),
        [("Report".to_owned(), true), ("renamed".to_owned(), false)].into()
    );
}

/// Which row a name means follows from what a probe of the source said. Only
/// a source that tells case apart has another table under the other letters.
#[test]
fn a_name_finds_a_row_in_other_letters_unless_the_source_tells_case_apart() {
    for (variables, one_table) in [
        ("{}", true),
        (r#"{"lower_case_table_names":"0"}"#, false),
        (r#"{"lower_case_table_names":"1"}"#, true),
        (r#"{"lower_case_table_names":"2"}"#, true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
        meta.upsert_database("db", "shop", b"unused", NOW).unwrap();
        let probe = format!(r#"{{"variables":{variables}}}"#);
        meta.update_database_probe("db", &probe, "cdc", NOW)
            .unwrap();
        meta.upsert_snapshot_table("db", "Report", None, None)
            .unwrap();
        let row = |name| meta.table("db", name).unwrap().map(|row| row.name);
        assert_eq!(row("Report").as_deref(), Some("Report"));
        assert_eq!(row("report").is_some(), one_table, "{variables}");
        assert_eq!(meta.pause_table("db", "report").is_ok(), one_table);
        meta.mark_table_orphaned("db", "Report", "DROP TABLE Report", NOW)
            .unwrap();
        meta.resume_table("db", "Report").unwrap();
        assert_eq!(meta.take_table_back("db", "report").unwrap(), one_table);
        // With a row of its own a name means that one, whatever the source.
        meta.upsert_snapshot_table("db", "report", None, None)
            .unwrap();
        assert_eq!(row("report").as_deref(), Some("report"));
        assert_eq!(row("Report").as_deref(), Some("Report"));
    }
}

/// What polling keeps of a table is kept beside the row its name means. The
/// probe may spell it in other letters than the row; where the source tells
/// `Report` and `report` apart, a new copy of the one leaves the other alone.
#[test]
fn what_polling_keeps_of_a_table_follows_the_one_name_rule() {
    let update = |version| PollStateUpdate {
        cursor_column: Some("at"),
        cursor_json: Some("1"),
        source_token_json: Some("{}"),
        source_count: 1,
        version,
        reconciled: true,
    };
    let chunk = [PollChunkStateUpdate {
        chunk_id: "0",
        source_count: 1,
        source_checksum: "a",
        replica_checksum: "b",
    }];
    for (setting, apart) in [("0", true), ("1", false)] {
        let directory = tempfile::tempdir().unwrap();
        let mut meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
        meta.upsert_database("db", "shop", b"unused", NOW).unwrap();
        let probe = format!(r#"{{"variables":{{"lower_case_table_names":"{setting}"}}}}"#);
        meta.update_database_probe("db", &probe, "polling", NOW)
            .unwrap();
        meta.upsert_snapshot_table("db", "Report", None, None)
            .unwrap();
        if apart {
            meta.upsert_snapshot_table("db", "report", None, None)
                .unwrap();
        }
        meta.commit_poll_state_with_chunks("db", "Report", &update(1), &chunk, NOW)
            .unwrap();
        meta.commit_poll_state_with_chunks("db", "report", &update(2), &chunk, NOW)
            .unwrap();
        let state = |meta: &MetaStore, name| meta.poll_state("db", name).unwrap().unwrap();
        assert_eq!(state(&meta, "report").version, 2);
        assert_eq!(state(&meta, "Report").version, if apart { 1 } else { 2 });
        let compared = meta.table("db", "Report").unwrap().unwrap();
        assert!(compared.last_reconcile_at.is_some());
        meta.commit_cdc_reconciliation("db", "report", 1, 3, NOW)
            .unwrap();
        assert_eq!(state(&meta, "Report").version, if apart { 1 } else { 3 });

        // One is copied anew, and then replaced by another table of its name.
        meta.begin_table_resnapshot("db", "report").unwrap();
        let kept = state(&meta, "Report").cursor_json.is_some();
        assert_eq!(kept, apart, "{setting}");
        meta.supersede_table_generation("db", "report", false)
            .unwrap();
        assert_eq!(meta.poll_state("db", "Report").unwrap().is_some(), apart);
        let chunks = meta.poll_chunk_states("db", "Report").unwrap();
        assert_eq!(chunks.len(), usize::from(apart));
        assert!(meta.poll_state("db", "report").unwrap().is_none());
    }
}

/// How far a copy came is forgotten when the table is copied anew, whatever
/// letters it is asked for in, and not that of another table.
#[test]
fn a_new_copy_forgets_the_pages_of_the_row_its_name_means() {
    for (setting, apart) in [("0", true), ("1", false)] {
        let directory = tempfile::tempdir().unwrap();
        let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
        meta.upsert_database("db", "shop", b"unused", NOW).unwrap();
        let probe = format!(r#"{{"variables":{{"lower_case_table_names":"{setting}"}}}}"#);
        meta.update_database_probe("db", &probe, "cdc", NOW)
            .unwrap();
        for name in ["Report", "report"]
            .into_iter()
            .take(1 + usize::from(apart))
        {
            meta.upsert_snapshot_table("db", name, None, None).unwrap();
            meta.start_snapshot_chunk("db", name, "0", None, None)
                .unwrap();
        }
        meta.begin_table_resnapshot("db", "report").unwrap();
        let pages = |name| meta.snapshot_chunks("db", name).unwrap().len();
        assert_eq!(pages("Report"), usize::from(apart), "{setting}");
        assert_eq!(pages("report"), 0, "{setting}");
    }
}
