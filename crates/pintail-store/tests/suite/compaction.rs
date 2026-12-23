use std::collections::BTreeMap;

use pintail_store::{StoreOptions, TableStore};
use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};
use rand::{Rng, SeedableRng, rngs::StdRng};

#[test]
fn full_size_tier_compaction_collapses_versions_and_reclaims_after_snapshots_release() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 4,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    for batch in [
        vec![row(1, "old", 1, false), row(2, "remove", 1, false)],
        vec![row(1, "new", 3, false), row(3, "remove", 1, false)],
        vec![row(1, "stale", 2, false), row(2, "gone", 4, true)],
        vec![row(3, "gone", 2, true), row(4, "keep", 1, false)],
    ] {
        table.ingest(batch).expect("ingest");
        table.flush().expect("flush");
    }

    let expected = vec![row(1, "new", 3, false), row(4, "keep", 1, false)];
    let pinned = table.snapshot();
    assert_eq!(pinned.scan().expect("pre-compaction scan"), expected);
    let status = table.compaction_status().expect("compaction status");
    assert_eq!(status.eligible_segments(), 4);
    assert!(status.debt_bytes() > 0);

    let outcome = table.compact().expect("compact");
    assert_eq!(outcome.input_segments(), 4);
    assert_eq!(outcome.output_rows(), 2);
    assert_eq!(table.snapshot().scan().expect("compacted scan"), expected);
    assert_eq!(
        outcome
            .output_path()
            .map(std::fs::read)
            .transpose()
            .expect("compacted segment")
            .map(|bytes| block_compressions(&bytes)),
        Some(vec![2]),
        "a full merge writes the coldest tier with zstd"
    );

    assert_eq!(
        table.reclaim_obsolete_segments().expect("pinned reclaim"),
        0
    );
    drop(pinned);
    assert_eq!(
        table.reclaim_obsolete_segments().expect("released reclaim"),
        4
    );
    assert_eq!(segment_count(directory.path()), 1);
    drop(table);

    let reopened = TableStore::open(directory.path(), schema(), options).expect("reopen");
    assert_eq!(reopened.snapshot().scan().expect("reopen scan"), expected);
}

#[test]
fn partial_compaction_retains_tombstones_that_suppress_unmerged_versions() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 2,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    for batch in [
        vec![row(1, "aaaa", 1, false)],
        vec![row(1, "bbbb", 3, true)],
        vec![row(1, "cccc", 0, false)],
    ] {
        table.ingest(batch).expect("ingest");
        table.flush().expect("flush");
    }
    assert_eq!(
        table.snapshot().scan().expect("scan"),
        [] as [pintail_types::StoredRow; 0]
    );

    let outcome = table.compact().expect("partial compact");
    assert_eq!(outcome.input_segments(), 2);
    assert_eq!(outcome.output_rows(), 1, "partial merge retains tombstone");
    assert_eq!(
        table.snapshot().scan().expect("partial scan"),
        [] as [pintail_types::StoredRow; 0]
    );

    let outcome = table.compact().expect("full compact");
    assert_eq!(outcome.input_segments(), 2);
    assert_eq!(outcome.output_rows(), 0, "full merge drops tombstone");
    assert_eq!(
        table.snapshot().scan().expect("full scan"),
        [] as [pintail_types::StoredRow; 0]
    );
}

#[test]
fn compaction_partitions_output_at_the_configured_row_bound() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 2,
        max_compaction_rows: 2,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    for batch in [
        vec![row(1, "old", 1, false), row(2, "first", 1, false)],
        vec![row(1, "new", 2, false), row(3, "second", 1, false)],
    ] {
        table.ingest(batch).expect("ingest");
        table.flush().expect("flush");
    }

    let status = table.compaction_status().expect("compaction status");
    assert_eq!(status.segment_count(), 2);
    assert_eq!(status.eligible_segments(), 2);
    assert!(status.debt_bytes() > 0);
    let outcome = table.compact().expect("bounded compact");
    assert_eq!(outcome.input_segments(), 2);
    assert_eq!(outcome.output_rows(), 3);
    assert_eq!(
        table.reclaim_obsolete_segments().expect("reclaim inputs"),
        2
    );
    assert_eq!(segment_count(directory.path()), 2);
    assert_eq!(
        table.snapshot().scan().expect("scan deferred segments"),
        vec![
            row(1, "new", 2, false),
            row(2, "first", 1, false),
            row(3, "second", 1, false),
        ]
    );
}

#[test]
fn compaction_defers_candidates_above_the_input_row_bound() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 2,
        max_compaction_input_rows: 3,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    for batch in [
        vec![row(1, "old", 1, false), row(2, "first", 1, false)],
        vec![row(1, "new", 2, false), row(3, "second", 1, false)],
    ] {
        table.ingest(batch).expect("ingest");
        table.flush().expect("flush");
    }

    assert_eq!(
        table
            .compaction_status()
            .expect("bounded status")
            .eligible_segments(),
        0
    );
    assert_eq!(
        table.compact().expect("bounded compact").input_segments(),
        0
    );
    assert_eq!(
        table.snapshot().scan().expect("scan deferred segments"),
        vec![
            row(1, "new", 2, false),
            row(2, "first", 1, false),
            row(3, "second", 1, false),
        ]
    );
}

#[test]
fn flush_sized_segments_still_compact_under_default_bounds() {
    // A memtable flush produces segments far larger than any hand-written
    // test batch. Bounds below that size reject every window and compaction
    // silently stops running, so keep a case whose segments are realistic.
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 2,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    // Overlapping key windows, so a merge has versions to collapse, and
    // 60_000 rows per candidate pair — more than a hand-written batch and
    // more than the bound that used to reject every window.
    for batch in 0..8_u64 {
        let start = batch * 10_000;
        let rows = (start..start + 30_000)
            .map(|id| row(id, &format!("batch-{batch}"), batch, false))
            .collect();
        table.ingest(rows).expect("bulk ingest");
        table.flush().expect("flush");
    }

    let before = table
        .compaction_status()
        .expect("status before")
        .segment_count();
    assert_eq!(before, 8);
    let outcome = table.compact().expect("compact");
    assert_eq!(
        outcome.input_segments(),
        2,
        "flush-sized segments must remain eligible for compaction"
    );
    assert!(
        table
            .compaction_status()
            .expect("status after")
            .segment_count()
            < before,
        "a merge must reduce the live segment count"
    );
    let rows = table.snapshot().scan().expect("scan");
    assert_eq!(rows.len(), 100_000);
    assert_eq!(rows[0].values()[1], Value::Utf8("batch-0".into()));
    assert_eq!(rows[99_999].values()[1], Value::Utf8("batch-7".into()));
}

#[test]
fn disjoint_segments_consolidate_only_under_file_pressure() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let relaxed = StoreOptions {
        compaction_fan_in: 2,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), relaxed).expect("open");
    for batch in 0..4_u64 {
        table
            .ingest(vec![
                row(batch * 10, "left", 1, false),
                row(batch * 10 + 1, "right", 1, false),
            ])
            .expect("ingest");
        table.flush().expect("flush");
    }
    let expected = table.snapshot().scan().expect("scan before");
    assert_eq!(expected.len(), 8);
    assert_eq!(
        table
            .compact()
            .expect("no-pressure compact")
            .input_segments(),
        0,
        "disjoint files stay separate while the manifest is small"
    );
    drop(table);

    let pressured = StoreOptions {
        compaction_fan_in: 2,
        compaction_file_pressure: 4,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), pressured).expect("reopen");
    assert_eq!(
        table.compact().expect("pressured compact").input_segments(),
        4,
        "file pressure consolidates every key-adjacent neighbour an output holds"
    );
    assert_eq!(table.snapshot().scan().expect("scan after"), expected);
    assert_eq!(
        table
            .compaction_status()
            .expect("status after")
            .segment_count(),
        1
    );
}

#[test]
fn compaction_defers_when_free_space_cannot_cover_the_merge() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 2,
        compaction_disk_reserve_bytes: u64::MAX,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    for batch in [
        vec![row(1, "old", 1, false), row(2, "first", 1, false)],
        vec![row(1, "new", 2, false), row(3, "second", 1, false)],
    ] {
        table.ingest(batch).expect("ingest");
        table.flush().expect("flush");
    }

    assert_eq!(
        table
            .compaction_status()
            .expect("status")
            .eligible_segments(),
        2,
        "the merge is still planned; only running it is deferred"
    );
    let outcome = table.compact().expect("deferred compact");
    assert_eq!(outcome.input_segments(), 0);
    assert_eq!(
        outcome.deferred_reason(),
        Some("free disk space cannot cover the planned merge")
    );
    assert_eq!(
        table.snapshot().scan().expect("scan unmerged segments"),
        vec![
            row(1, "new", 2, false),
            row(2, "first", 1, false),
            row(3, "second", 1, false),
        ],
        "merge-on-read still resolves the unmerged segments"
    );
}

#[test]
fn pinned_snapshot_segments_survive_writer_drop_and_reopen() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 2,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    for batch in [vec![row(1, "old", 1, false)], vec![row(1, "new", 2, false)]] {
        table.ingest(batch).expect("ingest");
        table.flush().expect("flush");
    }
    let pinned = table.snapshot();
    table.compact().expect("compact");
    assert_eq!(segment_count(directory.path()), 3);
    drop(table);

    let reopened = TableStore::open(directory.path(), schema(), options).expect("reopen");
    assert_eq!(
        pinned.scan().expect("scan snapshot across writer reopen"),
        vec![row(1, "new", 2, false)]
    );
    assert_eq!(
        segment_count(directory.path()),
        3,
        "reopen preserves segments owned by a live snapshot"
    );
    drop(pinned);
    drop(reopened);

    let _reopened = TableStore::open(directory.path(), schema(), options).expect("reopen again");
    assert_eq!(
        segment_count(directory.path()),
        1,
        "a later reopen removes files after the snapshot releases"
    );
}

#[cfg(unix)]
#[test]
fn snapshot_pins_use_canonical_identity_across_symlinked_reopen() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().expect("temporary parent directory");
    let physical = parent.path().join("physical-table");
    let alias = parent.path().join("table-alias");
    std::fs::create_dir(&physical).expect("physical table directory");
    symlink(&physical, &alias).expect("table symlink");
    let options = StoreOptions {
        compaction_fan_in: 2,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(&physical, schema(), options).expect("open");
    for batch in [vec![row(1, "old", 1, false)], vec![row(1, "new", 2, false)]] {
        table.ingest(batch).expect("ingest");
        table.flush().expect("flush");
    }
    let pinned = table.snapshot();
    table.compact().expect("compact");
    drop(table);

    let _reopened = TableStore::open(&alias, schema(), options).expect("reopen through symlink");
    assert_eq!(
        pinned.scan().expect("scan pinned symlink identity"),
        vec![row(1, "new", 2, false)]
    );
    assert_eq!(
        segment_count(&physical),
        3,
        "canonical snapshot identity protects retired files"
    );
}

#[test]
fn arbitrary_version_and_tombstone_interleavings_match_a_naive_reference() {
    for seed in 0..96 {
        check_random_compaction(seed);
    }
}

fn check_random_compaction(seed: u64) {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 4,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    let mut random = StdRng::seed_from_u64(seed);
    let mut reference = BTreeMap::new();
    let segment_count = random.random_range(4..=8);
    let mut event = 0_u64;
    for _ in 0..segment_count {
        let mut batch = Vec::new();
        for _ in 0..random.random_range(8..=40) {
            event += 1;
            let id = random.random_range(0..16);
            let deleted = random.random_ratio(1, 5);
            let version = random.random_range(0..=128) * 1_000 + event;
            let value = row(id, &format!("event-{event}-v{version}"), version, deleted);
            if reference
                .get(&id)
                .is_none_or(|current: &StoredRow| value.version() >= current.version())
            {
                reference.insert(id, value.clone());
            }
            batch.push(value);
        }
        table.ingest(batch).expect("random ingest");
        table.flush().expect("random flush");
    }
    let expected = reference
        .into_values()
        .filter(|row| !row.is_deleted())
        .collect::<Vec<_>>();
    assert_eq!(
        table.snapshot().scan().expect("before compact"),
        expected,
        "seed {seed} before compaction"
    );

    for pass in 0..16 {
        let outcome = table.compact().expect("random compact");
        if outcome.input_segments() == 0 {
            break;
        }
        assert_eq!(
            table.snapshot().scan().expect("after compact"),
            expected,
            "seed {seed} after compaction pass {pass}"
        );
    }
    drop(table);
    let reopened = TableStore::open(directory.path(), schema(), options).expect("random reopen");
    assert_eq!(
        reopened.snapshot().scan().expect("after reopen"),
        expected,
        "seed {seed} after reopen"
    );
}

fn schema() -> TableSchema {
    TableSchema::new(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "label", DataType::Utf8, false),
        ],
    )
    .expect("schema")
}

fn row(id: u64, label: &str, version: u64, deleted: bool) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
        vec![Value::UInt64(id), Value::Utf8(label.into())],
        version,
        deleted,
    )
}

fn segment_count(directory: &std::path::Path) -> usize {
    std::fs::read_dir(directory)
        .expect("table directory")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|value| value == "ptseg")
        })
        .count()
}

fn block_compressions(bytes: &[u8]) -> Vec<u8> {
    let column_count = read_u32(bytes, 26) as usize;
    let mut position = 34;
    let mut compressions = Vec::new();
    for _ in 0..column_count {
        position += 5;
        let block_count = take_u32(bytes, &mut position);
        for _ in 0..block_count {
            let block_length = take_u32(bytes, &mut position) as usize;
            let block = &bytes[position..position + block_length];
            let mut block_position = 4;
            skip_bytes(block, &mut block_position);
            block_position += 1;
            compressions.push(block[block_position]);
            position += block_length;
            position += 8;
        }
    }
    compressions.sort_unstable();
    compressions.dedup();
    compressions
}

fn skip_bytes(bytes: &[u8], position: &mut usize) {
    let length = take_u32(bytes, position) as usize;
    *position += length;
}

fn take_u32(bytes: &[u8], position: &mut usize) -> u32 {
    let value = read_u32(bytes, *position);
    *position += 4;
    value
}

fn read_u32(bytes: &[u8], position: usize) -> u32 {
    u32::from_le_bytes(bytes[position..position + 4].try_into().expect("u32"))
}

#[test]
fn background_compaction_merges_while_ingest_continues() {
    let directory = tempfile::tempdir().expect("temporary table directory");
    let options = StoreOptions {
        compaction_fan_in: 4,
        // Tiny memtable so every batch flushes a segment and the ingest
        // path itself drives spawn/poll.
        memtable_bytes: 1,
        background_compaction: true,
        ..StoreOptions::default()
    };
    let mut table = TableStore::open(directory.path(), schema(), options).expect("open");
    let mut expected: BTreeMap<u64, String> = BTreeMap::new();
    let mut version = 0_u64;
    // Keep ingesting until a background merge publishes (the manifest holds
    // fewer segments than flushes produced), bounded by a deadline.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut batches = 0_u64;
    let mut merged = false;
    while std::time::Instant::now() < deadline {
        version += 1;
        batches += 1;
        let key = batches % 37;
        let value = format!("value-{batches}");
        table
            .ingest(vec![row(key, &value, version, false)])
            .expect("ingest");
        expected.insert(key, value);
        let status = table.compaction_status().expect("status");
        if batches > 8 && (status.segment_count() as u64) < batches {
            merged = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(merged, "a background merge never published");
    // Let any in-flight merge publish through further ingest polls, then
    // verify every key reads back its latest value: nothing lost across
    // the manifest swaps.
    for _ in 0..200 {
        version += 1;
        table
            .ingest(vec![row(0, "settle", version, false)])
            .expect("settle ingest");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    expected.insert(0, "settle".to_owned());
    let rows = table.snapshot().scan().expect("scan after merges");
    let read: BTreeMap<u64, String> = rows
        .iter()
        .map(|stored| {
            let KeyPart::UInt64(key) = stored.key().parts()[0] else {
                panic!("unexpected key shape");
            };
            let Value::Utf8(text) = &stored.values()[1] else {
                panic!("unexpected value shape");
            };
            (key, text.clone())
        })
        .collect();
    assert_eq!(read, expected);
    drop(table);
    let reopened = TableStore::open(directory.path(), schema(), options).expect("reopen");
    let rows = reopened.snapshot().scan().expect("reopen scan");
    let reopened_values: BTreeMap<u64, String> = rows
        .iter()
        .map(|stored| {
            let KeyPart::UInt64(key) = stored.key().parts()[0] else {
                panic!("unexpected key shape");
            };
            let Value::Utf8(text) = &stored.values()[1] else {
                panic!("unexpected value shape");
            };
            (key, text.clone())
        })
        .collect();
    assert_eq!(reopened_values, expected);
}
