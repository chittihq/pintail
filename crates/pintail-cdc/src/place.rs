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
//! at a transaction without a name, which costs a copy of everything. A log
//! that was started over is read from its first file in the same way.
//!
//! Two things are kept for that. The place is one record, of a server, a file,
//! how that began and the offset, and is written with the position or not at
//! all: on another server, or in another file of the name, there is no place.
//! And a server that was seen in such a mode is owed for: what it wrote then
//! has to be read from the place in its own log, or everything is copied.
//! Where that cannot be told, everything is copied once, and the log says why.

use mysql_async::binlog::events::{Event, EventData};
use pintail_meta::{LogPlace, MetaStore};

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
    owed: Vec<String>,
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
    /// The log was started over since, and is opened at the first file it has:
    /// all of it is new here.
    FromTheStart,
    /// Everything is copied, for this reason.
    Copy(String),
}

/// What a server has at a place in its log.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Look {
    /// No such file. It was purged, or the log was started over and numbered
    /// higher: nothing tells the two apart for certain.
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
                }),
        };
        Ok(Self {
            recorded: recorded.is_some() && place.is_some(),
            place,
            owed: metadata.servers_owed_for(database_id)?,
            server: server.to_owned(),
        })
    }

    pub(crate) const fn place(&self) -> Option<&LogPlace> {
        self.place.as_ref()
    }

    /// Whether a transaction without a name may be there that this server has
    /// to show.
    pub(crate) const fn owes(&self) -> bool {
        !self.owed.is_empty()
    }

    /// Whether anything can follow from where the server begins.
    pub(crate) const fn matters(&self) -> bool {
        self.place.is_some() || self.owes()
    }

    /// The server begins in the file `begins`.
    pub(crate) fn begins(&self, begins: &str) -> Step {
        if self.owes() {
            if self.owed.iter().any(|owed| *owed != self.server) {
                return self.copy(&format!(
                    "server {} answers now, whose log does not tell",
                    self.server
                ));
            }
            if !self.recorded {
                return self.copy("the place in its log where this mirror stands is not known");
            }
        }
        let Some(place) = &self.place else {
            return Step::AsBegun;
        };
        let same_log = log_base_name(&place.file) == log_base_name(begins);
        if same_log && log_order(&place.file, 0) < log_order(begins, 0)
            || self.recorded && place.file == begins
        {
            Step::Look
        } else if self.owes() && place.file != begins {
            self.copy(&format!(
                "its log begins in {begins} now, before {}, where this mirror stands",
                place.file
            ))
        } else if self.recorded && place.file != begins {
            Step::FromTheStart
        } else {
            Step::AsBegun
        }
    }

    /// The server begins in the file `begins`, and has this at the place.
    pub(crate) fn seen(&self, look: &Look, begins: &str) -> Step {
        let Some(place) = &self.place else {
            return Step::AsBegun;
        };
        let (file, offset) = (&place.file, place.position);
        // Its history is all there is of a log that was started over.
        let (another, readable) = match look {
            Look::NoFile => {
                return if self.recorded {
                    Step::Copy(format!(
                        "the source goes on in {begins}, and {file}, where this mirror stands, \
                         is gone: a transaction without a GTID after {file}:{offset} would \
                         not be missed"
                    ))
                } else {
                    Step::AsBegun
                };
            }
            Look::File { begun, readable } => {
                let another = place
                    .begun
                    .zip(*begun)
                    .is_some_and(|(read, now)| read != now);
                (another, *readable)
            }
        };
        if another {
            if self.owes() {
                return self.copy(&format!("its log was started over since, as {file} shows"));
            }
            return if self.recorded {
                Step::FromTheStart
            } else {
                Step::AsBegun
            };
        }
        if file == begins {
            return Step::AsBegun;
        }
        if readable {
            return Step::AtThePlace;
        }
        Step::Copy(format!(
            "the source goes on in {begins}, and cannot read its {file} from {offset} on, where \
             this mirror stands: a transaction without a GTID after that would not be missed"
        ))
    }

    fn copy(&self, why: &str) -> Step {
        let owed = self.owed.join(" and ");
        Step::Copy(format!(
            "server {owed} did not have gtid_mode = ON for a while, and what it wrote without a \
             GTID cannot be told: {why}"
        ))
    }
}

/// How a file began, where the server said so.
pub(crate) fn begun(head: &LogHead) -> Option<(u32, u32)> {
    head.tells().then_some((head.begun, head.server))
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

/// What the file is that a stream has just begun, by the event that opens it.
pub(crate) fn opened(event: &Event) -> Look {
    let header = event.header();
    let begun = (header.timestamp() != 0).then(|| (header.timestamp(), header.server_id()));
    Look::File {
        begun,
        readable: true,
    }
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
            begun: opened.head.as_ref().and_then(begun),
            readable: true,
        });
    }
    // The refusal can come before the file has said how it began.
    let opened = guard::open_log_of(source, server, &place.file, 4).await?;
    Ok(Look::File {
        begun: opened.head.as_ref().and_then(begun),
        readable: false,
    })
}

/// The first file the server has, where the account may ask for that.
pub(crate) async fn first_file(source: &guard::Source) -> Result<Option<String>, CdcError> {
    let mut connection = pintail_probe::connect(source.pool()).await?;
    match guard::log_files(&mut connection).await {
        Ok(files) => Ok(files.into_iter().next().map(|(file, _)| file)),
        Err(CdcError::Mysql(mysql_async::Error::Server(_))) => Ok(None),
        Err(error) => Err(error),
    }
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
    use super::is_of_a_nameless;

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
