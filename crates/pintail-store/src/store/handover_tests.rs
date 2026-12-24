//! A merge that is still running when its table closes goes on, and the next
//! writer of the table takes it over.

use super::*;
use crate::maintenance::{MergeTicket, merge_threads};
use pintail_types::{Column, DataType, Value};

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "label", DataType::Utf8, false),
        ],
    )
    .unwrap()
}

/// Opens the table as the server does, which keeps its lock when it closes.
fn open(directory: &Path) -> TableStore {
    open_with(directory, StoreOptions::default())
}

fn open_with(directory: &Path, options: StoreOptions) -> TableStore {
    let mut table = TableStore::open(directory, schema(), options).unwrap();
    table.publication.keeps_lock = true;
    table
}

fn row(id: u64, label: &str, version: u64, deleted: bool) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
        vec![Value::UInt64(id), Value::Utf8(label.to_owned())],
        version,
        deleted,
    )
}

fn flush(table: &mut TableStore, rows: Vec<StoredRow>) {
    table.ingest(rows).unwrap();
    table.flush().unwrap();
}

/// Takes every merge slot: a merge started now waits, before it has read or
/// written anything, until they are given back.
fn no_slots() -> Vec<MergeTicket> {
    (0..merge_threads())
        .map(|_| {
            let mut ticket = MergeTicket::queue(0, false);
            assert!(ticket.admit(&std::sync::atomic::AtomicBool::new(false)));
            ticket
        })
        .collect()
}

/// Two segments over the same keys, a merge of which waits, and the table
/// closed.
fn closed_with_a_merge(directory: &Path) {
    let mut table = open(directory);
    flush(
        &mut table,
        (0..10).map(|id| row(id, "a", 1, false)).collect(),
    );
    flush(
        &mut table,
        (5..8).map(|id| row(id, "b", 2, id == 7)).collect(),
    );
    assert!(table.maintain().unwrap(), "a merge runs");
}

fn files(directory: &Path) -> Vec<String> {
    let mut files = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains(".ptseg"))
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// The merge of a closed table, once it has ended.
fn opened_when_done(directory: &Path) -> TableStore {
    loop {
        let mut table = open(directory);
        if !table.still_merging() {
            return table;
        }
        drop(table);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn a_table_closes_beside_its_merge_and_the_next_writer_publishes_it() {
    let directory = tempfile::tempdir().unwrap();
    let slots = no_slots();
    closed_with_a_merge(directory.path());

    // The merge has not begun, and the table closed and opens again: twice,
    // with a flush in between that the merge knows nothing of.
    let mut table = open(directory.path());
    assert!(table.still_merging(), "taken over");
    assert!(table.maintain().unwrap(), "and none started beside it");
    flush(&mut table, vec![row(5, "c", 3, false), row(6, "", 3, true)]);
    let expected = table.snapshot().scan().unwrap();
    drop(table);
    let mut table = open(directory.path());
    assert!(table.still_merging());
    assert_eq!(table.segment_count(), 3);
    assert_eq!(table.snapshot().scan().unwrap(), expected);
    drop(table);

    drop(slots);
    let table = opened_when_done(directory.path());
    assert_eq!(table.segment_count(), 2, "the two are one");
    assert_eq!(table.snapshot().scan().unwrap(), expected);
    drop(table);
    let table = open(directory.path());
    assert_eq!(files(directory.path()).len(), 2, "no file is left over");
    assert_eq!(table.snapshot().scan().unwrap(), expected);
}

/// An open removes the files no manifest names, but not those the merge is
/// about to have named.
#[test]
fn an_open_sweeps_none_of_the_files_a_merge_is_writing() {
    let directory = tempfile::tempdir().unwrap();
    let _slots = no_slots();
    closed_with_a_merge(directory.path());
    let table = open(directory.path());
    let ids = table.background.as_ref().unwrap().ids.clone();
    table.background.as_ref().unwrap().stop();
    drop(table);
    let named = |id: u64| {
        let name = format!("segment-{id:020}.ptseg");
        [format!(".{name}.tmp"), name]
    };
    let inside = [named(ids.start), named(ids.end - 1)].concat();
    // Run again: this time the merge waits until the test is over.
    let mut table = open(directory.path());
    table.settle_background_merge();
    assert!(table.maintain().unwrap());
    let again = table.background.as_ref().unwrap().ids.clone();
    drop(table);
    assert_eq!(again.start, ids.end, "IDs are given out once");
    let inside_again = [named(again.start), named(again.end - 1)].concat();
    let outside = named(again.end);
    let every = [&inside[..], &outside, &inside_again].concat();
    for name in &every {
        std::fs::write(directory.path().join(name), b"half").unwrap();
    }
    let mut table = open(directory.path());
    assert!(table.still_merging());
    let mut left = files(directory.path());
    left.retain(|name| every.contains(name));
    let mut kept = inside_again.clone();
    kept.sort();
    assert_eq!(left, kept);
}

/// Whoever removes a table's files without its writer ends the merge first,
/// or it would write into what comes in their place.
#[test]
fn a_merge_of_a_closed_table_ends_before_its_files_go() {
    for told in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (directory, beside) = (root.path().join("one"), root.path().join("other"));
        let slots = no_slots();
        closed_with_a_merge(&directory);
        closed_with_a_merge(&beside);
        let waiting = crate::maintenance_status().merges_waiting;
        if told {
            crate::stop_merges_under(&directory);
            assert_eq!(crate::maintenance_status().merges_waiting, waiting - 1);
            // The table is there as it was, and merges again.
            let mut table = open(&directory);
            assert!(!table.still_merging());
            assert_eq!(table.segment_count(), 2);
            assert_eq!(table.snapshot().scan().unwrap().len(), 9);
            assert!(table.maintain().unwrap());
            drop(table);
            crate::stop_merges_under(root.path().join("one").as_path());
        }
        std::fs::remove_dir_all(&directory).unwrap();
        crate::publish_changes_under(&directory);
        assert_eq!(crate::maintenance_status().merges_waiting, waiting - 1);
        let mut anew = open(&directory);
        assert!(!anew.still_merging());
        assert_eq!(anew.snapshot().scan().unwrap(), []);
        drop(slots);
        assert_eq!(opened_when_done(&beside).segment_count(), 1);
        assert_eq!(files(&directory), Vec::<String>::new());
    }
}

/// A writer that cannot open the table leaves the merge to the next one that
/// can, and one that starts the table anew ends it.
#[test]
fn a_merge_outlives_a_failed_open_and_not_a_new_copy() {
    let directory = tempfile::tempdir().unwrap();
    let _slots = no_slots();
    closed_with_a_merge(directory.path());
    let other = TableSchema::new(1, vec![Column::new(1, "id", DataType::Utf8, false)]).unwrap();
    assert!(TableStore::open(directory.path(), other, StoreOptions::default()).is_err());
    let mut table = open(directory.path());
    assert!(table.still_merging(), "left to the next one");
    table.reset_for_resnapshot().unwrap();
    assert!(!table.still_merging());
    assert_eq!(table.snapshot().scan().unwrap(), []);
}

/// An operator's action waits for the stream that holds the tables, and must
/// not find merges in its way when it has them.
#[test]
fn a_table_asked_to_yield_leaves_no_merge_behind() {
    let directory = tempfile::tempdir().unwrap();
    let _slots = no_slots();
    closed_with_a_merge(directory.path());
    let mut table = open(directory.path());
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    table.yield_merges_to(Arc::clone(&flag));
    assert!(table.still_merging());
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(table);
    let mut table = open(directory.path());
    assert!(!table.still_merging());
    assert_eq!(table.segment_count(), 2);
}

/// The process lets go of the locks released longest ago when it holds many,
/// but not of one a merge runs under.
#[test]
fn a_merge_keeps_its_lock_among_many_tables() {
    let root = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(root.path()).unwrap();
    let _slots = no_slots();
    closed_with_a_merge(&root.join("merging"));
    for table in 0..520 {
        let directory = root.join(format!("table {table}"));
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join(WRITER_LOCK_FILE), b"").unwrap();
        crate::publication::lease_unwritten(&directory);
    }
    assert!(crate::published_generation(&root.join("table 0")).is_none());
    assert!(open(&root.join("merging")).still_merging());
}

/// Tables of a stream that opens and closes them all the time, with merges
/// that take longer than that, read as a model of them does: after every
/// close, and in a process that died at that moment and has no merge to take
/// over.
#[test]
fn merges_that_outlive_their_writers_change_no_answer() {
    let mut taken_over = 0;
    for seed in 1..=12_u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut below = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 60,
            max_compaction_input_rows: 400,
            block_rows: 16,
            ..StoreOptions::default()
        };
        let mut model = BTreeMap::new();
        let mut slots = Vec::new();
        for cycle in 0..120_u64 {
            if below(6) == 0 {
                if slots.is_empty() {
                    slots = no_slots();
                }
            } else if below(3) == 0 {
                slots.clear();
            }
            let mut table = open_with(directory.path(), options);
            taken_over += u64::from(table.background.is_some());
            for _ in 0..=below(2) {
                let rows = (0..=below(25))
                    .map(|_| (below(400), below(4) == 0))
                    .collect::<BTreeMap<_, _>>()
                    .into_iter()
                    .map(|(id, deleted)| row(id, &format!("{cycle}"), cycle + 1, deleted))
                    .collect::<Vec<_>>();
                for row in &rows {
                    if row.is_deleted() {
                        model.remove(row.key());
                    } else {
                        model.insert(row.key().clone(), row.clone());
                    }
                }
                flush(&mut table, rows);
            }
            if below(2) == 0 {
                table.maintain().unwrap();
            } else {
                table.merge_pile().unwrap();
            }
            drop(table);
            let expected = model.values().cloned().collect::<Vec<_>>();
            let read = TableSnapshot::open(directory.path(), schema()).unwrap();
            assert_eq!(read.scan().unwrap(), expected, "seed {seed}, cycle {cycle}");
            if cycle % 10 == 9 {
                let copy = tempfile::tempdir().unwrap();
                // The manifest first: what a merge writes meanwhile is a
                // file more, and nothing goes while nobody publishes.
                for entry in std::fs::read_dir(directory.path()).unwrap() {
                    let entry = entry.unwrap();
                    let to = copy.path().join(entry.file_name());
                    if std::fs::copy(entry.path(), to).is_err() {
                        // Half written, and renamed since.
                        assert!(entry.file_name().to_string_lossy().ends_with(".tmp"));
                    }
                }
                let after = TableStore::open(copy.path(), schema(), options).unwrap();
                assert_eq!(after.snapshot().scan().unwrap(), expected);
                assert_eq!(files(copy.path()).len(), after.segment_count());
            }
        }
        slots.clear();
        crate::stop_merges_under(directory.path());
    }
    assert!(taken_over > 100, "{taken_over} merges taken over");
}

/// While a merge that was asked to stop is still writing, its table keeps its
/// lock and the merge: a writer that opens the table then finds it. And all
/// are asked before one is waited for.
#[test]
fn a_merge_asked_to_stop_keeps_its_table_until_it_has() {
    for replaced in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut held = Vec::new();
        let mut stops = Vec::new();
        for name in ["one", "other"] {
            let mut table = open(&root.path().join(name));
            let (release, released) = std::sync::mpsc::channel::<()>();
            let (sender, receiver) = std::sync::mpsc::channel();
            let writing = Arc::new(());
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            table.background = Some(BackgroundMerge {
                writes: Arc::downgrade(&writing),
                // In the middle of a file, where it does not look at `stop`.
                worker: Some(std::thread::spawn(move || {
                    let _ = released.recv();
                    let _ = sender.send(Err(merge_yielded()));
                    drop(writing);
                })),
                receiver,
                stop: Arc::clone(&stop),
                input_files: Vec::new(),
                number: 0,
                ids: 1_000..2_000,
                depth: 1,
                upgrade: None,
                for_fewer_files: false,
                divides: false,
            });
            held.push(release);
            stops.push(stop);
        }
        let path = root.path().to_path_buf();
        let stopping = std::thread::spawn(move || {
            if replaced {
                crate::publish_changes_under(&path);
            } else {
                crate::stop_merges_under(&path);
            }
        });
        while !stops
            .iter()
            .all(|stop| stop.load(std::sync::atomic::Ordering::Relaxed))
        {
            std::thread::yield_now();
        }
        let half = root
            .path()
            .join("one/.segment-00000000000000001500.ptseg.tmp");
        std::fs::write(&half, b"half").unwrap();
        let mut table = open(&root.path().join("one"));
        assert!(table.still_merging(), "replaced {replaced}");
        assert!(half.exists(), "not swept from under it");
        drop(table);
        assert!(!stopping.is_finished(), "it still writes");
        drop(held);
        stopping.join().unwrap();
        let mut table = open(&root.path().join("one"));
        assert!(!table.still_merging());
        assert!(!half.exists());
    }
}
