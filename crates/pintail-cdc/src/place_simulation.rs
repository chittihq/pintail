//! Transactions without a GTID against a reference model of two servers.
//!
//! A seeded generator plays the servers and their operator: writes with and
//! without a name, the steps of `gtid_mode`, new log files, purges, logs that
//! are started over at any number or under another name, a log that lost its
//! end, a server that is reset and gives its numbers out again, a switch to the other server and back, and an address where the two
//! answer in turn. The mirror looks at the one it is led to as a cycle does,
//! over the real control plane, the real record of the place and the real
//! decisions about it; the server's side of a dump is the model's. A look is
//! ended by a crash or a lost connection between any two of its steps. Several
//! files can begin within one second.
//!
//! What has to hold, by what the servers have and not by what the mirror
//! believes: one that says it is caught up has every row of the server it
//! reads, but for those that nothing could tell it of; and every copy has a
//! reason that is a fact, and that an earlier copy has not dealt with; and
//! nothing is taken from a server with another history before an operator was
//! asked. What cannot be told is said in two places, [`Simulation::untold`] and
//! [`Simulation::shows_another_log`].
//!
//! `PINTAIL_PLACE_SIM_SEEDS`, `PINTAIL_PLACE_SIM_SEED_BASE` and
//! `PINTAIL_PLACE_SIM_STEPS` widen a run; `PINTAIL_PLACE_SIM_SEED` replays one
//! seed and tells its steps.

use std::collections::{BTreeMap, BTreeSet};

use pintail_meta::{FileBegun, LogPlace, MetaStore, SnapshotCheckpointRecord, SourceMark};
use pintail_probe::SourceFlavor;

use crate::{
    ApplyBatch, DurablePoint, StreamPosition, checkpoint_settings, follow_the_log,
    gtid::MysqlGtidSet,
    guard,
    lineage::{self, LogHead},
    pay_what_is_owed,
    place::{Copy, Look, Stand, Step},
};

const DATABASE: &str = "db";
const NOW: &str = "2026-12-25T00:00:00Z";
const SERVERS: [&str; 2] = [
    "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
    "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
];
/// The first offset after what every file begins with.
const HEAD: u64 = 198;
const MODES: [&str; 4] = ["OFF", "OFF_PERMISSIVE", "ON_PERMISSIVE", "ON"];
const ON: usize = 3;

type Names = BTreeSet<(usize, u64)>;

fn set(names: &Names) -> MysqlGtidSet {
    let mut set = MysqlGtidSet::default();
    for (server, number) in names {
        let sid = [[0xaa; 16], [0xbb; 16]][*server];
        set.add_event(sid, None, *number).expect("a name");
    }
    set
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
}

#[derive(Clone, Debug)]
struct Event {
    name: Option<(usize, u64)>,
    row: u32,
    end: u64,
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

    fn can_be_read_from(&self, position: u64) -> bool {
        [4, HEAD].contains(&position) || self.events.iter().any(|event| event.end == position)
    }
}

struct Server {
    id: usize,
    mode: usize,
    files: Vec<File>,
    /// Those with a name that are in the log or were.
    logged: Names,
    executed: Names,
    /// Those of them that are in no file any more, as the server says.
    purged: Names,
    /// Which history it is: a server can be reset, and number its transactions
    /// from the first one on again.
    history: u32,
    rows: BTreeSet<u32>,
    /// The rows of transactions without a name that its log had.
    nameless: BTreeSet<u32>,
    next: u64,
}

impl Server {
    fn log(&mut self, name: Option<(usize, u64)>, row: u32, length: u64) {
        let file = self.files.last_mut().expect("a file");
        let end = file.end() + length;
        file.events.push(Event { name, row, end });
        self.rows.insert(row);
        if let Some(name) = name {
            self.logged.insert(name);
            self.executed.insert(name);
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
}

/// What ended a look at the server before its end.
enum Ended {
    Crash,
    /// The connection, or the wait for the server.
    Off,
}

/// A server that was seen without `gtid_mode = ON`, or refused to send a
/// transaction that has no name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Seen {
    /// Since the last copy.
    Since,
    /// Everything was copied from the other one after that.
    BeforeACopy,
}

/// How a file of the server `id` says that it began.
fn head_of(id: usize, file: &File) -> LogHead {
    LogHead {
        file: file.name(),
        begun: file.begun,
        server: u32::try_from(id).expect("small"),
        sent_by: Some(SERVERS[id].to_owned()),
    }
}

#[allow(clippy::struct_excessive_bools)] // independent facts of one run
struct Simulation {
    seed: u64,
    told: bool,
    step: usize,
    rng: Rng,
    clock: u32,
    /// How often a second passes before the next file is begun.
    passes: u64,
    /// How many files there were.
    files: u32,
    row: u32,
    servers: [Server; 2],
    /// The one the connection leads to.
    led_to: usize,
    /// Whether the account may ask where the log ends.
    rights: bool,
    directory: tempfile::TempDir,
    metadata: MetaStore,
    /// The rows here, and whether a copy of everything was begun and not
    /// ended: the stores keep both.
    rows: BTreeSet<u32>,
    copying: bool,
    /// How many steps are left before the look ends that way.
    fuse: Option<(u64, bool)>,
    /// Which file each place that was recorded is in: a place says only what a
    /// server says of it.
    places: BTreeMap<String, u32>,
    /// The server whose log a copy or a stream came to a place in last.
    stands_on: Option<usize>,
    seen: BTreeMap<usize, Seen>,
    /// The rows whose transactions were refused, each of which is copied once.
    refused: BTreeSet<(usize, u32)>,
    /// How many histories there were, and which one the rows here are of.
    histories: u32,
    taken: u32,
    /// The server that an operator was asked about.
    asked: Option<usize>,
    /// Rows that nothing can tell the mirror of.
    excused: BTreeSet<u32>,
    copies: usize,
    /// How often the file a stream began in told enough of the place.
    spared: usize,
}

impl Simulation {
    fn new(seed: u64, told: bool) -> Self {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let directory = tempfile::tempdir().expect("workspace");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("metadata");
        metadata
            .upsert_database(DATABASE, "app", b"unused", NOW)
            .expect("a database");
        metadata
            .upsert_snapshot_table(DATABASE, "t", None, None)
            .expect("a table");
        let passes = [100, 60, 15][usize::try_from(rng.below(3)).expect("small")];
        let numbers = [1, if rng.chance(50) { 1 } else { 4 }];
        let servers = [0, 1].map(|id| Server {
            id,
            mode: ON,
            files: Vec::new(),
            logged: Names::new(),
            executed: Names::new(),
            purged: Names::new(),
            history: 0,
            rows: BTreeSet::new(),
            nameless: BTreeSet::new(),
            next: 1,
        });
        let mut simulation = Self {
            seed,
            told,
            step: 0,
            rng,
            clock: 1,
            passes,
            files: 0,
            row: 0,
            servers,
            led_to: 0,
            rights: true,
            directory,
            metadata,
            rows: BTreeSet::new(),
            copying: true,
            fuse: None,
            places: BTreeMap::new(),
            stands_on: None,
            seen: BTreeMap::new(),
            refused: BTreeSet::new(),
            histories: 0,
            taken: 0,
            asked: None,
            excused: BTreeSet::new(),
            copies: 0,
            spared: 0,
        };
        for id in [1, 0] {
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

    /// Any number of steps can fall into one second.
    fn begin_file(&mut self, id: usize, base: &'static str, number: u32) {
        self.clock += u32::from(self.rng.chance(self.passes));
        self.files += 1;
        let server = &mut self.servers[id];
        server.files.push(File {
            base,
            number,
            begun: self.clock,
            is: self.files,
            before: server.logged.clone(),
            events: Vec::new(),
        });
        let name = server.last().name();
        self.tell(|| format!("{name} on {id}"));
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
        self.tell(|| format!("row {row} on {} as {name:?}", self.led_to));
    }

    fn next_file(&mut self) {
        let last = self.servers[self.led_to].last();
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
        self.tell(|| format!("gtid_mode = {} on {}", MODES[to], self.led_to));
        self.next_file();
    }

    fn purge(&mut self) {
        self.next_file();
        let server = &mut self.servers[self.led_to];
        let last = server.files.len() - 1;
        let gone = server.files.drain(..last).flat_map(|file| file.events);
        server.purged.extend(gone.filter_map(|event| event.name));
        self.tell(|| "all but the last file purged".to_owned());
    }

    /// The log is started over, at any number or under another name.
    fn start_over(&mut self, id: usize) {
        let last = self.servers[id].last();
        let (base, number) = (last.base, last.number);
        // The one this mirror stands in matters most.
        let place = self.metadata.log_place(DATABASE).expect("the place");
        let stands = place.and_then(|place| place.file.rsplit_once('.')?.1.parse().ok());
        let (base, number) = match self.rng.below(5) {
            0 => (base, number),
            1 => (base, stands.unwrap_or(number)),
            2 => (base, 1),
            3 => (base, number + 5),
            _ => (if base == "bin" { "log" } else { "bin" }, 1),
        };
        self.tell(|| format!("the log of {id} is started over"));
        let server = &mut self.servers[id];
        server.files.clear();
        server.logged.clear();
        server.purged = server.executed.clone();
        self.begin_file(id, base, number);
    }

    /// The server is reset and its history not put back: it goes on writing,
    /// and gives each number out again, up to those the mirror has and past.
    fn reset(&mut self) {
        let id = self.led_to;
        let server = &mut self.servers[id];
        if server.mode != ON || server.executed.iter().any(|(whose, _)| *whose != id) {
            return;
        }
        let base = server.last().base;
        let last = std::mem::replace(&mut server.next, 1);
        server.files.clear();
        server.logged.clear();
        server.executed.clear();
        server.purged.clear();
        self.histories += 1;
        server.history = self.histories;
        self.tell(|| format!("{id} is reset"));
        self.begin_file(id, base, 1);
        for _ in 0..last + self.rng.below(3) {
            if self.rng.chance(40) {
                self.next_file();
            }
            self.write(true);
        }
    }

    /// The server crashes, and what it wrote last without a name is not in its
    /// log any more, nor in its tables.
    fn lose_the_end(&mut self) {
        let server = &mut self.servers[self.led_to];
        let events = &mut server.files.last_mut().expect("a file").events;
        while let Some(event) = events.pop_if(|event| event.name.is_none()) {
            server.rows.remove(&event.row);
            server.nameless.remove(&event.row);
        }
        self.tell(|| "the end of the log is lost".to_owned());
        self.next_file();
    }

    /// The other server gets what this one has. By their names, or, where it
    /// takes such too, all transactions.
    fn replicate(&mut self) {
        let from = self.led_to;
        let to = 1 - from;
        let same = self.servers[from].history == self.servers[to].history;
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
        }
        let (names, rows) = (&self.servers[from].executed, &self.servers[from].rows);
        if same && names.is_subset(&self.servers[to].executed) {
            return;
        }
        // What it needs was purged, or was reset: it is set up from a backup.
        let (names, rows) = (names.clone(), rows.clone());
        let nameless = self.servers[from].nameless.clone();
        let history = self.servers[from].history;
        self.start_over(to);
        let to = &mut self.servers[to];
        if !same {
            to.executed.clear();
            to.rows.clear();
            to.nameless.clear();
            to.history = history;
        }
        to.executed.extend(names);
        to.rows.extend(rows);
        to.nameless.extend(nameless);
        to.purged = to.executed.clone();
    }

    fn switch(&mut self) {
        self.replicate();
        self.led_to = 1 - self.led_to;
        self.tell(|| format!("led to {}", self.led_to));
    }

    /// Both servers answer at the address, in turn, and nobody writes. Each
    /// can have something the other one lacks, and more is not to be copied.
    fn answer_in_turn(&mut self) {
        self.replicate();
        let before = self.copies;
        for _ in 0..8 {
            self.led_to = 1 - self.led_to;
            self.tell(|| format!("{} answers", self.led_to));
            self.ends_well();
        }
        if self.copies > before + 3 {
            self.fail("copied again and again");
        }
    }

    /// The marks an earlier release does not know are not there after it.
    fn as_an_earlier_release_leaves_it(&mut self) {
        self.metadata
            .set_source_mark(SourceMark::Place, DATABASE, None)
            .expect("no place");
        self.stands_on = None;
        self.tell(|| "the place was not recorded".to_owned());
    }

    /// The place that is recorded, where it is in the log of this server.
    fn placed(&self) -> Option<LogPlace> {
        let place = self.metadata.log_place(DATABASE).expect("the place");
        place.filter(|place| place.server == SERVERS[self.led_to])
    }

    /// Whether the log still has the file of `place`, from there on.
    fn has(&self, place: &LogPlace) -> bool {
        let is = self.places.get(&place.encoded());
        let file = self.servers[self.led_to].file(&place.file);
        file.is_some_and(|file| Some(&file.is) == is && file.can_be_read_from(place.position))
    }

    /// The rows without a name that are at the server that answers and not
    /// here, where nothing can tell of them.
    fn untold(&self, file: &str) -> Vec<u32> {
        let server = &self.servers[self.led_to];
        let nothing_tells = if let Some(place) = self.placed() {
            // Another file has the name, and was begun within the same second,
            // and can be read from the offset on.
            !self.has(&place)
                && server.file(&place.file).is_some_and(|file| {
                    file.can_be_read_from(place.position)
                        && match place.begun.expect("it is dated") {
                            FileBegun::At(time, _) => time == file.begun,
                            FileBegun::Until(time) => file.begun <= time,
                        }
                })
        } else {
            // It has no place in this log, by a switch, an earlier release or
            // a copy that could not ask for one, and saw nobody without the
            // mode. Where the file was read before, that is read again, but
            // for the one place there is being in the other server's log.
            let elsewhere = self.metadata.log_place(DATABASE).expect("the place");
            let begun = lineage::beginning_in(&self.metadata, DATABASE, SERVERS[server.id], file)
                .expect("the heads")
                .map(|head| head.begun)
                .filter(|_| elsewhere.is_none());
            let there = server.file(file).map(|file| file.begun);
            self.stands_on != Some(server.id)
                && !self.has_to_copy_without_a_place()
                && (begun.is_none() || begun != there)
        };
        let unseen = server.nameless.difference(&self.rows);
        unseen.copied().filter(|_| nothing_tells).collect()
    }

    fn has_to_copy_without_a_place(&self) -> bool {
        self.seen.contains_key(&self.led_to) || self.seen.values().any(|seen| *seen == Seen::Since)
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

    /// Copies everything, as `begin_resnapshot` and the copy after it do.
    fn copy(&mut self, why: &str) -> Result<(), Ended> {
        self.copy_for(None, why)
    }

    fn copy_for(&mut self, refused: Option<(usize, u32)>, why: &str) -> Result<(), Ended> {
        self.takes_its_own_history();
        self.tell(|| format!("copies: {why}"));
        self.tick()?;
        self.metadata
            .begin_resnapshot(DATABASE, None, NOW)
            .expect("begin");
        self.refused.extend(refused);
        self.rows.clear();
        self.copying = true;
        self.go_on_copying()
    }

    fn go_on_copying(&mut self) -> Result<(), Ended> {
        self.tick()?;
        let server = &self.servers[self.led_to];
        let (id, unnamed) = (server.id, server.mode != ON);
        let place = LogPlace {
            server: SERVERS[id].to_owned(),
            file: server.last().name(),
            position: server.last().end(),
            begun: Some(FileBegun::Until(self.clock)),
            outlived: false,
        };
        let (is, executed) = (server.last().is, set(&server.executed).to_string());
        let kept = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        if kept.is_none() {
            // In the order the copy writes them.
            let owed = self
                .metadata
                .owed_after_a_copy(DATABASE, SERVERS[id], unnamed)
                .expect("what is owed");
            self.mark(SourceMark::UnnamedOn, owed.as_deref());
            self.seen.remove(&id);
            for seen in self.seen.values_mut() {
                *seen = Seen::BeforeACopy;
            }
            if unnamed {
                self.seen.insert(id, Seen::Since);
            }
            self.tick()?;
            if self.rights {
                self.mark(SourceMark::Place, Some(&place.encoded()));
                self.places.insert(place.encoded(), is);
                self.tick()?;
            }
            let at = self.rights.then_some(&place);
            self.metadata
                .insert_snapshot_checkpoint_if_absent(
                    DATABASE,
                    "gtid",
                    Some(&executed),
                    at.map(|place| place.file.as_str()),
                    at.map(|place| place.position),
                    NOW,
                )
                .expect("a position");
            self.stands_on = self.rights.then_some(id);
            self.taken = self.servers[id].history;
            self.asked = None;
            // The rows are read in transactions that were opened with it.
            self.rows = self.servers[id].rows.clone();
            self.tick()?;
        }
        self.excused.clear();
        self.copying = false;
        self.copies += 1;
        Ok(())
    }

    fn mark(&self, mark: SourceMark, value: Option<&str>) {
        self.metadata
            .set_source_mark(mark, DATABASE, value)
            .expect("a mark");
    }

    /// Nothing is taken from a server that has another history than it had,
    /// before somebody was asked.
    fn takes_its_own_history(&self) {
        let server = &self.servers[self.led_to];
        if server.history != self.taken {
            self.fail("rows are taken from a server that was reset, and nobody was asked");
        }
    }

    /// Whether the log shows that it is another one than that of the place,
    /// where a stream begins in `begins`. It does not where the mirror has no
    /// place in it, where files of later numbers are all there is, as after a
    /// purge, or where the file of the name can be the same by what it says.
    /// Nor does it help where the server counts all of its numbers as purged.
    fn shows_another_log(&self, begins: &File, applied: &MysqlGtidSet) -> bool {
        let server = &self.servers[self.led_to];
        let Some(place) = self.placed().filter(|_| self.stands_on == Some(server.id)) else {
            return false;
        };
        let shows = if let Some(file) = server.file(&place.file) {
            match place.begun.expect("it is dated") {
                FileBegun::At(time, _) => time != file.begun,
                FileBegun::Until(time) => file.begun > time,
            }
        } else {
            let number = place.file.rsplit_once('.').expect("a number").1;
            !place.file.starts_with(begins.base)
                || begins.number < number.parse().expect("a number")
        };
        shows && !applied.minus(&set(&server.purged)).is_empty()
    }

    /// The history of the server is judged by the file it opened. Says whether
    /// it is another one, and somebody has to be asked.
    fn is_another(&self, head: &LogHead, first: bool, lost: Option<&str>) -> bool {
        let id = self.led_to;
        let said = lineage::log_opened_by_name(&self.metadata, DATABASE, head.clone(), first);
        let doubt = said.expect("the heads").doubt(lost);
        let Some((_, before, further)) = doubt else {
            return false;
        };
        let record = self.metadata.snapshot_checkpoint(DATABASE).expect("read");
        let applied = record.expect("a position").gtid_set.expect("by name");
        let applied = MysqlGtidSet::parse(&applied).expect("names");
        let server = &self.servers[id];
        let same = |last: &LogHead| {
            let file = server.file(&last.file);
            file.map(|file| file.begun == last.begun)
        };
        // The questions of `history_is_gone`.
        let is_same = before.as_ref().map(same);
        if further && is_same != Some(Some(false)) {
            return self.is_known(head, further, lost);
        }
        let (executed, purged) = (set(&server.executed), set(&server.purged));
        if !guard::has_given_out_again(&applied, &executed, &purged)
            || !further && is_same == Some(Some(true))
        {
            return self.is_known(head, further, lost);
        }
        true
    }

    /// Nothing is said against the log: it is known by this file from here on,
    /// where it is read.
    fn is_known(&self, head: &LogHead, further: bool, lost: Option<&str>) -> bool {
        if lost.is_none() {
            if further {
                lineage::log_opened_by_name(&self.metadata, DATABASE, head.clone(), false)
                    .expect("further");
            } else {
                lineage::log_renumbered(&self.metadata, DATABASE, head.clone()).expect("anew");
            }
        }
        false
    }

    /// The stream ends where somebody is asked.
    fn asks(&mut self) -> Result<bool, Ended> {
        self.tick()?;
        self.tell(|| "asks an operator".to_owned());
        self.asked = Some(self.led_to);
        Ok(false)
    }

    /// Waits for the mode, or for the server.
    fn waits(&mut self) -> Result<bool, Ended> {
        self.tell(|| "waits for gtid_mode".to_owned());
        self.owe()?;
        Ok(false)
    }

    fn owe(&mut self) -> Result<(), Ended> {
        let id = self.led_to;
        self.metadata
            .owe_for_server(DATABASE, SERVERS[id], true)
            .expect("a debt");
        self.seen.entry(id).or_insert(Seen::Since);
        self.tick()
    }

    /// One cycle. `Ok(true)` where it ends caught up.
    #[allow(clippy::too_many_lines)] // one look, in the order of its steps
    fn look(&mut self) -> Result<bool, Ended> {
        let id = self.led_to;
        if self.copying {
            self.go_on_copying()?;
        }
        let record = self
            .metadata
            .snapshot_checkpoint(DATABASE)
            .expect("read")
            .expect("a position");
        let mut position =
            StreamPosition::from_checkpoint(record, SourceFlavor::Mysql).expect("a position");
        let applied = position.gtid_set.clone().expect("by name");
        if !applied.minus(&set(&self.servers[id].executed)).is_empty() {
            self.tell(|| "waits: the server lacks transactions".to_owned());
            return Ok(false);
        }
        if self.servers[id].mode != ON {
            return self.waits();
        }
        self.tick()?;
        if self.asked == Some(id) {
            if self.rng.chance(50) {
                return Ok(false);
            }
            // A forced snapshot that names it.
            self.taken = self.servers[id].history;
            self.copy("somebody said so")?;
            return self.look();
        }

        let stand = Stand::of(&self.metadata, DATABASE, SERVERS[id], &position.file)
            .expect("where it stands");
        // The model's part of the dump: the newest file before which it had
        // nothing that is not here, if nothing that is needed is gone.
        let files = self.servers[id].files.clone();
        let mut gone = self.servers[id].executed.clone();
        for event in files.iter().flat_map(|file| &file.events) {
            event.name.map(|name| gone.remove(&name));
        }
        let first = files
            .iter()
            .rposition(|file| set(&file.before).minus(&applied).is_empty())
            .filter(|_| set(&gone).minus(&applied).is_empty());
        let another = self.servers[id].history != self.taken;
        if another && !first.is_some_and(|first| self.shows_another_log(&files[first], &applied)) {
            // It is taken for the server it was, and what it has under the old
            // numbers is not read.
            self.taken = self.servers[id].history;
            self.excused.extend(self.servers[id].rows.iter().copied());
        }
        let Some(first) = first else {
            self.copy("transactions that are needed were purged")?;
            return self.look();
        };
        let last = files.last().map(File::name);
        let mut owed_until = last.filter(|_| stand.owes());
        let untold = self.untold(&position.file);
        self.excused.extend(untold);
        self.tick()?;
        let begins = files[first].name();
        let mut step = stand.begins(&begins);
        if step == Step::Look {
            step = self.look_at_the_place(&stand, &files[first]);
        }
        let (first, from) = match &step {
            Step::Copy(Copy { why, started_over }) => {
                self.tick()?;
                let head = head_of(id, &files[first]);
                let shown = started_over.then_some(why.as_str());
                if self.is_another(&head, true, shown) {
                    return self.asks();
                }
                let placed = self.placed();
                if placed.as_ref().is_some_and(|place| self.has(place))
                    || placed.is_none() && !self.has_to_copy_without_a_place()
                {
                    self.fail(&format!("a copy without a new reason: {why}"));
                }
                self.copy(why)?;
                return self.look();
            }
            Step::AtThePlace => {
                let place = stand.place().expect("a place");
                let file = files.iter().position(|file| file.name() == place.file);
                (file.expect("it was looked at"), place.position)
            }
            Step::AsBegun | Step::Look => (first, 4),
        };
        let at_the_place = step == Step::AtThePlace;
        self.read(
            &mut position,
            &files,
            first,
            from,
            at_the_place,
            &mut owed_until,
        )
    }

    /// What follows from the place, where a stream begins in `first`.
    fn look_at_the_place(&mut self, stand: &Stand, first: &File) -> Step {
        let id = self.led_to;
        let begins = first.name();
        let number = u32::try_from(id).expect("small");
        if let Some(told) = stand.told_by_its_file(&begins, Some((first.begun, number))) {
            self.spared += 1;
            self.tell(|| format!("{begins} tells: {told:?}"));
            return told;
        }
        let place = stand.place().expect("a place");
        let there = self.servers[id].file(&place.file);
        let look = there.map_or(Look::NoFile, |file| Look::File {
            begun: Some((file.begun, number)),
            readable: file.can_be_read_from(place.position),
        });
        let step = stand.seen(&look, &begins);
        self.tell(|| format!("stands at {place:?}, sees {look:?}: {step:?}"));
        step
    }

    /// Reads the log from `from` in the file `first`.
    fn read(
        &mut self,
        position: &mut StreamPosition,
        files: &[File],
        first: usize,
        from: u64,
        at_the_place: bool,
        owed_until: &mut Option<String>,
    ) -> Result<bool, Ended> {
        let id = self.led_to;
        // Read from there to the last file, its log has told everything.
        let placed = self.placed().is_some();
        position.sent_by = Some(SERVERS[id].to_owned());
        position.asked_at = Some(self.clock);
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
            self.or_rest(position, &mut durable, files)?;
            let head = head_of(id, file);
            if self.is_another(&head, begins, None) {
                return self.asks();
            }
            self.takes_its_own_history();
            let first = begins && !at_the_place;
            let before = durable.place.clone().filter(|_| first);
            position.opened(head, before.as_ref(), first);
            let owed = owed_until.is_some();
            pay_what_is_owed(&self.metadata, DATABASE, position, owed_until).expect("paid");
            if owed && owed_until.is_none() && placed && index + 1 == files.len() {
                self.seen.remove(&id);
            }
            self.or_rest(position, &mut durable, files)?;
            if !(begins && at_the_place) {
                position.pos = HEAD;
            }
            for event in &file.events {
                if begins && at_the_place && event.end <= from {
                    continue;
                }
                let Some((server, number)) = event.name else {
                    return self.refused(event.row, position, &mut durable, files);
                };
                let sid = [[0xaa; 16], [0xbb; 16]][server];
                let applied = position.gtid_set.as_mut().expect("by name");
                position.pos = event.end;
                if applied.contains(sid, None, number) {
                    continue;
                }
                applied.add_event(sid, None, number).expect("a name");
                self.rows.insert(event.row);
                self.tick()?;
                self.store(position, &mut durable);
                self.stands_on = Some(id);
                self.note_the_place(position, files);
                self.or_rest(position, &mut durable, files)?;
            }
        }
        self.rest(position, &mut durable, files);
        self.stands_on = Some(id);
        self.taken = self.servers[id].history;
        self.asked = None;
        Ok(true)
    }

    /// The stream ends at a transaction without a name.
    fn refused(
        &mut self,
        row: u32,
        position: &StreamPosition,
        durable: &mut DurablePoint,
        files: &[File],
    ) -> Result<bool, Ended> {
        self.tell(|| format!("refused at row {row}"));
        self.rest(position, durable, files);
        self.owe()?;
        if self.rng.chance(20) {
            // The mode is taken down again just then.
            self.step_mode(false);
            return Ok(false);
        }
        // One that is here already was written before a copy, in the file in
        // which that was made, and is read again on the way to the place.
        if self.refused.contains(&(self.led_to, row)) {
            self.fail(&format!("copied again for row {row}"));
        }
        self.copy_for(Some((self.led_to, row)), "a transaction without a name")?;
        self.look()
    }

    fn rest(&mut self, position: &StreamPosition, durable: &mut DurablePoint, files: &[File]) {
        follow_the_log(&mut self.metadata, DATABASE, position, durable).expect("at rest");
        self.note_the_place(position, files);
    }

    /// A stream records the place in a file it has opened.
    fn note_the_place(&mut self, position: &StreamPosition, files: &[File]) {
        let Some(place) = self.placed() else { return };
        if !position.heads.iter().any(|head| head.file == place.file) {
            return;
        }
        let file = files.iter().find(|file| file.name() == place.file);
        if let Some(file) = file {
            self.places.insert(place.encoded(), file.is);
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
        if self.rng.chance(35) {
            self.fuse = Some((self.rng.below(14), self.rng.chance(60)));
        }
        self.ends_well();
    }

    fn ends_well(&mut self) {
        let ended = self.look();
        self.fuse = None;
        match ended {
            Ok(true) => {
                let server = &self.servers[self.led_to];
                let missing = server
                    .rows
                    .difference(&self.rows)
                    .filter(|row| !self.excused.contains(row))
                    .collect::<Vec<_>>();
                if !missing.is_empty() {
                    self.fail(&format!("caught up without the rows {missing:?}"));
                }
                self.tell(|| "caught up".to_owned());
            }
            Ok(false) | Err(Ended::Off) => {}
            Err(Ended::Crash) => {
                let path = self.directory.path().join("meta.db");
                self.metadata = MetaStore::open(&path).expect("metadata");
            }
        }
    }

    fn run(&mut self, steps: usize) -> (usize, usize) {
        self.cycle();
        for step in 1..=steps {
            self.step = step;
            match self.rng.below(100) {
                0..22 => {
                    let named = self.rng.chance(60);
                    self.write(named);
                }
                22..29 => self.next_file(),
                29..43 => self.step_mode(false),
                43..61 => self.step_mode(true),
                61..64 => self.purge(),
                64..67 => self.start_over(self.led_to),
                67 => self.lose_the_end(),
                68 => self.reset(),
                69..74 => self.switch(),
                74 => self.answer_in_turn(),
                75 => self.rights = !self.rights,
                76 if !self.copying => self.as_an_earlier_release_leaves_it(),
                _ => self.cycle(),
            }
        }
        while self.servers[self.led_to].mode != ON {
            self.step_mode(true);
        }
        self.cycle();
        self.cycle();
        (self.copies, self.spared)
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
    let (copies, spared) = (base..base + number("PINTAIL_PLACE_SIM_SEEDS", 60))
        .map(|seed| Simulation::new(seed, false).run(steps))
        .fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1));
    println!("{spared} looks spared, {copies} copies");
}
