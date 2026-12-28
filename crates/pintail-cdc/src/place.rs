//! Where the stream of a server's log begins that goes by the names of
//! transactions.
//!
//! The server is told which transactions are here, and begins with the newest
//! file before which it had no other. A transaction without a name counts for
//! nothing in that: a file that holds only such is stepped over without a
//! word, and that is what a source writes while its `gtid_mode` is on its way
//! to `ON` or from there. So the log is looked through from the place this
//! mirror stands at, up to the file the server begins with, beside the stream
//! that is read. The server refuses at a transaction without a name, which costs
//! a copy of everything. Nothing is applied but what the stream sends that goes
//! by the names, so a wrong answer cannot bring anything in another order.
//!
//! A look takes a second connection and time, and one thing it can find counts: a
//! transaction without a name. Whatever else it meets with - a file that is gone,
//! another one, one that cannot be read, no connection, no time - says nothing, and
//! the mirror goes on by the names, as releases without a place do, and warns. The
//! next place is where the stream stands, so nothing is looked at twice. Nor is
//! anything done before the stream's own file has passed the guard: a server that was
//! reset is asked about, and not copied.
//!
//! Two things are kept for that. The place is one record, of a server, a file,
//! how that began and the offset, and is written with the position or not at
//! all. And a server that was seen in such a mode is owed for: what it wrote
//! then has to be read from the place in its own log. Where that cannot be done
//! everything is copied, once.
//!
//! What another server was seen to write without a name could be here only by
//! its log, which is read from the place, or by a copy. So it matters where
//! there is no place, until everything was copied from the server that answers,
//! or from the one that wrote it: see [`Owed::counts_at`].

use std::time::SystemTime;

use futures_util::StreamExt as _;
use mysql_async::binlog::{
    EventFlags,
    events::{Event, EventData},
};
use pintail_meta::{LogPlace, MetaStore, Owed};

use crate::{
    CdcError, MysqlError, SourceServer, StreamPosition, generated_server_id, guard,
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

    /// Whether this server was seen without `gtid_mode = ON`, and its log not
    /// read past that.
    pub(crate) fn owes(&self) -> bool {
        let mut owed = self.owed.iter();
        owed.any(|owed| owed.server == self.server && owed.is_unread())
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

    /// Where the mirror stood in the log of this server.
    pub(crate) fn from(&self) -> Option<LogPlace> {
        let read = self.read_before.as_ref().map(|(file, begun)| LogPlace {
            server: self.server.clone(),
            file: file.clone(),
            position: 4,
            begun: *begun,
        });
        self.place.clone().or(read)
    }
}

/// What is known of the way from where the mirror stood in the log of a server to
/// where a stream begins, once the stream has said what it begins in.
pub(crate) struct Way {
    /// Where the mirror stood in that log, if it did.
    pub(crate) from: Option<LogPlace>,
    /// What a look beside the stream has found on it.
    pub(crate) found: Scan,
    /// See [`Stand::owes`].
    pub(crate) owes: bool,
    /// See [`Stand::owed_elsewhere`].
    pub(crate) owed_elsewhere: Option<String>,
}

/// What follows for a stream that has opened its first file.
#[derive(Debug)]
pub(crate) enum Follows {
    GoesOn,
    /// The same, and nobody knows what was passed over from there on.
    Unseen(LogPlace),
    /// The server has such a transaction, as if the stream had come to it.
    Nameless(MysqlError),
    /// Everything is copied, for this reason.
    Lost(String),
}

impl Way {
    /// For a stream whose first file is `opened`. Nothing a look can meet with counts
    /// but a transaction without a name. Only a server that was seen in a mode in
    /// which it writes such is copied for want of a look.
    pub(crate) fn leads_to(self, opened: &LogHead) -> Follows {
        if let Some(why) = self.owed_elsewhere {
            return Follows::Lost(why);
        }
        let Some(from) = self.from else {
            return Follows::GoesOn;
        };
        // All of it is sent.
        if from.file == opened.file && dated(opened) == Some(from.begun) {
            return Follows::GoesOn;
        }
        match self.found {
            Scan::Nameless(error) => Follows::Nameless(error),
            Scan::Nothing => Follows::GoesOn,
            Scan::Unknown if self.owes => Follows::Lost(format!(
                "server {} did not have gtid_mode = ON for a while, and what it wrote without a \
                 GTID after {}:{}, where this mirror stands, cannot be told: its log goes on in {}, \
                 and could not be looked through",
                from.server, from.file, from.position, opened.file
            )),
            // It begins before that, and sends all that follows.
            Scan::Unknown if is_before(&opened.file, &from.file) => Follows::GoesOn,
            Scan::Unknown => Follows::Unseen(from),
        }
    }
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

/// What a look found between a place and the file in which a server begins.
pub(crate) enum Scan {
    Nothing,
    /// The server does not send a transaction that has no name.
    Nameless(MysqlError),
    /// It cannot be told, for whatever reason.
    Unknown,
}

/// Looks through the log from `from` up to the file in which the server `begins`
/// to send what is missing here. Nothing of it is applied, so nothing can come in
/// another order than by the names, whatever log this is.
pub(crate) async fn scan(
    source: &guard::Source,
    server: &SourceServer,
    from: &LogPlace,
    (position, begins): (&StreamPosition, &str),
) -> Result<Scan, CdcError> {
    // A number of its own: a server ends the stream of a replica when another of
    // the same number comes.
    let number = generated_server_id(&format!("scan {} {:?}", from.file, SystemTime::now()));
    let request = position.request(number, false)?;
    let request = request
        .with_filename(from.file.as_bytes())
        .with_pos(from.position);
    let mut connection = source.connection_for_a_log().await?;
    let sender = guard::Sender::of(source, &mut connection).await?;
    let mut stream = crate::dump(connection, request).await?;
    let mut opened = false;
    while let Some(event) = stream.next().await {
        let event = match event {
            Ok(event) => event,
            Err(MysqlError::Server(said)) if said.code == 1236 => {
                sender.has_ended();
                return Ok(if is_of_a_nameless(&said.message) {
                    Scan::Nameless(MysqlError::Server(said))
                } else {
                    Scan::Unknown
                });
            }
            Err(error) => return Err(CdcError::Mysql(error)),
        };
        let header = event.header();
        match header.event_type_raw() {
            crate::ROTATE_EVENT => {
                let sends = header.server_id();
                let made_up = header.flags().contains(EventFlags::LOG_EVENT_ARTIFICIAL_F);
                if made_up && let Some(answers) = server.id.filter(|answers| *answers != sends) {
                    return Err(CdcError::SplitSource { answers, sends });
                }
                if begins_in(&event)?.is_some_and(|next| !is_before(&next, begins)) {
                    return Ok(if opened { Scan::Nothing } else { Scan::Unknown });
                }
            }
            // The first one is of the place's own file.
            crate::FORMAT_DESCRIPTION_EVENT if !opened => {
                if dated_by(&event) != Some(from.begun) {
                    return Ok(Scan::Unknown);
                }
                opened = true;
            }
            _ => {}
        }
    }
    // It ends before that file.
    sender.has_ended();
    Ok(Scan::Unknown)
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

    use super::{Follows, Scan, Stand, Way, is_of_a_nameless, next_file};
    use crate::{MysqlError, lineage::LogHead};

    fn place() -> LogPlace {
        LogPlace {
            server: "a".to_owned(),
            file: "bin.000005".to_owned(),
            position: 900,
            begun: (70, 1),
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

    /// One thing that a look finds counts, and one thing that a server was seen in.
    #[test]
    fn a_look_that_finds_nothing_costs_nothing() {
        let nameless = || {
            Scan::Nameless(MysqlError::Server(ServerError {
                code: 1236,
                message: "Cannot replicate anonymous transaction".to_owned(),
                state: "HY000".to_owned(),
            }))
        };
        let opened = |file: &str, begun| LogHead {
            file: file.to_owned(),
            begun,
            server: 1,
            sent_by: Some("a".to_owned()),
        };
        for (file, begun, found, owes, follows) in [
            ("bin.000005", 70, Scan::Unknown, false, "goes on"),
            ("bin.000005", 70, Scan::Unknown, true, "goes on"),
            ("bin.000006", 80, Scan::Nothing, false, "goes on"),
            ("bin.000006", 80, Scan::Nothing, true, "goes on"),
            ("bin.000006", 80, nameless(), false, "nameless"),
            ("bin.000006", 80, nameless(), true, "nameless"),
            ("bin.000006", 80, Scan::Unknown, false, "unseen"),
            ("bin.000006", 80, Scan::Unknown, true, "lost"),
            // Begun again, renamed, and some files back.
            ("bin.000005", 71, Scan::Unknown, false, "unseen"),
            ("bin.000005", 71, Scan::Unknown, true, "lost"),
            ("log.000001", 80, Scan::Unknown, false, "unseen"),
            ("log.000001", 80, Scan::Unknown, true, "lost"),
            ("bin.000004", 60, Scan::Unknown, false, "goes on"),
        ] {
            let way = Way {
                from: Some(place()),
                found,
                owes,
                owed_elsewhere: None,
            };
            let said = match way.leads_to(&opened(file, begun)) {
                Follows::GoesOn => "goes on",
                Follows::Unseen(_) => "unseen",
                Follows::Nameless(_) => "nameless",
                Follows::Lost(_) => "lost",
            };
            assert_eq!(said, follows, "{file} {begun} {owes}");
        }
        let nowhere = Way {
            from: None,
            found: Scan::Unknown,
            owes: false,
            owed_elsewhere: Some("why".to_owned()),
        };
        let follows = nowhere.leads_to(&opened("bin.000005", 70));
        assert!(matches!(follows, Follows::Lost(why) if why == "why"));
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
            assert_eq!(stand(Some(place()), &[owed]).owed_elsewhere(), None);
        }
    }

    #[test]
    fn a_file_that_was_read_before_is_looked_at_from_its_beginning() {
        let from = stand(None, &[]).from().expect("it was read");
        assert_eq!((from.file.as_str(), from.position), ("bin.000005", 4));
        assert_eq!(stand(Some(place()), &[]).from(), Some(place()));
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
