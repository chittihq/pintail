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
/// applied, or is not the server it was read from.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SourceWait {
    /// What the server calls itself.
    pub server: String,
    /// The server, or servers, that what is here came from.
    #[serde(default)]
    pub read_from: Option<String>,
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
    /// What only an operator can settle. Nothing is copied from the server
    /// before that.
    #[serde(default)]
    pub doubt: Option<Doubt>,
    /// When it was last asked.
    looked: DateTime<Utc>,
    /// How long it has got none of them, as far as it was asked.
    waited: Duration,
    /// The fewest it has lacked.
    fewest: u64,
}

/// Why everything here would be replaced by what a server has that may not be
/// the right one: an operator says so, with a forced snapshot, or puts the
/// connection right.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Doubt {
    /// It is another server than the one this mirror was read from, as this
    /// says.
    AnotherServer(String),
    /// It shares a history with the mirror, lacks a part of it, and got none
    /// of that in the time it was given.
    Lost,
    /// It has no table in the database.
    NoTables,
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
            read_from: None,
            since: now,
            missing,
            acknowledging,
            lost_in: None,
            doubt: None,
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
        // Its time is over. What it lacks is gone, or it is the wrong one.
        wait.doubt = (wait.lost_in == Some(Duration::ZERO)).then_some(Doubt::Lost);
        wait
    }
}

impl std::fmt::Display for SourceWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let since = self.since.format("%Y-%m-%d %H:%M:%S UTC");
        let (server, missing) = (&self.server, self.missing);
        let here = self.read_from.as_deref().unwrap_or("unknown");
        let Some(doubt) = &self.doubt else {
            write!(
                formatter,
                "the source, server {server}, lacks {missing} transactions this mirror has \
                 applied, so nothing is read from it since {since}. "
            )?;
            if self.acknowledging {
                formatter.write_str(
                    "It holds them back until a semi-synchronous replica acknowledges them, and \
                     replication goes on by itself then. ",
                )?;
            } else {
                write!(
                    formatter,
                    "It goes on by itself once the server has them; if it gets none of them \
                     within {} more, it is for an operator to say what happens. ",
                    in_words(self.lost_in.unwrap_or_default())
                )?;
            }
            return formatter
                .write_str("To copy everything from this server now, start a forced snapshot.");
        };
        match doubt {
            Doubt::AnotherServer(why) => write!(
                formatter,
                "this is a different server. What is here was read from server {here}, and \
                 server {server} answers now: {why}. "
            )?,
            Doubt::Lost => write!(
                formatter,
                "the source, server {server}, lacks {missing} transactions that were applied \
                 here from server {here}, and has got none of them in the time it was given. "
            )?,
            Doubt::NoTables => write!(
                formatter,
                "the source, server {server}, has no tables in this database: it is empty or \
                 missing there. What is here was read from server {here}. "
            )?,
        }
        write!(
            formatter,
            "Nothing is read from it since {since}, and nothing here is replaced: queries are \
             answered from the rows this mirror has. If the connection leads to the wrong \
             server, correct it, and replication goes on by itself. If it is the right one, \
             confirm that with a forced snapshot, which replaces every table here with what \
             this server has."
        )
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

/// The server, or servers, that what is here came from, as far as is known.
fn read_from(
    metadata: &MetaStore,
    database_id: &str,
    applied: Option<&MysqlGtidSet>,
) -> Result<Option<String>, CdcError> {
    for mark in [SourceMark::ReadFrom, SourceMark::CopiedFrom] {
        if let Some(server) = metadata.source_mark(mark, database_id)? {
            return Ok(Some(server));
        }
    }
    // Those that numbered the transactions: a release before kept no name.
    Ok(applied.map(|applied| applied.servers().join(" or ")))
}

/// Notes that only an operator can say whether the server is the right one.
/// Everything stays as it is until then: see [`Doubt`].
fn doubt(
    metadata: &MetaStore,
    database_id: &str,
    server: &str,
    doubt: Doubt,
    applied: Option<&MysqlGtidSet>,
) -> Result<(), CdcError> {
    let known = SourceWait::of(metadata, database_id)?;
    let now = Utc::now();
    let wait = SourceWait {
        server: server.to_owned(),
        read_from: read_from(metadata, database_id, applied)?,
        since: known.as_ref().map_or(now, |known| known.since),
        missing: match &doubt {
            Doubt::NoTables => 0,
            _ => applied.map_or(0, MysqlGtidSet::len),
        },
        acknowledging: false,
        lost_in: None,
        doubt: Some(doubt),
        looked: now,
        waited: Duration::ZERO,
        fewest: u64::MAX,
    };
    keep(metadata, database_id, known.as_ref(), &wait)
}

/// Stores `wait`, and tells of it where it is news.
fn keep(
    metadata: &MetaStore,
    database_id: &str,
    known: Option<&SourceWait>,
    wait: &SourceWait,
) -> Result<(), CdcError> {
    let encoded =
        serde_json::to_string(wait).map_err(|error| CdcError::Decode(error.to_string()))?;
    metadata.set_source_mark(SourceMark::LacksSince, database_id, Some(&encoded))?;
    let news = known.is_none_or(|known| {
        known.doubt.is_some() != wait.doubt.is_some() || known.server != wait.server
    });
    if news && wait.doubt.is_some() {
        // Nothing here goes on before somebody has looked.
        pintail_log::report!(
            pintail_log::ERROR,
            "cdc.source_in_doubt",
            database = database_id;
            "cdc db={database_id} {wait}"
        );
    } else if news {
        pintail_log::log_warn!("cdc db={database_id} {wait}");
    } else {
        pintail_log::log_debug!("cdc db={database_id} {wait}");
    }
    Ok(())
}

/// The stream is open on the server called `server`, and what it sends is
/// the log this mirror is at.
pub(crate) fn goes_on(
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
) -> Result<(), CdcError> {
    if metadata
        .source_mark(SourceMark::LacksSince, database_id)?
        .is_some()
    {
        metadata.set_source_mark(SourceMark::LacksSince, database_id, None)?;
        pintail_log::log_info!(
            "cdc db={database_id} the source, server {}, is the one this mirror is of: \
             replication goes on",
            server.unwrap_or("unknown")
        );
    }
    if let Some(server) = server
        && metadata
            .source_mark(SourceMark::ReadFrom, database_id)?
            .as_deref()
            != Some(server)
    {
        metadata.set_source_mark(SourceMark::ReadFrom, database_id, Some(server))?;
    }
    Ok(())
}

/// Whether the server on `connection` executed every transaction in
/// `applied` that the mirror needs it to have. `false` while it can still
/// get them, and where an operator has to say what happens: the database is
/// marked to wait.
///
/// # Errors
///
/// Returns an error when the server or the control plane cannot be read.
pub(crate) async fn holds_history(
    connection: &mut Conn,
    metadata: &MetaStore,
    database_id: &str,
    server: &SourceServer,
    applied: &MysqlGtidSet,
    without_effect: Option<&MysqlGtidSet>,
) -> Result<bool, CdcError> {
    let name = server.name.as_deref();
    let known = SourceWait::of(metadata, database_id)?;
    let mut executed = executed_by(connection).await?;
    if known.is_none() && !lacking(name, applied, &executed, without_effect).is_empty() {
        // A source sends a transaction a moment before it counts it as
        // executed.
        tokio::time::sleep(Duration::from_secs(1)).await;
        executed = executed_by(connection).await?;
    }
    let lacks = lacking(name, applied, &executed, without_effect);
    let missing = lacks.len();
    if missing == 0 {
        // The wait ends once the stream sends its log: see [`goes_on`].
        return Ok(true);
    }
    let name = name.unwrap_or("unknown");
    if applied.missing_from(&executed) == applied.len() {
        // Not one transaction in common: no replica, however late.
        let why = format!(
            "it never had any of the {} transactions this mirror holds",
            applied.len()
        );
        let why = Doubt::AnotherServer(why);
        doubt(metadata, database_id, name, why, Some(applied))?;
        return Ok(false);
    }
    let acknowledging =
        lacks.numbered_by(name, false).is_empty() && waits_for_acknowledgement(connection).await;
    let patience = if applies_anothers_log(connection).await {
        LOST_BY_A_REPLICA_AFTER
    } else {
        LOST_AFTER
    };
    let mut wait = SourceWait::go_on(
        known.clone(),
        name,
        missing,
        acknowledging,
        patience,
        Utc::now(),
    );
    wait.read_from = read_from(metadata, database_id, Some(applied))?;
    keep(metadata, database_id, known.as_ref(), &wait)?;
    Ok(false)
}

/// Whether everything here may be replaced by what the source has now that
/// the place in its log is lost: it is the server this mirror was read from,
/// or one that holds all of that, and it has tables. Where it may not the
/// database is marked to wait, and says so.
///
/// # Errors
///
/// Returns an error when the server or the control plane cannot be read.
pub(crate) async fn may_be_copied_from(
    pool: &Pool,
    metadata: &MetaStore,
    database_id: &str,
    database: &str,
) -> Result<bool, CdcError> {
    let mut connection = pool.get_conn().await?;
    let server = crate::server_identity(&mut connection).await;
    let checkpoint = metadata.snapshot_checkpoint(database_id)?;
    let applied = checkpoint
        .filter(|checkpoint| checkpoint.kind == "gtid")
        .and_then(|checkpoint| checkpoint.gtid_set)
        .map(|applied| MysqlGtidSet::parse(&applied))
        .transpose()?;
    let the_one = if let Some(applied) = &applied {
        let idle = without_effect(metadata, database_id)?;
        holds_history(
            &mut connection,
            metadata,
            database_id,
            &server,
            applied,
            idle.as_ref(),
        )
        .await?
    } else {
        let by_whom = Served::by(metadata, database_id, &server)?;
        let another = matches!(by_whom, Served::ByAnother | Served::PerhapsByAnother);
        if another {
            other_name(metadata, database_id, &server)?;
        }
        !another
    };
    if !the_one {
        return Ok(false);
    }
    let tables = connection
        .exec_first::<u64, _, _>(
            "SELECT COUNT(*) FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE'",
            (database,),
        )
        .await?;
    if tables == Some(0) {
        let name = server.called.as_deref().unwrap_or("unknown");
        doubt(
            metadata,
            database_id,
            name,
            Doubt::NoTables,
            applied.as_ref(),
        )?;
        return Ok(false);
    }
    Ok(true)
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
    let position = {
        let metadata = MetaStore::open(metadata_path)?;
        // It reads tables, not the log the position is in, and may lead to
        // any server it is pointed at.
        if metadata.is_polled(database_id)? {
            return Ok(None);
        }
        let idle = without_effect(&metadata, database_id)?;
        metadata
            .snapshot_checkpoint(database_id)?
            .map(|checkpoint| {
                (
                    checkpoint.gtid_set.filter(|_| checkpoint.kind == "gtid"),
                    idle,
                )
            })
    };
    let Some((applied, idle)) = position else {
        return Ok(None);
    };
    let mut connection = pool.get_conn().await?;
    let Some(server) = pintail_snapshot::server_name(&mut connection).await else {
        return Ok(None);
    };
    let Some(applied) = applied else {
        let now = SourceServer {
            called: Some(server.clone()),
            ..SourceServer::default()
        };
        let by_whom = Served::by(&MetaStore::open(metadata_path)?, database_id, &now)?;
        let another = matches!(by_whom, Served::ByAnother | Served::PerhapsByAnother);
        return Ok(another.then(|| {
            format!(
                "the source is a different server, {server}, than this mirror was read from: a \
                 table read from it now would not fit the others. Correct the connection, or \
                 copy the whole database with a forced snapshot"
            )
        }));
    };
    let applied = MysqlGtidSet::parse(&applied)?;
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

/// Whether the server that answers is the one this mirror was read from, by
/// what the two call themselves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Served {
    /// It is.
    ByTheSame,
    /// It is not.
    ByAnother,
    /// It has another name, and one that can change: a server without a UUID
    /// is known by the host it runs on. Its log tells, where it can be read.
    PerhapsByAnother,
    /// Nothing is kept of the server before.
    ByWhoever,
}

impl Served {
    pub(crate) fn by(
        metadata: &MetaStore,
        database_id: &str,
        server: &SourceServer,
    ) -> Result<Self, CdcError> {
        let copied = metadata.source_mark(SourceMark::CopiedFrom, database_id)?;
        let read = metadata.source_mark(SourceMark::ReadFrom, database_id)?;
        let before = read.as_ref().or(copied.as_ref());
        let (Some(before), Some(now)) = (before, &server.called) else {
            return Ok(Self::ByWhoever);
        };
        let by_host = |name: &str| name.contains('/');
        Ok(if before == now {
            Self::ByTheSame
        } else if by_host(before) && by_host(now) && copied.is_none() {
            Self::PerhapsByAnother
        } else {
            // Of a copy whose log no stream has opened yet the name is all
            // there is to tell.
            Self::ByAnother
        })
    }
}

/// Notes that the source is a server of another name.
pub(crate) fn other_name(
    metadata: &MetaStore,
    database_id: &str,
    server: &SourceServer,
) -> Result<(), CdcError> {
    let why = "the place this mirror has reached in the log of the one says nothing in the \
               other's";
    another_server(metadata, database_id, server.called.as_deref(), why)
}

/// Notes that the source is another server, and `why` it is.
pub(crate) fn another_server(
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
    why: &str,
) -> Result<(), CdcError> {
    let server = server.unwrap_or("unknown");
    let why = Doubt::AnotherServer(why.to_owned());
    doubt(metadata, database_id, server, why, None)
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
    /// Whether it says anything: a server need not date a file.
    pub(crate) fn tells(&self) -> bool {
        !self.file.is_empty() && self.begun != 0
    }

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
    if !opened.tells() {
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

    use super::{Doubt, LOST_AFTER, Served, SourceWait};
    use crate::{SourceServer, gtid::MysqlGtidSet};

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

    const NOW: &str = "2026-12-23T00:00:00Z";

    #[test]
    fn a_server_is_known_by_its_name_until_its_log_can_tell() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        metadata
            .upsert_database("db", "shop", b"unused", NOW)
            .expect("database");
        let by = |called: Option<&str>| {
            let server = SourceServer {
                called: called.map(str::to_owned),
                ..SourceServer::default()
            };
            Served::by(&metadata, "db", &server).expect("read")
        };
        let keep = |mark, name| {
            metadata.set_source_mark(mark, "db", name).expect("a mark");
        };
        let (uuid, other) = (
            "aaaaaaaa-0000-0000-0000-000000000001",
            "bbbbbbbb-0000-0000-0000-000000000002",
        );
        let (host, moved) = ("one:3306/7", "two:3306/7");
        assert_eq!(by(Some(uuid)), Served::ByWhoever, "nothing is kept");

        keep(SourceMark::CopiedFrom, Some(host));
        assert_eq!(by(Some(host)), Served::ByTheSame);
        assert_eq!(by(Some(moved)), Served::ByAnother, "no log was opened yet");
        keep(SourceMark::CopiedFrom, None);

        keep(SourceMark::ReadFrom, Some(host));
        assert_eq!(by(Some(moved)), Served::PerhapsByAnother);
        assert_eq!(by(Some(uuid)), Served::ByAnother);
        assert_eq!(by(None), Served::ByWhoever, "it does not say");

        keep(SourceMark::ReadFrom, Some(uuid));
        assert_eq!(by(Some(uuid)), Served::ByTheSame);
        assert_eq!(by(Some(other)), Served::ByAnother);
        assert_eq!(by(Some(host)), Served::ByAnother);
    }

    #[test]
    fn a_wait_ends_in_a_question_and_any_progress_takes_it_back() {
        let begun = Utc::now();
        let look = |known, missing, seconds| {
            let now = begun + chrono::Duration::seconds(seconds);
            let wait = SourceWait::go_on(known, "s", missing, false, LOST_AFTER, now);
            (wait.doubt.clone(), Some(wait))
        };
        let (mut doubt, mut wait) = look(None, 9, 0);
        for seconds in [15, 30, 45] {
            assert_eq!(doubt, None, "{seconds}");
            (doubt, wait) = look(wait, 9, seconds);
        }
        (doubt, wait) = look(wait, 9, 60);
        assert_eq!(doubt, Some(Doubt::Lost));
        let said = wait.as_ref().expect("a wait").to_string();
        assert!(said.contains("forced snapshot"), "{said}");
        // A replica that applies the rest after all.
        (doubt, wait) = look(wait, 8, 75);
        assert_eq!(doubt, None);
        // A server that was not asked meanwhile says nothing.
        assert_eq!(look(wait, 8, 100_000).0, None);
    }

    #[test]
    fn a_wait_an_earlier_release_stored_is_read() {
        let stored = format!(
            r#"{{"server":"s","since":"{NOW}","missing":3,"acknowledging":false,
                "lost_in":{{"secs":5,"nanos":0}},"looked":"{NOW}",
                "waited":{{"secs":55,"nanos":0}},"fewest":3}}"#
        );
        let wait = serde_json::from_str::<SourceWait>(&stored).expect("read");
        assert_eq!((wait.doubt, wait.read_from), (None, None));
    }
}
