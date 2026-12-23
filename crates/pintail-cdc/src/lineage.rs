//! Whether the server that answers for the source is one the mirror's
//! position belongs to.
//!
//! An address can come to lead to another server: its DSN was changed, a
//! replica was promoted, a proxy moved. A replica of the same data is as good
//! as the server before it, and nothing is copied again. A server that never
//! had what the mirror holds is another source, and everything is.
//!
//! Where transactions have names the two are told apart by them: a server
//! that executed every transaction the mirror applied holds their data, as
//! far as any replica of it could tell. A position by file and offset is one
//! server's own. No other server can say where in its log that place would
//! be, so there the log itself is recognised, by when its files were begun.

use std::time::Duration;

use chrono::{DateTime, Utc};
use mysql_async::{Conn, Pool, Row, prelude::Queryable as _};
use pintail_meta::{MetaStore, SourceMark};
use serde::{Deserialize, Serialize};

use crate::{CdcError, gtid::MysqlGtidSet};

/// How long a server may lack transactions the mirror holds before it is
/// taken to have lost them. A source sends a transaction before it counts it
/// as executed, and waits for its replicas in between.
const LOST_AFTER: Duration = Duration::from_mins(1);
/// The same for a server that is still applying another one's log.
const LOST_BY_A_REPLICA_AFTER: Duration = Duration::from_hours(1);
/// How many log files' beginnings are kept: the stream can be a few ahead of
/// the position it would resume from.
const HEADS: usize = 4;

/// Whether the server on `connection` executed every transaction in
/// `applied`. `false` also while that cannot be told, or can still change.
///
/// # Errors
///
/// [`CdcError::NeedsResync`] when it did not and will not.
pub(crate) async fn holds_history(
    connection: &mut Conn,
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
    applied: &MysqlGtidSet,
) -> Result<bool, CdcError> {
    let Some(mut executed) = executed_by(connection).await else {
        return Ok(false);
    };
    let known = metadata.source_mark(SourceMark::LacksSince, database_id)?;
    if applied.missing_from(&executed) > 0 && known.is_none() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        executed = match executed_by(connection).await {
            Some(executed) => executed,
            None => return Ok(false),
        };
    }
    let missing = applied.missing_from(&executed);
    if missing == 0 {
        if known.is_some() {
            metadata.set_source_mark(SourceMark::LacksSince, database_id, None)?;
        }
        return Ok(true);
    }
    let server = server.unwrap_or("unknown");
    let since = known
        .as_deref()
        .and_then(|known| known.split_once(' '))
        .filter(|(of, _)| *of == server)
        .and_then(|(_, since)| DateTime::parse_from_rfc3339(since).ok());
    let waited = since.map_or(Duration::ZERO, |since| {
        (Utc::now() - since.with_timezone(&Utc))
            .to_std()
            .unwrap_or_default()
    });
    let patience = if missing == applied.len() {
        // Not one transaction in common: no replica, however late.
        Duration::ZERO
    } else if applies_anothers_log(connection).await {
        LOST_BY_A_REPLICA_AFTER
    } else {
        LOST_AFTER
    };
    if waited < patience {
        if since.is_none() {
            let now = format!("{server} {}", Utc::now().to_rfc3339());
            metadata.set_source_mark(SourceMark::LacksSince, database_id, Some(&now))?;
            pintail_log::log_warn!(
                "cdc db={database_id} the source lacks {missing} transactions this mirror \
                 holds; it is copied again unless they arrive within {}s",
                patience.as_secs()
            );
        }
        return Ok(false);
    }
    Err(anew(
        metadata,
        database_id,
        format!(
            "the source, server {server}, never had {missing} of the {} transactions this \
             mirror holds: it is another server than the one they came from, or lost them",
            applied.len()
        ),
    )?)
}

/// Whether the server a stream reads, `server`, has executed every
/// transaction in `applied` by now: a replica that was behind when the stream
/// opened may have caught up and been promoted since. Asked on another
/// connection, so it counts only from the same server.
pub(crate) async fn holds_history_by_now(
    pool: &Pool,
    server: Option<&str>,
    applied: Option<&MysqlGtidSet>,
    within: Duration,
) -> bool {
    let (Some(server), Some(applied)) = (server, applied) else {
        return false;
    };
    let ask = async {
        let mut connection = pool.get_conn().await.ok()?;
        if pintail_snapshot::server_name(&mut connection).await? != server {
            return Some(false);
        }
        if applied.missing_from(&executed_by(&mut connection).await?) == 0 {
            return Some(true);
        }
        // The transaction before this one may not count as executed yet.
        tokio::time::sleep(Duration::from_secs(1)).await;
        Some(applied.missing_from(&executed_by(&mut connection).await?) == 0)
    };
    matches!(tokio::time::timeout(within, ask).await, Ok(Some(true)))
}

/// Checks a position by file and offset that no stream has read from yet
/// against the server it was read from.
///
/// # Errors
///
/// [`CdcError::NeedsResync`] when that was another one.
pub(crate) async fn is_where_the_copy_was_read(
    connection: &mut Conn,
    metadata: &MetaStore,
    database_id: &str,
) -> Result<(), CdcError> {
    let Some(copied) = metadata.source_mark(SourceMark::CopiedFrom, database_id)? else {
        return Ok(());
    };
    match pintail_snapshot::server_name(connection).await {
        Some(server) if server != copied => Err(anew(
            metadata,
            database_id,
            format!(
                "the copy was read from server {copied} and the source is {server}: the \
                 position in the one's log says nothing in the other's"
            ),
        )?),
        _ => Ok(()),
    }
}

/// The beginning of a log file.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct LogHead {
    pub(crate) file: String,
    /// When its first event was written, in Unix seconds.
    pub(crate) begun: u32,
    /// The number of the server that wrote it.
    pub(crate) server: u32,
    /// What the server that sent it calls itself, where it said so. Two
    /// servers can have one number, and begin a file in the same second.
    pub(crate) sent_by: Option<String>,
}

impl LogHead {
    fn is(&self, other: &Self) -> bool {
        self.begun == other.begun
            && self.server == other.server
            && (self.sent_by.is_none() || other.sent_by.is_none() || self.sent_by == other.sent_by)
    }
}

impl std::fmt::Display for LogHead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "begun at {} by server {} and sent by {}",
            self.begun,
            self.server,
            self.sent_by.as_deref().unwrap_or("one that does not say")
        )
    }
}

/// The beginnings of the log files a stream has opened.
#[derive(Default, Deserialize, Serialize)]
struct LogHeads {
    /// A file was opened twice and said the same both times. Until then a
    /// difference may be a source that says something else each time.
    proven: bool,
    heads: Vec<LogHead>,
}

/// A stream by file and offset opened the file `opened` tells of. Returns
/// why it is not the file of that name the position belongs to, if it is not.
pub(crate) fn log_opened(
    metadata: &MetaStore,
    database_id: &str,
    opened: LogHead,
) -> Result<Option<String>, CdcError> {
    if opened.file.is_empty() || opened.begun == 0 {
        return Ok(None);
    }
    let mut stored = metadata
        .source_mark(SourceMark::LogHeads, database_id)?
        .and_then(|stored| serde_json::from_str::<LogHeads>(&stored).ok())
        .unwrap_or_default();
    let known = stored
        .heads
        .iter_mut()
        .find(|head| head.file == opened.file);
    match known {
        Some(head) if head.is(&opened) => {
            if stored.proven {
                return Ok(None);
            }
            stored.proven = true;
        }
        Some(head) if stored.proven => {
            return Ok(Some(format!(
                "the source's {} was {opened}, and the one this mirror has read {head}: it is \
                 another server's log, or the log was started over",
                opened.file
            )));
        }
        Some(head) => *head = opened,
        None => {
            stored.heads.push(opened);
            let excess = stored.heads.len().saturating_sub(HEADS);
            stored.heads.drain(..excess);
        }
    }
    let encoded =
        serde_json::to_string(&stored).map_err(|error| CdcError::Decode(error.to_string()))?;
    metadata.set_source_mark(SourceMark::LogHeads, database_id, Some(&encoded))?;
    // From here on the log speaks for itself.
    metadata.set_source_mark(SourceMark::CopiedFrom, database_id, None)?;
    Ok(None)
}

/// Marks the database for a full copy and returns the error that starts it.
pub(crate) fn anew(
    metadata: &MetaStore,
    database_id: &str,
    reason: String,
) -> Result<CdcError, CdcError> {
    metadata.mark_database_needs_resync(database_id, &reason)?;
    Ok(CdcError::NeedsResync { reason })
}

async fn executed_by(connection: &mut Conn) -> Option<MysqlGtidSet> {
    let executed = connection
        .query_first::<String, _>("SELECT @@GLOBAL.gtid_executed")
        .await
        .ok()??;
    MysqlGtidSet::parse(&executed).ok()
}

/// Whether the server applies another server's log at the moment.
async fn applies_anothers_log(connection: &mut Conn) -> bool {
    for (query, column) in [
        ("SHOW REPLICA STATUS", "Replica_SQL_Running"),
        ("SHOW SLAVE STATUS", "Slave_SQL_Running"),
    ] {
        if let Ok(channels) = connection.query::<Row, _>(query).await {
            return channels.iter().any(|channel| {
                channel
                    .get_opt::<String, _>(column)
                    .is_some_and(|running| running.is_ok_and(|running| running == "Yes"))
            });
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use pintail_meta::{MetaStore, SourceMark};

    #[test]
    fn a_log_file_is_known_by_when_it_was_begun() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let sent = |file: &str, begun, server, sent_by: Option<&str>| {
            let head = super::LogHead {
                file: file.to_owned(),
                begun,
                server,
                sent_by: sent_by.map(str::to_owned),
            };
            super::log_opened(&metadata, "db-1", head).expect("read and written")
        };
        let open = |file: &str, begun, server| sent(file, begun, server, Some("uuid-1"));
        // Not proven yet that this source says the same each time.
        assert_eq!(open("bin.000001", 100, 1), None);
        assert_eq!(open("bin.000001", 160, 1), None);
        assert_eq!(open("bin.000001", 160, 1), None);
        // It does: a file that says otherwise is another one.
        let other = open("bin.000001", 170, 1).expect("another log");
        assert!(other.contains("170") && other.contains("160"), "{other}");
        assert!(open("bin.000001", 160, 2).is_some());
        // Begun in the same second by a server of the same number.
        assert!(sent("bin.000001", 160, 1, Some("uuid-2")).is_some());
        assert_eq!(sent("bin.000001", 160, 1, None), None);
        assert_eq!(open("bin.000001", 160, 1), None);
        // Files the stream has rotated through are kept, the oldest go.
        for number in 2..=6 {
            assert_eq!(open(&format!("bin.00000{number}"), number * 100, 1), None);
        }
        assert!(open("bin.000003", 1, 1).is_some());
        assert_eq!(open("bin.000001", 1, 1), None, "forgotten");
        // A copy of everything forgets the log with the position.
        metadata
            .set_source_mark(SourceMark::CopiedFrom, "db-1", Some("a"))
            .expect("write");
        assert_eq!(open("bin.000007", 1, 1), None);
        let copied = metadata.source_mark(SourceMark::CopiedFrom, "db-1");
        assert_eq!(copied.expect("read"), None);
    }
}
