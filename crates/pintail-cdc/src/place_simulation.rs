//! The mirror and one of release 0.1.9, side by side on three servers.
//!
//! A seeded generator plays the servers and their operator: writes with and
//! without a GTID, the steps of `gtid_mode`, new log files, purges at once and
//! later, logs that are started over at any number or under another name, a log that
//! lost its end, a server that is reset and gives its numbers out again, a clock that
//! is set back, a switch to another server, an address where all of them answer in
//! turn, and a clone that sends the stream. The mirror looks at the one it is led to
//! as a cycle does, over the real control plane and the real decisions; the server's
//! side of a dump, and what it answers, is the model's. It copies two tables one after
//! the other, and repairs one of them from whoever answers. A look is ended by a crash
//! or a lost connection between any two of its steps, and the log can change between
//! the opening of a stream and the look beside it.
//!
//! [`Before`] is what 0.1.9 does, written down from its source and not by way of
//! anything that is tested here. It sees the same, and what has to hold is that the
//! mirror is nowhere worse. It copies nothing, asks nothing, waits for nothing and
//! lacks no row where the other one does not, but for three things, each of which has
//! to be so in fact: a transaction without a GTID was found, a server was seen without
//! `gtid_mode = ON`, or a server that was reset is asked about before a copy of it.
//! And what a server was seen to write without a GTID is here in the end.
//!
//! `PINTAIL_PLACE_SIM_SEEDS`, `PINTAIL_PLACE_SIM_SEED_BASE` and
//! `PINTAIL_PLACE_SIM_STEPS` widen a run; `PINTAIL_PLACE_SIM_SEED` replays one
//! seed and tells its steps.

use std::collections::{BTreeMap, BTreeSet};

use pintail_meta::{LogPlace, MetaStore, SnapshotCheckpointRecord, SourceMark};
use pintail_probe::SourceFlavor;

use crate::{
    ApplyBatch, CdcError, DurablePoint, StreamPosition, checkpoint_settings, follow_the_log,
    gtid::MysqlGtidSet,
    guard::{self, Known, Opened, Tells},
    lineage::{self, LogHead},
    place::{self, Follows, Scan, Stand, Way},
};

const DATABASE: &str = "db";
const NOW: &str = "2026-12-25T00:00:00Z";
const SERVERS: [&str; 3] = [
    "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
    "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
    "cccccccc-cccc-cccc-cccc-cccccccccccc",
];
const TABLES: [&str; 2] = ["even", "odd"];
/// The one of them that has no key, and is copied under the lock alone.
const KEYLESS: usize = 1;
/// The first offset after what every file begins with.
const HEAD: u64 = 198;
const MODES: [&str; 4] = ["OFF", "OFF_PERMISSIVE", "ON_PERMISSIVE", "ON"];
const ON: usize = 3;

type Name = (usize, u64);
type Names = BTreeSet<Name>;

const fn sid(server: usize) -> [u8; 16] {
    [[0xaa; 16], [0xbb; 16], [0xcc; 16]][server]
}

fn set(names: &Names) -> MysqlGtidSet {
    let mut set = MysqlGtidSet::default();
    for (server, number) in names {
        set.add_event(sid(*server), None, *number).expect("a name");
    }
    set
}

const fn table_of(row: u32) -> usize {
    (row % 2) as usize
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn index(&mut self, bound: usize) -> usize {
        usize::try_from(self.below(bound as u64)).expect("small")
    }
}

#[derive(Clone, Debug)]
struct Event {
    name: Option<Name>,
    row: u32,
    end: u64,
}

#[derive(Clone, Debug)]
struct File {
    base: &'static str,
    number: u32,
    begun: u32,
    /// The transactions with a name in the log before it.
    before: Names,
    events: Vec<Event>,
}

impl File {
    fn name(&self) -> String {
        format!("{}.{:06}", self.base, self.number)
    }

    fn end(&self) -> u64 {
        self.events.last().map_or(HEAD, |event| event.end)
    }

    fn misses_a_name(&self, applied: &MysqlGtidSet) -> bool {
        let mut names = self.events.iter().filter_map(|event| event.name);
        names.any(|(server, number)| !applied.contains(sid(server), None, number))
    }

    fn can_be_read_from(&self, position: u64) -> bool {
        [4, HEAD].contains(&position) || self.events.iter().any(|event| event.end == position)
    }
}

#[derive(Clone)]
struct Server {
    id: usize,
    mode: usize,
    files: Vec<File>,
    /// Those with a name that are in the log or were.
    logged: Names,
    executed: Names,
    /// Those of them that are in no file any more, as the server says.
    purged: Names,
    /// The transaction that is in the log, and whose commit has yet to end.
    in_flight: Option<(Name, u32)>,
    /// Which history it is: a server can be reset, and number its transactions
    /// from the first one on again.
    history: u32,
    rows: BTreeSet<u32>,
    /// The rows by the names of their transactions.
    named: BTreeMap<Name, u32>,
    /// The rows of transactions without a name that its log had.
    nameless: BTreeSet<u32>,
    next: u64,
    /// Whether the account may ask where the log ends.
    rights: bool,
    /// Whether the account has all the connections it may have at the moment.
    full: bool,
}

impl Server {
    fn log(&mut self, name: Option<Name>, row: u32, length: u64) {
        self.in_flight = None;
        let file = self.files.last_mut().expect("a file");
        let end = file.end() + length;
        file.events.push(Event { name, row, end });
        self.rows.insert(row);
        if let Some(name) = name {
            self.logged.insert(name);
            self.executed.insert(name);
            self.named.insert(name, row);
        } else {
            self.nameless.insert(row);
        }
    }

    fn last(&self) -> &File {
        self.files.last().expect("a file")
    }

    fn file(&self, name: &str) -> Option<&File> {
        self.files.iter().find(|file| file.name() == name)
    }

    /// What it says it has executed, and what a transaction there reads.
    fn committed(&self) -> MysqlGtidSet {
        let mut names = self.executed.clone();
        if let Some((name, _)) = self.in_flight {
            names.remove(&name);
        }
        set(&names)
    }

    fn visible(&self) -> BTreeSet<u32> {
        let mut rows = self.rows.clone();
        if let Some((_, row)) = self.in_flight {
            rows.remove(&row);
        }
        rows
    }

    /// How a file says that it began.
    fn head_of(&self, file: &File) -> LogHead {
        LogHead {
            file: file.name(),
            begun: file.begun,
            server: self.number(),
            sent_by: Some(SERVERS[self.id].to_owned()),
        }
    }

    fn number(&self) -> u32 {
        u32::try_from(self.id).expect("small")
    }

    /// What it answers to one who asks for its log there.
    fn opened(&self, file: &str, position: u64) -> Opened {
        let Some(there) = self.file(file) else {
            return Opened {
                head: None,
                refused: Some("Could not find first log file name in the index".to_owned()),
            };
        };
        let refused = (!there.can_be_read_from(position))
            .then(|| "requested to start replication from position > file size".to_owned());
        Opened {
            head: refused.is_none().then(|| self.head_of(there)),
            refused,
        }
    }
}

#[allow(clippy::unused_async_trait_impl)] // the model answers at once
impl Tells for Server {
    async fn opens(&mut self, file: &str, position: u64) -> Result<Opened, CdcError> {
        if self.full {
            let refused = mysql_async::ServerError {
                code: 1226,
                message: "has exceeded the 'max_user_connections' resource".to_owned(),
                state: "42000".to_owned(),
            };
            return Err(mysql_async::Error::Server(refused).into());
        }
        Ok(self.opened(file, position))
    }

    async fn files(&mut self) -> Result<Vec<(String, u64)>, CdcError> {
        let files = self.files.iter().filter(|_| self.rights);
        Ok(files.map(|file| (file.name(), file.end())).collect())
    }

    async fn purged(&mut self) -> Result<MysqlGtidSet, CdcError> {
        Ok(set(&self.purged))
    }

    async fn executed(&mut self) -> Result<MysqlGtidSet, CdcError> {
        Ok(self.committed())
    }

    async fn received(&mut self) -> Result<MysqlGtidSet, CdcError> {
        Ok(MysqlGtidSet::default())
    }
}

/// What ended a look at the server before its end.
enum Ended {
    Crash,
    /// The connection, or the wait for the server.
    Off,
}

/// Why everything was copied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Why {
    /// Transactions that are needed were purged.
    Needed,
    /// The one of this row was found, or refused.
    Nameless(u32),
    /// A server was seen without `gtid_mode = ON`.
    Seen,
    /// A copy was cut short, or somebody said so.
    Rest,
}

/// How it came to be known that a server was without `gtid_mode = ON`.
#[derive(Clone, Copy)]
enum Sight {
    /// At the opening of a stream.
    Opening,
    /// As one table was copied from it.
    Table,
    /// As everything was copied from it: the mode went away meanwhile, or somebody had
    /// that done all the same.
    Copy,
    /// It was seen before an earlier release was there, which keeps nothing of that.
    Back,
}

const SIGHTS: [&str; 4] = ["opening", "one table", "everything", "going back"];

/// The copies for a mode that was seen. There is at most one for each sight and each
/// server that answers after it, and none at any for as long as the server that was seen
/// was copied from last with `gtid_mode = ON`. One that was paid for so ends once the rows
/// have come from another server, for another reason than a sight or by a copy that was cut
/// short and brought to its end elsewhere. All of that is kept from what the servers did,
/// and nothing of it from what the mirror has recorded.
///
/// It says when there are too many. What is missing because there are too few is found by
/// the comparison of the rows.
#[derive(Default)]
struct Bill {
    /// How often each server was seen so, by [`Sight`], and how often by the time when
    /// the last copy was begun.
    seen: [[u32; 3]; SIGHTS.len()],
    begun: [[u32; 3]; SIGHTS.len()],
    /// The same for each server that answers, when what it was seen for was paid there.
    paid: [[[u32; 3]; SIGHTS.len()]; 3],
    /// The rows have come from another server since that payment, by the server that
    /// answers and the one that was seen.
    is_void: [[bool; 3]; 3],
    /// The same where that is certain: a copy for another reason has come to its end. A
    /// payment that can have ended may be copied for, and only this has to be.
    is_ended: [[bool; 3]; 3],
    /// The server of a copy that has not come to its end, and whether that copy ends what
    /// is paid at the others once it has.
    open: Option<usize>,
    ends_others: bool,
    /// How many copies there were by [`Sight`], and last those for such an end.
    copies: [usize; SIGHTS.len() + 1],
}

impl Bill {
    fn is_seen(&mut self, id: usize, sight: Sight) {
        self.seen[sight as usize][id] += 1;
    }

    /// The payments at `id` end that were made.
    fn ends_at(&mut self, id: usize) {
        for (of, is_void) in self.is_void[id].iter_mut().enumerate() {
            *is_void |= self.paid[id].iter().any(|paid| paid[of] > 0);
        }
    }

    /// One table is copied from `id` by itself.
    fn has_a_table_from(&mut self, id: usize) {
        if self.open.take_if(|open| *open != id).is_some() {
            (0..3).for_each(|at| self.ends_at(at));
        }
    }

    /// A copy from `id` is begun. Whether it is owed for, if that is what it is for.
    fn begins(&mut self, id: usize, is_for_a_sight: bool) -> bool {
        let goes_on = self.open.is_none() || self.ends_others;
        self.ends_others = goes_on && !is_for_a_sight && !self.can_be_owed_at(id);
        self.has_a_table_from(id);
        let paid = self.paid[id].iter();
        let new = self.seen.iter().zip(paid).position(|(seen, paid)| {
            let mut each = seen.iter().zip(paid);
            each.any(|(seen, paid)| seen > paid)
        });
        let by = new.or(self.is_void[id].contains(&true).then_some(SIGHTS.len()));
        if is_for_a_sight {
            if let Some(by) = by {
                self.copies[by] += 1;
            }
        } else {
            let others = (0..3).filter(|other| *other != id);
            others.for_each(|other| self.ends_at(other));
        }
        self.begun = self.seen;
        self.open = Some(id);
        by.is_some() || !is_for_a_sight
    }

    /// A stream is to be opened, and every table is whole. A copy that was cut has come to
    /// its end then, if all of them are from its server: a table that another one has given
    /// before that ends it instead.
    fn has_every_table(&mut self) -> bool {
        let open = self.open;
        if let Some(id) = open {
            self.is_whole(id);
        }
        open.is_some()
    }

    /// Whether a server was seen since that was paid where `id` answers.
    fn is_new_at(&self, id: usize) -> bool {
        let mut paid = self.seen.iter().zip(&self.paid[id]);
        paid.any(|(seen, paid)| seen.iter().zip(paid).any(|(seen, paid)| seen > paid))
    }

    /// Whether the rules have everything copied where `id` answers, for certain.
    fn is_owed_at(&self, id: usize) -> bool {
        self.is_new_at(id) || self.is_ended[id].contains(&true)
    }

    fn can_be_owed_at(&self, id: usize) -> bool {
        self.is_new_at(id) || self.is_void[id].contains(&true)
    }

    fn is_whole(&mut self, id: usize) {
        self.open = None;
        self.paid[id] = self.begun;
        if std::mem::take(&mut self.ends_others) {
            for at in (0..3).filter(|at| *at != id) {
                for (of, is_ended) in self.is_ended[at].iter_mut().enumerate() {
                    *is_ended |= self.paid[at].iter().any(|paid| paid[of] > 0);
                }
            }
        }
        self.is_void[id] = [false; 3];
        self.is_ended[id] = [false; 3];
        // It has all that it wrote itself.
        for at in 0..3 {
            for (paid, begun) in self.paid[at].iter_mut().zip(&self.begun) {
                paid[id] = begun[id];
            }
            self.is_void[at][id] = false;
            self.is_ended[at][id] = false;
        }
    }
}

/// Of servers that were reset, for as long as nobody was asked about them since.
#[derive(Default)]
struct Resets {
    /// How many rows there were by then. Not after a copy of everything from it.
    at: [Option<u32>; 3],
    /// What was written without a name by the time that its server was seen so, or later
    /// while it was. That is told of for good, wherever this one stands and whatever it
    /// has copied since: none of this excuses it.
    told: BTreeSet<u32>,
    /// What the server had named and this one had not read, which the reset took out of
    /// the log.
    unread: [BTreeSet<u32>; 3],
    /// How many rows are missing here for that: those that were written after it, see
    /// `is_of_a_reset`, and those that were unread.
    missing: [usize; 2],
}

/// Why nobody saw a row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Nobody {
    /// The connection was led to another server first, or the look could not be made.
    Looked,
    /// The log was gone before anybody looked.
    HadTheLog,
    /// It is on a server whose log is in question, which 0.1.9 copied without one: the
    /// status asks an operator, whichever server answers, and nobody has answered.
    Answered,
}

/// What was written without a name and nobody saw: see `docs/limitations.md`. Each of
/// these is a fact about the row, and none is that it is missing.
#[derive(Default)]
struct Unseen {
    /// Every row that was written without a name.
    nameless: BTreeSet<u32>,
    /// The rows of each file that a look went through or a stream opened, all of them.
    read: BTreeSet<u32>,
    /// Those written before the connection was led to another server.
    left: BTreeSet<u32>,
    /// Those in the log of a server when a look at it could not be made or told nothing.
    failed: BTreeSet<u32>,
    /// Those whose log was started over or reset before anybody had looked at it.
    gone: BTreeSet<u32>,
    /// Those that 0.1.9 gets in a look that begins with all that this one has, and that
    /// did not come here in the same look nor since.
    given: BTreeSet<u32>,
    /// Those that were here once: they were seen.
    came: BTreeSet<u32>,
    /// How many times a row was missing here for that.
    missing: usize,
}

impl Unseen {
    /// Which of the two it is, by the facts. Not where anybody could have seen it, and
    /// not where 0.1.9 gets it from the same state.
    fn has(&self, row: u32, told: &BTreeSet<u32>) -> Option<Nobody> {
        let was_seen = told.contains(&row)
            || self.read.contains(&row)
            || self.given.contains(&row)
            || self.came.contains(&row);
        if was_seen || !self.nameless.contains(&row) {
            None
        } else if self.left.contains(&row) || self.failed.contains(&row) {
            Some(Nobody::Looked)
        } else {
            self.gone.contains(&row).then_some(Nobody::HadTheLog)
        }
    }

    fn is_read(&mut self, file: &File) {
        self.read.extend(file.events.iter().map(|event| event.row));
    }
}

/// How a look came to its end.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum End {
    CaughtUp,
    Copied,
    Asked,
    Waits,
    /// It ends in an error each time. Whether the log has the last file that was read,
    /// as it was: then there is nothing to be asked.
    Fails(bool),
}

/// A mirror of release 0.1.9.
#[derive(Clone, Default)]
struct Before {
    applied: MysqlGtidSet,
    rows: BTreeSet<u32>,
    heads: Vec<LogHead>,
    proven: bool,
    /// Whether it was the first file that made it ask.
    is_told_at_once: bool,
}

/// What 0.1.9 finds in a file that a stream opened.
enum Reopened {
    Fine,
    StartedOver(Option<LogHead>),
    Further(LogHead),
}

impl Before {
    fn copies(&mut self, server: &Server) {
        *self = Self {
            applied: server.committed(),
            rows: server.visible(),
            ..Self::default()
        };
    }

    /// `log_opened_by_name`, as it was.
    fn opened(&mut self, opened: LogHead, first: bool) -> Reopened {
        const HEADS: usize = 4;
        let of_this = |head: &&LogHead| head.sent_by == opened.sent_by;
        let last = self.heads.iter().rfind(of_this).cloned();
        let known = self
            .heads
            .iter()
            .position(|head| head.sent_by == opened.sent_by && head.file == opened.file);
        if let Some(known) = known {
            if self.heads[known].begun == opened.begun {
                self.proven = true;
            } else if self.proven {
                return Reopened::StartedOver(None);
            } else {
                self.heads[known] = opened;
            }
            return Reopened::Fine;
        }
        let read = self.heads.iter().filter(of_this);
        let first_read = read.map(|head| crate::log_order(&head.file, 0)).min();
        if first_read.is_some_and(|read| crate::log_order(&opened.file, 0) < read) {
            return Reopened::StartedOver(last);
        }
        if let Some(last) = last.filter(|_| first && self.proven) {
            return Reopened::Further(last);
        }
        self.heads.push(opened);
        let excess = self.heads.len().saturating_sub(HEADS);
        self.heads.drain(..excess);
        Reopened::Fine
    }

    /// `history_is_gone`, as it was. `None` where it could not ask.
    fn is_gone(&self, server: &Server, last: Option<&LogHead>, further: bool) -> Option<bool> {
        let begun = |last: &LogHead| server.file(&last.file).map(|file| file.begun);
        let another = last.is_some_and(|last| begun(last).is_some_and(|now| now != last.begun));
        if further && !another {
            return Some(false);
        }
        let here = self.applied.minus(&self.applied.minus(&server.committed()));
        if here.minus(&set(&server.purged)).is_empty() {
            return Some(false);
        }
        let Some(last) = last.filter(|_| !further) else {
            return Some(true);
        };
        server
            .rights
            .then(|| begun(last).is_none_or(|now| now != last.begun))
    }

    /// One cycle. A stream that is `cut` opened so many files, and applied that.
    fn looks(
        &mut self,
        server: &Server,
        is_split: bool,
        cut: Option<(usize, &MysqlGtidSet)>,
    ) -> End {
        if !self.applied.minus(&server.committed()).is_empty() {
            return End::Waits;
        }
        // The server refuses the stream, and that costs a copy at each look: seen on
        // 0.1.9 itself against MySQL 8.4, in four cycles of four with ON_PERMISSIVE and
        // with OFF_PERMISSIVE, each of which copied everything and ended in an error.
        if server.mode != ON {
            if cut.is_none() {
                self.copies(server);
            }
            return End::Copied;
        }
        if !set(&server.purged).minus(&self.applied).is_empty() {
            if cut.is_none() {
                self.copies(server);
            }
            return End::Copied;
        }
        let mut files = server.files.iter();
        let first = files
            .rposition(|file| set(&file.before).minus(&self.applied).is_empty())
            .expect("nothing that is needed is gone");
        let files = server.files[first..].iter().enumerate();
        for (index, file) in files.take(cut.map_or(usize::MAX, |(opened, _)| opened)) {
            let mut head = server.head_of(file);
            head.begun += u32::from(is_split && index == 0);
            let (last, further) = match self.opened(head.clone(), index == 0) {
                Reopened::Fine => (None, None),
                Reopened::StartedOver(last) => (last, Some(false)),
                Reopened::Further(last) => (Some(last), Some(true)),
            };
            if let Some(further) = further {
                match self.is_gone(server, last.as_ref(), further) {
                    None => {
                        let is_there = last.is_some_and(|last| {
                            let file = server.file(&last.file);
                            file.is_some_and(|file| file.begun == last.begun)
                        });
                        return End::Fails(is_there);
                    }
                    Some(true) => {
                        self.is_told_at_once = index == 0;
                        return End::Asked;
                    }
                    Some(false) if further => {
                        self.opened(head, false);
                    }
                    Some(false) => {
                        self.heads = vec![head];
                        self.proven = false;
                    }
                }
            }
            for event in &file.events {
                let Some((of, number)) = event.name else {
                    if cut.is_none() {
                        self.copies(server);
                    }
                    return End::Copied;
                };
                let is_read = cut.is_none_or(|(_, read)| read.contains(sid(of), None, number));
                if is_read && !self.applied.contains(sid(of), None, number) {
                    let added = self.applied.add_event(sid(of), None, number);
                    added.expect("a name");
                    self.rows.insert(event.row);
                }
            }
        }
        End::CaughtUp
    }
}

#[allow(clippy::struct_excessive_bools)] // independent facts of one run
struct Simulation {
    seed: u64,
    told: bool,
    step: usize,
    rng: Rng,
    clock: u32,
    /// How often a second passes before the next file is begun, and how often
    /// the clock was set back by then.
    passes: u64,
    back: u64,
    row: u32,
    servers: [Server; 3],
    /// The one the connection leads to.
    led_to: usize,
    directory: tempfile::TempDir,
    metadata: MetaStore,
    runtime: tokio::runtime::Runtime,
    rows: BTreeSet<u32>,
    /// Of transactions that were read and are not stored yet, as those of a quarter of a
    /// second are stored at once. A crash loses them, and not the files that were opened.
    /// One seed in ten does so: the others are as they were when they were red.
    batch: Vec<u32>,
    reads_in_batches: bool,
    /// How many steps are left before the look ends that way.
    fuse: Option<(u64, bool)>,
    /// The rows whose transactions were refused, each of which is copied once.
    refused: BTreeSet<(usize, u32)>,
    /// How many histories there were, and which one the rows here are of.
    histories: u32,
    taken: u32,
    /// The mirror of 0.1.9, and whether it is to be made like this one, which was
    /// copied since.
    before: Before,
    /// The same by itself: it is never made like this one, but copied where an operator
    /// has everything copied. `None` before its first copy.
    alone: Option<Before>,
    is_alone_asked: bool,
    /// It copies in this look: at the same moment where this one does so too.
    is_alone_copying: bool,
    alone_copies: usize,
    /// What the copies for a mode that was seen are held to.
    bill: Bill,
    resets: Resets,
    unseen: Unseen,
    /// The row that is stored, and whose position is not yet.
    unrecorded: Option<u32>,
    /// Which server wrote each row.
    written_by: Vec<usize>,
    /// The copies of everything by cause, those that go on with one that was cut short
    /// left out, and all of them while nobody answers what 0.1.9 asks.
    by_cause: [usize; 4],
    goes_on_with_one: bool,
    /// The mode was read in this look, and it is owed for.
    is_noted: bool,
    /// In the log of which server this one stood when the look began.
    stood_at: Option<usize>,
    /// Somebody has everything copied from this server.
    is_ordered: bool,
    /// What the server had not of all rows there were when everything was copied from it,
    /// and the same for each table when that was copied last.
    lacked: BTreeSet<u32>,
    lacked_in: [BTreeSet<u32>; TABLES.len()],
    /// How many of them 0.1.9 has kept by itself: see `docs/limitations.md`.
    kept_alone: usize,
    is_apart: bool,
    /// Why this look has copied, and whether it asked, and that before a copy.
    copied: Vec<Why>,
    asked: Option<bool>,
    /// The row that a look has found without a name.
    found: Option<u32>,
    /// How many files it has opened.
    opened: usize,
    /// A clone sends the stream, and the looks are at the source.
    is_split: bool,
    /// It did since the last copy.
    is_cloned: bool,
    /// The log changed while the last look was opening it.
    has_changed: bool,
    /// The server as it is by then, for as long as the stream sends what it had.
    later: Option<Server>,
    /// The servers purge their files at once.
    is_managed: bool,
    /// There is always a second connection, and time enough.
    is_steady: bool,
    /// When each server was last seen without `gtid_mode = ON`, when the last copy of
    /// everything from it came to its end, and when a table was last copied alone.
    now: u32,
    seen: [u32; 3],
    whole: [u32; 3],
    repaired: u32,
    /// And when a copy of everything was begun last.
    begun: u32,
    /// What the server had written without a name when it was seen, or while it was.
    promised: BTreeSet<u32>,
    /// What it had when the mirror had caught up last, and stood behind that.
    passed: BTreeSet<u32>,
    is_seen: [bool; 3],
    /// Nothing but writes, modes, files, purges and switches, of servers that keep
    /// their logs.
    is_plain: bool,
    /// The last copy came to its end without the rows of the table that has no
    /// key, and whether that one cannot be read for now, and any copy can.
    deferred: bool,
    busy: Option<bool>,
    copies: usize,
    more: usize,
    questions: usize,
    /// Those before a copy about a server that has numbered nothing again.
    needless: usize,
}

impl Simulation {
    #[allow(clippy::too_many_lines)] // one field after the other
    fn new(seed: u64, told: bool) -> Self {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let directory = tempfile::tempdir().expect("workspace");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("metadata");
        metadata
            .upsert_database(DATABASE, "app", b"unused", NOW)
            .expect("a database");
        for table in TABLES {
            metadata
                .upsert_snapshot_table(DATABASE, table, None, None)
                .expect("a table");
        }
        let passes = [100, 60, 15][rng.index(3)];
        let back = [0, 0, 10, 30][rng.index(4)];
        let servers = [0, 1, 2].map(|id| Server {
            id,
            mode: ON,
            files: Vec::new(),
            logged: Names::new(),
            executed: Names::new(),
            purged: Names::new(),
            in_flight: None,
            history: 0,
            rows: BTreeSet::new(),
            named: BTreeMap::new(),
            nameless: BTreeSet::new(),
            next: 1,
            rights: true,
            full: false,
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let numbers = [1, if rng.chance(50) { 1 } else { 4 }, 2];
        let mut simulation = Self {
            seed,
            told,
            step: 0,
            rng,
            clock: 100,
            passes,
            back,
            row: 0,
            servers,
            led_to: 0,
            directory,
            metadata,
            runtime,
            rows: BTreeSet::new(),
            batch: Vec::new(),
            reads_in_batches: seed % 10 == 7,
            fuse: None,
            refused: BTreeSet::new(),
            histories: 0,
            taken: 0,
            before: Before::default(),
            alone: None,
            is_alone_asked: false,
            is_alone_copying: false,
            alone_copies: 0,
            bill: Bill::default(),
            resets: Resets::default(),
            unseen: Unseen::default(),
            unrecorded: None,
            written_by: vec![0],
            by_cause: [0; 4],
            goes_on_with_one: false,
            is_noted: false,
            stood_at: None,
            is_ordered: false,
            lacked: BTreeSet::new(),
            lacked_in: Default::default(),
            kept_alone: 0,
            is_apart: true,
            copied: Vec::new(),
            asked: None,
            found: None,
            opened: 0,
            is_split: false,
            is_cloned: false,
            has_changed: false,
            later: None,
            is_managed: false,
            is_steady: false,
            now: 0,
            seen: [0; 3],
            whole: [0; 3],
            repaired: 0,
            begun: 0,
            promised: BTreeSet::new(),
            passed: BTreeSet::new(),
            is_seen: [false; 3],
            is_plain: true,
            deferred: false,
            busy: None,
            copies: 0,
            more: 0,
            questions: 0,
            needless: 0,
        };
        for id in [2, 1, 0] {
            simulation.begin_file(id, "bin", numbers[id]);
        }
        simulation
    }

    fn tell(&self, what: impl FnOnce() -> String) {
        if self.told {
            println!("{:4} {}", self.step, what());
        }
    }

    fn fail(&self, why: &str) -> ! {
        panic!(
            "seed {} step {}: {why}; replay with PINTAIL_PLACE_SIM_SEED={}",
            self.seed, self.step, self.seed
        );
    }

    fn server(&self) -> &Server {
        &self.servers[self.led_to]
    }

    /// Any number of steps can fall into one second, and the clock can be set
    /// back.
    fn begin_file(&mut self, id: usize, base: &'static str, number: u32) {
        self.clock += u32::from(self.rng.chance(self.passes));
        if self.rng.chance(self.back) {
            let seconds = 1 + self.rng.below(5);
            self.clock -= u32::try_from(seconds).expect("small").min(self.clock - 1);
        }
        let server = &mut self.servers[id];
        // Every commit in the last one ends first.
        server.in_flight = None;
        server.files.push(File {
            base,
            number,
            begun: self.clock,
            before: server.logged.clone(),
            events: Vec::new(),
        });
        let (name, clock) = (server.last().name(), self.clock);
        self.tell(|| format!("{name} on {id} at {clock}"));
    }

    fn length(&mut self) -> u64 {
        100 + 10 * self.rng.below(4)
    }

    fn write(&mut self, named: bool) {
        self.row += 1;
        self.written_by.push(self.led_to);
        let (row, length) = (self.row, self.length());
        let server = &mut self.servers[self.led_to];
        // A server names all of its own, or none, but where it lets a session
        // choose.
        let named = match server.mode {
            ON => true,
            2 => named,
            _ => false,
        };
        let name = named.then_some((server.id, server.next));
        server.next += u64::from(named);
        server.log(name, row, length);
        if !named {
            self.unseen.nameless.insert(row);
        }
        if self.is_seen[self.led_to] && !named {
            self.promised.insert(row);
            self.resets.told.insert(row);
        }
        self.tell(|| format!("row {row} on {} as {name:?}", self.led_to));
    }

    fn next_file(&mut self) {
        let last = self.server().last();
        let (base, number) = (last.base, last.number + 1);
        self.begin_file(self.led_to, base, number);
    }

    fn step_mode(&mut self, up: bool) {
        let server = &mut self.servers[self.led_to];
        let to = if up {
            server.mode + 1
        } else {
            server.mode.wrapping_sub(1)
        };
        if to > ON {
            return;
        }
        server.mode = to;
        self.is_seen[self.led_to] &= to != ON;
        self.tell(|| format!("gtid_mode = {} on {}", MODES[to], self.led_to));
        self.next_file();
    }

    fn purge(&mut self) {
        self.next_file();
        let last = self.server().files.len() - 1;
        let kept = 1 + self.rng.index(last + 1).min(last);
        let gone = if self.rng.chance(50) {
            last
        } else {
            last + 1 - kept
        };
        self.purges(gone);
    }

    /// The first files are `gone`.
    fn purges(&mut self, gone: usize) {
        let server = &mut self.servers[self.led_to];
        let events = server.files.drain(..gone).flat_map(|file| file.events);
        server.purged.extend(events.filter_map(|event| event.name));
        self.tell(|| format!("{gone} files purged"));
    }

    /// As managed servers are run: a new file every few minutes, and the ones before
    /// it are purged as soon as nobody reads them.
    fn purges_at_once(&mut self) {
        self.next_file();
        self.purges(self.server().files.len() - 1);
    }

    /// Where a log that is started over begins. The number this mirror stands
    /// at matters most.
    fn anew(&mut self, id: usize) -> (&'static str, u32) {
        let last = self.servers[id].last();
        let (base, number) = (last.base, last.number);
        let place = self.metadata.log_place(DATABASE).expect("the place");
        let stands = place.and_then(|place| place.file.rsplit_once('.')?.1.parse().ok());
        match self.rng.below(6) {
            0 => (base, number),
            1 => (base, stands.unwrap_or(number)),
            2 => (base, 1),
            3 => (base, number + 5),
            4 => (base, stands.unwrap_or(number) + 1),
            _ => (if base == "bin" { "log" } else { "bin" }, 1),
        }
    }

    /// What it holds without a name is in no log of that server any more.
    fn loses_its_log(&mut self, id: usize) {
        let events = self.servers[id].files.iter().flat_map(|file| &file.events);
        let nameless = events.filter(|event| event.name.is_none());
        self.unseen.gone.extend(nameless.map(|event| event.row));
    }

    /// The log is started over, at any number or under another name, and the
    /// server told of the history it had.
    fn start_over(&mut self, id: usize) {
        self.is_plain = false;
        let (base, number) = self.anew(id);
        self.tell(|| format!("the log of {id} is started over"));
        self.loses_its_log(id);
        let server = &mut self.servers[id];
        server.in_flight = None;
        server.files.clear();
        server.logged.clear();
        server.purged = server.executed.clone();
        self.begin_file(id, base, number);
    }

    /// The server is reset and its history not put back, or only what it had
    /// from others: it goes on writing, and gives each number out again, up to
    /// those the mirror has and past.
    fn reset(&mut self) {
        let id = self.led_to;
        if self.server().mode != ON {
            return;
        }
        self.is_plain = false;
        self.resets.at[id] = Some(self.row);
        self.loses_its_log(id);
        let (base, number) = self.anew(id);
        let server = &mut self.servers[id];
        let own = server.named.iter().filter(|((of, _), _)| *of == id);
        let own = own.map(|(_, row)| *row);
        self.resets.unread[id].extend(own.filter(|row| !self.rows.contains(row)));
        let last = std::mem::replace(&mut server.next, 1);
        let mut others = std::mem::take(&mut server.executed);
        others.retain(|(whose, _)| *whose != id);
        if self.rng.chance(50) {
            // One more than came here.
            let next = others.last().map(|(whose, number)| (*whose, number + 1));
            others.extend(next);
        }
        server.in_flight = None;
        server.files.clear();
        server.logged.clear();
        server.named.retain(|name, _| others.contains(name));
        server.purged = others.clone();
        server.executed = others;
        self.histories += 1;
        server.history = self.histories;
        self.tell(|| format!("{id} is reset"));
        self.begin_file(id, base, number);
        for _ in 0..last + self.rng.below(4) {
            if self.rng.chance(40) {
                self.next_file();
            }
            self.write(true);
        }
        if self.rng.chance(50) {
            self.purge();
        }
    }

    /// The server crashes, and what it wrote last without a name is not in its
    /// log any more. Where the log is not synchronized its tables keep it.
    fn lose_the_end(&mut self) {
        self.is_plain = false;
        let kept = self.rng.chance(50);
        let server = &mut self.servers[self.led_to];
        let events = &mut server.files.last_mut().expect("a file").events;
        while let Some(event) = events.pop_if(|event| event.name.is_none()) {
            server.nameless.remove(&event.row);
            if !kept {
                server.rows.remove(&event.row);
            }
        }
        self.tell(|| "the end of the log is lost".to_owned());
        self.next_file();
    }

    /// Another server gets what this one has. One that takes transactions without a name
    /// gets all of them. One with `ON` reads by their names: from the last file before
    /// which it has all that is named, and up to the first without a name from there on.
    /// Measured on MySQL 8.0 and 8.4 with `AUTO_POSITION`: those in the files before that
    /// one, purged or not, are passed over without an error, and at one from there on it
    /// stops with error 13114.
    fn replicate(&mut self, to: usize) {
        let from = self.led_to;
        let same = self.servers[from].history == self.servers[to].history;
        self.servers[from].in_flight = None;
        let has = self.servers[to].executed.clone();
        let files = &self.servers[from].files;
        // Where there is none, what it needs was purged.
        let first = match self.servers[to].mode {
            ON => files.iter().rposition(|file| file.before.is_subset(&has)),
            _ => Some(0),
        };
        let first = first.filter(|_| same).unwrap_or(files.len());
        let files = files.iter().skip(first);
        let events = files.flat_map(|file| &file.events).cloned();
        for event in events.collect::<Vec<_>>() {
            let server = &self.servers[to];
            let has = event
                .name
                .is_some_and(|name| server.executed.contains(&name));
            if event.name.is_none() && server.mode == ON {
                self.tell(|| format!("{to} stops at row {}, which has no name", event.row));
                return;
            }
            if has || server.rows.contains(&event.row) {
                continue;
            }
            let length = self.length();
            self.servers[to].log(event.name, event.row, length);
        }
        if same
            && self.servers[from]
                .executed
                .is_subset(&self.servers[to].executed)
        {
            return;
        }
        // What it needs was purged, or was reset: it is set up from a backup.
        let from = self.servers[from].clone();
        self.start_over(to);
        let to = &mut self.servers[to];
        if !same {
            to.executed.clear();
            to.rows.clear();
            to.named.clear();
            to.nameless.clear();
            to.history = from.history;
            to.next = 1;
        }
        to.executed.extend(from.executed);
        to.rows.extend(from.rows);
        to.named.extend(from.named);
        to.nameless.extend(from.nameless);
        to.purged = to.executed.clone();
        let own = to.executed.iter().filter(|(whose, _)| *whose == to.id);
        to.next = own
            .map(|(_, number)| number + 1)
            .max()
            .unwrap_or(1)
            .max(to.next);
    }

    fn is_told_of_what_came(&mut self, id: usize) {
        if self.is_seen[id] {
            self.is_told_of(id);
        }
    }

    fn leads_to(&mut self, to: usize) {
        if to != self.led_to {
            self.unseen.left.extend(&self.unseen.nameless);
        }
        self.led_to = to;
    }

    fn switch(&mut self) {
        let to = (self.led_to + 1 + self.rng.index(2)) % 3;
        self.replicate(to);
        self.is_told_of_what_came(to);
        self.leads_to(to);
        self.tell(|| format!("led to {to}"));
    }

    /// Several servers answer at the address, in turn, and nobody writes. Each
    /// can have something the others lack, and more is not to be copied.
    fn answer_in_turn(&mut self) {
        // What only some of them have can be missing: see `docs/limitations.md`.
        self.is_plain = false;
        let first = self.led_to;
        let turn = if self.rng.chance(50) { 2 } else { 3 };
        for next in 1..turn {
            self.replicate((first + next) % 3);
            self.is_told_of_what_came((first + next) % 3);
        }
        for next in 1..turn {
            // What the last ones brought is with the first ones too.
            self.leads_to((first + next) % 3);
            for other in 0..turn {
                let other = (first + other) % 3;
                if other != self.led_to {
                    self.replicate(other);
                    self.is_told_of_what_came(other);
                }
            }
        }
        // One table can be without its rows all the time, or none is: each that
        // comes by itself is another reason to copy.
        self.busy = Some(self.rng.chance(30));
        for next in 0..4 * turn {
            self.leads_to((first + next) % 3);
            if next % 3 >= turn {
                continue;
            }
            self.tell(|| format!("{} answers", self.led_to));
            let _ends = self.ends_well();
        }
        self.busy = None;
    }

    /// The marks an earlier release does not know are not there after it.
    fn as_an_earlier_release_leaves_it(&mut self) {
        // All that is owed is owed again then.
        let owed = self.metadata.servers_owed_for(DATABASE).expect("read");
        for mark in [SourceMark::Place, SourceMark::UnnamedOn] {
            self.mark(mark, None);
        }
        // Which costs one copy.
        self.now += u32::from(!owed.is_empty());
        self.begun = self.now;
        for known in owed {
            let again = self.metadata.owe_for_server(DATABASE, &known.server);
            again.expect("a debt");
            let of = SERVERS.iter().position(|name| *name == known.server);
            self.bill.is_seen(of.expect("one of them"), Sight::Back);
        }
        self.is_plain = false;
        self.tell(|| "the place was not recorded".to_owned());
    }

    fn whole(&self, table: usize) -> bool {
        let tables = self.metadata.tables(DATABASE).expect("the tables");
        let mut tables = tables.iter();
        tables.any(|row| row.name == TABLES[table] && row.copy_complete)
    }

    fn unfinished(&self) -> Vec<usize> {
        (0..TABLES.len())
            .filter(|table| !self.whole(*table))
            .collect()
    }

    fn applied(&self) -> MysqlGtidSet {
        let record = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        let applied = record.expect("a position").gtid_set.expect("by name");
        MysqlGtidSet::parse(&applied).expect("names")
    }

    /// One more step of a look is done.
    fn tick(&mut self) -> Result<(), Ended> {
        match &mut self.fuse {
            Some((0, crash)) => {
                let crash = *crash;
                self.fuse = None;
                self.tell(|| if crash { "crash" } else { "cut" }.to_owned());
                Err(if crash { Ended::Crash } else { Ended::Off })
            }
            Some((left, _)) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Whether the tables may be read from the server, as the guard says it.
    fn admits(&mut self) -> Result<bool, Ended> {
        self.tick()?;
        let id = self.led_to;
        let known = Known::of(&self.metadata, DATABASE).expect("what is known");
        let applied = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        let Some(_) = applied else {
            // Every table is empty by now.
            return Ok(true);
        };
        if self.is_still_asked_about()? {
            return Ok(false);
        }
        if !self.applied().minus(&self.server().committed()).is_empty() {
            self.tell(|| "waits: the server lacks transactions".to_owned());
            return Ok(false);
        }
        let mut server = self.servers[id].clone();
        let answer = guard::another_history(&mut server, &known, SERVERS[id]);
        let another = self.runtime.block_on(answer);
        self.tick()?;
        if let Some(why) = another {
            return self.asks(why, true).map(|()| false);
        }
        guard::passed(&self.metadata, DATABASE, Some(SERVERS[id])).expect("it passed");
        Ok(true)
    }

    /// The stream, or the copy that would be made `before_a_copy`, ends there.
    fn asks(&mut self, why: String, before_a_copy: bool) -> Result<(), Ended> {
        self.tell(|| format!("asks an operator, before a copy {before_a_copy}: {why}"));
        if before_a_copy && !self.has_numbered_again() {
            self.needless += 1;
            if !self.is_like_a_reset() {
                self.fail("somebody is asked about a server that is what it was");
            }
        }
        guard::doubt_by_log(&self.metadata, DATABASE, Some(SERVERS[self.led_to]), why)
            .expect("a doubt");
        self.asked = Some(before_a_copy);
        self.is_no_secret(self.led_to);
        self.questions += 1;
        self.tick()
    }

    /// Whether a number that was read here is another transaction's there.
    fn has_numbered_again(&self) -> bool {
        let applied = self.applied();
        let mut named = self.server().named.iter();
        named.any(|((of, number), row)| {
            applied.contains(sid(*of), None, *number) && !self.rows.contains(row)
        })
    }

    /// Whether the log was started over, and has by now what was read here from
    /// another server, or a clone has sent a stream since the last copy. No answer of
    /// the server tells that from a reset.
    fn is_like_a_reset(&self) -> bool {
        let server = self.server();
        let mut logged = server.logged.iter();
        let applied = self.applied();
        self.is_cloned || logged.any(|(of, number)| applied.contains(sid(*of), None, *number))
    }

    fn is_answerable(&self) -> bool {
        let known = Known::of(&self.metadata, DATABASE).expect("what is known");
        known.doubt_of(SERVERS[self.led_to]).is_none()
    }

    /// Whether the question about the server is open still, as every look finds
    /// out before it does anything.
    fn is_still_asked_about(&mut self) -> Result<bool, Ended> {
        let id = self.led_to;
        let known = Known::of(&self.metadata, DATABASE).expect("what is known");
        let Some(doubted) = known.doubt_of(SERVERS[id]) else {
            return Ok(false);
        };
        let mut server = self.servers[id].clone();
        let taken_back = guard::takes_it_back(&mut server, doubted);
        let taken_back = self.runtime.block_on(taken_back);
        self.tick()?;
        self.tell(|| format!("was asked about, and that is taken back: {taken_back}"));
        if taken_back {
            self.metadata
                .server_is_not_doubted(DATABASE, SERVERS[id])
                .expect("taken back");
        }
        Ok(!taken_back)
    }

    /// The position is lost: everything is copied, if the server is let pass.
    fn recovers(&mut self, why: Why) -> Result<bool, Ended> {
        self.tell(|| format!("cannot go on: {why:?}"));
        if !self.admits()? {
            return Ok(false);
        }
        self.copies_everything(why)?;
        self.look()
    }

    /// Copies everything, as `begin_resnapshot` and the copy after it do.
    fn copies_everything(&mut self, why: Why) -> Result<(), Ended> {
        self.tell(|| format!("copies: {why:?}"));
        self.tick()?;
        let id = self.led_to;
        self.counts(why);
        self.copied.push(why);
        self.is_apart = true;
        self.metadata
            .begin_resnapshot(DATABASE, Some(SERVERS[self.led_to]), NOW)
            .expect("begin");
        self.taken = self.server().history;
        self.is_cloned = self.is_split;
        self.now += 1;
        (self.repaired, self.begun) = (self.now, self.now);
        if let Why::Nameless(row) = why {
            self.refused.insert((id, row));
        }
        self.rows.clear();
        self.deferred = false;
        self.tick()?;
        let locked = self.busy != Some(true) && self.rng.chance(70);
        let unnamed = self.server().mode != ON;
        let owed = self
            .metadata
            .owed_while_copying(DATABASE, SERVERS[id], unnamed)
            .expect("what is owed");
        if locked {
            self.servers[id].in_flight = None;
        }
        // Without the lock it writes on until it is asked, and the rows are read
        // after that.
        if !locked && !unnamed {
            for _ in 0..self.rng.below(3) {
                if self.rng.chance(40) {
                    self.next_file();
                }
                self.write(true);
            }
        }
        self.goes_on_alone_meanwhile();
        let server = self.server();
        let (file, position) = (server.last().clone(), server.last().end());
        let (executed, visible) = (server.committed(), server.visible());
        let place = LogPlace {
            server: SERVERS[id].to_owned(),
            file: file.name(),
            position,
            begun: (file.begun, server.number()),
        };
        let rights = server.rights;
        // In the order the copy writes them.
        self.mark(SourceMark::UnnamedOn, owed.as_deref());
        if unnamed {
            self.sees(id);
            self.bill.is_seen(id, Sight::Copy);
        }
        self.tick()?;
        if rights {
            self.mark(SourceMark::Place, Some(&place.encoded()));
            self.tick()?;
        }
        let at = rights.then_some(&place);
        self.metadata
            .insert_snapshot_checkpoint_if_absent(
                DATABASE,
                "gtid",
                Some(&executed.to_string()),
                at.map(|place| place.file.as_str()),
                at.map(|place| place.position),
                NOW,
            )
            .expect("a position");
        // One without a key is copied only under the lock.
        let deferred = !locked && self.busy.unwrap_or_else(|| self.rng.chance(40));
        for table in 0..TABLES.len() {
            self.tick()?;
            if !deferred || table != KEYLESS {
                self.has_copied(table, &visible);
            }
        }
        self.metadata
            .settle_after_a_copy(DATABASE)
            .expect("the copy has come to its end");
        self.deferred = deferred;
        self.copies += 1;
        self.now += 1;
        self.whole[id] = self.now;
        self.bill.is_whole(id);
        self.resets.at[id] = None;
        self.resets.unread.iter_mut().for_each(|unread| {
            unread.retain(|row| !visible.contains(row));
        });
        self.lacked = (1..=self.row)
            .filter(|row| !visible.contains(row))
            .collect();
        if !deferred {
            self.is_level();
        }
        if unnamed {
            self.sees(id);
        }
        self.tick()
    }

    /// One of the tables is whole, with the rows that were `visible`.
    fn has_copied(&mut self, table: usize, visible: &BTreeSet<u32>) {
        self.lacked_in[table] = (1..=self.row)
            .filter(|row| table_of(*row) == table && !visible.contains(row))
            .collect();
        self.rows.retain(|row| table_of(*row) != table);
        let rows = visible.iter().filter(|row| table_of(**row) == table);
        self.rows.extend(rows);
        self.metadata
            .finish_table_resnapshot(DATABASE, TABLES[table], "streaming")
            .expect("whole");
        self.deferred &= table != KEYLESS;
        self.tell(|| format!("{} is whole, from {}", TABLES[table], self.led_to));
    }

    /// Copies one of the tables from whoever answers.
    fn repairs(&mut self, table: usize) -> Result<(), Ended> {
        if self.busy == Some(true) && table == KEYLESS {
            // It waits for the lock again, and nothing is read or changed.
            return Ok(());
        }
        if !self.admits()? {
            return Ok(());
        }
        self.tell(|| format!("repairs {}", TABLES[table]));
        self.is_plain = false;
        self.is_apart |= !self.unfinished().is_empty();
        self.metadata
            .begin_table_resnapshot(DATABASE, TABLES[table])
            .expect("begin");
        self.tick()?;
        let id = self.led_to;
        let unnamed = self.server().mode != ON;
        self.metadata
            .a_table_comes_from(DATABASE, SERVERS[id], unnamed)
            .expect("what is owed");
        self.now += 1;
        self.repaired = self.now;
        if unnamed {
            self.sees(id);
            self.bill.is_seen(id, Sight::Table);
        }
        self.bill.has_a_table_from(id);
        self.tick()?;
        let visible = self.server().visible();
        self.has_copied(table, &visible);
        // The other one repairs it as well.
        let rows = &mut self.before.rows;
        rows.retain(|row| table_of(*row) != table);
        rows.extend(visible.iter().filter(|row| table_of(**row) == table));
        if let Some(alone) = &mut self.alone {
            alone.rows.retain(|row| table_of(*row) != table);
            let copied = visible.iter().filter(|row| table_of(**row) == table);
            alone.rows.extend(copied);
        }
        self.tick()
    }

    fn mark(&self, mark: SourceMark, value: Option<&str>) {
        self.metadata
            .set_source_mark(mark, DATABASE, value)
            .expect("a mark");
    }

    /// The server was found without `gtid_mode = ON`, or refuses to send what it wrote
    /// then.
    fn sees(&mut self, id: usize) {
        self.now += 1;
        self.seen[id] = self.now;
        let server = &self.servers[id];
        self.is_seen[id] = server.mode != ON;
        self.promised
            .extend(server.nameless.difference(&self.passed));
        self.is_told_of(id);
    }

    /// A sight tells of all that the server has and that was ever written without a name:
    /// a row can be there still, and in its log no more.
    fn is_told_of(&mut self, id: usize) {
        let there = &self.unseen.nameless & &self.servers[id].rows;
        self.resets.told.extend(there);
    }

    /// The mode is read at each opening, whatever else it is waited for.
    fn sees_the_mode(&mut self) -> Result<bool, Ended> {
        let is_down = self.server().mode != ON;
        if is_down {
            self.tell(|| "waits for gtid_mode".to_owned());
            self.owe()?;
        }
        Ok(is_down)
    }

    fn owe(&mut self) -> Result<(), Ended> {
        let id = self.led_to;
        self.metadata
            .owe_for_server(DATABASE, SERVERS[id])
            .expect("a debt");
        self.sees(id);
        self.bill.is_seen(id, Sight::Opening);
        self.is_noted = true;
        self.tick()
    }

    /// The history of the server is judged by the file it opened. Says why it is
    /// another one, and somebody has to be asked.
    fn is_another(
        &mut self,
        head: &LogHead,
        first: bool,
        applied: &MysqlGtidSet,
    ) -> Result<Option<String>, Ended> {
        let said = lineage::log_opened_by_name(&self.metadata, DATABASE, head.clone(), first);
        let Some(doubted) = said.expect("the heads") else {
            return Ok(None);
        };
        let mut server = self.server().clone();
        // It has no connection left to be asked on.
        if server.full {
            return Err(Ended::Off);
        }
        let another = guard::numbers_again(&mut server, applied, &doubted);
        let another = self.runtime.block_on(another).expect("it is asked");
        self.tell(|| format!("{another} is what comes of {doubted:?} after {applied}"));
        if another {
            return Ok(Some(doubted.why));
        }
        guard::is_known_by(&self.metadata, DATABASE, &doubted, head.clone()).expect("known");
        Ok(None)
    }

    /// One cycle. `Ok(true)` where it ends caught up.
    #[allow(clippy::too_many_lines)] // one look, in the order of its steps
    fn look(&mut self) -> Result<bool, Ended> {
        let id = self.led_to;
        self.tell(|| {
            let owed = self.metadata.servers_owed_for(DATABASE).expect("read");
            let place = self.metadata.log_place(DATABASE).expect("read");
            let owed = owed.iter().map(|owed| {
                let (by, copying) = (&owed.settled_by, &owed.copying);
                format!("{} by {by:?} {copying:?} {}", owed.server, owed.since)
            });
            let owed = owed.collect::<Vec<_>>();
            let heads = self.metadata.source_mark(SourceMark::LogHeads, DATABASE);
            format!(
                "looks at {id} from {place:?}, owed {owed:?}, has read {heads:?} full {}",
                self.servers[id].full
            )
        });
        self.servers[id].full = !self.is_steady && self.rng.chance(5);
        if self.is_still_asked_about()? {
            self.sees_the_mode()?;
            if self.rng.chance(70) {
                return Ok(false);
            }
            // A forced snapshot that names it.
            (self.alone, self.is_alone_asked) = (None, false);
            self.is_ordered = true;
            self.goes_on_alone(&self.server().clone());
            self.copies_everything(Why::Rest)?;
            return self.look();
        }
        let unfinished = self.unfinished();
        let record = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        if !unfinished.is_empty() {
            // A table that was left out is copied by itself.
            let ways = if self.deferred { 2 } else { 0 };
            match ways + self.rng.below(5 - ways) {
                _ if record.is_none() => self.copies_the_rest()?,
                0 | 1 => {
                    if !self.admits()? {
                        return Ok(false);
                    }
                    self.copies_the_rest()?;
                }
                2 | 3 => {
                    for table in unfinished {
                        self.repairs(table)?;
                    }
                    // The guard is asked again as the stream is opened.
                    if self.is_still_asked_about()? {
                        return Ok(false);
                    }
                }
                _ => {}
            }
        }
        let record = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        let record = record.expect("a position");
        let mut position =
            StreamPosition::from_checkpoint(record, SourceFlavor::Mysql).expect("a position");
        let applied = position.gtid_set.clone().expect("by name");
        if self.sees_the_mode()? {
            return Ok(false);
        }
        if !applied.minus(&self.server().committed()).is_empty() {
            self.tell(|| "waits: the server lacks transactions".to_owned());
            return Ok(false);
        }
        self.tick()?;
        if self.unfinished().is_empty() && self.bill.has_every_table() {
            // Each part of it is from one server.
            self.lacked = self.lacked_in.iter().flatten().copied().collect();
        }
        let stand = Stand::of(&self.metadata, DATABASE, SERVERS[id], &position.file)
            .expect("where it stands");
        if !set(&self.server().purged).minus(&applied).is_empty() {
            // It was purged while this one waited for the mode, and 0.1.9 has copied it.
            let is_owed = stand.owed().is_some();
            return self.recovers(if is_owed { Why::Seen } else { Why::Needed });
        }
        // The model's part of the dump: the newest file before which it had
        // nothing that is not here.
        let files = self.server().files.clone();
        let first = files
            .iter()
            .rposition(|file| set(&file.before).minus(&applied).is_empty())
            .expect("nothing that is needed is gone");
        self.tick()?;
        let as_it_was = self.server().clone();
        let changes = !self.is_steady && self.rng.chance(8);
        if changes {
            self.changes_meanwhile();
        }
        let mut row = None;
        let mut way = Way {
            from: stand.from(),
            found: Scan::Unknown,
            owed: stand.owed(),
        };
        // Whether there is a second connection to be had, and time.
        let room = self.is_steady || self.rng.chance(80);
        let begins = files[first].name();
        if let Some(from) = way.from.clone().filter(|_| room && way.owed.is_none())
            && place::is_before(&from.file, &begins)
        {
            (way.found, row) = self.scans(&from, &begins);
            self.found = row;
        }
        // The stream sends the log it has opened.
        if changes {
            self.later = Some(std::mem::replace(&mut self.servers[id], as_it_was));
        }
        let ended = self.read(&mut position, (first, way, row));
        self.is_later();
        // What it wrote since is for the next look.
        ended.map(|ended| ended && !self.has_changed)
    }

    /// The log is seen as it is by now, and no more as the stream had opened it.
    fn is_later(&mut self) {
        if let Some(later) = self.later.take() {
            self.servers[self.led_to] = later;
            self.has_changed = true;
        }
    }

    /// The log changes after the stream was opened.
    fn changes_meanwhile(&mut self) {
        self.tell(|| "between the two:".to_owned());
        match self.rng.below(5) {
            4 => self.purges_at_once(),
            0 => self.reset(),
            1 => self.start_over(self.led_to),
            2 => self.next_file(),
            _ => self.write(true),
        }
    }

    /// What is found from `from` on up to the file that the stream `begins` in,
    /// in the log as it is by now, and in which row.
    fn scans(&mut self, from: &LogPlace, begins: &str) -> (Scan, Option<u32>) {
        let server = self.servers[self.led_to].clone();
        let there = server.files.iter().position(|file| {
            file.name() == from.file
                && (file.begun, server.number()) == from.begun
                && file.can_be_read_from(from.position)
        });
        for (index, file) in server
            .files
            .iter()
            .enumerate()
            .skip(there.unwrap_or(usize::MAX))
        {
            if !place::is_before(&file.name(), begins) {
                return (Scan::Nothing, None);
            }
            self.unseen.is_read(file);
            let mut events = file.events.iter();
            let from = if Some(index) == there {
                from.position
            } else {
                0
            };
            if let Some(event) = events.find(|event| event.end > from && event.name.is_none()) {
                let refused = mysql_async::ServerError {
                    code: 1236,
                    message: "Cannot replicate anonymous transaction".to_owned(),
                    state: "HY000".to_owned(),
                };
                return (Scan::Nameless(refused.into()), Some(event.row));
            }
        }
        (Scan::Unknown, None)
    }

    /// Reads the log from the file `first` on, after what a look has `found`.
    #[allow(clippy::too_many_lines)] // one look, in the order of its steps
    fn read(
        &mut self,
        position: &mut StreamPosition,
        (first, way, found): (usize, Way, Option<u32>),
    ) -> Result<bool, Ended> {
        let id = self.led_to;
        let at_first = self.applied();
        let in_batches = self.reads_in_batches && self.rng.chance(70);
        let files = self.server().files.clone();
        let blocked = self.unfinished();
        let mut way = Some(way);
        position.sent_by = Some(SERVERS[id].to_owned());
        let mut durable = DurablePoint {
            file: position.file.clone(),
            pos: position.pos,
            floor: 0,
            carry: 0,
            stored_at_resume: 0,
            place: self.metadata.log_place(DATABASE).expect("the place"),
        };
        for (index, file) in files.iter().enumerate().skip(first) {
            let begins = index == first;
            position.goes_on_in(file.name());
            self.or_rest(position, &mut durable)?;
            let mut head = self.server().head_of(file);
            head.begun += u32::from(self.is_split && begins);
            // By all that was read, stored or not, as `is_another_history` is asked.
            let read = position.gtid_set.clone().expect("by name");
            if let Some(why) = self.is_another(&head, begins, &read)? {
                self.stores_the_batch(position, &mut durable);
                return self.asks(why, false).map(|()| false);
            }
            self.opened = index - first + 1;
            self.unseen.is_read(file);
            guard::passed(&self.metadata, DATABASE, Some(SERVERS[id])).expect("it passed");
            match way.take().map(|way| way.leads_to(&head)) {
                None | Some(Follows::GoesOn) => {}
                Some(Follows::Unseen(from)) => {
                    self.tell(|| format!("nobody knows what is after {from:?}"));
                    let there = self.servers[id].nameless.clone();
                    self.unseen.failed.extend(there);
                }
                Some(Follows::Nameless(_)) => {
                    let row = found.expect("it was found");
                    return self.refuses((row, false));
                }
                Some(Follows::Lost(_)) => {
                    self.is_later();
                    return self.recovers(Why::Seen);
                }
            }
            let before = durable.place.clone().filter(|_| begins);
            position.opened(head, before.as_ref(), begins);
            self.or_rest(position, &mut durable)?;
            for event in &file.events {
                let Some((server, number)) = event.name else {
                    // One that has a name is missing in the file it began in, and
                    // what a copy brought before is in the way to it.
                    let on_the_way = begins && file.misses_a_name(&at_first);
                    self.rest(position, &mut durable);
                    return self.refuses((event.row, on_the_way));
                };
                let applied = position.gtid_set.as_mut().expect("by name");
                if applied.contains(sid(server), None, number) {
                    continue;
                }
                let in_flight = &mut self.servers[id].in_flight;
                // Sent before its commit has ended, which it has by the time that it
                // is looked at.
                in_flight.take_if(|(name, _)| *name == (server, number));
                position.pos = event.end;
                position.close_transaction(0, None).expect("closed");
                let applied = position.gtid_set.as_mut().expect("by name");
                applied
                    .add_event(sid(server), None, number)
                    .expect("a name");
                let row = Some(event.row).filter(|row| !blocked.contains(&table_of(*row)));
                if in_batches {
                    self.batch.extend(row);
                } else {
                    self.rows.extend(row);
                    self.unrecorded = row;
                    self.tick()?;
                    self.store(position, &mut durable);
                }
                self.or_rest(position, &mut durable)?;
            }
        }
        self.rest(position, &mut durable);
        // By their names a server sends all that is missing here, in one look and
        // in the order of its log.
        let applied = position.gtid_set.as_ref().expect("by name");
        if !self.server().committed().minus(applied).is_empty() {
            self.fail("read to the end, and something is missing without a word");
        }
        // Nothing is looked at twice: the next look is from here on.
        let place = self.metadata.log_place(DATABASE).expect("the place");
        let last = files.last().expect("a file");
        if !place.is_some_and(|place| place.server == SERVERS[id] && place.file == last.name()) {
            self.fail("read to the end, and the place is another one");
        }
        Ok(true)
    }

    /// The stream ends at a transaction without a name.
    fn refuses(&mut self, (row, on_the_way): (u32, bool)) -> Result<bool, Ended> {
        self.tell(|| format!("refused at row {row}"));
        self.is_later();
        self.owe()?;
        if self.rng.chance(20) {
            // The mode is taken down again just then.
            self.step_mode(false);
            self.has_changed = true;
            // It waits for the copy that it needs, and the other one goes on.
            self.is_apart = true;
            return Ok(false);
        }
        // One that is here already was written before a copy, in the file in
        // which that was made, and is read again on the way to the place.
        let again = self.refused.contains(&(self.led_to, row)) && self.rows.contains(&row);
        if again && !on_the_way {
            self.fail(&format!("copied again for row {row}"));
        }
        self.recovers(Why::Nameless(row))
    }

    fn stores_the_batch(&mut self, position: &StreamPosition, durable: &mut DurablePoint) {
        let applied = position.gtid_set.as_ref().expect("by name");
        self.rows.extend(std::mem::take(&mut self.batch));
        if !applied.minus(&self.applied()).is_empty() {
            self.store(position, durable);
        }
    }

    fn rest(&mut self, position: &StreamPosition, durable: &mut DurablePoint) {
        self.stores_the_batch(position, durable);
        follow_the_log(&mut self.metadata, DATABASE, position, durable).expect("at rest");
    }

    /// A step that a lost connection can end: the stream comes to rest then.
    fn or_rest(
        &mut self,
        position: &StreamPosition,
        durable: &mut DurablePoint,
    ) -> Result<(), Ended> {
        self.tick().inspect_err(|ended| {
            if matches!(ended, Ended::Off) {
                self.rest(position, durable);
            }
        })
    }

    /// The checkpoint of a transaction.
    fn store(&mut self, position: &StreamPosition, durable: &mut DurablePoint) {
        let record = SnapshotCheckpointRecord {
            kind: "gtid".to_owned(),
            gtid_set: position.gtid_set.as_ref().map(ToString::to_string),
            binlog_file: Some(position.file.clone()),
            binlog_pos: Some(position.pos),
        };
        let batch = ApplyBatch::default();
        let settings = checkpoint_settings(&batch, DATABASE, &record, position, 0);
        self.metadata
            .commit_cdc_checkpoint_recording(
                DATABASE,
                &record,
                &[],
                NOW,
                None,
                None,
                &[],
                &settings,
            )
            .expect("a checkpoint");
        self.unrecorded = None;
        durable.file.clone_from(&position.file);
        durable.pos = position.pos;
        durable.place = position.place_at(&position.file, position.pos);
    }

    fn cycle(&mut self) {
        if self.is_managed && self.rng.chance(60) {
            self.purges_at_once();
        }
        if self.rng.chance(35) {
            // A stream that is stored less often comes further before it is lost.
            let most = if self.reads_in_batches { 60 } else { 18 };
            self.fuse = Some((self.rng.below(most), self.rng.chance(60)));
        }
        let _ends = self.ends_well();
    }

    /// What is kept of the server's log.
    fn kept(&self) -> ([Option<String>; 2], String) {
        let marks = [SourceMark::LogHeads, SourceMark::Place].map(|mark| {
            let value = self.metadata.source_mark(mark, DATABASE);
            value.expect("a mark")
        });
        let checkpoint = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        (marks, format!("{checkpoint:?}"))
    }

    /// The process is there again, after a crash.
    fn ends(&mut self, in_a_crash: bool) {
        self.fuse = None;
        self.batch.clear();
        if in_a_crash {
            let path = self.directory.path().join("meta.db");
            self.metadata = MetaStore::open(&path).expect("metadata");
        }
    }

    /// One look of both. Whether this mirror has caught up.
    fn ends_well(&mut self) -> bool {
        let server = self.server().clone();
        let (kept, repaired) = (self.kept(), self.repaired);
        self.has_changed = false;
        self.unrecorded = None;
        self.copied.clear();
        self.asked = None;
        self.found = None;
        self.is_noted = false;
        let place = self.metadata.log_place(DATABASE).expect("read");
        self.stood_at =
            place.and_then(|place| SERVERS.iter().position(|name| *name == place.server));
        self.is_ordered = false;
        self.opened = 0;
        self.is_split = !self.is_steady && self.rng.chance(4);
        self.is_plain &= !self.is_split;
        self.is_cloned |= self.is_split;
        let alone = (self.alone.clone(), self.is_alone_asked, self.alone_copies);
        let stood = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        let is_all = stood.is_some() && self.unfinished().is_empty();
        let same = is_all.then(|| self.as_this_one());
        self.goes_on_alone(&server);
        let was_alone_copying = self.is_alone_copying;
        let was_apart = self.is_apart;
        let was_asked = !self.is_answerable();
        let ended = self.look();
        self.ends(matches!(ended, Err(Ended::Crash)));
        if let Some(mut same) = same.filter(|_| ended.is_ok()) {
            let _ends = same.looks(&server, self.is_split, None);
            self.unseen.given.extend(&same.rows);
        }
        self.unseen.given.retain(|row| !self.rows.contains(row));
        self.unseen.came.extend(&self.rows);
        let stands = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        if ended.is_err() && (stands.is_none() || self.copied.is_empty()) {
            // Cut at the same place. A copy that has recorded its place goes on from there.
            (self.alone, self.is_alone_asked, self.alone_copies) = alone;
            let is_begun = stands.is_none() && !self.copied.is_empty();
            let applied = stands.map(|_| self.applied()).unwrap_or_default();
            if is_begun && (was_alone_copying || self.is_ordered) {
                // Both begin that copy anew, and it is the same one.
                (self.alone, self.is_alone_asked) = (None, false);
            }
            if self.alone.is_none() {
                // It has everything copied at the next look.
            } else if server.mode != ON {
                // Neither knows of the mode if it was cut before that was read.
                if self.is_noted {
                    self.goes_on_alone(&server);
                }
            } else if let Some(alone) = &mut self.alone {
                let ended = alone.looks(&server, self.is_split, Some((self.opened, &applied)));
                self.is_alone_asked |= ended == End::Asked;
            }
        }
        let by_the_first_file = self.asked == Some(false) && self.opened == 0;
        let is_all = self.copied.is_empty() && self.repaired == repaired;
        if by_the_first_file && is_all && self.kept() != kept {
            self.fail("something is kept of a server that is asked about");
        }
        let is_whole = self.unfinished().is_empty();
        if self.is_apart {
            // It is made like this one once that is whole, whatever it did.
            if !was_apart && !was_asked && !self.copied.is_empty() {
                self.compares_the_copies(&server);
            }
            if is_whole && matches!(ended, Ok(true)) {
                self.makes_them_alike();
            }
        } else if self.asked.is_none() && (was_asked && !self.is_answerable()) {
            // Neither goes on while somebody is asked.
        } else if let Ok(ended) = ended {
            self.compares(&server, ended);
        } else {
            let applied = self.applied();
            let cut = Some((self.opened, &applied));
            if self.before.looks(&server, self.is_split, cut) == End::CaughtUp {
                // It stores the rows, and the position after that: a crash or an error between
                // the two leaves the row there as well.
                self.before.rows.extend(self.unrecorded);
            }
        }
        if matches!(ended, Ok(true)) {
            self.taken = self.server().history;
            if self.found.is_some_and(|row| {
                self.server().rows.contains(&row)
                    && self.whole(table_of(row))
                    && !self.rows.contains(&row)
            }) {
                self.fail("a look has found a row, and it is not here");
            }
            self.has_what_was_seen();
            if self.unfinished().is_empty() {
                self.has_read();
                self.lacks_nothing_that_is_owed();
                self.lacks_nothing_that_is_there_alone();
            }
            self.tell(|| "caught up".to_owned());
        }
        matches!(ended, Ok(true))
    }

    fn goes_on_alone(&mut self, server: &Server) {
        self.is_alone_copying = self.alone.is_none();
        let alone = self.alone.get_or_insert_with(|| {
            let mut alone = Before::default();
            alone.copies(server);
            alone
        });
        if !self.is_alone_copying && !self.is_alone_asked {
            let ended = alone.looks(server, self.is_split, None);
            self.is_alone_asked = ended == End::Asked;
            self.is_alone_copying = ended == End::Copied;
        }
        self.alone_copies += usize::from(self.is_alone_copying);
        if self.is_alone_asked {
            self.is_no_secret(self.led_to);
        }
    }

    /// This one copies everything, and that is another copy unless it goes on with one.
    fn counts(&mut self, why: Why) {
        // To meet a transaction without a name is a sight too. One that is owed here pays
        // for that, whatever else it is made for: servers in turn are copied once each.
        let is_for_a_sight =
            matches!(why, Why::Seen | Why::Nameless(_)) || self.bill.is_owed_at(self.led_to);
        if !self.bill.begins(self.led_to, is_for_a_sight) {
            self.fail("a copy once too often for a server that was seen");
        }
        if why == Why::Seen && self.server().mode != ON {
            self.fail("a copy for a server that was seen from one that is not ON either");
        }
        if std::mem::take(&mut self.goes_on_with_one) || self.is_alone_asked {
            return;
        }
        let cause = match why {
            Why::Rest => 0,
            Why::Seen => 1,
            Why::Needed => 2,
            Why::Nameless(_) => 3,
        };
        self.by_cause[cause] += 1;
    }

    fn copies_the_rest(&mut self) -> Result<(), Ended> {
        self.goes_on_with_one = self.alone.is_some();
        self.copies_everything(Why::Rest)
    }

    /// What was written since the look began is there for the other one as well.
    fn goes_on_alone_meanwhile(&mut self) {
        let now = self.servers[self.led_to].clone();
        if std::mem::take(&mut self.is_alone_copying) {
            self.alone.get_or_insert_default().copies(&now);
        } else if self.alone.is_some() {
            self.goes_on_alone(&now);
        }
    }

    /// Somebody is asked about this server by either one.
    fn is_no_secret(&mut self, id: usize) {
        self.resets.at[id] = None;
        self.resets.unread[id].clear();
    }

    /// It was written by a server that was reset before that, and that nobody was asked
    /// about nor has copied everything from since: each version reads the numbers that are
    /// given out again by what it had then. What has no name is not of that, where the
    /// server was seen so or this one stood in the log that has it.
    fn is_of_a_reset(&self, row: u32) -> bool {
        let id = self.written_by[row as usize];
        let is_after = self.resets.at[id].is_some_and(|last| row > last);
        self.is_untold(row) && is_after
    }

    /// Neither a sight nor a look tells of it, if it has no name.
    fn is_untold(&self, row: u32) -> bool {
        let is_nameless = self.unseen.nameless.contains(&row);
        let is_looked_for = self.stood_at == Some(self.led_to);
        !(is_nameless && (is_looked_for || self.resets.told.contains(&row)))
    }

    /// Another server that has it by its name was read to the end: it could have come
    /// from there.
    fn has_read(&mut self) {
        let id = self.led_to;
        let named = &self.servers[id].named;
        for (of, unread) in self.resets.unread.iter_mut().enumerate() {
            if of != id {
                unread.retain(|row| !named.values().any(|named| named == row));
            }
        }
    }

    /// A sight told of a row, the server that answers has it, and the rules have
    /// everything copied there: it is here then, whatever 0.1.9 has.
    fn lacks_nothing_that_is_owed(&mut self) {
        if !self.bill.is_owed_at(self.led_to) {
            return;
        }
        let told = &self.unseen.nameless & &self.resets.told;
        let missing = &(&self.server().visible() & &told) - &self.rows;
        if !missing.is_empty() {
            self.fail(&format!(
                "owed here by the rules, and not copied: {missing:?}"
            ));
        }
    }

    fn why_nobody(&self, row: u32) -> Option<Nobody> {
        let unseen = self.unseen.has(row, &self.resets.told);
        unseen.or_else(|| self.is_asked_for(row).then_some(Nobody::Answered))
    }

    /// Whether the status asks about a server that has the row, while another answers.
    fn is_asked_for(&self, row: u32) -> bool {
        let shown = crate::SourceWait::shown(&self.metadata, DATABASE).expect("the status");
        let asked = shown.filter(|wait| wait.aside && wait.doubt.is_some());
        asked.is_some_and(|wait| {
            let id = SERVERS.iter().position(|name| *name == wait.server);
            id.is_some_and(|id| id != self.led_to && self.servers[id].rows.contains(&row))
        })
    }

    /// 0.1.9 has no row by itself that is not here, but one that a server lacked from
    /// which everything was copied since.
    fn lacks_nothing_that_is_there_alone(&mut self) {
        let Some(alone) = self.alone.as_ref().filter(|_| !self.is_alone_asked) else {
            return;
        };
        let visible = self.servers[self.led_to].visible();
        let lost = &(&visible & &alone.rows) - &self.rows;
        // A sight told of it, this server has it, and it was to be copied here.
        let is_owed = self.bill.is_owed_at(self.led_to);
        let mut more = lost.clone();
        more.retain(|row| {
            let is_told = self.unseen.nameless.contains(row) && self.resets.told.contains(row);
            !self.lacked.contains(row) || is_owed && is_told
        });
        let mut left = more.len();
        more.retain(|row| !self.is_of_a_reset(*row));
        self.resets.missing[0] += left - more.len();
        left = more.len();
        let nobody = more.iter().filter_map(|row| self.why_nobody(*row));
        let nobody = nobody.collect::<Vec<_>>();
        if !nobody.is_empty() {
            let known = NOBODY_SAW.iter().find(|(seed, _, _)| *seed == self.seed);
            if known.is_none_or(|(_, why, _)| nobody.iter().any(|nobody| nobody != why)) {
                self.fail(&format!(
                    "0.1.9 has a row that nobody saw, not known: {nobody:?}"
                ));
            }
        }
        more.retain(|row| self.why_nobody(*row).is_none());
        self.unseen.missing += left - more.len();
        left = more.len();
        more.retain(|row| !self.resets.unread.iter().any(|unread| unread.contains(row)));
        self.resets.missing[1] += left - more.len();
        if !more.is_empty() {
            self.fail(&format!("0.1.9 by itself has the rows {more:?}"));
        }
        self.kept_alone += lost.len();
    }

    /// This one has copied everything. The other one does so too, or there is a fact
    /// that it does not go by.
    fn compares_the_copies(&mut self, server: &Server) {
        let mut before = self.before.clone();
        let ended = before.looks(server, self.is_split, None);
        self.tell(|| {
            let Before { applied, heads, .. } = &self.before;
            format!("0.1.9: {ended:?}, had {applied} {heads:?} purged {}, split {}, and this one copied: {:?}", set(&server.purged), self.is_split, self.copied)
        });
        self.more += usize::from(ended != End::Copied);
        if self.copied[0] == Why::Needed && ended != End::Copied {
            self.fail(&format!("a copy that 0.1.9 does not make: {ended:?}"));
        }
        // A later file can say more, and it is asked before the copy what the one of
        // the place says.
        if ended == End::Asked && before.is_told_at_once {
            self.fail("everything is copied where 0.1.9 asks");
        }
    }

    /// 0.1.9 as it goes on with all that this one has.
    fn as_this_one(&self) -> Before {
        let heads = self.metadata.source_mark(SourceMark::LogHeads, DATABASE);
        let heads = heads.expect("the heads").unwrap_or("{}".to_owned());
        let heads = serde_json::from_str::<serde_json::Value>(&heads).expect("the heads");
        Before {
            applied: self.applied(),
            rows: self.rows.clone(),
            heads: serde_json::from_value(heads["heads"].clone()).unwrap_or_default(),
            proven: heads["proven"].as_bool().unwrap_or_default(),
            is_told_at_once: false,
        }
    }

    fn makes_them_alike(&mut self) {
        self.before = self.as_this_one();
        self.is_apart = false;
    }

    /// Nothing was copied, and this one has `caught_up` or not.
    fn compares(&mut self, server: &Server, caught_up: bool) {
        let stood = self.before.clone();
        let old = self.before.looks(server, self.is_split, None);
        if self.asked == Some(true) {
            // It stops before a copy, and the other one goes as far, with the files that
            // were opened up to there: it has kept those as well.
            self.before = stood;
            let applied = self.applied();
            let _ends = self
                .before
                .looks(server, self.is_split, Some((self.opened, &applied)));
        }
        self.tell(|| {
            let (heads, proven) = (&self.before.heads, self.before.proven);
            format!(
                "0.1.9: {old:?}, has read {heads:?} {proven}, asked here: {:?}",
                self.asked
            )
        });
        if server.mode != ON {
            // It has copied everything, and this one waits with that. They are compared
            // again once this one has caught up; until then the one that is by itself is.
            self.is_apart = true;
            return;
        }
        match (self.asked, old) {
            // Before a copy that the other one makes.
            (Some(true), _) | (Some(false), End::Asked | End::Fails(false)) => {}
            (Some(false), _) => self.fail(&format!("a question 0.1.9 does not ask: {old:?}")),
            (None, End::Asked) => self.fail("0.1.9 asks, and this one goes on"),
            (None, End::CaughtUp) if !caught_up && !self.has_changed => {
                self.fail("0.1.9 goes on, and this one waits");
            }
            (None, _) => {}
        }
        if !caught_up || old != End::CaughtUp {
            return;
        }
        let visible = self.server().visible();
        let lacks = |rows: &BTreeSet<u32>| {
            let lacks = visible.difference(rows).copied();
            lacks.collect::<BTreeSet<_>>()
        };
        let lacks_more = &lacks(&self.rows) - &lacks(&self.before.rows);
        if !lacks_more.is_empty() {
            self.fail(&format!("0.1.9 has the rows {lacks_more:?}"));
        }
        let more = &(&self.rows - &visible) - &(&self.before.rows - &visible);
        if !more.is_empty() {
            self.fail(&format!("0.1.9 does not have the rows {more:?} any more"));
        }
    }

    /// What the server was seen to write without a name is here.
    fn has_what_was_seen(&mut self) {
        let is_whole = self.unfinished().is_empty();
        let mut missing = self.promised.intersection(&self.server().nameless);
        if self.is_plain && is_whole && missing.any(|row| !self.rows.contains(row)) {
            self.fail("what the server was seen to write without a GTID is missing");
        }
        self.is_level();
    }

    /// The mirror has what the server has: it caught up, or was copied to the end.
    fn is_level(&mut self) {
        let nameless = &self.servers[self.led_to].nameless;
        self.promised.retain(|row| !nameless.contains(row));
        self.passed.extend(nameless);
    }

    /// The last transaction is in the log, and its commit has yet to end.
    fn holds_a_commit(&mut self) {
        if self.server().mode != ON {
            return;
        }
        self.write(true);
        let server = &mut self.servers[self.led_to];
        let event = server.last().events.last().expect("it was written");
        server.in_flight = event.name.map(|name| (name, event.row));
        self.tell(|| "its commit hangs".to_owned());
    }

    fn run(&mut self, steps: usize) -> [usize; 6] {
        self.is_managed = self.rng.chance(40);
        if self.reads_in_batches {
            let rights = self.rng.chance(50);
            self.servers
                .iter_mut()
                .for_each(|server| server.rights = rights);
        }
        self.cycle();
        for step in 1..=steps {
            self.step = step;
            match self.rng.below(100) {
                0..18 => {
                    let named = self.rng.chance(60);
                    self.write(named);
                }
                18..21 => self.holds_a_commit(),
                21..27 => self.next_file(),
                27..40 => self.step_mode(false),
                40..57 => self.step_mode(true),
                57..60 => self.purge(),
                60..63 => self.start_over(self.led_to),
                63 => self.lose_the_end(),
                64 | 65 => self.reset(),
                66..72 => self.switch(),
                72 => self.answer_in_turn(),
                73 => {
                    let server = &mut self.servers[self.led_to];
                    server.rights = !server.rights;
                }
                74 if self.unfinished().is_empty() => self.as_an_earlier_release_leaves_it(),
                75 | 76 if self.unfinished().is_empty() && self.is_answerable() => {
                    let table = self.rng.index(TABLES.len());
                    let ended = self.repairs(table);
                    self.is_apart |= ended.is_err();
                    self.ends(ended.is_err_and(|ended| matches!(ended, Ended::Crash)));
                }
                _ => self.cycle(),
            }
        }
        while self.server().mode != ON {
            self.step_mode(true);
        }
        self.is_steady = true;
        self.cycle();
        self.cycle();
        for _ in 0..3 {
            let _ends = self.ends_well();
        }
        let (alone, kept) = (self.alone_copies, self.kept_alone);
        [
            self.copies,
            self.more,
            self.questions,
            self.needless,
            alone,
            kept,
        ]
    }
}

fn number(name: &str, default: u64) -> u64 {
    let given = std::env::var(name).ok();
    given.and_then(|raw| raw.parse().ok()).unwrap_or(default)
}

/// The sequences in which 0.1.9 has a row by itself that nobody saw, each read by its
/// events. Any other one fails, whatever the facts say: they go in part by what this
/// version did.
const NOBODY_SAW: [(u64, Nobody, &str); 11] = [
    (
        3_503_900,
        Nobody::Looked,
        "a switch; 0.1.9 was behind a reset",
    ),
    (
        9_003_502,
        Nobody::Looked,
        "no second connection for the look",
    ),
    (6_000_862, Nobody::Looked, "a switch before the next look"),
    (
        220_202_526,
        Nobody::Looked,
        "the file it was in was purged before the look",
    ),
    (
        250_500_417,
        Nobody::Looked,
        "the log started over, and a switch",
    ),
    (
        250_607_452,
        Nobody::Looked,
        "the log started over, and a switch",
    ),
    (
        260_102_869,
        Nobody::Looked,
        "no second connection for the look",
    ),
    (
        260_503_899,
        Nobody::HadTheLog,
        "the log started over after the only switch",
    ),
    (
        240_801_421,
        Nobody::Answered,
        "asked before a copy, and then another server answers",
    ),
    (
        260_304_102,
        Nobody::Answered,
        "asked before a copy, and then another server answers",
    ),
    (
        9_003_791,
        Nobody::Answered,
        "asked before a copy, and then another server answers",
    ),
];

/// Each was red once, the first nine by what the simulation itself demanded, and the
/// last two where a debt was planted to be paid at the first file of a stream, and where
/// a list of files that is not shown was taken for an answer.
const WERE_RED: [u64; 60] = [
    40_522_032,
    40_713_616,
    70_509_770,
    70_717_261,
    90_521_722,
    90_623_303,
    110_323_424,
    110_606_496,
    110_713_964,
    30_605_730,
    33_003_072,
    50_505_774,
    2_103_099,
    4_200_347,
    // The mode was seen, and what was written before that was missing.
    70_312_151,
    70_500_939,
    90_202_944,
    90_419_838,
    110_509_597,
    110_704_389,
    // It was seen so again, and only a server that was copied from before then told
    // nothing of it. The mode was noted as well while a question was open.
    2_947,
    302,
    4_202_538,
    3_502_960,
    // What 0.1.9 was given or denied by the simulation, and not by a server.
    672,
    3_638,
    // A reset that neither noticed.
    3_503_900,
    703_659,
    4_202_508,
    // The copies for a sight, one of each kind.
    763,
    2_870,
    2_802_459,
    // A payment that is recorded for the wrong server.
    1_817,
    3_500_006,
    // What nobody saw: a look that could not be made, and two switches.
    9_003_502,
    6_000_862,
    9_003_791,
    // A server that lacks what this one had copied from another.
    1_001_857,
    // A row that is stored, and not its position.
    2_102_740,
    4_200_171,
    9_010_708,
    // A question before a copy for a file that is gone, and for one of the same date.
    2_801_842,
    3_500_349,
    // A debt that is forgotten after a reset that nobody noticed.
    2_102_375,
    2_956,
    // What nobody saw, and a question that is open while another server answers.
    220_202_526,
    250_500_417,
    250_607_452,
    260_102_869,
    260_503_899,
    240_801_421,
    260_304_102,
    // What this one had read was taken for what it had stored.
    230_403_247,
    241_102_897,
    251_100_137,
    // A copy that was brought to its end table by table, and one for a row without a name.
    7_135,
    2_105_141,
    // A copy that another server has to be made from again, by the rules alone, and a
    // payment that is made too early or outlives its end.
    2_952,
    3_000_072,
    2_100_029,
];

fn add(sum: &mut [usize], one: &[usize]) {
    for (sum, one) in sum.iter_mut().zip(one) {
        *sum += one;
    }
}

/// No sequence has a row that 0.1.9 got and whose file a look had read, so each of the
/// facts is taken away by itself.
#[test]
fn a_row_is_unseen_by_all_of_the_facts_and_no_fewer() {
    type Change = fn(&mut Unseen);
    const ROW: u32 = 7;
    let has = |change: Change, told: &[u32]| {
        let mut unseen = Unseen::default();
        unseen.nameless.insert(ROW);
        change(&mut unseen);
        unseen.has(ROW, &told.iter().copied().collect())
    };
    let is_left = |row: &mut Unseen| row.left.extend([ROW]);
    assert_eq!(has(is_left, &[]), Some(Nobody::Looked));
    assert_eq!(
        has(|row| row.failed.extend([ROW]), &[]),
        Some(Nobody::Looked)
    );
    assert_eq!(
        has(|row| row.gone.extend([ROW]), &[]),
        Some(Nobody::HadTheLog)
    );
    assert_eq!(has(is_left, &[ROW]), None, "a sight told of it");
    assert_eq!(has(|_| {}, &[]), None, "nothing kept anybody from it");
    let taken: [(Change, &str); 4] = [
        (|row| row.nameless.clear(), "it has a GTID"),
        (|row| row.read.extend([ROW]), "its file was read"),
        (
            |row| row.given.extend([ROW]),
            "0.1.9 gets it from the same state",
        ),
        (|row| row.came.extend([ROW]), "it was here"),
    ];
    for (change, why) in taken {
        let mut unseen = Unseen::default();
        unseen.nameless.insert(ROW);
        unseen.left.insert(ROW);
        unseen.gone.insert(ROW);
        change(&mut unseen);
        assert_eq!(unseen.has(ROW, &BTreeSet::new()), None, "{why}");
    }
}

#[test]
fn nothing_is_worse_than_in_0_1_9() {
    let steps = usize::try_from(number("PINTAIL_PLACE_SIM_STEPS", 60)).expect("steps");
    let one = number("PINTAIL_PLACE_SIM_SEED", 0);
    if one > 0 {
        let mut simulation = Simulation::new(one, true);
        let [copies, _, _, _, alone, kept] = simulation.run(steps);
        let compared = simulation.by_cause.iter().sum::<usize>();
        println!(
            "{copies} copies, {compared} of them against {alone} of 0.1.9 by itself, and {kept} \
             rows it has kept; for a sight {:?}, of a reset {:?}, unseen {}",
            simulation.bill.copies, simulation.resets.missing, simulation.unseen.missing
        );
        return;
    }
    let base = number("PINTAIL_PLACE_SIM_SEED_BASE", 1);
    let seeds = base..base + number("PINTAIL_PLACE_SIM_SEEDS", 60);
    let mut by_sight = [0; SIGHTS.len() + 1];
    let mut of_a_reset = [0; 2];
    let mut sum = [0; 6];
    let once_red = WERE_RED.into_iter().map(|seed| (seed, 90));
    for (seed, steps) in once_red.chain(seeds.map(|seed| (seed, steps))) {
        let mut simulation = Simulation::new(seed, false);
        add(&mut sum, &simulation.run(steps));
        add(&mut by_sight, &simulation.bill.copies);
        add(&mut of_a_reset, &simulation.resets.missing);
    }
    let [copies, more, questions, needless, alone, kept] = sum;
    let last = ["the rows came from another server"];
    for (copies, sight) in by_sight.iter().zip(SIGHTS.iter().chain(&last)) {
        println!("{copies} copies for a mode that was seen: {sight}");
    }
    let [after, unread] = of_a_reset;
    println!("{after} rows after a reset that neither noticed, {unread} that it took away unread");
    println!(
        "{copies} copies, {more} of them where 0.1.9 makes none, and {alone} of 0.1.9 by itself, \
         {questions} questions, {needless} of them needless, {kept} times a row that only some \
         servers have and 0.1.9 has kept"
    );
}
