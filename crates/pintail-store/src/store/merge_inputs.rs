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

use std::path::Path;

use pintail_types::{PrimaryKey, StoredRow, TableSchema};

use crate::{StoreError, segment};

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
    ) -> Result<Self, StoreError> {
        for meta in &inputs {
            segment::verify(directory, meta, schema)?;
        }
        let mut waiting = inputs.into_iter().enumerate().collect::<Vec<_>>();
        waiting.sort_by(|(_, left), (_, right)| right.min_key.cmp(&left.min_key));
        Ok(Self {
            directory,
            schema,
            waiting,
            open: Vec::new(),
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
            self.open.retain(|input| input.head.is_some());
        }
        winner
            .map(Some)
            .ok_or_else(|| StoreError::FormatLimit("compaction minimum has no winning row".into()))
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
        let mut inputs = MergeInputs::new(directory.path(), &schema, segments).unwrap();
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
