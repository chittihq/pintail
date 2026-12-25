//! Where the stream of a server's log begins that goes by the names of
//! transactions.
//!
//! The server is told which transactions are here, and begins with the newest
//! file before which it had no other. A transaction without a name counts for
//! nothing in that: a file that holds only such is stepped over without a
//! word, and that is what a source writes while its `gtid_mode` is on its way
//! to `ON` or from there. So where the server begins after the file this
//! mirror stands in, the log is opened at the place itself, with the names
//! beside it. The server then sends what is missing from there on, and refuses
//! at a transaction without a name, which costs a copy of everything.
//!
//! Two things are kept for that. The place is one record, of a server, a file,
//! how that began and the offset, and is written with the position or not at
//! all. And a server that was seen in such a mode is owed for: what it wrote
//! then has to be read from the place in its own log.
//!
//! Where there is a place in the log of the server that answers, the mirror
//! goes on only if that is still the same log: it has the file, that began
//! when it did, and can be read from the offset on. A log that was started
//! over, purged, cut short or renamed cannot show what came after the place,
//! so everything is copied then, and the reason logged, unless the server has
//! another history now, which is for an operator to say. The next place is one
//! in the log as it is now, so that costs one copy. A server that does not
//! date its files proves nothing and is not asked to.
//!
//! What another server was seen to write without a name could be here only by
//! its log, which is read from the place, or by a copy. So it matters where
//! there is no place, and until something was copied. For the server itself it
//! matters until its own log was read, or it was copied from.

use mysql_async::binlog::events::{Event, EventData};
use pintail_meta::{FileBegun, LogPlace, MetaStore, Owed};

use crate::{
    CdcError, SourceServer, guard,
    lineage::{self, LogHead},
    log_base_name, log_order, sanitize_binlog_filename,
};

/// What is known of the place when a server is asked for its log.
#[derive(Clone, Debug)]
pub(crate) struct Stand {
    /// The place, in the log of the server that answers.
    place: Option<LogPlace>,
    /// It was recorded with the position. Otherwise an earlier release left
    /// the name of the file, and how the server's file of that name began: all
    /// of that file is read then.
    recorded: bool,
    /// The servers that were seen without `gtid_mode = ON`.
    owed: Vec<Owed>,
    server: String,
}

/// What follows from where the server begins, or has at the place.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    /// The stream goes on as the server began it.
    AsBegun,
    /// The place has to be looked at first.
    Look,
    /// The log is opened at the place.
    AtThePlace,
    /// Everything is copied, for this reason.
    Copy(Copy),
}

/// Why everything has to be copied. It is not at once: a server whose history
/// is another one now loses the place too, and there an operator decides. The
/// file that the stream opens says whether it is that.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Copy {
    pub(crate) why: String,
    /// The log is another one for certain, and not only purged or cut short.
    pub(crate) started_over: bool,
}

/// What a server has at a place in its log.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Look {
    /// No such file. It was purged, or the log was started over or renamed.
    NoFile,
    /// A file that began then, by the server of that number, where it says so,
    /// and whether it can be read from the offset on.
    File {
        begun: Option<(u32, u32)>,
        readable: bool,
    },
}

impl Stand {
    /// For a stream of the log of `server` at the position of `database_id`,
    /// which names `file`.
    pub(crate) fn of(
        metadata: &MetaStore,
        database_id: &str,
        server: &str,
        file: &str,
    ) -> Result<Self, CdcError> {
        let recorded = metadata.log_place(database_id)?;
        let place = match &recorded {
            Some(place) => Some(place.clone()).filter(|place| place.server == server),
            // Not where a place was recorded: that one is another server's.
            None => lineage::beginning_in(metadata, database_id, server, file)?
                .filter(LogHead::tells)
                .map(|head| LogPlace {
                    server: server.to_owned(),
                    file: file.to_owned(),
                    position: 4,
                    begun: begun(&head),
                    outlived: false,
                }),
        };
        Ok(Self {
            recorded: recorded.is_some()
                && place.as_ref().is_some_and(|place| place.begun.is_some()),
            place,
            owed: metadata.servers_owed_for(database_id)?,
            server: server.to_owned(),
        })
    }

    pub(crate) const fn place(&self) -> Option<&LogPlace> {
        self.place.as_ref()
    }

    /// Whether the place was recorded, and says which file it is in.
    pub(crate) const fn is_recorded(&self) -> bool {
        self.recorded
    }

    /// Whether this server was seen without `gtid_mode = ON`, and its log not
    /// read past that.
    pub(crate) fn owes(&self) -> bool {
        self.owed.iter().any(|owed| owed.server == self.server)
    }

    /// The servers for which a transaction without a name may be missing that
    /// the log of this one does not have to show.
    fn unread(&self) -> Vec<&str> {
        let counts = |owed: &&Owed| !owed.settled || owed.server == self.server;
        let owed = self.owed.iter().filter(counts);
        owed.map(|owed| owed.server.as_str()).collect()
    }

    /// Whether anything can follow from where the server begins.
    pub(crate) fn matters(&self) -> bool {
        self.place.is_some() || !self.unread().is_empty()
    }

    /// The server begins in the file `begins`.
    pub(crate) fn begins(&self, begins: &str) -> Step {
        if self.recorded {
            return Step::Look;
        }
        let unread = self.unread();
        if !unread.is_empty() {
            let why = format!(
                "server {} did not have gtid_mode = ON for a while, and what it wrote without a \
                 GTID cannot be told: this mirror has no place in the log of server {}, which \
                 answers now",
                unread.join(" and "),
                self.server
            );
            return Step::Copy(Copy {
                why,
                started_over: false,
            });
        }
        match &self.place {
            Some(place) if is_before(place, begins) => Step::Look,
            _ => Step::AsBegun,
        }
    }

    /// The server begins in the file `begins`, which says that it `began` then.
    /// That is enough where the place is in the file of that name, and no other
    /// one can say the same: it is this one or it is not, and all of it is read.
    /// `None` where the place has to be looked at.
    pub(crate) fn told_by_its_file(&self, begins: &str, began: Option<(u32, u32)>) -> Option<Step> {
        let place = self.place.as_ref();
        let place = place.filter(|place| self.recorded && place.file == begins)?;
        let alone = match place.begun? {
            FileBegun::At(..) => place.outlived,
            FileBegun::Until(then) => began?.0 < then,
        };
        if begins_as(place, began)? {
            return alone.then_some(Step::AsBegun);
        }
        let look = Look::File {
            begun: began,
            readable: true,
        };
        Some(self.seen(&look, begins))
    }

    /// The server begins in the file `begins`, and has this at the place.
    pub(crate) fn seen(&self, look: &Look, begins: &str) -> Step {
        let Some(place) = &self.place else {
            return Step::AsBegun;
        };
        let started_over = match look {
            Look::NoFile => !is_before(place, begins),
            Look::File { begun, .. } => begins_as(place, *begun) == Some(false),
        };
        let why = match look {
            Look::NoFile => "is gone",
            Look::File { begun, readable } => match begins_as(place, *begun) {
                Some(false) => "is another file now: the log was started over",
                _ if !readable => "cannot be read from there on",
                None if self.recorded => return Step::AsBegun,
                _ if is_before(place, begins) => return Step::AtThePlace,
                // It is read on the way, from its beginning.
                _ => return Step::AsBegun,
            },
        };
        if !self.recorded {
            return Step::AsBegun;
        }
        let why = format!(
            "{}, where this mirror stands at {}, {why}, and the source goes on in {begins}: a \
             transaction without a GTID after that would not be missed",
            place.file, place.position
        );
        Step::Copy(Copy { why, started_over })
    }
}

/// Whether the log goes on after the file of `place` where it goes on in
/// `begins`.
fn is_before(place: &LogPlace, begins: &str) -> bool {
    log_base_name(&place.file) == log_base_name(begins)
        && log_order(&place.file, 0) < log_order(begins, 0)
}

/// Whether the file of `place` is the one of its name that began then, by the
/// server of that number. `None` where one of the two is not known.
///
/// A server dates it to the second. One that is started over within the second
/// in which the file began, or a copy was made, is told by the offset alone.
fn begins_as(place: &LogPlace, begun: Option<(u32, u32)>) -> Option<bool> {
    let (time, by) = begun?;
    Some(match place.begun? {
        FileBegun::At(then, whose) => (then, whose) == (time, by),
        FileBegun::Until(then) => time <= then,
    })
}

/// How a file began, where the server said so.
fn dated(head: &LogHead) -> Option<(u32, u32)> {
    head.tells().then_some((head.begun, head.server))
}

/// The same as a place records it.
pub(crate) fn begun(head: &LogHead) -> Option<FileBegun> {
    dated(head).map(|(time, by)| FileBegun::At(time, by))
}

/// Whether a log that is read up to the beginning of `file` was read up to that
/// of `until`.
pub(crate) fn has_come_to(file: &str, until: &str) -> bool {
    log_base_name(file) == log_base_name(until) && log_order(file, 0) >= log_order(until, 0)
}

/// The file a stream begins in, by its first event.
pub(crate) fn begins_in(event: &Event) -> Result<Option<String>, CdcError> {
    Ok(match crate::event::decode_event(event)? {
        Some(EventData::RotateEvent(rotate)) if !rotate.name().is_empty() => {
            Some(sanitize_binlog_filename(&rotate.name())?)
        }
        _ => None,
    })
}

/// How the file began that a stream has opened, by the event that opens it.
pub(crate) fn dated_by(event: &Event) -> Option<(u32, u32)> {
    let header = event.header();
    (header.timestamp() != 0).then(|| (header.timestamp(), header.server_id()))
}

/// Whether a file that began then is another one than that of `place`: the log
/// was started over since it was looked at.
pub(crate) fn is_another(place: &LogPlace, began: Option<(u32, u32)>) -> bool {
    begins_as(place, began) == Some(false)
}

/// Looks at what the server has at `place`.
pub(crate) async fn look(
    source: &guard::Source,
    server: &SourceServer,
    place: &LogPlace,
) -> Result<Look, CdcError> {
    let opened = guard::open_log_of(source, server, &place.file, place.position).await?;
    if opened.lacks_the_file() {
        return Ok(Look::NoFile);
    }
    if !opened.refused.as_deref().is_some_and(is_of_the_place) {
        return Ok(Look::File {
            begun: opened.head.as_ref().and_then(dated),
            readable: true,
        });
    }
    // The refusal can come before the file has said how it began.
    let opened = guard::open_log_of(source, server, &place.file, 4).await?;
    Ok(Look::File {
        begun: opened.head.as_ref().and_then(dated),
        readable: false,
    })
}

/// The last file of the log that has `file`, for an account that may not ask
/// for it: the one after which there is no other.
pub(crate) async fn last_file(
    source: &guard::Source,
    server: &SourceServer,
    file: &str,
) -> Result<Option<String>, CdcError> {
    /// So many it asks for at a time. The rest is for the next look.
    const FILES: usize = 16;
    let mut last = file.to_owned();
    for _ in 0..FILES {
        let Some(next) = next_file(&last) else {
            return Ok(None);
        };
        let opened = guard::open_log_of(source, server, &next, 4).await?;
        if opened.lacks_the_file() {
            return Ok(Some(last));
        }
        last = next;
    }
    Ok(None)
}

/// The name of the file after `file`.
fn next_file(file: &str) -> Option<String> {
    let (base, number) = file.rsplit_once('.')?;
    let next = number.parse::<u64>().ok()?.checked_add(1)?;
    Some(format!("{base}.{next:0width$}", width = number.len()))
}

/// Whether a server refuses because of where it is asked to begin. A
/// transaction without a name right there is refused as well, and is what the
/// place is asked for.
fn is_of_the_place(refusal: &str) -> bool {
    !is_of_a_nameless(refusal)
}

/// Whether a server refuses to send a transaction that has no name.
pub(crate) fn is_of_a_nameless(refusal: &str) -> bool {
    refusal.to_ascii_lowercase().contains("anonymous")
}

#[cfg(test)]
mod tests {
    use pintail_meta::{FileBegun, LogPlace, Owed};

    use super::{Look, Stand, Step, is_of_a_nameless, next_file};

    fn stand(begun: Option<FileBegun>, owed: &[(&str, bool)]) -> Stand {
        let owed = owed.iter().map(|(server, settled)| Owed {
            server: (*server).to_owned(),
            settled: *settled,
        });
        Stand {
            place: Some(LogPlace {
                server: "a".to_owned(),
                file: "bin.000005".to_owned(),
                position: 900,
                begun,
                outlived: false,
            }),
            recorded: begun.is_some(),
            owed: owed.collect(),
            server: "a".to_owned(),
        }
    }

    fn file(time: u32, readable: bool) -> Look {
        let begun = (time != 0).then_some((time, 1));
        Look::File { begun, readable }
    }

    #[test]
    fn only_the_same_log_is_read_on() {
        let copies = |step: Step| matches!(step, Step::Copy(_));
        for begun in [FileBegun::At(70, 1), FileBegun::Until(75)] {
            let stand = stand(Some(begun), &[]);
            for begins in ["bin.000005", "bin.000007", "bin.000002", "other.000001"] {
                assert_eq!(stand.begins(begins), Step::Look);
                assert!(copies(stand.seen(&Look::NoFile, begins)), "{begins}");
                assert!(copies(stand.seen(&file(76, true), begins)), "{begins}");
                assert!(copies(stand.seen(&file(70, false), begins)), "{begins}");
                assert!(copies(stand.seen(&file(0, false), begins)), "{begins}");
                // One that does not date its files would be copied for good.
                assert_eq!(stand.seen(&file(0, true), begins), Step::AsBegun);
            }
            assert_eq!(stand.seen(&file(70, true), "bin.000007"), Step::AtThePlace);
            for begins in ["bin.000005", "bin.000002"] {
                assert_eq!(stand.seen(&file(70, true), begins), Step::AsBegun);
            }
        }
    }

    #[test]
    fn a_file_that_no_other_can_pass_for_is_not_looked_at() {
        let file = "bin.000005";
        for (begun, outlived, told) in [
            (FileBegun::At(70, 1), true, true),
            (FileBegun::At(70, 1), false, false),
            (FileBegun::Until(71), false, true),
            (FileBegun::Until(70), false, false),
        ] {
            let mut stand = stand(Some(begun), &[]);
            stand.place.as_mut().expect("a place").outlived = outlived;
            let same = stand.told_by_its_file(file, Some((70, 1)));
            assert_eq!(same, told.then_some(Step::AsBegun), "{begun:?}");
            let another = stand.told_by_its_file(file, Some((72, 1)));
            assert!(matches!(another, Some(Step::Copy(copy)) if copy.started_over));
            assert_eq!(stand.told_by_its_file(file, None), None);
            assert_eq!(stand.told_by_its_file("bin.000006", Some((70, 1))), None);
        }
    }

    #[test]
    fn another_server_is_owed_for_where_there_is_no_place() {
        for owed in [("a", false), ("a", true), ("b", false), ("b", true)] {
            let placed = stand(Some(FileBegun::At(70, 1)), &[owed]);
            assert_eq!(placed.begins("bin.000005"), Step::Look);
            let nowhere = stand(None, &[owed]);
            let copies = matches!(nowhere.begins("bin.000005"), Step::Copy(_));
            assert_eq!(copies, owed != ("b", true), "{owed:?}");
        }
    }

    #[test]
    fn files_are_numbered_on() {
        assert_eq!(next_file("bin.000009").as_deref(), Some("bin.000010"));
        assert_eq!(next_file("bin.999999").as_deref(), Some("bin.1000000"));
        assert_eq!(next_file("bin"), None);
    }

    #[test]
    fn a_transaction_without_a_name_says_nothing_against_the_place() {
        assert!(is_of_a_nameless(
            "Cannot replicate anonymous transaction when @@GLOBAL.GTID_MODE = ON, at file \
             ./mysql-bin.000005, position 509."
        ));
        assert!(!is_of_a_nameless(
            "Client requested source to start replication from position > file size"
        ));
    }
}
