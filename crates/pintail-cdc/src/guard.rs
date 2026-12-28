//! The one question asked before anything here is changed on the strength of
//! what a server says: is it the server this mirror is of?
//!
//! Emptying, replacing or retiring a table, owing it a copy, dropping its
//! fence, storing a probe, beginning a copy or going on with one, comparing
//! rows by polling: each of them takes what the server says for the truth.
//! So each needs a [`Source`], which only [`admit`] gives out, or stands in
//! the stream behind [`ask`]. What the guard answers is one of four things:
//!
//! - it is the server known here, or the first one there is;
//! - it is a complete replica: it executed all that was applied here;
//! - it lacks some of that and can still get it, so the mirror waits;
//! - it is another server, or its history is another one by now, so an
//!   operator is asked.
//!
//! The question is put in three steps: what is known here, what the server
//! says, and what follows. The last is a function of the first two alone.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use futures_util::StreamExt as _;
use mysql_async::{
    BinlogStreamRequest, Conn, Error as MysqlError, Opts, OptsBuilder, Pool,
    prelude::Queryable as _,
};
use pintail_meta::{DoubtedServer, LogPlace, MetaStore, PlaceRead, SourceMark};

use crate::{
    CdcError, FORMAT_DESCRIPTION_EVENT, ROTATE_EVENT, SourceServer, generated_server_id,
    gtid::MysqlGtidSet,
    lineage::{
        Doubt, Doubted, LOST_AFTER, LOST_BY_A_REPLICA_AFTER, LogHead, SourceWait, Upstream,
        another_beginning, beginning_of, beginning_read, executed_by, heads_of_the_stream,
        heads_read, keep, lacking, log_opened_by_name, log_renumbered, owned_by, upstream,
        waits_for_acknowledgement, without_effect,
    },
    server_identity,
};

/// How long a server may take to open its log for a look.
const OPENS_WITHIN: Duration = Duration::from_secs(15);

/// What passing the guard is needed for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Purpose {
    /// To open the log at the position reached. The log then says more of the
    /// server than it can be asked, and nothing is changed before it has.
    Stream,
    /// To read tables, or what tables there are.
    Tables,
}

/// The place a mirror has reached.
#[derive(Clone, Debug)]
enum Place {
    /// After these transactions, in the log of any server that has them.
    Transactions(MysqlGtidSet),
    /// In one server's log.
    Log { file: String, position: u64 },
    /// Nowhere in a log: it is polled, or owed its first copy or a new one.
    Nowhere,
}

/// What is known here of the server before it is asked anything.
#[derive(Clone, Debug)]
pub(crate) struct Known {
    /// The one this mirror is of.
    server: Option<String>,
    /// The one a position by file and offset was read from, while no stream
    /// has opened its log.
    copied_from: Option<String>,
    place: Place,
    /// The other servers with the same data, and the transactions seen there,
    /// where the database is polled.
    also: Vec<String>,
    seen: Option<MysqlGtidSet>,
    /// The end of the name of one whose host name does not count.
    any_host: Option<String>,
    /// Whether the database is polled.
    polled: bool,
    /// How the file of a place by file and offset began, where a stream has
    /// read it often enough to be certain.
    begun: Option<LogHead>,
    /// The same where that is not certain.
    begun_once: Option<LogHead>,
    /// Where in a log a place by transactions was reached, and how the files
    /// began that were read by them.
    reached: Option<(String, u64)>,
    heads: Vec<LogHead>,
    /// The same as one record, in the log of the server it was reached at.
    recorded: Option<LogPlace>,
    /// The place as text, which a wait is of.
    at: String,
    without_effect: Option<MysqlGtidSet>,
    wait: Option<SourceWait>,
    /// The servers whose log told that they are not what they were, whichever
    /// answered since.
    doubted: Vec<DoubtedServer>,
    /// Whether what is here came from a stream last, though it may be polled by
    /// now.
    streamed: bool,
    /// Whether there is a table that would be replaced or retired. A database
    /// that was only probed has none, and nothing to ask about.
    has_tables: bool,
}

impl Known {
    pub(crate) fn of(metadata: &MetaStore, database_id: &str) -> Result<Self, CdcError> {
        let checkpoint = metadata.snapshot_checkpoint(database_id)?;
        let at = checkpoint
            .as_ref()
            .map_or_else(String::new, |checkpoint| format!("{checkpoint:?}"));
        let streamed = checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.kind != "polling");
        let reached = checkpoint
            .as_ref()
            .and_then(|checkpoint| Some((checkpoint.binlog_file.clone()?, checkpoint.binlog_pos?)));
        let place = match checkpoint {
            None => Place::Nowhere,
            Some(checkpoint) if checkpoint.kind == "polling" => Place::Nowhere,
            // `MariaDB` names its transactions in another way, and is read by
            // file and offset all the same.
            Some(checkpoint)
                if let Some(applied) = checkpoint
                    .gtid_set
                    .as_deref()
                    .and_then(|applied| MysqlGtidSet::parse(applied).ok())
                    .filter(|applied| !applied.is_empty()) =>
            {
                Place::Transactions(applied)
            }
            // A database that is polled by now still has the place its stream
            // had reached, in a log that may not be kept any more.
            Some(_) if metadata.is_polled(database_id)? => Place::Nowhere,
            Some(checkpoint) => Place::Log {
                file: checkpoint.binlog_file.unwrap_or_default(),
                position: checkpoint.binlog_pos.unwrap_or_default(),
            },
        };
        let begun = match &place {
            Place::Log { file, .. } => beginning_of(metadata, database_id, file)?,
            _ => None,
        };
        let begun_once = match &place {
            Place::Log { file, .. } => beginning_read(metadata, database_id, file)?,
            _ => None,
        };
        let is_polled = metadata.is_polled(database_id)?;
        let polled = is_polled && matches!(place, Place::Nowhere);
        let polled = polled
            .then(|| metadata.polled_source(database_id))
            .transpose()?;
        let polled = polled.unwrap_or_default();
        let seen = polled
            .seen
            .map(|seen| MysqlGtidSet::parse(&seen))
            .transpose()?;
        let mut known = Self {
            server: metadata.source_server(database_id)?,
            copied_from: metadata.source_mark(SourceMark::CopiedFrom, database_id)?,
            place,
            begun,
            begun_once,
            reached,
            heads: heads_read(metadata, database_id)?,
            recorded: metadata.log_place(database_id)?,
            also: polled.also,
            any_host: polled.any_host,
            seen,
            polled: is_polled,
            at,
            without_effect: without_effect(metadata, database_id)?,
            wait: SourceWait::of(metadata, database_id)?,
            doubted: metadata.doubted_servers(database_id)?,
            streamed,
            has_tables: metadata
                .tables(database_id)?
                .iter()
                .any(|table| table.orphaned_at.is_none()),
        };
        // One that an earlier release has asked about.
        let wait = known.wait.as_ref().filter(|wait| wait.at == known.at);
        if let Some(wait) =
            wait.filter(|wait| wait.by_log && known.doubt_of(&wait.server).is_none())
            && let Some(mut doubted) = known.doubted_as(wait)
        {
            if is_polled {
                // The files that can take it back are those the stream read.
                let (heads, certain) = heads_of_the_stream(metadata, database_id)?;
                let mut before = known.clone();
                before.begun_once = known.reached.as_ref().and_then(|(file, _)| {
                    let mut heads = heads.iter().filter(|head| head.tells());
                    heads.find(|head| head.file == *file).cloned()
                });
                before.heads = if certain { heads } else { Vec::new() };
                doubted = before.doubted_as(wait).unwrap_or(doubted);
            }
            known.doubted.push(doubted);
        }
        Ok(known)
    }

    /// Whether the server called `name` is one of those the rows here are of.
    fn knows(&self, name: &str) -> bool {
        self.server.as_deref() == Some(name)
            || self.also.iter().any(|also| also == name)
            || self.any_host.is_some() && self.any_host.as_deref() == without_host(name)
    }

    /// The doubt that the log of the server called `name` raised, and that
    /// nobody and nothing has settled since.
    pub(crate) fn doubt_of(&self, name: &str) -> Option<&DoubtedServer> {
        if !self.streamed {
            return None;
        }
        self.doubted.iter().find(|doubted| doubted.server == name)
    }

    /// What a `wait` for an operator, for what a log told, is kept as: with
    /// the places that were read in that log, which can take it back.
    fn doubted_as(&self, wait: &SourceWait) -> Option<DoubtedServer> {
        let (why, another) = match wait.doubt.as_ref()? {
            Doubt::StartedOver(why) => (why, false),
            Doubt::AnotherServer(why) => (why, true),
            Doubt::Lost | Doubt::NoTables => return None,
        };
        let mut read = Vec::new();
        if self.applied().is_none()
            && let Some((file, position)) = &self.reached
        {
            read.push(PlaceRead {
                file: file.clone(),
                position: *position,
                begun: self
                    .begun_once
                    .as_ref()
                    .map(|head| (head.begun, head.server)),
                needed: true,
            });
        } else {
            let of_this = |name: &str| name == wait.server;
            if let Some(at) = self.recorded.as_ref().filter(|at| of_this(&at.server)) {
                read.push(PlaceRead {
                    file: at.file.clone(),
                    position: at.position,
                    begun: Some(at.begun),
                    needed: true,
                });
            }
            let heads = self.heads.iter().rev();
            let heads = heads.filter(|head| head.tells());
            let heads = heads.filter(|head| head.sent_by.as_deref().is_some_and(of_this));
            // The last one has to be there. Those before it can be purged.
            read.extend(heads.enumerate().map(|(back, head)| PlaceRead {
                file: head.file.clone(),
                position: 4,
                begun: Some((head.begun, head.server)),
                needed: back == 0,
            }));
        }
        Some(DoubtedServer {
            server: wait.server.clone(),
            why: why.clone(),
            another,
            for_good: wait.for_good,
            since: wait.since.to_rfc3339(),
            read,
        })
    }

    /// What a server has to have executed: what was applied here, or was
    /// there when a known server was polled.
    fn needed(&self) -> Option<&MysqlGtidSet> {
        self.applied().or(self.seen.as_ref())
    }

    /// Which of it the server that `said` this lacks, as far as that counts.
    fn lacks(&self, said: &Said) -> MysqlGtidSet {
        let (Some(needed), Some(executed)) = (self.needed(), &said.executed) else {
            return MysqlGtidSet::default();
        };
        if self.applied().is_none() && self.knows(said.name()) {
            // Servers that are known lag behind each other all the time. Only
            // what it numbered itself says that it is not what it was.
            return needed.minus(executed).numbered_by(said.name(), true);
        }
        let name = said.server.name.as_deref();
        lacking(name, needed, executed, self.without_effect.as_ref())
    }

    /// How many connections a job has before it begins that reads through this
    /// many: all, where the address is known to lead to several servers.
    fn at_once(&self, connections: usize) -> usize {
        let several = !self.also.is_empty() || self.any_host.is_some();
        if several { connections } else { 1 }
    }

    fn applied(&self) -> Option<&MysqlGtidSet> {
        match &self.place {
            Place::Transactions(applied) => Some(applied),
            _ => None,
        }
    }

    /// The transactions the server called `server` was seen without though it
    /// had numbered them itself, since the mirror stands where it does.
    fn own_lacked_before(&self, server: &str) -> MysqlGtidSet {
        let own = self.wait.as_ref().filter(|wait| wait.at == self.at);
        let own = own.and_then(|wait| wait.own.as_ref());
        own.filter(|(of, _)| of == server)
            .and_then(|(_, own)| MysqlGtidSet::parse(own).ok())
            .unwrap_or_default()
    }

    /// The same after what it `said` now, late ones with the rest: a server
    /// that has them in its log now can lose the end of it before it commits
    /// them.
    fn own_lacked(&self, said: &Said) -> MysqlGtidSet {
        let before = self.own_lacked_before(said.name());
        let (Some(applied), Some(executed)) = (self.needed(), &said.executed) else {
            return before;
        };
        let own = applied.minus(executed).numbered_by(said.name(), true);
        before.and(&said.lacked).and(&own)
    }

    /// Whether the server had all of [`Self::own_lacked_before`] when it was
    /// last asked, and was only late with them.
    fn was_only_late(&self) -> bool {
        self.wait
            .as_ref()
            .is_some_and(|wait| wait.at == self.at && wait.only_late)
    }

    /// Where what is here came from, as far as is known. A release before
    /// 0.1.9 kept no name, but transactions carry one.
    fn read_from(&self) -> Option<String> {
        self.server
            .clone()
            .or_else(|| self.copied_from.clone())
            .or_else(|| self.applied().map(|applied| applied.servers().join(" or ")))
    }
}

/// What the server said.
#[derive(Clone, Debug, Default)]
pub(crate) struct Said {
    pub(crate) server: SourceServer,
    /// The transactions it has executed, where they have names.
    pub(crate) executed: Option<MysqlGtidSet>,
    /// Those it numbered itself and lacked at any look, when it was asked now.
    lacked: MysqlGtidSet,
    /// Those it has numbered and not finished committing, where it says so.
    owned: Option<MysqlGtidSet>,
    /// Its `gtid_mode`, where a stream needs that to be `ON` and it is not.
    mode: Option<String>,
    /// Whether it holds commits back for a semi-synchronous replica.
    acknowledging: bool,
    /// Whether its log is the one this mirror has read, up to where that
    /// stands. `None` where it cannot tell, or was not asked.
    log: Option<bool>,
    /// Why its log says that it has another history than was read here, where
    /// somebody wants to act on the tables by what it says, and whether that is
    /// for good.
    another: Option<String>,
    /// Its log takes back what it was doubted for: see [`takes_it_back`].
    taken_back: bool,
    /// What it says of a log of another server's that it applies.
    upstream: Upstream,
    /// Its log files and their sizes, where the place is one of them.
    logs: Vec<(String, u64)>,
    /// What it sent when its log was opened at the place. A stream opens it
    /// itself, and it is not asked for one.
    opened: Option<Opened>,
    /// How many tables it has in the database, where that was asked.
    tables: Option<u64>,
}

impl Said {
    /// The server, where it was asked for its `gtid_mode` and that is not `ON`.
    pub(crate) fn without_names(&self) -> Option<&str> {
        self.mode.as_ref().map(|_| self.name())
    }

    fn name(&self) -> &str {
        self.server.called.as_deref().unwrap_or("unknown")
    }

    /// Whether the transactions `own`, which it numbered itself and lacks, are
    /// ones it has not finished committing. It sends a transaction once that
    /// is in its log, and a disk that stalls can keep it there for long. A
    /// session holds the number all that time: one that is in the log and that
    /// nobody holds was lost. The log alone counts where it does not tell.
    fn commits(&self, own: &MysqlGtidSet) -> bool {
        let held = |owned: &MysqlGtidSet| own.minus(owned).is_empty();
        self.log != Some(false)
            && (own.is_empty() || self.owned.as_ref().map_or(self.log.is_some(), held))
    }
}

/// A log that was opened at a place by file and offset.
#[derive(Clone, Debug)]
pub(crate) struct Opened {
    /// How the file began, as far as the server came to say it.
    pub(crate) head: Option<LogHead>,
    /// Why it cannot be read from the place, though there is such a file.
    pub(crate) refused: Option<String>,
}

impl Opened {
    pub(crate) fn lacks_the_file(&self) -> bool {
        self.refused.as_deref().is_some_and(lacks_the_file)
    }

    /// Whether the server has such a file and cannot open it, which says
    /// nothing of what is in it.
    pub(crate) fn is_unreadable(&self) -> bool {
        self.refused.as_deref().is_some_and(is_unreadable)
    }

    /// Whether it cannot be read because of the place. A transaction without a
    /// name right there is refused as well, and is what a place is kept for.
    pub(crate) fn is_refused_there(&self) -> bool {
        let refused = self.refused.as_deref();
        refused.is_some_and(|why| !crate::place::is_of_a_nameless(why))
    }
}

/// Whether a server refuses its log because it cannot open the file.
pub(crate) fn is_unreadable(refusal: &str) -> bool {
    let refusal = refusal.to_ascii_lowercase();
    refusal.contains("could not open log") || refusal.contains("failed to open log")
}

/// How often a file is asked for that its server cannot open for a moment, a
/// second apart.
pub(crate) const READABLE_WITHIN: usize = 3;

/// Whether a server refuses its log because it has no such file.
pub(crate) fn lacks_the_file(refusal: &str) -> bool {
    refusal.contains("Could not find first log")
}

/// What follows.
#[derive(Clone, Debug)]
pub(crate) enum Answer {
    /// It may be read. `retained` is whether its log still has the place.
    Passes { retained: bool },
    /// Nothing is taken from it, for now or until an operator has decided.
    Stands(Box<SourceWait>),
}

/// Whether the server's log still has a place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Retention {
    Kept,
    /// The file is gone, and files after it are there.
    Purged,
    /// The log never had the place, or was started over since.
    Another,
}

fn retention(logs: &[(String, u64)], file: &str, position: u64) -> Retention {
    if let Some((_, size)) = logs
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(file))
    {
        // A server that cannot open a file lists it as empty, which none is.
        return if position <= *size || *size == 0 {
            Retention::Kept
        } else {
            Retention::Another
        };
    }
    let numbered = |name: &str| {
        let (series, number) = name.rsplit_once('.')?;
        Some((series.to_owned(), number.parse::<u64>().ok()?))
    };
    let Some((series, number)) = numbered(file) else {
        return Retention::Another;
    };
    let purged = logs
        .iter()
        .filter_map(|(name, _)| numbered(name))
        .all(|(of, kept)| of == series && kept > number);
    if purged && !logs.is_empty() {
        Retention::Purged
    } else {
        Retention::Another
    }
}

/// Decides what follows from what is `known` and what the server `said`, at
/// `now`.
pub(crate) fn decide(known: &Known, said: &Said, purpose: Purpose, now: DateTime<Utc>) -> Answer {
    let mut answer = judge(known, said, purpose, now);
    if let Answer::Stands(wait) = &mut answer {
        wait.polled = known.polled && known.applied().is_none();
        wait.has = said.executed.as_ref().map(ToString::to_string);
        let own = known.own_lacked(said);
        let of_this = !own.is_empty();
        let before = known.wait.as_ref().filter(|wait| wait.at == known.at);
        wait.own = if of_this {
            Some((said.name().to_owned(), own.to_string()))
        } else {
            before.and_then(|wait| wait.own.clone())
        };
        wait.only_late = if of_this {
            let before = known.own_lacked_before(said.name()).is_empty() || known.was_only_late();
            let lacks = known.lacks(said).numbered_by(said.name(), true);
            let held = said.acknowledging && said.log != Some(false);
            before && (held || said.commits(&lacks))
        } else {
            known.was_only_late()
        };
    }
    answer
}

fn judge(known: &Known, said: &Said, purpose: Purpose, now: DateTime<Utc>) -> Answer {
    let stands = |doubt| {
        Answer::Stands(Box::new(SourceWait::in_doubt(
            known.wait.as_ref(),
            said.name(),
            known.read_from(),
            doubt,
            &known.at,
            now,
        )))
    };
    // What the log told, no question put to the server can take back; only the
    // log can, and was asked by now.
    let from_the_log = |doubt, for_good| {
        let mut answer = stands(doubt);
        if let Answer::Stands(wait) = &mut answer {
            wait.by_log = true;
            wait.for_good = for_good;
        }
        answer
    };
    if let Some(doubted) = known.doubt_of(said.name()).filter(|_| !said.taken_back) {
        let why = doubted.why.clone();
        let doubt = if doubted.another {
            Doubt::AnotherServer(why)
        } else {
            Doubt::StartedOver(why)
        };
        let mut answer = from_the_log(doubt, doubted.for_good);
        if let Answer::Stands(wait) = &mut answer
            && let Ok(since) = DateTime::parse_from_rfc3339(&doubted.since)
        {
            wait.since = since.with_timezone(&Utc);
        }
        return answer;
    }
    let retained = match &known.place {
        Place::Transactions(applied) => match transactions(known, said, applied, now) {
            Ok(()) => true,
            Err(Unfit::Doubt(doubt)) => return stands(doubt),
            Err(Unfit::Wait(wait)) => return Answer::Stands(wait),
        },
        Place::Log { file, position } => match log(known, said, file, *position, purpose) {
            Ok(retained) => retained,
            Err((doubt, true)) => return from_the_log(doubt, false),
            Err((doubt, false)) => return stands(doubt),
        },
        Place::Nowhere => {
            if let (Some(_), Some(called), true) =
                (&known.server, &said.server.called, known.has_tables)
            {
                let executed = said.executed.as_ref();
                match &known.seen {
                    // By transactions, as where a log is read.
                    // A known one with an empty history lost it.
                    Some(seen)
                        if executed.is_some_and(|executed| {
                            known.knows(called) || !executed.is_empty()
                        }) =>
                    {
                        match transactions(known, said, seen, now) {
                            Ok(()) => {}
                            Err(Unfit::Doubt(doubt)) => return stands(doubt),
                            Err(Unfit::Wait(wait)) => return Answer::Stands(wait),
                        }
                    }
                    _ if known.knows(called) => {}
                    _ => {
                        return stands(Doubt::AnotherServer(
                            "it is not the one the rows here were copied from".to_owned(),
                        ));
                    }
                }
            }
            true
        }
    };
    if purpose == Purpose::Tables && said.tables == Some(0) && known.has_tables {
        return stands(Doubt::NoTables);
    }
    if let Some(why) = &said.another {
        return from_the_log(Doubt::StartedOver(why.clone()), false);
    }
    if let Some(mode) = &said.mode {
        let (known_wait, server) = (known.wait.as_ref(), said.name());
        let read_from = known.read_from();
        let wait = SourceWait::for_names(known_wait, server, read_from, mode, &known.at, now);
        return Answer::Stands(Box::new(wait));
    }
    Answer::Passes { retained }
}

enum Unfit {
    Doubt(Doubt),
    Wait(Box<SourceWait>),
}

/// Whether the server has executed all that was applied here.
fn transactions(
    known: &Known,
    said: &Said,
    applied: &MysqlGtidSet,
    now: DateTime<Utc>,
) -> Result<(), Unfit> {
    let nothing = MysqlGtidSet::default();
    let executed = said.executed.as_ref().unwrap_or(&nothing);
    let lacks = known.lacks(said);
    let own = lacks.numbered_by(said.name(), true);
    let own_alone = own.len() == lacks.len();
    let acknowledging = said.acknowledging && own_alone && said.log != Some(false);
    let commits = said.commits(&own);
    // It cannot get back by itself what it numbered itself. It gives the
    // numbers out again, and each of them would look like one that arrived.
    // A primary that was replaced gets them back as a replica, from the one
    // that took its place, and says which it got from there.
    // One that was only late with them, for a moment or by a commit that hung,
    // can have lost them since: its log tells.
    let before = known.own_lacked_before(said.name());
    let nothing = MysqlGtidSet::default();
    let received = said.upstream.received.as_ref();
    let doubted = !known.was_only_late() || said.log == Some(false);
    let between = if said.log == Some(false) {
        &said.lacked
    } else {
        &nothing
    };
    let anew = if doubted { &before } else { &nothing }
        .and(between)
        .minus(&own)
        .minus(received.unwrap_or(&nothing));
    let given_out_again = !anew.is_empty();
    if given_out_again || !own.is_empty() && !acknowledging && !commits && received.is_none() {
        return Err(Unfit::Doubt(Doubt::StartedOver(format!(
            "it lacks, or lacked, {} of the transactions it had numbered itself, and gives their \
             numbers to others by now",
            own.and(&anew).len()
        ))));
    }
    let nothing_in_common = applied.missing_from(executed) == applied.len();
    // Of a server a polled database knows, what it lacks of the others' does
    // not count. That it has none of it says that it follows another now.
    let elsewhere = known.applied().is_none() && nothing_in_common;
    if lacks.is_empty() && !elsewhere {
        return Ok(());
    }
    if own.is_empty() && nothing_in_common && !acknowledging {
        // Not one transaction in common: no replica, however late.
        return Err(Unfit::Doubt(Doubt::AnotherServer(format!(
            "it never had any of the {} transactions this mirror holds",
            applied.len()
        ))));
    }
    let patience = if said.upstream.set_up {
        LOST_BY_A_REPLICA_AFTER
    } else {
        LOST_AFTER
    };
    // The time a wait at another place, or for a doubt of another kind, took
    // says nothing of this one.
    let before = known
        .wait
        .clone()
        .filter(|wait| wait.at == known.at && !matches!(wait.doubt, Some(Doubt::NoTables)))
        .filter(|wait| wait.mode.is_none());
    let mut wait = SourceWait::go_on(
        before,
        said.name(),
        lacks.len(),
        acknowledging || commits && own_alone,
        patience,
        now,
    );
    wait.committing = commits && own_alone && !acknowledging;
    wait.acknowledging = acknowledging;
    wait.read_from = known.read_from();
    wait.at.clone_from(&known.at);
    Err(Unfit::Wait(Box::new(wait)))
}

/// Whether a place by file and offset is one in this server's log, and still
/// there. With a doubt, whether that is what the log told, or only the name.
fn log(
    known: &Known,
    said: &Said,
    file: &str,
    position: u64,
    purpose: Purpose,
) -> Result<bool, (Doubt, bool)> {
    let retention = retention(&said.logs, file, position);
    let before = known.server.as_ref().or(known.copied_from.as_ref());
    // A server without a UUID is known by the host it runs on, which can
    // change. Its log tells, where a stream has read it before.
    let by_host = |name: &str| name.contains('/');
    let another = || {
        Doubt::AnotherServer(
            "the place this mirror has reached in the log of the one says nothing in the other's"
                .to_owned(),
        )
    };
    let mut moved = false;
    if let (Some(before), Some(now)) = (before, &said.server.called)
        && before != now
    {
        moved = by_host(before) && by_host(now) && known.begun.is_some();
        if !moved || retention != Retention::Kept {
            return Err((another(), false));
        }
    }
    match retention {
        // A stream compares the beginning of the file itself, before it reads
        // on. Whoever reads the tables has to know by now.
        Retention::Kept if purpose == Purpose::Stream => Ok(true),
        Retention::Kept => {
            let opened = said.opened.as_ref();
            let head = opened.and_then(|opened| opened.head.as_ref());
            let head = head.filter(|head| head.tells());
            let called = said.server.called.as_deref();
            if let (Some(head), Some(begun)) = (head, &known.begun) {
                return if head.is(begun) {
                    Ok(true)
                } else {
                    let why = another_beginning(head, begun);
                    Err((by_its_log(known, called, why), true))
                };
            }
            // Nothing but its name is known, or the file has no date.
            let refused = opened.filter(|opened| !opened.is_unreadable());
            if let Some(why) = refused.and_then(|opened| opened.refused.as_ref()) {
                let why = format!("its log cannot be read at {file}:{position}: {why}");
                return Err((by_its_log(known, called, why), true));
            }
            if moved {
                Err((another(), false))
            } else {
                Ok(true)
            }
        }
        Retention::Purged => Ok(false),
        Retention::Another if before.is_some() => {
            let why = format!(
                "its log does not have {file}:{position}, where this mirror stands, and does not \
                 go on from there either"
            );
            Err((Doubt::StartedOver(why), true))
        }
        Retention::Another => Err((another(), true)),
    }
}

/// The doubt that a log raises, as `why` says. By file and offset nothing but
/// a name says that it is the same server, and two servers without a UUID can
/// have one name.
fn by_its_log(known: &Known, server: Option<&str>, why: String) -> Doubt {
    let same = known.server.as_deref().or(known.copied_from.as_deref()) == server;
    let certain = known.applied().is_some() || server.is_some_and(|name| !name.contains('/'));
    if same && certain {
        Doubt::StartedOver(why)
    } else {
        Doubt::AnotherServer(why)
    }
}

/// The `gtid_mode` of a server that does not give every transaction a GTID.
/// It sends its log by them to nobody then. `None` also of one that does not
/// say, which refuses the stream if it is so.
pub(crate) async fn unnamed_mode(connection: &mut Conn) -> Result<Option<String>, CdcError> {
    match connection
        .query_first::<String, _>("SELECT @@GLOBAL.gtid_mode")
        .await
    {
        Ok(mode) => Ok(mode.filter(|mode| !mode.eq_ignore_ascii_case("ON"))),
        Err(MysqlError::Server(_)) => Ok(None),
        Err(error) => Err(CdcError::Mysql(error)),
    }
}

/// The log files of a server, and their sizes.
async fn log_files(connection: &mut Conn) -> Result<Vec<(String, u64)>, CdcError> {
    Ok(connection
        .query::<mysql_async::Row, _>("SHOW BINARY LOGS")
        .await?
        .iter()
        .filter_map(|row| Some((row.get::<String, _>(0)?, row.get::<u64, _>(1)?)))
        .collect())
}

/// Opens the log of the server that `connection` leads to at `position` of
/// `file`, as a stream would, and closes it again.
async fn open_log(
    connection: &Conn,
    server: &SourceServer,
    file: &str,
    position: u64,
) -> Result<Opened, CdcError> {
    let source = bound(connection.opts(), server.called.clone());
    open_log_of(&source, server, file, position).await
}

/// [`open_log_of`], again where the server cannot open the file for a moment.
pub(crate) async fn opens_in_time(
    source: &Source,
    server: &SourceServer,
    (file, position): (&str, u64),
) -> Result<Opened, CdcError> {
    let mut opened = open_log_of(source, server, file, position).await?;
    for _ in 1..READABLE_WITHIN {
        if !opened.is_unreadable() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        opened = open_log_of(source, server, file, position).await?;
    }
    Ok(opened)
}

/// The connections that an account needs before anything is asked that release 0.1.9 does
/// not ask. Of its own, a server can count eight at one time while a stream opens a new
/// file: the stream; the one that asks for the end of the log where a failure
/// is on record; a look and the one that ends it; the first one of
/// [`is_another_history`], which can be counted for a moment longer, and the one it asks
/// on next; and what it opens of the log, with the one that ends that. Nobody can ask how
/// many are taken by then. So there is as much again: for streams of before that were
/// closed and are counted for up to a minute, behind a proxy that does not close the other
/// side, and for a second database that is read by the same account.
const ROOM_FOR_MORE: u32 = 16;

/// Whether the account of `connection` may have as many connections as that. Release
/// 0.1.9 needs fewer, so nothing that it does not ask is asked where there are fewer:
/// it would take the place of what has to be asked. Nor where the server does not say.
pub(crate) async fn has_room(connection: &mut Conn) -> bool {
    let limit = connection
        .query_first::<u32, _>("SELECT @@SESSION.max_user_connections")
        .await;
    matches!(limit, Ok(Some(0 | ROOM_FOR_MORE..)))
}

/// The connection of a look on which a server sends its log, and which nobody reads any
/// more once the look is over. The server would send all that is left, and keep the file
/// from being purged for as long: behind a proxy it does not see that the connection was
/// closed. So it is ended by its number, on another connection, however the look ends.
pub(crate) struct Sender {
    source: Option<Source>,
    number: u64,
}

impl Sender {
    /// Asked on the `connection` itself, before the log is: a proxy greets with a number
    /// of its own. An account that [`has_room`] for nothing more gets no second one.
    pub(crate) async fn of(
        source: &Source,
        connection: &mut Conn,
    ) -> Result<Self, mysql_async::Error> {
        let number = connection.query_first("SELECT CONNECTION_ID()").await?;
        // A number says nothing at a server that cannot be told from another.
        let is_told = source.server.is_some() && number.is_some() && has_room(connection).await;
        Ok(Self {
            source: is_told.then(|| source.again()),
            number: number.unwrap_or_default(),
        })
    }

    /// The server has sent everything, or refused to.
    pub(crate) fn has_ended(mut self) {
        self.source = None;
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        const WITHIN: Duration = Duration::from_secs(5);
        let (Some(source), number) = (self.source.take(), self.number) else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            let ended = tokio::time::timeout(WITHIN, end_the_sender(&source, number)).await;
            if !matches!(ended, Ok(Ok(()))) {
                pintail_log::log_debug!(
                    "cdc the source may still send its log on connection {number}, which a \
                     look has left: {ended:?}"
                );
            }
        });
    }
}

/// Ends connection `number` of `source`, if that sends a log to this account. An account
/// can have the right to end what others do.
async fn end_the_sender(source: &Source, number: u64) -> Result<(), mysql_async::Error> {
    let mut connection = source.connection_for_a_log().await?;
    let sends: Option<u64> = connection
        .query_first(format!(
            "SELECT ID FROM information_schema.PROCESSLIST WHERE ID = {number} \
             AND USER = SUBSTRING_INDEX(USER(), '@', 1) AND COMMAND LIKE 'Binlog Dump%'"
        ))
        .await?;
    if sends == Some(number) {
        connection.query_drop(format!("KILL {number}")).await?;
    }
    connection.disconnect().await
}

/// [`open_log`], of the `server` that `source` leads to.
pub(crate) async fn open_log_of(
    source: &Source,
    server: &SourceServer,
    file: &str,
    position: u64,
) -> Result<Opened, CdcError> {
    // A number of its own: a server ends the stream of a replica when
    // another of the same number comes.
    let number = generated_server_id(&format!("{file} {:?}", std::time::SystemTime::now()));
    let request = BinlogStreamRequest::new(number)
        .with_filename(file.as_bytes())
        .with_pos(position)
        .with_non_blocking();
    let mut opened = Opened {
        head: None,
        refused: None,
    };
    let read = async {
        let mut connection = source.connection_for_a_log().await?;
        let sender = Sender::of(source, &mut connection).await?;
        let mut stream = connection.get_binlog_stream(request).await?;
        // Up to the first event at the place: where that is in the middle of
        // one, the server finds out only when it reads it.
        while let Some(event) = stream.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    if matches!(&error, MysqlError::Server(said) if said.code == 1236) {
                        sender.has_ended();
                    }
                    return Err(error);
                }
            };
            match event.header().event_type_raw() {
                // The one that opens a stream is made up by the server that
                // sends the log. Any after that leads to the next file, and
                // may carry the number of the server that wrote it.
                ROTATE_EVENT if opened.head.is_some() => return Ok(None),
                ROTATE_EVENT => {
                    let sends = event.header().server_id();
                    if let Some(answers) = server.id
                        && answers != sends
                    {
                        return Ok(Some(CdcError::SplitSource { answers, sends }));
                    }
                }
                FORMAT_DESCRIPTION_EVENT => {
                    opened.head = Some(LogHead {
                        file: file.to_owned(),
                        begun: event.header().timestamp(),
                        server: event.header().server_id(),
                        sent_by: server.name.clone(),
                    });
                }
                _ => return Ok(None),
            }
        }
        sender.has_ended();
        Ok(None)
    };
    match tokio::time::timeout(OPENS_WITHIN, read).await {
        Ok(Ok(None)) => {}
        Ok(Ok(Some(split))) => return Err(split),
        Ok(Err(MysqlError::Server(error))) if error.code == 1236 => {
            opened.refused = Some(error.message);
        }
        Ok(Err(error)) => return Err(CdcError::Mysql(error)),
        Err(_) => {
            let why = "the source did not open its log in time";
            let error = std::io::Error::new(std::io::ErrorKind::TimedOut, why);
            return Err(CdcError::Mysql(error.into()));
        }
    }
    Ok(opened)
}

/// Whether the log of the server on `connection` is the one that was read, as
/// far as this mirror has come: the file it stands in began when it did, and
/// reaches as far. One that was started over has another file of that name, or
/// none, and one that lost its end in a crash a shorter one.
async fn still_has(
    connection: &mut Conn,
    known: &Known,
    server: &SourceServer,
) -> Result<Option<bool>, CdcError> {
    let Some((file, position)) = &known.reached else {
        return Ok(None);
    };
    // The place is one in the log of the server that was read last.
    if server.name.is_none() || known.server != server.called {
        return Ok(None);
    }
    let read = known.heads.iter().find(|head| {
        head.tells() && head.file.eq_ignore_ascii_case(file) && head.sent_by == server.name
    });
    let Some(read) = read else {
        return Ok(None);
    };
    match open_log(connection, server, file, *position).await {
        Ok(opened) if opened.lacks_the_file() => {
            // Purged, it says nothing. Where the account may not ask for the
            // files, nor does this.
            let logs = log_files(connection).await.unwrap_or_default();
            let another =
                !logs.is_empty() && retention(&logs, file, *position) == Retention::Another;
            Ok(another.then_some(false))
        }
        Ok(opened) => Ok(speaks_for(read, &opened)),
        // An account that may not read it here is told nothing.
        Err(CdcError::Mysql(MysqlError::Server(_))) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether the file that was `read` is the one a server `opened` at the place
/// of this mirror. A refusal counts only where it is one of the place.
fn speaks_for(read: &LogHead, opened: &Opened) -> Option<bool> {
    if let Some(head) = opened.head.as_ref().filter(|head| head.tells())
        && !head.is(read)
    {
        return Some(false);
    }
    match &opened.refused {
        None => opened.head.as_ref().map(|_| true),
        Some(why) => why.contains("> file size").then_some(false),
    }
}

/// Asks for the log files where the mirror stands in one of them, and what the
/// log shows there, where the tables are to be read.
async fn look_at_the_files(
    connection: &mut Conn,
    said: &mut Said,
    (file, position): (&str, u64),
    purpose: Purpose,
) -> Result<(), CdcError> {
    loop {
        said.logs = log_files(connection).await?;
        if purpose == Purpose::Stream || retention(&said.logs, file, position) != Retention::Kept {
            return Ok(());
        }
        // Refused, it may have been purged since the files were listed.
        let again = said.opened.is_some();
        said.opened = Some(Box::pin(open_log(connection, &said.server, file, position)).await?);
        let refused = said
            .opened
            .as_ref()
            .is_some_and(|opened| opened.refused.is_some());
        if again || !refused {
            return Ok(());
        }
    }
}

/// Asks the server on `connection`, and says what follows from the answer. Its log is
/// asked only where it `copies`: see [`another_history`].
///
/// # Errors
///
/// Returns an error when the server cannot be asked.
pub(crate) async fn ask(
    connection: &mut Conn,
    known: &Known,
    database: &str,
    purpose: Purpose,
    copies: bool,
) -> Result<(Said, Answer), CdcError> {
    let mut said = Said {
        server: server_identity(connection).await,
        ..Said::default()
    };
    // A server without a UUID names its transactions in no way that counts.
    let named = said
        .server
        .called
        .as_deref()
        .is_some_and(|name| !name.contains('/'));
    let polled = matches!(known.place, Place::Nowhere) && known.polled && named;
    if let Some(doubted) = known.doubt_of(said.name()) {
        let mut asked = Asked::new(connection, &said.server);
        said.taken_back = Box::pin(takes_it_back(&mut asked, doubted)).await;
    }
    match &known.place {
        _ if polled || known.applied().is_some() => {
            let nothing = MysqlGtidSet::default();
            let applied = known.needed().unwrap_or(&nothing);
            let mut looks = 0;
            loop {
                // First, or one whose commit ends in between is in neither.
                said.owned = owned_by(connection).await?;
                let executed = executed_by(connection).await?;
                said.executed = Some(executed);
                let lacks = known.lacks(&said);
                let own_now = lacks.numbered_by(said.name(), true);
                said.lacked = said.lacked.and(&own_now);
                if lacks.is_empty() {
                    if !known.own_lacked(&said).is_empty() {
                        // Where it has them from.
                        said.upstream = upstream(connection).await?;
                    }
                    break;
                }
                said.acknowledging = waits_for_acknowledgement(connection).await;
                // A source sends a transaction a moment before it counts it
                // as executed, and commits it a moment after the replica it
                // waited for has answered.
                let own = !own_now.is_empty();
                let sure = known.wait.is_some()
                    && !own
                    && applied.missing_from(said.executed.as_ref().unwrap_or(applied))
                        < applied.len();
                looks += 1;
                // A disk that stalls makes that moment longer, and the doubt it
                // would lead to does not end by itself.
                let enough = if own && known.wait.is_none() { 6 } else { 2 };
                if sure || looks == enough {
                    said.upstream = upstream(connection).await?;
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            // Also of those that have arrived: it may have lost them first.
            if !known.own_lacked(&said).is_empty() {
                said.log = Box::pin(still_has(connection, known, &said.server)).await?;
            }
            if polled && said.upstream.received.is_none() {
                said.upstream = upstream(connection).await?;
            }
            let has_room = copies && has_room(connection).await;
            if !polled && let Some(name) = &said.server.name {
                let mut asked = Asked::new(connection, &said.server);
                let goes_on = known.doubt_of(said.name()).is_none() || said.taken_back;
                if copies && goes_on && known.lacks(&said).is_empty() && has_room {
                    said.another = Box::pin(another_history(&mut asked, known, name)).await;
                }
            }
        }
        Place::Log { .. } | Place::Transactions(_) | Place::Nowhere => {}
    }
    if let Place::Log { file, position } = &known.place {
        look_at_the_files(connection, &mut said, (file, *position), purpose).await?;
    }
    if purpose == Purpose::Stream && known.applied().is_some() {
        said.mode = unnamed_mode(connection).await?;
    }
    if purpose == Purpose::Tables && known.has_tables {
        said.tables = connection
            .exec_first(
                "SELECT COUNT(*) FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE'",
                (database,),
            )
            .await?;
    }
    let answer = decide(known, &said, purpose, Utc::now());
    Ok((said, answer))
}

/// Stores what follows. Whoever let the server pass for its tables alone has
/// not ended a wait of the stream, which ends with the log.
pub(crate) fn note(
    metadata: &MetaStore,
    database_id: &str,
    known: &Known,
    said: &Said,
    answer: &Answer,
) -> Result<(), CdcError> {
    metadata.in_one_step(|| {
        // An earlier release kept a question in the one wait alone. By now an
        // operator can have answered it.
        if !known.doubted.is_empty() {
            for doubted in Known::of(metadata, database_id)?.doubted {
                metadata.doubt_server(database_id, doubted)?;
            }
        }
        if !known.polled {
            return noted(metadata, database_id, known, said, answer);
        }
        // An operator can have said something of the servers since this one
        // was asked, and says it in a step of his own.
        let now = Known::of(metadata, database_id)?;
        #[cfg(test)]
        tests::meanwhile();
        // An answer that goes by what was known of this one then, and is not
        // known any more or only now, says nothing. The next poll asks again.
        let judged = match answer {
            // He has said of what its log told that it is no matter.
            Answer::Stands(_)
                if known.doubt_of(said.name()).is_some() && now.doubt_of(said.name()).is_none() =>
            {
                true
            }
            Answer::Stands(_) => now.knows(said.name()) && !known.knows(said.name()),
            Answer::Passes { .. } => known.knows(said.name()) && !now.knows(said.name()),
        };
        if judged {
            return Ok(());
        }
        noted(metadata, database_id, &now, said, answer)
    })
}

fn noted(
    metadata: &MetaStore,
    database_id: &str,
    known: &Known,
    said: &Said,
    answer: &Answer,
) -> Result<(), CdcError> {
    if said.taken_back {
        metadata.server_is_not_doubted(database_id, said.name())?;
    }
    match answer {
        Answer::Stands(wait) => stand_before(metadata, database_id, known, wait),
        Answer::Passes { .. } => {
            // A place in a log is the server's own until the log has shown it,
            // to a stream. A database that is polled has none.
            if known.polled {
                learned(metadata, database_id, known, said)?;
            } else if matches!(known.place, Place::Nowhere) {
                passed(metadata, database_id, said.server.called.as_deref())?;
            }
            Ok(())
        }
    }
}

/// Stores the `wait` for a server, and beside it what the log of that one told:
/// the next that answers has a wait of its own, and says nothing of this.
fn stand_before(
    metadata: &MetaStore,
    database_id: &str,
    known: &Known,
    wait: &SourceWait,
) -> Result<(), CdcError> {
    let doubted = wait.by_log.then(|| known.doubted_as(wait)).flatten();
    if let Some(doubted) = doubted {
        metadata.doubt_server(database_id, doubted)?;
    }
    keep(metadata, database_id, known.wait.as_ref(), wait)
}

/// The server that `said` this has the data of a polled database, and may be
/// one of several.
fn learned(
    metadata: &MetaStore,
    database_id: &str,
    known: &Known,
    said: &Said,
) -> Result<(), CdcError> {
    let called = said.server.called.as_deref();
    match &known.wait {
        // Another one behind the address stays in question, and does not come
        // and go with every turn it takes.
        Some(wait) if Some(wait.server.as_str()) != called && wait.is_recent(Utc::now()) => {
            if !wait.aside {
                let mut wait = wait.clone();
                wait.aside = true;
                keep(metadata, database_id, known.wait.as_ref(), &wait)?;
            }
            if known.server.is_none()
                && let Some(called) = called
            {
                metadata.set_source_server(database_id, called)?;
            }
        }
        _ if called.is_some_and(|name| known.has_tables && known.knows(name)) => {
            passed(metadata, database_id, known.server.as_deref())?;
        }
        _ => passed(metadata, database_id, called)?,
    }
    let before = metadata.polled_source(database_id)?;
    let mut polled = before.clone();
    if !known.has_tables {
        polled.also.clear();
        polled.seen = None;
    } else if let (Some(server), Some(called)) = (&known.server, called)
        && !known.knows(called)
    {
        // By its transactions, which is what lets it pass.
        polled.also.push(called.to_owned());
        polled.also.dedup();
        metadata.set_source_server(database_id, server)?;
        pintail_log::log_info!(
            "poll db={database_id} server {called} has executed all that was seen here, and is \
             polled like {server}"
        );
    }
    if let Some(executed) = said.executed.as_ref().filter(|set| !set.is_empty()) {
        // What was applied from a log counts too, where that came before.
        let nothing = MysqlGtidSet::default();
        let needed = known.needed().unwrap_or(&nothing);
        let others = executed.numbered_by(said.name(), false);
        // What a replica numbered itself is there and nowhere else.
        let local = said.upstream.received.is_some() && !others.is_empty();
        let counts = if local { &others } else { executed };
        polled.seen = Some(needed.and(counts).to_string());
    }
    if polled != before {
        metadata.set_polled_source(database_id, &polled)?;
    }
    Ok(())
}

/// What the name of a server without a UUID says beside its host: `:3306/1`.
/// `None` of a server that has one.
#[must_use]
pub fn without_host(name: &str) -> Option<&str> {
    let end = name.find(':')?;
    name.contains('/').then(|| &name[end..])
}

/// An operator says that a polled database is to take any host with the port
/// and the `server_id` of `server` for the one it is of, for as long as the
/// connection is not saved again; or, with `None`, that it no longer is.
///
/// `Ok(false)` where `server` has a UUID, which says more, or is not known.
///
/// # Errors
///
/// Returns an error when the control plane cannot be read or written.
pub fn any_host(
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
) -> Result<bool, CdcError> {
    let stored = metadata.in_one_step(|| {
        let known = Known::of(metadata, database_id)?;
        let mut polled = metadata.polled_source(database_id)?;
        polled.any_host = match server {
            None => None,
            Some(server) => {
                let end = without_host(server);
                if end.is_none() || !known.polled || !known.knows(server) {
                    return Ok(false);
                }
                end.map(str::to_owned)
            }
        };
        metadata.set_polled_source(database_id, &polled)?;
        Ok::<_, CdcError>(true)
    })?;
    if !stored {
        return Ok(false);
    }
    pintail_log::log_info!(
        "poll db={database_id} the host name of the source {}",
        if server.is_some() {
            "does not count any more"
        } else {
            "counts"
        }
    );
    Ok(true)
}

/// An operator says that `server`, which a polled database asks about, has the
/// same data as those that are known. It is polled like them from here on.
///
/// `Ok(false)` where that server is not in question, or not by its data.
///
/// # Errors
///
/// Returns an error when the control plane cannot be read or written.
pub fn same_data(metadata: &MetaStore, database_id: &str, server: &str) -> Result<bool, CdcError> {
    let stored = metadata.in_one_step(|| {
        let known = Known::of(metadata, database_id)?;
        let asked = known.wait.as_ref().and_then(SourceWait::same_data_on);
        if !known.polled || known.applied().is_some() || asked != Some(server) {
            return Ok(false);
        }
        let mut polled = metadata.polled_source(database_id)?;
        if !known.knows(server) {
            polled.also.push(server.to_owned());
        }
        // It has a history of its own, by which it is judged from here on. Of one
        // without any only its name is left to go by, until it has one.
        if let Some(has) = known.wait.as_ref().and_then(|wait| wait.has.as_ref()) {
            let has = MysqlGtidSet::parse(has)?;
            let seen = known.seen.clone().unwrap_or_default();
            polled.seen = (!has.is_empty()).then(|| seen.and(&has).to_string());
        }
        metadata.set_polled_source(database_id, &polled)?;
        // That answers what its log told as well.
        metadata.server_is_not_doubted(database_id, server)?;
        metadata.set_source_wait(database_id, None)?;
        Ok::<_, CdcError>(true)
    })?;
    if !stored {
        return Ok(false);
    }
    pintail_log::log_info!(
        "poll db={database_id} an operator says that server {server} has the same data: it is \
         polled like the others"
    );
    Ok(true)
}

/// The server called `server` is the one this mirror is of: a wait is over,
/// and its name is known from here on.
pub(crate) fn passed(
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
) -> Result<(), CdcError> {
    if metadata.source_wait(database_id)?.is_some() {
        metadata.set_source_wait(database_id, None)?;
        pintail_log::log_info!(
            "cdc db={database_id} the source, server {}, is the one this mirror is of: \
             replication goes on",
            server.unwrap_or("unknown")
        );
    }
    if let Some(server) = server
        && metadata.source_server(database_id)?.as_deref() != Some(server)
    {
        metadata.set_source_server(database_id, server)?;
    }
    if let Some(wait) = SourceWait::shown(metadata, database_id)? {
        warn_of_a_question(database_id, &wait);
    }
    Ok(())
}

/// Says that a server is in question while another one goes on: once a day at most.
fn warn_of_a_question(database_id: &str, wait: &SourceWait) {
    static SAID: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());
    let Ok(mut said) = SAID.lock() else {
        return;
    };
    if crate::is_due(&mut said, database_id, Instant::now()) {
        pintail_log::log_warn!("cdc db={database_id} {wait}");
    }
}

/// Stores a doubt that the log told a stream which had opened it.
pub(crate) fn doubt_by_log(
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
    why: String,
) -> Result<(), CdcError> {
    metadata.in_one_step(|| {
        let known = Known::of(metadata, database_id)?;
        let doubt = by_its_log(&known, server, why);
        let mut wait = SourceWait::in_doubt(
            known.wait.as_ref(),
            server.unwrap_or("unknown"),
            known.read_from(),
            doubt,
            &known.at,
            Utc::now(),
        );
        wait.by_log = true;
        stand_before(metadata, database_id, &known, &wait)
    })
}

/// Whether a look at a server's log that failed was answered by that server,
/// with a refusal that it would repeat: the look says nothing then, and need not
/// be made again. Not so where another server sent the log, or where the
/// question stays open ([`pintail_probe::is_an_answer`]): to take that for an
/// answer would let a server pass for good whose log was started over.
fn is_an_answer(error: &CdcError) -> bool {
    matches!(error, CdcError::Mysql(error) if pintail_probe::is_an_answer(error))
}

/// Whether a server whose log was started over has numbered transactions that
/// were `applied` a second time: it has them, and not from `elsewhere`, where
/// they are purged or came from its own source.
pub(crate) fn has_given_out_again(
    applied: &MysqlGtidSet,
    executed: &MysqlGtidSet,
    elsewhere: &MysqlGtidSet,
) -> bool {
    let here = applied.minus(&applied.minus(executed));
    !here.minus(elsewhere).is_empty()
}

/// What a server can be asked of its log.
pub(crate) trait Tells {
    async fn opens(&mut self, file: &str, position: u64) -> Result<Opened, CdcError>;
    /// Its files, or none where the account may not ask for them.
    async fn files(&mut self) -> Result<Vec<(String, u64)>, CdcError>;
    async fn purged(&mut self) -> Result<MysqlGtidSet, CdcError>;
    async fn executed(&mut self) -> Result<MysqlGtidSet, CdcError>;
    /// What it got from another server's log.
    async fn received(&mut self) -> Result<MysqlGtidSet, CdcError>;
}

struct Asked<'a> {
    connection: &'a mut Conn,
    server: &'a SourceServer,
}

impl<'a> Asked<'a> {
    fn new(connection: &'a mut Conn, server: &'a SourceServer) -> Self {
        Self { connection, server }
    }
}

impl Tells for Asked<'_> {
    async fn opens(&mut self, file: &str, position: u64) -> Result<Opened, CdcError> {
        open_log(self.connection, self.server, file, position).await
    }

    async fn files(&mut self) -> Result<Vec<(String, u64)>, CdcError> {
        match log_files(self.connection).await {
            Err(error) if is_an_answer(&error) => Ok(Vec::new()),
            files => files,
        }
    }

    async fn purged(&mut self) -> Result<MysqlGtidSet, CdcError> {
        purged_by(self.connection).await
    }

    async fn executed(&mut self) -> Result<MysqlGtidSet, CdcError> {
        executed_by(self.connection).await
    }

    async fn received(&mut self) -> Result<MysqlGtidSet, CdcError> {
        Ok(upstream(self.connection)
            .await?
            .received
            .unwrap_or_default())
    }
}

/// A server that sends a stream meanwhile. It is asked on one connection at a
/// time beside that: an account can have a limit that leaves no more.
struct AskedBeside<'a> {
    pool: &'a Pool,
    /// The same server, for the log.
    source: Source,
    server: &'a SourceServer,
}

impl AskedBeside<'_> {
    /// How often it is asked again. A server counts a connection for a moment
    /// after it was closed.
    const TRIES: usize = 5;

    async fn has_no_room(tries: &mut usize, error: &CdcError) -> bool {
        *tries += 1;
        let again = *tries < Self::TRIES && is_a_limit(error);
        if again {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        again
    }

    async fn connect(&self) -> Result<Conn, CdcError> {
        let mut tries = 0;
        loop {
            match pintail_probe::connect(self.pool).await {
                Err(error) => {
                    let error = CdcError::Mysql(error);
                    if !Self::has_no_room(&mut tries, &error).await {
                        return Err(error);
                    }
                }
                Ok(connection) => return Ok(connection),
            }
        }
    }
}

impl Tells for AskedBeside<'_> {
    async fn opens(&mut self, file: &str, position: u64) -> Result<Opened, CdcError> {
        let mut tries = 0;
        loop {
            match opens_in_time(&self.source, self.server, (file, position)).await {
                Err(error) if Self::has_no_room(&mut tries, &error).await => {}
                opened => return opened,
            }
        }
    }

    async fn files(&mut self) -> Result<Vec<(String, u64)>, CdcError> {
        let mut connection = self.connect().await?;
        let files = Asked::new(&mut connection, self.server).files().await;
        connection.disconnect().await?;
        files
    }

    async fn purged(&mut self) -> Result<MysqlGtidSet, CdcError> {
        let mut connection = self.connect().await?;
        let purged = purged_by(&mut connection).await;
        connection.disconnect().await?;
        purged
    }

    async fn executed(&mut self) -> Result<MysqlGtidSet, CdcError> {
        let mut connection = self.connect().await?;
        let executed = executed_by(&mut connection).await;
        connection.disconnect().await?;
        executed
    }

    async fn received(&mut self) -> Result<MysqlGtidSet, CdcError> {
        let mut connection = self.connect().await?;
        let received = Asked::new(&mut connection, self.server).received().await;
        connection.disconnect().await?;
        received
    }
}

/// Why the server called `name` has another history than was read here: its log has
/// the last file that was read by that name, and it was begun at another time, and
/// what was read here it numbers again. `None` in every other case, also where it
/// cannot be asked: a file that is gone or cannot be read says nothing.
///
/// Asked right before tables are emptied and copied from this server. The names of
/// the transactions alone do not tell a server that gives its numbers out again from
/// the one that it was.
pub(crate) async fn another_history(
    server: &mut impl Tells,
    known: &Known,
    name: &str,
) -> Option<String> {
    let applied = known.applied()?;
    let of_it = |head: &&LogHead| head.tells() && head.sent_by.as_deref() == Some(name);
    let placed = known.recorded.as_ref().filter(|at| at.server == name);
    let read = placed.map(|at| LogHead {
        file: at.file.clone(),
        begun: at.begun.0,
        server: at.begun.1,
        sent_by: Some(at.server.clone()),
    });
    // Of a server that was read before the last one, or by an earlier release,
    // the files are known, and not the offset.
    let read = read.or_else(|| known.heads.iter().rfind(of_it).cloned())?;
    // At the offset, where a server says how the file began as well, and has little
    // left to send: from its first byte on it would send all of it, and keep the file
    // from being purged for as long. It can refuse the offset before it has said that.
    let position = placed.map_or(4, |at| at.position);
    let mut opened = server.opens(&read.file, position).await.ok()?;
    if opened.head.is_none() && opened.is_refused_there() && !opened.lacks_the_file() {
        opened = server.opens(&read.file, 4).await.ok()?;
    }
    let opened = opened.head?;
    if !opened.tells() || (opened.begun, opened.server) == (read.begun, read.server) {
        return None;
    }
    let doubted = Doubted::by_itself(read, &opened);
    let another = numbers_again(server, applied, &doubted).await.ok()?;
    another.then_some(doubted.why)
}

/// Whether the server that sends a stream has another history than was read here,
/// where that is `doubted` for the file it opened. It has not where all that was
/// `applied` counts as purged, as a log is started over without losing its history.
pub(crate) async fn numbers_again(
    server: &mut impl Tells,
    applied: &MysqlGtidSet,
    doubted: &Doubted,
) -> Result<bool, CdcError> {
    let last = &doubted.last;
    // This look is one more than the stream needs, so nothing but what it finds
    // stops it: a file that was purged, removed, or is not shown is no reason.
    if doubted.further {
        let head = match server.opens(&last.file, 4).await {
            Ok(opened) => opened.head,
            Err(CdcError::Mysql(MysqlError::Server(_)) | CdcError::SplitSource { .. }) => None,
            Err(error) => return Err(error),
        };
        if head.is_none_or(|head| !head.tells() || head.is(last)) {
            return Ok(false);
        }
    }
    let purged = server.purged().await?;
    let executed = server.executed().await?;
    // A server that was restored and made a replica writes what it gets from
    // there to a new log, and that is the history it had.
    let received = server.received().await?;
    if !has_given_out_again(applied, &executed, &purged.and(&received)) {
        return Ok(false);
    }
    if doubted.further || doubted.by_itself {
        return Ok(true);
    }
    // A stream resumes some files back where the files are small. The file is
    // there then, and began when it did: a log that was started over comes to
    // the same name again.
    let files = server.files().await?;
    // An account that may not ask for them is told of none, and that says nothing.
    let is_last = |(file, _): &(String, u64)| file.eq_ignore_ascii_case(&last.file);
    if !files.is_empty() && !files.iter().any(is_last) {
        return Ok(true);
    }
    let opened = server.opens(&last.file, 4).await?;
    // One that cannot be opened says nothing, and the stream comes to it.
    Ok(!opened.is_unreadable() && !opened.head.is_some_and(|head| head.is(last)))
}

/// Whether an account was refused for the connections it has already.
fn is_a_limit(error: &CdcError) -> bool {
    matches!(error, CdcError::Mysql(MysqlError::Server(said)) if matches!(said.code, 1203 | 1226))
}

/// What is `asked` on a connection beside the one that sends the stream, or
/// `None` where there is no room for another. A server counts one for a moment
/// after it was closed.
pub(crate) async fn where_there_is_room<T>(
    asked: impl AsyncFn() -> Result<T, CdcError>,
) -> Result<Option<T>, CdcError> {
    const TRIES: usize = 5;
    const TOO_MANY: u16 = 1040;
    for left in (0..TRIES).rev() {
        match asked().await {
            Err(error)
                if is_a_limit(&error)
                    || matches!(&error, CdcError::Mysql(MysqlError::Server(said)) if said.code == TOO_MANY) =>
            {
                if left > 0 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
            answer => return answer.map(Some),
        }
    }
    Ok(None)
}

/// Whether the log of a server takes back what it was `doubted` for: the
/// places that were read in it open, and each file began when it did. That is
/// so where another server answered at the address for a while, by the same
/// name, or where the doubt was a mistake.
///
/// A file that is gone takes nothing back, whatever counts as purged by now: a
/// server that was reset purges as others do, and one can be rebuilt from a
/// backup of another that was. Nor does a look that fails.
pub(crate) async fn takes_it_back(server: &mut impl Tells, doubted: &DoubtedServer) -> bool {
    !doubted.for_good && is_as_it_was(server, &doubted.read).await
}

/// Whether the log has the places that were `read`.
async fn is_as_it_was(server: &mut impl Tells, read: &[PlaceRead]) -> bool {
    for place in read {
        let Ok(opened) = server.opens(&place.file, place.position).await else {
            return false;
        };
        if opened.lacks_the_file() && !place.needed {
            continue;
        }
        let head = opened.head.as_ref().filter(|head| head.tells());
        let begun = head.map(|head| (head.begun, head.server));
        if begun.is_none() || begun != place.begun || opened.is_refused_there() {
            return false;
        }
    }
    read.iter().any(|place| place.needed)
}

/// Keeps the file `head` that a stream has opened and was `doubted` for, once
/// nothing came of that.
pub(crate) fn is_known_by(
    metadata: &MetaStore,
    database_id: &str,
    doubted: &Doubted,
    head: LogHead,
) -> Result<(), CdcError> {
    if doubted.further {
        log_opened_by_name(metadata, database_id, head, false)?;
        Ok(())
    } else {
        log_renumbered(metadata, database_id, head)
    }
}

/// The transactions that are in no log file of the server any more.
pub(crate) async fn purged_by(connection: &mut Conn) -> Result<MysqlGtidSet, CdcError> {
    let purged = connection
        .query_first::<String, _>("SELECT @@GLOBAL.gtid_purged")
        .await?;
    MysqlGtidSet::parse(&purged.unwrap_or_default())
}

/// [`numbers_again`], of the server that sends a stream.
///
/// # Errors
///
/// Returns an error when the server cannot be asked, or another one answers.
pub(crate) async fn is_another_history(
    pool: &Pool,
    server: (Option<&str>, Option<&str>),
    applied: &MysqlGtidSet,
    doubted: &Doubted,
) -> Result<bool, CdcError> {
    let mut connection = pintail_probe::connect(pool).await?;
    let answers = server_identity(&mut connection).await;
    if (answers.called.as_deref(), answers.name.as_deref()) != server {
        return Err(CdcError::Mysql(
            std::io::Error::other("another server answered than sends the log").into(),
        ));
    }
    let source = bound(connection.opts(), answers.called.clone());
    connection.disconnect().await?;
    let mut asked = AskedBeside {
        pool,
        source,
        server: &answers,
    };
    numbers_again(&mut asked, applied, doubted).await
}

/// A source that has passed the guard: every connection of its pool is one to
/// the server that did. Only [`admit`] makes one, and a stream that has opened
/// its log there.
#[derive(Debug)]
pub struct Source {
    opts: Opts,
    pool: Pool,
    server: Option<String>,
}

impl Source {
    /// Connections to the server that passed, and to no other.
    #[must_use]
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// What it calls itself.
    #[must_use]
    pub fn server(&self) -> Option<&str> {
        self.server.as_deref()
    }

    /// The same, for a connection that outlives the others: a pool does not
    /// close before all it gave out are back.
    pub(crate) fn again(&self) -> Self {
        bound(&self.opts, self.server.clone())
    }

    /// A connection of no pool, to read a log on. Where a time limit cuts that
    /// off, an answer can still be on its way: a pool takes the connection for a
    /// clean one, and whoever is next reads that as its own.
    pub(crate) async fn connection_for_a_log(&self) -> Result<Conn, mysql_async::Error> {
        pintail_probe::reaching(|| Conn::new(bound_to(&self.opts, self.server.as_deref()))).await
    }

    /// A connection to the same server whose session is as it comes, without
    /// what every other one is set up with.
    ///
    /// # Errors
    ///
    /// Returns an error when there is none.
    pub async fn plain_connection(&self) -> Result<Conn, mysql_async::Error> {
        let only = self.server.iter().map(|name| only_on(name));
        let opts = OptsBuilder::from_opts(self.opts.clone()).setup(only.collect::<Vec<_>>());
        let opts = Opts::from(opts);
        pintail_probe::reaching(|| Conn::new(opts.clone())).await
    }

    /// Closes the connections.
    ///
    /// # Errors
    ///
    /// Returns an error when the server cannot be told.
    pub async fn disconnect(self) -> Result<(), mysql_async::Error> {
        self.pool.disconnect().await
    }
}

/// What [`admit`] answers.
#[derive(Debug)]
pub enum Admission {
    /// It may be read, and what it says be acted on.
    Passes(Source),
    /// It may not, for the reason stored with the database.
    Stands(Box<SourceWait>),
}

/// Asks whether the tables of `database_id` may be read from the server that
/// `pool` leads to, and what it says of them be acted on. `confirmed` is what
/// an operator called the server that is the right one, whatever is known.
/// `connections` is how many the job reads through at once.
///
/// # Errors
///
/// Returns [`CdcError::NotConfirmed`] when another server answers than was
/// confirmed, and an error when the server or the control plane cannot be
/// read.
pub async fn admit(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    database: &str,
    confirmed: Option<&str>,
    (connections, copies): (usize, bool),
) -> Result<Admission, CdcError> {
    // No handle of the control plane is held while the server is asked.
    let mut known = Known::of(&MetaStore::open(metadata_path)?, database_id)?;
    let mut connection = pintail_probe::connect(pool).await?;
    let (mut said, mut answer) =
        ask(&mut connection, &known, database, Purpose::Tables, copies).await?;
    // Behind a balancer the next connection may lead to a server that is
    // known. The one in question is noted, and keeps nobody from polling that.
    let mut held = Vec::new();
    while confirmed.is_none()
        && known.polled
        && matches!(answer, Answer::Stands(_))
        && !known.knows(said.name())
        && held.len() < 2
    {
        let metadata = MetaStore::open(metadata_path)?;
        note(&metadata, database_id, &known, &said, &answer)?;
        drop(metadata);
        // Held, or the pool would hand out the same again.
        let next = pool.get_conn().await?;
        held.push(std::mem::replace(&mut connection, next));
        known = Known::of(&MetaStore::open(metadata_path)?, database_id)?;
        (said, answer) = ask(&mut connection, &known, database, Purpose::Tables, copies).await?;
    }
    drop(held);
    if let Some(confirmed) = confirmed {
        if said.server.called.as_deref() != Some(confirmed) {
            return Err(CdcError::NotConfirmed {
                confirmed: confirmed.to_owned(),
                answers: said.name().to_owned(),
            });
        }
        if known.has_tables && said.tables == Some(0) {
            // No word makes an empty database the right one for these tables.
            return Ok(Admission::Stands(Box::new(SourceWait::in_doubt(
                known.wait.as_ref(),
                said.name(),
                known.read_from(),
                Doubt::NoTables,
                &known.at,
                Utc::now(),
            ))));
        }
        let source = bound(connection.opts(), said.server.called);
        drop(connection);
        reach(&source, known.at_once(connections)).await?;
        return Ok(Admission::Passes(source));
    }
    note(
        &MetaStore::open(metadata_path)?,
        database_id,
        &known,
        &said,
        &answer,
    )?;
    Ok(match answer {
        Answer::Stands(wait) => Admission::Stands(wait),
        Answer::Passes { .. } => {
            let source = bound(connection.opts(), said.server.called);
            drop(connection);
            reach(&source, known.at_once(connections)).await?;
            Admission::Passes(source)
        }
    })
}

/// How long a job looks for more connections than the one it begins with.
const REACHES_WITHIN: Duration = Duration::from_secs(10);

/// Has as many `connections` to `source` ready in its pool as a job reads
/// through at once. Behind a balancer some of those it opens lead to another
/// server and are refused, which a copy had better not go through with its
/// tables emptied. One is enough to begin: what a far source or a limit of
/// its connections leaves over is opened, or waited for, when it is needed.
async fn reach(source: &Source, connections: usize) -> Result<(), CdcError> {
    let mut held = vec![pintail_probe::connect(&source.pool).await?];
    // The pool closes what it gets back beyond this.
    let kept = source.opts.pool_opts().constraints().min();
    let more = async {
        while held.len() < connections.min(kept) {
            match pintail_probe::connect(&source.pool).await {
                Ok(connection) => held.push(connection),
                Err(_) => break,
            }
        }
    };
    let _ = tokio::time::timeout(REACHES_WITHIN, more).await;
    Ok(())
}

/// A pool to the address of `opts` whose every connection fails unless the
/// server called `server` answers it. An address can lead to more than one:
/// [`pintail_probe::connect`] asks it again then.
pub(crate) fn bound(opts: &Opts, server: Option<String>) -> Source {
    Source {
        opts: opts.clone(),
        pool: Pool::new(bound_to(opts, server.as_deref())),
        server,
    }
}

/// The options of a connection to `server` alone.
fn bound_to(opts: &Opts, server: Option<&str>) -> Opts {
    let Some(name) = server else {
        return opts.clone();
    };
    let mut setup = opts.setup().to_vec();
    // Run last to first.
    setup.insert(0, only_on(name));
    OptsBuilder::from_opts(opts.clone()).setup(setup).into()
}

/// A statement that fails on any server but the one called `name`: a
/// subquery of two rows is an error where it is evaluated, and only there.
fn only_on(name: &str) -> String {
    let this = if name.contains('/') {
        "CONCAT(@@hostname, ':', @@port, '/', @@server_id)"
    } else {
        "@@server_uuid"
    };
    let name = name.replace('\\', "\\\\").replace('\'', "''");
    format!("SELECT IF({this} = '{name}', 1, (SELECT 1 UNION SELECT 2))")
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    const B: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";

    fn known(server: Option<&str>, place: Place) -> Known {
        let reached = match &place {
            Place::Log { file, position } => Some((file.clone(), *position)),
            _ => None,
        };
        Known {
            server: server.map(str::to_owned),
            copied_from: None,
            place,
            also: Vec::new(),
            seen: None,
            any_host: None,
            polled: false,
            begun: None,
            begun_once: None,
            reached,
            heads: Vec::new(),
            recorded: None,
            at: "here".to_owned(),
            without_effect: None,
            wait: None,
            doubted: Vec::new(),
            streamed: true,
            has_tables: true,
        }
    }

    /// A later file than any that was read is one more of the same log, and one
    /// of a log that was started over is all that is known of that.
    #[test]
    fn a_log_that_was_started_over_is_known_by_its_new_files_alone() {
        let head = |number: u32| LogHead {
            file: format!("bin.{number:06}"),
            begun: 100 + number,
            server: 1,
            sent_by: Some(A.to_owned()),
        };
        for (further, kept) in [(true, vec![1, 3]), (false, vec![3])] {
            let directory = tempfile::tempdir().expect("directory");
            let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
            // Read twice, it is certain that the server says the same.
            for _ in 0..2 {
                let said = log_opened_by_name(&metadata, "db-1", head(1), true).expect("read");
                assert_eq!(said, None);
            }
            let doubted = log_opened_by_name(&metadata, "db-1", head(3), true).expect("read");
            let mut doubted = doubted.expect("a doubt");
            assert!(doubted.further);
            doubted.further = further;
            is_known_by(&metadata, "db-1", &doubted, head(3)).expect("known");
            let said = log_opened_by_name(&metadata, "db-1", head(3), true).expect("read");
            assert_eq!(said, None);
            let read = heads_read(&metadata, "db-1").expect("the heads");
            let kept = kept.into_iter().map(head).collect::<Vec<_>>();
            assert_eq!(read, kept, "{further}");
        }
    }

    fn after(applied: &str) -> Place {
        Place::Transactions(MysqlGtidSet::parse(applied).expect("a set"))
    }

    fn said(server: &str, executed: &str) -> Said {
        Said {
            server: SourceServer {
                name: Some(server.to_owned()),
                called: Some(server.to_owned()),
                ..SourceServer::default()
            },
            executed: Some(MysqlGtidSet::parse(executed).expect("a set")),
            tables: Some(3),
            ..Said::default()
        }
    }

    /// `passes`, `waits`, or the kind of doubt.
    fn answer(known: &mut Known, said: &Said, purpose: Purpose, seconds: i64) -> &'static str {
        let now = DateTime::<Utc>::from_timestamp(1_000_000 + seconds, 0).expect("a time");
        match decide(known, said, purpose, now) {
            Answer::Passes { .. } => "passes",
            Answer::Stands(wait) => {
                let kind = match &wait.doubt {
                    None => "waits",
                    Some(Doubt::AnotherServer(_)) => "another",
                    Some(Doubt::StartedOver(_)) => "started over",
                    Some(Doubt::Lost) => "lost",
                    Some(Doubt::NoTables) => "no tables",
                };
                known.wait = Some(*wait);
                kind
            }
        }
    }

    /// A look that failed for a moment is made again by the next cycle. One
    /// that was refused is not, or an ordinary source would stand still.
    #[test]
    fn only_a_refusal_that_stands_answers_a_look_at_the_log() {
        let server = |code| {
            CdcError::Mysql(MysqlError::Server(mysql_async::ServerError {
                code,
                message: "server said so".to_owned(),
                state: "HY000".to_owned(),
            }))
        };
        // Too many connections, going down, killed, not reached.
        for code in [
            1040, 1053, 1077, 1079, 1080, 1152, 1159, 1927, 3169, 1242, 1317,
        ] {
            assert!(!is_an_answer(&server(code)), "{code}");
        }
        assert!(!is_an_answer(&CdcError::SplitSource {
            answers: 1,
            sends: 2
        }));
        let late = std::io::Error::from(std::io::ErrorKind::TimedOut);
        assert!(!is_an_answer(&CdcError::Mysql(late.into())));
        // No right to read the log, the account's own limits, a server that
        // sends no log at all.
        for code in [1045, 1203, 1226, 1227, 1236, 1381] {
            assert!(is_an_answer(&server(code)), "{code}");
        }
    }

    #[test]
    fn a_server_with_all_of_it_passes_whatever_it_is_called() {
        for purpose in [Purpose::Stream, Purpose::Tables] {
            let mut mirror = known(Some(A), after(&format!("{A}:1-100")));
            let own = format!("{A}:1-100,{B}:1-9");
            assert_eq!(answer(&mut mirror, &said(B, &own), purpose, 0), "passes");
            let more = format!("{A}:1-130");
            assert_eq!(answer(&mut mirror, &said(A, &more), purpose, 0), "passes");
            // From before 0.1.9: the names of the transactions are enough.
            let mut older = known(None, after(&format!("{A}:1-100")));
            assert_eq!(answer(&mut older, &said(A, &more), purpose, 0), "passes");
        }
    }

    #[test]
    fn numbers_that_come_back_are_no_progress() {
        let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
        for (at, last) in [(0, 900), (5, 950), (10, 999), (15, 1000), (20, 1200)] {
            let now = said(A, &format!("{A}:1-{last}"));
            for purpose in [Purpose::Stream, Purpose::Tables] {
                assert_eq!(answer(&mut mirror, &now, purpose, at), "started over");
            }
        }
        // Its position was taken away, or an operator saved the address anew.
        mirror.wait = None;
        let now = said(A, &format!("{A}:1-1200"));
        assert_eq!(answer(&mut mirror, &now, Purpose::Stream, 30), "passes");
        // Nor are they where it is a replica and did not get them from there.
        let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
        for (at, last) in [(0, 900), (5, 950), (10, 1000), (15, 1200)] {
            let mut now = said(A, &format!("{A}:1-{last}"));
            now.upstream = replica_that_got("");
            let expected = if at == 0 { "waits" } else { "started over" };
            assert_eq!(answer(&mut mirror, &now, Purpose::Stream, at), expected);
        }
        // A replica that never numbered them waits for them, and gets them.
        let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
        let late = |last: u32| said(B, &format!("{A}:1-{last}"));
        assert_eq!(answer(&mut mirror, &late(900), Purpose::Stream, 0), "waits");
        assert_eq!(
            answer(&mut mirror, &late(950), Purpose::Stream, 50),
            "waits"
        );
        assert_eq!(
            answer(&mut mirror, &late(1000), Purpose::Stream, 99),
            "passes"
        );
        // The commit hangs, and the log or the server itself says so: a wait
        // without an end, that ends with the commit.
        // (only the log counts where the server does not say what it holds)
        for (log, owned) in [(Some(true), ""), (None, "1000"), (Some(true), "1000")] {
            let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
            let mut late = said(A, &format!("{A}:1-999"));
            late.log = log;
            if !owned.is_empty() {
                late.owned = Some(MysqlGtidSet::parse(&format!("{A}:{owned}")).expect("a set"));
            }
            for at in [0, 60, 7200] {
                for purpose in [Purpose::Stream, Purpose::Tables] {
                    assert_eq!(answer(&mut mirror, &late, purpose, at), "waits");
                }
            }
            let done = said(A, &format!("{A}:1-1000"));
            assert_eq!(answer(&mut mirror, &done, Purpose::Stream, 9000), "passes");
        }
        // In the log, and nobody commits it: a data directory that was
        // restored beside the log files it had. It has lost them, also when
        // the numbers are there again.
        let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
        for last in [999, 1000] {
            let mut now = said(A, &format!("{A}:1-{last}"));
            now.log = Some(true);
            now.owned = Some(MysqlGtidSet::default());
            assert_eq!(
                answer(&mut mirror, &now, Purpose::Stream, 0),
                "started over"
            );
        }
        // A log that was started over, or is shorter, says what it is, though
        // the number is given out again in this very moment.
        let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
        let mut again = said(A, &format!("{A}:1-999"));
        again.log = Some(false);
        again.owned = Some(MysqlGtidSet::parse(&format!("{A}:1000")).expect("a set"));
        for acknowledging in [false, true] {
            again.acknowledging = acknowledging;
            assert_eq!(
                answer(&mut mirror, &again, Purpose::Stream, 0),
                "started over"
            );
        }
        // Held back for a replica's acknowledgement, they are only late.
        let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
        let mut held = said(A, &format!("{A}:1-999"));
        held.acknowledging = true;
        assert_eq!(answer(&mut mirror, &held, Purpose::Stream, 0), "waits");
    }

    #[test]
    fn numbers_that_were_late_are_looked_for_in_the_log_when_they_arrive() {
        // It was only late, crashed, lost the end of its log and gave the
        // number to another before it was asked again; and the same between
        // two looks at it.
        for (log, owned) in [(Some(true), ""), (None, "1000")] {
            let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
            let mut late = said(A, &format!("{A}:1-999"));
            late.log = log;
            if !owned.is_empty() {
                late.owned = Some(MysqlGtidSet::parse(&format!("{A}:{owned}")).expect("a set"));
            }
            assert_eq!(answer(&mut mirror, &late, Purpose::Stream, 0), "waits");
            let mut lost = said(A, &format!("{A}:1-1000"));
            lost.log = Some(false);
            for at in [5, 10] {
                assert_eq!(
                    answer(&mut mirror, &lost, Purpose::Stream, at),
                    "started over"
                );
            }
            // The log cannot be asked any more: that takes no doubt back.
            lost.log = None;
            assert_eq!(
                answer(&mut mirror, &lost, Purpose::Stream, 15),
                "started over"
            );
        }
        for (log, expected) in [
            (Some(true), "passes"),
            (None, "passes"),
            (Some(false), "started over"),
        ] {
            let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
            let mut now = said(A, &format!("{A}:1-1000"));
            now.lacked = MysqlGtidSet::parse(&format!("{A}:999-1000")).expect("a set");
            now.log = log;
            assert_eq!(answer(&mut mirror, &now, Purpose::Stream, 0), expected);
            // It lacks nothing the next time, and that takes nothing back.
            now.lacked = MysqlGtidSet::default();
            for log in [log, None] {
                now.log = log;
                assert_eq!(answer(&mut mirror, &now, Purpose::Stream, 5), expected);
            }
        }
    }

    fn replica_that_got(received: &str) -> Upstream {
        Upstream {
            set_up: true,
            received: Some(MysqlGtidSet::parse(received).expect("a set")),
        }
    }

    #[test]
    fn a_log_that_is_not_shown_says_nothing_against_a_server() {
        let head = |begun| LogHead {
            file: "log.000002".to_owned(),
            begun,
            server: 1,
            sent_by: Some(A.to_owned()),
        };
        let opened = |begun: Option<u32>, refused: Option<&str>| Opened {
            head: begun.map(head),
            refused: refused.map(str::to_owned),
        };
        let longer = "Client requested source to start replication from position > file size";
        let gone = "Could not find first log file name in binary log index file";
        for (opened, expected) in [
            (opened(Some(7), None), Some(true)),
            (opened(Some(8), None), Some(false)),
            (opened(None, Some(longer)), Some(false)),
            (opened(None, Some(gone)), None),
            (opened(None, Some("Could not open log file")), None),
            (opened(Some(7), Some("log event entry exceeded")), None),
            (opened(None, None), None),
        ] {
            assert_eq!(speaks_for(&head(7), &opened), expected, "{opened:?}");
        }
    }

    #[test]
    fn a_former_primary_gets_its_own_back_from_the_one_that_replaced_it() {
        let at = |last: u32, received: Option<&str>| {
            let mut now = said(A, &format!("{A}:1-{last}"));
            if let Some(received) = received {
                now.upstream = replica_that_got(received);
            }
            now
        };
        let got = format!("{A}:901-1000,{B}:1-9");
        for purpose in [Purpose::Stream, Purpose::Tables] {
            let mut mirror = known(Some(A), after(&format!("{A}:1-1000")));
            // Restored, and not a replica yet.
            assert_eq!(
                answer(&mut mirror, &at(900, None), purpose, 0),
                "started over"
            );
            let looks = [(10, 900, "waits"), (20, 960, "waits")];
            for (seconds, last, expected) in looks {
                let now = at(last, Some(&got));
                assert_eq!(answer(&mut mirror, &now, purpose, seconds), expected);
                // Another server behind the address says nothing of these.
                let late = said(B, &format!("{A}:1-999"));
                assert_eq!(answer(&mut mirror, &late, purpose, seconds + 1), "waits");
            }
            assert_eq!(
                answer(&mut mirror, &at(1000, Some(&got)), purpose, 30),
                "passes"
            );
            // The log told that it was started over: only the log takes that back.
            let doubt = Doubt::StartedOver("its log went back".to_owned());
            let mut wait = SourceWait::in_doubt(None, A, None, doubt, "here", Utc::now());
            wait.by_log = true;
            mirror.doubted.extend(mirror.doubted_as(&wait));
            for seconds in [40, 60] {
                let now = at(1000, Some(&got));
                assert_eq!(answer(&mut mirror, &now, purpose, seconds), "started over");
                // Nor does another server that answers in between.
                let late = said(B, &format!("{A}:1-999"));
                assert_eq!(answer(&mut mirror, &late, purpose, seconds + 1), "waits");
            }
            let mut now = at(1000, Some(&got));
            now.taken_back = true;
            assert_eq!(answer(&mut mirror, &now, purpose, 70), "passes");
        }
    }

    #[test]
    fn a_reset_server_is_not_called_another_one() {
        let mut mirror = known(Some(A), after(&format!("{A}:1-100")));
        let reset = said(A, "");
        assert_eq!(
            answer(&mut mirror, &reset, Purpose::Stream, 0),
            "started over"
        );
        let text = mirror.wait.clone().expect("a wait").to_string();
        assert!(!text.contains("different server"), "{text}");
        assert!(!text.contains("wrong server"), "{text}");
        let mut mirror = known(Some(A), after(&format!("{A}:1-100")));
        let other = said(B, &format!("{B}:1-100"));
        assert_eq!(answer(&mut mirror, &other, Purpose::Stream, 0), "another");
    }

    #[test]
    fn a_log_that_cannot_be_this_one_leads_to_a_question() {
        let place = || Place::Log {
            file: "bin.000007".to_owned(),
            position: 500,
        };
        let (here, moved) = ("one:3306/7", "two:3306/7");
        let with = |server: &str, logs: &[(&str, u64)]| Said {
            logs: logs
                .iter()
                .map(|(name, size)| ((*name).to_owned(), *size))
                .collect(),
            ..said(server, "")
        };
        let ask = |before: Option<&str>, said: &Said| {
            answer(&mut known(before, place()), said, Purpose::Tables, 0)
        };
        let kept = [("bin.000006", 900), ("bin.000007", 500)];
        let purged = [("bin.000008", 900)];
        let shorter = [("bin.000007", 499)];
        let anew = [("bin.000001", 900)];
        assert_eq!(ask(Some(here), &with(here, &kept)), "passes");
        assert_eq!(ask(Some(here), &with(here, &purged)), "passes");
        assert_eq!(ask(Some(here), &with(here, &shorter)), "started over");
        assert_eq!(ask(Some(here), &with(here, &anew)), "started over");
        // It runs elsewhere now, or another has that name: only its log can
        // say whether it is the same, and it has to be asked.
        assert_eq!(ask(Some(here), &with(moved, &kept)), "another");
        assert_eq!(ask(Some(here), &with(moved, &purged)), "another");
        assert_eq!(ask(Some(A), &with(B, &kept)), "another");
        // Of a release that kept no name, the first server is the one, unless
        // its log says otherwise.
        assert_eq!(ask(None, &with(here, &kept)), "passes");
        assert_eq!(ask(None, &with(here, &anew)), "another");
    }

    #[test]
    fn the_beginning_of_the_log_tells_two_servers_apart() {
        let head = |begun, server| LogHead {
            file: "bin.000007".to_owned(),
            begun,
            server,
            sent_by: Some(format!("server_id={server}")),
        };
        let ask = |called: &str, purpose, begun: Option<LogHead>, opened: Opened| {
            let place = Place::Log {
                file: "bin.000007".to_owned(),
                position: 500,
            };
            let mut mirror = known(Some("one:3306/7"), place);
            mirror.begun = begun;
            let mut server = said(called, "");
            server.logs = vec![("bin.000007".to_owned(), 900)];
            server.opened = Some(opened);
            answer(&mut mirror, &server, purpose, 0)
        };
        let opened = |head: Option<LogHead>, refused: Option<&str>| Opened {
            head,
            refused: refused.map(str::to_owned),
        };
        let (same, other) = (|| Some(head(100, 7)), || Some(head(200, 7)));
        for name in ["one:3306/7", "two:3306/7"] {
            let ask = |begun, log| ask(name, Purpose::Tables, begun, log);
            assert_eq!(ask(same(), opened(same(), None)), "passes", "{name}");
            assert_eq!(ask(same(), opened(other(), None)), "another", "{name}");
            assert_eq!(ask(same(), opened(None, Some("no"))), "another", "{name}");
            assert_eq!(ask(None, opened(same(), Some("no"))), "another", "{name}");
            // The file of the one, damaged where the mirror stands.
            assert_eq!(ask(same(), opened(same(), Some("no"))), "passes", "{name}");
        }
        let unknown = opened(same(), None);
        assert_eq!(
            ask("two:3306/7", Purpose::Tables, None, unknown.clone()),
            "another"
        );
        assert_eq!(
            ask("one:3306/7", Purpose::Tables, None, unknown.clone()),
            "passes"
        );
        // A stream looks for itself, where there is something to compare.
        assert_eq!(
            ask("two:3306/7", Purpose::Stream, same(), unknown.clone()),
            "passes"
        );
        assert_eq!(ask("two:3306/7", Purpose::Stream, None, unknown), "another");
    }

    #[test]
    fn what_the_log_told_holds_until_the_log_takes_it_back() {
        let mut mirror = known(
            Some("one:3306/7"),
            Place::Log {
                file: "bin.000007".to_owned(),
                position: 500,
            },
        );
        let mut same = said("one:3306/7", "");
        same.logs = vec![("bin.000007".to_owned(), 900)];
        let mut wait = SourceWait::in_doubt(
            None,
            "one:3306/7",
            None,
            Doubt::AnotherServer("its log was begun at another time".to_owned()),
            "here",
            Utc::now(),
        );
        wait.by_log = true;
        mirror.doubted.extend(mirror.doubted_as(&wait));
        for purpose in [Purpose::Tables, Purpose::Stream] {
            assert_eq!(answer(&mut mirror, &same, purpose, 0), "another");
            // Purged past the place, it looks as an ordinary one does.
            let mut purged = same.clone();
            purged.logs = vec![("bin.000009".to_owned(), 900)];
            assert_eq!(answer(&mut mirror, &purged, purpose, 1), "another");
        }
        same.taken_back = true;
        assert_eq!(answer(&mut mirror, &same, Purpose::Stream, 2), "passes");
    }

    /// A list of log files that cannot be this one's is told by the log as well.
    #[test]
    fn a_doubt_from_the_list_of_files_is_kept() {
        let place = || Place::Log {
            file: "bin.000007".to_owned(),
            position: 500,
        };
        for (before, name, kept) in [
            (Some("one:3306/7"), "one:3306/7", true),
            (None, "one:3306/7", true),
            // By its name alone it is another one, and stays that.
            (Some("two:3306/8"), "one:3306/7", false),
        ] {
            let mut now = said(name, "");
            now.logs = vec![("bin.000001".to_owned(), 900)];
            for purpose in [Purpose::Tables, Purpose::Stream] {
                let mirror = known(before, place());
                let Answer::Stands(wait) = decide(&mirror, &now, purpose, Utc::now()) else {
                    panic!("it passes");
                };
                assert_eq!(wait.by_log, kept, "{before:?}");
                let doubted = mirror.doubted_as(&wait).expect("a doubt");
                assert_eq!(doubted.read[0].position, 500);
            }
        }
    }

    /// A replica has numbered nothing itself. It is reset, and gets from its
    /// source, which was reset as well, other transactions of the same numbers.
    #[test]
    fn a_reset_replica_is_asked_about_and_takes_nothing_back() {
        struct Reset {
            executed: String,
            received: String,
        }
        #[allow(clippy::unused_async_trait_impl)] // it answers at once
        impl Tells for Reset {
            async fn opens(&mut self, file: &str, _: u64) -> Result<Opened, CdcError> {
                let there = file == "bin.000005";
                let gone = "Could not find first log file name in the index";
                Ok(Opened {
                    head: there.then(|| LogHead {
                        file: file.to_owned(),
                        begun: 90,
                        server: 7,
                        sent_by: None,
                    }),
                    refused: (!there).then(|| gone.to_owned()),
                })
            }
            async fn files(&mut self) -> Result<Vec<(String, u64)>, CdcError> {
                Ok(vec![("bin.000005".to_owned(), 900)])
            }
            async fn purged(&mut self) -> Result<MysqlGtidSet, CdcError> {
                Ok(MysqlGtidSet::default())
            }
            async fn executed(&mut self) -> Result<MysqlGtidSet, CdcError> {
                MysqlGtidSet::parse(&self.executed)
            }
            async fn received(&mut self) -> Result<MysqlGtidSet, CdcError> {
                MysqlGtidSet::parse(&self.received)
            }
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let mut mirror = known(Some(B), after(&format!("{A}:1-100")));
        mirror.recorded = Some(LogPlace {
            server: B.to_owned(),
            file: "bin.000005".to_owned(),
            position: 900,
            begun: (50, 7),
        });
        let mut replica = Reset {
            executed: format!("{A}:1-150"),
            received: String::new(),
        };
        let another = runtime.block_on(another_history(&mut replica, &mirror, B));
        let why = another.expect("another history");
        let doubted = DoubtedServer {
            server: B.to_owned(),
            why,
            another: false,
            for_good: false,
            since: Utc::now().to_rfc3339(),
            read: vec![PlaceRead {
                file: "bin.000005".to_owned(),
                position: 900,
                begun: Some((50, 7)),
                needed: true,
            }],
        };
        // Nor when it was reset a moment ago, and has got nothing yet, or says
        // that it got all of it from its source, which gives them out again.
        let again = format!("{A}:1-150");
        for (executed, received) in [(&again, ""), (&String::new(), ""), (&again, &*again)] {
            let mut replica = Reset {
                executed: executed.clone(),
                received: received.to_owned(),
            };
            let back = runtime.block_on(takes_it_back(&mut replica, &doubted));
            assert!(!back, "{executed} {received}");
        }
    }

    /// From its first byte on a server sends all of a file, and keeps it from being
    /// purged for as long. Before a copy it is opened where the mirror stood.
    #[test]
    fn the_file_of_the_place_is_opened_at_the_offset() {
        struct Log {
            asked: Vec<u64>,
            end: u64,
        }
        #[allow(clippy::unused_async_trait_impl)] // it answers at once
        impl Tells for Log {
            async fn opens(&mut self, file: &str, position: u64) -> Result<Opened, CdcError> {
                self.asked.push(position);
                let is_there = position <= self.end;
                Ok(Opened {
                    head: is_there.then(|| LogHead {
                        file: file.to_owned(),
                        begun: 60,
                        server: 7,
                        sent_by: None,
                    }),
                    refused: (!is_there).then(|| match self.end {
                        0 => "Could not find first log file name in the index".to_owned(),
                        _ => "position > file size".to_owned(),
                    }),
                })
            }
            async fn files(&mut self) -> Result<Vec<(String, u64)>, CdcError> {
                Ok(Vec::new())
            }
            async fn purged(&mut self) -> Result<MysqlGtidSet, CdcError> {
                Ok(MysqlGtidSet::default())
            }
            async fn executed(&mut self) -> Result<MysqlGtidSet, CdcError> {
                MysqlGtidSet::parse(&format!("{B}:1-100"))
            }
            async fn received(&mut self) -> Result<MysqlGtidSet, CdcError> {
                self.purged().await
            }
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let mut mirror = known(Some(B), after(&format!("{B}:1-100")));
        // The file is gone, the same, another one that is long enough, and one that is
        // not.
        for (begun, end, asked, asks) in [
            (50, 0, vec![900], false),
            (60, 5000, vec![900], false),
            (50, 5000, vec![900], true),
            (50, 400, vec![900, 4], true),
        ] {
            mirror.recorded = Some(LogPlace {
                server: B.to_owned(),
                file: "bin.000005".to_owned(),
                position: 900,
                begun: (begun, 7),
            });
            let mut log = Log {
                asked: Vec::new(),
                end,
            };
            let another = runtime.block_on(another_history(&mut log, &mirror, B));
            assert_eq!(
                (another.is_some(), log.asked),
                (asks, asked),
                "{begun} {end}"
            );
        }
    }

    /// What takes a doubt back is that the places are there as they were, and not
    /// what the server counts as purged.
    #[test]
    #[allow(clippy::too_many_lines)] // a log, and what it is asked
    fn a_doubt_is_taken_back_by_the_log_alone() {
        struct Log {
            files: Vec<(String, u32, u64)>,
            purged: String,
        }
        #[allow(clippy::unused_async_trait_impl)] // it answers at once
        impl Tells for Log {
            async fn opens(&mut self, file: &str, position: u64) -> Result<Opened, CdcError> {
                let there = self.files.iter().find(|(name, ..)| name == file);
                let refused = match there {
                    None => Some("Could not find first log file name in the index"),
                    Some((_, _, end)) if position > *end => Some("position > file size"),
                    Some(_) => None,
                };
                Ok(Opened {
                    head: there.map(|(name, begun, _)| LogHead {
                        file: name.clone(),
                        begun: *begun,
                        server: 7,
                        sent_by: None,
                    }),
                    refused: refused.map(str::to_owned),
                })
            }
            async fn files(&mut self) -> Result<Vec<(String, u64)>, CdcError> {
                let files = self.files.iter();
                Ok(files.map(|(name, _, end)| (name.clone(), *end)).collect())
            }
            async fn purged(&mut self) -> Result<MysqlGtidSet, CdcError> {
                MysqlGtidSet::parse(&self.purged)
            }
            async fn executed(&mut self) -> Result<MysqlGtidSet, CdcError> {
                self.purged().await
            }
            async fn received(&mut self) -> Result<MysqlGtidSet, CdcError> {
                Ok(MysqlGtidSet::default())
            }
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let all = format!("{A}:1-100");
        let read = |file: &str, position, begun, needed| PlaceRead {
            file: file.to_owned(),
            position,
            begun,
            needed,
        };
        let places = vec![
            read("bin.000007", 500, Some((70, 7)), true),
            read("bin.000006", 4, Some((60, 7)), false),
        ];
        let of = |files: &[(u32, u32, u64)], purged: &str| Log {
            files: files
                .iter()
                .map(|(number, begun, end)| (format!("bin.{number:06}"), *begun, *end))
                .collect(),
            purged: purged.to_owned(),
        };
        let undated = vec![read("bin.000007", 500, None, true)];
        // What was read, whether for good, and the log.
        for (case, read, for_good, mut log, expected) in [
            (
                "as it was",
                &places,
                false,
                of(&[(6, 60, 900), (7, 70, 900)], ""),
                true,
            ),
            (
                "the first purged",
                &places,
                false,
                of(&[(7, 70, 900)], ""),
                true,
            ),
            (
                "the last purged",
                &places,
                false,
                of(&[(8, 80, 900)], &all),
                false,
            ),
            (
                "begun again",
                &places,
                false,
                of(&[(7, 71, 900)], ""),
                false,
            ),
            ("shorter", &places, false, of(&[(7, 70, 400)], ""), false),
            ("for good", &places, true, of(&[(7, 70, 900)], ""), false),
            ("put back", &places, false, of(&[(1, 90, 900)], &all), false),
            (
                "not put back",
                &places,
                false,
                of(&[(1, 90, 900)], ""),
                false,
            ),
            (
                "put back or not",
                &places,
                false,
                of(&[(2, 90, 900)], &all),
                false,
            ),
            ("by offset", &places, false, of(&[(7, 70, 900)], ""), true),
            (
                "by offset, purged",
                &places,
                false,
                of(&[(9, 90, 900)], ""),
                false,
            ),
            (
                "by offset, undated",
                &undated,
                false,
                of(&[(7, 70, 900)], ""),
                false,
            ),
        ] {
            let doubted = DoubtedServer {
                server: A.to_owned(),
                why: String::new(),
                another: false,
                for_good,
                since: String::new(),
                read: read.clone(),
            };
            let taken_back = runtime.block_on(takes_it_back(&mut log, &doubted));
            assert_eq!(taken_back, expected, "{case}");
        }
    }

    #[test]
    fn without_a_place_in_a_log_the_name_decides() {
        for purpose in [Purpose::Stream, Purpose::Tables] {
            let ask = |before: Option<&str>, now: &str| {
                answer(
                    &mut known(before, Place::Nowhere),
                    &said(now, ""),
                    purpose,
                    0,
                )
            };
            assert_eq!(ask(Some(A), A), "passes");
            assert_eq!(ask(Some(A), B), "another");
            assert_eq!(ask(None, B), "passes", "the first there is");
            let mut probed = known(Some(A), Place::Nowhere);
            probed.has_tables = false;
            assert_eq!(answer(&mut probed, &said(B, ""), purpose, 0), "passes");
        }
    }

    /// A polled database that saw `seen` at one of the servers it knows.
    fn polled(names: &[&str], seen: &str) -> Known {
        let mut mirror = known(names.first().copied(), Place::Nowhere);
        mirror.also = names[1..].iter().map(|name| (*name).to_owned()).collect();
        mirror.seen = (!seen.is_empty()).then(|| MysqlGtidSet::parse(seen).expect("a set"));
        mirror.polled = true;
        mirror
    }

    #[test]
    fn servers_that_are_known_may_lag_behind_each_other() {
        const P: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let mut mirror = polled(&[A, B], &format!("{P}:1-1000,{A}:1-3"));
        for (at, last) in [(0, 1000), (5, 990), (10, 1), (4000, 1000)] {
            let late = said(B, &format!("{P}:1-{last}"));
            assert_eq!(answer(&mut mirror, &late, Purpose::Tables, at), "passes");
        }
        // One that was wiped, or made a replica of something else.
        for now in ["", "dddddddd-dddd-dddd-dddd-dddddddddddd:1-500"] {
            let mut mirror = polled(&[A, B], &format!("{P}:1-1000"));
            let now = said(B, now);
            assert_eq!(answer(&mut mirror, &now, Purpose::Tables, 0), "another");
        }
        let mut mirror = polled(&[A], &format!("{A}:1-1000"));
        let wiped = said(A, "");
        assert_eq!(
            answer(&mut mirror, &wiped, Purpose::Tables, 0),
            "started over"
        );
        // One that lacks what it numbered itself is not what it was.
        let reset = said(A, &format!("{P}:1-1000,{A}:1"));
        assert_eq!(
            answer(&mut mirror, &reset, Purpose::Tables, 9),
            "started over"
        );
    }

    #[test]
    fn a_new_server_has_to_have_what_the_others_had() {
        const P: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let seen = format!("{P}:1-1000");
        let ask = |seen: &str, now: &Said| answer(&mut polled(&[A], seen), now, Purpose::Tables, 0);
        assert_eq!(ask(&seen, &said(B, &format!("{P}:1-1001,{B}:1"))), "passes");
        assert_eq!(ask(&seen, &said(B, &format!("{P}:1-999"))), "waits");
        assert_eq!(ask(&seen, &said(B, &format!("{B}:1-5000"))), "another");
        assert_eq!(ask(&seen, &said(B, "")), "another");
        assert_eq!(ask("", &said(B, &format!("{P}:1-1001"))), "another");
        // Kept until it has had its time, and then one question.
        let mut mirror = polled(&[A], &seen);
        let late = said(B, &format!("{P}:1-999"));
        for seconds in (0..60).step_by(10) {
            assert_eq!(
                answer(&mut mirror, &late, Purpose::Tables, seconds),
                "waits"
            );
        }
        assert_eq!(answer(&mut mirror, &late, Purpose::Tables, 70), "lost");
    }

    #[test]
    fn an_operator_says_that_a_server_has_the_same_data() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let now = "2026-12-24T00:00:00Z";
        metadata
            .upsert_database("db-1", "app", b"unused", now)
            .expect("a database");
        metadata
            .upsert_snapshot_table("db-1", "t", None, None)
            .expect("a table");
        let mode = |mode: &str| {
            metadata
                .update_database_probe("db-1", "{}", mode, now)
                .expect("the mode");
        };
        let ask = |server: &str| {
            let known = Known::of(&metadata, "db-1").expect("known");
            let mut now = said(server, "");
            now.executed = None;
            let answer = decide(&known, &now, Purpose::Tables, Utc::now());
            note(&metadata, "db-1", &known, &now, &answer).expect("noted");
            matches!(answer, Answer::Passes { .. })
        };
        let same = |server: &str| same_data(&metadata, "db-1", server).expect("stored");
        mode("polling");
        let (one, two, three) = ("one:3306/7", "two:3306/7", "three:3306/7");
        assert!(ask(one));
        assert!(!same(two), "nobody asked about it");
        assert!(!ask(two));
        assert!(!same(three), "the question is about another one");
        assert!(ask(one), "and the known one is polled meanwhile");
        assert!(same(two));
        assert!(ask(two) && ask(one));
        assert!(!ask(three), "each name is asked about");
        // Nor by its host any more, once that was chosen beside it.
        assert!(!any_host(&metadata, "db-1", Some(three)).expect("read"));
        assert!(!any_host(&metadata, "db-1", Some(A)).expect("read"));
        assert!(any_host(&metadata, "db-1", Some(two)).expect("stored"));
        assert!(ask(three) && ask("four:3306/7"));
        assert!(!ask("four:3306/8") && !ask("four:3307/7"));
        assert!(any_host(&metadata, "db-1", None).expect("stored"));
        assert!(!ask("four:3306/7") && ask(two));
        assert!(any_host(&metadata, "db-1", Some(two)).expect("stored"));
        // A copy from one it let in is no copy from a stranger, and another
        // way to read the source ends what was said of its servers.
        let named = || metadata.polled_source("db-1").expect("read");
        metadata
            .begin_resnapshot("db-1", Some("five:3306/7"), now)
            .expect("a copy");
        assert!(named().any_host.is_some() && ask(one) && ask("six:3306/7"));
        assert!(!named().also.contains(&one.to_owned()));
        metadata
            .set_database_replication_state("db-1", "polling", now)
            .expect("polled");
        assert!(named().any_host.is_some());
        // It is no word on whose log this is.
        metadata
            .set_database_mode("db-1", "auto", now)
            .expect("the mode");
        mode("cdc");
        metadata
            .set_database_replication_state("db-1", "cdc", now)
            .expect("streamed");
        assert_eq!(named(), pintail_meta::PolledSource::default());
        assert!(!ask(two));
        assert!(!same(two));
        let wait = SourceWait::of(&metadata, "db-1").expect("read");
        assert_eq!(wait.expect("a wait").same_data_on(), None);
    }

    #[test]
    fn a_server_with_a_history_of_its_own_is_asked_about_once() {
        const C: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let now = "2026-12-24T00:00:00Z";
        metadata
            .upsert_database("db-1", "app", b"unused", now)
            .expect("a database");
        metadata
            .update_database_probe("db-1", "{}", "polling", now)
            .expect("the mode");
        metadata
            .upsert_snapshot_table("db-1", "t", None, None)
            .expect("a table");
        let passes = |server: &str, executed: &str| {
            let known = Known::of(&metadata, "db-1").expect("known");
            let now = said(server, executed);
            let answer = decide(&known, &now, Purpose::Tables, Utc::now());
            note(&metadata, "db-1", &known, &now, &answer).expect("noted");
            matches!(answer, Answer::Passes { .. })
        };
        let (a, b) = (format!("{A}:1-9"), format!("{B}:1-9"));
        assert!(passes(A, &a) && !passes(B, &b));
        assert!(same_data(&metadata, "db-1", B).expect("stored"));
        assert!(passes(A, &a) && passes(B, &b) && passes(A, &a));
        // One that had none when it was asked about, and begins one later.
        assert!(!passes(C, ""));
        assert!(passes(A, &a));
        let asked = metadata.source_wait("db-1").expect("read");
        assert!(asked.is_some_and(|asked| asked.contains(C)));
        // A cycle that asks just before the answer, and stores what follows
        // after it.
        let before = Known::of(&metadata, "db-1").expect("known");
        let asked = said(C, "");
        let late = decide(&before, &asked, Purpose::Tables, Utc::now());
        assert!(same_data(&metadata, "db-1", C).expect("stored"));
        note(&metadata, "db-1", &before, &asked, &late).expect("noted");
        assert_eq!(metadata.source_wait("db-1").expect("read"), None);
        assert!(passes(C, "") && passes(C, ""));
        assert!(passes(C, &format!("{C}:1")) && passes(C, &format!("{C}:1-7")));
        // It had one by then, and lost it.
        assert!(!passes(C, ""));
    }

    /// The question about a reset source, by the names of transactions, while an
    /// operator has the database polled and before the first poll.
    #[test]
    fn a_question_is_kept_while_the_database_is_polled() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let now = "2026-12-24T00:00:00Z";
        metadata
            .upsert_database("db-1", "app", b"unused", now)
            .expect("a database");
        metadata
            .upsert_snapshot_table("db-1", "t", None, None)
            .expect("a table");
        metadata
            .upsert_snapshot_checkpoint(
                "db-1",
                "gtid",
                Some(&format!("{A}:1-100")),
                Some("bin.000007"),
                Some(500),
                now,
            )
            .expect("a position");
        let why = || "its log went back".to_owned();
        doubt_by_log(&metadata, "db-1", Some(A), why()).expect("a doubt");
        metadata
            .update_database_probe("db-1", "{}", "polling", now)
            .expect("the mode");
        let is_doubted = |server: &str| {
            let known = Known::of(&metadata, "db-1").expect("known");
            known.doubt_of(server).is_some()
        };
        assert!(is_doubted(A), "polled");
        // Another one answers, late, and the connection is saved again.
        let known = Known::of(&metadata, "db-1").expect("known");
        let late = said(B, &format!("{A}:1-99"));
        let answer = decide(&known, &late, Purpose::Tables, Utc::now());
        note(&metadata, "db-1", &known, &late, &answer).expect("noted");
        metadata.set_source_wait("db-1", None).expect("saved");
        assert!(is_doubted(A), "after another server");
        doubt_by_log(&metadata, "db-1", Some(B), why()).expect("a doubt");
        assert!(is_doubted(A) && is_doubted(B), "beside another question");
        metadata
            .update_database_probe("db-1", "{}", "cdc", now)
            .expect("the mode");
        assert!(is_doubted(A) && is_doubted(B), "streamed again");
    }

    /// Another server passes while the log of the first one is in question. That stops
    /// nothing, and is said all the same until it is answered or taken back.
    #[test]
    fn a_question_is_shown_while_another_server_goes_on() {
        let set = format!("{A}:1-100");
        let (directory, mut metadata) = streamed(("gtid", Some(&set), "bin.000007", 500));
        let shown = |metadata: &MetaStore| SourceWait::shown(metadata, "db-1").expect("read");
        assert!(shown(&metadata).is_none());
        metadata.set_source_server("db-1", A).expect("the source");
        let why = "its log went back".to_owned();
        doubt_by_log(&metadata, "db-1", Some(A), why).expect("a doubt");
        let stands = shown(&metadata).expect("it stands still");
        assert!(!stands.aside && stands.doubt.is_some());
        passed(&metadata, "db-1", Some(B)).expect("another one");
        for look in ["at once", "after a restart"] {
            assert!(SourceWait::of(&metadata, "db-1").expect("read").is_none());
            let wait = shown(&metadata).expect(look);
            assert!(wait.aside && wait.confirmed_by() == Some(A), "{look}");
            assert_eq!(wait.since.timestamp(), stands.since.timestamp(), "{look}");
            let said = wait.to_string();
            for part in [
                A,
                "its log went back",
                "can be missing here",
                "forced snapshot",
            ] {
                assert!(said.contains(part), "{look}: {part} is not in: {said}");
            }
            metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        }
        // Its log takes that back.
        metadata
            .server_is_not_doubted("db-1", A)
            .expect("taken back");
        assert!(shown(&metadata).is_none());
        // Or it is gone for good, and an operator resets the database.
        let why = "its log went back".to_owned();
        doubt_by_log(&metadata, "db-1", Some(A), why).expect("a doubt");
        passed(&metadata, "db-1", Some(B)).expect("another one");
        assert!(shown(&metadata).is_some());
        let reset = metadata.reset_database_replication("db-1", "2026-12-24T00:00:00Z");
        reset.expect("a factory reset");
        assert!(shown(&metadata).is_none());
    }

    /// A database with one table, whose stream stands at `checkpoint`: a kind, a
    /// set, a file and an offset.
    fn streamed(checkpoint: (&str, Option<&str>, &str, u64)) -> (tempfile::TempDir, MetaStore) {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let now = "2026-12-24T00:00:00Z";
        metadata
            .upsert_database("db-1", "app", b"unused", now)
            .expect("a database");
        metadata
            .upsert_snapshot_table("db-1", "t", None, None)
            .expect("a table");
        let (kind, set, file, position) = checkpoint;
        metadata
            .upsert_snapshot_checkpoint("db-1", kind, set, Some(file), Some(position), now)
            .expect("a position");
        (directory, metadata)
    }

    /// Leaves an open question as release 0.1.9 does, in the wait alone.
    fn as_0_1_9_asks(metadata: &MetaStore, server: &str) {
        let why = "its log went back".to_owned();
        doubt_by_log(metadata, "db-1", Some(server), why).expect("a doubt");
        metadata
            .set_source_mark(SourceMark::Doubted, "db-1", None)
            .expect("nowhere else");
    }

    #[test]
    fn a_question_of_an_earlier_release_outlives_a_saved_connection() {
        let applied = format!("{A}:1-100");
        let (_directory, metadata) = streamed(("gtid", Some(&applied), "bin.000007", 500));
        as_0_1_9_asks(&metadata, A);
        metadata
            .update_database(
                "db-1",
                &pintail_meta::DatabaseUpdate {
                    name: "app",
                    encrypted_dsn: Some(b"another password"),
                    mode: "cdc",
                    include_tables: None,
                    exclude_tables: None,
                    poll_interval_seconds: 5,
                    reconcile_interval_seconds: 300,
                    keyless_policy: "auto_resync",
                    now: "2026-12-24T00:01:00Z",
                },
            )
            .expect("saved");
        // It has purged by now what showed it, as an ordinary source does.
        let mut now = said(A, &format!("{A}:1-150"));
        for look in 0..2 {
            let known = Known::of(&metadata, "db-1").expect("known");
            let answer = decide(&known, &now, Purpose::Tables, Utc::now());
            assert!(matches!(answer, Answer::Stands(_)), "look {look}");
            note(&metadata, "db-1", &known, &now, &answer).expect("noted");
        }
        now.taken_back = true;
        let known = Known::of(&metadata, "db-1").expect("known");
        let answer = decide(&known, &now, Purpose::Tables, Utc::now());
        assert!(matches!(answer, Answer::Passes { .. }));
    }

    /// A question that an earlier release left is taken over while the database
    /// is polled, with the file that can take it back.
    #[test]
    fn a_question_taken_over_while_polled_keeps_its_file() {
        const HOST: &str = "one:3306/7";
        let now = "2026-12-24T00:00:00Z";
        for (server, checkpoint) in [
            (HOST, ("filepos", None, "bin.000007", 500)),
            (A, ("gtid", Some(format!("{A}:1-100")), "bin.000007", 500)),
        ] {
            let (kind, set, file, position) = checkpoint;
            let (_directory, metadata) = streamed((kind, set.as_deref(), file, position));
            let head = LogHead {
                file: file.to_owned(),
                begun: 70,
                server: 7,
                sent_by: Some(server.to_owned()),
            };
            for _ in 0..2 {
                if server == A {
                    crate::lineage::log_opened_by_name(&metadata, "db-1", head.clone(), false)
                        .expect("read");
                } else {
                    crate::lineage::log_opened(&metadata, "db-1", head.clone()).expect("read");
                }
            }
            as_0_1_9_asks(&metadata, server);
            metadata
                .update_database_probe("db-1", "{}", "polling", now)
                .expect("the mode");
            let known = Known::of(&metadata, "db-1").expect("known");
            let other = said("two:3306/8", "");
            let answer = decide(&known, &other, Purpose::Tables, Utc::now());
            note(&metadata, "db-1", &known, &other, &answer).expect("noted");
            metadata
                .update_database_probe("db-1", "{}", "cdc", now)
                .expect("the mode");
            let known = Known::of(&metadata, "db-1").expect("known");
            let doubted = known.doubt_of(server).expect("still asked");
            let read = doubted.read.first().expect("a file");
            assert_eq!((read.file.as_str(), read.begun), (file, Some((70, 7))));
            assert!(read.needed);
        }
    }

    /// An operator says of a polled source, whose log raised the question, that
    /// it has the same data. A look that began before does not ask again.
    #[test]
    fn the_same_data_answers_what_the_log_told() {
        const HOST: &str = "one:3306/7";
        let (_directory, metadata) = streamed(("filepos", None, "bin.000007", 500));
        metadata.set_source_server("db-1", HOST).expect("its name");
        let why = "its log went back".to_owned();
        doubt_by_log(&metadata, "db-1", Some(HOST), why).expect("a doubt");
        metadata
            .update_database_probe("db-1", "{}", "polling", "2026-12-24T00:00:00Z")
            .expect("the mode");
        let now = said(HOST, "");
        let look = || {
            let known = Known::of(&metadata, "db-1").expect("known");
            let answer = decide(&known, &now, Purpose::Tables, Utc::now());
            (known, answer)
        };
        let (known, answer) = look();
        assert!(matches!(answer, Answer::Stands(_)));
        note(&metadata, "db-1", &known, &now, &answer).expect("noted");
        let (known, before) = look();
        assert!(same_data(&metadata, "db-1", HOST).expect("answered"));
        assert!(matches!(look().1, Answer::Passes { .. }), "answered");
        note(&metadata, "db-1", &known, &now, &before).expect("noted");
        let doubted = metadata.doubted_servers("db-1").expect("read");
        assert_eq!(doubted, []);
    }

    thread_local! {
        static MEANWHILE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// What a test has another do between the reading and the writing of a
    /// [`note`].
    pub(super) fn meanwhile() {
        if let Some(act) = MEANWHILE.take() {
            act();
        }
    }

    /// A stream waits for a server that does not name all its transactions, for
    /// as long as that is so, and nobody is asked. A table can be copied.
    #[test]
    fn a_stream_waits_until_all_transactions_have_names() {
        let both = |last: u32| format!("{A}:1-9,{B}:1-{last}");
        let mut known = known(
            Some(A),
            Place::Transactions(MysqlGtidSet::parse(&both(9)).expect("a set")),
        );
        let mut asked = said(A, &both(9));
        asked.mode = Some("OFF_PERMISSIVE".to_owned());
        for seconds in [0, 4_000_000] {
            assert_eq!(
                answer(&mut known, &asked, Purpose::Stream, seconds),
                "waits"
            );
            let wait = known.wait.as_ref().expect("a wait");
            assert_eq!(wait.confirmed_by(), None);
            assert_eq!(wait.since.timestamp(), 1_000_000);
            assert!(wait.to_string().contains("gtid_mode = OFF_PERMISSIVE."));
        }
        // Another matter, that has a time of its own.
        let mut lacks = said(A, &both(8));
        lacks.mode.clone_from(&asked.mode);
        assert_eq!(
            answer(&mut known, &lacks, Purpose::Stream, 4_000_001),
            "waits"
        );
        let wait = known.wait.as_ref().expect("a wait");
        assert_eq!((wait.mode.as_deref(), wait.missing), (None, 1), "{wait}");
        assert_eq!(wait.since.timestamp(), 5_000_001);
        asked.mode = None;
        assert_eq!(
            answer(&mut known, &asked, Purpose::Stream, 4_000_002),
            "passes"
        );
    }

    /// A server passes as any host does, and just then an operator takes that
    /// back. It was not looked at for anything else, and is asked about.
    #[test]
    fn a_word_taken_back_beside_a_poll_lets_no_server_in() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("meta.db");
        let metadata = MetaStore::open(&path).expect("open");
        let now = "2026-12-25T00:00:00Z";
        metadata
            .upsert_database("db-1", "app", b"unused", now)
            .expect("a database");
        metadata
            .update_database_probe("db-1", "{}", "polling", now)
            .expect("the mode");
        metadata
            .upsert_snapshot_table("db-1", "t", None, None)
            .expect("a table");
        let ask = |server: &str| {
            let known = Known::of(&metadata, "db-1").expect("known");
            let mut now = said(server, "");
            now.executed = None;
            let answer = decide(&known, &now, Purpose::Tables, Utc::now());
            (known, now, answer)
        };
        let poll = |server: &str| {
            let (known, now, answer) = ask(server);
            note(&metadata, "db-1", &known, &now, &answer).expect("noted");
            matches!(answer, Answer::Passes { .. })
        };
        let (one, two, three) = ("one:3306/7", "two:3306/7", "three:3306/7");
        assert!(poll(one) && !poll(two));
        assert!(same_data(&metadata, "db-1", two).expect("stored"));
        assert!(any_host(&metadata, "db-1", Some(two)).expect("stored"));
        let (known, said, answer) = ask(three);
        assert!(matches!(answer, Answer::Passes { .. }));
        assert!(any_host(&metadata, "db-1", None).expect("taken back"));
        note(&metadata, "db-1", &known, &said, &answer).expect("noted");
        let also = metadata.polled_source("db-1").expect("read").also;
        assert_eq!(also, [two]);
        assert!(poll(one) && !poll(three), "it is asked about");
    }

    /// An operator answers just as a poll stores what follows from the server
    /// it asked: the one in question, or the known one beside it. Whichever is
    /// first, the question is over then and the answer is kept.
    #[test]
    fn an_answer_beside_a_poll_ends_the_question() {
        const C: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        for asks in [C, A] {
            let directory = tempfile::tempdir().expect("directory");
            let path = directory.path().join("meta.db");
            let metadata = MetaStore::open(&path).expect("open");
            let now = "2026-12-24T00:00:00Z";
            metadata
                .upsert_database("db-1", "app", b"unused", now)
                .expect("a database");
            metadata
                .update_database_probe("db-1", "{}", "polling", now)
                .expect("the mode");
            metadata
                .upsert_snapshot_table("db-1", "t", None, None)
                .expect("a table");
            let poll = |server: &str, executed: &str| {
                let known = Known::of(&metadata, "db-1").expect("known");
                let now = said(server, executed);
                let answer = decide(&known, &now, Purpose::Tables, Utc::now());
                note(&metadata, "db-1", &known, &now, &answer).expect("noted");
            };
            poll(A, &format!("{A}:1-9"));
            poll(C, "");
            let (says, said) = std::sync::mpsc::channel();
            MEANWHILE.set(Some(Box::new(move || {
                let answers = std::thread::spawn(move || {
                    let metadata = MetaStore::open(&path).expect("open");
                    same_data(&metadata, "db-1", C).expect("stored")
                });
                // It is through by now, or waits for the poll to be.
                for _ in 0..100 {
                    if answers.is_finished() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                says.send(answers).expect("sent");
            })));
            let more = if asks == A {
                format!("{A}:1-12")
            } else {
                String::new()
            };
            poll(asks, &more);
            assert!(said.recv().expect("asked").join().expect("answered"));
            assert_eq!(metadata.source_wait("db-1").expect("read"), None, "{asks}");
            assert!(Known::of(&metadata, "db-1").expect("known").knows(C));
        }
    }

    #[test]
    fn what_was_seen_is_never_less_than_before() {
        const P: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let now = "2026-12-24T00:00:00Z";
        metadata
            .upsert_database("db-1", "app", b"unused", now)
            .expect("a database");
        metadata
            .update_database_probe("db-1", "{}", "polling", now)
            .expect("the mode");
        metadata
            .upsert_snapshot_table("db-1", "t", None, None)
            .expect("a table");
        let looks = |server: &str, executed: String| {
            let known = Known::of(&metadata, "db-1").expect("known");
            let now = said(server, &executed);
            let answer = decide(&known, &now, Purpose::Tables, Utc::now());
            note(&metadata, "db-1", &known, &now, &answer).expect("noted");
            let polled = metadata.polled_source("db-1").expect("read");
            let wait = SourceWait::of(&metadata, "db-1").expect("read");
            let wait = wait.map(|wait| (wait.server, wait.aside));
            (polled.also, polled.seen.unwrap_or_default(), wait)
        };
        let (none, b) = (Vec::<String>::new(), vec![B.to_owned()]);
        let first = looks(A, format!("{P}:1-10,{A}:1"));
        assert_eq!(first, (none.clone(), format!("{A}:1,{P}:1-10"), None));
        // Without the one transaction that only the first has: one question.
        let (also, _, wait) = looks(B, format!("{P}:1-12"));
        assert_eq!((also, wait), (none.clone(), Some((B.to_owned(), false))));
        // It stays, while the first is polled in between.
        let (_, seen, wait) = looks(A, format!("{P}:1-11,{A}:1"));
        assert_eq!(seen, format!("{A}:1,{P}:1-11"));
        assert_eq!(wait, Some((B.to_owned(), true)));
        let (also, seen, wait) = looks(B, format!("{P}:1-12,{A}:1"));
        assert_eq!((also, wait), (b.clone(), None));
        assert_eq!(seen, format!("{A}:1,{P}:1-12"));
        // The first lags by now, and says nothing of the other.
        let (also, seen, wait) = looks(A, format!("{P}:1-9,{A}:1"));
        assert_eq!((also, seen, wait), (b, format!("{A}:1,{P}:1-12"), None));
        // What a replica numbered itself is asked of no other.
        let known = Known::of(&metadata, "db-1").expect("known");
        let mut replica = said(B, &format!("{P}:1-12,{A}:1,{B}:1-7"));
        replica.upstream = replica_that_got("");
        let passes = Answer::Passes { retained: true };
        note(&metadata, "db-1", &known, &replica, &passes).expect("noted");
        let seen = metadata.polled_source("db-1").expect("read").seen;
        assert_eq!(seen, Some(format!("{A}:1,{P}:1-12")));
        // A copy from a known one forgets no name, and one from another all.
        metadata
            .begin_resnapshot("db-1", Some(B), now)
            .expect("copy");
        let polled = metadata.polled_source("db-1").expect("read");
        assert_eq!((polled.also, polled.seen), (vec![A.to_owned()], None));
        metadata
            .begin_resnapshot("db-1", Some(P), now)
            .expect("copy");
        assert_eq!(metadata.polled_source("db-1").expect("read").also, none);
    }

    #[test]
    fn a_polled_database_has_no_place_in_a_log() {
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let now = "2026-12-24T00:00:00Z";
        metadata
            .upsert_database("db-1", "app", b"unused", now)
            .expect("a database");
        metadata
            .upsert_snapshot_checkpoint("db-1", "filepos", None, Some("bin.000007"), Some(500), now)
            .expect("a position");
        for (mode, there) in [("cdc", true), ("polling", false)] {
            metadata
                .update_database_probe("db-1", "{}", mode, now)
                .expect("the mode");
            let known = Known::of(&metadata, "db-1").expect("known");
            assert_eq!(matches!(known.place, Place::Log { .. }), there, "{mode}");
        }
    }

    #[test]
    fn an_empty_database_retires_nothing() {
        let mut empty = said(A, &format!("{A}:1-100"));
        empty.tables = Some(0);
        for place in [after(&format!("{A}:1-100")), Place::Nowhere] {
            let mut mirror = known(Some(A), place);
            // The log tells of each DROP; a list of tables does not.
            assert_eq!(answer(&mut mirror, &empty, Purpose::Stream, 0), "passes");
            assert_eq!(answer(&mut mirror, &empty, Purpose::Tables, 0), "no tables");
            mirror.has_tables = false;
            mirror.wait = None;
            assert_eq!(answer(&mut mirror, &empty, Purpose::Tables, 0), "passes");
        }
    }
}
