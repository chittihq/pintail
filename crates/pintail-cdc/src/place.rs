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

use futures_util::StreamExt as _;
use mysql_async::{
    BinlogStream,
    binlog::events::{Event, EventData},
};
use pintail_meta::{MetaStore, SourceMark};

use crate::{
    CdcError, SourceServer, guard,
    lineage::{self, LogHead},
    log_base_name, log_order, sanitize_binlog_filename,
};

/// The event at the head of a file that names the transactions before it.
const PREVIOUS_GTIDS_EVENT: u8 = 35;
/// A set with nothing in it is a count alone.
const EMPTY_SET: usize = 8;

/// Why a place counts as one in the log of the server that answers.
pub(crate) struct Ours {
    /// It was recorded with the place.
    recorded: bool,
    /// How the file began when a stream read it.
    head: Option<LogHead>,
}

/// What the server has at the place.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Found {
    /// The log this mirror has read.
    Log,
    /// No file of that name any more.
    Nothing,
    /// Another log, or none that says so.
    Another,
}

/// Whether `file`, where the mirror stands, is one of the log of `server`.
/// `None` where nothing says so.
pub(crate) fn ours(
    metadata: &MetaStore,
    database_id: &str,
    server: &str,
    file: &str,
) -> Result<Option<Ours>, CdcError> {
    if file.is_empty() {
        return Ok(None);
    }
    let head = lineage::beginning_in(metadata, database_id, server, file)?;
    let of = metadata.source_mark(SourceMark::PlaceOf, database_id)?;
    let recorded = of.as_deref() == Some(server);
    Ok((recorded || head.is_some()).then_some(Ours { recorded, head }))
}

/// Whether everything has to be copied again once the source names all its
/// transactions: it did not when the copy was made, and the copy could not say
/// how far the log had got.
pub(crate) fn is_owed(metadata: &MetaStore, database_id: &str) -> Result<bool, CdcError> {
    let of = metadata.source_mark(SourceMark::PlaceOf, database_id)?;
    Ok(of.as_deref() == Some(SourceMark::NO_PLACE))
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

/// Whether a stream that begins in `begins` steps over a part of the log
/// after `file`.
pub(crate) fn steps_over(file: &str, begins: &str) -> bool {
    log_base_name(file) == log_base_name(begins) && log_order(file, 0) < log_order(begins, 0)
}

/// Looks at what the server has at `file`:`position`.
pub(crate) async fn look(
    source: &guard::Source,
    server: &SourceServer,
    ours: &Ours,
    file: &str,
    position: u64,
) -> Result<Found, CdcError> {
    let opened = guard::open_log_of(source, server, file, position).await?;
    Ok(if opened.lacks_the_file() {
        Found::Nothing
    } else if opened.refused.as_deref().is_some_and(is_of_the_place)
        || !began_alike(ours.head.as_ref(), opened.head.as_ref())
    {
        Found::Another
    } else {
        Found::Log
    })
}

/// Whether a server refuses because of where it is asked to begin. A
/// transaction without a name right there is refused as well, and is what the
/// place is asked for.
fn is_of_the_place(refusal: &str) -> bool {
    !refusal.to_ascii_lowercase().contains("anonymous")
}

fn began_alike(read: Option<&LogHead>, opened: Option<&LogHead>) -> bool {
    let tells = |head: Option<&LogHead>| head.filter(|head| head.tells()).cloned();
    match (tells(read), tells(opened)) {
        (Some(read), Some(opened)) => read.is(&opened),
        _ => true,
    }
}

impl Ours {
    /// Whether a file that is gone may have held what nobody copied. Only
    /// where the place was recorded with its server: such a place follows the
    /// log from file to file, and is not left behind by a source at rest.
    pub(crate) const fn leaves_a_gap(&self) -> bool {
        self.recorded
    }
}

/// Whether the log `stream` begins in was started over: no transaction with a
/// name was in it before. One whose first files were purged says which were.
pub(crate) async fn started_over(stream: &mut BinlogStream) -> Result<bool, CdcError> {
    while let Some(event) = stream.next().await {
        let event = event.map_err(CdcError::Mysql)?;
        if event.header().event_type_raw() == PREVIOUS_GTIDS_EVENT {
            return Ok(event.data().len() <= EMPTY_SET);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{began_alike, is_of_the_place, steps_over};
    use crate::lineage::LogHead;

    #[test]
    fn only_a_later_file_of_the_same_log_steps_over_something() {
        assert!(steps_over("mysql-bin.000009", "mysql-bin.000010"));
        assert!(steps_over("mysql-bin.999999", "mysql-bin.1000000"));
        assert!(!steps_over("mysql-bin.000009", "mysql-bin.000009"));
        assert!(!steps_over("mysql-bin.000009", "mysql-bin.000001"));
        assert!(!steps_over("mysql-bin.000009", "binlog.000010"));
    }

    #[test]
    fn a_transaction_without_a_name_says_nothing_against_the_place() {
        assert!(!is_of_the_place(
            "Cannot replicate anonymous transaction when @@GLOBAL.GTID_MODE = ON, at file \
             ./mysql-bin.000005, position 509."
        ));
        assert!(is_of_the_place(
            "Client requested source to start replication from position > file size"
        ));
    }

    #[test]
    fn a_file_that_began_at_another_time_is_another_one() {
        let head = |begun| LogHead {
            file: "mysql-bin.000009".to_owned(),
            begun,
            server: 1,
            sent_by: Some("uuid-1".to_owned()),
        };
        assert!(began_alike(Some(&head(5)), Some(&head(5))));
        assert!(!began_alike(Some(&head(5)), Some(&head(6))));
        // Neither a copy's place nor a server that dates none says anything.
        assert!(began_alike(None, Some(&head(6))));
        assert!(began_alike(Some(&head(5)), Some(&head(0))));
    }
}
