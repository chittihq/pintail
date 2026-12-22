//! Copy fences: the older release's key beside the transactions, and the
//! fences that go with every copy of a database.
use pintail_meta::{CopyMark, MetaStore, SnapshotFence};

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
            meta.begin_resnapshot("db", NOW).unwrap();
        }
        assert_eq!(meta.copy_mark(mark, "db", "orders").unwrap(), None);
        assert_eq!(
            meta.copy_mark(mark, "db_2", "orders").unwrap(),
            Some(fence.clone())
        );
    }
}
