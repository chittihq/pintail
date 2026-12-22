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
        worker,
        receiver,
        input_files: Vec::new(),
        upgrade: None,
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
        worker,
        receiver,
        input_files: inputs
            .iter()
            .map(|segment| segment.file_name.clone())
            .collect(),
        upgrade: None,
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
