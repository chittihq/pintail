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

fn visible(snapshot: &TableSnapshot) -> Vec<StoredRow> {
    let mut rows = snapshot.visible_rows().unwrap();
    std::iter::from_fn(|| rows.next_row().unwrap()).collect()
}

/// Reads the table every way it can be read.
fn assert_reads(table: &TableStore, expected: &[StoredRow], state: &str) {
    let snapshot = table.snapshot();
    assert_eq!(snapshot.scan().unwrap(), expected, "scan {state}");
    assert_eq!(visible(&snapshot), expected, "row by row {state}");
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
    table
        .publish_merge(&files, vec![outputs], None, true)
        .unwrap();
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

/// What the planner itself does over random tables, with limits so small that
/// its windows, its cut plans and its merges of piles all come up: the table
/// answers as a plain map does after every merge and none is discarded. No
/// large base stops being one, whichever rule chose the merge, what a merge
/// makes of one is bases, and so is what a key range is folded into.
/// Changes merged with each other leave no more files than they were. Once
/// nothing is written the merges come to an end, and nothing lies over
/// anything else then. Now and then the table is opened by a process that
/// knows nothing of it. `PINTAIL_MERGE_SEEDS=<from>-<to>` tries other seeds.
#[test]
#[allow(clippy::too_many_lines)] // one table's life after another
fn planned_merges_never_change_what_a_table_answers() {
    let (mut windows, mut cut_windows, mut cut, mut for_piles) = (0, 0, 0, 0);
    let seeds = std::env::var("PINTAIL_MERGE_SEEDS").unwrap_or_else(|_| "0-120".to_owned());
    let (first, last) = seeds.split_once('-').unwrap();
    for seed in first.parse::<u64>().unwrap()..last.parse().unwrap() {
        let mut dice = Dice(seed ^ 0x51AB);
        let directory = tempfile::tempdir().unwrap();
        let small_limits = StoreOptions {
            max_compaction_rows: 20 + dice.roll(40),
            // Any two segments are within the budget, as they are in a server.
            max_compaction_input_rows: 120 + dice.roll(200),
            background_compaction: seed % 4 == 0,
            compaction_file_pressure: 4 + usize::try_from(dice.roll(12)).unwrap(),
            // Nothing is merged while a batch is written.
            compaction_disk_reserve_bytes: u64::MAX,
            ..options(4)
        };
        // Some tables are a large file with a delete, one of few rows that is
        // the only base, and a pile over both by the time the first merge runs.
        let on_a_pile = seed % 6 == 5;
        let large = small_limits.max_compaction_rows;
        let keys = if on_a_pile {
            large + large / 4
        } else {
            40 + dice.roll(400)
        };
        let mut table =
            TableStore::open(directory.path(), schema(KeyMode::Primary), small_limits).unwrap();
        let mut model = BTreeMap::<u64, StoredRow>::new();
        let mut version = 1;
        let many = on_a_pile || dice.roll(3) == 0;
        let batches = if many { 90 } else { 8 + dice.roll(25) };
        // A copy first, then changes, most of them wide in keys.
        let copied = (0..keys).collect::<Vec<_>>();
        let mut waiting = copied
            .chunks(usize::try_from(large).unwrap())
            .map(|ids| {
                let gone = |id: &u64| on_a_pile && *id == 0;
                let rows = ids.iter().map(|id| row(*id, "copied", 1, gone(id)));
                rows.collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        for serial in 0..batches {
            // Half of the seeds have many flushes that share a version.
            version += dice.roll(2 + seed % 2).min(1);
            let from = if dice.roll(3) == 0 {
                dice.roll(keys)
            } else {
                0
            };
            let some_go = dice.roll(2) == 0;
            let ids = (0..=dice.roll(if many { 6 } else { 50 }))
                .map(|_| from + dice.roll(keys - from + 5))
                .collect::<std::collections::BTreeSet<_>>();
            waiting.push(
                ids.into_iter()
                    .map(|id| {
                        let deleted = some_go && dice.roll(4) == 0;
                        row(id, &format!("{serial}"), version, deleted)
                    })
                    .collect(),
            );
        }
        // Some hundred rows' blocks at once in a third of the seeds.
        let limit = if dice.roll(3) == 0 { 8_000 } else { 0 };
        merge_inputs::TEST_LIMIT.store(limit, std::sync::atomic::Ordering::Relaxed);
        let open = [8, 8, 16, 1_000][usize::try_from(dice.roll(4)).unwrap()];
        let merge_from = if on_a_pile {
            pile::BACKLOG_FILES as u64 + 4
        } else {
            dice.roll(waiting.len() as u64)
        };
        let count = waiting.len();
        for (written, batch) in waiting.into_iter().enumerate() {
            for row in &batch {
                apply_latest_by_id(&mut model, row);
                table.memtable.apply(row);
            }
            table.last_sequence += 1;
            table.flush().unwrap();
            let last = written + 1 == count;
            if (written as u64) < merge_from || (!last && dice.roll(3) > 0) {
                continue;
            }
            if dice.roll(4) == 0 {
                drop(table);
                crate::manifest::forget_under(directory.path());
                table = TableStore::open(directory.path(), schema(KeyMode::Primary), small_limits)
                    .unwrap();
            }
            table.options.compaction_disk_reserve_bytes = 0;
            let mut steps = 0;
            loop {
                if open < 1_000 {
                    pile::note_failure(directory.path(), open, true);
                }
                let piled = if dice.roll(2) == 0 {
                    table.pile_plan().unwrap()
                } else {
                    None
                };
                let whole = table.compaction_plan().unwrap();
                let plan = if let Some(plan) = piled {
                    for_piles += 1;
                    plan
                } else {
                    let Some(plan) = table.compaction_step().unwrap() else {
                        let everything = (0..table.segment_count()).collect::<Vec<_>>();
                        let deepest = table.open_for(&everything).inputs;
                        assert_eq!(deepest, 1, "seed {seed}, batch {written}: left at rest");
                        break;
                    };
                    let whole = whole.unwrap();
                    windows += usize::from(whole.window.is_some());
                    let few = plan.indices.len() < whole.indices.len();
                    if few {
                        cut += 1;
                        cut_windows += usize::from(whole.window.is_some());
                    }
                    plan
                };
                let bases = Bases::before(&table, &plan);
                let files = |table: &TableStore| {
                    let segments = table.manifest.segments.iter();
                    segments
                        .map(|meta| meta.file_name.clone())
                        .collect::<Vec<_>>()
                };
                let before = files(&table);
                let what = format!("seed {seed}, batch {written}, step {steps}: {plan:?}");
                let first = table.manifest.segments[plan.indices[0]].file_name.clone();
                let rows = table.rows_of(&plan.indices);
                let unknown = plan.indices.iter().any(|index| {
                    let input = &table.manifest.segments[*index];
                    input.known_decoded().is_none()
                });
                if small_limits.background_compaction {
                    table.spawn_planned_merge(&plan).unwrap();
                    table.settle_background_merge();
                } else {
                    table.merge_inline(&plan).unwrap();
                }
                let mut segments = table.manifest.segments.iter();
                if unknown && segments.clone().any(|kept| kept.file_name == first) {
                    // Too large, which only its own thread could tell.
                    steps += 1;
                    assert!(steps < 300, "no end: {what}");
                    continue;
                }
                assert!(
                    segments.all(|kept| kept.file_name != first),
                    "refused: {what}"
                );
                let expected = model.values().filter(|row| !row.is_deleted());
                let expected = expected.cloned().collect::<Vec<_>>();
                assert_eq!(table.snapshot().scan().unwrap(), expected, "{what}");
                assert_eq!(visible(&table.snapshot()), expected, "{what}");
                bases.assert_kept(&table, &what);
                if plan.bases.is_empty() {
                    // A flush may hold more rows than an output does.
                    let written = files(&table);
                    let written = written.iter().filter(|name| !before.contains(name));
                    let most = plan.indices.len().max(
                        usize::try_from(rows.div_ceil(small_limits.max_compaction_rows)).unwrap(),
                    );
                    assert!(
                        written.count() <= most,
                        "files after, at most {most}: {what}"
                    );
                }
                if let Some(window) = plan.window.as_ref().filter(|window| window.folds) {
                    let segments = &table.manifest.segments;
                    for (index, output) in segments.iter().enumerate() {
                        let folded = !before.contains(&output.file_name)
                            && window.low.as_ref().is_none_or(|low| output.min_key >= *low)
                            && window
                                .high
                                .as_ref()
                                .is_none_or(|high| output.max_key < *high);
                        assert!(
                            !folded || pile::is_base(segments, index),
                            "{} is folded and no base: {what}",
                            output.file_name
                        );
                    }
                }
                steps += 1;
                assert!(steps < 300, "no end: {what}");
                if !last && dice.roll(3) == 0 {
                    break;
                }
            }
            table.reclaim_obsolete_segments().unwrap();
            table.options.compaction_disk_reserve_bytes = u64::MAX;
        }
        let expected = model.values().filter(|row| !row.is_deleted());
        let expected = expected.cloned().collect::<Vec<_>>();
        assert_reads(&table, &expected, &format!("seed {seed} at the end"));
    }
    println!("{windows} windows, {cut} cut, {cut_windows} of them windows, {for_piles} piles");
    if seeds == "0-120" {
        assert!(windows > 50 && cut > 50 && cut_windows > 20 && for_piles > 5);
    }
}

/// Some keys of every base, of the last ones, or of a single one, by `reach`:
/// `most` of each and at least one.
fn some_keys(dice: &mut Dice, bases: u64, reach: u64, most: u64) -> Vec<u64> {
    let from = dice.roll(bases);
    let these = match reach {
        0 => 0..bases,
        1 => from..bases,
        _ => from..from + 1,
    };
    let mut ids = std::collections::BTreeSet::new();
    for base in these {
        ids.extend((0..=dice.roll(most)).map(|_| base * 50 + dice.roll(50)));
    }
    ids.into_iter().collect()
}

/// A table that gets a flush or two between any two merges is folded all the
/// same, though bases and changes of it were written with blocks as large as
/// all a merge may hold: after some turns no such block is left, and nothing
/// of the copy is as it was. However large the table is beside the row budget,
/// and whichever of its bases were folded before.
#[test]
fn a_table_written_between_any_two_merges_is_folded() {
    let seeds = std::env::var("PINTAIL_MERGE_SEEDS").unwrap_or_else(|_| "0-25".to_owned());
    let (first, last) = seeds.split_once('-').unwrap();
    for seed in first.parse::<u64>().unwrap()..last.parse().unwrap() {
        let mut dice = Dice(seed ^ 0xF01D);
        let directory = tempfile::tempdir().unwrap();
        let bases = 2 + dice.roll(6);
        let options = StoreOptions {
            max_compaction_rows: 50,
            // Room for the whole table, or for two bases and the changes.
            max_compaction_input_rows: if dice.roll(2) == 0 { 2_000 } else { 280 },
            // Files this small are of one size, base or not.
            ..options(1_000)
        };
        let mut table =
            TableStore::open(directory.path(), schema(KeyMode::Primary), options).unwrap();
        let mut model = BTreeMap::<u64, StoredRow>::new();
        let mut version = 0;
        let mut write = |table: &mut TableStore, ids: &[u64], body: &str, deletes: bool| {
            version += 1;
            for (at, id) in ids.iter().enumerate() {
                let row = row(*id, body, version, deletes && at % 9 == 8);
                apply_latest_by_id(&mut model, &row);
                table.memtable.apply(&row);
            }
            table.last_sequence += 1;
            table.flush().unwrap();
            let live = model.values().filter(|row| !row.is_deleted());
            live.cloned().collect::<Vec<_>>()
        };
        // An older build's copy, with one base of wide rows or only such, and
        // what it wrote over that.
        let body = "wide ".repeat(400);
        let wide = dice.roll(2 * bases);
        for base in 0..bases {
            let body = if wide >= bases || base == wide {
                &body
            } else {
                "copied"
            };
            write(
                &mut table,
                &(base * 50..base * 50 + 50).collect::<Vec<_>>(),
                body,
                false,
            );
        }
        for _ in 0..dice.roll(4) {
            let wide = dice.roll(2) == 0;
            let reach = dice.roll(3);
            let ids = some_keys(&mut dice, bases, reach, if wide { 40 } else { 8 });
            write(&mut table, &ids, if wide { &body } else { "old" }, true);
        }
        let blocks = |table: &TableStore| {
            let segments = table.manifest.segments.iter();
            segments
                .map(|meta| meta.known_decoded().unwrap().block)
                .max()
                .unwrap()
        };
        let limit = blocks(&table) + 200;
        merge_inputs::TEST_LIMIT.store(limit, std::sync::atomic::Ordering::Relaxed);
        // Most tables are written all over by every flush, or a part is.
        let (steady, twice) = (dice.roll(4), dice.roll(3));
        for turn in 0..150 {
            let mut expected = Vec::new();
            let flushes = match twice {
                0 => 1,
                // Two before the first merge, or now and then.
                1 => 1 + u64::from(turn == 0),
                _ => 1 + dice.roll(2),
            };
            for _ in 0..flushes {
                let reach = if steady < 3 { 0 } else { dice.roll(3) };
                let ids = some_keys(&mut dice, bases, reach, 8);
                expected = write(&mut table, &ids, &format!("{turn}"), true);
            }
            if let Some(plan) = table.compaction_step().unwrap() {
                table.merge_inline(&plan).unwrap();
                let read = table.snapshot().scan().unwrap();
                assert_eq!(read, expected, "seed {seed}, turn {turn}: {plan:?}");
            }
        }
        let largest = blocks(&table);
        merge_inputs::TEST_LIMIT.store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(
            largest <= limit / 2,
            "seed {seed}: never folded, a block of {largest} is left of {limit}"
        );
        let mut segments = table.manifest.segments.iter();
        assert!(
            segments.all(|meta| meta.max_version > bases),
            "seed {seed}: never folded, {} segments",
            table.segment_count()
        );
    }
}

/// Layers of changes over a base, each with a block as large as one of an
/// ordinary table may be, so that one merge holds the base and a few of them.
/// The flushes of every turn can always be merged with each other, and
/// cheaper: the base is folded all the same.
#[test]
fn a_base_under_many_layers_is_folded_while_flushes_go_on() {
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..options(1_000)
    };
    let mut table = TableStore::open(directory.path(), schema(KeyMode::Primary), options).unwrap();
    let mut model = BTreeMap::<u64, StoredRow>::new();
    let mut version = 0;
    let mut write = |table: &mut TableStore, ids: &mut dyn Iterator<Item = u64>, body: &str| {
        version += 1;
        for id in ids {
            let row = row(id, body, version, version > 1 && id % 9 == 8);
            apply_latest_by_id(&mut model, &row);
            table.memtable.apply(&row);
        }
        table.last_sequence += 1;
        table.flush().unwrap();
        let live = model.values().filter(|row| !row.is_deleted());
        live.cloned().collect::<Vec<_>>()
    };
    let body = "wide ".repeat(100);
    write(&mut table, &mut (0..200), &body);
    for _ in 0..20 {
        write(&mut table, &mut (0..200), &body);
    }
    let sizes = table.manifest.segments.iter();
    let block = sizes.map(|meta| meta.known_decoded().unwrap().block).max();
    let limit = block.unwrap() * 8 + 1_000;
    merge_inputs::TEST_LIMIT.store(limit, std::sync::atomic::Ordering::Relaxed);
    let mut folded_after = None;
    for turn in 0..40 {
        write(&mut table, &mut (0..200).step_by(61), "a flush");
        let expected = write(&mut table, &mut (7..200).step_by(61), "a flush");
        if let Some(plan) = table.compaction_step().unwrap() {
            table.merge_inline(&plan).unwrap();
            assert_eq!(table.snapshot().scan().unwrap(), expected, "turn {turn}");
        }
        let mut segments = table.manifest.segments.iter();
        if folded_after.is_none() && segments.all(|meta| meta.max_version > 21) {
            folded_after = Some(turn);
        }
    }
    merge_inputs::TEST_LIMIT.store(0, std::sync::atomic::Ordering::Relaxed);
    let files = table.segment_count();
    assert!(
        folded_after.is_some_and(|turn| turn < 10),
        "folded after {folded_after:?}, {files} files"
    );
}

/// A base with a single row as large as all a merge may hold cannot be merged
/// with two layers of changes. It is folded with one, the oldest, though more
/// come before every turn.
#[test]
fn a_base_with_one_huge_row_is_folded_while_flushes_go_on() {
    let limit = 100_000;
    merge_inputs::TEST_LIMIT.store(limit, std::sync::atomic::Ordering::Relaxed);
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        background_compaction: false,
        ..options(1_000)
    };
    let mut table = TableStore::open(directory.path(), schema(KeyMode::Primary), options).unwrap();
    let huge = "x".repeat(limit + 10_000);
    let mut rows = (0..100)
        .map(|id| row(id, "copied", 1, false))
        .collect::<Vec<_>>();
    rows[50] = row(50, &huge, 1, false);
    let mut model = BTreeMap::<u64, StoredRow>::new();
    let mut write = |table: &mut TableStore, rows: Vec<StoredRow>| {
        for row in &rows {
            apply_latest_by_id(&mut model, row);
        }
        table.ingest(rows).unwrap();
        table.flush().unwrap();
        let live = model.values().filter(|row| !row.is_deleted());
        live.cloned().collect::<Vec<_>>()
    };
    write(&mut table, rows);
    let mut folds = 0;
    for turn in 1..=20 {
        for part in 0..2 {
            let ids = (0..100).step_by(7).filter(|id| *id != 50);
            let version = turn * 2 + part;
            let rows = ids.map(|id| row(id, "a flush", version, id % 5 == part));
            let expected = write(&mut table, rows.collect());
            assert_eq!(table.snapshot().scan().unwrap(), expected, "turn {turn}");
        }
        let plan = table.compaction_step().unwrap().unwrap();
        let base = |index: &usize| table.manifest.segments[*index].row_count > 50;
        folds += usize::from(plan.indices.iter().any(base));
        table.merge_inline(&plan).unwrap();
    }
    merge_inputs::TEST_LIMIT.store(0, std::sync::atomic::Ordering::Relaxed);
    let files = table.segment_count();
    assert!(folds > 5, "{folds} folds in 20 turns, {files} files");
}

/// The bases of a table as a read finds them.
fn bases_of(table: &TableStore) -> Vec<usize> {
    let scan = Arc::new(segment::ScanFiles::for_segments(table.segment_count()));
    let segments = table.manifest.segments.iter().enumerate();
    let segments = segments
        .map(|(place, meta)| meta.reading_in(&scan, place))
        .collect::<Vec<_>>();
    let is_base = snapshot::bases_among(&segments.iter().collect::<Vec<_>>());
    (0..segments.len())
        .filter(|index| is_base[*index])
        .collect()
}

/// What a merge has to leave of the bases a table has.
struct Bases {
    /// The files that were there.
    files: std::collections::HashSet<String>,
    /// The large bases left out of it.
    left_out: Vec<String>,
    /// The keys it takes, if a base is among its inputs, and whether a large
    /// one is.
    taken: Option<(PrimaryKey, PrimaryKey, bool)>,
}

impl Bases {
    fn before(table: &TableStore, plan: &CompactionPlan) -> Self {
        let segments = &table.manifest.segments;
        let is_large =
            |index: &usize| segments[*index].row_count * 2 > table.options.max_compaction_rows;
        let (taken, left_out) = bases_of(table)
            .into_iter()
            .partition::<Vec<_>, _>(|index| plan.indices.contains(index));
        // A fold of one key range writes what it takes beyond it as it was.
        let whole = !plan.divides && plan.window.as_ref().is_none_or(|window| !window.folds);
        let inputs = || plan.indices.iter().map(|index| &segments[*index]);
        Self {
            files: segments.iter().map(|meta| meta.file_name.clone()).collect(),
            left_out: left_out
                .iter()
                .filter(|index| is_large(index))
                .map(|index| segments[*index].file_name.clone())
                .collect(),
            taken: (whole && !taken.is_empty()).then(|| {
                (
                    inputs().map(|meta| meta.min_key.clone()).min().unwrap(),
                    inputs().map(|meta| meta.max_key.clone()).max().unwrap(),
                    taken.iter().any(is_large),
                )
            }),
        }
    }

    fn assert_kept(&self, table: &TableStore, what: &str) {
        let segments = &table.manifest.segments;
        let bases = bases_of(table);
        for index in 0..segments.len() {
            let is_base = bases.contains(&index);
            assert_eq!(pile::is_base(segments, index), is_base, "{index}: {what}");
        }
        let still = |file: &String| {
            bases
                .iter()
                .any(|index| segments[*index].file_name == *file)
        };
        for base in &self.left_out {
            assert!(still(base), "{base} is no base any more: {what}");
        }
        let Some((low, high, large)) = &self.taken else {
            return;
        };
        let written = segments
            .iter()
            .filter(|meta| !self.files.contains(&meta.file_name));
        // A few new rows may go into changes over a base that stays.
        let over_another = bases.iter().any(|index| {
            let base = &segments[*index];
            self.files.contains(&base.file_name) && base.min_key <= *high && base.max_key >= *low
        });
        for output in written {
            assert!(
                still(&output.file_name) || (!large && over_another),
                "{} was made of a base and is none: {what}",
                output.file_name
            );
        }
    }
}

/// One segment of a table: its keys, every how many of them, the oldest and
/// the newest version, and how long its rows are.
type Given = (std::ops::RangeInclusive<u64>, usize, u64, u64, usize);

/// Text that compresses little, so that a file is as large as its rows.
fn noise(dice: &mut Dice, length: usize) -> String {
    let letter = |_| char::from(b'!' + u8::try_from(dice.roll(90)).unwrap());
    (0..length).map(letter).collect()
}

fn table_given(directory: &Path, options: StoreOptions, given: &[Given]) -> TableStore {
    let mut dice = Dice(1);
    let mut table = TableStore::open(directory, schema(KeyMode::Primary), options).unwrap();
    for (keys, step, oldest, newest, length) in given {
        for (at, id) in keys.clone().step_by(*step).enumerate() {
            let version = if at == 0 { *oldest } else { *newest };
            let body = noise(&mut dice, *length);
            table.memtable.apply(&row(id, &body, version, false));
        }
        table.last_sequence += 1;
        table.flush().unwrap();
    }
    table
}

/// Segments of one size with one of another size between them, which the
/// rules that go by size or by the row budget would leave out: older than
/// some of the others, as old, or between the versions of one of them. Every
/// merge leaves the table with its bases, until it is at rest.
#[test]
#[allow(clippy::too_many_lines)] // the lists of segments
fn no_merge_takes_the_last_base_from_under_a_change() {
    let (large, small) = (400, 40);
    let base = (0..=1_000, 5, 1, 1, large);
    let far = |version| (500..=1_000, 5, version, version, large);
    let cases: Vec<(&str, u64, u64, Vec<Given>)> = vec![
        (
            "an older change of other keys",
            100_000,
            100_000,
            vec![
                base.clone(),
                (0..=400, 5, 2, 2, small),
                far(3),
                far(4),
                far(5),
            ],
        ),
        (
            "one version for all changes",
            100_000,
            100_000,
            vec![
                base.clone(),
                (0..=400, 5, 2, 2, small),
                far(2),
                far(2),
                far(2),
            ],
        ),
        (
            "a change between the versions of another",
            100_000,
            100_000,
            vec![
                (501..=600, 1, 1, 1, large),
                (601..=800, 2, 1, 1, large),
                (801..=1_000, 2, 1, 1, large),
                (501..=1_000, 5, 15, 15, small),
                (501..=1_000, 5, 10, 20, large),
            ],
        ),
        (
            "a later change as new as the newest input",
            100_000,
            100_000,
            vec![
                (1..=1_000, 5, 1, 1, large),
                (1_001..=2_000, 5, 1, 1, large),
                (2_001..=3_000, 5, 1, 1, large),
                (1..=3_000, 15, 10, 10, large),
                (1..=3_000, 15, 5, 10, small),
            ],
        ),
        (
            "a change that reaches past the newest input, refused twice",
            1_200,
            2_000,
            vec![
                (1..=1_000, 3, 1, 1, large),
                (1..=1_000, 3, 15, 25, large),
                (1..=1_000, 3, 15, 25, large),
                (1..=1_000, 3, 15, 25, large),
                (2..=1_000, 2, 10, 30, small),
            ],
        ),
        (
            "a cluster cut by the row budget",
            1_000,
            2_000,
            vec![
                (1..=1_000, 2, 1, 1, small),
                (501..=1_000, 1, 10, 10, small),
                (1..=400, 1, 20, 20, small),
            ],
        ),
        (
            "changes from beside a newer base",
            100_000,
            300,
            vec![
                (1..=399, 2, 1, 1, 4 * large),
                (400..=600, 1, 1, 50, 4 * large),
                (601..=1_000, 2, 1, 1, 4 * large),
                (300..=1_000, 14, 55, 55, 2 * large),
                (300..=1_000, 14, 58, 58, 2 * large),
                (300..=1_000, 14, 60, 60, 2 * large),
                (1..=399, 8, 10, 62, 2 * large),
            ],
        ),
    ];
    for (case, budget, output, given) in cases {
        for background_compaction in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let options = StoreOptions {
                max_compaction_input_rows: budget,
                max_compaction_rows: output,
                background_compaction,
                // Nothing is merged while the table is written.
                compaction_disk_reserve_bytes: u64::MAX,
                ..options(4)
            };
            let mut table = table_given(directory.path(), options, &given);
            table.options.compaction_disk_reserve_bytes = 0;
            let expected = table.snapshot().scan().unwrap();
            let mut steps = 0;
            while let Some(plan) = table.compaction_step().unwrap() {
                let bases = Bases::before(&table, &plan);
                let what = format!("{case}, step {steps}: {plan:?}");
                if background_compaction {
                    table.spawn_planned_merge(&plan).unwrap();
                    table.settle_background_merge();
                } else {
                    table.merge_inline(&plan).unwrap();
                }
                bases.assert_kept(&table, &what);
                assert!(!bases_of(&table).is_empty(), "no base is left: {what}");
                assert_reads(&table, &expected, &what);
                steps += 1;
                assert!(steps < 20, "no end: {what}");
            }
            assert!(steps > 0, "{case}");
        }
    }
}

/// A base of few rows, beside older rows with a delete among them, under so
/// many changes that they are merged as a pile: that merge leaves the base
/// where it is, and takes the changes behind it.
#[test]
fn a_merge_of_a_pile_leaves_the_only_base_under_it() {
    let directory = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        max_compaction_rows: 1_000,
        ..options(4)
    };
    let mut given: Vec<Given> = vec![(401..=1_000, 6, 10, 10, 20)];
    given.extend((11..75).map(|version| (1..=1_000, 50, version, version, 20)));
    let mut table = table_given(directory.path(), options, &[]);
    for id in 1..=400 {
        table.memtable.apply(&row(id, "copied", 10, id == 7));
    }
    table.last_sequence += 1;
    table.flush().unwrap();
    drop(table);
    let mut table = table_given(directory.path(), options, &given);
    assert_eq!(bases_of(&table), [1]);
    let expected = table.snapshot().scan().unwrap();
    // Sixteen open.
    pile::note_failure(directory.path(), 32, true);
    let files = table.segment_count();
    let plan = table.pile_plan().unwrap().expect("a pile");
    let bases = Bases::before(&table, &plan);
    let what = format!("{plan:?}");
    table.merge_inline(&plan).unwrap();
    bases.assert_kept(&table, &what);
    assert_eq!(bases_of(&table), [1], "{what}");
    assert!(table.segment_count() + 8 < files, "{what}");
    assert_reads(&table, &expected, &what);
}

/// A delete goes with the merge that folds it when what is left out is as new
/// and further on, whose rows win over it anyway, and stays when that is as
/// new and earlier: the row it deletes is there.
#[test]
fn a_delete_is_dropped_beside_a_later_segment_of_its_version_only() {
    let copy = || -> Vec<StoredRow> { (1..=10).map(|id| row(id, "copied", 1, false)).collect() };
    let deletes = || vec![row(5, "", 7, true), row(6, "", 7, true)];
    let written_again = || vec![row(5, "again", 7, false), row(8, "again", 7, false)];
    for (batches, merged, dropped) in [
        ([copy(), deletes(), written_again()], [0, 1], true),
        ([copy(), written_again(), deletes()], [0, 2], false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut table =
            TableStore::open(directory.path(), schema(KeyMode::Primary), options(1_000)).unwrap();
        for batch in &batches {
            for row in batch {
                table.memtable.apply(row);
            }
            table.last_sequence += 1;
            table.flush().unwrap();
        }
        let expected = written(&batches);
        assert_reads(&table, &expected, "before");
        run(&mut table, &merged);
        assert_eq!(table.segment_count(), 2);
        assert_reads(&table, &expected, &format!("{merged:?} merged"));
        let output = usize::from(!dropped);
        assert_eq!(table.manifest.segments[output].unique_keys, dropped);
        assert_eq!(bases_of(&table).contains(&output), dropped);
    }
}

/// A table an earlier build left without a base: a fold went under a change
/// whose versions lie between those it took. As many flushes come between
/// two of its merges as one may hold open, and it is folded all the same.
#[test]
fn a_busy_table_without_a_base_gets_one_again() {
    let directory = tempfile::tempdir().unwrap();
    let mut given = (0..4)
        .map(|part| (part * 500..=part * 500 + 499, 1, 1, 20, 20))
        .collect::<Vec<Given>>();
    given.push((0..=1_999, 7, 10, 30, 20));
    let options = StoreOptions {
        max_compaction_rows: 500,
        max_compaction_input_rows: 3_000,
        ..options(1_000)
    };
    let mut table = table_given(directory.path(), options, &given);
    assert!(bases_of(&table).is_empty(), "as the earlier build left it");
    let mut model = BTreeMap::new();
    for row in table.snapshot().scan().unwrap() {
        apply_latest_by_id(&mut model, &row);
    }
    let (mut first, mut most) = (None, 0);
    for turn in 0..40_u64 {
        for flush in 0..9 {
            let version = 31 + turn * 9 + flush;
            for key in 0..5 {
                let id = (version * 7_919 + key * 397) % 2_000;
                let row = row(id, "changed", version, false);
                apply_latest_by_id(&mut model, &row);
                table.memtable.apply(&row);
            }
            table.last_sequence += 1;
            table.flush().unwrap();
        }
        // Eight open, as of a table with a thousand columns.
        pile::note_failure(directory.path(), 16, true);
        let plan = table.compaction_step().unwrap().unwrap();
        let bases = Bases::before(&table, &plan);
        table.merge_inline(&plan).unwrap();
        bases.assert_kept(&table, &format!("turn {turn}: {plan:?}"));
        table.reclaim_obsolete_segments().unwrap();
        if first.is_none() && !bases_of(&table).is_empty() {
            first = Some(turn);
        }
        most = most.max(table.segment_count());
    }
    let told = format!("a base after turn {first:?}, {most} files at most");
    assert!(first.is_some_and(|turn| turn < 3), "{told}");
    let expected = model.into_values().collect::<Vec<_>>();
    assert_reads(&table, &expected, &told);
}

/// Of a key's rows the greatest version's, and of equal ones the last.
fn apply_latest_by_id(model: &mut BTreeMap<u64, StoredRow>, row: &StoredRow) {
    let [KeyPart::UInt64(id)] = row.key().parts() else {
        panic!("unexpected key");
    };
    let newer = |held: &StoredRow| held.version() <= row.version();
    if model.get(id).is_none_or(newer) {
        model.insert(*id, row.clone());
    }
}
