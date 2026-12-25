//! Merges taken for fewer files alone (rule 4 of
//! `docs/design/merge-planning.md`).
//!
//! A table only ever appended to gets one small segment per flush, and no two
//! of them overlap: no merge would collapse a row version there. Every scan
//! still opens and prunes each file, and every open and publication reads or
//! writes an entry for it. A table with random keys gets as many, and each
//! spans all of the others.
//!
//! What is weighed here is a part of an output segment, in rows or bytes,
//! whichever is more. A merge is taken only when the largest segment in it is
//! at most half of it, so a row is written again only into a segment at least
//! twice as large, or when it finishes a segment, which happens to a row once.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use pintail_types::PrimaryKey;

use super::merge_inputs::{FEWEST_OPEN, decoded_of_one};
use crate::segment::SegmentMeta;

/// Small segments past which a table has a pile.
pub(super) const BACKLOG_FILES: usize = 64;
/// Files one merge takes at most, so that one pass over a table of very
/// small files stays short: no other pile of the database is merged beside it.
pub(super) const MAX_FILES: usize = 2048;
/// The weight of a segment that fills an output.
pub(super) const FULL: u64 = 1 << 20;
/// The weight from which a segment is finished as far as its neighbours go:
/// they are merged up to it whatever the largest of them weighs, since none
/// is taken again afterwards.
const FINISHED: u64 = FULL / 8 * 5;
/// Full segments one merge of a pile writes at most, however many files that
/// takes: the other piles of the database wait for it.
const PILE_OUTPUTS: u64 = 16;
/// Small files a run holds at least for [`oldest_small_run`] to take it.
const LEAST_RUN: usize = 16;

/// A segment as the merges for fewer files see it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Weight {
    /// How much of an output it fills, of [`FULL`].
    pub(super) of_output: u64,
    /// The bytes of its largest block, decoded.
    pub(super) block: usize,
}

impl Weight {
    /// Of a segment whose size is not known yet, left alone until it is, and of
    /// one too large to matter here.
    pub(super) const UNKNOWN: Self = Self {
        of_output: FULL,
        block: 0,
    };

    pub(super) const fn is_small(self) -> bool {
        self.of_output <= FULL / 2
    }
}

/// What the process has learned of the merges of a table that failed. It is
/// lost at a restart.
#[derive(Default)]
struct Learned {
    /// Merges of this table that failed since the last one that did not.
    failures: u32,
    /// The inputs a merge holds open at most, and until when, after one
    /// failed for want of descriptors or memory.
    open: Option<(usize, Instant)>,
    /// No merge is planned before.
    retry_at: Option<Instant>,
    /// The last merge ended because its inputs were larger than one may hold.
    too_large: bool,
    /// Merges cut down to fit that took changes alone since the last fold.
    without_a_fold: u32,
}

impl Learned {
    /// Plans nothing for a while, twice as long for each failure `before`.
    fn wait(&mut self, now: Instant, before: u32) {
        let wait = FIRST_WAIT
            .saturating_mul(1 << before.min(5))
            .min(LONGEST_WAIT);
        self.retry_at = Some(now + wait);
    }
}

/// Merges of changes alone after which a table that has to be cut folds. One
/// or two make a few layers of many, and spare the bases a rewrite.
const CUTS_WITHOUT_A_FOLD: u32 = 2;
/// How long a merge that failed for want of descriptors or memory keeps the
/// table's merges narrower.
const NARROWED_FOR: Duration = Duration::from_mins(10);
/// The wait after a merge has failed twice; doubled for each failure more.
const FIRST_WAIT: Duration = Duration::from_secs(30);
const LONGEST_WAIT: Duration = Duration::from_mins(16);

/// Remembers that a merge holding `depth` inputs open at one key failed. The
/// plan is the same for the same segments, so without this the next one
/// would fail alike, every cycle. One failed for want of descriptors or memory makes the next
/// ones hold half as many open; any other, and one whose inputs lie side by
/// side and which took next to nothing, is tried once more and then waits.
pub(super) fn note_failure(directory: &Path, depth: usize, for_want_of_resources: bool) {
    let now = Instant::now();
    with_learned(directory, |table| {
        table.failures = table.failures.saturating_add(1);
        if for_want_of_resources && depth > FEWEST_OPEN {
            table.open = Some(((depth / 2).max(FEWEST_OPEN), now + NARROWED_FOR));
        } else if let Some(more) = table.failures.checked_sub(2) {
            table.wait(now, more);
        }
    });
}

/// Records a merge that ended because its inputs were larger than one may hold.
pub(super) fn note_too_large(directory: &Path) {
    with_learned(directory, |table| table.too_large = true);
}

pub(super) fn was_too_large(directory: &Path) -> bool {
    with_learned(directory, |table| table.too_large)
}

/// Records a merge cut down to changes alone, or one that folds.
pub(super) fn note_cut(directory: &Path, folds: bool) {
    with_learned(directory, |table| {
        table.without_a_fold = if folds { 0 } else { table.without_a_fold + 1 };
    });
}

/// Whether the next merge of the table that is cut has to fold.
pub(super) fn owes_a_fold(directory: &Path) -> bool {
    with_learned(directory, |table| {
        table.without_a_fold >= CUTS_WITHOUT_A_FOLD
    })
}

/// Records a merge that was thrown away because its output would have changed
/// what the table answers. The next plan would be the same one, so it waits
/// from the first time on.
pub(super) fn note_discarded(directory: &Path) {
    with_learned(directory, |table| {
        table.wait(Instant::now(), table.failures);
        table.failures = table.failures.saturating_add(1);
    });
}

/// Records a merge that was published. One that only makes fewer files says
/// nothing of what a fold holds.
pub(super) fn note_success(directory: &Path, folds: bool) {
    with_learned(directory, |table| {
        table.failures = 0;
        table.retry_at = None;
        table.too_large &= !folds;
    });
}

/// Lets every wait and narrowing after a failure run out.
#[cfg(test)]
pub(super) fn let_failures_expire(directory: &Path) {
    let now = Instant::now();
    with_learned(directory, |table| {
        table.retry_at = table.retry_at.map(|_| now);
        table.open = table.open.map(|(open, _)| (open, now));
    });
}

/// The inputs a merge of the table may hold open after what failed, or
/// `None` when none is to be planned yet.
pub(super) fn open_after_failures(directory: &Path) -> Option<usize> {
    let now = Instant::now();
    with_learned(directory, |table| {
        if table.retry_at.is_some_and(|at| now < at) {
            return None;
        }
        if table.open.is_some_and(|(_, until)| now >= until) {
            table.open = None;
        }
        Some(table.open.map_or(usize::MAX, |(open, _)| open))
    })
}

fn learned() -> &'static Mutex<HashMap<PathBuf, Learned>> {
    static LEARNED: OnceLock<Mutex<HashMap<PathBuf, Learned>>> = OnceLock::new();
    LEARNED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn with_learned<T>(directory: &Path, act: impl FnOnce(&mut Learned) -> T) -> T {
    let mut tables = learned().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(table) = tables.get_mut(directory) {
        return act(table);
    }
    act(tables.entry(directory.to_path_buf()).or_default())
}

/// Whether `segments[index]` is a base: every key once, no deletes, and under
/// everything that shares keys with it. Of rows of one version the one
/// further on in the manifest counts, so one as old lies over it from there.
pub(super) fn is_base(segments: &[SegmentMeta], index: usize) -> bool {
    let base = &segments[index];
    base.unique_keys
        && segments.iter().enumerate().all(|(place, other)| {
            other.min_version > base.max_version
                || place == index
                || (other.min_version == base.max_version && place > index)
                || other.min_key > base.max_key
                || other.max_key < base.min_key
        })
}

/// Whether what a merge of `taken` writes is a base wherever it reaches: all
/// that is left out there is newer, or as new and further on, so that no
/// delete is kept for its sake.
pub(super) fn writes_a_base(segments: &[SegmentMeta], taken: &[usize]) -> bool {
    let inputs = || taken.iter().map(|index| &segments[*index]);
    let (Some(low), Some(high), Some(newest)) = (
        inputs().map(|input| &input.min_key).min(),
        inputs().map(|input| &input.max_key).max(),
        inputs().map(|input| input.max_version).max(),
    ) else {
        return true;
    };
    segments.iter().enumerate().all(|(index, left)| {
        left.min_version > newest
            || left.max_key < *low
            || left.min_key > *high
            || (left.min_version == newest && Some(&index) > taken.last())
            || taken.binary_search(&index).is_ok()
    })
}

/// The first base among `taken` whose keys a merge of them would leave without
/// one: what it writes does not lie under all that is left out. Without a base
/// a read resolves row by row, and changes are merged with each other and never
/// folded.
///
/// A few new rows are a base as well. Those may go into changes over another
/// base that stays where it is, unless one `is_large`.
pub(super) fn first_buried(
    segments: &[SegmentMeta],
    taken: &[usize],
    is_large: impl Fn(usize) -> bool,
) -> Option<usize> {
    if writes_a_base(segments, taken) {
        return None;
    }
    let bases = || {
        let all = taken.iter().copied();
        all.filter(|index| is_base(segments, *index))
    };
    let first = bases().next()?;
    (bases().any(is_large) || !lies_over_a_base(segments, taken)).then_some(first)
}

/// Whether a base that a merge of `taken` leaves out lies under all it writes,
/// somewhere among its keys.
pub(super) fn lies_over_a_base(segments: &[SegmentMeta], taken: &[usize]) -> bool {
    let inputs = || taken.iter().map(|index| &segments[*index]);
    let low = inputs().map(|input| &input.min_key).min();
    let high = inputs().map(|input| &input.max_key).max();
    let oldest = inputs().map(|input| input.min_version).min();
    segments.iter().enumerate().any(|(index, left)| {
        Some(over_from(segments, index, taken.last().copied())) <= oldest
            && Some(&left.min_key) <= high
            && Some(&left.max_key) >= low
            && taken.binary_search(&index).is_err()
            && is_base(segments, index)
    })
}

/// The version from which on all rows of an output lie over `base`. The output
/// takes the place of its `last` input: in front of the base, rows as old as
/// the base are not over it.
pub(super) fn over_from(segments: &[SegmentMeta], base: usize, last: Option<usize>) -> u64 {
    segments[base].max_version + u64::from(Some(base) > last)
}

/// The bases outside `run` that one output with all its rows would no longer
/// lie over: it reaches from the first key of the run to the last, over bases
/// that no segment of the run touches as well, with rows older than they are.
/// Only bases that `counts` says are worth keeping.
pub(super) fn bases_in_the_way(
    segments: &[SegmentMeta],
    run: &[usize],
    counts: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let inside = || run.iter().map(|index| &segments[*index]);
    let (Some(low), Some(high), Some(oldest)) = (
        inside().map(|segment| &segment.min_key).min(),
        inside().map(|segment| &segment.max_key).max(),
        inside().map(|segment| segment.min_version).min(),
    ) else {
        return Vec::new();
    };
    (0..segments.len())
        .filter(|index| {
            let left = &segments[*index];
            over_from(segments, *index, run.last().copied()) > oldest
                && left.min_key <= *high
                && left.max_key >= *low
                && run.binary_search(index).is_err()
                && counts(*index)
                && is_base(segments, *index)
        })
        .collect()
}

/// The merge for a pile of small segments that overlap one another: up to
/// `width` that lie next to one another in the manifest, from the oldest end
/// of the longest run of them, whose blocks one merge may hold. `None` when no
/// more than `backlog` are small, or too few are neighbours.
///
/// Neighbours in the manifest were written one after another, so nothing
/// left out is newer than some of them and older than others: their output
/// lies over everything the run lay over, and under what came later. That
/// does not hold for what a window left of a segment; the run starts behind
/// it.
pub(super) fn oldest_small_run(
    segments: &[SegmentMeta],
    weights: &[Weight],
    width: usize,
    backlog: usize,
) -> Option<Vec<usize>> {
    let (mut waiting, mut longest, mut start) = (0, 0..0, 0);
    for (index, weight) in weights.iter().enumerate() {
        if !weight.is_small() {
            start = index + 1;
            continue;
        }
        waiting += 1;
        if index + 1 - start > longest.len() {
            longest = start..index + 1;
        }
    }
    if waiting <= backlog {
        return None;
    }
    while longest.len().min(width) >= LEAST_RUN.min(width).max(2) {
        let mut taken = longest.start..longest.end.min(longest.start + width);
        let (mut written, mut held) = (0_u64, 0_usize);
        let within = weights[taken.clone()]
            .iter()
            .take_while(|weight| {
                written += weight.of_output;
                held = held.saturating_add(weight.block);
                written <= FULL * PILE_OUTPUTS && held <= decoded_of_one()
            })
            .count();
        taken.end = taken.start + within.max(2);
        let whole = weights[taken.clone()]
            .iter()
            .map(|weight| weight.of_output)
            .sum::<u64>();
        let largest = taken
            .clone()
            .max_by_key(|index| weights[*index].of_output)?;
        // What an earlier merge made waits until as much has come behind it.
        if weights[largest].of_output * 2 > whole {
            longest.start = largest + 1;
            continue;
        }
        let run = taken.collect::<Vec<_>>();
        // The output must not end up under a full base it reaches: what is
        // older than one stays out.
        let newest = bases_in_the_way(segments, &run, |index| !weights[index].is_small())
            .into_iter()
            .map(|base| over_from(segments, base, run.last().copied()))
            .max();
        let older = |index: &&usize| Some(segments[**index].min_version) < newest;
        match run.iter().rev().find(older) {
            Some(split) => longest.start = split + 1,
            // Nor may it take a base of few rows from under a change: left
            // out, that one lies under all that comes behind it.
            None => match first_buried(segments, &run, |_| false) {
                Some(base) => longest.start = base + 1,
                None => return Some(run),
            },
        }
    }
    None
}

/// Segments that overlap one another and nothing else, or one alone: a
/// range of the key order.
struct Island {
    start: usize,
    end: usize,
    weight: u64,
    /// The weight of its largest segment.
    largest: u64,
}

impl Island {
    fn files(&self) -> usize {
        self.end - self.start
    }
}

/// The merge of neighbours in key order that retires the most files, as
/// indices in manifest order, or `None` when fewer than `pressure` files are
/// smaller than an output segment or no merge of them is worth its rewrite.
///
/// It is closed: no segment left out overlaps one taken. The output is then
/// disjoint from everything else, and which of two rows of one key and
/// version wins cannot change.
pub(super) fn neighbours(
    segments: &[SegmentMeta],
    weights: &[Weight],
    fan_in: usize,
    pressure: usize,
) -> Option<Vec<usize>> {
    let mut order = (0..segments.len()).collect::<Vec<_>>();
    order.sort_by(|left, right| segments[*left].min_key.cmp(&segments[*right].min_key));
    let islands = islands(segments, weights, &order);

    let unfinished = |island: &Island| island.weight < FINISHED;
    let small = islands
        .iter()
        .filter(|island| unfinished(island))
        .map(Island::files)
        .sum::<usize>();
    if small < pressure {
        return None;
    }
    let mut best: Option<(usize, &[Island])> = None;
    // Every stretch that cannot be made longer without holding more than one
    // output does.
    let (mut start, mut weight, mut files) = (0, 0_u64, 0_usize);
    for (place, island) in islands.iter().enumerate() {
        if !unfinished(island) {
            consider(&islands[start..place], fan_in, &mut best);
            (start, weight, files) = (place + 1, 0, 0);
            continue;
        }
        weight += island.weight;
        files += island.files();
        if weight > FULL || files > MAX_FILES {
            consider(&islands[start..place], fan_in, &mut best);
        }
        while weight > FULL || files > MAX_FILES {
            weight -= islands[start].weight;
            files -= islands[start].files();
            start += 1;
        }
    }
    consider(&islands[start..], fan_in, &mut best);

    let (_, chosen) = best?;
    let mut indices = chosen
        .iter()
        .flat_map(|island| &order[island.start..island.end])
        .copied()
        .collect::<Vec<_>>();
    indices.sort_unstable();
    Some(indices)
}

fn islands(segments: &[SegmentMeta], weights: &[Weight], order: &[usize]) -> Vec<Island> {
    let mut islands: Vec<Island> = Vec::with_capacity(order.len());
    let mut reach: Option<&PrimaryKey> = None;
    for (place, index) in order.iter().enumerate() {
        let segment = &segments[*index];
        let weight = weights[*index].of_output;
        match islands.last_mut() {
            Some(island) if reach.is_some_and(|reach| segment.min_key <= *reach) => {
                island.end = place + 1;
                island.weight += weight;
                island.largest = island.largest.max(weight);
                reach = reach.max(Some(&segment.max_key));
            }
            _ => {
                islands.push(Island {
                    start: place,
                    end: place + 1,
                    weight,
                    largest: weight,
                });
                reach = Some(&segment.max_key);
            }
        }
    }
    islands
}

/// Offers `run` as the merge to take: when it makes a finished segment, or when
/// its largest is at most half of it. Else the two sides of the island that
/// holds the largest are offered. Each step down at least halves the weight,
/// so this ends after a few.
fn consider<'a>(run: &'a [Island], fan_in: usize, best: &mut Option<(usize, &'a [Island])>) {
    let mut waiting = vec![run];
    while let Some(run) = waiting.pop() {
        let files = run.iter().map(Island::files).sum::<usize>();
        if files < 2 || best.is_some_and(|(most, _)| files <= most) {
            continue;
        }
        let weight = run.iter().map(|island| island.weight).sum::<u64>();
        let Some((place, largest)) = run
            .iter()
            .enumerate()
            .max_by_key(|(_, island)| island.largest)
        else {
            continue;
        };
        if weight >= FINISHED {
            *best = Some((files, run));
        } else if largest.largest * 2 > weight {
            waiting.push(&run[..place]);
            waiting.push(&run[place + 1..]);
        } else if files >= fan_in || weight * 2 >= FULL {
            // Fewer files than the fan-in are worth it when they fill half of
            // a segment.
            *best = Some((files, run));
        }
    }
}
