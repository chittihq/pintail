//! Transactions without a GTID against a reference model of three servers.
//!
//! A seeded generator plays the servers and their operator: writes with and
//! without a name, the steps of `gtid_mode`, new log files, purges, logs that
//! are started over at any number or under another name, a log that lost its
//! end, a server that is reset and gives its numbers out again, a clock that is
//! set back, a switch to another server, and an address where all of them
//! answer in turn. The mirror looks at the one it is led to as a cycle does,
//! over the real control plane, the real record of the place and the real
//! decisions about it; the server's side of a dump, and what it answers, is the
//! model's. It copies two tables one after the other, with the global read lock
//! or without, and repairs one of them from whoever answers. A look is ended by
//! a crash or a lost connection between any two of its steps. Several files can
//! begin within one second.
//!
//! What has to hold, by what the servers have and not by what the mirror
//! believes: one that says it is caught up has every row of the server it
//! reads, but for those that nothing could tell it of; every copy has a reason
//! that an earlier one from the same server has not dealt with; nothing is
//! taken from a server with another history, or stored of it, before an
//! operator was asked; and nobody is asked about a server that is what it was.
//! What cannot be told is said in two places, by facts and row by row:
//! [`Simulation::untold`] and [`Simulation::shows_its_history`].
//!
//! `PINTAIL_PLACE_SIM_SEEDS`, `PINTAIL_PLACE_SIM_SEED_BASE` and
//! `PINTAIL_PLACE_SIM_STEPS` widen a run; `PINTAIL_PLACE_SIM_SEED` replays one
//! seed and tells its steps.

use std::collections::{BTreeMap, BTreeSet};

use pintail_meta::{LogPlace, MetaStore, SnapshotCheckpointRecord, SourceMark};
use pintail_probe::SourceFlavor;

use crate::{
    ApplyBatch, CdcError, DurablePoint, StreamPosition, Until, checkpoint_settings, follow_the_log,
    gtid::MysqlGtidSet,
    guard::{self, Known, Opened, Tells},
    lineage::{self, LogHead},
    pay_what_is_owed,
    place::{self, Stand},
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

/// See [`place::Scan`].
enum Found {
    Nothing,
    Refused(u32),
    Gone,
    Another,
}

#[derive(Clone, Debug)]
struct File {
    base: &'static str,
    number: u32,
    begun: u32,
    /// Which file it is, whatever it is called and says of itself.
    is: u32,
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
    /// The rows of transactions without a name that its log had, and those of
    /// them that it lost from there in a crash and kept.
    nameless: BTreeSet<u32>,
    forgotten: BTreeSet<u32>,
    /// The rows from before it was reset, whose transactions have no name now.
    outlived: BTreeSet<u32>,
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

    async fn pause(&mut self) {}
}

/// What ended a look at the server before its end.
enum Ended {
    Crash,
    /// The connection, or the wait for the server.
    Off,
}

/// A server that was seen without `gtid_mode = ON`, or refused to send a
/// transaction that has no name.
#[derive(Clone, Debug, Default)]
struct Seen {
    /// The servers that each of the tables was copied from since.
    copied: [BTreeSet<usize>; 2],
    /// Those that a table came from when a copy of it alone, from the same one,
    /// was begun and cut short. If everything is copied from another server then,
    /// they still count for all tables: see `docs/limitations.md`.
    cut_short: [BTreeSet<usize>; 2],
    /// It was seen so again since it was itself one of them.
    again: bool,
    /// A table by itself came from it since. It stays known then once its log was
    /// read: the next copy of that table can take away what it brought.
    in_part: bool,
}

/// A copy of everything: from which server, whether it was made for nothing but
/// what was owed, and whether that server was without `gtid_mode = ON`.
type Made = (usize, bool, bool);

impl Seen {
    /// Whether `table` lacks, for all that is known, what `of` wrote so, where the
    /// server `at` has it.
    fn counts(&self, table: usize, of: usize, at: usize) -> bool {
        let from = &self.copied[table];
        let is_like_it = from.contains(&at) || self.cut_short[table].contains(&at);
        let from_it = from.contains(&of) || is_like_it && at != of;
        if at == of {
            self.again || !from_it
        } else if self.again {
            !from.contains(&at)
        } else {
            !from_it
        }
    }
}

/// What the servers did that a copy can follow from, and the repairs.
type News = (u32, u32, u32);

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
    /// How many files there were.
    files: u32,
    row: u32,
    /// The servers that wrote the rows.
    wrote: BTreeMap<u32, usize>,
    servers: [Server; 3],
    /// The one the connection leads to.
    led_to: usize,
    directory: tempfile::TempDir,
    metadata: MetaStore,
    runtime: tokio::runtime::Runtime,
    rows: BTreeSet<u32>,
    /// How many steps are left before the look ends that way.
    fuse: Option<(u64, bool)>,
    /// Which file each place that was recorded is in: a place says only what a
    /// server says of it.
    places: BTreeMap<(String, String, u64, (u32, u32)), u32>,
    /// The server whose log a copy or a stream came to a place in last.
    stands_on: Option<usize>,
    seen: BTreeMap<usize, Seen>,
    /// The rows whose transactions were refused, each of which is copied once.
    refused: BTreeSet<(usize, u32)>,
    refusing: Option<(usize, u32)>,
    /// How many histories there were, and which one the rows here are of.
    histories: u32,
    taken: u32,
    /// Which one each server had when its log was read last. `None` where files
    /// of two are known by now: it can come out later.
    read_of: [Option<u32>; 3],
    /// Somebody has just said that the server is the right one.
    is_answered: bool,
    /// The server that an operator was asked about.
    asked: Option<usize>,
    /// The servers somebody was asked about that had another history, and which
    /// one, for as long as nobody has answered.
    open: BTreeMap<usize, u32>,
    /// The last file that was read of each server's log, and when it was begun,
    /// where that was certain.
    last_read: [Option<(String, u32)>; 3],
    /// Rows that nothing can tell the mirror of.
    excused: BTreeSet<u32>,
    /// The last look goes on without knowing what it has passed over.
    is_unproven: bool,
    /// The servers purge their files at once.
    is_managed: bool,
    /// The log does not have the place any more, which is not told by a proof.
    is_gone: bool,
    /// The stream is a clone's, and the looks are at the source.
    is_split: bool,
    /// The place that the mirror had by then.
    stood: Option<LogPlace>,
    /// What that was, and nobody finds it any more once the place has moved.
    skipped: Vec<u32>,
    /// The log changed while the last look was opening it.
    has_changed: bool,
    /// The server as it is by then, for as long as the stream sends what it had.
    later: Option<Server>,
    /// There is always a second connection, and time enough.
    is_steady: bool,
    news: [u32; 3],
    observations: u32,
    repairs: u32,
    /// What there was when everything was copied from a server.
    dealt_with: BTreeMap<usize, News>,
    made: Option<Made>,
    /// The files that were read of each server's log, by their names, when they
    /// began, and which they are.
    files_read: BTreeSet<(usize, String, u32, u32)>,
    /// The last row that was written before each table was copied last.
    copied_until: [u32; 2],
    /// The server that a table came from by itself while that one was without
    /// `gtid_mode = ON`: what it alone wrote is in there.
    alone: [Option<usize>; 2],
    /// The rows that a copy of everything was to bring, until it is whole.
    to_come: BTreeSet<u32>,
    /// The last copy came to its end without the rows of the table that has no
    /// key, and whether that one cannot be read for now, and any copy can.
    deferred: bool,
    busy: Option<bool>,
    copies: usize,
    questions: usize,
    unseen: usize,
}

impl Simulation {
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
            forgotten: BTreeSet::new(),
            outlived: BTreeSet::new(),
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
            files: 0,
            row: 0,
            wrote: BTreeMap::new(),
            servers,
            led_to: 0,
            directory,
            metadata,
            runtime,
            rows: BTreeSet::new(),
            fuse: None,
            places: BTreeMap::new(),
            stands_on: None,
            seen: BTreeMap::new(),
            refused: BTreeSet::new(),
            refusing: None,
            histories: 0,
            taken: 0,
            read_of: [Some(0); 3],
            asked: None,
            is_answered: false,
            open: BTreeMap::new(),
            last_read: [const { None }; 3],
            excused: BTreeSet::new(),
            is_unproven: false,
            is_managed: false,
            is_gone: false,
            is_split: false,
            stood: None,
            skipped: Vec::new(),
            has_changed: false,
            later: None,
            is_steady: false,
            news: [0; 3],
            observations: 0,
            repairs: 0,
            dealt_with: BTreeMap::new(),
            made: None,
            files_read: BTreeSet::new(),
            copied_until: [0; 2],
            alone: [None; 2],
            to_come: BTreeSet::new(),
            deferred: false,
            busy: None,
            copies: 0,
            questions: 0,
            unseen: 0,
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
        self.files += 1;
        let server = &mut self.servers[id];
        // Every commit in the last one ends first.
        server.in_flight = None;
        server.files.push(File {
            base,
            number,
            begun: self.clock,
            is: self.files,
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
        self.news[self.led_to] += u32::from(!named);
        self.wrote.insert(row, self.led_to);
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
        self.news[self.led_to] += 1;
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

    /// The first files are `gone`. That is no reason for a copy: an ordinary server
    /// does it all the time. It is one if something in them is needed here.
    fn purges(&mut self, gone: usize) {
        let applied = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        let applied = applied.map(|_| self.applied()).unwrap_or_default();
        let server = &mut self.servers[self.led_to];
        let events = server.files.drain(..gone).flat_map(|file| file.events);
        let names = events.filter_map(|event| event.name).collect::<Names>();
        let is_needed = !set(&names).minus(&applied).is_empty();
        server.purged.extend(names);
        self.news[self.led_to] += u32::from(is_needed);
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

    /// The log is started over, at any number or under another name, and the
    /// server told of the history it had.
    fn start_over(&mut self, id: usize) {
        let (base, number) = self.anew(id);
        self.tell(|| format!("the log of {id} is started over"));
        let server = &mut self.servers[id];
        server.in_flight = None;
        server.files.clear();
        server.logged.clear();
        server.forgotten.clear();
        server.purged = server.executed.clone();
        self.news[id] += 1;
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
        let (base, number) = self.anew(id);
        let server = &mut self.servers[id];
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
        server.forgotten.clear();
        server.named.retain(|name, _| others.contains(name));
        server.outlived.clone_from(&server.rows);
        for row in server.named.values() {
            server.outlived.remove(row);
        }
        server.purged = others.clone();
        server.executed = others;
        self.histories += 1;
        server.history = self.histories;
        self.news[id] += 1;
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
        let kept = self.rng.chance(50);
        let server = &mut self.servers[self.led_to];
        let events = &mut server.files.last_mut().expect("a file").events;
        while let Some(event) = events.pop_if(|event| event.name.is_none()) {
            if kept {
                server.forgotten.insert(event.row);
            } else {
                server.rows.remove(&event.row);
                server.nameless.remove(&event.row);
            }
        }
        self.news[self.led_to] += 1;
        self.tell(|| "the end of the log is lost".to_owned());
        self.next_file();
    }

    /// Another server gets what this one has. By their names, or, where it
    /// takes such too, all transactions.
    fn replicate(&mut self, to: usize) {
        let from = self.led_to;
        let same = self.servers[from].history == self.servers[to].history;
        self.servers[from].in_flight = None;
        let files = self.servers[from].files.iter().filter(|_| same);
        let events = files.flat_map(|file| &file.events).cloned();
        for event in events.collect::<Vec<_>>() {
            let server = &self.servers[to];
            let has = event
                .name
                .map_or(server.mode == ON, |name| server.executed.contains(&name));
            if has || server.rows.contains(&event.row) {
                continue;
            }
            let length = self.length();
            self.servers[to].log(event.name, event.row, length);
            self.news[to] += u32::from(event.name.is_none());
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
            to.outlived.clear();
            to.history = from.history;
            to.next = 1;
        }
        to.executed.extend(from.executed);
        to.rows.extend(from.rows);
        to.named.extend(from.named);
        to.nameless.extend(from.nameless);
        to.outlived.extend(from.outlived);
        to.purged = to.executed.clone();
        let own = to.executed.iter().filter(|(whose, _)| *whose == to.id);
        to.next = own
            .map(|(_, number)| number + 1)
            .max()
            .unwrap_or(1)
            .max(to.next);
    }

    fn switch(&mut self) {
        let to = (self.led_to + 1 + self.rng.index(2)) % 3;
        self.replicate(to);
        self.led_to = to;
        self.tell(|| format!("led to {to}"));
    }

    /// Several servers answer at the address, in turn, and nobody writes. Each
    /// can have something the others lack, and more is not to be copied.
    fn answer_in_turn(&mut self) {
        let first = self.led_to;
        let turn = if self.rng.chance(50) { 2 } else { 3 };
        for next in 1..turn {
            self.replicate((first + next) % 3);
        }
        for next in 1..turn {
            // What the last ones brought is with the first ones too.
            self.led_to = (first + next) % 3;
            for other in 0..turn {
                let other = (first + other) % 3;
                if other != self.led_to {
                    self.replicate(other);
                }
            }
        }
        // One table can be without its rows all the time, or none is: each that
        // comes by itself is another reason to copy.
        self.busy = Some(self.rng.chance(30));
        let before = self.copies;
        for next in 0..4 * turn {
            self.led_to = (first + next) % 3;
            if next % 3 >= turn {
                continue;
            }
            self.tell(|| format!("{} answers", self.led_to));
            let _ends = self.ends_well();
        }
        // One of each, and one more of a refusal or a copy without a place.
        if self.copies > before + 2 * turn {
            self.fail("copied again and again");
        }
        self.busy = None;
    }

    /// The marks an earlier release does not know are not there after it.
    fn as_an_earlier_release_leaves_it(&mut self) {
        for mark in [SourceMark::Place, SourceMark::UnnamedOn] {
            self.mark(mark, None);
        }
        self.stands_on = None;
        self.seen.clear();
        self.alone = [None; 2];
        self.tell(|| "the place was not recorded".to_owned());
    }

    /// The place that is recorded, where it is in the log of this server.
    fn placed(&self) -> Option<LogPlace> {
        let place = self.metadata.log_place(DATABASE).expect("the place");
        place.filter(|place| place.server == SERVERS[self.led_to])
    }

    fn is_at(&mut self, place: &LogPlace, is: u32) {
        self.places.insert(
            (
                place.server.clone(),
                place.file.clone(),
                place.position,
                place.begun,
            ),
            is,
        );
    }

    /// Whether the log still has the file of `place`.
    fn has(&self, place: &LogPlace) -> bool {
        let key = (
            place.server.clone(),
            place.file.clone(),
            place.position,
            place.begun,
        );
        let is = self.places.get(&key);
        let file = self.server().file(&place.file);
        file.is_some_and(|file| Some(&file.is) == is)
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

    /// Whether the server says that its log ends in the file of `place`, and not
    /// before it.
    fn is_past(&self, place: &LogPlace) -> bool {
        let (server, last) = (self.server(), self.server().last());
        server.rights && last.name() == place.file && last.end() >= place.position
    }

    /// The rows without a name that are at the server that answers and not
    /// here, where nothing can tell of them, by a stream that reads `file` from
    /// `from` on, where the mirror `stood` before that.
    fn untold(&self, stood: Option<&LogPlace>, (first, from): (usize, u64)) -> Vec<u32> {
        let server = self.server();
        let nothing_tells = [0, 1].map(|table| {
            if let Some(place) = stood {
                // Another file has the name, and was begun within the same second,
                // and can be read from the offset on, or is the last one, is read
                // from its beginning, and is longer than that.
                let not_looked_at =
                    from == 4 && server.files[first].name() == place.file && self.is_past(place);
                !self.has(place)
                    && server.file(&place.file).is_some_and(|file| {
                        (file.can_be_read_from(place.position) || not_looked_at)
                            && place.begun == (file.begun, server.number())
                    })
            } else {
                // It has no place in this log, by a switch, an earlier release or
                // a copy that could not ask for one, and what was seen without the
                // mode is settled here.
                self.stands_on != Some(server.id) && !self.is_owed_here(table)
            }
        });
        let read = server.files.iter().enumerate().skip(first);
        let read = read.flat_map(|(index, file)| {
            let events = file.events.iter();
            events.filter(move |event| index > first || event.end > from)
        });
        let read = read.map(|event| event.row).collect::<BTreeSet<_>>();
        // Its table was copied from this server since, and then from another one
        // that owed as well: each is copied once and no more.
        let in_turn = |row: u32| {
            let known = self.seen.get(&server.id).filter(|seen| !seen.again);
            let copied = known.map(|seen| &seen.copied[table_of(row)]);
            stood.is_none()
                && !self.is_cut_short()
                && row <= self.copied_until[table_of(row)]
                && copied.is_some_and(|from| from.contains(&server.id) && from.len() > 1)
        };
        let unseen = server.nameless.difference(&self.rows);
        unseen
            .copied()
            .filter(|row| !read.contains(row))
            .filter(|row| {
                nothing_tells[table_of(*row)] || server.forgotten.contains(row) || in_turn(*row)
            })
            .collect()
    }

    /// Whether what some server wrote without a name is owed here for `table`,
    /// which is whole: one whose copy was cut short is copied anyway.
    fn is_owed_here(&self, table: usize) -> bool {
        let mut seen = self.seen.iter();
        seen.any(|(of, seen)| seen.counts(table, *of, self.led_to))
    }

    fn applied(&self) -> MysqlGtidSet {
        let record = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        let applied = record.expect("a position").gtid_set.expect("by name");
        MysqlGtidSet::parse(&applied).expect("names")
    }

    /// Whether the log, and what is counted as purged, show that the server has
    /// another history than it had. `past` is whether it matters that it has
    /// purged more of its own than was read here.
    ///
    /// They do not where the mirror has no place in that log and has read no
    /// file of it, where the file of the name can be the same by what it says,
    /// or where only later files are there and all that was read counts as
    /// purged. Nor is a log another history that has the old one purged.
    fn shows_its_history(&self, past: bool) -> bool {
        let server = self.server();
        let applied = self.applied();
        let place = self.placed();
        let name = SERVERS[server.id];
        let (file, position, begun) = match (&place, &self.last_read[server.id]) {
            (Some(place), _) => (place.file.clone(), place.position, place.begun.0),
            (None, Some((file, begun))) => (file.clone(), 4, *begun),
            (None, None) => return false,
        };
        let (base, number) = file.rsplit_once('.').expect("a number");
        let number = number.parse::<u32>().expect("a number");
        let certain = match server.file(&file) {
            Some(there) if there.begun != begun => true,
            Some(there) => {
                // A stream reads the file from its beginning, and looks at the
                // place where the server says that it ends before that.
                let reaches = !past && (!server.rights || there.end() >= position);
                if there.can_be_read_from(position) || there.is != server.last().is || reaches {
                    return false;
                }
                true
            }
            None => {
                let mut files = server.files.iter();
                server.rights && files.any(|file| file.base != base || file.number < number)
            }
        };
        let purged = set(&server.purged);
        let read = match &place {
            _ if certain => applied.clone(),
            Some(place) => applied.minus(&MysqlGtidSet::parse(&place.ahead).expect("names")),
            None => return false,
        };
        let own = purged.numbered_by(name, true);
        !read.minus(&purged).is_empty()
            || past
                && certain
                && !own.minus(&applied).is_empty()
                && !applied.numbered_by(name, true).is_empty()
                && !(server.rights && server.files[0].number == 1)
    }

    /// The server has another history, and nothing tells: it is taken for the
    /// one it was, and what it has under names that are here is not read.
    fn is_taken_for_what_it_was(&mut self) {
        if self.open.get(&self.led_to) == Some(&self.server().history) {
            self.fail("somebody was asked, and it is forgotten without an answer");
        }
        let applied = self.applied();
        let server = &self.servers[self.led_to];
        let read = server
            .named
            .iter()
            .filter(|((whose, number), _)| applied.contains(sid(*whose), None, *number));
        self.excused.extend(read.map(|(_, row)| *row));
        self.excused.extend(&server.outlived);
        self.taken = server.history;
        // One that was made from it has the same.
        for of in &self.servers {
            if of.history == server.history {
                self.read_of[of.id] = None;
            }
        }
        self.unseen += 1;
        self.tell(|| "its other history is not seen".to_owned());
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
        let Ok(another) = another else {
            // It is tried again another time.
            return Err(Ended::Off);
        };
        self.tick()?;
        if let Some(why) = another {
            self.tell(|| why.0.clone());
            guard::doubt_by_log(&self.metadata, DATABASE, Some(SERVERS[id]), why).expect("a doubt");
            return self.asks(false);
        }
        guard::passed(&self.metadata, DATABASE, Some(SERVERS[id])).expect("it passed");
        if self.server().history != self.taken {
            if self.shows_its_history(true) {
                self.fail("the server was reset, and its log shows it, and nobody is asked");
            }
            self.is_taken_for_what_it_was();
        }
        Ok(true)
    }

    /// The log has a file by the name of one that was read, begun at another time.
    /// The mirror followed the new log some files before it came to that.
    fn has_another_of_a_name(&self) -> bool {
        let id = self.led_to;
        self.server().files.iter().any(|file| {
            let mut read = self.files_read.iter();
            read.any(|(of, name, begun, _)| {
                *of == id && *name == file.name() && *begun != file.begun
            })
        })
    }

    /// The log was started over and has come to a file that was called and dated
    /// like one that was read, and is another. It passes for that one, and the
    /// files before it contradict what was read.
    fn has_the_double_of_a_file(&self) -> bool {
        let id = self.led_to;
        self.server().files.iter().any(|file| {
            let mut read = self.files_read.iter();
            read.any(|(of, name, begun, is)| {
                *of == id && *name == file.name() && *begun == file.begun && *is != file.is
            })
        })
    }

    /// The stream or the copy ends where somebody is asked.
    fn asks(&mut self, by_what_was_read: bool) -> Result<bool, Ended> {
        let server = self.server();
        if Some(server.history) == self.read_of[server.id] && !self.is_split {
            // A log that was started over, and told of its history, looks like
            // that where it has purged more of its own since than was read here,
            // or where what is in it by now was read here from another server.
            let own = set(&server.purged).numbered_by(SERVERS[server.id], true);
            let place = self.placed();
            let anew = place.as_ref().is_none_or(|place| !self.has(place));
            let elsewhere = place.is_none_or(|place| !place.ahead.is_empty());
            let is_what_it_was = !anew || !elsewhere && own.minus(&self.applied()).is_empty();
            let met_before = by_what_was_read && self.has_another_of_a_name();
            if is_what_it_was && !self.has_the_double_of_a_file() && !met_before {
                self.fail("somebody is asked about a server that is what it was");
            }
        }
        let server_history = server.history;
        self.tick()?;
        self.tell(|| "asks an operator".to_owned());
        self.asked = Some(self.led_to);
        if server_history != self.taken {
            self.open.insert(self.led_to, server_history);
        }
        self.questions += 1;
        Ok(false)
    }

    /// Whether the question about the server is open still, as every look finds
    /// out before it does anything.
    fn is_still_asked_about(&mut self) -> Result<bool, Ended> {
        let id = self.led_to;
        let known = Known::of(&self.metadata, DATABASE).expect("what is known");
        let Some(doubted) = known.doubt_of(SERVERS[id]) else {
            self.asked = None;
            return Ok(false);
        };
        let mut server = self.servers[id].clone();
        let taken_back = guard::takes_it_back(&mut server, doubted);
        let taken_back = self.runtime.block_on(taken_back);
        self.tick()?;
        self.tell(|| format!("was asked about, and that is taken back: {taken_back}"));
        if taken_back {
            self.asked = None;
            if self.shows_its_history(false) {
                self.fail("its log shows that it was reset, and takes the question back");
            }
            self.open.remove(&id);
            self.metadata
                .server_is_not_doubted(DATABASE, SERVERS[id])
                .expect("taken back");
        }
        Ok(!taken_back)
    }

    /// The position is lost: everything is copied, if the server is let pass.
    fn recovers(&mut self, why: &str) -> Result<bool, Ended> {
        self.tell(|| format!("cannot go on: {why}"));
        if !self.admits()? {
            return Ok(false);
        }
        let news = self.what_is_new();
        match self.dealt_with.get(&self.led_to) {
            Some(before) if *before == news => {
                self.fail(&format!("a copy without a new reason: {why}"));
            }
            None if news == (0, 0, 0) => self.fail(&format!("a copy without a reason: {why}")),
            _ => {}
        }
        self.copies_everything(why)?;
        self.look()
    }

    /// Whether what is owed waits for the rest of a copy.
    fn is_cut_short(&self) -> bool {
        let owed = self.metadata.servers_owed_for(DATABASE).expect("read");
        owed.iter().any(|owed| owed.copying.is_some())
    }

    fn what_is_new(&self) -> News {
        (self.news[self.led_to], self.observations, self.repairs)
    }

    /// Copies everything, as `begin_resnapshot` and the copy after it do.
    #[allow(clippy::too_many_lines)] // one copy, in the order of its steps
    fn copies_everything(&mut self, why: &str) -> Result<(), Ended> {
        if !std::mem::take(&mut self.is_answered) {
            self.takes_its_own_history();
        }
        self.tell(|| format!("copies: {why}"));
        self.tick()?;
        let id = self.led_to;
        let in_turn = match self.made {
            Some((_, in_turn, _)) if self.is_cut_short() => in_turn,
            // By what the copy goes by, which counts tables together.
            _ => {
                let owed = self.metadata.servers_owed_for(DATABASE).expect("read");
                let mut owed = owed.iter();
                self.placed().is_none() && owed.any(|owed| owed.counts_at(SERVERS[id]))
            }
        };
        self.metadata
            .begin_resnapshot(DATABASE, Some(SERVERS[self.led_to]), NOW)
            .expect("begin");
        // The rows are the old ones until here, whatever somebody said.
        self.taken = self.server().history;
        self.rows.clear();
        self.excused.clear();
        self.refused.extend(self.refusing.take());
        self.asked = None;
        self.open.remove(&id);
        self.last_read = [const { None }; 3];
        self.files_read.clear();
        self.alone = [None; 2];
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
        let before = self.server().committed();
        let (file, position) = (self.server().last().clone(), self.server().last().end());
        if !locked && !unnamed {
            // It writes on while it is asked.
            for _ in 0..self.rng.below(3) {
                if self.rng.chance(40) {
                    self.next_file();
                }
                self.write(true);
            }
        }
        let executed = self.server().committed();
        let visible = self.server().visible();
        self.to_come.clone_from(&visible);
        let place = LogPlace {
            server: SERVERS[id].to_owned(),
            file: file.name(),
            position,
            begun: (file.begun, self.server().number()),
            ahead: executed.minus(&before).to_string(),
        };
        // In the order the copy writes them.
        self.mark(SourceMark::UnnamedOn, owed.as_deref());
        self.made = Some((id, in_turn, unnamed));
        // It is kept from here on, also where the copy goes no further.
        if unnamed {
            self.sees(id);
        }
        if let Some(seen) = self.seen.get_mut(&id) {
            seen.again = unnamed;
        }
        // The tables are empty by now, whatever comes of it.
        self.repairs += 1;
        self.tick()?;
        let rights = self.server().rights;
        if rights {
            self.mark(SourceMark::Place, Some(&place.encoded()));
            self.is_at(&place, file.is);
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
        self.stands_on = rights.then_some(id);
        self.read_of[id] = Some(self.taken);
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
        self.settles_what_was_seen();
        self.deferred = deferred;
        if !deferred {
            self.to_come.clear();
        }
        self.copies += 1;
        // The rows of a table are another server's, unless they are as good.
        self.repairs += u32::from(!in_turn);
        self.dealt_with.insert(id, self.what_is_new());
        self.tick()
    }

    /// Every table of a copy of everything is whole.
    fn settles_what_was_seen(&mut self) {
        let Some((id, in_turn, unnamed)) = self.made else {
            return;
        };
        for (of, seen) in &mut self.seen {
            seen.in_part = false;
            if *of == id {
                seen.copied = [BTreeSet::from([id]), BTreeSet::from([id])];
                seen.cut_short = Default::default();
                seen.again = unnamed;
                self.observations += u32::from(unnamed);
                continue;
            }
            // One that was left without its rows lacks nothing by itself: they
            // come later, and this is told again then.
            seen.copied.iter_mut().for_each(|from| {
                from.insert(id);
            });
            // The tables are another's now, and what it wrote again came from
            // nowhere yet.
            if !in_turn || seen.again {
                seen.copied.iter_mut().for_each(|from| {
                    from.remove(of);
                });
            }
            seen.again = false;
        }
    }

    /// One of the tables is whole, with the rows that were `visible`.
    fn has_copied(&mut self, table: usize, visible: &BTreeSet<u32>) {
        let id = self.led_to;
        self.rows.retain(|row| table_of(*row) != table);
        let rows = visible.iter().filter(|row| table_of(**row) == table);
        self.rows.extend(rows);
        self.metadata
            .finish_table_resnapshot(DATABASE, TABLES[table], "streaming")
            .expect("whole");
        for seen in self.seen.values_mut() {
            seen.copied[table].insert(id);
            // Whole from that one after all.
            seen.cut_short[table].remove(&id);
        }
        self.copied_until[table] = self.wrote.keys().next_back().copied().unwrap_or(0);
        self.deferred &= table != KEYLESS;
        self.tell(|| format!("{} is whole, from {id}", TABLES[table]));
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
        self.takes_its_own_history();
        self.tell(|| format!("repairs {}", TABLES[table]));
        // The rest of that copy says no more than it would have.
        let is_the_rest =
            self.is_cut_short() && self.made.is_some_and(|(from, ..)| from == self.led_to);
        self.metadata
            .begin_table_resnapshot(DATABASE, TABLES[table])
            .expect("begin");
        self.tick()?;
        let id = self.led_to;
        let unnamed = self.server().mode != ON;
        self.metadata
            .a_table_comes_from(DATABASE, SERVERS[id], unnamed)
            .expect("what is owed");
        self.alone[table] = unnamed.then_some(id);
        self.repairs += 1;
        for seen in self.seen.values_mut().filter(|_| !is_the_rest) {
            // Of the others nothing is said by those that this one lacks.
            if seen.copied[table].contains(&id) {
                seen.cut_short[table].insert(id);
            }
            seen.copied[table].clear();
        }
        self.tick()?;
        let visible = self.server().visible();
        self.excused
            .retain(|row| table_of(*row) != table || !visible.contains(row));
        // What another one wrote without a name, and was not seen to, can be
        // here by a copy alone. Nothing tells that this server lacks it.
        let lost = self.rows.union(&self.to_come);
        let lost = lost.filter(|row| !visible.contains(row));
        let lost = lost.filter(|row| table_of(**row) == table);
        let lost = lost.filter(|row| !self.seen.contains_key(&self.wrote[row]));
        self.excused.extend(lost);
        self.has_copied(table, &visible);
        if self.server().mode != ON {
            self.sees(id);
        }
        if let Some(seen) = self.seen.get_mut(&id) {
            seen.in_part = true;
        }
        if self.unfinished().is_empty() {
            self.to_come.clear();
            if is_the_rest {
                self.settles_what_was_seen();
            }
        }
        self.tick()
    }

    fn mark(&self, mark: SourceMark, value: Option<&str>) {
        self.metadata
            .set_source_mark(mark, DATABASE, value)
            .expect("a mark");
    }

    /// Nothing is taken from a server that has another history than it had,
    /// before somebody was asked.
    fn takes_its_own_history(&self) {
        if self.server().history != self.taken {
            self.fail("rows are taken from a server that was reset, and nobody was asked");
        }
    }

    /// The server was found without `gtid_mode = ON`.
    fn sees(&mut self, id: usize) {
        let known = self.seen.contains_key(&id);
        let seen = self.seen.entry(id).or_default();
        let again = seen.copied.iter().any(|from| from.contains(&id));
        if !known || again && !seen.again {
            self.observations += 1;
        }
        seen.again |= again;
    }

    fn owe(&mut self) -> Result<(), Ended> {
        let id = self.led_to;
        self.metadata
            .owe_for_server(DATABASE, SERVERS[id])
            .expect("a debt");
        self.sees(id);
        self.tick()
    }

    /// The history of the server is judged by the file it opened. Says whether
    /// it is another one, and somebody has to be asked.
    fn is_another(&mut self, head: &LogHead, first: bool) -> Result<bool, Ended> {
        let said = lineage::log_opened_by_name(&self.metadata, DATABASE, head.clone(), first);
        let Some(doubted) = said.expect("the heads") else {
            return Ok(false);
        };
        let applied = self.applied();
        let name = SERVERS[self.led_to];
        let mut server = self.servers[self.led_to].clone();
        let known = (&applied, None, None);
        let judged = guard::judged_by(&mut server, known, Some(&doubted), name);
        let Ok(judged) = self.runtime.block_on(judged) else {
            return Err(Ended::Off);
        };
        if let guard::Judged::Another(why, for_good) = judged {
            self.tell(|| format!("doubted, {doubted:?}, applied {applied}: {why}"));
            guard::doubt_by_log(&self.metadata, DATABASE, Some(name), (why, for_good))
                .expect("a doubt");
            return Ok(true);
        }
        guard::is_known_by(&self.metadata, DATABASE, &doubted, &judged, head.clone())
            .expect("known");
        Ok(false)
    }

    /// What became of `place`, by what the server answers there.
    fn lost(&self, place: &LogPlace) -> Option<&'static str> {
        let there = self.server().opened(&place.file, place.position);
        if let Some(refused) = there.refused {
            let error = crate::MysqlError::Server(mysql_async::ServerError {
                code: 1236,
                message: refused,
                state: "HY000".to_owned(),
            });
            return place::refused(&error);
        }
        let head = there.head.expect("it was opened");
        place::another_file(place, place::dated(&head))
    }

    /// One cycle. `Ok(true)` where it ends caught up.
    #[allow(clippy::too_many_lines)] // one look, in the order of its steps
    fn look(&mut self) -> Result<bool, Ended> {
        self.refusing = None;
        let id = self.led_to;
        self.tell(|| {
            let owed = self.metadata.servers_owed_for(DATABASE).expect("read");
            let owed = owed.iter().map(|owed| {
                let short = |name: &String| name[..1].to_owned();
                let by = owed.settled_by.iter().map(short).collect::<String>();
                let (of, from) = (short(&owed.server), owed.copying.as_ref().map(short));
                format!("{of}:[{by}] {from:?} {} {}", owed.since, owed.in_turn)
            });
            let owed = owed.collect::<Vec<_>>();
            format!("looks at {id}, owed {owed:?}, by the facts {:?}", self.seen)
        });
        self.servers[id].full = self.rng.chance(5);
        if self.is_still_asked_about()? {
            if self.rng.chance(70) {
                return Ok(false);
            }
            // A forced snapshot that names it.
            self.is_answered = true;
            self.copies_everything("somebody said so")?;
            return self.look();
        }
        let unfinished = self.unfinished();
        let record = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        if !unfinished.is_empty() {
            // A table that was left out is copied by itself.
            let ways = if self.deferred { 2 } else { 0 };
            match ways + self.rng.below(5 - ways) {
                _ if record.is_none() => {
                    self.taken = self.server().history;
                    self.copies_everything("the copy was cut short")?;
                }
                0 | 1 => {
                    if !self.admits()? {
                        return Ok(false);
                    }
                    self.copies_everything("the copy was cut short")?;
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
        let executed = self.server().committed();
        if self.server().mode != ON {
            self.tell(|| "waits for gtid_mode".to_owned());
            self.owe()?;
            return Ok(false);
        }
        if !applied.minus(&executed).is_empty() {
            self.tell(|| "waits: the server lacks transactions".to_owned());
            return Ok(false);
        }
        self.tick()?;
        let stand = Stand::of(&self.metadata, DATABASE, SERVERS[id], &position.file)
            .expect("where it stands");
        if let Some(why) = stand.owed_elsewhere() {
            return self.recovers(&why);
        }
        let ahead = stand.place().map_or_else(
            || applied.clone(),
            |place| MysqlGtidSet::parse(&place.ahead).expect("names"),
        );
        let owes = stand.owes();
        let asks = owes || ahead.minus(&executed) != ahead;
        // The model's part of the dump: the newest file before which it had
        // nothing that is not here, if nothing that is needed is gone.
        let files = self.server().files.clone();
        let needed = !set(&self.server().purged).minus(&applied).is_empty();
        if needed {
            return self.recovers("transactions that are needed were purged");
        }
        let chosen = files
            .iter()
            .rposition(|file| set(&file.before).minus(&applied).is_empty())
            .expect("nothing that is needed is gone");
        let begins = files[chosen].name();
        let place = stand.place();
        // Whether there is a second connection to be had.
        let room = self.is_steady || self.rng.chance(80);
        let (mut unproven, mut stays) = (false, true);
        if let Some(place) = place {
            // Its own file says when it was begun as it is read from there. The
            // place is looked at where that is not the one, or ends before it.
            let mut sent = self.server().head_of(&files[chosen]);
            // Or a clone sends the stream, and the looks are at the source.
            let is_split = !self.is_steady && self.rng.chance(4);
            sent.begun += u32::from(is_split);
            let doubted = place::is_denied(place, &sent);
            let needed = place.file != begins || doubted.is_some() || !self.is_past(place);
            let mut why = self.lost(place).filter(|_| needed && room);
            unproven = needed && !room || doubted.is_some();
            if why == Some(place::GONE) {
                let name = SERVERS[id];
                let mut server = self.server().clone();
                let known = (&applied, Some(place), None);
                let judged = guard::judged_by(&mut server, known, None, name);
                match self.runtime.block_on(judged) {
                    Ok(guard::Judged::Another(why, for_good)) => {
                        self.tell(|| why.clone());
                        guard::doubt_by_log(&self.metadata, DATABASE, Some(name), (why, for_good))
                            .expect("a doubt");
                        return self.asks(false);
                    }
                    Ok(guard::Judged::Goes) if !owes => {
                        if self.server().history != self.taken && self.shows_its_history(true) {
                            self.fail("a reset is taken for a purge, and nobody is asked");
                        }
                        (why, unproven, stays) = (None, true, false);
                    }
                    Ok(guard::Judged::Goes | guard::Judged::NewLog) => {}
                    Err(_) => (why, unproven) = (None, true),
                }
            }
            if let Some(doubted) = doubted.filter(|_| why.is_none())
                && let Some(ended) = self.speaks_for_itself(&doubted, is_split)?
            {
                return Ok(ended);
            }
            if let Some(why) = why {
                let what = place::is_lost(place, why, None);
                if self.has(place)
                    && files.iter().any(|file| {
                        file.name() == place.file && file.can_be_read_from(place.position)
                    })
                {
                    self.fail(&format!("the place is there: {what}"));
                }
                return self.recovers(&what);
            }
            if !self.has(place) && !unproven {
                // Another file, of the same second, passes for the one of the
                // place. What is read of that log can come out later.
                self.read_of[id] = None;
            }
        }
        self.tick()?;
        self.passes_over_no_name(&files, chosen);
        let mut region = (chosen, 4);
        let mut refused = None;
        let from = stand.passed_over(&begins, &applied);
        let from_beside = from.is_some() && !unproven && room;
        if let Some(from) = from.filter(|_| !unproven) {
            // One of an earlier release is known by what its file says, which
            // another one of the same second says as well.
            let mut read = files.iter();
            let genuine = self.has(&from)
                || place.is_none()
                    && read.any(|file| {
                        let key = (id, file.name(), file.begun, file.is);
                        file.name() == from.file && self.files_read.contains(&key)
                    });
            if room {
                let as_it_was = self.servers[id].clone();
                let changes = !self.is_steady && self.rng.chance(8);
                if changes {
                    self.changes_meanwhile();
                }
                // Another log can have the name, and be as old.
                let is = |server: &Server| server.file(&from.file).map(|file| file.is);
                let genuine = genuine && is(self.server()) == is(&as_it_was);
                match self.scans(&from, &begins, changes) {
                    Found::Nothing => {
                        if !genuine {
                            let unseen = as_it_was.nameless.difference(&self.rows).copied();
                            self.excused.extend(unseen.collect::<Vec<_>>());
                        }
                    }
                    Found::Refused(row) => refused = Some(row),
                    Found::Another => unproven = true,
                    Found::Gone if owes => {
                        return self.recovers("purged, and nobody knows what was in it");
                    }
                    Found::Gone => (unproven, stays) = (true, false),
                }
                // The stream sends the log it has opened. A refusal ends that.
                if changes && refused.is_none() {
                    self.later = Some(std::mem::replace(&mut self.servers[id], as_it_was));
                }
            } else {
                unproven = true;
            }
            if let Some(first) = files.iter().position(|file| {
                file.name() == from.file && (file.begun, self.server().number()) == from.begun
            }) {
                region = (first, from.position);
            }
        }
        // The source can end the stream that has waited.
        if from_beside && !self.is_steady && self.rng.chance(10) {
            self.is_later();
            return Err(Ended::Off);
        }
        let mut until = asks.then(|| Until {
            file: files.last().expect("a file").name(),
            owed: owes,
            executed,
        });
        until.take_if(|_| unproven);
        position.ahead = ahead;
        self.is_unproven = unproven;
        let stays = unproven && stays;
        position.unproven = position.gtid_set.clone().filter(|_| stays);
        self.is_gone = unproven && !stays;
        if unproven {
            let read = files[chosen..].iter().flat_map(|file| &file.events);
            let read = read.map(|event| event.row).collect::<BTreeSet<_>>();
            let skipped = self.server().nameless.difference(&self.rows);
            let skipped = skipped.filter(|row| !read.contains(row)).copied();
            self.skipped = skipped.collect();
            // And what has a name that was read here before a crash took it from the
            // server's log, which then gave it out again. The guard of a stream keeps
            // what a server lacked once, and is not part of this.
            let applied = self.applied();
            let again = self.server().named.iter().filter(|(name, row)| {
                applied.contains(sid(name.0), None, name.1) && !self.rows.contains(row)
            });
            let again = again.map(|(_, row)| *row).collect::<Vec<_>>();
            self.skipped.extend(again);
        }
        let ended =
            self.goes_on_by_name(&mut position, chosen, (place, region), refused, &mut until);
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

    /// The stream that goes by the names, from the beginning of the file
    /// `chosen` on. What is missing without a name in the `region` was looked for.
    fn goes_on_by_name(
        &mut self,
        position: &mut StreamPosition,
        chosen: usize,
        (stood, region): (Option<&LogPlace>, (usize, u64)),
        refused: Option<u32>,
        until: &mut Option<Until>,
    ) -> Result<bool, Ended> {
        if refused.is_none() && self.server().history != self.taken {
            let file = self.server().files[chosen].clone();
            if self.is_unproven {
                // Nothing but the file it opens has said anything.
                let head = self.server().head_of(&file);
                if self.is_another(&head, true)? {
                    return self.asks(true);
                }
            } else if self.shows_its_history(false) {
                self.shown_by_the_first_file(&file, true)?;
                return Ok(false);
            }
            self.is_taken_for_what_it_was();
        }
        self.stood = self.placed();
        if !self.is_unproven && refused.is_none() {
            self.excused.extend(self.untold(stood, region));
        }
        self.read(position, chosen, refused, until)
    }

    /// The stream begins in the file of the place, and that is another one there. The
    /// look at the source took nothing of that back, or was not to be had.
    fn speaks_for_itself(
        &mut self,
        doubted: &lineage::Doubted,
        is_split: bool,
    ) -> Result<Option<bool>, Ended> {
        let applied = self.applied();
        let name = SERVERS[self.led_to];
        let mut server = self.server().clone();
        let judged = guard::judged_by(&mut server, (&applied, None, None), Some(doubted), name);
        let judged = self.runtime.block_on(judged);
        if let Ok(guard::Judged::Another(why, for_good)) = judged {
            self.tell(|| format!("the stream says against the place: {why}"));
            guard::doubt_by_log(&self.metadata, DATABASE, Some(name), (why, for_good))
                .expect("a doubt");
            self.is_split = is_split;
            let asked = self.asks(true);
            self.is_split = false;
            return asked.map(Some);
        }
        if !is_split {
            return Ok(None);
        }
        // As before there was a place: what is purged tells nothing.
        let purged = set(&self.server().purged);
        if judged.is_ok() && !applied.minus(&purged).is_empty() {
            self.fail("the rows of a clone are applied");
        }
        Err(Ended::Off)
    }

    /// The log changes after the stream was opened that goes by the names.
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
    /// in the log as it is by now.
    fn scans(&mut self, from: &LogPlace, begins: &str, changed: bool) -> Found {
        // The time is over.
        if !self.is_steady && self.rng.chance(10) {
            return Found::Another;
        }
        let server = self.server();
        let there = server.files.iter().position(|file| {
            file.name() == from.file
                && (file.begun, server.number()) == from.begun
                && file.can_be_read_from(from.position)
        });
        let Some(first) = there else {
            return Found::Gone;
        };
        for (index, file) in server.files.iter().enumerate().skip(first) {
            if !place::is_before(&file.name(), begins) {
                return Found::Nothing;
            }
            let mut events = file.events.iter();
            let from = if index == first { from.position } else { 0 };
            if let Some(event) = events.find(|event| event.end > from && event.name.is_none()) {
                return Found::Refused(event.row);
            }
        }
        if !changed {
            self.fail("the log ends before the file that the stream begins in");
        }
        Found::Another
    }

    /// No transaction that has a name and is missing here lies before the file
    /// `first`, where a stream begins that is applied. It would be passed over, and
    /// arrive after later ones, or never.
    fn passes_over_no_name(&self, files: &[File], first: usize) {
        let applied = self.applied();
        for event in files[..first].iter().flat_map(|file| &file.events) {
            if let Some((server, number)) = event.name
                && !applied.contains(sid(server), None, number)
            {
                self.fail(&format!("row {} is passed over", event.row));
            }
        }
    }

    /// The file a stream opens has to tell that the server was reset.
    fn shown_by_the_first_file(&mut self, file: &File, first: bool) -> Result<(), Ended> {
        self.tick()?;
        let head = self.server().head_of(file);
        if !self.is_another(&head, first)? {
            self.fail("the log shows that the server was reset, and the stream goes on");
        }
        self.asks(true)?;
        Ok(())
    }

    /// Reads the log from `from` in the file `first`.
    #[allow(clippy::too_many_lines)] // one look, in the order of its steps
    fn read(
        &mut self,
        position: &mut StreamPosition,
        first: usize,
        refused: Option<u32>,
        until: &mut Option<Until>,
    ) -> Result<bool, Ended> {
        let id = self.led_to;
        // Read from there to the last file, its log has told everything.
        let placed = self.placed().is_some();
        let at_first = self.applied();
        let files = self.server().files.clone();
        let blocked = self.unfinished();
        position.sent_by = Some(SERVERS[id].to_owned());
        let mut durable = DurablePoint {
            file: position.file.clone(),
            pos: position.pos,
            floor: 0,
            carry: 0,
            stored_at_resume: 0,
            place: self
                .metadata
                .log_place(DATABASE)
                .expect("the place")
                .filter(|_| !self.is_gone),
        };
        if let Some(row) = refused {
            return self.refuses((row, false), position, &mut durable, &files);
        }
        for (index, file) in files.iter().enumerate().skip(first) {
            let begins = index == first;
            position.goes_on_in(file.name());
            self.or_rest(position, &mut durable, &files)?;
            let head = self.server().head_of(file);
            if self.is_another(&head, begins)? {
                return self.asks(true);
            }
            guard::passed(&self.metadata, DATABASE, Some(SERVERS[id])).expect("it passed");
            self.takes_its_own_history();
            self.files_read
                .insert((id, file.name(), file.begun, file.is));
            let read = lineage::heads_read(&self.metadata, DATABASE).expect("the heads");
            let mut read = read.iter().rev();
            if let Some(head) = read.find(|head| head.sent_by.as_deref() == Some(SERVERS[id])) {
                self.last_read[id] = Some((head.file.clone(), head.begun));
            }
            let before = durable.place.clone().filter(|_| begins);
            position.opened(head, before.as_ref(), begins);
            let owed = until.as_ref().is_some_and(|until| until.owed);
            pay_what_is_owed(&self.metadata, DATABASE, position, until).expect("paid");
            if owed && until.is_none() && self.is_unproven {
                self.fail("a debt is settled, and it is not known what was passed over");
            }
            if owed && until.is_none() && placed {
                self.is_paid(id);
            }
            self.or_rest(position, &mut durable, &files)?;
            for event in &file.events {
                let Some((server, number)) = event.name else {
                    // One that has a name is missing in the file it began in, and
                    // what a copy brought before is in the way to it.
                    let on_the_way = begins && file.misses_a_name(&at_first);
                    let row = (event.row, on_the_way);
                    return self.refuses(row, position, &mut durable, &files);
                };
                let applied = position.gtid_set.as_mut().expect("by name");
                if applied.contains(sid(server), None, number) {
                    continue;
                }
                if self
                    .server()
                    .in_flight
                    .is_some_and(|(name, _)| name == (server, number))
                {
                    // Sent before its commit has ended, which it has by the time
                    // that it is looked at.
                    self.servers[id].in_flight = None;
                }
                position.pos = event.end;
                position.close_transaction(0, None).expect("closed");
                let applied = position.gtid_set.as_mut().expect("by name");
                applied
                    .add_event(sid(server), None, number)
                    .expect("a name");
                if !blocked.contains(&table_of(event.row)) {
                    self.rows.insert(event.row);
                }
                self.tick()?;
                self.store(position, &mut durable);
                self.stands_on = Some(id);
                self.note_the_place(position, &files);
                self.or_rest(position, &mut durable, &files)?;
            }
        }
        self.rest(position, &mut durable, &files);
        // By their names a server sends all that is missing here, in one look and
        // in the order of its log.
        let applied = position.gtid_set.as_ref().expect("by name");
        if !self.server().committed().minus(applied).is_empty() {
            self.fail("read to the end, and something is missing without a word");
        }
        if let Some(read) = &mut self.read_of[id] {
            *read = self.taken;
        }
        self.asked = None;
        if position.unproven.is_some() && position.unproven == position.gtid_set {
            // Nothing was applied, so nothing is another than it was.
            let place = self.placed();
            if place != self.stood {
                let stood = &self.stood;
                self.fail(&format!("nothing was read, and {stood:?} is now {place:?}"));
            }
            return Ok(true);
        }
        self.stands_on = Some(id);
        let Some(place) = self.placed() else {
            self.fail("read to the end, and it has no place in that log");
        };
        if self.is_unproven {
            // The state that an earlier release leaves, and the place is new.
            let last = files.last().expect("a file");
            if (&place.file, place.begun.0) != (&last.name(), last.begun) {
                self.fail(&format!(
                    "gone on without a proof, and it stands at {place:?}"
                ));
            }
        } else if !place.ahead.is_empty() {
            self.fail(&format!("read to the end, and {place:?}"));
        }
        Ok(true)
    }

    /// The log of the server was read past the time: all that it wrote is here.
    fn is_paid(&mut self, id: usize) {
        // What only that one has is a matter between the servers by now.
        self.alone.iter_mut().for_each(|from| {
            from.take_if(|from| *from == id);
        });
        let Some(seen) = self.seen.get_mut(&id) else {
            return;
        };
        if std::mem::take(&mut seen.in_part) || seen.copied.iter().any(|from| from.contains(&id)) {
            // By a copy, which another one can take away.
            seen.copied = [BTreeSet::from([id]), BTreeSet::from([id])];
            seen.again = false;
        } else {
            self.seen.remove(&id);
        }
    }

    /// The stream ends at a transaction without a name.
    fn refuses(
        &mut self,
        (row, on_the_way): (u32, bool),
        position: &StreamPosition,
        durable: &mut DurablePoint,
        files: &[File],
    ) -> Result<bool, Ended> {
        self.tell(|| format!("refused at row {row}"));
        self.rest(position, durable, files);
        self.is_later();
        self.owe()?;
        if self.rng.chance(20) {
            // The mode is taken down again just then.
            self.step_mode(false);
            return Ok(false);
        }
        // One that is here already was written before a copy, in the file in
        // which that was made, and is read again on the way to the place.
        let again = self.refused.contains(&(self.led_to, row)) && self.rows.contains(&row);
        if again && !on_the_way {
            self.fail(&format!("copied again for row {row}"));
        }
        self.refusing = Some((self.led_to, row));
        self.recovers("a transaction without a name")
    }

    fn rest(&mut self, position: &StreamPosition, durable: &mut DurablePoint, files: &[File]) {
        follow_the_log(&mut self.metadata, DATABASE, position, durable).expect("at rest");
        self.note_the_place(position, files);
    }

    /// A stream records the place in a file it has opened.
    fn note_the_place(&mut self, position: &StreamPosition, files: &[File]) {
        if position.unproven.is_some() && position.unproven == position.gtid_set {
            // It stays, and is in the file that it was in.
            return;
        }
        let Some(place) = self.placed() else { return };
        let mut heads = position.files.iter().map(|opened| &opened.head);
        if !heads.any(|head| (&head.file, place::dated(head)) == (&place.file, Some(place.begun))) {
            return;
        }
        self.stands_on = Some(self.led_to);
        // A file that ends before the place is not the one that it is of.
        if let Some(file) = files.iter().find(|file| file.name() == place.file)
            && file.can_be_read_from(place.position)
        {
            self.is_at(&place, file.is);
        }
    }

    /// A step that a lost connection can end: the stream comes to rest then.
    fn or_rest(
        &mut self,
        position: &StreamPosition,
        durable: &mut DurablePoint,
        files: &[File],
    ) -> Result<(), Ended> {
        self.tick().inspect_err(|ended| {
            if matches!(ended, Ended::Off) {
                self.rest(position, durable, files);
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
        durable.file.clone_from(&position.file);
        durable.pos = position.pos;
        durable.place = position.place_at(&position.file, position.pos);
    }

    fn cycle(&mut self) {
        if self.is_managed && self.rng.chance(60) {
            self.purges_at_once();
        }
        if self.rng.chance(35) {
            self.fuse = Some((self.rng.below(18), self.rng.chance(60)));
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

    /// Whether the mirror has caught up.
    fn ends_well(&mut self) -> bool {
        let (kept, place, repairs) = (self.kept(), self.placed(), self.repairs);
        let copies = self.copies;
        self.is_unproven = false;
        self.has_changed = false;
        self.skipped.clear();
        let news = self.what_is_new();
        let ended = self.look();
        self.fuse = None;
        if copies == self.copies && self.placed() != place {
            // As an earlier release, that keeps no place. Whatever was before the
            // new one is no reason for a copy any more.
            self.excused.extend(std::mem::take(&mut self.skipped));
            // What changed during the look is one, and so is a debt, which stays.
            let owed = self.metadata.servers_owed_for(DATABASE).expect("read");
            if self.is_unproven && owed.is_empty() {
                self.dealt_with.insert(self.led_to, news);
            }
        }
        // Until it is known what the server is, nothing of it is kept.
        if self.server().history != self.taken
            && repairs == self.repairs
            && copies == self.copies
            && !self.has_changed
        {
            let now = self.kept();
            if now != kept {
                self.fail(&format!(
                    "kept of a server that was reset: {kept:?}, {now:?}"
                ));
            }
        }
        match ended {
            Ok(true) => {
                let missing = self.server().visible();
                let missing = missing
                    .difference(&self.rows)
                    // The place has not moved, and the next look finds it.
                    .filter(|row| !self.skipped.contains(row))
                    .filter(|row| !self.excused.contains(row) && self.whole(table_of(**row)))
                    .collect::<Vec<_>>();
                if !missing.is_empty() {
                    self.fail(&format!("caught up without the rows {missing:?}"));
                }
                let visible = self.server().visible();
                let more = self.rows.difference(&visible).filter(|row| {
                    let from = self.alone[table_of(**row)];
                    from.is_some_and(|from| from != self.led_to && self.wrote[*row] == from)
                });
                let more = more.collect::<Vec<_>>();
                if !more.is_empty() {
                    self.fail(&format!(
                        "caught up with the rows {more:?} of another server"
                    ));
                }
                if let (Some(before), Some(now)) = (place, self.placed())
                    && copies == self.copies
                    && self.has(&before)
                    && (&before.file, before.begun) == (&now.file, now.begun)
                    && now.position < before.position
                {
                    self.fail(&format!("went back from {before:?} to {now:?}"));
                }
                self.tell(|| "caught up".to_owned());
                true
            }
            Ok(false) | Err(Ended::Off) => false,
            Err(Ended::Crash) => {
                let path = self.directory.path().join("meta.db");
                self.metadata = MetaStore::open(&path).expect("metadata");
                false
            }
        }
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

    fn run(&mut self, steps: usize) -> [usize; 3] {
        self.is_managed = self.rng.chance(40);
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
                75 | 76 if self.unfinished().is_empty() && self.asked.is_none() => {
                    let table = self.rng.index(TABLES.len());
                    let _cut = self.repairs(table);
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
        // The first look that comes to its end can be one without a proof, and
        // leaves a place. With a second connection, and time, the next has it.
        // An account can be at its limit for a moment, or somebody be asked.
        let mut looks = Vec::new();
        for _ in 0..12 {
            if self.ends_well() {
                looks.push(self.is_unproven);
            }
        }
        // The first one can be without a proof, and leaves a place.
        if looks.len() > 5 && looks.iter().skip(1).all(|unproven| *unproven) {
            self.fail("it is never known what was passed over");
        }
        [self.copies, self.questions, self.unseen]
    }
}

fn number(name: &str, default: u64) -> u64 {
    let given = std::env::var(name).ok();
    given.and_then(|raw| raw.parse().ok()).unwrap_or(default)
}

#[test]
fn no_row_without_a_name_is_missed_and_nothing_is_copied_twice() {
    let steps = usize::try_from(number("PINTAIL_PLACE_SIM_STEPS", 60)).expect("steps");
    let one = number("PINTAIL_PLACE_SIM_SEED", 0);
    if one > 0 {
        Simulation::new(one, true).run(steps);
        return;
    }
    let base = number("PINTAIL_PLACE_SIM_SEED_BASE", 1);
    let [copies, questions, unseen] = (base..base + number("PINTAIL_PLACE_SIM_SEEDS", 60))
        .map(|seed| Simulation::new(seed, false).run(steps))
        .fold([0; 3], |sum, one| {
            std::array::from_fn(|at| sum[at] + one[at])
        });
    println!("{questions} questions, {unseen} resets that nothing shows, {copies} copies");
}
