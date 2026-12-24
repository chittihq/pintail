//! Copy fences: the older release's key beside the transactions, and the
//! fences that go with every copy of a database.
use pintail_meta::{CopyMark, MetaStore, SnapshotCheckpointRecord, SnapshotFence, SourceMark};

const NOW: &str = "2026-12-22T00:00:00Z";

/// The set counts only beside the position it was stored with: a release
/// that does not know it moves the position alone.
#[test]
fn a_fence_rewritten_by_an_older_release_loses_its_transactions() {
    let directory = tempfile::tempdir().unwrap();
    let meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    let mut fence = SnapshotFence {
        file: "binlog.000003".to_owned(),
        position: 1234,
        gtid_set: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-9".to_owned()),
    };
    meta.set_copy_mark(CopyMark::Holds, "db", "orders", &fence)
        .unwrap();
    assert_eq!(
        meta.setting("cdc_snapshot_fence:db:orders").unwrap(),
        Some("binlog.000003:1234".to_owned())
    );
    meta.set_setting("cdc_snapshot_fence:db:orders", "binlog.000004:7")
        .unwrap();
    fence = SnapshotFence {
        file: "binlog.000004".to_owned(),
        position: 7,
        gtid_set: None,
    };
    assert_eq!(
        meta.copy_mark(CopyMark::Holds, "db", "orders").unwrap(),
        Some(fence)
    );
    meta.clear_copy_mark(CopyMark::Holds, "db", "ORDERS")
        .unwrap();
    assert_eq!(
        meta.copy_mark(CopyMark::Holds, "db", "orders").unwrap(),
        None
    );
    assert_eq!(
        meta.setting("cdc_snapshot_fence_gtids:db:orders").unwrap(),
        None
    );
}

/// A full copy, and a reset, start from a new position: a fence of an
/// earlier copy, on logs that may since have been renumbered, goes.
#[test]
fn a_full_copy_and_a_reset_drop_every_fence_of_the_database() {
    let directory = tempfile::tempdir().unwrap();
    let mut meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    let fence = SnapshotFence {
        file: "binlog.000462".to_owned(),
        position: 4,
        gtid_set: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-9".to_owned()),
    };
    for id in ["db", "db_2"] {
        meta.upsert_database(id, id, b"dsn", NOW).unwrap();
    }
    for (reset, mark) in [
        (false, CopyMark::Holds),
        (true, CopyMark::Holds),
        (false, CopyMark::ReadTo),
        (true, CopyMark::ReadTo),
    ] {
        meta.set_copy_mark(mark, "db", "orders", &fence).unwrap();
        meta.set_copy_mark(mark, "db_2", "orders", &fence).unwrap();
        if reset {
            meta.reset_database_replication("db", NOW).unwrap();
        } else {
            meta.begin_resnapshot("db", None, NOW).unwrap();
        }
        assert_eq!(meta.copy_mark(mark, "db", "orders").unwrap(), None);
        assert_eq!(
            meta.copy_mark(mark, "db_2", "orders").unwrap(),
            Some(fence.clone())
        );
    }
}

/// What is kept about the source counts at the position it was written for,
/// and where this release moved that. An earlier release moves the position
/// and knows nothing of it: whatever it did, the marks say nothing after it.
#[test]
fn a_mark_of_the_source_counts_only_where_this_release_followed_it() {
    let directory = tempfile::tempdir().unwrap();
    let mut meta = MetaStore::open(&directory.path().join("meta.db")).unwrap();
    meta.upsert_database("db", "shop", b"unused", NOW).unwrap();
    let at = |last: u32| SnapshotCheckpointRecord {
        kind: "gtid".to_owned(),
        gtid_set: Some(format!("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-{last}")),
        binlog_file: Some("binlog.000003".to_owned()),
        binlog_pos: Some(u64::from(last) * 100),
    };
    let mark = |meta: &MetaStore, mark| meta.source_mark(mark, "db").unwrap();
    // Written before the first position is, and of it.
    meta.set_source_mark(SourceMark::CopiedFrom, "db", Some("server-1"))
        .unwrap();
    let first = at(9);
    meta.insert_snapshot_checkpoint_if_absent(
        "db",
        &first.kind,
        first.gtid_set.as_deref(),
        first.binlog_file.as_deref(),
        first.binlog_pos,
        NOW,
    )
    .unwrap();
    assert!(mark(&meta, SourceMark::CopiedFrom).is_some());
    // Followed by the stream, beside one it writes itself.
    let entry = SourceMark::WithoutEffect.entry("db", "idle".to_owned());
    meta.commit_cdc_checkpoint_recording("db", &at(10), &[], NOW, None, None, &[], &[entry])
        .unwrap();
    meta.commit_cdc_checkpoint("db", &at(11), &[], NOW).unwrap();
    for kept in [SourceMark::CopiedFrom, SourceMark::WithoutEffect] {
        assert!(mark(&meta, kept).is_some(), "{kept:?}");
    }
    // While the database is polled no log is read.
    meta.set_database_mode("db", "polling", NOW).unwrap();
    assert_eq!(mark(&meta, SourceMark::CopiedFrom), None);
    meta.set_database_mode("db", "cdc", NOW).unwrap();
    assert!(mark(&meta, SourceMark::CopiedFrom).is_some());
    // As an earlier release leaves it.
    let moved = at(12);
    meta.upsert_snapshot_checkpoint(
        "db",
        &moved.kind,
        moved.gtid_set.as_deref(),
        moved.binlog_file.as_deref(),
        moved.binlog_pos,
        NOW,
    )
    .unwrap();
    for gone in [SourceMark::CopiedFrom, SourceMark::WithoutEffect] {
        assert_eq!(mark(&meta, gone), None, "{gone:?}");
    }
    // And not brought back by what this release writes next.
    meta.set_source_mark(SourceMark::LogHeads, "db", Some("heads"))
        .unwrap();
    meta.commit_cdc_checkpoint("db", &at(13), &[], NOW).unwrap();
    for gone in [SourceMark::CopiedFrom, SourceMark::WithoutEffect] {
        assert_eq!(mark(&meta, gone), None, "{gone:?}");
    }
    assert!(mark(&meta, SourceMark::LogHeads).is_some());
}
