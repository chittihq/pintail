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
//! far as any replica of it could tell. One that lacks some may still get
//! them, and nothing is read from it until it has: its rows would be another
//! server's, or older than the ones here. A position by file and offset is
//! one server's own. No other server can say where in its log that place
//! would be, so there the log itself is recognised, by when its files were
//! begun.

use std::{path::Path, time::Duration};

use chrono::{DateTime, Utc};
use mysql_async::{Conn, Pool, Row, prelude::Queryable as _};
use pintail_meta::{MetaStore, SourceMark};
use serde::{Deserialize, Serialize};

use crate::{CdcError, SourceServer, gtid::MysqlGtidSet};

/// How long a server may lack transactions the mirror holds, without getting
/// any of them, before it is taken to have lost them.
const LOST_AFTER: Duration = Duration::from_mins(1);
/// The same for a server that is set up to apply another one's log, whether
/// or not it does so at the moment.
const LOST_BY_A_REPLICA_AFTER: Duration = Duration::from_hours(1);
/// The most that passes between two looks and counts as waited: the time the
/// mirror was not running, or could not ask, says nothing of the server.
const LOOK_COUNTS: Duration = Duration::from_secs(15);
/// How many log files' beginnings are kept: the stream can be a few ahead of
/// the position it would resume from.
const HEADS: usize = 4;

/// A mirror that reads nothing because its source lacks transactions it has
/// applied.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SourceWait {
    /// What the server calls itself.
    pub server: String,
    /// When it was first seen to lack any.
    pub since: DateTime<Utc>,
    /// How many it lacks.
    pub missing: u64,
    /// Whether it holds them back for a semi-synchronous replica, for which
    /// it waits as long as it is set up to.
    pub acknowledging: bool,
    /// When it is taken to have lost them, unless it gets one before.
    /// `None` where it is waited for without end.
    pub lost_in: Option<Duration>,
    /// When it was last asked.
    looked: DateTime<Utc>,
    /// How long it has got none of them, as far as it was asked.
    waited: Duration,
    /// The fewest it has lacked.
    fewest: u64,
}

impl SourceWait {
    /// What `database_id` waits for, if it does.
    ///
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read.
    pub fn of(metadata: &MetaStore, database_id: &str) -> anyhow::Result<Option<Self>> {
        // One an earlier release wrote says less, and is written anew.
        Ok(metadata
            .source_mark(SourceMark::LacksSince, database_id)?
            .and_then(|stored| serde_json::from_str(&stored).ok()))
    }

    /// The wait after another look, at `now`, at a server that lacks
    /// `missing`.
    fn go_on(
        known: Option<Self>,
        server: &str,
        missing: u64,
        acknowledging: bool,
        patience: Duration,
        now: DateTime<Utc>,
    ) -> Self {
        let mut wait = known.unwrap_or_else(|| Self {
            server: server.to_owned(),
            since: now,
            missing,
            acknowledging,
            lost_in: None,
            looked: now,
            waited: Duration::ZERO,
            fewest: missing,
        });
        if missing < wait.fewest {
            wait.fewest = missing;
            wait.waited = Duration::ZERO;
        } else if !acknowledging {
            let passed = (now - wait.looked).to_std().unwrap_or_default();
            wait.waited += passed.min(LOOK_COUNTS);
        }
        server.clone_into(&mut wait.server);
        wait.missing = missing;
        wait.acknowledging = acknowledging;
        wait.looked = now;
        wait.lost_in = (!acknowledging).then(|| patience.saturating_sub(wait.waited));
        wait
    }
}

impl std::fmt::Display for SourceWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the source, server {}, lacks {} transactions this mirror has applied, so nothing \
             is read from it since {}. ",
            self.server,
            self.missing,
            self.since.format("%Y-%m-%d %H:%M:%S UTC")
        )?;
        if self.acknowledging {
            formatter.write_str(
                "It holds them back until a semi-synchronous replica acknowledges them, and \
                 replication goes on by itself then. ",
            )?;
        } else {
            write!(
                formatter,
                "It goes on by itself once the server has them; if it gets none of them within \
                 {} more, every table is copied again. ",
                in_words(self.lost_in.unwrap_or_default())
            )?;
        }
        formatter.write_str("To copy everything from this server now, start a forced snapshot.")
    }
}

/// `90` seconds or more in minutes, less in seconds.
fn in_words(duration: Duration) -> String {
    match duration.as_secs() {
        seconds @ 0..90 => format!("{seconds} seconds"),
        seconds => format!("{} minutes", seconds.div_ceil(60)),
    }
}

/// Which of `applied` the server has not executed and the mirror needs it
/// to: all but those `without_effect` that another server numbered.
fn lacking(
    server: Option<&str>,
    applied: &MysqlGtidSet,
    executed: &MysqlGtidSet,
    without_effect: Option<&MysqlGtidSet>,
) -> MysqlGtidSet {
    let lacks = applied.minus(executed);
    match (without_effect, server) {
        // One the server numbered itself and no longer names is a number it
        // gives out again, whatever the first one did.
        (Some(idle), Some(server)) => lacks.minus(&idle.numbered_by(server, false)),
        _ => lacks,
    }
}

/// Whether the server on `connection` executed every transaction in
/// `applied` that the mirror needs it to have. `false` while it can still
/// get them; the database is marked to wait for it.
///
/// # Errors
///
/// [`CdcError::NeedsResync`] when it did not and will not.
pub(crate) async fn holds_history(
    connection: &mut Conn,
    metadata: &MetaStore,
    database_id: &str,
    server: &SourceServer,
    applied: &MysqlGtidSet,
    without_effect: Option<&MysqlGtidSet>,
) -> Result<bool, CdcError> {
    let name = server.name.as_deref();
    let known = metadata.source_mark(SourceMark::LacksSince, database_id)?;
    let mut executed = executed_by(connection).await?;
    if known.is_none() && !lacking(name, applied, &executed, without_effect).is_empty() {
        // A source sends a transaction a moment before it counts it as
        // executed.
        tokio::time::sleep(Duration::from_secs(1)).await;
        executed = executed_by(connection).await?;
    }
    let lacks = lacking(name, applied, &executed, without_effect);
    let missing = lacks.len();
    let name = name.unwrap_or("unknown");
    if missing == 0 {
        if known.is_some() {
            metadata.set_source_mark(SourceMark::LacksSince, database_id, None)?;
            pintail_log::log_info!(
                "cdc db={database_id} the source, server {name}, has every transaction this \
                 mirror applied: replication goes on"
            );
        }
        return Ok(true);
    }
    // Not one transaction in common: no replica, however late.
    if applied.missing_from(&executed) < applied.len() {
        let acknowledging = lacks.numbered_by(name, false).is_empty()
            && waits_for_acknowledgement(connection).await;
        let patience = if applies_anothers_log(connection).await {
            LOST_BY_A_REPLICA_AFTER
        } else {
            LOST_AFTER
        };
        let first = known.is_none();
        let wait = SourceWait::go_on(
            SourceWait::of(metadata, database_id)?,
            name,
            missing,
            acknowledging,
            patience,
            Utc::now(),
        );
        if wait.lost_in != Some(Duration::ZERO) {
            let encoded = serde_json::to_string(&wait)
                .map_err(|error| CdcError::Decode(error.to_string()))?;
            metadata.set_source_mark(SourceMark::LacksSince, database_id, Some(&encoded))?;
            if first {
                pintail_log::log_warn!("cdc db={database_id} {wait}");
            } else {
                pintail_log::log_debug!("cdc db={database_id} {wait}");
            }
            return Ok(false);
        }
    }
    Err(anew(
        metadata,
        database_id,
        format!(
            "the source, server {name}, never had {missing} of the {} transactions this \
             mirror holds: it is another server than the one they came from, or lost them",
            applied.len()
        ),
    )?)
}

/// Why no table of `database_id` may be copied or repaired from the server
/// `pool` leads to at the moment: it lacks transactions the stream has
/// applied and will not bring again, so what they changed would be lost.
///
/// # Errors
///
/// Returns an error when the server or the control plane cannot be read.
pub async fn source_is_behind(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
) -> Result<Option<String>, CdcError> {
    let (applied, idle) = {
        let metadata = MetaStore::open(metadata_path)?;
        // It reads tables, not the log the position is in, and may lead to
        // any server it is pointed at.
        if metadata.is_polled(database_id)? {
            return Ok(None);
        }
        let checkpoint = metadata.snapshot_checkpoint(database_id)?;
        let Some(applied) = checkpoint
            .filter(|checkpoint| checkpoint.kind == "gtid")
            .and_then(|checkpoint| checkpoint.gtid_set)
        else {
            return Ok(None);
        };
        (
            MysqlGtidSet::parse(&applied)?,
            without_effect(&metadata, database_id)?,
        )
    };
    let mut connection = pool.get_conn().await?;
    let Some(server) = pintail_snapshot::server_name(&mut connection).await else {
        return Ok(None);
    };
    let mut missing = 0;
    for wait in [Duration::ZERO, Duration::from_secs(1)] {
        tokio::time::sleep(wait).await;
        let executed = executed_by(&mut connection).await?;
        missing = lacking(Some(&server), &applied, &executed, idle.as_ref()).len();
        if missing == 0 {
            return Ok(None);
        }
    }
    Ok(Some(format!(
        "the source, server {server}, lacks {missing} transactions this mirror has applied: a \
         table read from it now would miss what they changed. Wait until it has them, or copy \
         the whole database with a forced snapshot"
    )))
}

/// The transactions the stream applied that changed nothing it mirrors, as
/// far as they are kept: see [`SourceMark::WithoutEffect`].
pub(crate) fn without_effect(
    metadata: &MetaStore,
    database_id: &str,
) -> Result<Option<MysqlGtidSet>, CdcError> {
    metadata
        .source_mark(SourceMark::WithoutEffect, database_id)?
        .map(|stored| MysqlGtidSet::parse(&stored))
        .transpose()
}

/// Checks a position by file and offset whose log is not known yet, see
/// [`log_opened`], against the server it was read from.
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
    if stored.proven {
        // From here on the log speaks for itself. Until then the server the
        // copy was read from is all there is to know it by.
        metadata.set_source_mark(SourceMark::CopiedFrom, database_id, None)?;
    }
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

async fn executed_by(connection: &mut Conn) -> Result<MysqlGtidSet, CdcError> {
    let executed = connection
        .query_first::<String, _>("SELECT @@GLOBAL.gtid_executed")
        .await?
        .unwrap_or_default();
    MysqlGtidSet::parse(&executed)
}

/// Whether the server holds commits back until a semi-synchronous replica
/// acknowledges them.
async fn waits_for_acknowledgement(connection: &mut Conn) -> bool {
    connection
        .query::<(String, String), _>(
            "SHOW GLOBAL STATUS WHERE Variable_name IN \
             ('Rpl_semi_sync_source_wait_sessions','Rpl_semi_sync_master_wait_sessions')",
        )
        .await
        .is_ok_and(|rows| rows.iter().any(|(_, sessions)| sessions != "0"))
}

/// Whether the server is set up to apply another server's log. One whose
/// applier is stopped, for a backup or by an error, is as well; and so may be
/// one that does not let this account ask.
async fn applies_anothers_log(connection: &mut Conn) -> bool {
    for query in ["SHOW REPLICA STATUS", "SHOW SLAVE STATUS"] {
        if let Ok(channels) = connection.query::<Row, _>(query).await {
            return !channels.is_empty();
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{DateTime, Utc};
    use pintail_meta::{MetaStore, SourceMark};

    use super::SourceWait;
    use crate::gtid::MysqlGtidSet;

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
    }

    /// The server a copy was read from counts until its log is known: the
    /// first file opened proves nothing yet.
    #[test]
    fn the_server_copied_from_counts_until_the_log_is_known() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        metadata
            .set_source_mark(SourceMark::CopiedFrom, "db-1", Some("uuid-1"))
            .expect("write");
        let open = || {
            let head = super::LogHead {
                file: "bin.000007".to_owned(),
                begun: 100,
                server: 1,
                sent_by: Some("uuid-1".to_owned()),
            };
            assert_eq!(
                super::log_opened(&metadata, "db-1", head).expect("read and written"),
                None
            );
            metadata
                .source_mark(SourceMark::CopiedFrom, "db-1")
                .expect("read")
        };
        assert_eq!(open().as_deref(), Some("uuid-1"));
        assert_eq!(open(), None);
    }

    #[test]
    fn a_wait_counts_what_was_seen_of_the_server() {
        let start = DateTime::<Utc>::from_timestamp(1_000_000, 0).expect("a time");
        let minute = Duration::from_mins(1);
        let mut known = None;
        let mut look = |seconds: u64, missing, acknowledging, patience| {
            let now = start + Duration::from_secs(seconds);
            let wait = SourceWait::go_on(known.take(), "a", missing, acknowledging, patience, now);
            known = Some(wait.clone());
            wait
        };
        assert_eq!(look(0, 9, false, minute).lost_in, Some(minute));
        assert_eq!(
            look(10, 9, false, minute).lost_in,
            Some(Duration::from_secs(50))
        );
        // The mirror was stopped for a day.
        assert_eq!(
            look(86_400, 9, false, minute).lost_in,
            Some(Duration::from_secs(35))
        );
        // It got two of them: it is getting the rest.
        assert_eq!(look(86_410, 7, false, minute).lost_in, Some(minute));
        // Another one lacks more. That is no progress, nor is coming back.
        assert_eq!(
            look(86_420, 9, false, minute).lost_in,
            Some(Duration::from_secs(50))
        );
        assert_eq!(
            look(86_430, 7, false, minute).lost_in,
            Some(Duration::from_secs(40))
        );
        // Held back for a replica's acknowledgement: no time passes.
        assert_eq!(look(86_440, 7, true, minute).lost_in, None);
        let after = look(86_450, 7, false, minute);
        assert_eq!(after.lost_in, Some(Duration::from_secs(30)));
        assert_eq!(after.since, start);
        for second in 86_451..=86_480 {
            look(second, 7, false, minute);
        }
        assert_eq!(look(86_481, 7, false, minute).lost_in, Some(Duration::ZERO));
        // Whether its applier runs changes nothing; that it has one does.
        assert!(look(86_482, 7, false, minute * 60).lost_in > Some(minute));
    }

    #[test]
    fn what_changed_nothing_here_need_not_be_there() {
        let (a, b) = (
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        );
        let set = |text: String| MysqlGtidSet::parse(&text).expect("set");
        let applied = set(format!("{a}:1-100,{b}:1-7"));
        let idle = set(format!("{b}:1-7"));
        let lacks = |server, executed: &str| {
            super::lacking(
                Some(server),
                &applied,
                &set(executed.to_owned()),
                Some(&idle),
            )
            .len()
        };
        // Back at the primary, which never had the replica's own.
        assert_eq!(lacks(a, &format!("{a}:1-120")), 0);
        assert_eq!(lacks(a, &format!("{a}:1-90")), 10);
        // The server that made them and lost them gives their numbers out
        // again.
        assert_eq!(lacks(b, &format!("{a}:1-120,{b}:1-3")), 4);
    }
}
