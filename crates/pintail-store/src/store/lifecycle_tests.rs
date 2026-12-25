use super::*;
use pintail_types::{Column, DataType};
use std::{sync::mpsc, time::Duration};

#[test]
fn dropping_store_keeps_writer_lock_until_background_output_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap();
    let mut table =
        TableStore::open(directory.path(), schema.clone(), StoreOptions::default()).unwrap();
    let (result, receiver) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (finished, finish) = mpsc::channel();
    let output = directory.path().join("segment-00000000000000000099.ptseg");
    let worker_output = output.clone();
    // Pause the same worker/receiver ownership pattern used by compaction
    // immediately before output publication. No compaction timing lottery.
    let worker = std::thread::spawn(move || {
        released.recv().unwrap();
        std::fs::write(worker_output, b"unpublished output").unwrap();
        let _ = result.send(Ok(Vec::new()));
        finished.send(()).unwrap();
    });
    table.background = Some(BackgroundMerge {
        worker: Some(worker),
        receiver,
        stop: Arc::default(),
        writes: std::sync::Weak::new(),
        number: 0,
        ids: 0..0,
        input_files: Vec::new(),
        depth: 1,
        upgrade: None,
        for_fewer_files: false,
        divides: false,
    });
    let (dropping, started) = mpsc::channel();
    let (dropped, done) = mpsc::channel();
    let closer = std::thread::spawn(move || {
        dropping.send(()).unwrap();
        drop(table);
        dropped.send(()).unwrap();
    });
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    let returned_early = done.recv_timeout(Duration::from_millis(100)).is_ok();
    let probe = open_lock(&directory.path().join(WRITER_LOCK_FILE)).unwrap();
    let lock_released_early = FileExt::try_lock_exclusive(&probe).is_ok();
    if lock_released_early {
        FileExt::unlock(&probe).unwrap();
    }
    // Always release the paused worker, including on the failing path.
    release.send(()).unwrap();
    finish.recv_timeout(Duration::from_secs(2)).unwrap();
    closer.join().unwrap();
    assert!(
        !returned_early,
        "store dropped before its background worker finished"
    );
    assert!(
        !lock_released_early,
        "a new writer could race background publication"
    );
    let reopened = TableStore::open(directory.path(), schema, StoreOptions::default()).unwrap();
    assert!(reopened.snapshot().scan().unwrap().is_empty());
    assert!(
        !output.exists(),
        "reopen removes the completed unpublished output"
    );
}

#[test]
fn reset_discards_completed_unpublished_compaction_outputs() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema.clone(), options).unwrap();
    for id in 1..=2 {
        let row = StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
            vec![pintail_types::Value::UInt64(id)],
            id,
            false,
        );
        table.ingest(vec![row]).unwrap();
        table.flush().unwrap();
    }
    let inputs = table.manifest.segments.clone();
    let outputs = run_background_merge(
        directory.path(),
        &schema,
        options,
        &inputs,
        segment::Compression::Zstd,
        true,
        None,
        999,
        &std::sync::atomic::AtomicBool::new(false),
        &mut crate::maintenance::MergeTicket::queue(0, true),
    )
    .unwrap();
    let (sender, receiver) = mpsc::channel();
    let (ready, sent) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        sender.send(Ok(vec![outputs])).unwrap();
        ready.send(()).unwrap();
    });
    table.background = Some(BackgroundMerge {
        worker: Some(worker),
        receiver,
        stop: Arc::default(),
        writes: std::sync::Weak::new(),
        number: 0,
        ids: 0..0,
        input_files: inputs
            .iter()
            .map(|segment| segment.file_name.clone())
            .collect(),
        depth: 1,
        upgrade: None,
        for_fewer_files: false,
        divides: false,
    });
    sent.recv_timeout(Duration::from_secs(2)).unwrap();
    table.reset_for_resnapshot().unwrap();
    table.poll_background_merge().unwrap();
    assert!(
        table.snapshot().scan().unwrap().is_empty(),
        "pre-reset compaction resurrected discarded rows"
    );
    drop(table);
    let reopened = TableStore::open(directory.path(), schema, options).unwrap();
    assert!(reopened.snapshot().scan().unwrap().is_empty());
}

/// Two overlapping segments (a base and a later flush of updates and a
/// delete over part of its range) are merged on read. The merge seeks each
/// stream to the range's lower bound and stops at its upper bound, and the
/// answer is the same as walking everything.
fn keyed_schema() -> TableSchema {
    TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap()
}

fn keyed_row(id: u64, version: u64, deleted: bool) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
        vec![pintail_types::Value::UInt64(id)],
        version,
        deleted,
    )
}

/// Two overlapping flushed segments: keys 1..=40 and then 20..=60, half of
/// the second a delete.
fn two_overlapping_segments(table: &mut TableStore) {
    table
        .ingest((1..=40).map(|id| keyed_row(id, 1, false)).collect())
        .unwrap();
    table.flush().unwrap();
    table
        .ingest((20..=60).map(|id| keyed_row(id, 2, id % 2 == 0)).collect())
        .unwrap();
    table.flush().unwrap();
}

fn visible_ids(snapshot: &TableSnapshot) -> Vec<u64> {
    snapshot
        .scan()
        .unwrap()
        .iter()
        .map(|row| match row.key().parts() {
            [KeyPart::UInt64(id)] => *id,
            other => panic!("unexpected key {other:?}"),
        })
        .collect()
}

fn expected_ids() -> Vec<u64> {
    (1..=60)
        .filter(|id| *id < 20 || id % 2 == 1)
        .collect::<Vec<u64>>()
}

#[test]
fn a_reader_opened_from_the_files_keeps_merged_segments_until_it_closes() {
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
    two_overlapping_segments(&mut table);
    // A query's reader: its manifest is loaded from the files, not handed
    // out by the writer.
    let reader = TableSnapshot::open(directory.path(), keyed_schema()).unwrap();
    assert_eq!(table.compact().unwrap().input_segments(), 2);
    assert_eq!(
        table.reclaim_obsolete_segments().unwrap(),
        0,
        "the merged inputs are still what the open reader reads"
    );
    assert_eq!(visible_ids(&reader), expected_ids());
    drop(reader);
    assert_eq!(table.reclaim_obsolete_segments().unwrap(), 2);
    assert_eq!(visible_ids(&table.snapshot()), expected_ids());
}

#[test]
fn a_table_that_stops_taking_writes_still_merges_and_a_close_publishes_it() {
    let directory = tempfile::tempdir().unwrap();
    let mut table =
        TableStore::open(directory.path(), keyed_schema(), StoreOptions::default()).unwrap();
    two_overlapping_segments(&mut table);
    assert_eq!(table.manifest.segments.len(), 2);
    // No write follows: only maintenance can start the merge, and the
    // close, not a later flush, has to publish it.
    assert!(table.maintain().unwrap(), "a merge is running");
    drop(table);
    let reopened =
        TableStore::open(directory.path(), keyed_schema(), StoreOptions::default()).unwrap();
    assert_eq!(reopened.manifest.segments.len(), 1);
    assert!(reopened.manifest.segments[0].unique_keys);
    assert_eq!(visible_ids(&reopened.snapshot()), expected_ids());
}

#[test]
fn a_merge_asked_to_yield_publishes_nothing_and_loses_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let mut table =
        TableStore::open(directory.path(), keyed_schema(), StoreOptions::default()).unwrap();
    two_overlapping_segments(&mut table);
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
    table.yield_merges_to(Arc::clone(&flag));
    assert!(table.maintain().unwrap());
    drop(table);
    let mut reopened =
        TableStore::open(directory.path(), keyed_schema(), StoreOptions::default()).unwrap();
    assert_eq!(reopened.manifest.segments.len(), 2, "nothing was published");
    assert_eq!(visible_ids(&reopened.snapshot()), expected_ids());
    // Planned again once nobody asks it to yield.
    assert!(reopened.maintain().unwrap());
    drop(reopened);
    let settled =
        TableStore::open(directory.path(), keyed_schema(), StoreOptions::default()).unwrap();
    assert_eq!(settled.manifest.segments.len(), 1);
    assert_eq!(visible_ids(&settled.snapshot()), expected_ids());
}

/// An input is read when the merge reaches it, so one that cannot be
/// read fails a merge that has written output already. Nothing of that is
/// published, the inputs go on answering, and once the file can be read the
/// next merge takes them all.
#[test]
fn a_merge_whose_later_input_cannot_be_read_publishes_nothing() {
    for background in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            block_rows: 16,
            background_compaction: false,
            compaction_fan_in: 1_000,
            max_compaction_rows: 50,
            ..StoreOptions::default()
        };
        let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
        // Two bases side by side and changes over both.
        for (ids, step, version) in [(0..400, 1, 1), (400..800, 1, 1), (0..800, 5, 2)] {
            let rows = ids.step_by(step).map(|id| keyed_row(id, version, false));
            table.ingest(rows.collect()).unwrap();
            table.flush().unwrap();
        }
        table.options.background_compaction = background;
        let published = |table: &TableStore| {
            let segments = &table.manifest.segments;
            segments
                .iter()
                .map(|meta| meta.file_name.clone())
                .collect::<Vec<_>>()
        };
        let on_disk = || {
            std::fs::read_dir(directory.path())
                .unwrap()
                .filter(|entry| {
                    let name = entry.as_ref().unwrap().file_name();
                    name.to_string_lossy().ends_with(".ptseg")
                })
                .count()
        };
        let inputs = published(&table);
        let all = (0..800).collect::<Vec<_>>();
        assert_eq!(visible_ids(&table.snapshot()), all);

        // A byte of the second base's first block: the footer and header
        // the merge checks before it starts are whole, and reading the
        // block fails its own checksum.
        let damaged = directory.path().join(&inputs[1]);
        let flip_a_block_byte = || {
            use std::os::unix::fs::FileExt;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&damaged)
                .unwrap();
            let mut byte = [0];
            file.read_exact_at(&mut byte, 60).unwrap();
            file.write_all_at(&[byte[0] ^ 0xff], 60).unwrap();
        };
        flip_a_block_byte();
        if background {
            assert!(table.maintain().unwrap());
            table.settle_background_merge();
            assert!(table.last_background_error.is_some());
        } else {
            assert!(table.compact().is_err());
        }
        assert!(
            on_disk() > inputs.len(),
            "the merge failed before it wrote anything"
        );
        assert_eq!(published(&table), inputs, "background {background}");
        let first_base = table
            .snapshot()
            .get(&PrimaryKey::new(vec![KeyPart::UInt64(7)]).unwrap())
            .unwrap();
        assert!(first_base.is_some());

        // What the failed merge wrote goes with the next open.
        drop(table);
        flip_a_block_byte();
        let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
        assert_eq!(on_disk(), inputs.len());
        assert_eq!(visible_ids(&table.snapshot()), all);
        assert_eq!(table.compact().unwrap().input_segments(), 3);
        assert_eq!(visible_ids(&table.snapshot()), all);
        assert!(
            inputs
                .iter()
                .all(|input| !published(&table).contains(input))
        );
    }
}

#[test]
fn a_replayed_insert_does_not_bring_back_a_row_whose_delete_was_merged_away() {
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
    // Two source transactions: one inserts keys 1 and 2, the next deletes
    // key 1. Each is flushed.
    let first = || vec![keyed_row(1, 10, false), keyed_row(2, 11, false)];
    let second = || vec![keyed_row(1, 20, true)];
    table.ingest_cdc_in_order(first()).unwrap();
    table.flush().unwrap();
    table.ingest_cdc_in_order(second()).unwrap();
    table.flush().unwrap();
    // The merge takes every segment: nothing is left for the delete to
    // hide, so it is dropped, and no stored row is as new as it was.
    assert_eq!(table.compact().unwrap().input_segments(), 2);
    assert_eq!(visible_ids(&table.snapshot()), vec![2]);
    assert_eq!(table.snapshot().max_row_version(), Some(11));
    drop(table);

    // The process died before the stream's checkpoint moved past either
    // transaction; the stream reads both again, one batch each.
    let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
    assert_eq!(
        table.applied_version(),
        20,
        "the table remembers the delete it no longer stores"
    );
    assert_eq!(
        table.ingest_cdc_in_order(first()).unwrap().accepted_rows(),
        0
    );
    assert_eq!(
        visible_ids(&table.snapshot()),
        vec![2],
        "the deleted row is not visible between the replayed insert and the replayed delete"
    );
    assert_eq!(
        table.ingest_cdc_in_order(second()).unwrap().accepted_rows(),
        0
    );
    assert_eq!(visible_ids(&table.snapshot()), vec![2]);
    // What the table never held is applied, replayed in one batch or not.
    let mut mixed = second();
    mixed.push(keyed_row(3, 30, false));
    assert_eq!(table.ingest_cdc_in_order(mixed).unwrap().accepted_rows(), 1);
    assert_eq!(visible_ids(&table.snapshot()), vec![2, 3]);

    // A table copied again starts its versions again.
    table.reset_for_resnapshot().unwrap();
    assert_eq!(table.applied_version(), 0);
    assert_eq!(
        table.ingest_cdc_in_order(first()).unwrap().accepted_rows(),
        2
    );
    assert_eq!(visible_ids(&table.snapshot()), vec![1, 2]);
}

#[test]
fn merge_on_read_over_a_key_range_answers_from_the_newest_versions() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "amount", DataType::Int64, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    let row = |id: u64, amount: i64, version: u64, deleted: bool| {
        StoredRow::new(
            key(id),
            vec![
                pintail_types::Value::UInt64(id),
                pintail_types::Value::Int64(amount),
            ],
            version,
            deleted,
        )
    };
    table
        .ingest(
            (1..=3000)
                .map(|id| row(id, i64::try_from(id).unwrap(), 1, false))
                .collect(),
        )
        .unwrap();
    table.flush().unwrap();
    let mut updates = (1000..=1200)
        .map(|id| row(id, -i64::try_from(id).unwrap(), 2, false))
        .collect::<Vec<_>>();
    updates.push(row(1500, 0, 2, true));
    table.ingest(updates).unwrap();
    table.flush().unwrap();
    assert_eq!(table.manifest.segments.len(), 2, "two overlapping segments");

    let snapshot = table.snapshot();
    let amounts = |start: u64, end: u64| {
        snapshot
            .scan_projected_range(&key(start), &key(end), &[1, 2])
            .unwrap()
            .rows()
            .iter()
            .map(|row| match (&row.values()[0], &row.values()[1]) {
                (pintail_types::Value::UInt64(id), pintail_types::Value::Int64(amount)) => {
                    (*id, *amount)
                }
                other => panic!("unexpected row {other:?}"),
            })
            .collect::<Vec<_>>()
    };
    let expected = |start: u64, end: u64| {
        (start..=end)
            .filter(|id| *id != 1500)
            .map(|id| {
                let amount = i64::try_from(id).unwrap();
                (
                    id,
                    if (1000..=1200).contains(&id) {
                        -amount
                    } else {
                        amount
                    },
                )
            })
            .collect::<Vec<_>>()
    };
    // Straddling the updated range's start, inside it, over the delete, and
    // the whole table.
    for (start, end) in [
        (900, 1100),
        (1050, 1150),
        (1400, 1600),
        (1, 3000),
        (2900, 3500),
    ] {
        assert_eq!(
            amounts(start, end),
            expected(start, end.min(3000)),
            "{start}..={end}"
        );
    }
    assert!(amounts(3001, 4000).is_empty());
}

/// A unique-key segment the memtable overlaps is decoded directly with the
/// superseded rows masked by the key column and the memtable's live rows
/// added, once the key column is named; without the name it merges as
/// before. Both answer the same, including at block boundaries.
#[test]
#[allow(clippy::too_many_lines)]
fn a_memtable_overlap_is_masked_from_a_direct_decode() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "amount", DataType::Int64, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        block_rows: 1_000,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    let row = |id: u64, amount: i64, version: u64, deleted: bool| {
        StoredRow::new(
            key(id),
            vec![
                pintail_types::Value::UInt64(id),
                pintail_types::Value::Int64(amount),
            ],
            version,
            deleted,
        )
    };
    // Seventy blocks of a thousand rows, keys 2..=140000 step 2.
    table
        .ingest(
            (1..=70_000)
                .map(|n| row(n * 2, i64::try_from(n).unwrap(), 1, false))
                .collect(),
        )
        .unwrap();
    table.flush().unwrap();
    assert_eq!(table.manifest.segments.len(), 1);
    // Updates, deletes and inserts, several on block boundaries: 2000 is the
    // last key of block 0, 2002 the first of block 1, 2001 lies between
    // them, 140000 is the segment's last key.
    let mut model: std::collections::BTreeMap<u64, Option<i64>> = (1..=70_000_u64)
        .map(|n| (n * 2, Some(i64::try_from(n).unwrap())))
        .collect();
    let ops = [
        (6_000_u64, -1_i64, false),
        (2_000, 0, true),
        (2_002, -2, false),
        (2_001, -3, false),
        (140_000, -4, false),
        (140_001, -5, false),
        (300_000, -6, false),
        (14_000, 0, true),
        (14_001, -7, false),
    ];
    table
        .ingest(
            ops.iter()
                .map(|(id, amount, deleted)| row(*id, *amount, 2, *deleted))
                .collect(),
        )
        .unwrap();
    for (id, amount, deleted) in ops {
        model.insert(id, if deleted { None } else { Some(amount) });
    }
    let expected = model
        .iter()
        .filter_map(|(id, amount)| amount.map(|amount| (*id, amount)))
        .collect::<Vec<_>>();

    let snapshot = table.snapshot();
    let drain = |mut stream: ProjectedScanStream| {
        let mut rows = Vec::new();
        loop {
            let chunks = stream.next_column_chunks(3, usize::MAX).unwrap();
            if chunks.is_empty() {
                break;
            }
            for chunk in chunks {
                let mut columns = chunk
                    .into_decoded_columns()
                    .into_iter()
                    .map(DecodedColumn::into_values);
                let ids = columns.next().unwrap();
                let amounts = columns.next().unwrap();
                for (id, amount) in ids.into_iter().zip(amounts) {
                    match (id, amount) {
                        (pintail_types::Value::UInt64(id), pintail_types::Value::Int64(amount)) => {
                            rows.push((id, amount));
                        }
                        other => panic!("unexpected row {other:?}"),
                    }
                }
            }
        }
        assert!(
            rows.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "the stream stays in key order"
        );
        rows
    };
    let shape = |stream: &ProjectedScanStream| {
        stream
            .parts
            .iter()
            .map(|part| match part {
                super::scan::ScanPart::Overlay { .. } => "overlay",
                super::scan::ScanPart::Merge { .. } => "merge",
                super::scan::ScanPart::Direct { .. }
                | super::scan::ScanPart::DirectRange { .. } => "direct",
                super::scan::ScanPart::MemtableOnly { .. } => "memtable",
                super::scan::ScanPart::Layered { .. } => "layered",
            })
            .collect::<Vec<_>>()
    };

    let mut overlay = snapshot
        .scan_projected_range_stream(&key(0), &key(400_000), &[1, 2])
        .unwrap()
        .expect("streaming scan");
    overlay.enable_memtable_overlay(&[1]);
    assert_eq!(shape(&overlay), ["overlay", "memtable"]);
    assert_eq!(drain(overlay), expected);

    // The key column unnamed: the same part merges instead.
    let fallback = snapshot
        .scan_projected_range_stream(&key(0), &key(400_000), &[1, 2])
        .unwrap()
        .expect("streaming scan");
    assert_eq!(shape(&fallback), ["overlay", "memtable"]);
    assert_eq!(drain(fallback), expected);

    // A projection without the key column still masks by it.
    let mut amounts_only = snapshot
        .scan_projected_range_stream(&key(0), &key(400_000), &[2])
        .unwrap()
        .expect("streaming scan");
    amounts_only.enable_memtable_overlay(&[1]);
    let mut total = 0_i64;
    loop {
        let chunks = amounts_only.next_column_chunks(3, usize::MAX).unwrap();
        if chunks.is_empty() {
            break;
        }
        for chunk in chunks {
            for value in chunk.into_decoded_columns().remove(0).into_values() {
                let pintail_types::Value::Int64(amount) = value else {
                    panic!("unexpected {value:?}")
                };
                total += amount;
            }
        }
    }
    assert_eq!(
        total,
        expected.iter().map(|(_, amount)| amount).sum::<i64>()
    );

    // A memtable row older than the segment's newest version cannot be
    // masked in unseen: the segment merges again and the segment's version
    // wins, as the merge decides.
    table.ingest(vec![row(8_000, -99, 0, false)]).unwrap();
    let snapshot = table.snapshot();
    let mut stale = snapshot
        .scan_projected_range_stream(&key(0), &key(400_000), &[1, 2])
        .unwrap()
        .expect("streaming scan");
    stale.enable_memtable_overlay(&[1]);
    assert_eq!(shape(&stale), ["merge", "memtable"]);
    let rows = drain(stale);
    assert_eq!(rows, expected, "the stale row changes nothing");
}

/// An overlay segment reached after a memtable-only gap, and one reached
/// after a merge, is still masked, whichever API pulls the chunks.
#[test]
fn an_overlay_reached_after_another_part_is_still_masked() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "amount", DataType::Int64, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        block_rows: 1_000,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    let row = |id: u64, amount: i64, version: u64, deleted: bool| {
        StoredRow::new(
            key(id),
            vec![
                pintail_types::Value::UInt64(id),
                pintail_types::Value::Int64(amount),
            ],
            version,
            deleted,
        )
    };
    // One segment of 70,000 rows (enough for the streaming scan), keys
    // 10000..=79999 with one row per key.
    table
        .ingest((10_000..80_000).map(|id| row(id, 1, 1, false)).collect())
        .unwrap();
    table.flush().unwrap();
    // Memtable: inserts below the segment (a memtable-only gap comes first),
    // then updates and deletes inside it.
    table
        .ingest(vec![
            row(5, 7, 2, false),
            row(6, 7, 2, false),
            row(10_500, -1, 2, false),
            row(15_000, 0, 2, true),
        ])
        .unwrap();
    let snapshot = table.snapshot();
    // Two inserts of 7, one row deleted, one row changed from 1 to -1.
    let expected_total: i64 = 7 + 7 + (70_000 - 1) - 2;
    let expected_rows = 2 + 70_000 - 1;

    let sum_via = |single: bool| {
        let mut stream = snapshot
            .scan_projected_range_stream(&key(0), &key(1_000_000), &[1, 2])
            .unwrap()
            .expect("stream");
        stream.enable_memtable_overlay(&[1]);
        let (mut rows, mut total) = (0_usize, 0_i64);
        loop {
            let chunks = if single {
                stream
                    .next_column_chunk(usize::MAX)
                    .unwrap()
                    .into_iter()
                    .collect()
            } else {
                stream.next_column_chunks(4, usize::MAX).unwrap()
            };
            if chunks.is_empty() {
                break;
            }
            for chunk in chunks {
                let columns = chunk.into_decoded_columns();
                let amounts = columns.into_iter().nth(1).unwrap().into_values();
                for value in amounts {
                    let pintail_types::Value::Int64(amount) = value else {
                        panic!("unexpected {value:?}")
                    };
                    rows += 1;
                    total += amount;
                }
            }
        }
        (rows, total)
    };
    assert_eq!(
        sum_via(true),
        (expected_rows, expected_total),
        "single-chunk API"
    );
    assert_eq!(
        sum_via(false),
        (expected_rows, expected_total),
        "multi-chunk API"
    );
}

/// A two-part integer key is masked and interleaved part by part: updates,
/// a delete, an insert between two rows sharing a first part, and an insert
/// past the end all land in key order, and the stream answers as the merge
/// would.
#[test]
#[allow(clippy::too_many_lines)]
fn a_composite_integer_key_takes_the_overlay() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "user_id", DataType::Int64, false),
            Column::new(2, "harbor_id", DataType::Int64, false),
            Column::new(3, "progress", DataType::Int64, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        block_rows: 1_000,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |user: i64, harbor: i64| {
        PrimaryKey::new(vec![KeyPart::Int64(user), KeyPart::Int64(harbor)]).unwrap()
    };
    let row = |user: i64, harbor: i64, progress: i64, version: u64, deleted: bool| {
        StoredRow::new(
            key(user, harbor),
            vec![
                pintail_types::Value::Int64(user),
                pintail_types::Value::Int64(harbor),
                pintail_types::Value::Int64(progress),
            ],
            version,
            deleted,
        )
    };
    // 300 users x 240 harbors (even harbor ids), 72,000 rows.
    let mut rows = Vec::new();
    for user in 1..=300_i64 {
        for harbor in (2..=480_i64).step_by(2) {
            rows.push(row(user, harbor, user + harbor, 1, false));
        }
    }
    table.ingest(rows).unwrap();
    table.flush().unwrap();
    let mut model: std::collections::BTreeMap<(i64, i64), i64> = (1..=300_i64)
        .flat_map(|user| {
            (2..=480_i64)
                .step_by(2)
                .map(move |harbor| ((user, harbor), user + harbor))
        })
        .collect();
    let ops = [
        (7_i64, 10_i64, -1_i64, false), // update
        (7, 11, -2, false),             // insert between (7,10) and (7,12)
        (150, 2, 0, true),              // delete a user's first harbor
        (300, 480, -3, false),          // update the last row
        (300, 481, -4, false),          // insert past the last row
        (301, 2, -5, false),            // insert past the last user
    ];
    table
        .ingest(
            ops.iter()
                .map(|(user, harbor, progress, deleted)| {
                    row(*user, *harbor, *progress, 2, *deleted)
                })
                .collect(),
        )
        .unwrap();
    for (user, harbor, progress, deleted) in ops {
        if deleted {
            model.remove(&(user, harbor));
        } else {
            model.insert((user, harbor), progress);
        }
    }
    let expected = model
        .iter()
        .map(|((user, harbor), progress)| (*user, *harbor, *progress))
        .collect::<Vec<_>>();

    let snapshot = table.snapshot();
    let mut stream = snapshot
        .scan_projected_range_stream(&key(0, 0), &key(1_000, 0), &[1, 2, 3])
        .unwrap()
        .expect("stream");
    stream.enable_memtable_overlay(&[1, 2]);
    assert!(matches!(
        stream.parts.front(),
        Some(super::scan::ScanPart::Overlay { .. })
    ));
    let mut actual = Vec::new();
    loop {
        let chunks = stream.next_column_chunks(3, usize::MAX).unwrap();
        if chunks.is_empty() {
            break;
        }
        for chunk in chunks {
            let mut columns = chunk
                .into_decoded_columns()
                .into_iter()
                .map(DecodedColumn::into_values);
            let users = columns.next().unwrap();
            let harbors = columns.next().unwrap();
            let progress = columns.next().unwrap();
            for ((user, harbor), progress) in users.into_iter().zip(harbors).zip(progress) {
                match (user, harbor, progress) {
                    (
                        pintail_types::Value::Int64(user),
                        pintail_types::Value::Int64(harbor),
                        pintail_types::Value::Int64(progress),
                    ) => actual.push((user, harbor, progress)),
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
    }
    assert!(
        actual
            .windows(2)
            .all(|pair| (pair[0].0, pair[0].1) < (pair[1].0, pair[1].1)),
        "the stream stays in key order"
    );
    assert_eq!(actual, expected);
}
/// A live table's directory moves without closing the writer: the WAL and
/// lock handles follow, later writes and flushes land in the new place, a
/// snapshot taken after the move reads everything, and the old path is gone.
#[test]
fn a_table_directory_renames_under_a_live_writer() {
    let root = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    let old = root.path().join("table-old");
    let new = root.path().join("table-new");
    let mut table = TableStore::open(&old, schema, options).unwrap();
    let row = |id: u64| {
        StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
            vec![pintail_types::Value::UInt64(id)],
            id,
            false,
        )
    };
    table.ingest(vec![row(1), row(2)]).unwrap();
    table.flush().unwrap();
    table.ingest(vec![row(3)]).unwrap();

    table.rename_directory(&new).unwrap();
    assert!(!old.exists(), "the old directory is gone");
    assert_eq!(table.directory(), std::fs::canonicalize(&new).unwrap());

    table.ingest(vec![row(4)]).unwrap();
    table.flush().unwrap();
    let ids = table
        .snapshot()
        .scan()
        .unwrap()
        .into_iter()
        .map(|row| match row.values()[0] {
            pintail_types::Value::UInt64(id) => id,
            ref other => panic!("unexpected {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, [1, 2, 3, 4]);
    assert!(new.join("table.wal").exists());
    // A second writer cannot open the moved directory while this one lives.
    assert!(
        TableStore::open(
            &new,
            TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap(),
            options
        )
        .is_err(),
        "the writer lock followed the directory"
    );
    // Renaming onto an existing directory is refused and changes nothing.
    std::fs::create_dir_all(root.path().join("occupied")).unwrap();
    assert!(
        table
            .rename_directory(root.path().join("occupied"))
            .is_err()
    );
    assert_eq!(table.directory(), std::fs::canonicalize(&new).unwrap());
}

/// A range scan over part of one segment keeps its key bounds when the
/// segment does not fit the budget and is decoded in row slices instead.
#[test]
fn a_memory_bounded_range_scan_keeps_its_key_bounds() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "amount", DataType::Int64, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        block_rows: 1_000,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    table
        .ingest(
            (0..200_000)
                .map(|id| {
                    StoredRow::new(
                        key(id),
                        vec![
                            pintail_types::Value::UInt64(id),
                            pintail_types::Value::Int64(1),
                        ],
                        1,
                        false,
                    )
                })
                .collect(),
        )
        .unwrap();
    table.flush().unwrap();
    let snapshot = table.snapshot();
    let (low, high) = (50_000_u64, 59_999_u64);
    let mut exercised = 0;
    for (single, keyed) in [(true, false), (false, false), (true, true), (false, true)] {
        for limit in (10..=24).map(|shift| 1_usize << shift) {
            let mut stream = snapshot
                .scan_projected_range_stream(&key(low), &key(high), &[1, 2])
                .unwrap()
                .expect("stream");
            if keyed {
                stream.enable_memtable_overlay(&[1]);
            }
            let mut ids = Vec::new();
            let outcome = loop {
                let chunks = if single {
                    stream
                        .next_column_chunk(limit)
                        .map(|chunk| chunk.into_iter().collect::<Vec<_>>())
                } else {
                    stream.next_column_chunks(1, limit)
                };
                match chunks {
                    Ok(chunks) if chunks.is_empty() => break Ok(()),
                    Ok(chunks) => {
                        for chunk in chunks {
                            let columns = chunk.into_decoded_columns();
                            for value in columns.into_iter().next().unwrap().into_values() {
                                let pintail_types::Value::UInt64(id) = value else {
                                    panic!("unexpected {value:?}")
                                };
                                ids.push(id);
                            }
                        }
                    }
                    Err(error) => break Err(error),
                }
            };
            match outcome {
                Ok(()) => {
                    exercised += 1;
                    let outside = ids.iter().filter(|id| !(low..=high).contains(id)).count();
                    assert_eq!(
                        (outside, ids.len()),
                        (0, 10_000),
                        "single={single} keyed={keyed} limit={limit}: rows outside the range, or missing"
                    );
                }
                Err(StoreError::MemoryLimitExceeded { .. }) => {}
                Err(error) => panic!("single={single} limit={limit}: {error}"),
            }
        }
    }
    assert!(exercised > 0, "no budget answered at all");
}

/// A segment skipped on its statistics must not let an older memtable
/// version of one of its keys stand in for the version it holds.
#[test]
fn value_pruning_never_surfaces_an_older_memtable_version() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "amount", DataType::Int64, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    let row = |id: u64, amount: i64, version: u64| {
        StoredRow::new(
            key(id),
            vec![
                pintail_types::Value::UInt64(id),
                pintail_types::Value::Int64(amount),
            ],
            version,
            false,
        )
    };
    // The current version of key 5 (amount 10) is flushed; a replayed older
    // version (amount 1) then lands in the memtable.
    table
        .ingest((1..=70_000).map(|id| row(id, 10, 5)).collect())
        .unwrap();
    table.flush().unwrap();
    table.ingest(vec![row(5, 1, 3)]).unwrap();
    let snapshot = table.snapshot();
    let current = snapshot
        .scan_projected_range(&key(0), &key(100_000), &[1, 2])
        .unwrap()
        .into_rows()
        .into_iter()
        .map(ProjectedRow::into_values)
        .find(|values| values[0] == pintail_types::Value::UInt64(5))
        .expect("key 5");
    assert_eq!(
        current[1],
        pintail_types::Value::Int64(10),
        "the newest version wins"
    );
    // amount < 5: the segment's statistics (every amount is 10) prove it
    // fails, so it may be skipped - but key 5's answer is still amount 10.
    let bounds = [crate::segment::ColumnBounds {
        column_id: 2,
        domain: crate::segment::BoundDomain::Int,
        lower: None,
        upper: Some(4),
    }];
    // The stream declines a small merge; the bounded scan below serves it.
    let mut surfaced = Vec::new();
    let mut stream = snapshot
        .scan_projected_range_stream_pruned(&key(0), &key(100_000), &[1, 2], &bounds)
        .unwrap();
    while let Some(chunk) = stream
        .as_mut()
        .and_then(|stream| stream.next_column_chunk(usize::MAX).unwrap())
    {
        let mut columns = chunk.into_decoded_columns().into_iter();
        let ids = columns.next().unwrap().into_values();
        let amounts = columns.next().unwrap().into_values();
        surfaced.extend(ids.into_iter().zip(amounts));
    }
    assert!(
        surfaced
            .iter()
            .all(|(_, amount)| *amount != pintail_types::Value::Int64(1)),
        "a stale version surfaced: {surfaced:?}"
    );
    let bounded = snapshot
        .scan_projected_range_bounded_pruned(&key(0), &key(100_000), &[1, 2], usize::MAX, &bounds)
        .unwrap()
        .into_rows()
        .into_iter()
        .map(ProjectedRow::into_values)
        .filter(|values| values[1] == pintail_types::Value::Int64(1))
        .collect::<Vec<_>>();
    assert!(
        bounded.is_empty(),
        "the bounded scan surfaced a stale version: {bounded:?}"
    );
}

/// Two disjoint base segments under a flushed segment of scattered updates,
/// deletes and inserts, plus newer memtable rows, decode as layered bases:
/// each base column by column with the newer keys masked and their live rows
/// placed, the rows between bases served on their own. The answer is the
/// merge's, with the overlay key named or not, and a newer segment older than
/// a base keeps the merge.
#[test]
#[allow(clippy::too_many_lines)]
fn scattered_updates_layer_over_their_bases() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "amount", DataType::Int64, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        block_rows: 1_000,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    let row = |id: u64, amount: i64, version: u64, deleted: bool| {
        StoredRow::new(
            key(id),
            vec![
                pintail_types::Value::UInt64(id),
                pintail_types::Value::Int64(amount),
            ],
            version,
            deleted,
        )
    };
    let mut model: std::collections::BTreeMap<u64, Option<i64>> = std::collections::BTreeMap::new();
    // Bases: keys 2..=70000 and 70002..=140000, step 2.
    for (first, last, version) in [(1_u64, 35_000_u64, 1_u64), (35_001, 70_000, 2)] {
        table
            .ingest(
                (first..=last)
                    .map(|n| row(n * 2, i64::try_from(n).unwrap(), version, false))
                    .collect(),
            )
            .unwrap();
        table.flush().unwrap();
        for n in first..=last {
            model.insert(n * 2, Some(i64::try_from(n).unwrap()));
        }
    }
    // Every 97th key updated, every 1001st deleted, and rows inserted before
    // the first base, between the bases and after the last.
    let mut newer = Vec::new();
    for n in (1..=70_000_u64).step_by(97) {
        newer.push((n * 2, -i64::try_from(n).unwrap(), false));
    }
    for n in (5..=70_000_u64).step_by(1001) {
        newer.push((n * 2, 0, true));
    }
    newer.extend([(1, -1, false), (70_001, -2, false), (150_000, -3, false)]);
    newer.sort_by_key(|(id, _, _)| *id);
    newer.dedup_by_key(|(id, _, _)| *id);
    table
        .ingest(
            newer
                .iter()
                .map(|(id, amount, deleted)| row(*id, *amount, 3, *deleted))
                .collect(),
        )
        .unwrap();
    table.flush().unwrap();
    for (id, amount, deleted) in &newer {
        model.insert(*id, if *deleted { None } else { Some(*amount) });
    }
    assert_eq!(table.manifest.segments.len(), 3);
    // Newer still, in the memtable: one update over a flushed update, one
    // delete of a base row, one insert.
    let latest = [
        (2_u64, -100_i64, false),
        (4, 0, true),
        (70_003, -101, false),
    ];
    table
        .ingest(
            latest
                .iter()
                .map(|(id, amount, deleted)| row(*id, *amount, 4, *deleted))
                .collect(),
        )
        .unwrap();
    for (id, amount, deleted) in latest {
        model.insert(id, if deleted { None } else { Some(amount) });
    }
    let expected = model
        .iter()
        .filter_map(|(id, amount)| amount.map(|amount| (*id, amount)))
        .collect::<Vec<_>>();

    let drain = |mut stream: ProjectedScanStream| {
        let mut rows = Vec::new();
        loop {
            let chunks = stream.next_column_chunks(3, usize::MAX).unwrap();
            if chunks.is_empty() {
                break;
            }
            for chunk in chunks {
                let mut columns = chunk
                    .into_decoded_columns()
                    .into_iter()
                    .map(DecodedColumn::into_values);
                let ids = columns.next().unwrap();
                let amounts = columns.next().unwrap();
                for (id, amount) in ids.into_iter().zip(amounts) {
                    match (id, amount) {
                        (pintail_types::Value::UInt64(id), pintail_types::Value::Int64(amount)) => {
                            rows.push((id, amount));
                        }
                        other => panic!("unexpected row {other:?}"),
                    }
                }
            }
        }
        assert!(
            rows.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "the stream stays in key order"
        );
        rows
    };
    let layered = |stream: &ProjectedScanStream| {
        stream
            .parts
            .iter()
            .any(|part| matches!(part, super::scan::ScanPart::Layered { .. }))
    };

    let snapshot = table.snapshot();
    let mut stream = snapshot
        .scan_projected_range_stream(&key(0), &key(400_000), &[1, 2])
        .unwrap()
        .expect("streaming scan");
    stream.enable_memtable_overlay(&[1]);
    assert!(layered(&stream));
    assert_eq!(drain(stream), expected);

    // Unnamed key: the cluster merges and answers the same.
    let fallback = snapshot
        .scan_projected_range_stream(&key(0), &key(400_000), &[1, 2])
        .unwrap()
        .expect("streaming scan");
    assert_eq!(drain(fallback), expected);

    // A range inside the first base does not layer that base (it is not
    // wholly scanned) and still answers exactly.
    let mut partial = snapshot
        .scan_projected_range_stream(&key(1_000), &key(90_000), &[1, 2])
        .unwrap()
        .expect("streaming scan");
    partial.enable_memtable_overlay(&[1]);
    let within = expected
        .iter()
        .copied()
        .filter(|(id, _)| (1_000..=90_000).contains(id))
        .collect::<Vec<_>>();
    assert_eq!(drain(partial), within);

    // A replayed row older than the bases cannot win over them unseen: the
    // cluster merges, and the base's newer version stands.
    table.ingest(vec![row(8_000, -99, 0, false)]).unwrap();
    let snapshot = table.snapshot();
    let mut stale = snapshot
        .scan_projected_range_stream(&key(0), &key(400_000), &[1, 2])
        .unwrap()
        .expect("streaming scan");
    stale.enable_memtable_overlay(&[1]);
    assert!(!layered(&stale));
    assert_eq!(drain(stale), expected);
}

/// A two-column table whose snapshot copy lands in chunks of a thousand
/// keys, with the source modelled as a plain map beside it.
mod resumed_copy {
    use super::*;
    use pintail_types::Value;
    use std::ops::Bound;

    type Model = BTreeMap<u64, i64>;

    fn schema() -> TableSchema {
        TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "amount", DataType::Int64, false),
            ],
        )
        .unwrap()
    }

    fn options() -> StoreOptions {
        StoreOptions {
            background_compaction: false,
            ..StoreOptions::default()
        }
    }

    fn key(id: u64) -> PrimaryKey {
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap()
    }

    fn source() -> Model {
        (1..=3_000)
            .map(|id| (id, i64::try_from(id % 97).unwrap()))
            .collect()
    }

    /// One chunk as the copy reads it: the source rows in `(after, through]`.
    fn chunk(source: &Model, after: u64, through: u64) -> Vec<StoredRow> {
        source
            .range(after + 1..=through)
            .map(|(id, amount)| {
                StoredRow::new(
                    key(*id),
                    vec![Value::UInt64(*id), Value::Int64(*amount)],
                    0,
                    false,
                )
            })
            .collect()
    }

    fn covers(after: u64, through: Option<u64>) -> (Bound<PrimaryKey>, Bound<PrimaryKey>) {
        (
            if after == 0 {
                Bound::Unbounded
            } else {
                Bound::Excluded(key(after))
            },
            through.map_or(Bound::Unbounded, |through| Bound::Included(key(through))),
        )
    }

    fn visible(table: &TableStore) -> Model {
        table
            .snapshot()
            .scan()
            .unwrap()
            .into_iter()
            .map(|row| {
                let [Value::UInt64(id), Value::Int64(amount)] = row.values() else {
                    panic!("unexpected row shape {row:?}");
                };
                (*id, *amount)
            })
            .collect()
    }

    /// The first run copies two chunks and dies before its journal records
    /// the second; the source then deletes one row and changes another in
    /// that range. The resumed run re-reads the second chunk and the rest.
    fn changed(source: &Model) -> Model {
        let mut changed = source.clone();
        changed.remove(&1_500);
        changed.insert(1_600, -1);
        changed
    }

    #[test]
    fn a_resumed_chunk_retires_the_copy_an_interrupted_run_published() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        let first = source();
        table
            .bulk_ingest_snapshot_covering(chunk(&first, 0, 1_000), covers(0, Some(1_000)))
            .unwrap();
        table
            .bulk_ingest_snapshot_covering(chunk(&first, 1_000, 2_000), covers(1_000, Some(2_000)))
            .unwrap();
        let second = changed(&first);
        table
            .bulk_ingest_snapshot_covering(chunk(&second, 1_000, 2_000), covers(1_000, Some(2_000)))
            .unwrap();
        table
            .bulk_ingest_snapshot_covering(chunk(&second, 2_000, 3_000), covers(2_000, None))
            .unwrap();
        assert_eq!(visible(&table), second);
        assert_eq!(table.manifest.segments.len(), 3, "no chunk kept two copies");
        assert!(
            table.snapshot().sma_fold_state().is_some(),
            "the segments are key-disjoint again"
        );
    }

    #[test]
    fn a_copy_that_finds_the_source_shorter_retires_the_old_tail() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        let first = source();
        for (after, through) in [(0, 1_000), (1_000, 2_000), (2_000, 3_000)] {
            table
                .bulk_ingest_snapshot_covering(
                    chunk(&first, after, through),
                    covers(after, Some(through)),
                )
                .unwrap();
        }
        // The source lost its last thousand rows before the resumed run
        // re-read the second chunk; the page after it comes back empty.
        let shorter = first
            .range(..=2_000)
            .map(|(k, v)| (*k, *v))
            .collect::<Model>();
        table
            .bulk_ingest_snapshot_covering(
                chunk(&shorter, 1_000, 2_000),
                covers(1_000, Some(2_000)),
            )
            .unwrap();
        table
            .bulk_ingest_snapshot_covering(Vec::new(), covers(2_000, None))
            .unwrap();
        assert_eq!(visible(&table), shorter);
        assert_eq!(table.manifest.segments.len(), 2);
    }

    /// The defect as it stood: a resumed chunk published beside its first
    /// copy. Merge-on-read resolves keys both copies hold to the later one,
    /// but a row the source deleted between the runs survives in the older
    /// copy - a row the source does not have, which no later change event
    /// removes because the delete predates the copy.
    #[test]
    fn a_republished_chunk_without_its_range_keeps_a_deleted_row() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        let first = source();
        table.bulk_ingest_snapshot(chunk(&first, 0, 2_000)).unwrap();
        let second = changed(&first);
        table
            .bulk_ingest_snapshot(chunk(&second, 0, 2_000))
            .unwrap();
        let seen = visible(&table);
        assert_eq!(seen.get(&1_600), Some(&-1), "ties go to the later copy");
        assert_eq!(
            seen.get(&1_500),
            first.get(&1_500),
            "the stale row survives"
        );
        assert!(table.snapshot().sma_fold_state().is_none());
    }

    /// A chunk re-read from an unchanged source is byte-identical to its
    /// first copy, and replaces it whatever the key type.
    #[test]
    fn an_identical_republished_chunk_replaces_its_first_copy() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        let first = source();
        table.bulk_ingest_snapshot(chunk(&first, 0, 1_000)).unwrap();
        table
            .bulk_ingest_snapshot(chunk(&first, 1_000, 2_000))
            .unwrap();
        table
            .bulk_ingest_snapshot(chunk(&first, 1_000, 2_000))
            .unwrap();
        assert_eq!(table.manifest.segments.len(), 2);
        assert_eq!(visible(&table), chunk_model(&first, 2_000));
    }

    fn chunk_model(source: &Model, through: u64) -> Model {
        source.range(..=through).map(|(k, v)| (*k, *v)).collect()
    }

    /// A data directory written before the fix holds identical segment
    /// pairs in its manifest. The next writer open drops the earlier file of
    /// each pair; the answer is unchanged and the segments are disjoint.
    #[test]
    fn identical_segment_pairs_left_by_earlier_copies_collapse_on_open() {
        let directory = tempfile::tempdir().unwrap();
        let first = source();
        {
            let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
            for (after, through) in [(0, 1_000), (1_000, 2_000), (2_000, 3_000)] {
                table
                    .bulk_ingest_snapshot(chunk(&first, after, through))
                    .unwrap();
            }
            // Republish copies of the last two segments the way the old
            // resumed copy did: same bytes, newer files, both live.
            let mut manifest = table.manifest.as_ref().clone();
            for original in &table.manifest.segments[1..] {
                let id = manifest.next_segment_id;
                let file_name = format!("segment-{id:020}.ptseg");
                std::fs::copy(
                    directory.path().join(&original.file_name),
                    directory.path().join(&file_name),
                )
                .unwrap();
                manifest
                    .segments
                    .push(original.republished_as(id, file_name));
                manifest.next_segment_id += 1;
            }
            manifest.generation += 1;
            manifest.epoch += 1;
            let manifest = Arc::new(manifest);
            manifest::publish(directory.path(), &manifest).unwrap();
            table.manifest = manifest;
            assert_eq!(visible(&table), first, "the duplicates change no answer");
            assert!(table.snapshot().sma_fold_state().is_none());
        }
        let reopened = TableStore::open(directory.path(), schema(), options()).unwrap();
        assert_eq!(reopened.manifest.segments.len(), 3);
        assert_eq!(visible(&reopened), first);
        assert!(reopened.snapshot().sma_fold_state().is_some());
        let files = std::fs::read_dir(directory.path())
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "ptseg")
            })
            .count();
        assert_eq!(files, 3, "the dropped copies are swept from disk");
    }
}

fn wide_schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "body", DataType::Utf8, false),
        ],
    )
    .unwrap()
}

fn wide_row(id: u64, body: &str, version: u64, deleted: bool) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
        vec![
            pintail_types::Value::UInt64(id),
            pintail_types::Value::Utf8(body.into()),
        ],
        version,
        deleted,
    )
}

fn segment_files(directory: &Path) -> usize {
    std::fs::read_dir(directory)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|extension| extension == "ptseg")
        })
        .count()
}

/// One batch whose log record would pass the replay limit, and a process
/// that dies before any flush. The record used to be written and then
/// refused as corrupt by the next open, which made the table unopenable.
#[test]
fn a_batch_past_the_log_record_limit_survives_a_death_before_any_flush() {
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        // Nothing here flushes by size: the batch must be recoverable from
        // what the ingest itself made durable.
        memtable_bytes: usize::MAX,
        background_compaction: false,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), wide_schema(), options).unwrap();
    table
        .ingest_cdc(vec![wide_row(1_000, "before", 1, false)])
        .unwrap();
    let body = "x".repeat(1 << 20);
    let rows = (1..=140_u64)
        .map(|id| wide_row(id, &body, 2 + id, false))
        .collect::<Vec<_>>();
    assert!(
        rows.iter().map(StoredRow::estimated_bytes).sum::<usize>() > crate::wal::MAX_RECORD_LENGTH
    );
    table.ingest_cdc(rows).unwrap();
    assert_eq!(table.snapshot().scan().unwrap().len(), 141);
    // No flush, no checkpoint: the handle goes as it would under SIGKILL.
    drop(table);

    let reopened = TableStore::open(directory.path(), wide_schema(), options).unwrap();
    assert_eq!(reopened.snapshot().scan().unwrap().len(), 141);
    let log = std::fs::metadata(directory.path().join(WAL_FILE))
        .unwrap()
        .len();
    assert!(
        log < 1 << 20,
        "the oversized batch went through the log: {log} bytes"
    );
}

/// Staged pieces are invisible until published, vanish with the process
/// that staged them, and are not published twice when a transaction whose
/// publication survived a crash is replayed.
#[test]
fn staged_rows_are_all_or_nothing_and_a_replay_adds_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        background_compaction: false,
        compaction_fan_in: 64,
        ..StoreOptions::default()
    };
    let transaction = || {
        let mut rows = (1..=50_u64)
            .map(|id| wide_row(id, "staged", 10 + id, false))
            .collect::<Vec<_>>();
        // The transaction rewrites one of its own rows and deletes another.
        rows.push(wide_row(7, "rewritten", 70, false));
        rows.push(wide_row(9, "", 71, true));
        rows
    };
    let mut table = TableStore::open(directory.path(), wide_schema(), options).unwrap();
    table
        .ingest_cdc(vec![wide_row(9, "older", 1, false)])
        .unwrap();
    let (first, second) = {
        let mut rows = transaction();
        let second = rows.split_off(20);
        (rows, second)
    };
    table.stage_cdc(first.clone()).unwrap();
    assert!(table.has_staged());
    assert_eq!(
        table.snapshot().scan().unwrap().len(),
        1,
        "a staged piece is visible before its publication"
    );
    assert_eq!(
        table.applied_version(),
        1,
        "a staged piece counted as applied before its publication"
    );
    // The process dies between two pieces of the transaction.
    drop(table);

    let mut table = TableStore::open(directory.path(), wide_schema(), options).unwrap();
    assert!(!table.has_staged());
    assert_eq!(table.snapshot().scan().unwrap().len(), 1);
    assert_eq!(
        table.applied_version(),
        1,
        "the replay of the transaction would be dropped as already applied"
    );
    assert_eq!(
        segment_files(directory.path()),
        1,
        "the open left an unpublished piece behind"
    );

    table.stage_cdc(first.clone()).unwrap();
    assert_eq!(table.applied_version(), 1);
    table.stage_cdc(second.clone()).unwrap();
    assert_eq!(table.publish_staged().unwrap(), 2);
    assert_eq!(table.applied_version(), 71);
    let visible = table.snapshot().scan().unwrap();
    assert_eq!(visible.len(), 49, "fifty rows, one of them deleted");
    assert!(
        visible
            .iter()
            .any(|row| { row.values()[1] == pintail_types::Value::Utf8("rewritten".into()) })
    );
    let published = segment_files(directory.path());
    drop(table);

    // The crash came after the publication and before the checkpoint: the
    // stream replays the same transaction, in the same pieces.
    let mut table = TableStore::open(directory.path(), wide_schema(), options).unwrap();
    assert_eq!(table.applied_version(), 71);
    table.stage_cdc(first).unwrap();
    table.stage_cdc(second).unwrap();
    assert!(!table.has_staged(), "a replayed piece was staged again");
    assert_eq!(table.publish_staged().unwrap(), 0);
    assert_eq!(table.snapshot().scan().unwrap().len(), 49);
    assert_eq!(segment_files(directory.path()), published);
}

/// A lookup of one key reads the one block that can hold it, and reads it
/// once: the lookups that land in a block after the first decode nothing.
/// What they answer is what the store holds for the key at that moment -
/// through a row still in the memtable, a delete, and a later segment that
/// rewrites a key inside a block already held.
#[test]
#[allow(clippy::too_many_lines)]
fn a_key_lookup_decodes_a_block_once_and_answers_from_the_newest_version() {
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "amount", DataType::Int64, true),
            Column::new(3, "label", DataType::Utf8, true),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        block_rows: 64,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    let row = |id: u64, amount: i64, version: u64, deleted: bool| {
        StoredRow::new(
            key(id),
            vec![
                pintail_types::Value::UInt64(id),
                if id.is_multiple_of(5) {
                    pintail_types::Value::Null
                } else {
                    pintail_types::Value::Int64(amount)
                },
                pintail_types::Value::Utf8(format!("label-{amount}")),
            ],
            version,
            deleted,
        )
    };
    // Sixteen blocks of sixty-four rows, keys 1..=1024.
    table
        .ingest(
            (1..=1024)
                .map(|id| row(id, i64::try_from(id).unwrap(), 1, false))
                .collect(),
        )
        .unwrap();
    table.flush().unwrap();
    assert_eq!(table.manifest.segments.len(), 1);

    // The rows a lookup of `id` returns, and what it decoded to find them.
    let lookup = |snapshot: &TableSnapshot, id: u64| {
        let mut stream = snapshot
            .scan_projected_range_stream_unbuffered(&key(id), &key(id), &[1, 2, 3], &[])
            .unwrap();
        stream.enable_memtable_overlay(&[1]);
        let mut rows = Vec::new();
        let mut stats = ScanStats::default();
        loop {
            let chunks = stream.next_column_chunks(1, usize::MAX).unwrap();
            if chunks.is_empty() {
                break;
            }
            for chunk in chunks {
                stats.add(chunk.stats());
                let mut columns = chunk
                    .into_decoded_columns()
                    .into_iter()
                    .map(DecodedColumn::into_values)
                    .collect::<Vec<_>>();
                let labels = columns.pop().unwrap();
                let amounts = columns.pop().unwrap();
                let ids = columns.pop().unwrap();
                rows.extend(
                    ids.into_iter()
                        .zip(amounts)
                        .zip(labels)
                        .map(|((id, amount), label)| vec![id, amount, label]),
                );
            }
        }
        // The lookup answers what reading the key through every layer does.
        let held = snapshot
            .get(&key(id))
            .unwrap()
            .map(|row| row.values().to_vec())
            .into_iter()
            .collect::<Vec<_>>();
        assert_eq!(rows, held, "key {id}");
        (rows, stats)
    };
    let amount_of = |rows: &[Vec<pintail_types::Value>]| rows.first().map(|row| row[1].clone());

    let snapshot = table.snapshot();
    // The first lookup in a block decodes that block of each column, the
    // key's column once although it is both searched and returned.
    let (rows, stats) = lookup(&snapshot, 42);
    assert_eq!(rows.len(), 1);
    assert_eq!(amount_of(&rows), Some(pintail_types::Value::Int64(42)));
    assert_eq!(
        stats.blocks_decoded(),
        3,
        "one block of each of three columns"
    );
    assert_eq!((stats.blocks_read(), stats.blocks_pruned()), (1, 15));
    // Every later lookup in that block decodes nothing - not the key
    // looked up before, not its neighbours, not the block's first and
    // last keys, not a row holding a null.
    for id in [42, 43, 1, 64, 45] {
        let (rows, stats) = lookup(&snapshot, id);
        assert_eq!(rows.len(), 1, "key {id}");
        assert_eq!(
            stats.blocks_decoded(),
            0,
            "key {id} is in a block already held"
        );
        assert_eq!(stats.bytes_decompressed(), 0, "key {id}");
        assert_eq!(
            stats.values_decoded(),
            3,
            "key {id}: one value of each column"
        );
    }
    assert_eq!(
        amount_of(&lookup(&snapshot, 45).0),
        Some(pintail_types::Value::Null)
    );
    // Another block is decoded when a lookup first lands in it, and only
    // that block.
    let (_, stats) = lookup(&snapshot, 65);
    assert_eq!(stats.blocks_decoded(), 3);
    assert_eq!(lookup(&snapshot, 100).1.blocks_decoded(), 0);
    // Keys outside what the segment holds find nothing.
    for id in [0, 1025, 5000] {
        assert!(lookup(&snapshot, id).0.is_empty(), "key {id}");
    }

    // Rows still in the memtable: a newer version of a key in a held
    // block, a delete of another, and a key the segment never had.
    table
        .ingest(vec![
            row(43, -43, 2, false),
            row(44, 0, 2, true),
            row(2000, -2000, 2, false),
        ])
        .unwrap();
    let snapshot = table.snapshot();
    assert_eq!(
        amount_of(&lookup(&snapshot, 43).0),
        Some(pintail_types::Value::Int64(-43))
    );
    assert!(
        lookup(&snapshot, 44).0.is_empty(),
        "deleted in the memtable"
    );
    assert_eq!(lookup(&snapshot, 2000).0.len(), 1);
    let (rows, stats) = lookup(&snapshot, 42);
    assert_eq!(amount_of(&rows), Some(pintail_types::Value::Int64(42)));
    assert_eq!(
        stats.blocks_decoded(),
        0,
        "its neighbours changed; it did not"
    );

    // The same changes as a later segment, plus one more: the block held
    // for keys 1..=64 of the first segment no longer says what keys 43, 44
    // and 46 are.
    table.flush().unwrap();
    table
        .ingest(vec![row(46, -46, 3, false), row(47, 0, 3, true)])
        .unwrap();
    table.flush().unwrap();
    assert_eq!(table.manifest.segments.len(), 3);
    let snapshot = table.snapshot();
    for (id, amount) in [(43, Some(-43)), (44, None), (46, Some(-46)), (47, None)] {
        assert_eq!(
            amount_of(&lookup(&snapshot, id).0),
            amount.map(pintail_types::Value::Int64),
            "key {id} was rewritten by a later segment"
        );
    }
    assert_eq!(
        amount_of(&lookup(&snapshot, 42).0),
        Some(pintail_types::Value::Int64(42))
    );

    // Compaction replaces the segments with one new file; nothing held for
    // the old ones answers for it.
    table.compact().unwrap();
    let snapshot = table.snapshot();
    for (id, amount) in [
        (42, Some(42)),
        (43, Some(-43)),
        (44, None),
        (46, Some(-46)),
        (47, None),
        (48, Some(48)),
    ] {
        assert_eq!(
            amount_of(&lookup(&snapshot, id).0),
            amount.map(pintail_types::Value::Int64),
            "key {id} after compaction"
        );
    }
}

/// A table directory written partly by an earlier build: version 6 segments
/// beside version 7 ones, read together, merged together, recopied, and
/// reopened after a version 7 write that died.
mod mixed_segment_versions {
    use super::*;
    use pintail_types::Value;
    use std::ops::Bound;

    fn schema() -> TableSchema {
        TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "state", DataType::Utf8, true),
                Column::new(3, "amount", DataType::Int64, false),
            ],
        )
        .unwrap()
    }

    fn options() -> StoreOptions {
        StoreOptions {
            background_compaction: false,
            block_rows: 256,
            compaction_fan_in: 2,
            ..StoreOptions::default()
        }
    }

    fn key(id: u64) -> PrimaryKey {
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap()
    }

    fn row(id: u64, generation: u64, version: u64) -> StoredRow {
        StoredRow::new(
            key(id),
            vec![
                Value::UInt64(id),
                if id.is_multiple_of(9) && generation == 0 {
                    Value::Null
                } else {
                    Value::Utf8(["open", "held", "done"][((id + generation) % 3) as usize].into())
                },
                Value::Int64(i64::try_from(id * 31 + generation).unwrap()),
            ],
            version,
            false,
        )
    }

    fn visible(table: &TableStore) -> Vec<StoredRow> {
        table.snapshot().scan().unwrap()
    }

    /// The format version byte of every segment file, sorted.
    fn versions(directory: &Path) -> Vec<u8> {
        let mut versions = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "ptseg")
            })
            .map(|path| std::fs::read(path).unwrap()[5])
            .collect::<Vec<_>>();
        versions.sort_unstable();
        versions
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn old_and_new_segments_read_merge_recopy_and_recover_together() {
        let current = segment::CURRENT_FORMAT_VERSION;
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        // The earlier build's two flushes, the second over part of the first.
        segment::write_format_version_for_test(6);
        table
            .ingest((1..=2_000).map(|id| row(id, 0, 1)).collect())
            .unwrap();
        table.flush().unwrap();
        table
            .ingest((1_500..=2_500).map(|id| row(id, 1, 2)).collect())
            .unwrap();
        table.flush().unwrap();
        segment::write_format_version_for_test(current);
        assert_eq!(versions(directory.path()), vec![6, 6]);
        // This build's flush, over part of both.
        table
            .ingest((1_900..=3_000).map(|id| row(id, 2, 3)).collect())
            .unwrap();
        table.flush().unwrap();
        assert_eq!(versions(directory.path()), vec![6, 6, current]);
        let generation = |id: u64| match id {
            1_900.. => 2,
            1_500.. => 1,
            _ => 0,
        };
        let expected = |ids: std::ops::RangeInclusive<u64>| {
            ids.map(|id| {
                let generation = generation(id);
                row(id, generation, generation + 1)
            })
            .collect::<Vec<_>>()
        };
        assert_eq!(visible(&table), expected(1..=3_000), "mixed read");

        // A reader that opens the mixed directory sees the same rows.
        drop(table);
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        assert_eq!(visible(&table), expected(1..=3_000), "mixed reopen");

        // Merging old and new inputs writes the current version.
        while table.compact().unwrap().input_segments() > 0 {}
        table.reclaim_obsolete_segments().unwrap();
        assert_eq!(visible(&table), expected(1..=3_000), "merged");
        assert!(
            versions(directory.path()).contains(&current),
            "a merge of old and new segments wrote {:?}",
            versions(directory.path())
        );

        // A recopy beside whatever the merge left.
        let mut copied =
            TableStore::open(tempfile::tempdir().unwrap().keep(), schema(), options()).unwrap();
        segment::write_format_version_for_test(6);
        copied
            .bulk_ingest_snapshot_covering(
                (1..=1_000).map(|id| row(id, 0, 0)).collect(),
                (Bound::Unbounded, Bound::Included(key(1_000))),
            )
            .unwrap();
        copied
            .bulk_ingest_snapshot_covering(
                (1_001..=2_000).map(|id| row(id, 0, 0)).collect(),
                (Bound::Excluded(key(1_000)), Bound::Unbounded),
            )
            .unwrap();
        segment::write_format_version_for_test(current);
        copied
            .bulk_ingest_snapshot_covering(
                (1_001..=2_000).map(|id| row(id, 4, 0)).collect(),
                (Bound::Excluded(key(1_000)), Bound::Unbounded),
            )
            .unwrap();
        let recopied = (1..=2_000)
            .map(|id| row(id, if id > 1_000 { 4 } else { 0 }, 0))
            .collect::<Vec<_>>();
        assert_eq!(visible(&copied), recopied, "recopy over an old chunk");

        // A write of a current-version segment that died: half a temporary
        // file, and a whole-looking file the manifest never named.
        let directory = directory.path();
        let newest = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "ptseg")
            })
            .find(|path| std::fs::read(path).unwrap()[5] == current)
            .unwrap();
        let bytes = std::fs::read(&newest).unwrap();
        drop(table);
        std::fs::write(
            directory.join(".segment-00000000000000000901.ptseg.tmp"),
            &bytes[..bytes.len() / 2],
        )
        .unwrap();
        std::fs::write(
            directory.join("segment-00000000000000000902.ptseg"),
            &bytes[..bytes.len() - 5],
        )
        .unwrap();
        let reopened = TableStore::open(directory, schema(), options()).unwrap();
        assert_eq!(
            visible(&reopened),
            expected(1..=3_000),
            "after the dead write"
        );
        assert!(
            !directory
                .join("segment-00000000000000000902.ptseg")
                .exists()
        );
    }

    /// Writes four disjoint segments of 1,000 rows each, the first three in
    /// format 6 as an earlier build would have, the last in the current one.
    /// Disjoint and free of deletes, so no merge has anything to do.
    fn settled_table_from_an_earlier_build(directory: &Path) -> TableStore {
        let mut table = TableStore::open(directory, schema(), options()).unwrap();
        segment::write_format_version_for_test(6);
        for chunk in 0..3_u64 {
            table
                .ingest(
                    (chunk * 1_000 + 1..=chunk * 1_000 + 1_000)
                        .map(|id| row(id, 0, 1))
                        .collect(),
                )
                .unwrap();
            table.flush().unwrap();
        }
        segment::write_format_version_for_test(segment::CURRENT_FORMAT_VERSION);
        table
            .ingest((3_001..=4_000).map(|id| row(id, 0, 1)).collect())
            .unwrap();
        table.flush().unwrap();
        table
    }

    fn formats(pairs: &[(u8, usize)]) -> BTreeMap<u8, usize> {
        pairs
            .iter()
            .copied()
            .filter(|(_, count)| *count > 0)
            .collect()
    }

    fn old_segments(table: &TableStore) -> usize {
        table
            .segment_formats()
            .unwrap()
            .iter()
            .filter(|(version, _)| **version < segment::CURRENT_FORMAT_VERSION)
            .map(|(_, count)| *count)
            .sum()
    }

    /// Runs upgrades one after another until none starts; answers how many
    /// segments they rewrote.
    fn upgrade_everything(table: &mut TableStore) -> usize {
        let before = old_segments(table);
        let mut upgrades = 0;
        while table.start_segment_upgrade().unwrap() {
            table.settle_background_merge();
            table.reclaim_obsolete_segments().unwrap();
            upgrades += 1;
            assert!(upgrades < 100, "the upgrade never came to rest");
        }
        before - old_segments(table)
    }

    #[test]
    fn old_format_segments_are_rewritten_into_the_current_one_with_the_same_answers() {
        let current = segment::CURRENT_FORMAT_VERSION;
        let directory = tempfile::tempdir().unwrap();
        let mut table = settled_table_from_an_earlier_build(directory.path());
        let before = visible(&table);
        assert_eq!(before.len(), 4_000);
        assert_eq!(
            table.segment_formats().unwrap(),
            formats(&[(6, 3), (current, 1)])
        );
        assert_eq!(
            segment_formats_at_rest(directory.path()).unwrap(),
            formats(&[(6, 3), (current, 1)])
        );
        let order = table
            .manifest
            .segments
            .iter()
            .map(|meta| meta.min_key.clone())
            .collect::<Vec<_>>();
        let upgraded_before = crate::maintenance::maintenance_status().segments_upgraded;

        assert_eq!(upgrade_everything(&mut table), 3);
        assert!(
            crate::maintenance::maintenance_status().segments_upgraded >= upgraded_before + 3,
            "every upgrade is counted"
        );
        assert_eq!(table.segment_formats().unwrap(), formats(&[(current, 4)]));
        assert_eq!(
            versions(directory.path()),
            vec![current; 4],
            "old files reclaimed"
        );
        assert_eq!(visible(&table), before, "same rows after the upgrade");
        // Each rewrite took its input's place in the manifest.
        assert_eq!(
            table
                .manifest
                .segments
                .iter()
                .map(|meta| meta.min_key.clone())
                .collect::<Vec<_>>(),
            order
        );
        drop(table);
        let reopened = TableStore::open(directory.path(), schema(), options()).unwrap();
        assert_eq!(visible(&reopened), before, "same rows after a reopen");
        assert_eq!(
            segment_formats_at_rest(directory.path()).unwrap(),
            formats(&[(current, 4)])
        );
    }

    #[test]
    fn an_upgrade_keeps_a_cold_segment_zstd_compressed() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        segment::write_format_version_for_test(6);
        table
            .ingest((1..=2_000).map(|id| row(id, 0, 1)).collect())
            .unwrap();
        table.flush().unwrap();
        table
            .ingest((1_000..=2_500).map(|id| row(id, 1, 2)).collect())
            .unwrap();
        table.flush().unwrap();
        // A merge of the whole table: the coldest tier.
        assert_eq!(table.compact().unwrap().input_segments(), 2);
        table.reclaim_obsolete_segments().unwrap();
        segment::write_format_version_for_test(segment::CURRENT_FORMAT_VERSION);
        let path = |table: &TableStore| table.directory.join(&table.manifest.segments[0].file_name);
        let old = segment::written_as(&path(&table)).unwrap();
        assert_eq!((old.version, old.zstd), (6, true));
        let before = visible(&table);
        assert_eq!(upgrade_everything(&mut table), 1);
        let new = segment::written_as(&path(&table)).unwrap();
        assert_eq!(
            (new.version, new.zstd),
            (segment::CURRENT_FORMAT_VERSION, true)
        );
        assert_eq!(visible(&table), before);
    }

    /// A damaged segment of an older format cannot be upgraded, and is tried
    /// again whenever a stream has nothing else to do. That must not keep the
    /// merges of the sound ones waiting: tried again before the wait is over,
    /// it would do so for good.
    #[test]
    fn an_upgrade_that_fails_keeps_no_merge_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = settled_table_from_an_earlier_build(directory.path());
        let damaged = directory.path().join(&table.manifest.segments[0].file_name);
        let mut bytes = std::fs::read(&damaged).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xFF;
        std::fs::write(&damaged, bytes).unwrap();
        for _ in 0..4 {
            assert!(table.start_segment_upgrade().unwrap());
            table.settle_background_merge();
            assert!(table.last_background_error.take().is_some(), "it failed");
        }
        assert_eq!(old_segments(&table), 3);
        // Changes over the sound segment are folded at once.
        let changes = (3_001..=3_500).map(|id| row(id, 1, 2)).collect();
        table.ingest(changes).unwrap();
        table.flush().unwrap();
        assert_eq!(table.compact().unwrap().input_segments(), 2);
    }

    #[test]
    fn a_merge_the_planner_wants_comes_before_an_upgrade() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        segment::write_format_version_for_test(6);
        table
            .ingest((1..=2_000).map(|id| row(id, 0, 1)).collect())
            .unwrap();
        table.flush().unwrap();
        table
            .ingest((1_500..=2_500).map(|id| row(id, 1, 2)).collect())
            .unwrap();
        table.flush().unwrap();
        segment::write_format_version_for_test(segment::CURRENT_FORMAT_VERSION);
        // Two overlapping old segments: the merge rewrites both anyway.
        assert!(table.compaction_plan().unwrap().is_some());
        assert!(!table.start_segment_upgrade().unwrap());
        assert!(table.background.is_none(), "nothing was started");
        assert_eq!(table.compact().unwrap().input_segments(), 2);
        table.reclaim_obsolete_segments().unwrap();
        assert_eq!(
            table.segment_formats().unwrap(),
            formats(&[(segment::CURRENT_FORMAT_VERSION, 1)])
        );
        assert!(!table.start_segment_upgrade().unwrap(), "nothing is old");
    }

    #[test]
    fn a_sweep_pass_starts_its_limit_of_upgrades_and_passes_over_current_tables() {
        let directories = [(); 3].map(|()| tempfile::tempdir().unwrap());
        // The first table has nothing old; the other two are settled tables
        // an earlier build wrote.
        let mut current = TableStore::open(directories[0].path(), schema(), options()).unwrap();
        current
            .ingest((1..=1_000).map(|id| row(id, 0, 1)).collect())
            .unwrap();
        current.flush().unwrap();
        let mut older = settled_table_from_an_earlier_build(directories[1].path());
        let mut oldest = settled_table_from_an_earlier_build(directories[2].path());
        let expected = visible(&older);

        let mut failures = 0;
        let started = TableStore::start_segment_upgrades(
            [&mut current, &mut older, &mut oldest],
            1,
            |_, _| failures += 1,
        );
        assert_eq!((started, failures), (1, 0));
        assert!(current.background.is_none(), "nothing in it is old");
        assert!(
            older.background.is_some(),
            "the first table with old segments"
        );
        assert!(oldest.background.is_none(), "one pass starts its limit");
        older.settle_background_merge();
        older.reclaim_obsolete_segments().unwrap();
        assert_eq!(old_segments(&older), 0);
        assert_eq!(visible(&older), expected);

        // The next pass reaches the table the first one left.
        let started = TableStore::start_segment_upgrades(
            [&mut current, &mut older, &mut oldest],
            1,
            |_, _| failures += 1,
        );
        assert_eq!((started, failures), (1, 0));
        oldest.settle_background_merge();
        oldest.reclaim_obsolete_segments().unwrap();
        assert_eq!(old_segments(&oldest), 0);
        assert_eq!(visible(&oldest), expected);
        assert_eq!(
            TableStore::start_segment_upgrades(
                [&mut current, &mut older, &mut oldest],
                1,
                |_, _| failures += 1,
            ),
            0,
            "nothing is old"
        );
    }

    /// An upgrade can outlive the cycle that started it. The next cycles start
    /// none beside it, or slow ones would add up to one for every table.
    #[test]
    fn a_sweep_pass_counts_the_upgrades_still_running() {
        let directories = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let [mut older, mut oldest] =
            [0, 1].map(|n| settled_table_from_an_earlier_build(directories[n].path()));
        let slots = (0..crate::maintenance::merge_threads())
            .map(|_| {
                let mut ticket = crate::maintenance::MergeTicket::queue(0, false);
                assert!(ticket.admit(&std::sync::atomic::AtomicBool::new(false)));
                ticket
            })
            .collect::<Vec<_>>();
        let mut pass =
            || TableStore::start_segment_upgrades([&mut older, &mut oldest], 1, |_, _| {});
        assert_eq!([pass(), pass(), pass()], [1, 0, 0]);
        drop(slots);
        while pass() == 0 {
            std::thread::yield_now();
        }
        oldest.settle_background_merge();
        assert_eq!([&older, &oldest].map(old_segments), [0, 0]);
    }

    #[test]
    fn readers_keep_a_consistent_snapshot_while_an_upgrade_runs_and_publishes() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = settled_table_from_an_earlier_build(directory.path());
        let expected = visible(&table);
        let held = table.snapshot();
        let old_files = table
            .manifest
            .segments
            .iter()
            .map(|meta| directory.path().join(&meta.file_name))
            .collect::<Vec<_>>();

        // Readers that open the table from its files, over and over, while
        // the upgrades run and publish.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers = (0..2)
            .map(|_| {
                let stop = Arc::clone(&stop);
                let directory = directory.path().to_path_buf();
                let expected = expected.clone();
                std::thread::spawn(move || {
                    let mut reads = 0_usize;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) || reads == 0 {
                        let reader = TableSnapshot::open(&directory, schema()).unwrap();
                        assert_eq!(reader.scan().unwrap(), expected, "a read mid-upgrade");
                        reads += 1;
                    }
                    reads
                })
            })
            .collect::<Vec<_>>();
        let mut upgrades = 0;
        while table.start_segment_upgrade().unwrap() {
            table.settle_background_merge();
            assert_eq!(
                table.reclaim_obsolete_segments().unwrap(),
                0,
                "the held snapshot still reads the old files"
            );
            upgrades += 1;
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for reader in readers {
            assert!(reader.join().unwrap() > 0);
        }
        assert_eq!(upgrades, 1, "the three small segments are one group");
        assert_eq!(held.scan().unwrap(), expected, "the held snapshot");
        assert!(old_files.iter().all(|path| path.exists()));
        assert_eq!(visible(&table), expected);
        drop(held);
        assert_eq!(table.reclaim_obsolete_segments().unwrap(), 3);
        assert_eq!(
            old_files.iter().filter(|path| path.exists()).count(),
            1,
            "only the segment that was already current is left"
        );
    }

    #[test]
    fn an_upgrade_asked_to_yield_publishes_nothing_and_runs_again_later() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = settled_table_from_an_earlier_build(directory.path());
        let expected = visible(&table);
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        table.yield_merges_to(Arc::clone(&flag));
        // The reservation is published, then the rewrite stops: the state a
        // crash right after the reservation leaves.
        assert!(table.start_segment_upgrade().unwrap());
        drop(table);
        let mut reopened = TableStore::open(directory.path(), schema(), options()).unwrap();
        assert_eq!(visible(&reopened), expected);
        assert_eq!(
            reopened.segment_formats().unwrap(),
            formats(&[(6, 3), (segment::CURRENT_FORMAT_VERSION, 1)])
        );
        assert_eq!(upgrade_everything(&mut reopened), 3);
        assert_eq!(visible(&reopened), expected);
    }

    /// Set for the child process the crash test below runs: the table it
    /// upgrades until its failpoint stops it.
    #[cfg(feature = "failpoints")]
    const CRASH_DIRECTORY: &str = "PINTAIL_UPGRADE_CRASH_DIRECTORY";

    #[cfg(feature = "failpoints")]
    #[test]
    #[ignore = "child process with an isolated failpoint configuration"]
    fn upgrade_crash_worker() {
        let Some(directory) = std::env::var_os(CRASH_DIRECTORY) else {
            return;
        };
        let mut table = TableStore::open(&directory, schema(), options()).unwrap();
        // The failpoint aborts the process somewhere in here.
        upgrade_everything(&mut table);
        panic!("the upgrade finished without reaching its failpoint");
    }

    /// A process killed at each of an upgrade's crash-consistency
    /// boundaries reopens to the same rows, with no file the manifest does
    /// not name, and finishes the upgrade on the next try.
    #[cfg(feature = "failpoints")]
    #[test]
    fn a_crash_at_each_upgrade_publish_point_recovers() {
        let current = segment::CURRENT_FORMAT_VERSION;
        for (site, upgraded) in [
            ("store.upgrade.after_reserve", 0),
            ("store.upgrade.before_publish", 0),
            ("store.upgrade.after_publish", 3),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let table = settled_table_from_an_earlier_build(directory.path());
            let expected = visible(&table);
            drop(table);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "store::lifecycle_tests::mixed_segment_versions::upgrade_crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("PINTAIL_FAILPOINT", site)
                .env(CRASH_DIRECTORY, directory.path())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{site}: the child did not stop");
            assert!(
                stderr.contains(&format!("failpoint {site} hit 1: aborting")),
                "{site}: {stderr}"
            );
            let mut reopened = TableStore::open(directory.path(), schema(), options()).unwrap();
            assert_eq!(visible(&reopened), expected, "{site}: rows after the crash");
            assert_eq!(
                reopened.segment_formats().unwrap(),
                formats(&[(6, 3 - upgraded), (current, 1 + upgraded)]),
                "{site}"
            );
            // The open swept what the dead process wrote and the manifest
            // does not name, and the input an upgrade retired.
            let named = reopened
                .manifest
                .segments
                .iter()
                .map(|meta| meta.file_name.clone())
                .collect::<std::collections::BTreeSet<_>>();
            let on_disk = std::fs::read_dir(directory.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".ptseg"))
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(on_disk, named, "{site}: stray files");
            assert_eq!(upgrade_everything(&mut reopened), 3 - upgraded, "{site}");
            assert_eq!(visible(&reopened), expected, "{site}: rows once upgraded");
            assert_eq!(
                reopened.segment_formats().unwrap(),
                formats(&[(current, 4)]),
                "{site}"
            );
        }
    }
}

/// Calendar columns holding the zero date: format 7 stored them as text, and
/// format 8 stores them as native units with the zero date's unit. Both read
/// alike, and a merge of old and new segments writes native units.
mod zero_date_units {
    use super::*;
    use crate::store::DecodedColumn;
    use pintail_types::Value;

    fn schema() -> TableSchema {
        TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "day", DataType::Date32, true),
                Column::new(3, "at", DataType::DateTime64 { fsp: 3 }, true),
            ],
        )
        .unwrap()
    }

    fn options() -> StoreOptions {
        StoreOptions {
            background_compaction: false,
            block_rows: 256,
            compaction_fan_in: 2,
            ..StoreOptions::default()
        }
    }

    fn row(id: u64, generation: u64, version: u64) -> StoredRow {
        let day = (id * 7 + generation) % 300;
        let day = if id.is_multiple_of(11) {
            Value::Null
        } else if id.is_multiple_of(7) {
            Value::Utf8("0000-00-00".to_owned())
        } else {
            Value::Utf8(format!("2024-{:02}-{:02}", 1 + day / 28, 1 + day % 28))
        };
        let at = if id.is_multiple_of(5) {
            Value::Utf8("0000-00-00 00:00:00.000".to_owned())
        } else {
            Value::Utf8(format!(
                "2023-06-{:02} {:02}:{:02}:00.{:03}",
                1 + id % 28,
                id % 24,
                (id + generation) % 60,
                id % 1000
            ))
        };
        StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
            vec![Value::UInt64(id), day, at],
            version,
            false,
        )
    }

    fn visible(table: &TableStore) -> Vec<StoredRow> {
        table.snapshot().scan().unwrap()
    }

    /// Whether every live segment decodes both calendar columns as native
    /// units (`Some(true)`), every one as text (`Some(false)`), or a mix.
    fn native(table: &TableStore) -> Option<bool> {
        let used = std::sync::atomic::AtomicUsize::new(0);
        let budget = segment::ScanMemoryBudget::new(&used, usize::MAX);
        let mut forms = Vec::new();
        for meta in &table.manifest.segments {
            let fetch = segment::read_projected_columns(
                &table.directory,
                meta,
                &table.schema,
                &[1, 2],
                0,
                usize::try_from(meta.row_count).unwrap(),
                &budget,
            )
            .unwrap();
            for column in &fetch.columns {
                forms.push(matches!(column, DecodedColumn::NativeUnits { .. }));
            }
        }
        let first = *forms.first()?;
        forms.iter().all(|form| *form == first).then_some(first)
    }

    #[test]
    fn zero_dates_written_by_format_7_and_8_read_merge_and_reopen_alike() {
        let current = segment::CURRENT_FORMAT_VERSION;
        assert!(current >= 8);
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        // The earlier release's flushes keep the calendar columns as text.
        segment::write_format_version_for_test(7);
        table
            .ingest((1..=2_000).map(|id| row(id, 0, 1)).collect())
            .unwrap();
        table.flush().unwrap();
        table
            .ingest((1_500..=2_500).map(|id| row(id, 1, 2)).collect())
            .unwrap();
        table.flush().unwrap();
        segment::write_format_version_for_test(current);
        assert_eq!(native(&table), Some(false), "format 7 keeps text");
        // This build's flush stores units, zero dates included.
        table
            .ingest((1_900..=3_000).map(|id| row(id, 2, 3)).collect())
            .unwrap();
        table.flush().unwrap();
        assert_eq!(native(&table), None, "old text beside new units");
        let generation = |id: u64| match id {
            1_900.. => 2,
            1_500.. => 1,
            _ => 0,
        };
        let expected = (1..=3_000)
            .map(|id| {
                let generation = generation(id);
                row(id, generation, generation + 1)
            })
            .collect::<Vec<_>>();
        assert_eq!(visible(&table), expected, "mixed read");

        drop(table);
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        assert_eq!(visible(&table), expected, "mixed reopen");

        // Merging old and new inputs writes units for every value.
        while table.compact().unwrap().input_segments() > 0 {}
        table.reclaim_obsolete_segments().unwrap();
        assert_eq!(visible(&table), expected, "merged");
        assert_eq!(native(&table), Some(true), "a merge writes units");

        // Unflushed rows holding the zero date read through the units too.
        table
            .ingest((2_990..=3_100).map(|id| row(id, 3, 4)).collect())
            .unwrap();
        let mut expected = expected;
        expected.truncate(2_989);
        expected.extend((2_990..=3_100).map(|id| row(id, 3, 4)));
        assert_eq!(visible(&table), expected, "units under writes");
        drop(table);
        let table = TableStore::open(directory.path(), schema(), options()).unwrap();
        assert_eq!(visible(&table), expected, "reopened under writes");
    }

    /// Column statistics still prove a column holds only real dates by its
    /// segments' temporal extremes, which a segment holding the zero date
    /// does not record, whichever way it stores the column.
    #[test]
    fn statistics_do_not_take_zero_date_units_for_real_dates() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = TableStore::open(directory.path(), schema(), options()).unwrap();
        table
            .ingest((1..=1_000).map(|id| row(id, 0, 1)).collect())
            .unwrap();
        table.flush().unwrap();
        assert_eq!(native(&table), Some(true));
        let statistics = table.snapshot().column_statistics();
        for column_id in [2, 3] {
            let facts = statistics.column(column_id).expect("facts");
            assert!(
                !facts.calendar_exact,
                "column {column_id} holds the zero date, so it is not proven calendar-exact"
            );
        }
    }
}

/// Disjoint segments past the file-pressure bound merge for fewer files.
/// A merge writes its rows back in bounded chunks, so once the neighbours
/// fill their chunks there is nothing left to gain: the table must come to
/// rest, where it used to merge the same full chunks again on every pass.
#[test]
fn merging_for_fewer_files_stops_when_no_merge_would_leave_fewer() {
    let directory = tempfile::tempdir().unwrap();
    let row_bytes = keyed_row(1, 1, false).estimated_bytes();
    let options = StoreOptions {
        background_compaction: false,
        // An output chunk holds about 2,500 rows.
        max_compaction_output_bytes: row_bytes * 2_500,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
    for segment in 0..40_u64 {
        let rows = (0..1_000)
            .map(|row| keyed_row(segment * 1_000 + row + 1, 1, false))
            .collect();
        table.ingest(rows).unwrap();
        table.flush().unwrap();
    }
    let mut passes = 0;
    while table.compact().unwrap().input_segments() > 0 {
        table.reclaim_obsolete_segments().unwrap();
        passes += 1;
        assert!(
            passes < 200,
            "the table never came to rest: {} segments after {passes} merges",
            table.manifest.segments.len()
        );
    }
    assert!(passes > 0, "forty small neighbours are worth merging");
    // 40,000 rows in chunks of about 2,500 are sixteen files; small
    // segments left between full ones stay as they are.
    let segments = table.manifest.segments.len();
    assert!(
        (16..=28).contains(&segments),
        "{segments} segments at rest after {passes} merges"
    );
    assert!(table.compaction_plan().unwrap().is_none());
    assert_eq!(
        visible_ids(&table.snapshot()),
        (1..=40_000).collect::<Vec<u64>>()
    );
}

#[test]
fn files_at_rest_tell_a_copied_table_from_one_that_applied_changes() {
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    // Never created: nothing applied.
    assert!(!changes_applied_at_rest(&directory.path().join("absent")).unwrap());

    let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
    table
        .bulk_ingest_snapshot(vec![keyed_row(1, 0, false), keyed_row(2, 0, false)])
        .unwrap();
    assert!(
        !changes_applied_at_rest(directory.path()).unwrap(),
        "a copy alone is version zero and writes no log record"
    );

    // A streamed change sits in the log until a flush...
    table
        .ingest_cdc_in_order(vec![keyed_row(1, 7, false)])
        .unwrap();
    assert!(changes_applied_at_rest(directory.path()).unwrap());
    // ...and in the manifest's versions after one, while the table is open.
    table.flush().unwrap();
    assert!(changes_applied_at_rest(directory.path()).unwrap());
    drop(table);
    assert!(changes_applied_at_rest(directory.path()).unwrap());

    // A recopy starts the table over.
    let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
    table.reset_for_resnapshot().unwrap();
    table
        .bulk_ingest_snapshot(vec![keyed_row(1, 0, false)])
        .unwrap();
    assert!(!changes_applied_at_rest(directory.path()).unwrap());
}

/// A fused round's slice that does not fit its share is read again alone,
/// and cut into pieces when even the whole budget is too little. Every
/// piece of it keeps the slice's place in the round: a consumer that
/// orders the round's chunks by `(round, slice, piece)` reads the table in
/// key order, the tail of a cut slice before the slices after it.
#[test]
#[allow(clippy::too_many_lines)] // the table, then a round per budget
fn a_refused_slices_pieces_keep_its_place_in_the_round() {
    const ROWS: u64 = 4_096;
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "note", DataType::Utf8, false),
        ],
    )
    .unwrap();
    let options = StoreOptions {
        background_compaction: false,
        block_rows: 256,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    // Two segments that do not overlap: long distinct notes, then short.
    for (from, long) in [(0, true), (ROWS, false)] {
        table
            .ingest(
                (from..from + ROWS)
                    .map(|id| {
                        let note = if long {
                            format!("{id:08}{}", "n".repeat(2_040))
                        } else {
                            "s".to_owned()
                        };
                        StoredRow::new(
                            key(id),
                            vec![
                                pintail_types::Value::UInt64(id),
                                pintail_types::Value::Utf8(note),
                            ],
                            1,
                            false,
                        )
                    })
                    .collect(),
            )
            .unwrap();
        table.flush().unwrap();
    }
    let snapshot = table.snapshot();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let mut cut = 0;
    for limit in (18..=26).map(|shift| 1_usize << shift) {
        let mut stream = snapshot
            .scan_projected_range_stream(&key(0), &key(2 * ROWS), &[1, 2])
            .unwrap()
            .expect("stream");
        let mut chunks = Vec::new();
        let outcome = pool.install(|| {
            for round in 0_usize.. {
                let folded = stream.fold_column_chunks(
                    2,
                    limit,
                    None,
                    &|| true,
                    &|chunk, slice, piece| {
                        let columns = chunk.into_decoded_columns();
                        let ids = columns
                            .into_iter()
                            .next()
                            .unwrap()
                            .into_values()
                            .into_iter()
                            .map(|value| match value {
                                pintail_types::Value::UInt64(id) => id,
                                other => panic!("unexpected {other:?}"),
                            })
                            .collect::<Vec<_>>();
                        (slice, piece, ids)
                    },
                )?;
                let Some(folded) = folded else {
                    return Ok(());
                };
                chunks.extend(
                    folded
                        .into_iter()
                        .map(|(slice, piece, ids)| ((round, slice, piece), ids)),
                );
            }
            Ok(())
        });
        match outcome {
            Ok(()) => {}
            Err(StoreError::MemoryLimitExceeded { .. }) => continue,
            Err(error) => panic!("limit {limit}: {error}"),
        }
        // A slice of the long notes came back in more than one piece.
        if chunks
            .iter()
            .any(|((_, _, piece), ids)| *piece > 0 && ids.first().is_some_and(|id| *id < ROWS))
            || chunks
                .iter()
                .filter(|(_, ids)| ids.first().is_some_and(|id| *id < ROWS))
                .count()
                > 1
        {
            cut += 1;
        }
        chunks.sort_by_key(|(place, _)| *place);
        let ids = chunks
            .into_iter()
            .flat_map(|(_, ids)| ids)
            .collect::<Vec<_>>();
        assert_eq!(ids, (0..2 * ROWS).collect::<Vec<_>>(), "limit {limit}");
    }
    assert!(cut > 0, "no budget cut the long slice");
}

/// A fused round hands its slices out in the scan's order and stops where
/// `proceed` says: the slices it decoded are the round's first so many,
/// whatever the pool's threads were doing, and the rest are the next
/// round's, still in order. A consumer that is handed the rounds one after
/// another therefore never receives a later slice before an earlier one.
#[test]
fn a_fused_round_cut_short_decodes_the_first_slices_and_keeps_the_rest_in_order() {
    const SEGMENTS: u64 = 12;
    const ROWS: u64 = 64;
    let directory = tempfile::tempdir().unwrap();
    let schema = TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema, options).unwrap();
    let key = |id: u64| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    for segment in 0..SEGMENTS {
        table
            .ingest(
                (segment * ROWS..(segment + 1) * ROWS)
                    .map(|id| {
                        StoredRow::new(key(id), vec![pintail_types::Value::UInt64(id)], 1, false)
                    })
                    .collect(),
            )
            .unwrap();
        table.flush().unwrap();
    }
    let snapshot = table.snapshot();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    for allowed in [0_usize, 1, 5, 11, 12] {
        let mut stream = snapshot
            .scan_projected_range_stream(&key(0), &key(SEGMENTS * ROWS), &[1])
            .unwrap()
            .expect("stream");
        let first_id = |chunk: ProjectedColumnChunk| match chunk
            .into_decoded_columns()
            .into_iter()
            .next()
            .unwrap()
            .into_values()
            .into_iter()
            .next()
        {
            Some(pintail_types::Value::UInt64(id)) => id,
            other => panic!("unexpected {other:?}"),
        };
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let short = pool
            .install(|| {
                stream.fold_column_chunks(
                    usize::try_from(SEGMENTS).unwrap(),
                    64 << 20,
                    None,
                    &|| asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < allowed,
                    &|chunk, slice, _| (slice, first_id(chunk)),
                )
            })
            .unwrap()
            .expect("a round");
        let mut short = short;
        short.sort_unstable();
        assert_eq!(
            short,
            (0..allowed.min(12))
                .map(|slice| (slice, slice as u64 * ROWS))
                .collect::<Vec<_>>(),
            "allowed {allowed}: the round's first slices, and no other"
        );
        // The rest come next, the earliest of them first.
        let rest = pool
            .install(|| {
                stream.fold_column_chunks(
                    usize::try_from(SEGMENTS).unwrap(),
                    64 << 20,
                    None,
                    &|| true,
                    &|chunk, slice, _| (slice, first_id(chunk)),
                )
            })
            .unwrap();
        let mut rest = rest.unwrap_or_default();
        rest.sort_unstable();
        assert_eq!(
            rest,
            (allowed.min(12)..12)
                .map(|slice| (slice - allowed.min(12), slice as u64 * ROWS))
                .collect::<Vec<_>>(),
            "allowed {allowed}: what the short round left, in the scan's order"
        );
    }
}

/// A table larger than the row budget of a merge is folded a key range at a
/// time. What each window leaves on both sides must lie over the bases there,
/// or those folded already count as changes, and after a few windows the whole
/// table is merged at once.
#[test]
fn windows_walk_a_table_and_leave_every_base_a_base() {
    for background in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            block_rows: 16,
            background_compaction: false,
            compaction_fan_in: 1_000,
            max_compaction_rows: 100,
            max_compaction_input_rows: 700,
            ..StoreOptions::default()
        };
        let mut table = TableStore::open(directory.path(), wide_schema(), options).unwrap();
        for base in 0..30_u64 {
            let rows = base * 100..base * 100 + 100;
            table
                .ingest(rows.map(|id| wide_row(id, "first", 1, false)).collect())
                .unwrap();
            table.flush().unwrap();
        }
        table.options.background_compaction = background;
        let mut expected = (0..3_000)
            .map(|id| (id, Some("first".to_owned())))
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut changed = Vec::new();
        for version in 2..400_u64 {
            // Keys all over the table, some of them deleted.
            let rows = (0..8_u64)
                .map(|n| (version * 977 + n * 389) % 3_000)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(|id| {
                    let deleted = (id + version) % 11 == 0;
                    let body = format!("version {version}");
                    expected.insert(id, (!deleted).then(|| body.clone()));
                    wide_row(id, &body, version, deleted)
                })
                .collect::<Vec<_>>();
            table.ingest(rows).unwrap();
            table.flush().unwrap();
            if version % 8 != 0 {
                continue;
            }
            let plan = table.compaction_step().unwrap().unwrap();
            assert!(!plan.catching_up, "version {version} is past the budget");
            let segments = &table.manifest.segments;
            let rows = plan.indices.iter().map(|at| segments[*at].row_count);
            assert!(rows.sum::<u64>() <= options.max_compaction_input_rows);
            if background {
                table.spawn_background_merge().unwrap();
                table.settle_background_merge();
                assert_eq!(table.last_background_error, None);
            } else {
                table.compact().unwrap();
            }
            let segments = &table.manifest.segments;
            // Changes lie far apart; a base holds most keys of its range.
            let is_base = |meta: &&segment::SegmentMeta| {
                let id = |key: &PrimaryKey| match key.parts() {
                    [KeyPart::UInt64(id)] => *id,
                    other => panic!("{other:?}"),
                };
                meta.row_count > 20 && meta.row_count * 2 > id(&meta.max_key) - id(&meta.min_key)
            };
            for base in segments.iter().filter(is_base) {
                for other in segments {
                    assert!(
                        other.id == base.id
                            || other.min_key > base.max_key
                            || other.max_key < base.min_key
                            || other.min_version >= base.max_version,
                        "version {version}: {} is no base any more under {}",
                        base.file_name,
                        other.file_name
                    );
                }
            }
            changed.push(segments.len() - segments.iter().filter(is_base).count());
        }
        // The walk keeps up: no more files of changes in the end than after
        // it had gone round once.
        assert!(changed.last().unwrap() <= &12, "{changed:?}");
        let visible = expected
            .iter()
            .filter_map(|(id, body)| body.as_ref().map(|body| (*id, body.clone())))
            .collect::<Vec<_>>();
        let read = table
            .snapshot()
            .scan()
            .unwrap()
            .into_iter()
            .map(|row| match row.values() {
                [
                    pintail_types::Value::UInt64(id),
                    pintail_types::Value::Utf8(body),
                ] => (*id, body.clone()),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(read, visible);
    }
}

/// Changes that reach only a part of the table are folded a key range at a
/// time as well. The first window of such a part starts below all its keys,
/// and the segments beside it, which share none, were taken for left out of
/// the range: the whole part was merged instead, whatever its size.
#[test]
fn a_part_of_a_table_is_folded_a_key_range_at_a_time() {
    for (from, to) in [(300_u64, 1_000_u64), (0, 700)] {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            background_compaction: false,
            compaction_fan_in: 1_000,
            max_compaction_rows: 100,
            max_compaction_input_rows: 400,
            ..StoreOptions::default()
        };
        let mut table = TableStore::open(directory.path(), wide_schema(), options).unwrap();
        for base in 0..10_u64 {
            let rows = base * 100..base * 100 + 100;
            table
                .ingest(rows.map(|id| wide_row(id, "first", 1, false)).collect())
                .unwrap();
            table.flush().unwrap();
        }
        let changed = (from..to).step_by(20);
        table
            .ingest(
                changed
                    .map(|id| wide_row(id, "new", 2, id % 60 == 0))
                    .collect(),
            )
            .unwrap();
        table.flush().unwrap();
        let before = table.snapshot().scan().unwrap();
        let mut merges = 0;
        while let Some(plan) = table.compaction_step().unwrap() {
            let segments = &table.manifest.segments;
            let read = plan.indices.iter().map(|index| segments[*index].row_count);
            let rows = read.sum::<u64>();
            assert!(rows <= 400, "{rows} rows in merge {merges}");
            table.compact().unwrap();
            assert_eq!(table.snapshot().scan().unwrap(), before);
            merges += 1;
        }
        assert!(merges > 1, "{merges} merges");
    }
}

fn inline_merges() -> StoreOptions {
    StoreOptions {
        background_compaction: false,
        ..StoreOptions::default()
    }
}

fn small_row(id: u64, version: u64) -> StoredRow {
    wide_row(id, "a body", version, false)
}

fn small_rows(keys: std::ops::Range<u64>, version: u64) -> Vec<StoredRow> {
    keys.map(|key| small_row(key, version)).collect()
}

/// A table with one segment for each of `segments`, in order.
fn table_of(directory: &Path, options: StoreOptions, segments: &[Vec<StoredRow>]) -> TableStore {
    let mut table = TableStore::open(directory, wide_schema(), options).unwrap();
    for rows in segments {
        table.ingest(rows.clone()).unwrap();
        table.flush().unwrap();
    }
    table
}

/// A segment flushed while a merge ran lies after the merge's inputs;
/// published, the merge's output must not come to lie after it.
#[test]
fn a_segment_flushed_during_a_merge_still_wins_a_tie() {
    let tied = |note: &str| wide_row(1, note, 7, false);
    let directory = tempfile::tempdir().unwrap();
    let mut segments = (1..40)
        .map(|n| small_rows(n * 10 + 1..n * 10 + 11, 1))
        .collect::<Vec<_>>();
    segments.insert(0, vec![tied("earlier")]);
    let background = StoreOptions::default();
    let mut table = table_of(directory.path(), background, &segments);
    assert!(table.maintain().unwrap(), "a merge runs");
    // Held here, so that no write publishes it however soon it is done.
    let held = table.background.take();
    table.ingest(vec![tied("later")]).unwrap();
    table.flush().unwrap();
    assert_eq!(table.manifest.segments.len(), 41);
    table.background = held;
    while !table.poll_background_merge().unwrap() {
        assert!(table.background.is_some(), "the merge failed");
        std::thread::yield_now();
    }
    assert_eq!(table.manifest.segments.len(), 2);
    assert_eq!(table.snapshot().scan().unwrap()[0], tied("later"));
    drop(table);
    let reopened = TableStore::open(directory.path(), wide_schema(), background).unwrap();
    assert_eq!(reopened.snapshot().scan().unwrap()[0], tied("later"));
}

/// Merges taken for fewer files: how many a table only appended to is left
/// with, and that no answer changes on the way.
mod piles {
    use super::*;

    /// The table as a process opens it that wrote none of its segments: a
    /// manifest held from an earlier open keeps their sizes with it.
    fn opened_anew(directory: &Path, options: StoreOptions) -> TableStore {
        crate::manifest::forget_under(directory);
        let table = TableStore::open(directory, wide_schema(), options).unwrap();
        let mut segments = table.manifest.segments.iter();
        assert!(segments.all(|segment| segment.known_decoded().is_none()));
        table
    }

    /// Merges the table until nothing is left to do, and answers how often.
    fn settle(table: &mut TableStore) -> usize {
        let mut passes = 0;
        while table.merge_pile().unwrap() || table.compact().unwrap().input_segments() > 0 {
            table.reclaim_obsolete_segments().unwrap();
            passes += 1;
            assert!(passes < 500, "the table never came to rest");
        }
        passes
    }

    /// One merge takes as many small neighbours as an output segment holds,
    /// not the fan-in: a table of hundreds of small files is healed by a
    /// few merges.
    #[test]
    fn one_merge_takes_all_the_small_neighbours_an_output_holds() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (0..300)
            .map(|n| small_rows(n * 10 + 1..n * 10 + 11, 1))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), inline_merges(), &segments);
        let before = visible_ids(&table.snapshot());
        assert_eq!(table.compact().unwrap().input_segments(), 300);
        assert_eq!(table.segment_count(), 1);
        assert_eq!(visible_ids(&table.snapshot()), before);
        assert_eq!(table.reclaim_obsolete_segments().unwrap(), 300);
    }

    /// Segments of a table that grows by one flush at a time stay few beyond
    /// those its rows fill, however large the flushes and however long it
    /// grows, and a row is not rewritten by every merge. Small ones between
    /// two larger were left there for good once, a few for every full one.
    #[test]
    fn a_table_only_appended_to_keeps_few_small_files() {
        for (flushed, rewrites) in [(5_u64, 6), (60, 3), (250, 2)] {
            let directory = tempfile::tempdir().unwrap();
            let options = StoreOptions {
                max_compaction_rows: 2_000,
                ..inline_merges()
            };
            let mut table = table_of(directory.path(), options, &[]);
            let (mut beyond, mut rewritten) = (0, 0);
            for n in 0..1_500_u64 {
                table
                    .ingest(small_rows(n * flushed..(n + 1) * flushed, n + 1))
                    .unwrap();
                table.flush().unwrap();
                rewritten += table.compact().unwrap().output_rows();
                table.reclaim_obsolete_segments().unwrap();
                let filled = usize::try_from((n + 1) * flushed / 2_000).unwrap();
                beyond = beyond.max(table.segment_count() - filled);
            }
            let rows = 1_500 * flushed;
            assert!(beyond <= 40, "{flushed} a flush: {beyond} segments beyond");
            assert!(
                rewritten as u64 <= rows * rewrites,
                "{rewritten} rows written by merges of {rows}"
            );
            assert_eq!(table.snapshot().scan().unwrap().len() as u64, rows);
        }
    }

    /// Changes to a table's rows overlap after every flush, and the merge
    /// that resolves them must not keep a backlog of small files waiting
    /// for ever.
    #[test]
    fn overlapping_changes_do_not_keep_a_backlog_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let mut segments = (0..200)
            .map(|n| small_rows(n * 10 + 1..n * 10 + 11, 1))
            .collect::<Vec<_>>();
        // A row changed a few times over, far above the small files.
        segments.push(small_rows(1_000_000..1_000_010, 1));
        for version in 2..5 {
            segments.push(small_rows(1_000_000..1_000_010, version));
        }
        let mut table = table_of(directory.path(), inline_merges(), &segments);
        let before = table.snapshot().scan().unwrap();
        assert_eq!(table.pile_files().unwrap(), 204);
        assert!(table.merge_pile().unwrap());
        assert!(
            table.segment_count() < 10,
            "{} segments after one merge",
            table.segment_count()
        );
        assert_eq!(table.snapshot().scan().unwrap(), before);
    }

    /// No segment left out of a merge for fewer files overlaps one in it.
    fn assert_closed(table: &TableStore, chosen: &[usize]) {
        let segments = &table.manifest.segments;
        for (index, left) in segments.iter().enumerate() {
            assert!(
                chosen.contains(&index)
                    || chosen.iter().all(|taken| {
                        let taken = &segments[*taken];
                        left.max_key < taken.min_key || left.min_key > taken.max_key
                    }),
                "segment {index} overlaps the merge of {chosen:?}"
            );
        }
    }

    /// Every flush of a table with random keys spans all of them, so a merge
    /// of its small files has them all open at once. It takes as many as it
    /// may hold open, and the table heals in a few passes instead of one.
    #[test]
    fn files_that_all_overlap_are_merged_as_many_at_a_time_as_may_be_open() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (0..600_u64)
            .map(|n| {
                (0..5)
                    .map(|key| small_row((n * 7_919 + key * 1_000_003) % 5_000_011, n + 1))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), inline_merges(), &segments);
        let before = table.snapshot().scan().unwrap();
        let plan = table.pile_plan().unwrap().unwrap();
        // Nothing else of this process merges.
        let most_open = super::super::merge_inputs::most_open(2);
        assert_eq!(plan.indices.len(), most_open);
        assert!(plan.open.inputs > most_open / 2);
        let passes = settle(&mut table);
        assert!(passes <= 12, "{passes} merges");
        assert_eq!(table.manifest.segments.len(), 1);
        assert_eq!(table.snapshot().scan().unwrap(), before);
    }

    /// The same pile over segments that are full already. The planner took
    /// minutes to weigh each of its files against all the others; it takes
    /// the oldest of them, next to one another, without looking.
    #[test]
    fn a_pile_of_small_files_over_full_ones_heals() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 2_000,
            ..inline_merges()
        };
        let mut segments = (0..4)
            .map(|n| small_rows(n * 2_000..n * 2_000 + 2_000, 1))
            .collect::<Vec<_>>();
        segments.extend((0..1_500_u64).map(|n| {
            (0..5)
                .map(|key| small_row((n * 7_919 + key * 1_603) % 8_000, n + 2))
                .collect::<Vec<_>>()
        }));
        let mut table = table_of(directory.path(), options, &segments);
        let before = table.snapshot().scan().unwrap();
        let plan = table.pile_plan().unwrap().unwrap();
        assert_eq!(plan.indices, (4..4 + plan.open.inputs).collect::<Vec<_>>());
        assert_eq!(table.pile_files().unwrap(), 1_500);
        let passes = settle(&mut table);
        assert!(passes <= 60, "{passes} merges");
        let left = table.manifest.segments.len();
        assert!(left <= 40, "{left} segments after {passes} merges");
        assert_eq!(table.snapshot().scan().unwrap(), before);
    }

    /// `segments` files of rows of `megabytes` each, all over one key range,
    /// where the table's first segment holds nothing in the wide column.
    fn wide_layers(directory: &Path, segments: u64, rows: u64, megabytes: usize) -> TableStore {
        let wide = |id, version, bytes: usize| wide_row(id, &"x".repeat(bytes), version, false);
        let mut layers = vec![
            (0..400)
                .map(|id| wide(1_000 + id, 1, 0))
                .collect::<Vec<_>>(),
        ];
        layers.extend((0..segments).map(|n| {
            (0..rows)
                .map(|id| wide(id * 10, n + 2, megabytes * 1024 * 1024))
                .collect()
        }));
        let options = StoreOptions {
            // Nothing is merged while the layers are written.
            compaction_disk_reserve_bytes: u64::MAX,
            ..inline_merges()
        };
        let mut table = table_of(directory, options, &layers);
        table.options = inline_merges();
        table
    }

    /// Every merge is cut to the blocks it may hold, a fold as well as one of
    /// a pile, and the table is folded all the same, some layers at a time.
    #[test]
    fn a_merge_of_wide_rows_is_done_in_steps() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = wide_layers(directory.path(), 10, 1, 60);
        let before = visible_ids(&table.snapshot());
        let limit = super::super::decoded_of_one();
        let everything = (0..table.segment_count()).collect::<Vec<_>>();
        assert!(table.open_for(&everything).decoded > 2 * limit);
        let mut merges = 0;
        while let Some(plan) = table.compaction_step().unwrap() {
            assert!(plan.open.decoded <= limit, "{} inputs", plan.indices.len());
            assert!(table.compact().unwrap().input_segments() > 0);
            merges += 1;
            assert!(merges < 20, "comes to rest");
        }
        assert!(merges > 1);
        let left = (0..table.segment_count()).collect::<Vec<_>>();
        assert_eq!(table.open_for(&left).inputs, 1, "folded");
        assert_eq!(visible_ids(&table.snapshot()), before);
    }

    /// A copy and one or two changes over it, all in the blocks of an older build,
    /// and the limit of a merge lowered so that no two of these fit. `body` is
    /// what a row holds.
    fn undivided_layers(
        directory: &Path,
        layers: usize,
        body: impl Fn(u64) -> usize,
    ) -> Vec<StoredRow> {
        let rows = |of: std::ops::Range<u64>, step: usize, version| {
            of.step_by(step)
                .map(|id| {
                    wide_row(
                        id,
                        &"x".repeat(body(id)),
                        version,
                        version > 1 && id % 7 == 0,
                    )
                })
                .collect::<Vec<_>>()
        };
        let written = [rows(0..100, 1, 1), rows(0..100, 2, 2), rows(0..100, 3, 3)];
        let limit = &super::super::merge_inputs::TEST_LIMIT;
        limit.store(0, std::sync::atomic::Ordering::Relaxed);
        let table = table_of(directory, inline_merges(), &written[..layers]);
        let largest = table.manifest.segments[0].known_decoded().unwrap().block;
        limit.store(largest + 1_000, std::sync::atomic::Ordering::Relaxed);
        table.snapshot().scan().unwrap()
    }

    /// Whoever reads the rows one by one decodes each block once: a large
    /// one an older build wrote, the small ones of today, and those of
    /// segments that lie over each other.
    #[test]
    fn rows_read_one_by_one_decode_each_block_once() {
        let blocks = |table: &TableStore| {
            let segments = table.manifest.segments.iter();
            segments
                .map(|meta| {
                    let of = segment::block_rows(&table.directory, meta, &table.schema).unwrap();
                    usize::try_from(meta.row_count).unwrap().div_ceil(of)
                })
                .sum::<usize>()
        };
        for body in [10, 1_000, 100_000] {
            let rows = if body == 100_000 { 700 } else { 20_000 };
            let written = |keys: std::ops::Range<u64>, step, version| {
                keys.step_by(step)
                    .map(|id| wide_row(id, &"x".repeat(body), version, version > 1 && id % 6 == 0))
                    .collect::<Vec<_>>()
            };
            let segments = [
                written(0..rows, 1, 1),
                written(0..rows, 3, 2),
                written(rows..rows + 100, 1, 1),
            ];
            let mut of_an_older_build = 0;
            for undivided in [true, false] {
                let limit = &super::super::merge_inputs::TEST_LIMIT;
                let widest = if undivided { usize::MAX } else { 0 };
                limit.store(widest, std::sync::atomic::Ordering::Relaxed);
                let directory = tempfile::tempdir().unwrap();
                let options = StoreOptions {
                    compaction_fan_in: 1_000,
                    memtable_bytes: usize::MAX,
                    ..inline_merges()
                };
                let mut table = table_of(directory.path(), options, &segments);
                table.ingest(written(50..60, 1, 3)).unwrap();
                let snapshot = table.snapshot();
                let mut visible = snapshot.visible_rows().unwrap();
                let read = std::iter::from_fn(|| visible.next_row().unwrap()).collect::<Vec<_>>();
                let what = format!("rows of {body} bytes, undivided {undivided}");
                assert_eq!(visible.blocks_decoded(), blocks(&table), "{what}");
                assert!(read == snapshot.scan().unwrap(), "{what}");
                if undivided {
                    of_an_older_build = blocks(&table);
                } else if body == 100_000 {
                    assert!(blocks(&table) > of_an_older_build, "{what}");
                }
            }
        }
    }

    fn undivided_in(table: &TableStore) -> usize {
        let segments = table.manifest.segments.iter();
        segments
            .filter(|meta| {
                let (decoded, _) = meta.decoded(&table.directory, &table.schema).unwrap();
                decoded.undivided(StoreOptions::default().block_rows)
            })
            .count()
    }

    /// Segments an older build wrote in blocks as large as all a merge may
    /// hold are written again one by one before anything is merged. No row,
    /// version or place changes by that, and it is done once.
    #[test]
    fn blocks_an_older_build_wrote_are_divided_before_a_merge() {
        let directory = tempfile::tempdir().unwrap();
        let before = undivided_layers(directory.path(), 3, |_| 2_000);
        let ranges = |table: &TableStore| {
            let segments = table.manifest.segments.iter();
            segments
                .map(|meta| (meta.min_version, meta.max_version))
                .collect::<Vec<_>>()
        };
        let mut table = opened_anew(directory.path(), StoreOptions::default());
        assert_eq!(undivided_in(&table), 3);
        // One table does this at a time.
        let other = crate::maintenance::UpgradeRunning::start();
        assert!(!table.maintain().unwrap());
        drop(other);
        assert!(table.maintain().unwrap());
        // Nor does an upgrade to a newer format run beside it on this one.
        assert!(!table.start_segment_upgrade().unwrap());
        table.settle_background_merge();
        assert_eq!(undivided_in(&table), 0);
        assert_eq!(ranges(&table), [(1, 1), (2, 2), (3, 3)]);
        assert_eq!(table.snapshot().scan().unwrap(), before);
        // Then it is folded like any other.
        assert!(table.maintain().unwrap());
        table.settle_background_merge();
        assert_eq!(ranges(&table), [(1, 3)]);
        assert_eq!(table.snapshot().scan().unwrap(), before);
    }

    /// The plan made to rank a pile is what its start merges, unless the table
    /// changed in between: its places are those of the manifest it was made
    /// from.
    #[test]
    fn a_plan_of_a_pile_is_not_used_on_another_manifest() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (0..80)
            .map(|n| small_rows(n * 10..n * 10 + 5, 1))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), inline_merges(), &segments);
        let before = table.snapshot().scan().unwrap();
        assert_eq!(table.pile_files().unwrap(), 80);
        let some = super::super::CompactionPlan {
            indices: (0..10).collect(),
            ..Default::default()
        };
        table.merge_inline(&some).unwrap();
        assert_eq!(table.segment_count(), 71);
        assert!(table.merge_pile().unwrap());
        assert_eq!(table.snapshot().scan().unwrap(), before);
    }

    /// Two layers are merged whatever they hold. Where a single row fills what
    /// a merge may hold, nothing else would ever be.
    #[test]
    fn two_layers_are_offered_though_no_two_blocks_fit() {
        let directory = tempfile::tempdir().unwrap();
        undivided_layers(
            directory.path(),
            3,
            |id| if id == 30 { 200_000 } else { 10 },
        );
        let table = opened_anew(directory.path(), inline_merges());
        for meta in &table.manifest.segments {
            meta.decoded(&table.directory, &table.schema).unwrap();
        }
        assert_eq!(table.layers_that_fit(&[0, 1, 2], 8).unwrap().len(), 2);
    }

    /// Two changes that no version tells apart, too large to be folded with the
    /// base under them, are merged with each other. That is no fold: the base
    /// is not read, so the deletes over it stay, and the output is cut where
    /// the newer base beside it begins.
    #[test]
    fn a_merge_of_changes_alone_keeps_the_deletes_over_a_base() {
        let limit = &super::super::merge_inputs::TEST_LIMIT;
        limit.store(100_000, std::sync::atomic::Ordering::Relaxed);
        let rows = |keys: std::ops::Range<u64>, step, wide: (u64, usize), versions: (u64, u64)| {
            keys.step_by(step)
                .map(|id| {
                    let body = "x".repeat(if id == wide.0 { wide.1 } else { 10 });
                    let version = if id % 20 == 0 { versions.1 } else { versions.0 };
                    wide_row(id, &body, version, step > 1 && id % 15 == 0)
                })
                .collect::<Vec<_>>()
        };
        for background in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let segments = [
                rows(0..100, 1, (10, 60_000), (1, 1)),
                rows(100..200, 1, (110, 10), (20, 20)),
                rows(0..100, 5, (25, 30_000), (2, 30)),
                rows(0..200, 6, (36, 30_000), (25, 40)),
            ];
            let options = StoreOptions {
                max_compaction_rows: 100,
                ..inline_merges()
            };
            let mut table = table_of(directory.path(), options, &segments);
            let before = table.snapshot().scan().unwrap();
            let plan = table.compaction_step().unwrap().unwrap();
            assert_eq!(plan.indices, [2, 3]);
            let window = plan.window.as_ref().unwrap();
            assert!(!window.folds);
            assert_eq!(window.left_out.len(), 1);
            if background {
                table.spawn_planned_merge(&plan).unwrap();
                table.settle_background_merge();
            } else {
                table.merge_inline(&plan).unwrap();
            }
            assert_eq!(table.snapshot().scan().unwrap(), before);
            let segments = &table.manifest.segments;
            assert_eq!(segments.len(), 4, "cut in two");
            assert!(super::super::pile::is_base(segments, 1));
        }
    }

    /// Of two segments with rows of one version the one further on counts, so
    /// one that is further on than a change of the newest version it holds
    /// lies over that change, and is no base to fold it into.
    #[test]
    fn a_window_takes_nothing_for_a_base_that_lies_over_a_change_of_its_version() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 100,
            max_compaction_input_rows: 260,
            compaction_fan_in: 1_000,
            ..inline_merges()
        };
        let mut late = small_rows(100..200, 1);
        late[50] = small_row(150, 5);
        let segments = [
            small_rows(0..100, 1),
            (0..30).map(|n| small_row(n * 13, 5)).collect(),
            late,
            small_rows(200..300, 1),
            small_rows(300..400, 1),
        ];
        let table = table_of(directory.path(), options, &segments);
        let candidates = table.manifest.segments.iter().enumerate();
        let candidates = candidates
            .map(|(index, meta)| super::super::CompactionCandidate {
                index,
                size: 1,
                row_count: meta.row_count,
                minimum: meta.min_key.clone(),
                maximum: meta.max_key.clone(),
                min_version: meta.min_version,
                max_version: meta.max_version,
                unique_keys: meta.unique_keys,
            })
            .collect::<Vec<_>>();
        let plan = table.windowed_plan(&candidates, &[&candidates[1]]);
        assert_eq!(plan.unwrap().bases, [0]);
        let is_base = |index| super::super::pile::is_base(&table.manifest.segments, index);
        assert_eq!([0, 2, 3, 4].map(is_base), [true, false, true, true]);
    }

    /// Two flushes can share a version, as those of one large transaction or
    /// of one polling cycle do. A change lies over a base of its own version
    /// that was written before it, so it is not folded into one such base and
    /// carried over the next.
    #[test]
    fn a_change_is_folded_into_all_the_bases_of_its_version_it_lies_over() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 1_000,
            max_compaction_input_rows: 160,
            compaction_fan_in: 1_000,
            ..inline_merges()
        };
        let segments = [
            small_rows(0..100, 7),
            small_rows(100..200, 7),
            (75..125)
                .map(|id| wide_row(id, "changed", 7, false))
                .collect(),
        ];
        let mut table = table_of(directory.path(), options, &segments);
        let before = table.snapshot().scan().unwrap();
        let in_bases = |table: &TableStore| {
            let segments = &table.manifest.segments;
            (0..segments.len())
                .filter(|index| super::super::pile::is_base(segments, *index))
                .map(|index| segments[index].row_count)
                .sum::<u64>()
        };
        assert_eq!(in_bases(&table), 200);
        let mut merges = 0;
        while table.compact().unwrap().input_segments() > 0 {
            merges += 1;
            assert!(in_bases(&table) >= 200, "a base was lost in merge {merges}");
            assert_eq!(table.snapshot().scan().unwrap(), before);
        }
        assert_eq!(merges, 2, "one key range after the other");
        assert_eq!(table.segment_count(), 2);
    }

    /// That a merge of a table was too large is forgotten when one of its folds
    /// is done. A merge of its pile says nothing of that.
    #[test]
    fn a_merge_of_the_pile_does_not_forget_that_a_fold_was_too_large() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (0..80)
            .map(|n| small_rows(n * 10..n * 10 + 5, 1))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), inline_merges(), &segments);
        table.options.background_compaction = true;
        super::super::pile::note_too_large(directory.path());
        assert!(table.merge_pile().unwrap());
        table.settle_background_merge();
        assert!(table.segment_count() < 80, "it was merged");
        assert!(super::super::pile::was_too_large(directory.path()));

        table.ingest(small_rows(0..5, 2)).unwrap();
        table.flush().unwrap();
        assert!(table.maintain().unwrap());
        table.settle_background_merge();
        assert!(!super::super::pile::was_too_large(directory.path()));
    }

    /// A plan does not ask for the sizes of segments that are large by their
    /// rows. Its merge finds them too large and ends before it writes, for
    /// two layers as well, and the next plan divides them: also when what the
    /// merge learned was let go of with the manifest.
    #[test]
    fn undivided_blocks_nobody_asked_for_are_divided_after_one_refusal() {
        for (layers, forgotten) in [(3, false), (3, true), (2, false), (2, true)] {
            let directory = tempfile::tempdir().unwrap();
            let before = undivided_layers(directory.path(), layers, |_| 2_000);
            let options = StoreOptions {
                max_compaction_rows: 50,
                ..StoreOptions::default()
            };
            let mut table = opened_anew(directory.path(), options);
            assert!(table.maintain().unwrap());
            table.settle_background_merge();
            let refused = table.last_background_error.take().unwrap();
            assert!(refused.contains("larger than one merge"), "{refused}");
            assert_eq!(table.segment_count(), layers);
            if forgotten {
                drop(table);
                table = opened_anew(directory.path(), options);
            }
            assert!(table.maintain().unwrap());
            table.settle_background_merge();
            assert_eq!(undivided_in(&table), 0, "{layers} layers, {forgotten}");
            assert_eq!(table.snapshot().scan().unwrap(), before);
        }
    }

    /// A block that one row fills stays as large as that row. It is not
    /// written again for that, turn after turn, and is folded all the same.
    #[test]
    fn a_block_filled_by_one_row_is_divided_once() {
        let directory = tempfile::tempdir().unwrap();
        let before = undivided_layers(
            directory.path(),
            3,
            |id| if id == 30 { 200_000 } else { 10 },
        );
        let mut table = opened_anew(directory.path(), inline_merges());
        let mut divided = 0;
        for turn in 0.. {
            assert!(turn < 10, "comes to rest");
            let Some(plan) = table.compaction_step().unwrap() else {
                break;
            };
            divided += usize::from(plan.divides);
            table.merge_inline(&plan).unwrap();
            assert_eq!(undivided_in(&table), 0, "turn {turn}");
            assert_eq!(table.snapshot().scan().unwrap(), before);
        }
        assert_eq!((divided, table.segment_count()), (1, 1));
    }

    /// What a segment's rows take in memory is told by whoever wrote it, and
    /// read from its blocks by a process that did not: for every type, also
    /// those a file holds as numbers and a row as text, with NULLs and
    /// without, stored one by one, in a dictionary and in runs.
    #[test]
    #[allow(clippy::too_many_lines)] // one entry per type
    fn sizes_read_from_a_segment_are_those_it_was_written_with() {
        type Make = fn(u64) -> pintail_types::Value;
        fn text(text: String) -> pintail_types::Value {
            pintail_types::Value::Utf8(text)
        }
        let decimal = |precision, scale| DataType::Decimal { precision, scale };
        let types: [(&str, DataType, Make); 16] = [
            ("each", DataType::Utf8, |n| {
                text(format!("{n}").repeat(usize::try_from(n % 90).unwrap()))
            }),
            // The long ones come late: a sample would miss them.
            ("few", DataType::Utf8, |n| {
                text("f".repeat(if n < 1_000 { 3 } else { 3_000 }))
            }),
            ("one", DataType::Utf8, |_| text("the same text".into())),
            ("json", DataType::Json, |n| text(format!("{{\"n\": {n}}}"))),
            ("binary", DataType::Binary, |n| {
                pintail_types::Value::Binary(n.to_le_bytes().repeat(3))
            }),
            ("date", DataType::Date32, |n| {
                text(format!("20{:02}-03-{:02}", n % 90, 1 + n % 28))
            }),
            ("second", DataType::DateTime64 { fsp: 0 }, |n| {
                text(format!("2026-03-{:02} 10:20:{:02}", 1 + n % 28, n % 60))
            }),
            ("micro", DataType::DateTime64 { fsp: 6 }, |n| {
                text(format!("2026-03-11 10:20:30.{n:06}"))
            }),
            ("zero", DataType::DateTime64 { fsp: 3 }, |n| {
                text(if n % 3 == 0 {
                    "0000-00-00 00:00:00.000".into()
                } else {
                    format!("2026-03-11 10:20:30.{:03}", n % 1_000)
                })
            }),
            ("money", decimal(18, 2), |n| {
                text(format!("{}.25", n * n * 7_919))
            }),
            ("debt", decimal(10, 0), |n| text(format!("-{}", n + 1))),
            ("wide", decimal(38, 4), |n| {
                text(format!("{n}12345678901234567890.1234"))
            }),
            ("boolean", DataType::Boolean, |n| {
                pintail_types::Value::Boolean(n % 2 == 0)
            }),
            ("signed", DataType::Int64, |n| {
                pintail_types::Value::Int64(-i64::try_from(n).unwrap())
            }),
            ("unsigned", DataType::UInt64, pintail_types::Value::UInt64),
            ("real", DataType::Float64, |n| {
                let real = f64::from(u32::try_from(n).unwrap()) / 7.0;
                pintail_types::Value::Float64(pintail_types::Float64::new(real))
            }),
        ];
        for (name, data_type, make) in types {
            for nulls in [false, true] {
                let directory = tempfile::tempdir().unwrap();
                let schema = TableSchema::new(
                    1,
                    vec![
                        Column::new(1, "id", DataType::UInt64, false),
                        Column::new(2, name, data_type, true),
                    ],
                )
                .unwrap();
                let rows = (0..2_500_u64)
                    .map(|n| {
                        let value = if nulls && n % 5 == 0 {
                            pintail_types::Value::Null
                        } else {
                            make(n)
                        };
                        StoredRow::new(
                            PrimaryKey::new(vec![KeyPart::UInt64(n)]).unwrap(),
                            vec![pintail_types::Value::UInt64(n), value],
                            1,
                            false,
                        )
                    })
                    .collect::<Vec<_>>();
                let bytes =
                    |rows: &[StoredRow]| rows.iter().map(StoredRow::estimated_bytes).sum::<usize>();
                let options = StoreOptions {
                    block_rows: 400,
                    ..inline_merges()
                };
                let mut table =
                    TableStore::open(directory.path(), schema.clone(), options).unwrap();
                table.ingest(rows.clone()).unwrap();
                table.flush().unwrap();
                let written = table.manifest.segments[0].known_decoded().unwrap();
                assert_eq!(written.rows, bytes(&rows), "{name}");
                let largest = rows.chunks(400).map(bytes).max().unwrap();
                assert_eq!(written.block, largest, "{name}");

                let path = directory.path().join(&table.manifest.segments[0].file_name);
                let (read, _) = segment::read_decoded(&path, &schema).unwrap();
                for (read, written) in [(read.rows, written.rows), (read.block, written.block)] {
                    // A key lies in the file with its length and its type.
                    assert!(
                        read >= written && read <= written + 13 * rows.len(),
                        "{name}, NULLs {nulls}: {read} read, {written} written"
                    );
                }
            }
        }
    }

    /// A segment that cannot be read keeps no other from being merged, by a
    /// process that has to ask the files for their sizes.
    #[test]
    fn a_segment_whose_size_cannot_be_read_is_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (0..90)
            .map(|n| small_rows(n * 10..n * 10 + 10, 1))
            .collect::<Vec<_>>();
        drop(table_of(directory.path(), inline_merges(), &segments));
        let mut table = opened_anew(directory.path(), inline_merges());
        let lost = directory
            .path()
            .join(&table.manifest.segments[80].file_name);
        let aside = directory.path().join("aside");
        std::fs::rename(&lost, &aside).unwrap();
        assert_eq!(table.pile_files().unwrap(), 89);
        assert!(table.merge_pile().unwrap());
        assert_eq!(table.segment_count(), 11);
        std::fs::rename(&aside, &lost).unwrap();
        assert_eq!(visible_ids(&table.snapshot()).len(), 900);
    }

    /// Wide rows lie in blocks of a few megabytes, other rows in blocks of as
    /// many as ever, and one very large row does not make every block small.
    #[test]
    fn only_blocks_of_wide_rows_are_divided() {
        let megabyte = 1024 * 1024;
        let largest = |sizes: &[usize]| {
            let directory = tempfile::tempdir().unwrap();
            let rows = sizes.iter().zip(0..);
            let rows = rows.map(|(size, id)| wide_row(id, &"x".repeat(*size), 1, false));
            let rows = rows.collect::<Vec<_>>();
            segment::write(
                directory.path(),
                1,
                &wide_schema(),
                &rows,
                1_024,
                segment::Compression::AdaptiveLz4,
                true,
            )
            .unwrap();
            let meta = directory.path().join("segment-00000000000000000001.ptseg");
            segment::read_decoded(&meta, &wide_schema())
                .unwrap()
                .0
                .block
        };
        assert!(largest(&[20_000; 1_024]) > 18 * megabyte, "left alone");
        let divided = largest(&[100_000; 1_024]);
        assert!(
            divided <= 9 * megabyte && divided > 3 * megabyte,
            "{divided}"
        );
        let mut one = vec![20_000; 1_024];
        one[500] = 30 * megabyte;
        let beside = largest(&one);
        assert!(
            beside > 30 * megabyte && beside <= 61 * megabyte,
            "{beside}"
        );
        // Where every row is large each is a block, not two of them.
        let alone = largest(&[20 * megabyte; 4]);
        assert!(alone <= 21 * megabyte, "{alone}");
    }

    /// Segments of wide rows are full by their bytes, long before they are by
    /// their rows. They were taken for unfinished ones, and the same few were
    /// merged into the same few again on every pass.
    #[test]
    fn full_segments_of_wide_rows_come_to_rest() {
        let directory = tempfile::tempdir().unwrap();
        let body = "wide ".repeat(400);
        let options = StoreOptions {
            max_compaction_output_bytes: 100 * wide_row(1, &body, 1, false).estimated_bytes(),
            ..inline_merges()
        };
        // The first rows are narrow, as those older than a column are.
        let mut segments = vec![small_rows(0..300, 1)];
        segments.extend((0..60_u64).map(|n| {
            (0..40)
                .map(|key| wide_row(1_000 + (n * 211 + key * 613) % 8_001, &body, n + 2, false))
                .collect()
        }));
        let mut table = table_of(directory.path(), options, &segments);
        let before = table.snapshot().scan().unwrap();
        let passes = settle(&mut table);
        assert!(passes <= 12, "{passes} merges");
        assert_eq!(table.snapshot().scan().unwrap(), before);
        // And again when nothing is known of the segments but their files.
        drop(table);
        let mut table = opened_anew(directory.path(), options);
        assert_eq!(settle(&mut table), 0);
    }

    /// The bases by the first key of each that a window over `table` folds or
    /// leaves out, whatever is cut from it.
    fn window_of(table: &TableStore) -> super::super::CompactionPlan {
        let plan = table.compaction_plan().unwrap().unwrap();
        assert!(plan.window.is_some(), "{plan:?}");
        plan
    }

    /// Of two segments of one version the later one's rows count. One with an
    /// earlier segment as old over the same keys is no base for it: a merge
    /// of the changes alone would carry the older rows past it.
    #[test]
    fn a_segment_behind_one_of_its_version_is_no_base() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 100,
            max_compaction_input_rows: 460,
            ..inline_merges()
        };
        let mut segments = vec![
            (0..60)
                .map(|id| wide_row(id, "old", 10, id == 50))
                .collect::<Vec<_>>(),
            (0..100).map(|id| wide_row(id, "new", 10, false)).collect(),
        ];
        segments.extend((1..8).map(|n| small_rows(n * 100..n * 100 + 100, 1)));
        segments.extend((0..5_u64).map(|n| {
            (1..61)
                .map(|key| wide_row(key * 13 + 1, "changed", 11 + n, false))
                .collect()
        }));
        let mut table = table_of(directory.path(), options, &segments);
        let before = table.snapshot().scan().unwrap();
        assert!(!super::super::pile::is_base(&table.manifest.segments, 1));
        for step in 0..60 {
            super::super::pile::note_failure(directory.path(), 8, true);
            let whole = table.compaction_plan().unwrap();
            assert!(whole.is_none_or(|plan| !plan.bases.contains(&1) || step > 0));
            let Some(plan) = table.compaction_step().unwrap() else {
                return;
            };
            table.merge_inline(&plan).unwrap();
            assert_eq!(table.snapshot().scan().unwrap(), before, "step {step}");
        }
        panic!("the table never came to rest");
    }

    /// A cut never takes layers that would carry a row past one of its
    /// version left out, and answers none when there are no others.
    #[test]
    fn a_cut_takes_no_layers_around_a_tie() {
        let directory = tempfile::tempdir().unwrap();
        let versions = [5, 5, 6, 7];
        let segments = versions.map(|version| small_rows(0..10, version));
        let table = table_of(directory.path(), inline_merges(), &segments);
        // The second is left out of what may be taken, as a base would be.
        assert_eq!(table.layers_that_fit(&[0, 2], 4), None);
        assert_eq!(table.layers_that_fit(&[0, 2, 3], 4), Some(vec![2, 3]));
        assert_eq!(table.layers_that_fit(&[1, 2, 3], 4), Some(vec![1, 2, 3]));
    }

    /// The net under every plan: a merge that would change which of two rows
    /// of one version counts does not run, inline or in the background, and
    /// the table plans nothing for a while instead of the same again.
    #[test]
    fn a_merge_that_would_change_the_order_of_rows_is_thrown_away() {
        for background in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let segments = ["first", "second", "third"]
                .map(|body| (0..10).map(|id| wide_row(id, body, 5, false)).collect());
            let mut table = table_of(directory.path(), inline_merges(), &segments);
            let before = table.snapshot().scan().unwrap();
            assert!(table.compaction_step().unwrap().is_some());
            let wrong = super::super::CompactionPlan {
                indices: vec![0, 2],
                ..Default::default()
            };
            if background {
                table.spawn_planned_merge(&wrong).unwrap();
                table.settle_background_merge();
            } else {
                assert_eq!(table.merge_inline(&wrong).unwrap().input_segments(), 0);
            }
            assert_eq!(table.segment_count(), 3);
            assert_eq!(table.snapshot().scan().unwrap(), before);
            assert!(table.compaction_step().unwrap().is_none(), "it waits");
        }
    }

    /// Changes that reach no base, behind the last one or between two, do not
    /// decide where to fold: the ones over the bases are folded a key range
    /// at a time, and the table is not merged whole for them.
    #[test]
    fn changes_beside_every_base_do_not_hold_up_the_fold() {
        for behind in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let options = StoreOptions {
                max_compaction_rows: 100,
                max_compaction_input_rows: 400,
                ..inline_merges()
            };
            let mut segments = (0..10)
                .map(|n| small_rows(n * 100..n * 100 + 100, 1))
                .collect::<Vec<_>>();
            // One row written and deleted within a flush of new ones.
            segments.push(
                (1_000..1_060)
                    .map(|id| wide_row(id, "new", 2, id == 1_010))
                    .collect(),
            );
            if behind {
                segments.push(small_rows(1_100..1_200, 3));
            }
            segments.push(
                (0..40)
                    .map(|n| wide_row(300 + n * 23, "changed", 4, false))
                    .collect(),
            );
            let mut table = table_of(directory.path(), options, &segments);
            let before = table.snapshot().scan().unwrap();
            let plan = window_of(&table);
            assert!(plan.bases.contains(&3), "the first base changed: {plan:?}");
            let mut most = 0;
            while let Some(plan) = table.compaction_step().unwrap() {
                most = most.max(table.rows_of(&plan.indices));
                table.merge_inline(&plan).unwrap();
                assert_eq!(table.snapshot().scan().unwrap(), before);
            }
            assert!(most <= 400, "{most} rows in one merge");
        }
    }

    /// A pile is merged around a full base that none of its segments touches:
    /// one output over both sides of it, with rows older than it has, would
    /// end it as a base.
    #[test]
    fn a_pile_on_both_sides_of_a_base_leaves_it_one() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 100,
            ..inline_merges()
        };
        // Forty flushes on each side, then the base that was merged from
        // others as old, then forty newer ones.
        let mut segments = (0..80_u64)
            .map(|n| small_rows(n % 2 * 9_000 + n * 10..n % 2 * 9_000 + n * 10 + 1, n + 2))
            .collect::<Vec<_>>();
        segments.push(
            (0..100)
                .map(|n| small_row(5_000 + n, if n == 7 { 100 } else { 1 }))
                .collect(),
        );
        segments.extend((0..90_u64).map(|n| {
            small_rows(
                n % 2 * 9_000 + n * 10 + 5..n % 2 * 9_000 + n * 10 + 6,
                n + 101,
            )
        }));
        let mut table = table_of(directory.path(), options, &segments);
        let before = table.snapshot().scan().unwrap();
        let base = table.manifest.segments[80].file_name.clone();
        let weights = table.weights();
        let run =
            super::super::pile::oldest_small_run(&table.manifest.segments, &weights, 1_000, 64);
        assert_eq!(run.unwrap()[0], 81, "those newer than the base only");
        while table.merge_pile().unwrap() || table.compact().unwrap().input_segments() > 0 {
            let segments = &table.manifest.segments;
            let place = segments.iter().position(|kept| kept.file_name == base);
            assert!(place.is_none_or(|place| super::super::pile::is_base(segments, place)));
            assert_eq!(table.snapshot().scan().unwrap(), before);
        }
        assert!(
            table.segment_count() < 20,
            "{} files",
            table.segment_count()
        );
    }

    /// A plan reads no more from the files than its share, and what it did not
    /// get to is asked by the next ones; a segment that many rows make large
    /// whatever is in them is not read at all.
    #[test]
    fn sizes_are_read_over_several_plans() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            block_rows: 1,
            max_compaction_output_bytes: 1_000_000,
            ..inline_merges()
        };
        // About three thousand blocks each, a few of them in one read.
        let body = "x".repeat(8_000);
        let mut segments = (0..70_u64)
            .map(|n| {
                (0..60)
                    .map(|key| wide_row(n * 1_000 + key, &body, 1, false))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        segments.push(small_rows(100_000..104_500, 1));
        drop(table_of(directory.path(), options, &segments));
        let table = opened_anew(directory.path(), options);
        let known = |table: &TableStore| {
            let segments = table.manifest.segments.iter();
            segments
                .filter(|meta| meta.known_decoded().is_some())
                .count()
        };
        table.weights();
        let first = known(&table);
        assert!(first > 0 && first < 70, "{first} known after one plan");
        for _ in 0..10 {
            table.weights();
        }
        assert_eq!(known(&table), 70, "all but the one of many rows");
    }

    /// Planning does not read the sizes of all that a merge takes. The merge
    /// reads those itself, and ends before it writes when they are larger than
    /// one may hold; the next plan is cut.
    #[test]
    fn a_merge_reads_the_sizes_of_its_inputs_itself() {
        let directory = tempfile::tempdir().unwrap();
        let table = wide_layers(directory.path(), 10, 1, 60);
        let before = visible_ids(&table.snapshot());
        drop(table);
        let mut table = opened_anew(directory.path(), StoreOptions::default());
        // Past what planning may read, as when large bases are in the plan.
        for index in 0..table.segment_count() {
            let meta = &table.manifest.segments[index];
            assert!(meta.known_decoded().is_none(), "{index}");
        }
        let plan = super::super::CompactionPlan {
            indices: (0..table.segment_count()).collect(),
            ..Default::default()
        };
        let (files, segments) = (segment_files(directory.path()), table.segment_count());
        table.spawn_planned_merge(&plan).unwrap();
        table.settle_background_merge();
        assert_eq!(table.segment_count(), segments, "it was too large");
        assert_eq!(segment_files(directory.path()), files, "and wrote nothing");
        let mut inputs = table.manifest.segments.iter();
        assert!(inputs.all(|meta| meta.known_decoded().is_some()));
        assert!(super::super::pile::open_after_failures(directory.path()).is_some());
        let mut merges = 0;
        while table.maintain().unwrap() {
            table.settle_background_merge();
            merges += 1;
            assert!(merges < 40, "no end");
        }
        assert!(merges > 1, "{merges} merges");
        assert_eq!(visible_ids(&table.snapshot()), before);
    }

    /// What a merge learned of its inputs goes with the manifest held between
    /// two cycles. The plan that turned out too large does not come again for
    /// that: the next one reads the sizes itself, and is cut.
    #[test]
    fn a_plan_that_was_too_large_does_not_come_again() {
        let directory = tempfile::tempdir().unwrap();
        drop(wide_layers(directory.path(), 10, 1, 60));
        let mut merges = 0;
        for turn in 0..2 {
            let mut table = opened_anew(directory.path(), StoreOptions::default());
            if turn == 0 {
                let whole = super::super::CompactionPlan {
                    indices: (0..table.segment_count()).collect(),
                    ..Default::default()
                };
                table.spawn_planned_merge(&whole).unwrap();
            } else {
                let plan = table.compaction_step().unwrap().unwrap();
                assert!(plan.open.decoded <= super::super::decoded_of_one());
                table.spawn_planned_merge(&plan).unwrap();
            }
            let segments = table.segment_count();
            table.settle_background_merge();
            merges += usize::from(table.segment_count() < segments);
        }
        assert_eq!(merges, 1, "the second one ran");
    }

    /// A merge asked to stop while it reads the sizes of its inputs stops
    /// there. And once it knows them it gives back what it does not need.
    #[test]
    fn a_merge_of_unknown_size_stops_and_gives_back() {
        use super::super::merge_inputs::{Open, OpenInputs, decoded_left_of_all};
        let directory = tempfile::tempdir().unwrap();
        let table = wide_layers(directory.path(), 10, 1, 60);
        let inputs = &table.manifest.segments;
        let stop = std::sync::atomic::AtomicBool::new(true);
        let stopped = super::super::sizes_allow(
            directory.path(),
            &wide_schema(),
            StoreOptions::default(),
            inputs,
            &stop,
        );
        assert!(stopped.is_err_and(|error| error.to_string().contains("yielded")));
        assert!(!super::super::pile::was_too_large(directory.path()));
        let schema = wide_schema();
        let opened = MergeInputs::new(directory.path(), &schema, inputs.clone(), Some(&stop));
        assert!(opened.is_err_and(|error| error.to_string().contains("yielded")));

        let free = decoded_left_of_all();
        let whole = Open {
            inputs: 2,
            decoded: super::super::decoded_of_one(),
        };
        let mut taken = OpenInputs::take(whole, 3).unwrap();
        assert_eq!(decoded_left_of_all(), free - whole.decoded);
        taken.keep(Open {
            inputs: 2,
            decoded: 1_000,
        });
        assert_eq!(decoded_left_of_all(), free - 1_000);
        drop(taken);
        assert_eq!(decoded_left_of_all(), free);
    }

    /// A plan never asks a file for its size beyond what planning may read.
    #[test]
    fn a_plan_leaves_the_sizes_it_did_not_need_to_the_merge() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            // Two in three of these are large by their rows alone.
            max_compaction_rows: 100,
            max_compaction_input_rows: 1_000,
            ..inline_merges()
        };
        let mut segments = (0..5)
            .map(|n| small_rows(n * 100..n * 100 + 100, 1))
            .collect::<Vec<_>>();
        segments.push((0..50).map(|n| small_row(n * 10, 2)).collect());
        drop(table_of(directory.path(), options, &segments));
        let table = opened_anew(
            directory.path(),
            StoreOptions {
                background_compaction: true,
                ..options
            },
        );
        let plan = table.compaction_step().unwrap().unwrap();
        assert_eq!(plan.indices.len(), 6);
        let unknown = plan
            .indices
            .iter()
            .filter(|index| table.manifest.segments[**index].known_decoded().is_none());
        assert_eq!(unknown.count(), 5, "the bases were not read");
    }

    /// What stays out of a cut fold has to be newer than all that is written,
    /// the base included: a remainder of an older change that shares keys with
    /// the base only would end up under it.
    #[test]
    fn a_cut_fold_leaves_nothing_older_over_its_base() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 100,
            max_compaction_input_rows: 350,
            ..inline_merges()
        };
        let mut segments = (0..3)
            .map(|n| small_rows(n * 100..n * 100 + 100, 1))
            .collect::<Vec<_>>();
        segments.extend((7..11).map(|version| small_rows(0..51, version)));
        // Of the sixth version, but written by the last merge.
        segments.push(small_rows(51..101, 6));
        let mut table = table_of(directory.path(), options, &segments);
        let before = table.snapshot().scan().unwrap();
        for step in 0..20 {
            super::super::pile::note_failure(directory.path(), 8, true);
            let Some(plan) = table.compaction_step().unwrap() else {
                return;
            };
            let folds = plan.window.as_ref().is_some_and(|window| window.folds);
            table.merge_inline(&plan).unwrap();
            assert_eq!(table.snapshot().scan().unwrap(), before);
            let segments = &table.manifest.segments;
            let base = segments
                .iter()
                .position(|meta| meta.min_key == *before[0].key() && meta.row_count == 100);
            assert!(
                !folds || base.is_some_and(|base| super::super::pile::is_base(segments, base)),
                "step {step}: {plan:?}"
            );
        }
        panic!("the table never came to rest");
    }

    /// Between bases folded before, the changes over one with very large
    /// blocks cannot be merged with new ones but by cutting them at each base.
    /// They are folded instead, however few they are: cut again after every
    /// flush, they would be more files each time and the base never folded.
    #[test]
    fn a_base_of_large_blocks_between_newer_ones_is_folded() {
        use std::sync::atomic::Ordering;
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 100,
            max_compaction_input_rows: 480,
            ..inline_merges()
        };
        let body = "wide ".repeat(400);
        let mut segments = vec![
            small_rows(0..100, 100),
            (100..200)
                .map(|id| wide_row(id, &body, 10, false))
                .collect(),
            small_rows(200..300, 100),
            (100..200).step_by(5).map(|id| small_row(id, 15)).collect(),
        ];
        let flush = |n: u64| {
            (0..300)
                .step_by(4)
                .map(|id| small_row(id, 101 + n))
                .collect()
        };
        segments.push(flush(0));
        let mut table = table_of(directory.path(), options, &segments);
        let largest = table.manifest.segments[1].known_decoded().unwrap().block;
        super::super::merge_inputs::TEST_LIMIT.store(largest + 1_000, Ordering::Relaxed);
        let mut most = 0;
        for n in 1..12 {
            let plan = table.compaction_step().unwrap().unwrap();
            table.merge_inline(&plan).unwrap();
            most = most.max(table.segment_count());
            table.ingest(flush(n)).unwrap();
            table.flush().unwrap();
        }
        super::super::merge_inputs::TEST_LIMIT.store(0, Ordering::Relaxed);
        assert!(most <= 8, "{most} files");
        let mut segments = table.manifest.segments.iter();
        assert!(
            segments.all(|meta| meta.min_version > 10 || meta.max_version > 100),
            "the base was never folded"
        );
    }

    /// Segments side by side, and what the test says they weigh, in hundredths
    /// of an output, with blocks of `block` bytes.
    fn weighed(
        directory: &Path,
        parts: &[u64],
        block: usize,
    ) -> (TableStore, Vec<super::super::pile::Weight>) {
        let segments = (0..parts.len() as u64)
            .map(|n| small_rows(n * 10..n * 10 + 5, 1))
            .collect::<Vec<_>>();
        let weights = parts.iter().map(|part| super::super::pile::Weight {
            of_output: super::super::pile::FULL * part / 100,
            block,
        });
        (
            table_of(directory, inline_merges(), &segments),
            weights.collect(),
        )
    }

    /// A pile is merged from its oldest on, but what an earlier merge made
    /// waits until as much has come behind it, or every merge would write it
    /// again. One merge writes sixteen outputs and holds its share of blocks
    /// at most.
    #[test]
    fn a_pile_is_taken_by_the_rule_of_the_half_and_within_its_limits() {
        let directory = tempfile::tempdir().unwrap();
        let mut parts = vec![1; 100];
        parts[0] = 45;
        parts[1] = 40;
        let (table, weights) = weighed(directory.path(), &parts, 10);
        let run = |weights: &[_], width| {
            super::super::pile::oldest_small_run(&table.manifest.segments, weights, width, 64)
        };
        // 45 of 45 + 40 + 1 is more than half; so is 40 of 40 + 1 + 1.
        assert_eq!(run(&weights, 3).unwrap(), [2, 3, 4]);
        // Of all of them it is less.
        assert_eq!(run(&weights, 1_000).unwrap().len(), 100);

        let of = |part: u64, block| {
            let of_output = super::super::pile::FULL * part / 100;
            vec![super::super::pile::Weight { of_output, block }; 100]
        };
        assert_eq!(
            run(&of(40, 10), 1_000).unwrap().len(),
            40,
            "sixteen outputs"
        );
        let block = super::super::decoded_of_one() / 20;
        assert_eq!(run(&of(1, block), 1_000).unwrap().len(), 20, "its blocks");
    }

    /// Neighbours are merged into one output at most. Whatever the largest of
    /// them weighs, they are when that finishes it; and a finished one is not
    /// taken again.
    #[test]
    fn neighbours_are_merged_until_a_segment_is_finished() {
        let chosen = |parts: &[u64]| {
            let directory = tempfile::tempdir().unwrap();
            let (table, weights) = weighed(directory.path(), parts, 10);
            super::super::pile::neighbours(&table.manifest.segments, &weights, 4, 4)
        };
        let small = [1; 6];
        assert_eq!(chosen(&[&[60][..], &small].concat()).unwrap().len(), 7);
        assert_eq!(
            chosen(&[&[50][..], &small].concat()).unwrap(),
            [1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            chosen(&[&[70][..], &small].concat()).unwrap(),
            [1, 2, 3, 4, 5, 6]
        );
        assert_eq!(chosen(&[30; 9]).unwrap().len(), 3, "one output");
    }

    /// An output takes the place of its last input. In front of a base as old
    /// as itself it would end that as one, and behind it not.
    #[test]
    fn a_base_as_old_as_the_run_is_in_the_way_only_behind_it() {
        let directory = tempfile::tempdir().unwrap();
        let segments = [
            small_rows(0..5, 7),
            small_rows(50..60, 7),
            small_rows(100..105, 7),
            small_rows(20..25, 7),
        ];
        let table = table_of(directory.path(), inline_merges(), &segments);
        let segments = &table.manifest.segments;
        let in_the_way =
            |run: &[usize]| super::super::pile::bases_in_the_way(segments, run, |_| true);
        assert_eq!(in_the_way(&[0, 2]), [3]);
        assert_eq!(in_the_way(&[2, 3]), Vec::<usize>::new());
        assert_eq!(in_the_way(&[0, 3]), Vec::<usize>::new());
    }

    /// A fold too deep to be done at once does not begin with a few of many
    /// changes: those are merged with each other first, and the bases are
    /// written once for all of them.
    #[test]
    fn a_deep_fold_begins_when_its_oldest_changes_are_half_of_all() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 100,
            max_compaction_input_rows: 500,
            compaction_fan_in: 1_000,
            ..inline_merges()
        };
        let mut segments = (0..3)
            .map(|n| small_rows(n * 100..n * 100 + 100, 1))
            .collect::<Vec<_>>();
        segments.extend((0..12_u64).map(|n| {
            let rows = if n < 6 { 5 } else { 60 };
            (0..rows)
                .map(|key| small_row(key * 4 + n % 4, n + 2))
                .collect()
        }));
        let mut table = table_of(directory.path(), options, &segments);
        super::super::pile::note_failure(directory.path(), 8, true);
        let plan = table.compaction_step().unwrap().unwrap();
        assert!(plan.bases.is_empty(), "{plan:?}");
        let mut folds = 0;
        while let Some(plan) = table.compaction_step().unwrap() {
            let mut inputs = plan.indices.iter();
            let base = |index: &usize| table.manifest.segments[*index].min_version == 1;
            folds += usize::from(inputs.any(base));
            table.merge_inline(&plan).unwrap();
        }
        assert!((1..=3).contains(&folds), "{folds} folds of three bases");
    }

    /// A merge of one key range that is cut leaves the bases of the range out,
    /// so it has to keep the deletes over them. Taken for the merge of the
    /// range all the same, it would drop them, and the rows would be back.
    #[test]
    fn a_window_that_is_cut_keeps_its_deletes() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 100,
            max_compaction_input_rows: 700,
            ..inline_merges()
        };
        let mut segments = (0..10)
            .map(|n| small_rows(n * 100..n * 100 + 100, 1))
            .collect::<Vec<_>>();
        // Not small, so that no merge for fewer files comes before the fold.
        segments.extend((0..8_u64).map(|n| {
            (0..60)
                .map(|key| wide_row(key * 16 + n, "changed", n + 2, key % 3 == 0))
                .collect()
        }));
        let mut table = table_of(directory.path(), options, &segments);
        let before = visible_ids(&table.snapshot());
        assert_eq!(before.len(), 1_000 - 8 * 20);
        let mut cut = 0;
        for _ in 0..40 {
            // Four may be open at a time from now on.
            super::super::pile::note_failure(directory.path(), 8, true);
            let whole = table.compaction_plan().unwrap();
            let Some(plan) = table.compaction_step().unwrap() else {
                break;
            };
            let window = whole.is_some_and(|whole| {
                whole.window.is_some() && whole.indices.len() > plan.indices.len()
            });
            table.merge_inline(&plan).unwrap();
            assert_eq!(visible_ids(&table.snapshot()), before, "{cut} cut before");
            cut += usize::from(window);
        }
        assert!(cut > 0, "no window was cut");
    }

    /// Two inputs are merged however much they hold.
    #[test]
    fn two_segments_of_very_wide_rows_are_still_merged() {
        let directory = tempfile::tempdir().unwrap();
        let mut table = wide_layers(directory.path(), 3, 1, 140);
        for layers in [2, 1] {
            let plan = table.compaction_step().unwrap().unwrap();
            assert!(plan.open.decoded > super::super::decoded_of_one());
            assert_eq!(plan.open.inputs, 2);
            table.compact().unwrap();
            let left = (0..table.segment_count()).collect::<Vec<_>>();
            assert_eq!(table.open_for(&left).inputs, layers);
        }
        assert_eq!(visible_ids(&table.snapshot()).len(), 401);
    }

    /// What a fold of one key range leaves of a change file is as old as the
    /// bases the fold wrote. Merged with later flushes, it would make their
    /// output lie over those bases no longer.
    #[test]
    fn a_pile_is_merged_without_the_rest_of_a_fold() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 2_000,
            max_compaction_input_rows: 8_000,
            ..inline_merges()
        };
        // Bases a fold wrote, one row of each at the change's version; the
        // rest of that change behind them; then flushes over all keys.
        let mut segments = (0..5_u64)
            .map(|n| {
                let mut rows = small_rows(n * 2_000..n * 2_000 + 1_999, 1);
                rows.push(small_row(n * 2_000 + 1_999, 200));
                rows
            })
            .collect::<Vec<_>>();
        segments.push(
            (0..20)
                .map(|n| small_row(10_000 + n * 9, 100 + n))
                .collect(),
        );
        segments.extend((0..90_u64).map(|n| {
            (0..5)
                .map(|key| small_row((n * 7_919 + key * 2_311) % 10_200, n + 201))
                .collect::<Vec<_>>()
        }));
        let mut table = table_of(directory.path(), options, &segments);
        let before = table.snapshot().scan().unwrap();
        let plan = table.pile_plan().unwrap().unwrap();
        assert_eq!(plan.indices[0], 6, "behind the rest of the fold");
        assert!(table.merge_pile().unwrap());
        assert_eq!(table.snapshot().scan().unwrap(), before);
    }

    /// A merge takes its share of what may be open from its start, and gives
    /// it back when it ends, whether it worked or not. While too little is
    /// left nothing is planned, and it is planned again afterwards.
    #[test]
    fn a_running_merge_holds_its_share_until_it_ends() {
        use super::super::merge_inputs::{OpenInputs, left_of_all};
        let directory = tempfile::tempdir().unwrap();
        let segments = (1..=12)
            .map(|version| small_rows(1..6, version))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), StoreOptions::default(), &segments);
        let left = OpenInputs::leave(3);
        assert!(!table.maintain().unwrap(), "three are not worth a merge");
        drop(left);

        let free = left_of_all();
        for works in [false, true] {
            // Every merge slot is taken, so the merge waits for one: it is
            // too narrow to be one of a table that is behind, which would not.
            let slots = (0..crate::maintenance::merge_threads())
                .map(|_| {
                    let mut ticket = crate::maintenance::MergeTicket::queue(0, false);
                    assert!(ticket.admit(&std::sync::atomic::AtomicBool::new(false)));
                    ticket
                })
                .collect::<Vec<_>>();
            let file = directory.path().join(&table.manifest.segments[0].file_name);
            let aside = directory.path().join("aside");
            if !works {
                std::fs::rename(&file, &aside).unwrap();
            }
            let held = {
                let plan = table.compaction_step().unwrap().unwrap();
                let depth = plan.open.inputs;
                table.spawn_planned_merge(&plan).unwrap();
                depth
            };
            assert_eq!(held, 4);
            assert_eq!(left_of_all(), free - held);
            drop(slots);
            table.settle_background_merge();
            assert_eq!(left_of_all(), free, "given back");
            if works {
                assert_eq!(table.manifest.segments.len(), 9);
            } else {
                assert!(table.last_background_error.is_some());
                std::fs::rename(&aside, &file).unwrap();
            }
        }
    }

    /// A table larger than an output segment, with random keys and a flush
    /// every cycle, that gets a merge when it has a backlog and otherwise
    /// only every 115 cycles. Files of every size stay few, and the changes
    /// are folded into the bases, however long it goes on.
    #[test]
    fn a_table_with_random_keys_levels_off_beside_many_others() {
        for flushed in [5_u64, 60, 250, 800] {
            let directory = tempfile::tempdir().unwrap();
            let options = StoreOptions {
                max_compaction_rows: 2_000,
                max_compaction_input_rows: 12_000,
                ..inline_merges()
            };
            let bases = (0..10)
                .map(|n| small_rows(n * 2_000..n * 2_000 + 2_000, 1))
                .collect::<Vec<_>>();
            let mut table = table_of(directory.path(), options, &bases);
            let _left = super::super::merge_inputs::OpenInputs::leave(40);
            let (mut most, mut over_bases) = (Vec::new(), Vec::new());
            for cycle in 0..1_600_u64 {
                let rows = (0..flushed)
                    .map(|key| small_row((cycle * 7_919 + key * 1_603) % 20_000, cycle + 2))
                    .collect();
                table.ingest(rows).unwrap();
                table.flush().unwrap();
                table.merge_pile().unwrap();
                if cycle % 115 == 0 {
                    table.compact().unwrap();
                    table.reclaim_obsolete_segments().unwrap();
                }
                let segments = &table.manifest.segments;
                if cycle % 400 == 0 {
                    most.push(0);
                    over_bases.push(0);
                }
                let rows = segments.iter().map(|meta| meta.row_count).sum::<u64>();
                *most.last_mut().unwrap() = segments.len().max(*most.last().unwrap());
                *over_bases.last_mut().unwrap() =
                    rows.saturating_sub(20_000).max(*over_bases.last().unwrap());
            }
            let told =
                format!("{flushed} rows a flush: files {most:?}, rows not folded {over_bases:?}");
            assert!(most.iter().all(|files| *files <= 120), "{told}");
            assert!(most[3] <= most[1] + 20, "{told}");
            assert!(over_bases[3] <= over_bases[1] * 2, "{told}");
            assert_eq!(table.snapshot().scan().unwrap().len(), 20_000);
        }
    }

    /// A table so wide that a merge holds few of its files open, beside so
    /// many others that more than its pile's merges take arrive between two
    /// of its turns: every turn finds a deep pile, and its changes are folded
    /// all the same.
    #[test]
    fn a_deep_table_that_always_has_a_pile_is_folded() {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            max_compaction_rows: 500,
            max_compaction_input_rows: 3_000,
            ..inline_merges()
        };
        let bases = (0..4)
            .map(|n| small_rows(n * 500..n * 500 + 500, 1))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), options, &bases);
        let (mut folds, mut most) = (0, Vec::new());
        for cycle in 0..3_600_u64 {
            let rows = (0..5).map(|key| small_row((cycle * 7_919 + key * 397) % 2_000, cycle + 2));
            table.ingest(rows.collect()).unwrap();
            table.flush().unwrap();
            if cycle % 10 == 9 {
                // Eight open, as of a table with a thousand columns.
                super::super::pile::note_failure(directory.path(), 16, true);
                table.merge_pile().unwrap();
            }
            if cycle % 150 == 149 {
                super::super::pile::note_failure(directory.path(), 16, true);
                let is_base =
                    |index: &usize| super::super::pile::is_base(&table.manifest.segments, *index);
                let plan = table.compaction_step().unwrap().unwrap();
                folds += usize::from(plan.indices.iter().any(is_base));
                table.compact().unwrap();
            }
            table.reclaim_obsolete_segments().unwrap();
            if cycle % 1_200 == 0 {
                most.push(0);
            }
            let rows = table.manifest.segments.iter().map(|meta| meta.row_count);
            let unfolded = rows.sum::<u64>().saturating_sub(2_000);
            *most.last_mut().unwrap() = unfolded.max(*most.last().unwrap());
        }
        let files = table.segment_count();
        let told = format!("{folds} folds, rows not folded {most:?}, {files} files");
        assert!(folds >= 8, "{told}");
        assert!(most[2] <= most[1] + most[1] / 2, "{told}");
        assert_eq!(table.snapshot().scan().unwrap().len(), 2_000);
    }

    /// The check that a merge folds no segment into only some of those it
    /// lies over gives the answer its definition does.
    #[test]
    fn splitting_a_layer_is_told_as_it_is_defined() {
        use super::super::{CompactionCandidate, splits_a_layer};
        let mut state = 7_u64;
        let mut below = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let mut split = 0;
        for _ in 0..4_000 {
            let candidates = (0..usize::try_from(2 + below(8)).unwrap())
                .map(|index| {
                    let (first, version) = (below(20), below(6));
                    let key = |id| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
                    CompactionCandidate {
                        index,
                        size: 1,
                        row_count: 1,
                        minimum: key(first),
                        maximum: key(first + below(12)),
                        min_version: version,
                        max_version: version + below(3),
                        unique_keys: true,
                    }
                })
                .collect::<Vec<_>>();
            let selected = candidates
                .iter()
                .filter(|_| below(2) == 0)
                .collect::<Vec<_>>();
            let left_out = |candidate: &CompactionCandidate| {
                selected
                    .iter()
                    .all(|member| member.index != candidate.index)
            };
            let defined = selected.iter().any(|over| {
                selected.iter().any(|under| {
                    over.lies_over(under)
                        && candidates.iter().any(|left| {
                            left_out(left) && over.lies_over(left) && !under.lies_over(left)
                        })
                })
            });
            assert_eq!(splits_a_layer(&selected, &candidates), defined);
            split += usize::from(defined);
        }
        assert!(split > 100, "{split} of the layouts split a layer");
    }

    /// A merge cut down to what may be open leaves out segments that overlap
    /// its inputs. With rows of equal versions and deletes among them, the
    /// table still reads the same after every one.
    #[test]
    fn merges_cut_down_to_what_may_be_open_change_no_answer() {
        let mut narrowed = 0;
        for seed in 0..40_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut below = |bound: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % bound
            };
            let directory = tempfile::tempdir().unwrap();
            let segments = (0..30 + below(50))
                .map(|n| {
                    (0..2 + below(20))
                        .map(|_| {
                            let (key, version) = (1 + below(60), 1 + below(3));
                            wide_row(key, &format!("segment {n}"), version, below(4) == 0)
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            let mut table = table_of(directory.path(), inline_merges(), &segments);
            let before = table.snapshot().scan().unwrap();
            let left = super::super::merge_inputs::OpenInputs::leave(8);
            let mut passes = 0;
            while let Some(plan) = table.compaction_step().unwrap() {
                assert!(
                    plan.open.inputs <= 8,
                    "seed {seed}: {} open",
                    plan.open.inputs
                );
                narrowed += usize::from(plan.open.inputs == 8);
                table.options.background_compaction = seed % 2 == 1;
                if seed % 2 == 1 {
                    assert!(table.maintain().unwrap());
                    table.settle_background_merge();
                    assert_eq!(table.last_background_error, None);
                } else {
                    table.compact().unwrap();
                }
                passes += 1;
                assert!(passes < 200, "seed {seed}: the table never came to rest");
                assert_eq!(
                    table.snapshot().scan().unwrap(),
                    before,
                    "seed {seed}, merge {passes}"
                );
            }
            drop(left);
        }
        assert!(narrowed > 100, "{narrowed} merges cut down");
    }

    /// The plan is the same for the same segments, so a merge that fails is
    /// not simply planned again: one that ran out of descriptors makes the
    /// next narrower, any other is tried once more and then waits.
    #[test]
    fn a_merge_that_failed_is_not_repeated_as_it_was() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (0..100)
            .map(|n| small_rows(n * 10 + 1..n * 10 + 11, 1))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), StoreOptions::default(), &segments);
        let inputs = |table: &TableStore| {
            table
                .compaction_step()
                .unwrap()
                .map_or(0, |plan| plan.indices.len())
        };
        assert_eq!(inputs(&table), 100);
        // Its inputs lie side by side: it is another's descriptors that ran
        // out, and taking fewer would save none.
        let descriptors = StoreError::io("open", std::io::Error::from_raw_os_error(24));
        table.note_failed_rewrite(&descriptors, 100, 1, false);
        assert_eq!(inputs(&table), 100);
        table.note_failed_rewrite(&descriptors, 100, 1, false);
        assert_eq!(inputs(&table), 0, "the third waits");
        super::super::pile::let_failures_expire(directory.path());

        // After one that worked the count starts anew. A file that cannot be
        // read stops the merges as well.
        table.ingest(small_rows(1_001..1_002, 1)).unwrap();
        table.flush().unwrap();
        let run = |table: &mut TableStore| {
            assert!(table.maintain().unwrap(), "a merge runs");
            table.settle_background_merge();
        };
        let lost = directory.path().join(&table.manifest.segments[1].file_name);
        let elsewhere = directory.path().join("elsewhere");
        std::fs::rename(&lost, &elsewhere).unwrap();
        super::super::pile::note_success(directory.path(), true);
        for _ in 0..2 {
            run(&mut table);
            assert!(table.last_background_error.is_some());
            assert_eq!(table.manifest.segments.len(), 101);
        }
        assert!(!table.maintain().unwrap(), "the third waits");
        assert_eq!(table.pile_files().unwrap(), 0);
        std::fs::rename(&elsewhere, &lost).unwrap();
        // Nothing is given up for good.
        super::super::pile::let_failures_expire(directory.path());
        assert_eq!(table.pile_files().unwrap(), 101);
        run(&mut table);
        assert_eq!(table.manifest.segments.len(), 1);
        assert_eq!(
            visible_ids(&table.snapshot()),
            (1..=1_001).collect::<Vec<u64>>()
        );
    }

    /// A merge whose thread ended without a result failed as well, and a
    /// table that closes with one says so: a stream closes its tables every
    /// cycle, so it is there that most failures are seen.
    #[test]
    fn a_merge_whose_thread_ended_counts_as_failed_when_the_table_closes() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (0..100)
            .map(|n| small_rows(n * 10 + 1..n * 10 + 11, 1))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), StoreOptions::default(), &segments);
        for _ in 0..2 {
            assert!(table.compaction_step().unwrap().is_some());
            let (sender, receiver) = std::sync::mpsc::channel();
            table.background = Some(BackgroundMerge {
                worker: Some(std::thread::spawn(move || drop(sender))),
                receiver,
                stop: Arc::default(),
                writes: std::sync::Weak::new(),
                number: 0,
                ids: 0..0,
                input_files: Vec::new(),
                depth: 1,
                upgrade: None,
                for_fewer_files: false,
                divides: false,
            });
            table.settle_background_merge();
            assert!(table.last_background_error.is_some());
        }
        assert!(
            table.compaction_step().unwrap().is_none(),
            "the third waits"
        );
    }

    /// Of files that overlap, half as many are open in the next merge when
    /// one ran out of descriptors, until that has been forgotten.
    #[test]
    fn a_merge_that_ran_out_of_descriptors_is_followed_by_a_narrower_one() {
        let directory = tempfile::tempdir().unwrap();
        let segments = (1..=100)
            .map(|version| small_rows(1..6, version))
            .collect::<Vec<_>>();
        let mut table = table_of(directory.path(), StoreOptions::default(), &segments);
        let depth = |table: &TableStore| table.compaction_step().unwrap().unwrap().open.inputs;
        let first = depth(&table);
        let descriptors = StoreError::io("open", std::io::Error::from_raw_os_error(24));
        table.note_failed_rewrite(&descriptors, first, first, false);
        assert_eq!(depth(&table), first / 2);
        table.note_failed_rewrite(&descriptors, first / 2, first / 2, false);
        assert_eq!(depth(&table), first / 4);
        super::super::pile::let_failures_expire(directory.path());
        assert_eq!(depth(&table), first);
    }

    /// Any layout of small segments - overlapping or not, with deletes and
    /// rows of equal versions - reads the same after every merge.
    #[test]
    fn random_layouts_read_the_same_after_every_merge() {
        let mut planned = 0;
        for seed in 0..60_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut below = |bound: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % bound
            };
            let directory = tempfile::tempdir().unwrap();
            let count = 20 + below(100);
            let segments = (0..count)
                .map(|n| {
                    let base = if below(4) == 0 { below(count) } else { n } * 20;
                    (0..=below(19))
                        .map(|_| {
                            let key = base + 1 + below(20);
                            let (version, deleted) = (1 + below(3), below(5) == 0);
                            wide_row(key, &format!("segment {n}"), version, deleted)
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            let options = StoreOptions {
                max_compaction_output_bytes: small_row(1, 1).estimated_bytes()
                    * (50 + usize::try_from(below(500)).unwrap()),
                ..inline_merges()
            };
            let mut table = table_of(directory.path(), options, &segments);
            let before = table.snapshot().scan().unwrap();
            let mut passes = 0;
            loop {
                let neighbours = super::super::pile::neighbours(
                    &table.manifest.segments,
                    &table.weights(),
                    options.compaction_fan_in,
                    options.compaction_file_pressure,
                );
                if let Some(neighbours) = neighbours {
                    assert_closed(&table, &neighbours);
                    planned += 1;
                }
                // Half of the layouts merge as a stream's tables do.
                table.options.background_compaction = seed % 2 == 1;
                let merged = if seed % 2 == 1 {
                    let merged = table.maintain().unwrap();
                    table.settle_background_merge();
                    assert_eq!(table.last_background_error, None);
                    merged
                } else {
                    table.compact().unwrap().input_segments() > 0
                };
                if !merged {
                    break;
                }
                passes += 1;
                assert!(passes < 500, "seed {seed}: the table never came to rest");
                assert_eq!(
                    table.snapshot().scan().unwrap(),
                    before,
                    "seed {seed}, merge {passes}"
                );
            }
        }
        assert!(planned > 60, "{planned} merges for fewer files planned");
    }

    /// Set for the child process the crash test below runs.
    #[cfg(feature = "failpoints")]
    const CRASH_DIRECTORY: &str = "PINTAIL_FEWER_FILES_CRASH_DIRECTORY";

    #[cfg(feature = "failpoints")]
    fn merge_in_the_background(table: &mut TableStore) {
        assert!(
            (table.merge_pile().unwrap() || table.maintain().unwrap()),
            "a merge runs"
        );
        while table.maintain().unwrap() {
            std::thread::yield_now();
        }
    }

    #[cfg(feature = "failpoints")]
    #[test]
    #[ignore = "child process with an isolated failpoint configuration"]
    fn crash_worker() {
        let Some(directory) = std::env::var_os(CRASH_DIRECTORY) else {
            return;
        };
        let mut table =
            TableStore::open(&directory, wide_schema(), StoreOptions::default()).unwrap();
        // The failpoint aborts the process somewhere in here.
        merge_in_the_background(&mut table);
        panic!("the merge finished without reaching its failpoint");
    }

    /// A process killed at any step of a merge of many files - with the
    /// outputs unpublished, published, or half of the inputs deleted -
    /// reopens to the same rows and no stray file, and finishes the merge.
    #[cfg(feature = "failpoints")]
    #[test]
    fn a_crash_at_each_step_of_a_merge_of_many_files_recovers() {
        for (site, published) in [
            ("store.merge.after_reserve", false),
            ("store.merge.before_publish", false),
            ("store.merge.after_publish", true),
            ("store.reclaim.after_delete", true),
            ("store.reclaim.after_delete@60", true),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let mut segments = (0..120)
                .map(|n| small_rows(n * 10 + 1..n * 10 + 11, 1))
                .collect::<Vec<_>>();
            // A deleted row and a changed one, over two of the files.
            segments.push(vec![
                wide_row(15, "a body", 2, true),
                wide_row(25, "changed", 2, false),
            ]);
            let table = table_of(directory.path(), StoreOptions::default(), &segments);
            let expected = table.snapshot().scan().unwrap();
            assert_eq!(expected.len(), 1_199);
            drop(table);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "store::lifecycle_tests::piles::crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("PINTAIL_FAILPOINT", site)
                .env(CRASH_DIRECTORY, directory.path())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{site}: the child did not stop");
            assert!(stderr.contains(": aborting"), "{site}: {stderr}");
            let mut reopened =
                TableStore::open(directory.path(), wide_schema(), StoreOptions::default()).unwrap();
            assert_eq!(
                reopened.snapshot().scan().unwrap(),
                expected,
                "{site}: rows after the crash"
            );
            assert_eq!(
                reopened.segment_count(),
                if published { 1 } else { 121 },
                "{site}"
            );
            assert_eq!(
                segment_files(directory.path()),
                reopened.segment_count(),
                "{site}: stray files"
            );
            if !published {
                merge_in_the_background(&mut reopened);
            }
            assert_eq!(reopened.segment_count(), 1, "{site}");
            assert_eq!(
                reopened.snapshot().scan().unwrap(),
                expected,
                "{site}: rows once merged"
            );
            assert_eq!(segment_files(directory.path()), 1, "{site}");
        }
    }
}

/// One slice of a round that cannot be read fails that scan with its own
/// error, pulled or folded. The scans beside it, and those after it, have
/// all their rows.
#[test]
fn a_slice_that_cannot_be_read_fails_its_own_round_alone() {
    let open = |damaged: bool| {
        let directory = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            block_rows: 16,
            background_compaction: false,
            ..StoreOptions::default()
        };
        let mut table = TableStore::open(directory.path(), keyed_schema(), options).unwrap();
        for part in 0..12 {
            let rows = (part * 100..part * 100 + 100).map(|id| keyed_row(id, 1, false));
            table.ingest(rows.collect()).unwrap();
            table.flush().unwrap();
        }
        assert_eq!(table.manifest.segments.len(), 12);
        if damaged {
            let segment = &table.manifest.segments[6].file_name;
            let segment = directory.path().join(segment);
            let mut bytes = std::fs::read(&segment).unwrap();
            // Its first half: some of every column's blocks.
            let half = bytes.len() / 2;
            bytes[60..half].iter_mut().for_each(|byte| *byte ^= 0xff);
            std::fs::write(&segment, bytes).unwrap();
        }
        (directory, table)
    };
    let key = |id| PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
    let read = |table: &TableSnapshot, folded: bool| -> Result<usize, StoreError> {
        let mut stream = table
            .scan_projected_range_stream(&key(0), &key(u64::MAX), &[1])?
            .expect("a direct scan");
        let mut rows = 0;
        loop {
            let round = if folded {
                stream.fold_column_chunks(12, usize::MAX, None, &|| true, &|chunk, _, _| {
                    chunk.row_count()
                })?
            } else {
                None
            };
            let read = match round {
                Some(round) => round,
                None => stream
                    .next_column_chunks(12, usize::MAX)?
                    .iter()
                    .map(ProjectedColumnChunk::row_count)
                    .collect(),
            };
            if read.is_empty() {
                return Ok(rows);
            }
            rows += read.iter().sum::<usize>();
        }
    };
    let (_damaged, broken) = open(true);
    let (_whole, whole) = open(false);
    let (broken, whole) = (broken.snapshot(), whole.snapshot());
    // Many more rounds fail than there are places to lose.
    let rounds = 4 * crate::projected_scan_width() + 8;
    std::thread::scope(|scope| {
        for folded in [false, true] {
            let (broken, whole, read) = (&broken, &whole, &read);
            scope.spawn(move || {
                for _ in 0..rounds {
                    let failed = read(broken, folded);
                    assert!(
                        matches!(failed, Err(StoreError::CorruptSegment { .. })),
                        "folded {folded}: {failed:?}"
                    );
                }
            });
            scope.spawn(move || {
                for _ in 0..rounds {
                    assert_eq!(read(whole, folded).unwrap(), 1_200, "folded {folded}");
                }
            });
        }
    });
    assert_eq!(read(&whole, true).unwrap(), 1_200);
}
