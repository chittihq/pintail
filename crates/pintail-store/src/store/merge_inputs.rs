//! The rows of a merge's input segments, one per key, holding only the
//! inputs the merge has reached.
//!
//! An open segment keeps one decoded block of rows in memory. A merge that
//! opened every input up front held a block of each until it reached them,
//! and a table behind on merges takes a hundred inputs in one pass: most of
//! them bases that lie side by side, of which the merge ever reads one at a
//! time. Here an input is opened when the merge reaches its lowest key and
//! closed at its last row, so what is held follows how many segments overlap
//! at one key rather than how many the merge takes.

use std::{
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

use pintail_types::{PrimaryKey, StoredRow, TableSchema};

use crate::{StoreError, segment};

/// Inputs one merge may hold open at one key, however much there is of
/// everything else: each key looks at every open input.
const MOST_OPEN: usize = 256;
/// Inputs below which a merge is not cut down any further.
pub(super) const FEWEST_OPEN: usize = 4;
/// The part of the process's descriptors one merge may take, and the part
/// all of them may. Every database merges on its own, beside the
/// connections, logs and scans of all.
const DESCRIPTORS_OF_ONE: u64 = 8;
const DESCRIPTORS_OF_ALL: u64 = 4;
/// Bytes of read buffers one merge may hold, and all of them: one buffer
/// for each column of each open input.
const BUFFERS_OF_ONE: usize = 64 * 1024 * 1024;
const BUFFERS_OF_ALL: usize = 128 * 1024 * 1024;
const READ_BUFFER: usize = 8 * 1024;
/// Bytes of decoded rows a merge may hold, and all merges: each open input
/// holds one block of its rows, and a few hundred files of a whole block
/// each would be gigabytes. Two inputs are merged whatever they hold, or
/// a table of very wide rows would never be merged again.
const DECODED_OF_ONE: usize = 256 * 1024 * 1024;

/// What the blocks one merge holds open may take.
pub(crate) fn decoded_of_one() -> usize {
    #[cfg(test)]
    if let Some(limit) =
        std::num::NonZero::new(TEST_LIMIT.load(std::sync::atomic::Ordering::Relaxed))
    {
        return limit.get();
    }
    DECODED_OF_ONE
}

/// Lets a test with small rows reach the limit; zero leaves it alone.
#[cfg(test)]
pub(super) static TEST_LIMIT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

const DECODED_OF_ALL: usize = 512 * 1024 * 1024;
/// Key, version and delete flag, stored beside a table's own columns.
const STORED_BESIDE: usize = 3;

/// What the running merges may hold open together.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Taken {
    inputs: usize,
    buffers: usize,
    decoded: usize,
}

static TAKEN: Mutex<Taken> = Mutex::new(Taken {
    inputs: 0,
    buffers: 0,
    decoded: 0,
});

fn taken() -> MutexGuard<'static, Taken> {
    TAKEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One merge's part of the descriptors and buffers, from its start until it
/// ends.
pub(super) struct OpenInputs(Taken);

impl OpenInputs {
    /// Takes what a merge needs that holds `open` of a table with `columns`
    /// columns open at one key, or nothing at all when the merges running
    /// leave less: a plan is made before this, and another database may have
    /// made its own meanwhile. Two inputs of very large rows count as what
    /// one merge may hold, so that none waits until there is no other.
    pub(super) fn take(open: Open, columns: usize) -> Option<Self> {
        let inputs = open.inputs;
        let buffers = inputs.saturating_mul(buffers_of_input(columns));
        let decoded = open.decoded.min(decoded_of_one());
        let mut taken = taken();
        let all = Taken {
            inputs: taken.inputs.saturating_add(inputs),
            buffers: taken.buffers.saturating_add(buffers),
            decoded: taken.decoded.saturating_add(decoded),
        };
        if all.inputs > part(descriptor_limit(), DESCRIPTORS_OF_ALL)
            || all.buffers > BUFFERS_OF_ALL
            || all.decoded > DECODED_OF_ALL
        {
            return None;
        }
        *taken = all;
        Some(Self(Taken {
            inputs,
            buffers,
            decoded,
        }))
    }
}

#[cfg(test)]
impl OpenInputs {
    /// Takes all but `left` of what every merge together may hold open.
    pub(super) fn leave(left: usize) -> Self {
        let inputs = left_of_all() - left;
        taken().inputs += inputs;
        Self(Taken {
            inputs,
            ..Taken::default()
        })
    }
}

/// What all merges together may hold open, less what they do.
#[cfg(test)]
pub(super) fn left_of_all() -> usize {
    part(descriptor_limit(), DESCRIPTORS_OF_ALL) - taken().inputs
}

#[cfg(test)]
pub(super) fn decoded_left_of_all() -> usize {
    DECODED_OF_ALL - taken().decoded
}

impl OpenInputs {
    /// Gives back what was taken for blocks whose size was not known, once
    /// it is.
    pub(super) fn keep(&mut self, open: Open) {
        let decoded = open.decoded.min(self.0.decoded);
        taken().decoded -= self.0.decoded - decoded;
        self.0.decoded = decoded;
    }
}

impl Drop for OpenInputs {
    fn drop(&mut self) {
        let mut taken = taken();
        taken.inputs -= self.0.inputs;
        taken.buffers -= self.0.buffers;
        taken.decoded -= self.0.decoded;
    }
}

/// One of `of` equal parts of the process's descriptors.
fn part(descriptors: u64, of: u64) -> usize {
    usize::try_from(descriptors / of).unwrap_or(usize::MAX)
}

fn buffers_of_input(columns: usize) -> usize {
    READ_BUFFER * (columns + STORED_BESIDE)
}

/// The process's limit of open files; what Docker gives by default where it
/// cannot be asked.
fn descriptor_limit() -> u64 {
    #[cfg(target_os = "linux")]
    {
        rustix::process::getrlimit(rustix::process::Resource::Nofile)
            .current
            .unwrap_or(u64::MAX)
    }
    #[cfg(not(target_os = "linux"))]
    {
        1024
    }
}

/// How many inputs a merge of a table with `columns` columns may hold open
/// at one key: of what one merge may have and of what the running ones
/// leave, the smaller.
pub(super) fn most_open(columns: usize) -> usize {
    most_open_within(columns, descriptor_limit(), *taken())
}

fn most_open_within(columns: usize, descriptors: u64, taken: Taken) -> usize {
    let by_descriptors = part(descriptors, DESCRIPTORS_OF_ONE)
        .min(part(descriptors, DESCRIPTORS_OF_ALL).saturating_sub(taken.inputs));
    let by_buffers = BUFFERS_OF_ONE.min(BUFFERS_OF_ALL.saturating_sub(taken.buffers))
        / buffers_of_input(columns);
    MOST_OPEN.min(by_descriptors).min(by_buffers)
}

/// What a merge holds open at one key: how many inputs, and the bytes of
/// their decoded blocks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Open {
    pub(super) inputs: usize,
    pub(super) decoded: usize,
}

/// The most of `inputs` whose key ranges meet at one key, and the most bytes
/// their blocks take there: each input comes with those of one of its own.
pub(super) fn deepest_overlap<'a>(
    inputs: impl Iterator<Item = (&'a segment::SegmentMeta, usize)>,
) -> Open {
    let mut by_start = inputs.collect::<Vec<_>>();
    by_start.sort_by(|(left, _), (right, _)| left.min_key.cmp(&right.min_key));
    let mut open = std::collections::BinaryHeap::new();
    let mut deepest = Open::default();
    let mut decoded = 0_usize;
    for (input, bytes) in by_start {
        while open
            .peek()
            .is_some_and(|(std::cmp::Reverse(end), _)| *end < &input.min_key)
        {
            if let Some((_, ended)) = open.pop() {
                decoded -= ended;
            }
        }
        open.push((std::cmp::Reverse(&input.max_key), bytes));
        decoded += bytes;
        deepest.inputs = deepest.inputs.max(open.len());
        deepest.decoded = deepest.decoded.max(decoded);
    }
    deepest
}

/// An input the merge is reading.
struct OpenInput {
    /// Its place among the merge's inputs: of equal versions of a key the
    /// later input's is kept.
    place: usize,
    /// Its next row; `None` only while a row is being replaced.
    head: Option<StoredRow>,
    stream: segment::SegmentRowStream,
}

pub(super) struct MergeInputs<'a> {
    directory: &'a Path,
    schema: &'a TableSchema,
    /// Inputs not reached yet, the lowest first key last.
    waiting: Vec<(usize, segment::SegmentMeta)>,
    /// Inputs being read, in the order of their places.
    open: Vec<OpenInput>,
    /// Blocks decoded of the inputs closed already.
    closed_blocks: usize,
    #[cfg(test)]
    pub(super) most_open: usize,
}

impl<'a> MergeInputs<'a> {
    /// The merge of `inputs`. Each is checked here as opening it would, so a
    /// merge that cannot read an input fails before it writes anything.
    pub(super) fn new(
        directory: &'a Path,
        schema: &'a TableSchema,
        inputs: Vec<segment::SegmentMeta>,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Self, StoreError> {
        for meta in &inputs {
            if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(super::merge_yielded());
            }
            segment::verify(directory, meta, schema)?;
        }
        let mut waiting = inputs.into_iter().enumerate().collect::<Vec<_>>();
        waiting.sort_by(|(_, left), (_, right)| right.min_key.cmp(&left.min_key));
        Ok(Self {
            directory,
            schema,
            waiting,
            open: Vec::new(),
            closed_blocks: 0,
            #[cfg(test)]
            most_open: 0,
        })
    }

    /// The newest version of the next key, in key order.
    pub(super) fn next_winner(&mut self) -> Result<Option<StoredRow>, StoreError> {
        let Some(minimum) = self.reach_next_key()? else {
            return Ok(None);
        };
        let mut winner: Option<StoredRow> = None;
        let mut ended = false;
        for input in &mut self.open {
            while let Some(candidate) = input.head.take_if(|row| row.key() == &minimum) {
                if winner
                    .as_ref()
                    .is_none_or(|current| candidate.version() >= current.version())
                {
                    winner = Some(candidate);
                }
                input.head = input.stream.next_row()?;
            }
            ended |= input.head.is_none();
        }
        if ended {
            // An input is closed with its last row: its decoded block and
            // its file handles go here, not when the merge ends.
            let closed_blocks = &mut self.closed_blocks;
            self.open.retain(|input| {
                if input.head.is_none() {
                    *closed_blocks += input.stream.blocks_decoded;
                }
                input.head.is_some()
            });
        }
        winner
            .map(Some)
            .ok_or_else(|| StoreError::FormatLimit("compaction minimum has no winning row".into()))
    }

    /// Blocks decoded so far.
    pub(super) fn blocks_decoded(&self) -> usize {
        let open = self.open.iter().map(|input| input.stream.blocks_decoded);
        self.closed_blocks + open.sum::<usize>()
    }

    /// Opens every waiting input that can hold the next key, and answers
    /// that key.
    fn reach_next_key(&mut self) -> Result<Option<PrimaryKey>, StoreError> {
        loop {
            let minimum = self
                .open
                .iter()
                .filter_map(|input| input.head.as_ref().map(StoredRow::key))
                .min();
            let reached = self
                .waiting
                .last()
                .is_some_and(|(_, meta)| minimum.is_none_or(|minimum| meta.min_key <= *minimum));
            if !reached {
                return Ok(minimum.cloned());
            }
            let Some((place, meta)) = self.waiting.pop() else {
                return Ok(minimum.cloned());
            };
            let mut stream = segment::SegmentRowStream::open(self.directory, &meta, self.schema)?;
            let Some(head) = stream.next_row()? else {
                continue;
            };
            // Rows below the recorded first key would come out of order.
            if head.key() < &meta.min_key {
                return Err(StoreError::FormatLimit(format!(
                    "segment {} starts below its recorded first key",
                    meta.file_name
                )));
            }
            let at = self.open.partition_point(|input| input.place < place);
            self.open.insert(
                at,
                OpenInput {
                    place,
                    head: Some(head),
                    stream,
                },
            );
            #[cfg(test)]
            {
                self.most_open = self.most_open.max(self.open.len());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{StoreOptions, TableStore};
    use super::*;
    use pintail_types::{Column, DataType, KeyPart, Value};

    #[test]
    fn merges_open_no_more_than_their_share_of_descriptors_and_buffers() {
        let within = |columns, descriptors, inputs, buffers| {
            let taken = Taken {
                inputs,
                buffers,
                decoded: 0,
            };
            most_open_within(columns, descriptors, taken)
        };
        // Docker's default soft limit, the bare binary's, the compose file's.
        assert_eq!(within(3, 1_024, 0, 0), 128);
        assert_eq!(within(3, 65_536, 0, 0), 256);
        assert_eq!(within(40, 1_024, 0, 0), 128);
        assert_eq!(within(40, 65_536, 0, 0), 190);
        assert_eq!(within(40, 1_048_576, 0, 0), 190);
        // The others' merges count: of 1,024 descriptors all take 256.
        assert_eq!(within(40, 1_024, 100, 0), 128);
        assert_eq!(within(40, 1_024, 200, 0), 56);
        assert_eq!(within(40, 1_024, 300, 0), 0);
        let megabyte = 1024 * 1024;
        assert_eq!(within(40, 65_536, 190, 64 * megabyte), 190);
        assert_eq!(within(40, 65_536, 380, 127 * megabyte), 2);
    }

    /// The merges of a process share one budget: the third finds what the
    /// first two left, and all of it once they are done.
    #[test]
    fn merges_take_from_one_budget_and_give_it_back() {
        let open = |inputs| Open { inputs, decoded: 0 };
        let left = OpenInputs::leave(100);
        let first = OpenInputs::take(open(most_open(2).min(40)), 2).unwrap();
        let second = OpenInputs::take(open(most_open(2).min(40)), 2).unwrap();
        assert_eq!(most_open(2), 20);
        // One that planned with the same forty in mind gets none of them.
        assert!(OpenInputs::take(open(40), 2).is_none());
        assert_eq!(most_open(2), 20, "all or nothing");
        let third = OpenInputs::take(open(20), 2).unwrap();
        assert_eq!(most_open(2), 0);
        drop((first, second, third));
        assert_eq!(most_open(2), 100);
        // Buffers count the same way: a hundred inputs of 2,000 columns need
        // more than all merges may have.
        assert!(OpenInputs::take(open(100), 2_000).is_none());
        drop(left);
        // And so do decoded blocks. None waits until there is no other: two
        // inputs that hold more than one merge may count as what it may.
        let decoding = |megabytes: usize| Open {
            inputs: 2,
            decoded: megabytes * 1024 * 1024,
        };
        let first = OpenInputs::take(decoding(200), 2).unwrap();
        let second = OpenInputs::take(decoding(3_000), 2).unwrap();
        assert!(OpenInputs::take(decoding(100), 2).is_none());
        drop(first);
        assert!(OpenInputs::take(decoding(100), 2).is_some());
        drop(second);
        assert_eq!(*taken(), Taken::default());
    }

    /// Bases side by side are read one at a time: a merge holds the inputs
    /// that reach the key it is at, not all of those it takes.
    #[test]
    fn a_merge_holds_only_the_inputs_that_reach_its_key() {
        let directory = tempfile::tempdir().unwrap();
        let schema =
            TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap();
        let options = StoreOptions {
            background_compaction: false,
            compaction_fan_in: 1_000,
            compaction_file_pressure: 1_000,
            ..StoreOptions::default()
        };
        let mut table = TableStore::open(directory.path(), schema.clone(), options).unwrap();
        let mut flush = |ids: std::ops::Range<u64>, version| {
            let rows = ids
                .map(|id| {
                    StoredRow::new(
                        PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
                        vec![Value::UInt64(id)],
                        version,
                        false,
                    )
                })
                .collect();
            table.ingest(rows).unwrap();
            table.flush().unwrap();
        };
        for base in 0..20 {
            flush(base * 100..(base + 1) * 100, 1);
        }
        // Changes over the whole table: one more input at every key.
        flush(0..2_000, 2);
        let segments = table.manifest.segments.clone();
        assert_eq!(segments.len(), 21);
        let open = deepest_overlap(segments.iter().map(|meta| (meta, 10)));
        assert_eq!((open.inputs, open.decoded), (2, 20));
        let mut inputs = MergeInputs::new(directory.path(), &schema, segments, None).unwrap();
        let mut rows = 0;
        while let Some(row) = inputs.next_winner().unwrap() {
            assert_eq!(
                (row.key().parts(), row.version()),
                (&[KeyPart::UInt64(rows)][..], 2)
            );
            rows += 1;
        }
        assert_eq!(rows, 2_000);
        assert_eq!(inputs.most_open, 2);
    }
}
