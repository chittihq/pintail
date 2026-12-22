//! Which of the source's changes a table's copy already holds.
//!
//! A table copied while its database is live is ahead of the stream. Its
//! fence says how far, and everything the stream does by table name - rows,
//! schema statements, renames - asks it the same question: does the copy
//! hold this already?

use std::collections::{BTreeMap, HashMap};

use pintail_meta::{MetaStore, SnapshotFence};

use crate::{
    CdcCheckpoint, CdcError, GtidIdentity, PositionKind, SourceLogEnd, StreamPosition,
    gtid::{MysqlGtidSet, format_uuid},
    log_order,
};

/// Fences by target index.
pub(crate) type Fences = HashMap<usize, Fence>;

/// How far one table's copy reaches.
#[derive(Clone, Debug)]
pub(crate) struct Fence {
    file: String,
    pos: u64,
    /// The transactions the copy holds, on a stream that names them. Files
    /// and offsets are one server's own: after a failover or a restore they
    /// say nothing, and the names still do.
    gtids: Option<MysqlGtidSet>,
}

/// Where an event stands in the source's log.
pub(crate) struct EventPlace<'a> {
    pub kind: PositionKind,
    pub gtid: Option<&'a GtidIdentity>,
    pub file: &'a str,
    pub pos: u64,
}

impl EventPlace<'_> {
    /// A name for the event that stays the same however often it is read:
    /// the transaction's own, or where it ends in the log.
    pub(crate) fn name(&self) -> String {
        self.gtid.map_or_else(
            || format!("{}:{}", self.file, self.pos),
            |gtid| {
                format!(
                    "{}:{}:{}",
                    format_uuid(gtid.sid),
                    gtid.tag.as_deref().unwrap_or_default(),
                    gtid.sequence
                )
            },
        )
    }
}

impl Fence {
    pub(crate) fn new(stored: SnapshotFence, kind: PositionKind) -> Self {
        Self {
            gtids: stored
                .gtid_set
                .filter(|_| matches!(kind, PositionKind::MysqlGtid))
                .and_then(|set| MysqlGtidSet::parse(&set).ok()),
            file: stored.file,
            pos: stored.position,
        }
    }

    /// Whether the copy holds what the event at `place` did.
    pub(crate) fn holds(&self, place: &EventPlace<'_>) -> bool {
        match (&self.gtids, place.gtid) {
            (Some(held), Some(gtid)) => held.contains(gtid.sid, gtid.tag.as_deref(), gtid.sequence),
            _ => log_order(place.file, place.pos) <= log_order(&self.file, self.pos),
        }
    }

    /// Whether a stream that has applied everything up to `file`:`pos`, and
    /// the transactions `applied`, has nothing left that the copy holds.
    fn passed_by(&self, applied: Option<&MysqlGtidSet>, file: &str, pos: u64) -> bool {
        match (&self.gtids, applied) {
            (Some(held), Some(applied)) => held.missing_from(applied) == 0,
            _ => {
                series(file) == series(&self.file)
                    && log_order(file, pos) >= log_order(&self.file, self.pos)
            }
        }
    }

    /// Whether only the file and offset say where the copy stands.
    pub(crate) const fn unnamed(&self) -> bool {
        self.gtids.is_none()
    }

    /// Why this fence cannot belong to the log the source is writing, which
    /// ends at `end`. A copy is never ahead of its source, so one past the
    /// end was read from another server's log, or before this one was
    /// renumbered: nothing says which changes it holds.
    pub(crate) fn past_the_end(&self, end: &SourceLogEnd) -> Option<String> {
        let elsewhere = series(&self.file) != series(&end.file)
            || log_order(&self.file, self.pos) > log_order(&end.file, end.pos);
        (self.unnamed() && elsewhere).then(|| {
            format!(
                "its copy was read at {}:{}, which is not in the source's log, now at {}:{}: the \
                 log was renumbered, and which changes the copy holds is not known",
                self.file, self.pos, end.file, end.pos
            )
        })
    }

    /// Why this fence cannot be on the way of a stream that stood in the
    /// file `from` and was resumed by the names of its transactions in the
    /// file `resumed`. The same server goes on in that file or a later one,
    /// and no later than the copy, which the stream has yet to pass. A
    /// server also names each file it goes on to, once the stream is there.
    pub(crate) fn off_the_way(&self, from: &str, resumed: &str) -> Option<String> {
        let order = |file| log_order(file, 0);
        (self.unnamed()
            && !from.is_empty()
            && from != resumed
            && (series(from) != series(resumed)
                || order(resumed) < order(from)
                || order(resumed) > order(&self.file)))
        .then(|| {
            format!(
                "its copy was read at {}:{}, and the stream went on from {from} in {resumed}: \
                 the source's log was renumbered, and which changes the copy holds is not known",
                self.file, self.pos
            )
        })
    }
}

/// A log file's name without its number: the logs of one server share it.
fn series(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(series, _)| series)
}

/// The stored fences of the tracked tables, less those the checkpoint has
/// passed, whether or not a row of the table was among what it passed.
pub(crate) fn load(
    metadata: &MetaStore,
    database_id: &str,
    tables: &BTreeMap<String, usize>,
    position: &StreamPosition,
) -> Result<Fences, CdcError> {
    let mut fences = Fences::new();
    for (name, &index) in tables {
        if let Some(stored) = metadata.snapshot_fence(database_id, name)? {
            let fence = Fence::new(stored, position.kind);
            if fence.passed_by(position.gtid_set.as_ref(), &position.file, position.pos) {
                metadata.clear_snapshot_fence(database_id, name)?;
            } else {
                fences.insert(index, fence);
            }
        }
    }
    Ok(fences)
}

/// Lifts the fences `checkpoint`, just made durable, has passed. Not before:
/// a replay from a checkpoint still behind the copy would apply what the
/// copy holds.
pub(crate) fn lift_passed<'a>(
    metadata: &MetaStore,
    database_id: &str,
    fences: &mut Fences,
    checkpoint: &CdcCheckpoint,
    name: impl Fn(usize) -> &'a str,
) -> Result<(), CdcError> {
    if fences.is_empty() {
        return Ok(());
    }
    let applied = checkpoint
        .gtid_set
        .as_deref()
        .map(MysqlGtidSet::parse)
        .transpose()?;
    let passed = fences
        .iter()
        .filter(|(_, fence)| {
            fence.passed_by(
                applied.as_ref(),
                &checkpoint.binlog_file,
                checkpoint.binlog_pos,
            )
        })
        .map(|(&index, _)| index)
        .collect::<Vec<_>>();
    for index in passed {
        fences.remove(&index);
        metadata.clear_snapshot_fence(database_id, name(index))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{EventPlace, Fence};
    use crate::{GtidIdentity, PositionKind, SourceLogEnd, gtid::MysqlGtidSet};
    use pintail_meta::SnapshotFence;

    const SERVER: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

    fn fence(file: &str, pos: u64, set: Option<&str>) -> Fence {
        Fence::new(
            SnapshotFence {
                file: file.to_owned(),
                position: pos,
                gtid_set: set.map(|set| format!("{SERVER}:{set}")),
            },
            PositionKind::MysqlGtid,
        )
    }

    fn at(file: &str, pos: u64) -> EventPlace<'_> {
        EventPlace {
            kind: PositionKind::FilePosition,
            gtid: None,
            file,
            pos,
        }
    }

    #[test]
    fn without_names_a_longer_file_name_is_the_later_one() {
        let nines = fence("binlog.999999", 500, None);
        assert!(nines.holds(&at("binlog.999999", 500)));
        assert!(!nines.holds(&at("binlog.999999", 501)));
        assert!(!nines.holds(&at("binlog.1000000", 4)));
        assert!(nines.passed_by(None, "binlog.1000000", 4));
        assert!(!nines.passed_by(None, "mysql-bin.1000000", 4));
        let million = fence("binlog.1000000", 500, None);
        assert!(million.holds(&at("binlog.999999", 900)));
        assert!(!million.passed_by(None, "binlog.999999", 900));
    }

    #[test]
    fn with_names_files_and_offsets_say_nothing() {
        let fence = fence("binlog.000462", 30508, Some("1-9"));
        let event = |sequence| GtidIdentity {
            sid: [0xaa; 16],
            tag: None,
            sequence,
        };
        for (file, pos) in [("binlog.000003", 4), ("binlog.000900", 4)] {
            for (sequence, held) in [(9, true), (10, false)] {
                let gtid = event(sequence);
                let place = EventPlace {
                    kind: PositionKind::MysqlGtid,
                    gtid: Some(&gtid),
                    file,
                    pos,
                };
                assert_eq!(fence.holds(&place), held, "{sequence} at {file}");
            }
            for (applied, passed) in [("1-8", false), ("1-9", true), ("1-30", true)] {
                let applied = MysqlGtidSet::parse(&format!("{SERVER}:{applied}")).expect("set");
                assert_eq!(fence.passed_by(Some(&applied), file, pos), passed);
            }
        }
        // Another server's ninth transaction, and one under a tag, are others.
        let mut other = event(9);
        other.tag = Some("blue".to_owned());
        assert!(!fence.holds(&EventPlace {
            kind: PositionKind::MysqlGtid,
            gtid: Some(&other),
            file: "binlog.000003",
            pos: 4
        }));
        other = event(9);
        other.sid = [0xbb; 16];
        assert!(!fence.holds(&EventPlace {
            kind: PositionKind::MysqlGtid,
            gtid: Some(&other),
            file: "binlog.000003",
            pos: 4
        }));
    }

    #[test]
    fn an_old_fence_on_a_renumbered_log_is_not_guessed_at() {
        let end = |file: &str, pos| SourceLogEnd {
            file: file.to_owned(),
            pos,
            gtid_set: None,
            clock_offset_ms: None,
            diverged: false,
        };
        let old = fence("binlog.000462", 500, None);
        assert!(old.past_the_end(&end("binlog.000003", 900)).is_some());
        assert!(old.past_the_end(&end("binlog.000462", 499)).is_some());
        assert!(old.past_the_end(&end("binlog.000462", 500)).is_none());
        assert!(old.past_the_end(&end("binlog.1000000", 4)).is_none());
        assert!(old.past_the_end(&end("mysql-bin.000900", 4)).is_some());
        assert!(old.off_the_way("binlog.000460", "binlog.000460").is_none());
        assert!(old.off_the_way("binlog.000460", "binlog.000462").is_none());
        assert!(old.off_the_way("binlog.000460", "binlog.000003").is_some());
        assert!(old.off_the_way("binlog.000460", "binlog.000500").is_some());
        assert!(
            old.off_the_way("binlog.000460", "mysql-bin.000461")
                .is_some()
        );
        assert!(old.off_the_way("", "binlog.000500").is_none());
        assert!(old.off_the_way("binlog.000463", "binlog.000463").is_none());
        let named = fence("binlog.000462", 500, Some("1-9"));
        assert!(named.past_the_end(&end("binlog.000003", 900)).is_none());
        assert!(
            named
                .off_the_way("binlog.000460", "binlog.000003")
                .is_none()
        );
    }
}
