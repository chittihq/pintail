//! Where the stream of a server's log begins that goes by the names of
//! transactions.
//!
//! The server is told which transactions are here, and begins with the newest
//! file before which it had no other. A transaction without a name counts for
//! nothing in that: a file that holds only such is stepped over without a
//! word, and that is what a source writes while its `gtid_mode` is on its way
//! to `ON` or from there. So the log is opened at the place this mirror stands
//! at, with the names beside it. The server then sends what is missing from
//! there on, and refuses at a transaction without a name, which costs a copy
//! of everything.
//!
//! Two things are kept for that. The place is one record, of a server, a file,
//! how that began and the offset, and is written with the position or not at
//! all. And a server that was seen in such a mode is owed for: what it wrote
//! then has to be read from the place in its own log.
//!
//! Where there is a place in the log of the server that answers, the mirror
//! goes on only if that is still the same log: it has the file, that says that
//! it began when it did, and can be read from the offset on. Nothing but what
//! the file says counts, and no clock. A log that was started over, purged,
//! cut short or renamed cannot show what came after the place, so everything
//! is copied then, and the reason logged, unless the server has another
//! history now, which is for an operator to say: see
//! [`crate::guard::another_history`]. The next place is one in the log as it is
//! now, so that costs one copy. A server that does not date its files proves
//! nothing and is not asked to.
//!
//! What another server was seen to write without a name could be here only by
//! its log, which is read from the place, or by a copy. So it matters where
//! there is no place, until everything was copied from the server that answers,
//! or from the one that wrote it: see [`Owed::counts_at`].

use mysql_async::binlog::events::{Event, EventData};
use pintail_meta::{LogPlace, MetaStore, Owed};

use crate::{
    CdcError, MysqlError, SourceServer,
    gtid::MysqlGtidSet,
    guard,
    lineage::{self, LogHead},
    log_base_name, log_order, sanitize_binlog_filename,
};

/// What is known of the place when a server is asked for its log.
#[derive(Clone, Debug)]
pub(crate) struct Stand {
    /// The place that was recorded in the log of the server that answers.
    place: Option<LogPlace>,
    /// Where none was, in any log: the file an earlier release has left the
    /// name of, and that the server had one of that name. All of it is read.
    read_before: Option<(String, (u32, u32))>,
    /// The servers that were seen without `gtid_mode = ON`.
    owed: Vec<Owed>,
    server: String,
}

/// What the server has said before it is asked for its log.
#[derive(Clone, Debug, Default)]
pub(crate) struct Before {
    /// The transactions its sessions hold, asked for first, and those it has
    /// executed.
    pub(crate) owned: Option<MysqlGtidSet>,
    pub(crate) executed: MysqlGtidSet,
}

/// Where the log is opened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Open {
    /// At the place, with the names beside it.
    AtThePlace,
    /// Where the server begins by the names alone, once the place was looked
    /// at. Something before it may be missing here.
    AfterALook,
    /// Where the server begins by the names alone.
    ByName,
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
        metadata.settle_what_was_copied(database_id)?;
        let recorded = metadata.log_place(database_id)?;
        let read_before = if recorded.is_none() {
            lineage::beginning_in(metadata, database_id, server, file)?
                .as_ref()
                .and_then(dated)
                .map(|begun| (file.to_owned(), begun))
        } else {
            // Not where a place was recorded: that one is another server's.
            None
        };
        Ok(Self {
            place: recorded.filter(|place| place.server == server),
            read_before,
            owed: metadata.servers_owed_for(database_id)?,
            server: server.to_owned(),
        })
    }

    pub(crate) const fn place(&self) -> Option<&LogPlace> {
        self.place.as_ref()
    }

    /// Whether this server was seen without `gtid_mode = ON`, and its log not
    /// read past that.
    pub(crate) fn owes(&self) -> bool {
        let mut owed = self.owed.iter();
        owed.any(|owed| owed.server == self.server && owed.is_unread())
    }

    /// Where the log is opened of a server that said this `before`, to which
    /// `applied` is told.
    ///
    /// At the place the server passes over what is before it. That is right
    /// where all of that is here: it was when the place was recorded, or is now
    /// that the server has executed nothing else, and nothing is on its way. Where
    /// it was not after all, the end of the log tells: where that is `untold`,
    /// the place is not relied on.
    pub(crate) fn opens(&self, applied: &MysqlGtidSet, before: &Before, untold: bool) -> Open {
        match &self.place {
            Some(place) if place.whole && !untold => Open::AtThePlace,
            Some(_) => {
                let nothing_comes = before.owned.as_ref().is_some_and(MysqlGtidSet::is_empty)
                    && before.executed.minus(applied).is_empty();
                if nothing_comes {
                    Open::AtThePlace
                } else {
                    Open::AfterALook
                }
            }
            None => Open::ByName,
        }
    }

    /// Why everything has to be copied where there is no place in the log of
    /// the server.
    pub(crate) fn owed_elsewhere(&self) -> Option<String> {
        if self.place.is_some() {
            return None;
        }
        let owed = self.owed.iter();
        let owed = owed.filter(|owed| owed.counts_at(&self.server));
        let owed = owed.map(|owed| owed.server.as_str()).collect::<Vec<_>>();
        (!owed.is_empty()).then(|| {
            format!(
                "server {} did not have gtid_mode = ON for a while, and what it wrote without a \
                 GTID cannot be told: this mirror has no place in the log of server {}, which \
                 answers now",
                owed.join(" and "),
                self.server
            )
        })
    }

    /// The file that was read before, where the server begins in a later one.
    /// It is worth a look: files with transactions without a name can be
    /// between the two.
    pub(crate) fn read_before(&self, begins: &str) -> Option<(&str, (u32, u32))> {
        let (file, begun) = self.read_before.as_ref()?;
        is_before(file, begins).then_some((file.as_str(), *begun))
    }
}

/// Why everything has to be copied where the file of `place` says that it began
/// then. `None` where it is the one that was read. A place is recorded only in a
/// file that said when it began, so one that does not say it is no proof.
pub(crate) fn another_file(place: &LogPlace, begun: Option<(u32, u32)>) -> Option<&'static str> {
    match begun {
        Some(begun) if begun == place.begun => None,
        Some(_) => Some("is another file now: the log was started over"),
        None => Some("does not say any more when it was begun"),
    }
}

/// Why everything has to be copied where the server refuses its log at the
/// place. `None` where that has another reason than the place.
pub(crate) fn refused(error: &MysqlError) -> Option<&'static str> {
    let MysqlError::Server(server) = error else {
        return None;
    };
    if server.code != 1236 || crate::is_of_the_mode(error) || is_of_a_nameless(&server.message) {
        return None;
    }
    Some(if guard::lacks_the_file(&server.message) {
        "is gone"
    } else {
        "cannot be read from there on"
    })
}

/// The reason for a copy, `why` being what became of the place.
pub(crate) fn is_lost(place: &LogPlace, why: &str, goes_on_in: Option<&str>) -> String {
    format!(
        "{}, where this mirror stands at {}, {why}, and the source goes on in {}: a transaction \
         without a GTID after that would not be missed",
        place.file,
        place.position,
        goes_on_in.unwrap_or("another file")
    )
}

/// How a file began, where the server said so.
pub(crate) fn dated(head: &LogHead) -> Option<(u32, u32)> {
    head.tells().then_some((head.begun, head.server))
}

/// Whether the log goes on after `file` where it goes on in `begins`.
pub(crate) fn is_before(file: &str, begins: &str) -> bool {
    log_base_name(file) == log_base_name(begins) && log_order(file, 0) < log_order(begins, 0)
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

/// What a server says that has a file and cannot open it.
pub(crate) const UNREADABLE: &str = "cannot be opened by the source";

/// What became of `place`, by a look at it. `None` where the log can be read
/// from there on.
pub(crate) async fn look(
    source: &guard::Source,
    server: &SourceServer,
    place: &LogPlace,
) -> Result<Option<&'static str>, CdcError> {
    let at = (place.file.as_str(), place.position);
    let opened = guard::opens_in_time(source, server, at).await?;
    if opened.is_unreadable() {
        return Ok(Some(UNREADABLE));
    }
    if opened.lacks_the_file() {
        return Ok(Some("is gone"));
    }
    let head = opened.head.as_ref();
    let another = head.and_then(|head| another_file(place, dated(head)));
    if another.is_some() || !opened.is_refused_there() {
        return Ok(another);
    }
    // The refusal can come before the file has said how it began.
    let opened = guard::open_log_of(source, server, &place.file, 4).await?;
    let head = opened.head.as_ref();
    let another = head.and_then(|head| another_file(place, dated(head)));
    Ok(another.or(Some("cannot be read from there on")))
}

/// Whether the server still has `file`, begun then.
pub(crate) async fn still_has(
    source: &guard::Source,
    server: &SourceServer,
    (file, begun): (&str, (u32, u32)),
) -> Result<bool, CdcError> {
    let opened = guard::open_log_of(source, server, file, 4).await?;
    Ok(!opened.lacks_the_file()
        && !opened.is_refused_there()
        && opened.head.as_ref().and_then(dated) == Some(begun))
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
pub(crate) fn next_file(file: &str) -> Option<String> {
    let (base, number) = file.rsplit_once('.')?;
    let next = number.parse::<u64>().ok()?.checked_add(1)?;
    Some(format!("{base}.{next:0width$}", width = number.len()))
}

/// Whether a server refuses to send a transaction that has no name.
pub(crate) fn is_of_a_nameless(refusal: &str) -> bool {
    refusal.to_ascii_lowercase().contains("anonymous")
}

#[cfg(test)]
mod tests {
    use mysql_async::ServerError;
    use pintail_meta::{LogPlace, Owed};

    use super::{Before, Open, Stand, another_file, is_of_a_nameless, next_file, refused};
    use crate::{MysqlError, gtid::MysqlGtidSet};

    fn place(whole: bool) -> LogPlace {
        LogPlace {
            server: "a".to_owned(),
            file: "bin.000005".to_owned(),
            position: 900,
            begun: (70, 1),
            whole,
            ahead: String::new(),
        }
    }

    fn stand(place: Option<LogPlace>, owed: &[Owed]) -> Stand {
        Stand {
            place,
            read_before: Some(("bin.000005".to_owned(), (70, 1))),
            owed: owed.to_vec(),
            server: "a".to_owned(),
        }
    }

    fn set(names: &str) -> MysqlGtidSet {
        MysqlGtidSet::parse(names).expect("a set")
    }

    #[test]
    fn no_clock_says_that_a_file_is_the_same() {
        let place = place(true);
        assert_eq!(another_file(&place, Some((70, 1))), None);
        assert!(another_file(&place, None).is_some(), "no proof");
        for other in [(69, 1), (71, 1), (70, 2)] {
            assert!(another_file(&place, Some(other)).is_some(), "{other:?}");
        }
    }

    #[test]
    fn a_refusal_is_of_the_place_or_not() {
        let said = |code, message: &str| {
            refused(&MysqlError::Server(ServerError {
                code,
                message: message.to_owned(),
                state: "HY000".to_owned(),
            }))
        };
        let gone = "Could not find first log file name in binary log index file";
        assert_eq!(said(1236, gone), Some("is gone"));
        for lost in [
            "Client requested source to start replication from position > file size",
            "bogus data in log event",
            "could not find next log",
        ] {
            assert_eq!(said(1236, lost), Some("cannot be read from there on"));
        }
        for other in [
            "Cannot replicate anonymous transaction when @@GLOBAL.GTID_MODE = ON, at file \
             ./mysql-bin.000005, position 509.",
            "The replication sender thread cannot start in AUTO_POSITION mode: this server has \
             GTID_MODE = OFF_PERMISSIVE instead of ON.",
        ] {
            assert_eq!(said(1236, other), None);
        }
        assert_eq!(said(1040, "Too many connections"), None);
    }

    /// Without the lock a copy can name a place that a transaction before it has
    /// yet to reach. At the place the server would pass over that one.
    #[test]
    fn a_place_with_something_missing_before_it_is_not_opened() {
        let applied = set("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-9");
        let more = set("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-10");
        let none = Some(MysqlGtidSet::default());
        let opened = |whole, untold, owned: &Option<MysqlGtidSet>, executed: &MysqlGtidSet| {
            let before = Before {
                owned: owned.clone(),
                executed: executed.clone(),
            };
            stand(Some(place(whole)), &[]).opens(&applied, &before, untold)
        };
        // Without the end of the log nothing tells that something is missing.
        assert_eq!(opened(true, true, &none, &more), Open::AfterALook);
        assert_eq!(opened(true, true, &none, &applied), Open::AtThePlace);
        let opens = |whole, owned: &_, executed: &_| opened(whole, false, owned, executed);
        assert_eq!(opens(true, &None, &more), Open::AtThePlace);
        assert_eq!(opens(false, &none, &applied), Open::AtThePlace);
        assert_eq!(opens(false, &none, &more), Open::AfterALook);
        assert_eq!(
            opens(false, &Some(more.clone()), &applied),
            Open::AfterALook
        );
        assert_eq!(opens(false, &None, &applied), Open::AfterALook);
        let nowhere = stand(None, &[]).opens(&applied, &Before::default(), false);
        assert_eq!(nowhere, Open::ByName);
    }

    #[test]
    fn a_server_is_owed_for_where_nothing_was_copied_since() {
        for (server, settled_by, copying, since, copies) in [
            ("a", vec![], None, false, true),
            ("a", vec!["b"], None, false, true),
            ("a", vec!["a"], None, false, false),
            ("a", vec!["a"], None, true, true),
            ("a", vec!["a"], Some("b"), false, true),
            ("a", vec![], Some("a"), false, false),
            ("a", vec![], Some("a"), true, true),
            ("b", vec![], None, false, true),
            ("b", vec!["a"], None, false, false),
            ("b", vec!["b"], None, false, false),
            ("b", vec!["b"], None, true, true),
            // By a third one, which says nothing of this one.
            ("b", vec!["c"], None, false, true),
            ("b", vec!["c", "a"], None, false, false),
            ("b", vec!["a"], Some("c"), false, true),
        ] {
            let owed = Owed {
                server: server.to_owned(),
                settled_by: settled_by.into_iter().map(str::to_owned).collect(),
                copying: copying.map(str::to_owned),
                since,
                ..Owed::default()
            };
            let nowhere = stand(None, std::slice::from_ref(&owed));
            assert_eq!(nowhere.owed_elsewhere().is_some(), copies, "{owed:?}");
            assert_eq!(stand(Some(place(true)), &[owed]).owed_elsewhere(), None);
        }
    }

    #[test]
    fn a_file_that_was_read_before_is_looked_at_where_the_log_goes_on_later() {
        let stand = stand(None, &[]);
        assert!(stand.read_before("bin.000006").is_some());
        for begins in ["bin.000005", "bin.000004", "log.000006"] {
            assert_eq!(stand.read_before(begins), None, "{begins}");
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
