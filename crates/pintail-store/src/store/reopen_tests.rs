//! What an open of a table shares with the opens before it, and what it
//! must notice all the same: a manifest another table's files brought, one
//! damaged on disk, a commit made a moment ago.

use super::*;
use pintail_types::{Column, DataType, Value};

fn schema(version: u32) -> TableSchema {
    TableSchema::new(
        version,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "label", DataType::Utf8, false),
        ],
    )
    .unwrap()
}

/// Every flush leaves a segment of its own: nothing merges unasked.
fn options() -> StoreOptions {
    StoreOptions {
        compaction_fan_in: 10_000,
        compaction_file_pressure: 10_000,
        ..StoreOptions::default()
    }
}

fn rows(ids: std::ops::Range<u64>, label: &str) -> Vec<StoredRow> {
    ids.map(|id| {
        StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
            vec![Value::UInt64(id), Value::Utf8(label.to_owned())],
            1,
            false,
        )
    })
    .collect()
}

fn open(directory: &Path) -> TableStore {
    TableStore::open(directory, schema(1), options()).unwrap()
}

/// Flushes `segments` segments of two rows each, starting after `from`.
fn flush_segments(table: &mut TableStore, from: u64, segments: u64, label: &str) {
    for segment in from..from + segments {
        table
            .ingest(rows(segment * 2..segment * 2 + 2, label))
            .unwrap();
        table.flush().unwrap();
    }
}

fn read(directory: &Path) -> Result<Vec<StoredRow>, StoreError> {
    TableSnapshot::open(directory, schema(1))?.scan()
}

fn manifests_decoded(work: impl FnOnce()) -> usize {
    let before = manifest::DECODED.get();
    work();
    manifest::DECODED.get() - before
}

/// Rewrites the file at `path` in place with one byte in its middle
/// changed; its length and its file number stay.
fn damage(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x20;
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn opens_share_the_manifest_the_last_publication_left() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    let decoded = manifests_decoded(|| {
        flush_segments(&mut table, 0, 5, "a");
        let reader = TableSnapshot::open(scratch.path(), schema(1)).unwrap();
        assert!(Arc::ptr_eq(&reader.manifest, &table.manifest));
        flush_segments(&mut table, 5, 1, "a");
        let later = TableSnapshot::open(scratch.path(), schema(1)).unwrap();
        assert!(Arc::ptr_eq(&later.manifest, &table.manifest));
        assert_eq!((reader.segment_count(), later.segment_count()), (5, 6));
        assert_eq!(later.scan().unwrap().len(), 12);
        drop(table);
        // Nothing vouches for the files once the lock is let go: the open
        // reads the file, finds the bytes it knows, and decodes nothing.
        assert_eq!(read(scratch.path()).unwrap().len(), 12);
        assert_eq!(open(scratch.path()).manifest.segments.len(), 6);
    });
    assert_eq!(decoded, 0);

    // One this process did not write is decoded, once.
    crate::publish_changes_under(scratch.path());
    let decoded = manifests_decoded(|| {
        assert_eq!(read(scratch.path()).unwrap().len(), 12);
        assert_eq!(read(scratch.path()).unwrap().len(), 12);
    });
    assert_eq!(decoded, 1);
}

#[test]
fn a_manifest_restored_from_a_copy_is_read_afresh() {
    let scratch = tempfile::tempdir().unwrap();
    let manifest = scratch.path().join(manifest::FILE_NAME);
    let copy = scratch.path().join("copy");
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 2, "a");
    std::fs::copy(&manifest, &copy).unwrap();
    flush_segments(&mut table, 2, 1, "a");
    drop(table);
    assert_eq!(read(scratch.path()).unwrap().len(), 6);

    // Written over the file in place, and renamed over it.
    std::fs::copy(&copy, &manifest).unwrap();
    assert_eq!(read(scratch.path()).unwrap().len(), 4);
    let mut table = open(scratch.path());
    flush_segments(&mut table, 2, 1, "b");
    drop(table);
    assert_eq!(read(scratch.path()).unwrap().len(), 6);
    std::fs::rename(&copy, &manifest).unwrap();
    assert_eq!(read(scratch.path()).unwrap().len(), 4);
}

#[test]
fn a_manifest_damaged_in_place_is_refused() {
    for settle in [false, true] {
        let scratch = tempfile::tempdir().unwrap();
        let mut table = open(scratch.path());
        flush_segments(&mut table, 0, 3, "a");
        drop(table);
        if settle {
            // Past the file system's clock tick the times alone tell.
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert_eq!(read(scratch.path()).unwrap().len(), 6);
        }
        damage(&scratch.path().join(manifest::FILE_NAME));
        for _ in 0..2 {
            let refused = read(scratch.path()).unwrap_err();
            assert!(refused.to_string().contains("checksum mismatch"));
            assert!(TableStore::open(scratch.path(), schema(1), options()).is_err());
        }
    }
}

#[test]
fn a_table_whose_manifest_is_gone_is_not_the_one_held() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 2, "a");
    drop(table);
    std::fs::remove_file(scratch.path().join(manifest::FILE_NAME)).unwrap();
    assert!(read(scratch.path()).unwrap().is_empty());
}

/// A recopy builds the table beside the live one and swaps the directories,
/// both under names this process holds a manifest for.
#[test]
fn a_directory_swapped_for_another_is_read_from_its_own_files() {
    let scratch = tempfile::tempdir().unwrap();
    let (live, copy) = (scratch.path().join("live"), scratch.path().join("copy"));
    for (directory, label) in [(&live, "old"), (&copy, "new")] {
        let mut table = open(directory);
        flush_segments(&mut table, 0, 3, label);
    }
    let before = TableSnapshot::open(&live, schema(1)).unwrap();
    std::fs::rename(&live, scratch.path().join("retired")).unwrap();
    std::fs::rename(&copy, &live).unwrap();
    for announced in [false, true] {
        if announced {
            crate::publish_changes_under(&live);
        }
        let after = TableSnapshot::open(&live, schema(1)).unwrap();
        assert!(!Arc::ptr_eq(&before.manifest, &after.manifest));
        let rows = after.scan().unwrap();
        assert_eq!(rows.len(), 6);
        assert!(
            rows.iter()
                .all(|row| row.values()[1] == Value::Utf8("new".into()))
        );
    }
}

/// An open under a newer schema than the manifest names gets a manifest of
/// its own: what scans resolve is kept with the manifest.
#[test]
fn an_open_under_a_newer_schema_shares_no_manifest() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 2, "a");
    let newer = TableSnapshot::open(scratch.path(), schema(2)).unwrap();
    assert!(!Arc::ptr_eq(&newer.manifest, &table.manifest));
    assert_eq!(newer.scan().unwrap().len(), 4);
}

/// A flush between a reader's look at the manifest and its look at the log
/// moves rows from the second to the first: the reader starts over.
#[test]
fn a_flush_between_the_manifest_and_the_log_is_not_missed() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 2, "a");
    table.ingest(rows(4..9, "a")).unwrap();
    snapshot::BEFORE_THE_LOG.set(Some(Box::new(move || {
        table.flush().unwrap();
    })));
    assert_eq!(read(scratch.path()).unwrap().len(), 9);
}

/// Readers opening while a writer commits and flushes: each sees every row
/// acknowledged before it began and no gap. One that paired the segments of
/// one manifest with the log cut back for the next would miss the rows the
/// flush moved.
#[test]
fn a_reader_opening_during_flushes_sees_every_acknowledged_row() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    let acknowledged = AtomicU64::new(0);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let readers = (0..3)
            .map(|_| {
                scope.spawn(|| {
                    let mut opens = 0;
                    while !done.load(Ordering::Acquire) {
                        let expected = acknowledged.load(Ordering::Acquire);
                        let rows = match read(scratch.path()) {
                            Ok(rows) => rows,
                            // Eight publications during one open.
                            Err(StoreError::FormatLimit(_)) => continue,
                            Err(error) => panic!("{error}"),
                        };
                        let seen = u64::try_from(rows.len()).unwrap();
                        assert!(seen >= expected, "{seen} of {expected}");
                        for (id, row) in (0..).zip(&rows) {
                            assert_eq!(row.values()[0], Value::UInt64(id));
                        }
                        opens += 1;
                    }
                    opens
                })
            })
            .collect::<Vec<_>>();
        for id in 0..600 {
            table.ingest(rows(id..id + 1, "a")).unwrap();
            acknowledged.store(id + 1, Ordering::Release);
            if id % 3 == 2 {
                table.flush().unwrap();
            }
        }
        done.store(true, Ordering::Release);
        for reader in readers {
            assert!(reader.join().unwrap() > 0);
        }
    });
}
