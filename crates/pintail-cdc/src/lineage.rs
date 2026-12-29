//! What is kept of a server whose transactions or log this mirror has read,
//! and of the wait for one that lacks some of it.
//!
//! An address can come to lead to another server: its DSN was changed, a
//! replica was promoted, a proxy moved. Where transactions have names a
//! server is told by them: one that executed every transaction the mirror
//! applied holds their data, as far as any replica of it could tell. A
//! position by file and offset is one server's own. No other server can say
//! where in its log that place would be, so there the log itself is
//! recognised, by when its files were begun.
//!
//! What follows for the mirror is decided in one place: see [`crate::guard`].

use std::time::Duration;

use chrono::{DateTime, Utc};
use mysql_async::{Conn, Error as MysqlError, Row, prelude::Queryable as _};
use pintail_meta::{MetaStore, SourceMark};
use serde::{Deserialize, Serialize};

use crate::{CdcError, gtid::MysqlGtidSet};

/// How long a server may lack transactions the mirror holds, without getting
/// any of them, before an operator is asked.
pub(crate) const LOST_AFTER: Duration = Duration::from_mins(1);
/// The same for a server that is set up to apply another one's log, whether
/// or not it does so at the moment.
pub(crate) const LOST_BY_A_REPLICA_AFTER: Duration = Duration::from_hours(1);
/// The most that passes between two looks and counts as waited: the time the
/// mirror was not running, or could not ask, says nothing of the server.
const LOOK_COUNTS: Duration = Duration::from_secs(15);
/// How many log files' beginnings are kept: the stream can be a few ahead of
/// the position it would resume from.
const HEADS: usize = 4;

/// A mirror that takes nothing from the server that answers, as it lacks
/// transactions applied here or is not the server this mirror is of.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[allow(clippy::struct_excessive_bools)] // each is one thing that is known of it
pub struct SourceWait {
    /// What the server calls itself.
    pub server: String,
    /// The server, or servers, that what is here came from.
    #[serde(default)]
    pub read_from: Option<String>,
    /// Since when.
    pub since: DateTime<Utc>,
    /// How many transactions it lacks, where that is why.
    pub missing: u64,
    /// Whether it holds them back for a semi-synchronous replica, for which
    /// it waits as long as it is set up to.
    pub acknowledging: bool,
    /// It has not finished committing them, and has them in its log.
    #[serde(default)]
    pub committing: bool,
    /// That it takes long was reported.
    #[serde(default)]
    told: bool,
    /// When an operator is asked, unless it gets one before. `None` where it
    /// is waited for without end.
    pub lost_in: Option<Duration>,
    /// What only an operator can settle.
    #[serde(default)]
    pub doubt: Option<Doubt>,
    /// The position it is of. At another one it says nothing.
    #[serde(default)]
    pub(crate) at: String,
    /// The log told this. No question to the server takes it back, only the
    /// log can, by the files that were read: see [`guard::takes_it_back`].
    ///
    /// [`guard::takes_it_back`]: crate::guard::takes_it_back
    #[serde(default)]
    pub(crate) by_log: bool,
    /// Nor can the log. The file says that it began when the one did that was
    /// read, and is another one all the same.
    #[serde(default)]
    pub(crate) for_good: bool,
    /// Another server that is known answers at the address as well, and the
    /// database goes on with that one meanwhile.
    #[serde(default)]
    pub aside: bool,
    /// The database is polled, so an operator can say of a server in doubt that
    /// it has the same data, and nothing is copied for it.
    #[serde(default)]
    pub(crate) polled: bool,
    /// When it was last asked.
    looked: DateTime<Utc>,
    /// How long it has got none of them, as far as it was asked.
    waited: Duration,
    /// The transactions the server had executed, where a polled database asks.
    #[serde(default)]
    pub(crate) has: Option<String>,
    /// The fewest it has lacked.
    fewest: u64,
    /// The server that lacked transactions it had numbered itself, and all of
    /// those it did, for as long as the mirror stands where it does. Another
    /// server that answers in between says nothing of them.
    #[serde(default)]
    pub(crate) own: Option<(String, String)>,
    /// It had all of those when it was asked last, and was only late with them.
    #[serde(default)]
    pub(crate) only_late: bool,
    /// Its `gtid_mode`, where that is not `ON` and all there is to wait for.
    #[serde(default)]
    pub mode: Option<String>,
}

/// Why everything here would be replaced by what a server has that may not be
/// the right one, or not what it was.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Doubt {
    /// It is another server than the one this mirror was read from, as this
    /// says.
    AnotherServer(String),
    /// It is the server this mirror was read from, by its name, and does not
    /// have the history it had, as this says.
    StartedOver(String),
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
        Ok(metadata
            .source_wait(database_id)?
            .and_then(|stored| serde_json::from_str(&stored).ok()))
    }

    /// What is to be said of `database_id`: what it waits for, or else the server whose
    /// log is in question while another one answers and replication goes on with that.
    ///
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read.
    pub fn shown(metadata: &MetaStore, database_id: &str) -> anyhow::Result<Option<Self>> {
        if let Some(wait) = Self::of(metadata, database_id)? {
            return Ok(Some(wait));
        }
        let checkpoint = metadata.snapshot_checkpoint(database_id)?;
        if checkpoint.is_none_or(|checkpoint| checkpoint.kind == "polling") {
            return Ok(None);
        }
        let mut doubted = metadata.doubted_servers(database_id)?.into_iter();
        let Some(doubted) = doubted.next() else {
            return Ok(None);
        };
        let doubt = if doubted.another {
            Doubt::AnotherServer(doubted.why)
        } else {
            Doubt::StartedOver(doubted.why)
        };
        let since = DateTime::parse_from_rfc3339(&doubted.since);
        let since = since.map_or_else(|_| Utc::now(), |since| since.to_utc());
        let read_from = metadata.source_server(database_id)?;
        let mut wait = Self::in_doubt(None, &doubted.server, read_from, doubt, "", since);
        wait.by_log = true;
        wait.for_good = doubted.for_good;
        wait.aside = true;
        Ok(Some(wait))
    }

    /// Whether it is of a server whose log was in question when it was last seen, while
    /// the stream goes on with another one.
    #[must_use]
    pub const fn is_of_a_log_aside(&self) -> bool {
        self.aside && self.by_log && !self.polled
    }

    /// What an operator calls the server by to say that it is the right one.
    /// `None` where that would not help: a server without tables is taken
    /// over by a reset alone.
    #[must_use]
    pub fn confirmed_by(&self) -> Option<&str> {
        let helps = self.doubt != Some(Doubt::NoTables) && self.mode.is_none();
        helps.then_some(self.server.as_str())
    }

    /// What an operator calls the server by to say that it has the same data.
    /// `None` where that is not in question, or is not enough: a log is one
    /// server's, and a server that was reset or is empty is not what it was.
    #[must_use]
    pub fn same_data_on(&self) -> Option<&str> {
        let another = matches!(self.doubt, Some(Doubt::AnotherServer(_) | Doubt::Lost));
        (self.polled && another).then_some(self.server.as_str())
    }

    /// The wait for an operator, at `now`, after what was `known`.
    pub(crate) fn in_doubt(
        known: Option<&Self>,
        server: &str,
        read_from: Option<String>,
        doubt: Doubt,
        at: &str,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            server: server.to_owned(),
            read_from,
            since: known.map_or(now, |known| known.since),
            missing: 0,
            acknowledging: false,
            committing: false,
            told: false,
            lost_in: None,
            doubt: Some(doubt),
            at: at.to_owned(),
            by_log: false,
            for_good: false,
            aside: false,
            polled: false,
            looked: now,
            waited: Duration::ZERO,
            fewest: u64::MAX,
            own: None,
            only_late: false,
            has: None,
            mode: None,
        }
    }

    /// The wait, at `now`, for a server to be in the mode that a stream by the
    /// names of transactions needs, after what was `known`.
    pub(crate) fn for_names(
        known: Option<&Self>,
        server: &str,
        read_from: Option<String>,
        mode: &str,
        at: &str,
        now: DateTime<Utc>,
    ) -> Self {
        let before = known.filter(|known| known.mode.is_some());
        Self {
            doubt: None,
            mode: Some(mode.to_owned()),
            ..Self::in_doubt(before, server, read_from, Doubt::Lost, at, now)
        }
    }

    /// Whether it is of a server that answered not long before `now`.
    pub(crate) fn is_recent(&self, now: DateTime<Utc>) -> bool {
        now - self.looked < chrono::Duration::minutes(10)
    }

    /// The wait after another look, at `now`, at a server that lacks
    /// `missing`.
    pub(crate) fn go_on(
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
            committing: false,
            told: false,
            lost_in: None,
            doubt: None,
            at: String::new(),
            by_log: false,
            for_good: false,
            aside: false,
            polled: false,
            looked: now,
            waited: Duration::ZERO,
            fewest: missing,
            own: None,
            only_late: false,
            has: None,
            mode: None,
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
        wait.by_log = false;
        wait.for_good = false;
        wait.aside = false;
        wait.looked = now;
        wait.lost_in = (!acknowledging).then(|| patience.saturating_sub(wait.waited));
        // Its time is over. What it lacks is gone, or it is the wrong one.
        wait.doubt = (wait.lost_in == Some(Duration::ZERO)).then_some(Doubt::Lost);
        wait
    }
}

const SINCE: &str = "%Y-%m-%d %H:%M:%S UTC";

impl SourceWait {
    /// Says what is waited for, where nobody has to decide anything.
    fn waits(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the source, server {}, lacks {} transactions this mirror has \
             applied, so nothing is read from it since {}. ",
            self.server,
            self.missing,
            self.since.format(SINCE)
        )?;
        if self.acknowledging {
            formatter.write_str(
                "It holds them back until a semi-synchronous replica acknowledges them, and \
                 replication goes on by itself then. ",
            )?;
        } else if self.committing {
            formatter.write_str(
                "It has them in its log and has not finished committing them, as when its \
                 disk stalls, and replication goes on by itself then. ",
            )?;
        } else {
            write!(
                formatter,
                "It goes on by itself once the server has them; if it gets none of them \
                 within {} more, it is for an operator to say what happens. ",
                in_words(self.lost_in.unwrap_or_default())
            )?;
        }
        if self.committing {
            return Ok(());
        }
        write!(
            formatter,
            "To copy everything from this server now, start a forced snapshot that names \
             {} as the server.",
            self.server
        )
    }

    /// The text of a log in question, `why`, while the stream goes on with another
    /// server: this one may not answer any more.
    fn stays_aside(&self, formatter: &mut std::fmt::Formatter<'_>, why: &str) -> std::fmt::Result {
        let (server, since) = (&self.server, self.since.format(SINCE));
        write!(
            formatter,
            "the log of server {server} was in question when it was last seen: {why}. Nothing is \
             read from that server since {since}. Another one has answered since, and \
             replication goes on with that one, so rows that were written on {server} can be \
             missing here. "
        )?;
        if !self.for_good {
            write!(
                formatter,
                "This ends by itself if {server} answers again and its log is what it was. "
            )?;
        }
        write!(
            formatter,
            "If {server} is the right server, start a forced snapshot that names it while it is \
             the one that answers, which replaces every table here with what it has. If it is \
             gone for good, or was only a wrong address, reset this database, which copies \
             everything again."
        )
    }
}

impl std::fmt::Display for SourceWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const WRONG_ADDRESS: &str = "If the connection leads to the wrong server, correct it, \
                                     and replication goes on by itself. ";
        let since = self.since.format(SINCE);
        let (server, missing) = (&self.server, self.missing);
        if let Some(mode) = &self.mode {
            return write!(
                formatter,
                "the source, server {server}, has gtid_mode = {mode}. Its log is read by GTIDs, \
                 which needs gtid_mode = ON, so nothing is read from it since {since}, and \
                 queries are answered from the rows this mirror has. Replication goes on by \
                 itself once gtid_mode is ON, after a copy of everything if transactions were \
                 written without a GTID meanwhile. If the source is to stay as it is, set this \
                 database to polling."
            );
        }
        let here = self.read_from.as_deref().unwrap_or("unknown");
        let Some(doubt) = &self.doubt else {
            return self.waits(formatter);
        };
        if let (true, Doubt::StartedOver(why) | Doubt::AnotherServer(why)) =
            (self.is_of_a_log_aside(), doubt)
        {
            return self.stays_aside(formatter, why);
        }
        match doubt {
            Doubt::AnotherServer(why) if here == server.as_str() => write!(
                formatter,
                "this is a different server, though it calls itself {server} as the one does that \
                 this mirror was read from: {why}. "
            )?,
            Doubt::AnotherServer(why) => write!(
                formatter,
                "this is a different server. What is here was read from server {here}, and \
                 server {server} answers now: {why}. "
            )?,
            Doubt::StartedOver(why) => write!(
                formatter,
                "server {server} is the one this mirror was read from, but its history is not \
                 the one it had: {why}. It was reset, or restored from a backup. "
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
             answered from the rows this mirror has. "
        )?;
        if self.aside {
            formatter.write_str(
                "Another server that is known answers at this address as well, and polling goes on \
                 with that one. ",
            )?;
        }
        match doubt {
            Doubt::StartedOver(_) => write!(
                formatter,
                "To take over what it has now, start a forced snapshot that names {server} as \
                 the server, which replaces every table here. Only if another server answered at \
                 its address for a while, and it is back unchanged, replication goes on by \
                 itself."
            ),
            Doubt::NoTables => write!(
                formatter,
                "{WRONG_ADDRESS}It also goes on once the tables are there. To take over the \
                 empty database, reset this one."
            ),
            Doubt::AnotherServer(_) | Doubt::Lost => write!(
                formatter,
                "{WRONG_ADDRESS}If it is the right one, confirm that with a forced snapshot that \
                 names {server} as the server, which replaces every table here with what it has."
            )
            .and_then(|()| {
                if self.same_data_on().is_none() {
                    return Ok(());
                }
                formatter.write_str(
                    " If it has the same data, as another replica has or the same server in a \
                     new container, say that instead: it is polled like the others then, and \
                     nothing is copied.",
                )
            }),
        }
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
pub(crate) fn lacking(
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

/// A commit that hangs at the source for longer than this is reported, once.
const HANGS_FOR_LONG: chrono::Duration = chrono::Duration::minutes(10);

/// Stores `wait`, and tells of it where it is news.
pub(crate) fn keep(
    metadata: &MetaStore,
    database_id: &str,
    known: Option<&SourceWait>,
    wait: &SourceWait,
) -> Result<(), CdcError> {
    let mut wait = wait.clone();
    // It ends by itself, but somebody may have to look at the disk.
    let long = wait.committing && !wait.told && wait.looked - wait.since >= HANGS_FOR_LONG;
    wait.told |= long;
    let wait = &wait;
    let encoded =
        serde_json::to_string(wait).map_err(|error| CdcError::Decode(error.to_string()))?;
    metadata.set_source_wait(database_id, Some(&encoded))?;
    let news = known.is_none_or(|known| {
        known.doubt.is_some() != wait.doubt.is_some()
            || known.mode.is_some() != wait.mode.is_some()
            || known.server != wait.server
    });
    if long {
        pintail_log::report!(
            pintail_log::WARN,
            "cdc.source_commit_hangs",
            database = database_id;
            "cdc db={database_id} {wait}"
        );
    } else if news && wait.doubt.is_some() {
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

/// The beginning of a log file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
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

    pub(crate) fn is(&self, other: &Self) -> bool {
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

/// How the log file `file` began when a stream by file and offset read it,
/// where that is certain. `None` says nothing for or against a server.
pub(crate) fn beginning_of(
    metadata: &MetaStore,
    database_id: &str,
    file: &str,
) -> Result<Option<LogHead>, CdcError> {
    let stored = metadata
        .source_mark(SourceMark::LogHeads, database_id)?
        .and_then(|stored| serde_json::from_str::<LogHeads>(&stored).ok());
    Ok(stored
        .filter(|stored| stored.proven)
        .and_then(|stored| stored.heads.into_iter().find(|head| head.file == file)))
}

/// How the log files began that a stream has opened, where that is certain.
pub(crate) fn heads_read(
    metadata: &MetaStore,
    database_id: &str,
) -> Result<Vec<LogHead>, CdcError> {
    let stored = metadata
        .source_mark(SourceMark::LogHeads, database_id)?
        .and_then(|stored| serde_json::from_str::<LogHeads>(&stored).ok());
    Ok(stored
        .filter(|stored| stored.proven)
        .map(|stored| stored.heads)
        .unwrap_or_default())
}

/// The same as a stream has left it in a database that may be polled by now, and
/// whether it is certain.
pub(crate) fn heads_of_the_stream(
    metadata: &MetaStore,
    database_id: &str,
) -> Result<(Vec<LogHead>, bool), CdcError> {
    let stored = metadata.source_mark_of_the_stream(SourceMark::LogHeads, database_id)?;
    let stored = stored.and_then(|stored| serde_json::from_str::<LogHeads>(&stored).ok());
    let stored = stored.unwrap_or_default();
    Ok((stored.heads, stored.proven))
}

fn heads_stored(metadata: &MetaStore, database_id: &str) -> Result<LogHeads, CdcError> {
    let stored = metadata.source_mark(SourceMark::LogHeads, database_id)?;
    let stored = stored.and_then(|stored| serde_json::from_str::<LogHeads>(&stored).ok());
    Ok(stored.unwrap_or_default())
}

/// How `file` began when a stream by file and offset opened it, certain or not.
pub(crate) fn beginning_read(
    metadata: &MetaStore,
    database_id: &str,
    file: &str,
) -> Result<Option<LogHead>, CdcError> {
    let mut heads = heads_stored(metadata, database_id)?.heads.into_iter();
    Ok(heads.find(|head| head.file == file && head.tells()))
}

/// How `file` of the log of `server` began when a stream opened it, certain or
/// not.
pub(crate) fn beginning_in(
    metadata: &MetaStore,
    database_id: &str,
    server: &str,
    file: &str,
) -> Result<Option<LogHead>, CdcError> {
    let stored = metadata
        .source_mark(SourceMark::LogHeads, database_id)?
        .and_then(|stored| serde_json::from_str::<LogHeads>(&stored).ok())
        .unwrap_or_default();
    let of_it = |head: &LogHead| head.file == file && head.sent_by.as_deref() == Some(server);
    Ok(stored.heads.into_iter().find(of_it))
}

/// Why the log that has `opened` is not the one that had `known`.
pub(crate) fn another_beginning(opened: &LogHead, known: &LogHead) -> String {
    format!(
        "the source's {} was {opened}, and the one this mirror has read {known}: it is another \
         server's log, or the log was started over",
        opened.file
    )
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
            return Ok(Some(another_beginning(&opened, head)));
        }
        Some(head) => *head = opened,
        None => {
            stored.heads.push(opened);
            let excess = stored.heads.len().saturating_sub(HEADS);
            stored.heads.drain(..excess);
        }
    }
    write_heads(metadata, database_id, &stored)?;
    if stored.proven {
        // From here on the log speaks for itself. Until then the server the
        // copy was read from is all there is to know it by.
        metadata.set_source_mark(SourceMark::CopiedFrom, database_id, None)?;
    }
    Ok(None)
}

/// What the file that a stream by the names of transactions has opened says
/// against the server: its history has to be looked at before anything is taken
/// from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Doubted {
    pub(crate) why: String,
    /// The last file that was read of this server's log, or the one of the same
    /// name as it opened.
    pub(crate) last: LogHead,
    /// It is a later file than any that was read. That is all right where the
    /// last one is still what it was, or was purged; a log that was started over
    /// can have come past it. Otherwise the log was started over for certain,
    /// which is all right where the server counts what was in it as purged.
    pub(crate) further: bool,
    /// The stream sends a file of that name that was begun at another time. No
    /// other connection can say otherwise: it may be led to another server.
    pub(crate) by_itself: bool,
}

impl Doubted {
    /// The stream `opened` a file that is another one than was `read`.
    pub(crate) fn by_itself(read: LogHead, opened: &LogHead) -> Self {
        Self {
            why: format!(
                "its {} was begun at {}, and the one this mirror has read at {}",
                opened.file, opened.begun, read.begun
            ),
            last: read,
            further: false,
            by_itself: true,
        }
    }
}

/// The same as [`log_opened`] for a stream by the names of transactions,
/// which goes on in another server's log as well: only files that one server
/// sent say anything of each other.
/// `first` is whether it is the one the stream began with, and not the next
/// of a log it reads.
pub(crate) fn log_opened_by_name(
    metadata: &MetaStore,
    database_id: &str,
    opened: LogHead,
    first: bool,
) -> Result<Option<Doubted>, CdcError> {
    if !opened.tells() || opened.sent_by.is_none() {
        return Ok(None);
    }
    let mut stored = metadata
        .source_mark(SourceMark::LogHeads, database_id)?
        .and_then(|stored| serde_json::from_str::<LogHeads>(&stored).ok())
        .unwrap_or_default();
    let of_this = |head: &&LogHead| head.sent_by == opened.sent_by;
    let last = stored.heads.iter().rfind(of_this).cloned();
    let known = stored
        .heads
        .iter()
        .position(|head| head.sent_by == opened.sent_by && head.file == opened.file);
    if let Some(known) = known {
        let head = &stored.heads[known];
        if head.is(&opened) {
            if stored.proven {
                return Ok(None);
            }
            stored.proven = true;
        } else if stored.proven {
            return Ok(Some(Doubted::by_itself(head.clone(), &opened)));
        } else {
            stored.heads[known] = opened;
        }
    } else {
        let before_all = stored
            .heads
            .iter()
            .filter(of_this)
            .map(|head| crate::log_order(&head.file, 0))
            .min()
            .is_some_and(|first| crate::log_order(&opened.file, 0) < first);
        if let Some(last) = last.filter(|_| before_all || first && stored.proven) {
            let why = if before_all {
                format!("its log went back from {} to {}", last.file, opened.file)
            } else {
                format!(
                    "its {} is not the one this mirror has read, and its log goes on in {}",
                    last.file, opened.file
                )
            };
            return Ok(Some(Doubted {
                why,
                last,
                further: !before_all,
                by_itself: false,
            }));
        }
        stored.heads.push(opened);
        let excess = stored.heads.len().saturating_sub(HEADS);
        stored.heads.drain(..excess);
    }
    write_heads(metadata, database_id, &stored)?;
    Ok(None)
}

/// The log of the server that sent `opened` was started over, and nothing is
/// lost by it: from here on it is known by the files it has now.
pub(crate) fn log_renumbered(
    metadata: &MetaStore,
    database_id: &str,
    opened: LogHead,
) -> Result<(), CdcError> {
    let heads = LogHeads {
        proven: false,
        heads: vec![opened],
    };
    write_heads(metadata, database_id, &heads)
}

fn write_heads(metadata: &MetaStore, database_id: &str, heads: &LogHeads) -> Result<(), CdcError> {
    let encoded =
        serde_json::to_string(heads).map_err(|error| CdcError::Decode(error.to_string()))?;
    metadata.set_source_mark(SourceMark::LogHeads, database_id, Some(&encoded))?;
    Ok(())
}

pub(crate) async fn executed_by(connection: &mut Conn) -> Result<MysqlGtidSet, CdcError> {
    let executed = connection
        .query_first::<String, _>("SELECT @@GLOBAL.gtid_executed")
        .await?
        .unwrap_or_default();
    MysqlGtidSet::parse(&executed)
}

/// The transactions that sessions of the server hold: numbered, and not
/// executed yet.
pub(crate) async fn owned_by(connection: &mut Conn) -> Result<Option<MysqlGtidSet>, CdcError> {
    match connection
        .query_first::<String, _>("SELECT @@GLOBAL.gtid_owned")
        .await
    {
        Ok(owned) => Ok(owned.map(|owned| MysqlGtidSet::parse_owned(&owned))),
        // It says nothing for or against a server that does not tell.
        Err(MysqlError::Server(_)) => Ok(None),
        Err(error) => Err(CdcError::Mysql(error)),
    }
}

/// Whether the server holds commits back until a semi-synchronous replica
/// acknowledges them.
pub(crate) async fn waits_for_acknowledgement(connection: &mut Conn) -> bool {
    connection
        .query::<(String, String), _>(
            "SHOW GLOBAL STATUS WHERE Variable_name IN \
             ('Rpl_semi_sync_source_wait_sessions','Rpl_semi_sync_master_wait_sessions')",
        )
        .await
        .is_ok_and(|rows| rows.iter().any(|(_, sessions)| sessions != "0"))
}

/// What the server says of a log of another's that it applies.
#[derive(Clone, Debug, Default)]
pub(crate) struct Upstream {
    /// Whether it is set up to. One whose applier is stopped, for a backup or
    /// by an error, is as well; and so may be one that does not let this
    /// account ask.
    pub(crate) set_up: bool,
    /// The transactions it got from there, where it certainly is a replica.
    pub(crate) received: Option<MysqlGtidSet>,
}

pub(crate) async fn upstream(connection: &mut Conn) -> Result<Upstream, CdcError> {
    for query in ["SHOW REPLICA STATUS", "SHOW SLAVE STATUS"] {
        let Ok(channels) = connection.query::<Row, _>(query).await else {
            continue;
        };
        if channels.is_empty() {
            return Ok(Upstream::default());
        }
        let mut received = MysqlGtidSet::default();
        for channel in &channels {
            if let Some(Ok(set)) = channel.get_opt::<String, _>("Retrieved_Gtid_Set") {
                received = received.and(&MysqlGtidSet::parse(&set)?);
            }
        }
        return Ok(Upstream {
            set_up: true,
            received: Some(received),
        });
    }
    Ok(Upstream {
        set_up: true,
        received: None,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{DateTime, Utc};
    use pintail_meta::{MetaStore, SourceMark};

    use super::{Doubt, LOST_AFTER, SourceWait};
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

    #[test]
    fn by_name_a_file_speaks_for_the_server_that_sent_it() {
        use super::{log_opened_by_name, log_renumbered};
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let head = |file: &str, begun, sent_by: &str| super::LogHead {
            file: file.to_owned(),
            begun,
            server: 1,
            sent_by: Some(sent_by.to_owned()),
        };
        let opened = |file: &str, begun, sent_by: &str, first| {
            let said = log_opened_by_name(&metadata, "db-1", head(file, begun, sent_by), first);
            said.expect("read and written").map_or_else(
                || "fine".to_owned(),
                |doubted| {
                    let how = if doubted.further { "after" } else { "not" };
                    format!("{how} {}", doubted.last.file)
                },
            )
        };
        let open = |file: &str, begun, sent_by: &str| opened(file, begun, sent_by, false);
        assert_eq!(open("bin.000007", 100, "a"), "fine");
        assert_eq!(open("bin.000007", 100, "a"), "fine");
        assert_eq!(open("bin.000008", 200, "a"), "fine");
        // A replica has files of its own, under the same names and before.
        assert_eq!(open("bin.000007", 150, "b"), "fine");
        assert_eq!(open("bin.000003", 50, "c"), "fine");
        assert_eq!(open("bin.000008", 200, "a"), "fine");
        // A stream that begins in a later file has not read that log on.
        let after = opened("bin.000009", 250, "a", true);
        assert_eq!(after, "after bin.000008");
        assert_eq!(opened("bin.000008", 200, "a", true), "fine");
        // One that begins before the last file it has read is as it was.
        assert_eq!(opened("bin.000007", 100, "a", true), "fine");
        assert_eq!(opened("bin.000001", 9, "d", true), "fine");
        // The same server's cannot be begun again, or go back.
        assert_eq!(open("bin.000008", 201, "a"), "not bin.000008");
        assert_eq!(open("bin.000001", 300, "a"), "not bin.000008");
        // Its history was kept: it is known by the new files from here on.
        log_renumbered(&metadata, "db-1", head("bin.000001", 300, "a")).expect("written");
        assert_eq!(open("bin.000001", 300, "a"), "fine");
        assert_eq!(open("bin.000001", 301, "a"), "not bin.000001");
    }

    #[test]
    fn files_of_a_log_that_was_replaced_say_nothing() {
        use super::log_opened_by_name;
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let opened = |file: &str, begun| {
            let head = super::LogHead {
                file: file.to_owned(),
                begun,
                server: 1,
                sent_by: Some("a".to_owned()),
            };
            log_opened_by_name(&metadata, "db-1", head, true).expect("read and written")
        };
        assert_eq!(opened("bin.000001", 100), None);
        let next = super::LogHead {
            file: "bin.000002".to_owned(),
            begun: 200,
            server: 1,
            sent_by: Some("a".to_owned()),
        };
        log_opened_by_name(&metadata, "db-1", next, false).expect("the next one");
        // Not proven yet, so the later one is taken, and with it its log.
        assert_eq!(opened("bin.000001", 300), None);
        assert_eq!(opened("bin.000001", 300), None);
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

    /// The server in question does not answer: it says when that was and what ends it,
    /// whichever server the rows came from last and whatever the doubt is.
    #[test]
    fn a_log_in_question_is_told_while_another_server_goes_on() {
        let why = || "its log went back".to_owned();
        for doubt in [Doubt::StartedOver(why()), Doubt::AnotherServer(why())] {
            for read_from in ["first", "second"] {
                let from = Some(read_from.to_owned());
                let doubt = doubt.clone();
                let mut wait = SourceWait::in_doubt(None, "first", from, doubt, "", Utc::now());
                wait.by_log = true;
                assert!(!wait.is_of_a_log_aside());
                assert!(wait.to_string().contains("Nothing is read from it since"));
                wait.aside = true;
                assert!(wait.is_of_a_log_aside());
                let said = wait.to_string();
                for part in [
                    "the log of server first was in question when it was last seen: its log went back.",
                    "replication goes on with that one",
                    "written on first can be missing here",
                    "This ends by itself if first answers again",
                    "a forced snapshot that names it while it is the one that answers",
                    "gone for good, or was only a wrong address, reset this database",
                ] {
                    assert!(said.contains(part), "{part} is not in: {said}");
                }
                for wrong in ["answers now", "correct it", "second"] {
                    assert!(!said.contains(wrong), "{wrong} is in: {said}");
                }
                wait.for_good = true;
                assert!(!wait.to_string().contains("by itself"));
                // A polled server that is not known is told in another way.
                wait.polled = true;
                assert!(!wait.is_of_a_log_aside());
                assert!(wait.to_string().contains("polling goes on with that one"));
            }
        }
    }

    #[test]
    fn a_commit_that_hangs_is_reported_once_after_a_while() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let begun = DateTime::<Utc>::from_timestamp(1_000_000, 0).expect("a time");
        let mut known: Option<SourceWait> = None;
        for (minutes, told) in [(0, false), (9, false), (10, true), (11, true), (600, true)] {
            let now = begun + chrono::Duration::minutes(minutes);
            let mut wait = SourceWait::go_on(known.take(), "a", 1, true, LOST_AFTER, now);
            wait.acknowledging = false;
            wait.committing = true;
            super::keep(&metadata, "db-1", None, &wait).expect("kept");
            let kept = SourceWait::of(&metadata, "db-1").expect("read");
            let kept = kept.expect("a wait");
            assert_eq!(
                (kept.told, kept.doubt.is_some()),
                (told, false),
                "{minutes}"
            );
            let text = kept.to_string();
            assert!(text.contains("lacks 1 transactions") && text.contains("not finished"));
            assert!(!text.contains("forced snapshot"), "{text}");
            known = Some(kept);
        }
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
