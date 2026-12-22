//! What an open of a table shares with the opens before it, and what it
//! must notice all the same: a manifest another table's files brought, one
//! damaged on disk, a commit made a moment ago.

use super::snapshot::OpenStep;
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

/// Rewrites the file at `path` in place with one byte changed, `from_end`
/// bytes before its end; its length and its file number stay.
fn damage(path: &Path, from_end: usize) {
    let mut bytes = std::fs::read(path).unwrap();
    let place = bytes.len() - from_end;
    bytes[place] ^= 0x20;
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
        damage(&scratch.path().join(manifest::FILE_NAME), 100);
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
    // The writer stays open: the lineage says nothing of a flush.
    let table = std::rc::Rc::new(std::cell::RefCell::new(table));
    let writer = std::rc::Rc::clone(&table);
    once_at(OpenStep::ManifestRead, move || {
        writer.borrow_mut().flush().unwrap();
    });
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

/// How many segment files `work` had looked at in `directory`.
fn files_looked_at(directory: &Path, work: impl FnOnce()) -> usize {
    let directory = std::fs::canonicalize(directory).unwrap();
    let count = || {
        let looked = segment::LOOKED_AT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        looked.get(&directory).copied().unwrap_or(0)
    };
    let before = count();
    work();
    count() - before
}

/// A place in a segment's footer, before its 16-byte trailer.
const FOOTER: usize = 20;

fn segment_path(directory: &Path, table: &TableStore, index: usize) -> PathBuf {
    directory.join(&table.manifest.segments[index].file_name)
}

/// More segments than one thread looks at, so the threads are taken too.
#[test]
fn an_open_looks_only_at_the_segments_new_since_the_last() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 600, "a");
    let open_reader = || {
        TableSnapshot::open(scratch.path(), schema(1)).unwrap();
    };
    assert_eq!(files_looked_at(scratch.path(), open_reader), 600);
    assert_eq!(files_looked_at(scratch.path(), open_reader), 0);
    flush_segments(&mut table, 600, 2, "a");
    assert_eq!(files_looked_at(scratch.path(), open_reader), 2);
    // The lock is let go and taken again: anything may have happened.
    drop(table);
    let table = &mut None;
    let open_writer = || *table = Some(open(scratch.path()));
    assert_eq!(files_looked_at(scratch.path(), open_writer), 602);
    assert_eq!(files_looked_at(scratch.path(), open_reader), 0);
}

#[test]
fn a_segment_damaged_or_removed_under_the_lock_is_found_by_the_read() {
    for remove in [false, true] {
        let scratch = tempfile::tempdir().unwrap();
        let mut table = open(scratch.path());
        flush_segments(&mut table, 0, 3, "a");
        assert_eq!(read(scratch.path()).unwrap().len(), 6);
        let path = segment_path(scratch.path(), &table, 1);
        std::thread::sleep(std::time::Duration::from_millis(30));
        if remove {
            std::fs::remove_file(&path).unwrap();
        } else {
            damage(&path, FOOTER);
        }
        assert!(read(scratch.path()).is_err());
        assert!(table.snapshot().scan().is_err());
    }
}

/// Another table's segment of the same shape, whole and valid, under the
/// name of one of this table's.
#[test]
fn a_segment_replaced_under_the_lock_is_found_by_the_read() {
    let other = tempfile::tempdir().unwrap();
    let mut table = open(other.path());
    flush_segments(&mut table, 40, 1, "other");
    let foreign = segment_path(other.path(), &table, 0);
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    table.ingest(rows(0..5, "a")).unwrap();
    table.flush().unwrap();
    assert_eq!(read(scratch.path()).unwrap().len(), 5);
    std::fs::rename(&foreign, segment_path(scratch.path(), &table, 0)).unwrap();
    assert!(read(scratch.path()).is_err());
}

/// Files none has looked at for a while are looked at again, some at each
/// open, so one lost while nothing reads it is still reported.
#[test]
fn opens_look_again_at_files_left_alone_for_a_while() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 700, "a");
    let open_reader = || TableSnapshot::open(scratch.path(), schema(1)).map(|_| ());
    open_reader().unwrap();
    segment::age_verifications(&table.manifest.segments);
    let looked = |opens| {
        files_looked_at(scratch.path(), || {
            (0..opens).for_each(|_| open_reader().unwrap());
        })
    };
    assert_eq!(looked(1), 512);
    assert_eq!(looked(1), 188);
    assert_eq!(looked(1), 0);
    std::fs::remove_file(segment_path(scratch.path(), &table, 650)).unwrap();
    open_reader().unwrap();
    segment::age_verifications(&table.manifest.segments);
    assert!((0..2).any(|_| open_reader().is_err()));
}

/// The directory is replaced by a copy whose segments carry the names, and
/// one of them the damage, the lock never let go of by this process.
#[test]
fn a_replaced_directory_has_every_segment_looked_at_again() {
    let scratch = tempfile::tempdir().unwrap();
    let live = scratch.path().join("live");
    let mut table = open(&live);
    flush_segments(&mut table, 0, 4, "a");
    let reader = || {
        TableSnapshot::open(&live, schema(1)).unwrap();
    };
    reader();
    assert_eq!(files_looked_at(&live, reader), 0);
    crate::publish_changes_under(&live);
    assert_eq!(files_looked_at(&live, reader), 4);
    damage(&segment_path(&live, &table, 2), FOOTER);
    crate::publish_changes_under(&live);
    assert!(TableSnapshot::open(&live, schema(1)).is_err());
}

/// A file verified under a newer schema is not thereby good under an older
/// one that cannot read it.
#[test]
fn a_verification_does_not_stand_for_an_older_schema() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = TableStore::open(scratch.path(), schema(2), options()).unwrap();
    flush_segments(&mut table, 0, 1, "a");
    let lineage = crate::publication::lineage(&table.directory);
    let verify = |version| {
        segment::verify_all(
            &table.directory,
            &table.manifest.segments,
            &schema(version),
            lineage,
        )
    };
    verify(2).unwrap();
    verify(3).unwrap();
    assert!(matches!(verify(1), Err(StoreError::SchemaMismatch { .. })));
    assert!(segment::verify(&table.directory, &table.manifest.segments[0], &schema(1)).is_err());
}

/// A segment's length is known from its writer and from its verification,
/// and is the file's either way; having written it verifies nothing.
#[test]
fn a_segments_length_is_known_without_a_look_at_the_file() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 3, "a");
    let on_disk = |table: &TableStore| {
        (0..3)
            .map(|index| {
                let path = segment_path(scratch.path(), table, index);
                Some(std::fs::metadata(path).unwrap().len())
            })
            .collect::<Vec<_>>()
    };
    let known = |table: &TableStore| {
        let segments = &table.manifest.segments;
        segments
            .iter()
            .map(segment::SegmentMeta::known_length)
            .collect::<Vec<_>>()
    };
    let looked = files_looked_at(scratch.path(), || {
        assert_eq!(known(&table), on_disk(&table));
    });
    assert_eq!(looked, 0);
    let looked = files_looked_at(scratch.path(), || {
        TableSnapshot::open(scratch.path(), schema(1)).unwrap();
    });
    assert_eq!(looked, 3, "a segment only written is still verified");

    // Decoded from the file, nothing is known until the open looks.
    drop(table);
    crate::publish_changes_under(scratch.path());
    let manifest = manifest::load(scratch.path(), &schema(1)).unwrap();
    assert!(
        manifest
            .segments
            .iter()
            .all(|meta| meta.known_length().is_none())
    );
    let table = open(scratch.path());
    assert_eq!(known(&table), on_disk(&table));
}

/// A table opened less often than its files come due: the ones left alone
/// longest go first, so the last ones get their turn as the first do.
#[test]
fn every_file_of_a_large_table_is_looked_at_in_turn() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 700, "a");
    let segments = &table.manifest.segments;
    let minute = std::time::Duration::from_secs(60);
    TableSnapshot::open(scratch.path(), schema(1)).unwrap();
    for _ in 0..4 {
        segment::age_verifications(segments);
        TableSnapshot::open(scratch.path(), schema(1)).unwrap();
        assert!(segment::longest_left_alone(segments).unwrap() < 2 * minute);
    }
}

/// Once a read or an open has found a file bad, every open refuses the
/// table until the file is good again.
#[test]
fn a_file_found_bad_is_refused_by_every_open_after() {
    let scratch = tempfile::tempdir().unwrap();
    let mut table = open(scratch.path());
    flush_segments(&mut table, 0, 3, "a");
    let open_reader = || TableSnapshot::open(scratch.path(), schema(1));
    open_reader().unwrap();
    let path = segment_path(scratch.path(), &table, 1);
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
    // Nothing has looked: an open passes over it and the scan refuses.
    assert!(open_reader().unwrap().scan().is_err());
    for _ in 0..3 {
        assert!(open_reader().is_err());
    }
    std::fs::write(&path, &whole).unwrap();
    assert_eq!(open_reader().unwrap().scan().unwrap().len(), 6);
}

/// The check a backup makes: every part of the file, in every format the
/// store reads, one damaged byte anywhere in it, and nothing trusted from
/// an earlier look.
#[test]
fn a_whole_file_check_finds_a_byte_changed_anywhere() {
    for version in 1..=segment::CURRENT_FORMAT_VERSION {
        let scratch = tempfile::tempdir().unwrap();
        segment::write_format_version_for_test(version);
        let mut table = open(scratch.path());
        table.ingest(rows(0..40, &"text ".repeat(9))).unwrap();
        table.flush().unwrap();
        segment::write_format_version_for_test(segment::CURRENT_FORMAT_VERSION);
        let artifacts = table.snapshot().backup_artifacts().unwrap();
        let [pinned] = artifacts.segments() else {
            panic!("one segment");
        };
        pinned.check().unwrap();
        let whole = std::fs::read(pinned.path()).unwrap();
        let mut missed = Vec::new();
        for place in 0..whole.len() {
            let mut bytes = whole.clone();
            bytes[place] ^= 1;
            std::fs::write(pinned.path(), &bytes).unwrap();
            if pinned.check().is_ok() {
                missed.push(place);
            }
        }
        // Before version 4 nothing covers the header's counts and the
        // column descriptors' types.
        if version >= 4 {
            assert_eq!(missed, [0_usize; 0], "version {version}");
        } else {
            assert!(missed.len() < 60, "version {version}: {missed:?}");
        }
        for length in [0, 17, whole.len() / 2, whole.len() - 1] {
            std::fs::write(pinned.path(), &whole[..length]).unwrap();
            assert!(pinned.check().is_err());
        }
        std::fs::write(pinned.path(), &whole).unwrap();
        pinned.check().unwrap();
    }
}

/// Runs `interruption` the first time this thread's next opens reach `step`.
fn once_at(step: OpenStep, interruption: impl FnOnce() + 'static) {
    let mut interruption = Some(interruption);
    snapshot::AT_EACH_STEP.set(Some(Box::new(move |reached| {
        if reached == step
            && let Some(interruption) = interruption.take()
        {
            interruption();
        }
    })));
}

/// Puts `replacement` in the place of `live`, as a table copied again or
/// restored gets a new directory.
fn swap(live: &Path, replacement: &Path, announced: bool) {
    std::fs::rename(live, live.with_extension("retired")).unwrap();
    std::fs::rename(replacement, live).unwrap();
    if announced {
        crate::publish_changes_under(live);
    }
}

fn swap_at(step: OpenStep, live: &Path, replacement: &Path, announced: bool) {
    let (live, replacement) = (live.to_path_buf(), replacement.to_path_buf());
    once_at(step, move || swap(&live, &replacement, announced));
}

/// Two tables that went through the same generations, each with three
/// segments and three rows in its log.
fn two_tables(scratch: &Path) -> (PathBuf, PathBuf) {
    let (live, copy) = (scratch.join("live"), scratch.join("copy"));
    for (directory, label) in [(&live, "old"), (&copy, "new")] {
        let mut table = open(directory);
        flush_segments(&mut table, 0, 3, label);
        table.ingest(rows(6..9, label)).unwrap();
    }
    (live, copy)
}

fn assert_all_of_the_new(found: &TableSnapshot) {
    let rows = found.scan().unwrap();
    assert_eq!(rows.len(), 9);
    for row in rows {
        assert_eq!(row.values()[1], Value::Utf8("new".into()));
    }
}

const STEPS: [OpenStep; 4] = [
    OpenStep::Claimed,
    OpenStep::ManifestRead,
    OpenStep::LogRead,
    OpenStep::Compared,
];

/// The directory is replaced at any point of a reader's open, announced or
/// not yet, with the lock held by nobody or by this process: the reader
/// answers all of the new table, never the old manifest with the new log.
#[test]
fn a_reader_reads_one_directory_whenever_it_is_replaced() {
    for step in STEPS {
        for (announced, held) in [(false, false), (true, false), (false, true), (true, true)] {
            let scratch = tempfile::tempdir().unwrap();
            let (live, copy) = two_tables(scratch.path());
            let writer = held.then(|| open(&live));
            TableSnapshot::open(&live, schema(1)).unwrap();
            swap_at(step, &live, &copy, announced);
            let found = TableSnapshot::open(&live, schema(1)).unwrap();
            assert_all_of_the_new(&found);
            // The rows come from the files; the aggregates, from the
            // manifest.
            let published = std::fs::read(live.join(manifest::FILE_NAME)).unwrap();
            assert_eq!(manifest::encode(&found.manifest).unwrap(), published);
            drop(writer);
        }
    }
}

/// The same for a writer, which goes on to change what it opened: its lock
/// is the new directory's, so a second writer is refused there and one on
/// the old directory is not, and it removes and cuts nothing it has not
/// claimed.
#[test]
fn a_writer_claims_the_directory_it_reads_whenever_it_is_replaced() {
    for step in &STEPS[..3] {
        for announced in [false, true] {
            let scratch = tempfile::tempdir().unwrap();
            let (live, copy) = two_tables(scratch.path());
            // The new table's writer was stopped inside a record.
            let mut log = std::fs::read(copy.join(WAL_FILE)).unwrap();
            log.extend([200, 0, 0, 0, 7]);
            std::fs::write(copy.join(WAL_FILE), &log).unwrap();
            let segments = segment_files(&copy);
            let retired = live.with_extension("retired");
            let (mut swapped, mut claims) = (false, 0);
            let (step, path) = (*step, live.clone());
            let seen = std::rc::Rc::new(std::cell::Cell::new(0));
            let claimed = std::rc::Rc::clone(&seen);
            snapshot::AT_EACH_STEP.set(Some(Box::new(move |reached| {
                if swapped {
                    // Until the claim is on it, the new directory is as its
                    // own writer left it.
                    assert_eq!(std::fs::read(path.join(WAL_FILE)).unwrap(), log);
                    assert_eq!(segment_files(&path), segments);
                }
                claims += u32::from(reached == OpenStep::Claimed);
                claimed.set(claims);
                if reached == step && !swapped {
                    swapped = true;
                    swap(&path, &copy, announced);
                }
            })));
            let mut table = open(&live);
            snapshot::AT_EACH_STEP.set(None);
            assert_eq!(seen.get(), 2, "the whole open is made again");
            assert_all_of_the_new(&table.snapshot());
            assert!(matches!(
                TableStore::open(&live, schema(1), options()),
                Err(StoreError::WriterBusy)
            ));
            drop(open(&retired));
            table.ingest(rows(9..11, "new")).unwrap();
            table.flush().unwrap();
            drop(table);
            assert_eq!(read(&live).unwrap().len(), 11);
            assert_eq!(read(&retired).unwrap().len(), 9);
        }
    }
}

fn segment_files(directory: &Path) -> std::collections::BTreeSet<std::ffi::OsString> {
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|end| end == "ptseg")
        })
        .collect()
}

/// A segment of the old manifest is not found among the new files, or the
/// log under the name is one nobody can read: that is no fault of the table
/// that is there by the time the open looks again.
#[test]
fn a_failure_in_the_middle_of_a_replacement_is_not_the_tables() {
    let one_segment = |directory: &Path| {
        let mut table = open(directory);
        table.ingest(rows(0..6, "new")).unwrap();
        table.flush().unwrap();
        table.ingest(rows(6..9, "new")).unwrap();
    };
    // The files of a table replaced one by one keep the directory's number.
    for whole in [true, false] {
        let scratch = tempfile::tempdir().unwrap();
        let (live, _) = two_tables(scratch.path());
        let copy = scratch.path().join("smaller");
        one_segment(&copy);
        let path = live.clone();
        once_at(OpenStep::Compared, move || {
            if whole {
                return swap(&path, &copy, false);
            }
            for name in segment_files(&path) {
                std::fs::remove_file(path.join(name)).unwrap();
            }
            for name in segment_files(&copy) {
                std::fs::rename(copy.join(&name), path.join(&name)).unwrap();
            }
            for name in [WAL_FILE, manifest::FILE_NAME] {
                std::fs::rename(copy.join(name), path.join(name)).unwrap();
            }
        });
        assert_all_of_the_new(&TableSnapshot::open(&live, schema(1)).unwrap());
    }

    let scratch = tempfile::tempdir().unwrap();
    let (live, good) = two_tables(scratch.path());
    let bad = scratch.path().join("bad");
    std::fs::create_dir(&bad).unwrap();
    std::fs::write(bad.join(WAL_FILE), b"not a log at all").unwrap();
    let mut replacements = vec![
        (OpenStep::Claimed, good, "first"),
        (OpenStep::ManifestRead, bad, "second"),
    ];
    let path = live.clone();
    snapshot::AT_EACH_STEP.set(Some(Box::new(move |step| {
        if replacements.last().is_some_and(|(at, ..)| *at == step) {
            let (_, replacement, retired) = replacements.pop().unwrap();
            std::fs::rename(&path, path.with_extension(retired)).unwrap();
            std::fs::rename(replacement, &path).unwrap();
        }
    })));
    assert_all_of_the_new(&open(&live).snapshot());
}

/// A backup restored over the table: the same manifest to the byte, over a
/// segment that did not survive the copy. Reader and writer look at the
/// files that are there now, announced or not.
#[test]
fn a_restored_directory_is_verified_even_under_the_same_manifest() {
    for step in &STEPS[..3] {
        for (writer, announced) in [(false, false), (false, true), (true, false), (true, true)] {
            let scratch = tempfile::tempdir().unwrap();
            let (live, copy) = (scratch.path().join("live"), scratch.path().join("copy"));
            let mut table = open(&live);
            flush_segments(&mut table, 0, 3, "a");
            std::fs::create_dir(&copy).unwrap();
            for entry in std::fs::read_dir(&live).unwrap() {
                let entry = entry.unwrap();
                std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
            }
            damage(&segment_path(&copy, &table, 1), FOOTER);
            TableSnapshot::open(&live, schema(1)).unwrap();
            let kept = (!writer).then_some(table);
            swap_at(*step, &live, &copy, announced);
            let refused = if writer {
                TableStore::open(&live, schema(1), options()).is_err()
            } else {
                TableSnapshot::open(&live, schema(1)).is_err()
            };
            assert!(refused, "{step:?} writer {writer} announced {announced}");
            drop(kept);
        }
    }
}

/// A process keeps the locks of 512 tables at most, so with more tables
/// than that a table's lock comes and goes under its readers. Nothing was
/// published: no open starts over for it.
#[test]
fn locks_moving_between_many_tables_do_not_fail_an_open() {
    let scratch = tempfile::tempdir().unwrap();
    let live = std::fs::canonicalize(scratch.path()).unwrap().join("live");
    let mut table = open(&live);
    flush_segments(&mut table, 0, 3, "a");
    table.ingest(rows(6..9, "a")).unwrap();
    drop(table);
    let others = (0..600)
        .map(|index| {
            let directory = live.with_file_name(format!("other-{index}"));
            std::fs::create_dir(&directory).unwrap();
            File::create(directory.join(super::WRITER_LOCK_FILE)).unwrap();
            directory
        })
        .collect::<Vec<_>>();
    let (steps, moves) = (
        std::rc::Rc::new(std::cell::Cell::new(0)),
        std::rc::Rc::new(std::cell::Cell::new(0)),
    );
    let (step_count, move_count, path) = (steps.clone(), moves.clone(), live.clone());
    snapshot::AT_EACH_STEP.set(Some(Box::new(move |_| {
        step_count.set(step_count.get() + 1);
        let before = crate::publication::lineage(&path);
        if before.is_some() {
            // The lease taken longest ago goes first, so it takes turns.
            while crate::publication::lineage(&path).is_some() {
                for other in &others {
                    let _ = crate::publication::lease_unwritten(other);
                }
            }
        } else {
            let _ = crate::publication::lease_unwritten(&path);
        }
        move_count.set(move_count.get() + u32::from(crate::publication::lineage(&path) != before));
    })));
    for _ in 0..20 {
        assert_eq!(read(&live).unwrap().len(), 9);
    }
    snapshot::AT_EACH_STEP.set(None);
    assert_eq!((steps.get(), moves.get()), (80, 80), "each open once");
}

/// Another segment of the same length put under the name with the original's
/// modification time, as a restore or a copy that keeps times does it.
#[test]
fn a_replacement_that_keeps_length_and_time_is_looked_into() {
    let tables = ["one", "two"].map(|label| {
        let scratch = tempfile::tempdir().unwrap();
        let mut table = open(scratch.path());
        let from = if label == "one" { 0 } else { 50 };
        flush_segments(&mut table, from, 1, label);
        (scratch, table)
    });
    let [(scratch, table), (other, foreign)] = &tables;
    let path = segment_path(scratch.path(), table, 0);
    let replacement = segment_path(other.path(), foreign, 0);
    let original = std::fs::metadata(&path).unwrap();
    assert_eq!(read(scratch.path()).unwrap().len(), 2);
    assert_eq!(
        std::fs::metadata(&replacement).unwrap().len(),
        original.len()
    );
    let times = std::fs::FileTimes::new().set_modified(original.modified().unwrap());
    let file = File::options().write(true).open(&replacement).unwrap();
    file.set_times(times).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    // The entry says keys 0 and 1; the file now under the name holds others.
    let refused = segment::verify(scratch.path(), &table.manifest.segments[0], &schema(1));
    assert!(refused.is_err());
    assert!(table.snapshot().scan().is_err());
}
