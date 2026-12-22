//! Rows of one key at one version in several segments: the one written last
//! is the row, for every way of reading the table and whatever is merged.
//! A polling cycle writes all its rows at one version, so a row it copied
//! and then found changed or deleted is exactly that.

use super::*;
use pintail_types::{Column, DataType, Value};

fn schema(key_mode: KeyMode) -> TableSchema {
    TableSchema::with_key_mode(
        1,
        vec![
            Column::new(1, "id", DataType::UInt64, false),
            Column::new(2, "body", DataType::Utf8, false),
        ],
        key_mode,
    )
    .unwrap()
}

fn row(id: u64, body: &str, version: u64, deleted: bool) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
        vec![Value::UInt64(id), Value::Utf8(body.into())],
        version,
        deleted,
    )
}

fn options(fan_in: usize) -> StoreOptions {
    StoreOptions {
        block_rows: 16,
        background_compaction: false,
        compaction_fan_in: fan_in,
        compaction_file_pressure: 6,
        ..StoreOptions::default()
    }
}

/// A table of one segment per batch, none of them merged.
fn table(directory: &Path, key_mode: KeyMode, batches: &[Vec<StoredRow>]) -> TableStore {
    let mut table = TableStore::open(directory, schema(key_mode), options(1_000)).unwrap();
    for batch in batches {
        table.ingest(batch.clone()).unwrap();
        table.flush().unwrap();
    }
    table.options = options(4);
    table
}

/// The rule itself: of a key's rows the greatest version's, and of equal
/// versions the one written last.
fn written(batches: &[Vec<StoredRow>]) -> Vec<StoredRow> {
    let mut rows = BTreeMap::new();
    for row in batches.iter().flatten() {
        apply_latest(&mut rows, row.clone());
    }
    rows.into_values().filter(|row| !row.is_deleted()).collect()
}

/// Reads the table every way it can be read.
fn assert_reads(table: &TableStore, expected: &[StoredRow], state: &str) {
    let snapshot = table.snapshot();
    assert_eq!(snapshot.scan().unwrap(), expected, "scan {state}");
    let Some((start, end)) = snapshot.key_bounds() else {
        assert!(expected.is_empty(), "no key bounds {state}");
        return;
    };
    let values = expected
        .iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>();
    let ranged = snapshot
        .scan_projected_range(&start, &end, &[1, 2])
        .unwrap();
    assert_eq!(
        ranged
            .rows
            .into_iter()
            .map(|row| row.values)
            .collect::<Vec<_>>(),
        values,
        "projected range {state}"
    );
    // With the key named the stream may layer segments over their bases;
    // without it every cluster is merged row by row.
    for overlay in [true, false] {
        let mut stream = snapshot
            .scan_projected_range_stream_unbuffered(&start, &end, &[1, 2], &[])
            .unwrap();
        if overlay {
            stream.enable_memtable_overlay(&[1]);
        }
        let mut streamed = Vec::new();
        while let Some(chunk) = stream.next_chunk(usize::MAX).unwrap() {
            streamed.extend(chunk.into_rows());
        }
        assert_eq!(streamed, values, "stream, overlay {overlay} {state}");
    }
    let [Value::UInt64(_), ..] = values.first().map_or(&[][..], Vec::as_slice) else {
        return;
    };
    for id in 0..12 {
        let key = PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap();
        let found = snapshot.get(&key).unwrap().map(|row| row.values().to_vec());
        let wanted = expected
            .iter()
            .find(|row| row.key() == &key)
            .map(|row| row.values().to_vec());
        assert_eq!(found, wanted, "key {id} {state}");
    }
}

fn merge_to_the_end(table: &mut TableStore, expected: &[StoredRow]) {
    let mut passes = 0;
    while table.compact().unwrap().input_segments() > 0 {
        passes += 1;
        assert_reads(table, expected, &format!("after merge {passes}"));
        assert!(passes < 40, "merges that never settle");
    }
    assert!(passes > 0, "nothing was merged");
}

#[test]
fn a_delete_at_the_version_of_the_row_it_deletes_survives_merges() {
    // Copied, then found gone from the source in the same cycle: the small
    // segment of deletes sorts before the copy by size and by first key.
    let directory = tempfile::tempdir().unwrap();
    let batches = [
        (0..500).map(|id| row(id, "copied", 5, false)).collect(),
        vec![row(0, "copied", 5, true), row(3, "copied", 5, true)],
    ];
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    let expected = written(&batches);
    assert_eq!(expected.len(), 498);
    assert_reads(&table, &expected, "before any merge");
    merge_to_the_end(&mut table, &expected);
}

/// Five segments of like size, of which a pass takes the four smallest: the
/// one it leaves is the last, then one in the middle. Key 500 is only in the
/// first and the third, so the third's row must not be passed by the first's.
#[test]
fn a_merge_of_some_segments_does_not_pass_the_one_it_leaves() {
    for sizes in [[100, 101, 102, 103, 104], [100, 101, 130, 102, 103]] {
        let directory = tempfile::tempdir().unwrap();
        let batches = sizes
            .iter()
            .enumerate()
            .map(|(batch, rows)| {
                (0..*rows)
                    .chain((batch % 2 == 0 && batch < 4).then_some(500))
                    .map(|id| row(id, &format!("batch {batch}"), 5, false))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut table = table(directory.path(), KeyMode::Primary, &batches);
        let expected = written(&batches);
        assert_reads(&table, &expected, "before any merge");
        merge_to_the_end(&mut table, &expected);
    }
}

/// The later segment holds older rows too, so it sorts first by age; at the
/// version both hold it is still the one that wins.
#[test]
fn a_later_segment_with_older_rows_wins_at_the_version_both_hold() {
    let directory = tempfile::tempdir().unwrap();
    let batches = [
        (0..60).map(|id| row(id, "first", 5, false)).collect(),
        (0..200)
            .map(|id| row(id, "second", if id < 50 { 5 } else { 3 }, false))
            .collect::<Vec<_>>(),
    ];
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    let expected = written(&batches);
    assert_reads(&table, &expected, "before any merge");
    merge_to_the_end(&mut table, &expected);
}

#[test]
fn a_change_in_memory_wins_over_a_stored_one_of_its_version() {
    let directory = tempfile::tempdir().unwrap();
    let mut batches = vec![
        (0..64).map(|id| row(id, "copied", 5, false)).collect(),
        (0..40)
            .map(|id| row(id, "again", 5, false))
            .collect::<Vec<_>>(),
    ];
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    let unflushed = vec![row(1, "last", 5, false), row(2, "again", 5, true)];
    table.ingest(unflushed.clone()).unwrap();
    batches.push(unflushed);
    assert_reads(&table, &written(&batches), "with rows in memory");
}

/// A published merge that would carry a row past one it ties with is
/// discarded, and the table answers from the inputs.
#[test]
fn a_merge_that_would_change_a_tie_is_not_published() {
    let directory = tempfile::tempdir().unwrap();
    let batches = ["first", "second", "third"].map(|body| {
        (0..32)
            .map(|id| row(id, body, 5, false))
            .collect::<Vec<_>>()
    });
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    run(&mut table, &[0, 2]);
    assert_eq!(table.manifest.segments.len(), 3);
    assert_reads(&table, &written(&batches), "after the refused merge");
}

/// Merges the segments at `indices` as the background thread does, and
/// publishes the result as the writer does.
fn run(table: &mut TableStore, indices: &[usize]) {
    let inputs = indices
        .iter()
        .map(|index| table.manifest.segments[*index].clone())
        .collect::<Vec<_>>();
    let drops = merge_drops_tombstones(&table.manifest.segments, indices);
    let id_base = table.reserve_segment_ids(&MERGE_SITES).unwrap();
    let outputs = run_background_merge(
        &table.directory,
        &table.schema,
        table.options,
        &inputs,
        segment::Compression::AdaptiveLz4,
        drops,
        None,
        id_base,
        &std::sync::atomic::AtomicBool::new(false),
        &mut crate::maintenance::MergeTicket::queue(0, true),
    )
    .unwrap();
    let files = inputs
        .iter()
        .map(|meta| meta.file_name.clone())
        .collect::<Vec<_>>();
    table.publish_merge(&files, vec![outputs], None).unwrap();
}

/// A copy in four segments side by side and, over all four, two segments of
/// changes at one later version, the second taking back some of the first's.
fn copy_and_changes_of_one_later_version() -> Vec<Vec<StoredRow>> {
    let mut batches = (0..4)
        .map(|part| {
            (part * 100..(part + 1) * 100)
                .map(|id| row(id, "copied", 1, false))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    for (body, step) in [("again", 5), ("last", 10)] {
        batches.push(
            (step..400)
                .step_by(usize::try_from(step).unwrap())
                .map(|id| row(id, body, 5, (id / 10) % 2 == u64::from(body == "last")))
                .collect(),
        );
    }
    batches
}

#[test]
fn a_merge_of_one_key_range_keeps_the_later_rows() {
    let directory = tempfile::tempdir().unwrap();
    let batches = copy_and_changes_of_one_later_version();
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    // Room for two of the four beside the changes, never for all, and none
    // merged only for being of one size.
    table.options.max_compaction_input_rows = 300;
    table.options.compaction_fan_in = 1_000;
    let plan = table.compaction_step().unwrap().expect("a merge");
    assert!(plan.window.is_some(), "the merge takes a range of keys");
    let expected = written(&batches);
    assert_reads(&table, &expected, "before any merge");
    merge_to_the_end(&mut table, &expected);
}

#[test]
fn background_merges_keep_the_later_rows() {
    let directory = tempfile::tempdir().unwrap();
    let batches = [
        (0..500).map(|id| row(id, "copied", 5, false)).collect(),
        vec![row(0, "copied", 5, true), row(3, "again", 5, false)],
        (0..90).map(|id| row(id, "third", 5, id == 7)).collect(),
        (2..95).map(|id| row(id, "fourth", 5, id == 9)).collect(),
        (400..500)
            .map(|id| row(id, "fifth", 5, id == 450))
            .collect::<Vec<_>>(),
    ];
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    table.options.background_compaction = true;
    let expected = written(&batches);
    let before = table.manifest.segments.len();
    for pass in 0..20 {
        if !table.maintain().unwrap() {
            break;
        }
        table.settle_background_merge();
        assert_reads(&table, &expected, &format!("after background merge {pass}"));
    }
    assert!(table.background.is_none(), "merges that never settle");
    assert!(table.manifest.segments.len() < before, "nothing was merged");
}

#[test]
fn an_upgrade_of_old_segments_keeps_the_later_rows() {
    let directory = tempfile::tempdir().unwrap();
    let batches = copy_and_changes_of_one_later_version();
    segment::write_format_version_for_test(7);
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    segment::write_format_version_for_test(segment::CURRENT_FORMAT_VERSION);
    // Nothing for the planner, so that upgrades start.
    table.options = StoreOptions {
        max_compaction_input_rows: 1,
        ..options(1_000)
    };
    let expected = written(&batches);
    let mut upgrades = 0;
    while table.start_segment_upgrade().unwrap() {
        table.settle_background_merge();
        upgrades += 1;
        assert_reads(&table, &expected, &format!("after upgrade {upgrades}"));
        assert!(upgrades < 20, "upgrades that never settle");
    }
    assert!(upgrades > 0, "nothing was upgraded");
    assert!(
        table
            .segment_formats()
            .unwrap()
            .keys()
            .all(|version| *version == segment::CURRENT_FORMAT_VERSION)
    );
}

/// The check that drops a polled row equal to the stored one compares it
/// with the row reads answer.
#[test]
fn a_polled_row_is_compared_with_the_later_of_two() {
    let directory = tempfile::tempdir().unwrap();
    let batches = [
        vec![row(1, "first", 5, false), row(2, "first", 5, false)],
        vec![row(1, "second", 5, false), row(2, "first", 5, true)],
    ];
    let mut table = table(directory.path(), KeyMode::Primary, &batches);
    let polled =
        |table: &mut TableStore, row| table.ingest_scan(vec![row]).unwrap().accepted_rows();
    assert_eq!(polled(&mut table, row(1, "second", 6, false)), 0);
    assert_eq!(polled(&mut table, row(1, "first", 6, false)), 1);
    assert_eq!(polled(&mut table, row(2, "first", 6, false)), 1);

    // Read twice in one batch, changed and changed back in between.
    let twice = vec![row(1, "changed", 7, false), row(1, "first", 7, false)];
    table.ingest_scan(twice).unwrap();
    assert_eq!(
        table.snapshot().scan().unwrap()[0].values()[1],
        Value::Utf8("first".into())
    );
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        // SplitMix64: a fixed seed replays a failure.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % sides
    }
}

/// Random segments over few keys and few versions, so ties are common, in
/// both storage formats; random merges, widened as the planner widens its
/// own, until one segment is left or a dozen have run. The table reads as
/// written before and after each.
#[test]
fn random_merges_never_change_what_a_table_answers() {
    for seed in 0..150 {
        let mut dice = Dice(seed);
        let key_mode = if seed % 5 == 0 {
            KeyMode::AppendRowId
        } else {
            KeyMode::Primary
        };
        let mut serial = 0;
        let batches = (0..2 + dice.roll(7))
            .map(|_| {
                let from = dice.roll(60);
                // Only a segment without deletes can be a base that others
                // are layered over.
                let deletes = dice.roll(3) == 0;
                let mut keys = BTreeMap::new();
                for _ in 0..=dice.roll(70) {
                    serial += 1;
                    let id = from + dice.roll(40);
                    keys.insert(
                        id,
                        row(
                            id,
                            &format!("{serial}"),
                            1 + dice.roll(4),
                            deletes && dice.roll(5) == 0,
                        ),
                    );
                }
                keys.into_values().collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let directory = tempfile::tempdir().unwrap();
        let mut table =
            TableStore::open(directory.path(), schema(key_mode), options(1_000)).unwrap();
        for batch in &batches {
            segment::write_format_version_for_test(if dice.roll(2) == 0 {
                7
            } else {
                segment::CURRENT_FORMAT_VERSION
            });
            // The replay filter of a change stream drops what it has seen;
            // these rows are written as given.
            for row in batch {
                table.memtable.apply(row);
            }
            table.last_sequence += 1;
            table.flush().unwrap();
        }
        segment::write_format_version_for_test(segment::CURRENT_FORMAT_VERSION);
        let expected = written(&batches);
        assert_reads(&table, &expected, &format!("seed {seed} before any merge"));
        for pass in 0..12 {
            let count = table.manifest.segments.len();
            if count < 2 {
                break;
            }
            let mut picked = (0..count).filter(|_| dice.roll(2) == 0).collect::<Vec<_>>();
            if picked.len() < 2 {
                continue;
            }
            widen_for_ties(&table.manifest.segments, &mut picked);
            let first = table.manifest.segments[picked[0]].file_name.clone();
            run(&mut table, &picked);
            assert!(
                table
                    .manifest
                    .segments
                    .iter()
                    .all(|meta| meta.file_name != first),
                "seed {seed}: the widened merge {picked:?} was refused"
            );
            assert_reads(
                &table,
                &expected,
                &format!("seed {seed} merge {pass} of {picked:?}"),
            );
        }
        drop(table);
        let reopened =
            TableStore::open(directory.path(), schema(key_mode), options(1_000)).unwrap();
        assert_reads(&reopened, &expected, &format!("seed {seed} reopened"));
    }
}
