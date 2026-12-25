//! Transactions without a GTID against a reference model of two servers.
//!
//! A seeded generator plays the servers and their operator: writes with and
//! without a name, the steps of `gtid_mode`, new log files, purges, logs that
//! are numbered anew, a switch to the other server and back. The mirror looks
//! at the one it is led to as a cycle does, over the real control plane, the
//! real record of the place and the real decisions about it; the server's side
//! of a dump is the model's. A look is ended by a crash or a lost connection
//! between any two of its steps.
//!
//! What has to hold: a mirror that says it is caught up has every row of the
//! server it reads, but for those that nothing could tell it of, which are
//! named here one by one; and nothing is copied again without a new reason.
//!
//! `PINTAIL_PLACE_SIM_SEEDS`, `PINTAIL_PLACE_SIM_SEED_BASE` and
//! `PINTAIL_PLACE_SIM_STEPS` widen a run; `PINTAIL_PLACE_SIM_SEED` replays one
//! seed and tells its steps.

use std::collections::{BTreeMap, BTreeSet};

use pintail_meta::{LogPlace, MetaStore, SnapshotCheckpointRecord, SourceMark};
use pintail_probe::SourceFlavor;

use crate::{
    ApplyBatch, DurablePoint, StreamPosition, checkpoint_settings, follow_the_log,
    gtid::MysqlGtidSet,
    lineage::{self, LogHead, Reopened},
    pay_what_is_owed,
    place::{Look, Stand, Step},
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
    number: u32,
    begun: u32,
    /// The transactions with a name in the log before it.
    before: Names,
    events: Vec<Event>,
}

impl File {
    fn name(&self) -> String {
        format!("bin.{:06}", self.number)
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
    /// How many times it left `ON`.
    times: u32,
    files: Vec<File>,
    /// Those with a name that are in the log or were.
    logged: Names,
    executed: Names,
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

    fn next_file(&mut self, number: u32, clock: u32) {
        self.files.push(File {
            number,
            begun: clock,
            before: self.logged.clone(),
            events: Vec::new(),
        });
    }

    fn last(&self) -> &File {
        self.files.last().expect("a file")
    }
}

/// What ended a look at the server before its end.
enum Ended {
    Crash,
    /// The connection, or the wait for the server.
    Off,
}

#[allow(clippy::struct_excessive_bools)] // independent facts of one run
struct Simulation {
    seed: u64,
    told: bool,
    step: usize,
    rng: Rng,
    clock: u32,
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
    /// Why another copy may be made since the last one.
    reasons: Vec<String>,
    /// Rows that nothing can tell the mirror of.
    excused: BTreeSet<u32>,
    /// The server whose log the place was in, if there is one.
    stands_on: Option<usize>,
    /// The servers that were seen without `gtid_mode = ON` since the last copy,
    /// and which of the times they were so.
    seen: BTreeSet<(usize, u32)>,
    /// When a row was written without a name: at which server, and which of
    /// the times that did not name all of them.
    written: BTreeMap<u32, (usize, u32)>,
    /// The place is one a copy named, and no stream has opened it.
    by_copy: bool,
    /// The servers whose log was started over, and not opened since.
    anew: BTreeSet<usize>,
    /// A log was started over since then.
    started_over: bool,
    copies: usize,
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
        let numbers = [1, if rng.chance(50) { 1 } else { 4 }];
        let servers = [0, 1].map(|id| Server {
            id,
            mode: ON,
            times: 0,
            files: vec![File {
                number: numbers[id],
                begun: 1,
                before: Names::new(),
                events: Vec::new(),
            }],
            logged: Names::new(),
            executed: Names::new(),
            rows: BTreeSet::new(),
            nameless: BTreeSet::new(),
            next: 1,
        });
        Self {
            seed,
            told,
            step: 0,
            rng,
            clock: 1,
            row: 0,
            servers,
            led_to: 0,
            rights: true,
            directory,
            metadata,
            rows: BTreeSet::new(),
            copying: true,
            fuse: None,
            reasons: vec!["the first copy".to_owned()],
            excused: BTreeSet::new(),
            stands_on: None,
            seen: BTreeSet::new(),
            written: BTreeMap::new(),
            started_over: false,
            by_copy: true,
            anew: BTreeSet::new(),
            copies: 0,
        }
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

    fn write(&mut self, named: bool) {
        self.row += 1;
        let (row, length) = (self.row, 100 + 10 * self.rng.below(4));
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
            let server = &self.servers[self.led_to];
            self.written.insert(row, (server.id, server.times));
            self.reasons.push(format!("row {row} without a name"));
        }
        self.tell(|| format!("row {row} on {} as {name:?}", self.led_to));
    }

    fn next_file(&mut self) {
        self.clock += 1;
        let server = &mut self.servers[self.led_to];
        let number = server.last().number + 1;
        server.next_file(number, self.clock);
        let name = server.last().name();
        self.tell(|| format!("{name} on {}", self.led_to));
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
        server.times += u32::from(server.mode == ON);
        server.mode = to;
        self.tell(|| format!("gtid_mode = {} on {}", MODES[to], self.led_to));
        self.next_file();
    }

    fn purge(&mut self) {
        self.next_file();
        let server = &mut self.servers[self.led_to];
        let last = server.files.len() - 1;
        let gone = server.files.drain(..last).flat_map(|file| file.events);
        // Of a log that was started over nobody knows what it had.
        let nameless = gone.filter(|event| event.name.is_none());
        let nameless = nameless.map(|event| event.row).collect::<Vec<_>>();
        if self.anew.contains(&self.led_to) {
            self.excused.extend(nameless);
        }
        self.reasons.push("a purge".to_owned());
        self.tell(|| "all but the last file purged".to_owned());
    }

    /// The log is started over. What it held without a name is gone with it.
    fn number_anew(&mut self) {
        self.clock += 1;
        let server = &mut self.servers[self.led_to];
        let number = match self.rng.below(3) {
            0 => server.last().number,
            1 => 1,
            _ => server.last().number + 5,
        };
        server.files.clear();
        server.logged.clear();
        server.next_file(number, self.clock);
        self.excused.extend(server.nameless.iter().copied());
        self.started_over = true;
        self.anew.insert(self.led_to);
        if number > 1 {
            self.reasons.push("a file that is gone".to_owned());
        }
        self.tell(|| format!("log started over at {number} on {}", self.led_to));
    }

    /// The other server gets what this one has. By their names, or, where it
    /// takes such too, all transactions.
    fn replicate(&mut self) {
        let from = self.led_to;
        let to = 1 - from;
        let rows = self.servers[from]
            .files
            .iter()
            .flat_map(|file| &file.events);
        let missing = rows
            .filter(|event| !self.servers[to].rows.contains(&event.row))
            .cloned()
            .collect::<Vec<_>>();
        // Files that are gone cannot be read by it either.
        let names = self.servers[from].executed.clone();
        for event in missing {
            if event.name.is_none() && self.servers[to].mode == ON {
                continue;
            }
            let length = 100 + 10 * self.rng.below(4);
            self.servers[to].log(event.name, event.row, length);
            if event.name.is_none() {
                self.reasons
                    .push(format!("row {} got there without a name", event.row));
            }
        }
        if !names.is_subset(&self.servers[to].executed) {
            // Set up from a backup of the other, then.
            let rows = self.servers[from].rows.clone();
            let nameless = self.servers[from].nameless.clone();
            let to = &mut self.servers[to];
            to.executed.extend(names);
            to.rows.extend(rows);
            to.nameless.extend(nameless);
        }
    }

    fn switch(&mut self) {
        self.replicate();
        self.led_to = 1 - self.led_to;
        if !self.seen.is_empty() {
            self.reasons.push("another server after a mode".to_owned());
        }
        let log = self.servers[self.led_to].files.iter();
        if log.flat_map(|file| &file.events).any(|e| e.name.is_none()) {
            self.reasons.push("another log that has such".to_owned());
        }
        self.tell(|| format!("led to {}", self.led_to));
    }

    /// The marks an earlier release does not know are not there after it.
    fn as_an_earlier_release_leaves_it(&mut self) {
        self.metadata
            .set_source_mark(SourceMark::Place, DATABASE, None)
            .expect("no place");
        self.tell(|| "the place was not recorded".to_owned());
        // Its file is known, by how it began. Purged, that says nothing.
        self.excused.extend(self.unseen_without_a_name());
        self.stands_on = None;
        if !self.seen.is_empty() {
            self.reasons.push("a mode where it has no place".to_owned());
        }
    }

    /// Rows of transactions without a name that are at the server and not here.
    fn unseen_without_a_name(&self) -> Vec<u32> {
        let server = &self.servers[self.led_to];
        let unseen = server.nameless.difference(&self.rows);
        unseen.copied().collect()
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
        self.tell(|| format!("copies: {why}"));
        if !self.copying {
            // What a server is owed for cannot be read in a log that is gone.
            let gone = self.started_over && !self.seen.is_empty();
            if self.reasons.is_empty() && !gone {
                self.fail(&format!("a copy without a new reason: {why}"));
            }
            self.tick()?;
            self.metadata
                .begin_resnapshot(DATABASE, None, NOW)
                .expect("begin");
            self.rows.clear();
            self.copying = true;
            self.reasons.clear();
            self.seen.clear();
            self.started_over = false;
        }
        self.tick()?;
        let server = &self.servers[self.led_to];
        let (id, mode) = (server.id, server.mode);
        let (file, position) = (server.last().name(), server.last().end());
        let executed = set(&server.executed).to_string();
        if self
            .metadata
            .snapshot_checkpoint(DATABASE)
            .expect("read")
            .is_none()
        {
            // In the order the copy writes them.
            if mode != ON {
                self.seen.insert((id, self.servers[id].times));
                self.mark(SourceMark::UnnamedOn, SERVERS[id]);
                self.tick()?;
            }
            if self.rights {
                let place = LogPlace {
                    server: SERVERS[id].to_owned(),
                    file: file.clone(),
                    position,
                    begun: None,
                };
                self.mark(SourceMark::Place, &place.encoded());
                self.tick()?;
            }
            self.stands_on = self.rights.then_some(id);
            self.by_copy = true;
            self.anew.remove(&id);
            let at = self.rights.then_some(());
            self.metadata
                .insert_snapshot_checkpoint_if_absent(
                    DATABASE,
                    "gtid",
                    Some(&executed),
                    at.map(|()| file.as_str()),
                    at.map(|()| position),
                    NOW,
                )
                .expect("a position");
            if !self.rights && mode != ON {
                self.reasons.push("a copy that has no place".to_owned());
            }
            self.tick()?;
        }
        self.rows = self.servers[self.led_to].rows.clone();
        self.excused.clear();
        self.copying = false;
        self.copies += 1;
        Ok(())
    }

    fn mark(&self, mark: SourceMark, value: &str) {
        self.metadata
            .set_source_mark(mark, DATABASE, Some(value))
            .expect("a mark");
    }

    /// One cycle. `Ok(true)` where it ends caught up.
    #[allow(clippy::too_many_lines)] // one look, in the order of its steps
    fn look(&mut self) -> Result<bool, Ended> {
        let id = self.led_to;
        if self.copying {
            self.copy("one that was begun")?;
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
            self.tell(|| "waits for gtid_mode".to_owned());
            self.tick()?;
            self.metadata
                .owe_for_server(DATABASE, SERVERS[id], true)
                .expect("a debt");
            self.seen.insert((id, self.servers[id].times));
            if self.stands_on != Some(id) {
                self.reasons.push("a mode where it has no place".to_owned());
            }
            return Ok(false);
        }
        self.tick()?;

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
        let Some(first) = first else {
            self.reasons.push("purged transactions".to_owned());
            self.copy("transactions that are needed were purged")?;
            return self.look();
        };
        let owed_until = files.last().filter(|_| self.rights).map(File::name);
        let mut owed_until = owed_until.filter(|_| stand.owes());
        // It stands on another server, or nowhere, and the mode of this one was
        // not seen: nothing tells of what was written without a name.
        if self.stands_on != Some(id) {
            let unseen = self.unseen_without_a_name();
            let unseen = unseen
                .into_iter()
                .filter(|row| !self.seen.contains(&self.written[row]))
                .collect::<Vec<_>>();
            self.excused.extend(unseen);
        }
        // A copy names the file and not how it began: one that has the name in
        // a log that was started over just then is taken for it.
        if self.by_copy && self.anew.contains(&id) {
            let unseen = self.unseen_without_a_name();
            self.excused.extend(unseen);
        }
        self.tick()?;
        let begins = files[first].name();
        let mut step = stand.begins(&begins);
        if step == Step::Look {
            let place = stand.place().expect("a place");
            let there = files.iter().find(|file| file.name() == place.file);
            let look = match there {
                None => Look::NoFile,
                Some(file) => Look::File {
                    begun: Some((file.begun, u32::try_from(id).expect("small"))),
                    readable: file.can_be_read_from(place.position),
                },
            };
            step = stand.seen(&look, &begins);
            self.tell(|| format!("stands at {place:?}, sees {look:?}: {step:?}"));
        }
        if step == Step::FromTheStart && !self.rights {
            let unseen = self.unseen_without_a_name();
            self.excused.extend(unseen);
        }
        let (first, from) = match step.clone() {
            Step::FromTheStart if self.rights => (0, 4),
            Step::Copy(why) => {
                self.copy(&why)?;
                return self.look();
            }
            Step::AtThePlace => {
                let place = stand.place().expect("a place");
                let file = files.iter().position(|file| file.name() == place.file);
                (file.expect("it was looked at"), place.position)
            }
            Step::AsBegun | Step::Look | Step::FromTheStart => (first, 4),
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
            let head = LogHead {
                file: file.name(),
                begun: file.begun,
                server: u32::try_from(id).expect("small"),
                sent_by: Some(SERVERS[id].to_owned()),
            };
            self.head_is_known(&head, begins);
            let first = begins && !at_the_place;
            let before = durable.place.clone().filter(|_| first);
            position.opened(head, before.as_ref(), first);
            pay_what_is_owed(&self.metadata, DATABASE, position, owed_until).expect("paid");
            self.or_rest(position, &mut durable)?;
            if !(begins && at_the_place) {
                position.pos = HEAD;
            }
            for event in &file.events {
                if begins && at_the_place && event.end <= from {
                    continue;
                }
                let Some((server, number)) = event.name else {
                    self.tell(|| format!("refused at row {}", event.row));
                    follow_the_log(&mut self.metadata, DATABASE, position, &mut durable)
                        .expect("at rest");
                    if self.rng.chance(20) {
                        // The mode is taken down again just then.
                        self.step_mode(false);
                        return Ok(false);
                    }
                    self.copy("a transaction without a name")?;
                    return self.look();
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
                self.by_copy = false;
                self.anew.remove(&id);
                self.or_rest(position, &mut durable)?;
            }
        }
        follow_the_log(&mut self.metadata, DATABASE, position, &mut durable).expect("at rest");
        self.stands_on = Some(id);
        self.by_copy = false;
        self.anew.remove(&id);
        Ok(true)
    }

    /// A step that a lost connection can end: the stream comes to rest then.
    fn or_rest(
        &mut self,
        position: &StreamPosition,
        durable: &mut DurablePoint,
    ) -> Result<(), Ended> {
        self.tick().inspect_err(|ended| {
            if matches!(ended, Ended::Off) {
                follow_the_log(&mut self.metadata, DATABASE, position, durable).expect("at rest");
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

    /// The server's history is all there, so a log that was started over is
    /// known by the files it has now.
    fn head_is_known(&self, head: &LogHead, first: bool) {
        let said = lineage::log_opened_by_name(&self.metadata, DATABASE, head.clone(), first);
        match said.expect("the heads") {
            Reopened::Fine => {}
            Reopened::StartedOver { .. } => {
                lineage::log_renumbered(&self.metadata, DATABASE, head.clone()).expect("anew");
            }
            Reopened::Further { .. } => {
                lineage::log_opened_by_name(&self.metadata, DATABASE, head.clone(), false)
                    .expect("further");
            }
        }
    }

    fn cycle(&mut self) {
        if self.rng.chance(35) {
            self.fuse = Some((self.rng.below(14), self.rng.chance(60)));
        }
        let ended = self.look();
        self.fuse = None;
        if ended.is_err() && self.stands_on != Some(self.led_to) {
            // It may have come to stand here, and may not.
            self.stands_on = None;
        }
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

    fn run(&mut self, steps: usize) -> usize {
        self.cycle();
        for step in 1..=steps {
            self.step = step;
            match self.rng.below(100) {
                0..22 => {
                    let named = self.rng.chance(60);
                    self.write(named);
                }
                22..30 => self.next_file(),
                30..44 => self.step_mode(false),
                44..62 => self.step_mode(true),
                62..65 => self.purge(),
                65..67 => self.number_anew(),
                67..72 => self.switch(),
                72..74 => self.rights = !self.rights,
                74..75 if !self.copying => self.as_an_earlier_release_leaves_it(),
                _ => self.cycle(),
            }
        }
        while self.servers[self.led_to].mode != ON {
            self.step_mode(true);
        }
        self.cycle();
        self.cycle();
        self.copies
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
    let copies = (base..base + number("PINTAIL_PLACE_SIM_SEEDS", 60))
        .map(|seed| Simulation::new(seed, false).run(steps))
        .sum::<usize>();
    println!("{copies} copies");
}
