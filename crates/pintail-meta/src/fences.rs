//! Copy fences: how far into the source's log each table's copy reaches.
//!
//! A table copied while its database is live is ahead of the stream, which
//! must pass over what the copy already holds. The fence records where the
//! copy was read. It belongs to the table's NAME, in lower case, and every
//! write and removal of one is here. A rename moves it with whatever else is
//! kept in the settings about the table.
//!
//! A copy is a snapshot of that position, but reads each table by name, and
//! later: how far the source had got by then is the second mark.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};

use crate::{MetaStore, NAMED};

/// The source position a table's copy was read at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotFence {
    /// The log file the source was writing.
    pub file: String,
    /// The offset it had reached in it.
    pub position: u64,
    /// The transactions it had executed, when it names them. A fence stored
    /// by a release before 0.1.8 has none.
    pub gtid_set: Option<String>,
}

/// Which position of a table's copy is meant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyMark {
    /// Where the copy's snapshot was taken: what the source did up to there
    /// is in the copy.
    Holds,
    /// Where the source stood once the copy had the table locked for its
    /// first read. A table renamed since the snapshot was taken and up to
    /// there was read under a name that was another table's before. A repair
    /// of single rows reads by name as well, and leaves the mark for them.
    ReadTo,
}

impl CopyMark {
    const ALL: [Self; 2] = [Self::Holds, Self::ReadTo];

    const fn key(self) -> &'static str {
        match self {
            Self::Holds => "cdc_snapshot_fence",
            Self::ReadTo => "cdc_copy_read_to",
        }
    }
}

/// What is kept about the server a database's position belongs to. All of it
/// goes with the position, when every table is copied anew, and counts only at
/// the position it was written for or followed to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceMark {
    /// When the log files a stream opened were begun.
    LogHeads,
    /// The server a position by file and offset was read from, until a
    /// stream has opened its log.
    CopiedFrom,
    /// The highest row version stored, where it lies above the numbers of
    /// the transactions applied.
    VersionFloor,
    /// The transactions applied that changed nothing mirrored, of the
    /// servers and tags none of whose transactions has.
    WithoutEffect,
    /// The place in a server's log that the position stands for: [`LogPlace`].
    /// It counts at that position alone.
    Place,
    /// The servers that were seen without `gtid_mode = ON`: [`Owed`]. What one
    /// wrote then can be told in its own log alone, from the place on. It is
    /// owed for until everything is copied from it, or until that log is read
    /// past the time.
    UnnamedOn,
    /// The servers whose log told that they are not what they were:
    /// [`DoubtedServer`]. It outlives a copy from another one.
    Doubted,
}

impl SourceMark {
    /// What a backup calls it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LogHeads => "log_heads",
            Self::CopiedFrom => "copied_from",
            Self::VersionFloor => "version_floor",
            Self::WithoutEffect => "without_effect",
            Self::Place => "place",
            Self::UnnamedOn => "unnamed_on",
            Self::Doubted => "doubted",
        }
    }

    /// All of them.
    pub const ALL: [Self; 7] = [
        Self::LogHeads,
        Self::CopiedFrom,
        Self::VersionFloor,
        Self::WithoutEffect,
        Self::Place,
        Self::UnnamedOn,
        Self::Doubted,
    ];

    /// Those that release 0.1.9 does not know. It moves the position, copies
    /// tables and follows the marks it has, and leaves these as they were.
    const SINCE_0_1_9: [Self; 3] = [Self::Place, Self::UnnamedOn, Self::Doubted];

    /// The mark as a checkpoint writes it beside its position.
    #[must_use]
    pub fn entry(self, database_id: &str, value: String) -> (String, String) {
        (self.key(database_id), value)
    }

    fn key(self, database_id: &str) -> String {
        format!("cdc.{}.{database_id}", self.name())
    }
}

/// A server that did not give every transaction a GTID when it was seen.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Owed {
    /// The server, by its UUID.
    pub server: String,
    /// The servers that every table was copied from since, which can be this
    /// one. What it wrote matters at any other.
    pub settled_by: Vec<String>,
    /// The server that everything is being copied from at the moment. Nothing
    /// is settled before every table is whole.
    pub copying: Option<String>,
    /// It was seen so again after it was copied from.
    pub since: bool,
    /// A table by itself was copied from it since.
    pub in_part: bool,
    /// The copy is made for nothing but what is owed. Two servers that each
    /// wrote so and answer in turn would be copied in a circle, if either copy
    /// had the other one owed for again.
    pub in_turn: bool,
}

impl Owed {
    /// Whether what the server wrote without a GTID may be missing here, and
    /// not be shown, where `server` answers and its log was not read before.
    #[must_use]
    pub fn counts_at(&self, server: &str) -> bool {
        let own = self.server == server;
        if let Some(copied) = &self.copying {
            return copied != server || own && self.since;
        }
        let by = |name: &str| self.settled_by.iter().any(|by| by == name);
        let has_it_all = by(&self.server) && !self.since;
        let is_like_it = !own && by(server);
        !has_it_all && !is_like_it
    }

    /// Whether the log of the server itself has yet to be read past that.
    #[must_use]
    pub fn is_unread(&self) -> bool {
        self.copying.is_none() && (self.since || !self.settled_by.contains(&self.server))
    }
}

/// A server whose log told that its history is not the one that was read here.
/// An operator is asked about it, whichever server answers meanwhile, until he
/// has a copy made from it or until its own log takes that back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DoubtedServer {
    /// What the server calls itself.
    pub server: String,
    /// What its log told.
    pub why: String,
    /// It may be another server of that name.
    pub another: bool,
    /// Its file began when the one did that was read, and is another one all
    /// the same: no look at it takes that back.
    pub for_good: bool,
    /// Since when, in RFC 3339.
    pub since: String,
    /// The places that were read in its log. They are there again if this was
    /// a mistake, or if another server answered for a while.
    pub read: Vec<PlaceRead>,
}

/// A place in a log that was read, and that says whether a log is that one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaceRead {
    /// The file.
    pub file: String,
    /// The offset.
    pub position: u64,
    /// When the file was begun, and by the server of which number.
    pub begun: Option<(u32, u32)>,
    /// It has to be there. The others can have been purged.
    pub needed: bool,
}

/// A place in the log of one server: all that says so, or nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LogPlace {
    /// Whose log it is, by the UUID.
    pub server: String,
    /// The file.
    pub file: String,
    /// The offset in it.
    pub position: u64,
    /// When the file says that it was begun, in Unix seconds, and by the
    /// server of which number. It says the same for as long as it is there.
    pub begun: (u32, u32),
    /// The transactions that are here and may be in a later file of this log,
    /// as they were read elsewhere. The others are in this one or before it.
    pub ahead: String,
    /// Where the mirror has gone on and the place stayed behind: the file it has
    /// come to and the offset, and when that says that it was begun.
    pub went_on: Option<(String, u64, (u32, u32))>,
}

impl LogPlace {
    /// The place as a checkpoint writes it beside its position.
    #[must_use]
    pub fn entry(&self, database_id: &str) -> (String, String) {
        SourceMark::Place.entry(database_id, self.encoded())
    }

    /// The same beside a position further on, `at` of `file`: a stream has gone
    /// on, and it is not known yet that nothing was passed over. The position tells
    /// a place that an earlier release has left behind.
    #[must_use]
    pub fn entry_beside(&self, database_id: &str, (file, at): (&str, u64)) -> (String, String) {
        if (file, at) == (&self.file, self.position) {
            return self.entry(database_id);
        }
        let went_on = self.went_on.as_ref().filter(|(to, ..)| to == file);
        let (begun, by) = went_on.map_or((0, 0), |(.., begun)| *begun);
        let value = format!("{}\n{at} {begun} {by} {file}", self.encoded());
        SourceMark::Place.entry(database_id, value)
    }

    /// The place as it is stored.
    #[must_use]
    pub fn encoded(&self) -> String {
        let ahead = self.ahead.split_whitespace().collect::<String>();
        format!(
            "{} {} {} {} {ahead}- {}",
            self.server, self.position, self.begun.0, self.begun.1, self.file,
        )
    }

    fn decoded(stored: &str) -> Option<Self> {
        let mut parts = stored.splitn(6, ' ');
        Some(Self {
            server: parts.next()?.to_owned(),
            position: parts.next()?.parse().ok()?,
            begun: (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?),
            ahead: parts.next()?.strip_suffix('-')?.to_owned(),
            file: parts.next().filter(|file| !file.is_empty())?.to_owned(),
            went_on: None,
        })
    }
}

/// What [`LogPlace::entry_beside`] writes of the position.
fn read_beside(stored: &str) -> Option<(u64, (u32, u32), String)> {
    let mut parts = stored.splitn(4, ' ');
    let position = parts.next()?.parse().ok()?;
    let begun = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    Some((position, begun, parts.next()?.to_owned()))
}

/// The servers as they are stored, with a space between them: the name, the
/// one that is copied from, whether it was seen again, and who settled it.
fn written(servers: &[Owed]) -> Option<String> {
    let servers = servers.iter().map(|owed| {
        format!(
            "{} {} {} {} {} {}",
            owed.server,
            owed.copying.as_deref().unwrap_or("-"),
            if owed.since { "again" } else { "-" },
            if owed.in_part { "part" } else { "-" },
            if owed.in_turn { "turn" } else { "-" },
            owed.settled_by.join(",")
        )
    });
    Some(servers.collect::<Vec<_>>().join(";")).filter(|stored| !stored.is_empty())
}

fn read_owed(stored: &str) -> Option<Owed> {
    let mut parts = stored.splitn(6, ' ');
    let server = parts.next().filter(|server| !server.is_empty())?.to_owned();
    let copying = parts.next()?;
    let since = parts.next()? == "again";
    let in_part = parts.next()? == "part";
    let in_turn = parts.next()? == "turn";
    let settled_by = parts.next()?.split(',').filter(|name| !name.is_empty());
    Some(Owed {
        server,
        settled_by: settled_by.map(str::to_owned).collect(),
        copying: (copying != "-").then(|| copying.to_owned()),
        since,
        in_part,
        in_turn,
    })
}

/// What is owed when a copy of everything from `server` is begun.
pub(crate) fn begun_from(
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
) -> Result<Option<String>> {
    let mut servers = metadata.servers_owed_for(database_id)?;
    let place = metadata.log_place(database_id)?;
    let has_place = place.is_some_and(|place| Some(place.server.as_str()) == server);
    let owes = |known: &Owed| server.is_some_and(|server| known.counts_at(server));
    let in_turn = !has_place && servers.iter().any(owes);
    for known in &mut servers {
        // One that was cut short is begun again for the same as before, from
        // whichever server.
        if known.copying.is_none() {
            known.in_turn = in_turn;
        }
    }
    Ok(written(&servers))
}

/// Which servers are doubted once everything is copied from `server`, which an
/// operator has let pass, or its log.
pub(crate) fn doubted_but(
    metadata: &MetaStore,
    database_id: &str,
    server: Option<&str>,
) -> Result<Option<String>> {
    let mut servers = metadata.doubted_servers(database_id)?;
    servers.retain(|doubted| Some(doubted.server.as_str()) != server);
    Ok(doubted_as_text(&servers))
}

/// The servers as they are stored: a line for each, with tabs between what is
/// known of it and the places last.
fn doubted_as_text(servers: &[DoubtedServer]) -> Option<String> {
    let lines = servers.iter().map(|doubted| {
        let kind = |is: bool, name: &'static str| if is { name } else { "-" };
        let known = [
            doubted.server.clone(),
            kind(doubted.another, "another").to_owned(),
            kind(doubted.for_good, "for_good").to_owned(),
            doubted.since.clone(),
            doubted.why.clone(),
        ];
        let read = doubted.read.iter().map(|read| {
            let (begun, by) = read.begun.map_or_else(
                || ("-".to_owned(), "-".to_owned()),
                |(begun, by)| (begun.to_string(), by.to_string()),
            );
            let needed = kind(read.needed, "needed");
            format!("{} {begun} {by} {needed} {}", read.position, read.file)
        });
        let plain = |part: String| part.replace(['\t', '\n'], " ");
        let parts = known.into_iter().chain(read).map(plain);
        parts.collect::<Vec<_>>().join("\t")
    });
    Some(lines.collect::<Vec<_>>().join("\n")).filter(|stored| !stored.is_empty())
}

fn read_doubted(line: &str) -> Option<DoubtedServer> {
    let mut parts = line.split('\t');
    Some(DoubtedServer {
        server: parts.next().filter(|name| !name.is_empty())?.to_owned(),
        another: parts.next()? == "another",
        for_good: parts.next()? == "for_good",
        since: parts.next()?.to_owned(),
        why: parts.next()?.to_owned(),
        read: parts.filter_map(read_place).collect(),
    })
}

fn read_place(stored: &str) -> Option<PlaceRead> {
    let mut parts = stored.splitn(5, ' ');
    let position = parts.next()?.parse().ok()?;
    let begun = (parts.next()?.parse().ok(), parts.next()?.parse().ok());
    Some(PlaceRead {
        position,
        begun: begun.0.zip(begun.1),
        needed: parts.next()? == "needed",
        file: parts.next().filter(|file| !file.is_empty())?.to_owned(),
    })
}

/// What the server a database is of calls itself. It outlives the position,
/// which a copy of everything takes away before it has another, and is kept
/// of a polled database too.
pub(crate) fn source_server_key(database_id: &str) -> String {
    format!("cdc.source_server.{database_id}")
}

/// What is known of the servers a polled database is read from. Without a
/// place in a log there is no other evidence, and an address can lead to
/// several with the same data. It counts for polling alone.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PolledSource {
    /// The servers known to have the same data, beside the one the database
    /// is of ([`MetaStore::source_server`]).
    pub also: Vec<String>,
    /// The transactions that any of them had executed when it was polled.
    ///
    /// All of them together, and never fewer than before: a server that lags
    /// says nothing of what others had. Those a replica numbered itself are
    /// left out, as no other server has them. One that is on a single server
    /// all the same stays: a new server then lacks it and is asked about once,
    /// and the known ones are not judged by it.
    pub seen: Option<String>,
    /// The port and `server_id` by which a server without a UUID is known
    /// whatever its host is called, as `:3306/1`, once an operator chose that
    /// for the connection as it is saved.
    pub any_host: Option<String>,
}

pub(crate) fn source_also_key(database_id: &str) -> String {
    format!("cdc.source_also.{database_id}")
}

pub(crate) fn source_seen_key(database_id: &str) -> String {
    format!("cdc.source_seen.{database_id}")
}

pub(crate) fn source_any_host_key(database_id: &str) -> String {
    format!("cdc.source_any_host.{database_id}")
}

/// A copy of everything begins from `server`. What was seen before is not
/// what will be here, and the others are known still if this one was.
pub(crate) fn copied_from(metadata: &MetaStore, database_id: &str, server: &str) -> Result<()> {
    let before = metadata.source_server(database_id)?;
    let mut polled = metadata.polled_source(database_id)?;
    if before.as_deref() != Some(server) {
        // One that passed whatever its host is called is known as well.
        let end = server.find(':').map(|at| &server[at..]);
        let any_host = polled.any_host.is_some() && polled.any_host.as_deref() == end;
        if any_host || polled.also.iter().any(|name| name == server) {
            polled.also.retain(|name| name != server);
            polled
                .also
                .extend(before.filter(|name| !any_host || !name.ends_with(end.unwrap_or(name))));
        } else {
            polled.also.clear();
            polled.any_host = None;
        }
    }
    polled.seen = None;
    metadata.set_polled_source(database_id, &polled)?;
    metadata.set_source_server(database_id, server)
}

/// Why nothing is taken from the server that answers.
pub(crate) fn source_wait_key(database_id: &str) -> String {
    format!("cdc.source_wait.{database_id}")
}

/// Where the database's stream stood when its [`SourceMark`]s were last
/// written or followed. A key of its own: releases before 0.1.9 move the
/// position without it, and then the marks say nothing any more.
fn marks_at_key(database_id: &str) -> String {
    format!("cdc.source_marks_at.{database_id}")
}

/// The same for the marks that release 0.1.9 does not know, which follows the
/// key above and not this one.
fn later_marks_at_key(database_id: &str) -> String {
    format!("cdc.later_marks_at.{database_id}")
}

/// The database's position as text; empty before its first copy has one.
fn position(connection: &Connection, database_id: &str) -> Result<String> {
    connection
        .query_row(
            "SELECT kind, gtid_set, binlog_file, binlog_pos FROM checkpoints WHERE db_id = ?1",
            [database_id],
            |row| {
                Ok(format!(
                    "{} {}:{} {}",
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    row.get::<_, Option<i64>>(3)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            },
        )
        .optional()
        .context("failed to read the position the source's marks are of")
        .map(Option::unwrap_or_default)
}

/// Whether the source's marks are of the position as it stands.
fn marks_count(connection: &Connection, database_id: &str) -> Result<bool> {
    let at = read(connection, &marks_at_key(database_id))?;
    let Some(at) = at else {
        return Ok(false);
    };
    Ok(at == position(connection, database_id)?)
}

/// Whether those count that release 0.1.9 does not know: it did not move the
/// position since.
fn later_marks_count(connection: &Connection, database_id: &str) -> Result<bool> {
    let at = read(connection, &later_marks_at_key(database_id))?;
    Ok(at == Some(position(connection, database_id)?))
}

/// What is still owed after release 0.1.9 has moved the position: all of it.
/// Nothing says which tables that one has copied, and from where.
fn owed_again(stored: &str) -> Option<String> {
    let servers = stored.split(';').filter_map(read_owed).map(|owed| Owed {
        server: owed.server,
        ..Owed::default()
    });
    written(&servers.collect::<Vec<_>>())
}

/// Before the position moves, or a mark is written: drops the marks an
/// earlier release left behind the position it moved.
pub(crate) fn settle_source_marks(connection: &Connection, database_id: &str) -> Result<()> {
    if !marks_count(connection, database_id)? {
        return remove_source_marks(connection, database_id);
    }
    if later_marks_count(connection, database_id)? {
        return Ok(());
    }
    let owed = SourceMark::UnnamedOn.key(database_id);
    let again = read(connection, &owed)?.and_then(|stored| owed_again(&stored));
    for mark in SourceMark::SINCE_0_1_9 {
        connection
            .execute(
                "DELETE FROM settings WHERE key = ?1",
                [mark.key(database_id)],
            )
            .context("failed to clear what an earlier release has left")?;
    }
    if let Some(again) = again {
        connection
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)",
                (&owed, again),
            )
            .context("failed to keep what is owed")?;
    }
    Ok(())
}

/// After it: the marks that are there are of the position as it stands now.
pub(crate) fn follow_source_marks(connection: &Connection, database_id: &str) -> Result<()> {
    let at = position(connection, database_id)?;
    for key in [marks_at_key(database_id), later_marks_at_key(database_id)] {
        connection
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (key, &at),
            )
            .context("failed to follow the source's marks")?;
    }
    Ok(())
}

fn remove_source_marks(connection: &Connection, database_id: &str) -> Result<()> {
    for key in SourceMark::ALL
        .map(|mark| mark.key(database_id))
        .into_iter()
        .chain([marks_at_key(database_id), later_marks_at_key(database_id)])
    {
        connection
            .execute("DELETE FROM settings WHERE key = ?1", [&key])
            .with_context(|| format!("failed to clear {key}"))?;
    }
    Ok(())
}

/// `file:offset`. Of the fence, the only key releases before 0.1.8 know.
fn position_key(mark: CopyMark, database_id: &str, table: &str) -> String {
    format!(
        "{}:{database_id}:{}",
        mark.key(),
        pintail_types::in_any_case(table)
    )
}

/// `file:offset|set`. The position repeats the other key's, and the set
/// counts only while the two agree: a release that does not know this key
/// moves the other one alone.
fn transactions_key(mark: CopyMark, database_id: &str, table: &str) -> String {
    format!(
        "{}_gtids:{database_id}:{}",
        mark.key(),
        pintail_types::in_any_case(table)
    )
}

fn read(connection: &Connection, key: &str) -> Result<Option<String>> {
    // Earlier releases left the new name of a renamed table as it was typed.
    connection
        .query_row(
            "SELECT value FROM settings WHERE key = ?1 COLLATE NOCASE ORDER BY key = ?1 DESC",
            [key],
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("failed to read {key}"))
}

/// Why a table is copied whose copy positions an older release left under
/// more than one spelling of its name.
pub const SPELLINGS_REASON: &str = "an older release left this table's copy positions under two \
     spellings of its name, and which is right cannot be told, so it is copied again";

/// Where a table's copy positions - its fence or its read-to mark - are
/// stored under more than one spelling of its name, none of them can be
/// trusted: they all go, and the table is owed a copy, which a keyless
/// table under any policy is given without an operator. Whether that was
/// the case.
pub(crate) fn settle_spellings(
    connection: &Connection,
    database_id: &str,
    table: &str,
    row: &str,
) -> Result<bool> {
    let keys = CopyMark::ALL
        .into_iter()
        .flat_map(|mark| {
            [
                position_key(mark, database_id, table),
                transactions_key(mark, database_id, table),
            ]
        })
        .collect::<Vec<_>>();
    let mut doubled = false;
    for key in &keys {
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM settings WHERE key = ?1 COLLATE NOCASE",
                [key],
                |row| row.get(0),
            )
            .with_context(|| format!("failed to count {key}"))?;
        doubled |= count > 1;
    }
    if !doubled {
        return Ok(false);
    }
    // One transaction: the caller's, where it has one.
    let own = connection
        .is_autocommit()
        .then(|| connection.unchecked_transaction())
        .transpose()
        .context("failed to begin settling a table's copy positions")?;
    for key in &keys {
        connection
            .execute("DELETE FROM settings WHERE key = ?1 COLLATE NOCASE", [key])
            .with_context(|| format!("failed to clear {key}"))?;
    }
    connection
        .execute(
            &format!(
                "UPDATE tables SET state = 'needs_resync', last_error = ?3, copy_complete = 0, \
               copy_pending = 1 WHERE db_id = ?1 AND {NAMED}"
            ),
            (database_id, row, SPELLINGS_REASON),
        )
        .context("failed to owe a table its copy")?;
    if let Some(own) = own {
        own.commit()
            .context("failed to settle a table's copy positions")?;
    }
    Ok(true)
}

/// Removes both marks of a table whose copy goes.
pub(crate) fn remove(connection: &Connection, database_id: &str, table: &str) -> Result<()> {
    CopyMark::ALL
        .into_iter()
        .try_for_each(|mark| remove_mark(connection, mark, database_id, table))
}

fn remove_mark(
    connection: &Connection,
    mark: CopyMark,
    database_id: &str,
    table: &str,
) -> Result<()> {
    for key in [
        position_key(mark, database_id, table),
        transactions_key(mark, database_id, table),
    ] {
        connection
            .execute("DELETE FROM settings WHERE key = ?1 COLLATE NOCASE", [&key])
            .with_context(|| format!("failed to clear {key}"))?;
    }
    Ok(())
}

/// Removes the fences of every table of a database whose copies all go, and
/// what was kept about the server its position belonged to. The version
/// carry goes too: with every stored row gone, versions start over.
pub(crate) fn remove_all(connection: &Connection, database_id: &str) -> Result<()> {
    for prefix in CopyMark::ALL.into_iter().flat_map(|mark| {
        [
            position_key(mark, database_id, ""),
            transactions_key(mark, database_id, ""),
        ]
    }) {
        connection
            .execute(
                "DELETE FROM settings WHERE substr(key, 1, length(?1)) = ?1",
                [&prefix],
            )
            .with_context(|| format!("failed to clear the fences of {database_id}"))?;
    }
    remove_source_marks(connection, database_id)?;
    let key = crate::cdc_version_carry_key(database_id);
    connection
        .execute("DELETE FROM settings WHERE key = ?1", [&key])
        .with_context(|| format!("failed to clear {key}"))?;
    Ok(())
}

/// Moves every setting kept about a table to its new name. Such a key is
/// `<kind>:<database>:<table in lower case>`, whatever the kind, so that one
/// added later moves too. What is left under the new name is of a table that
/// is gone.
pub(crate) fn rename_table_settings(
    connection: &Connection,
    database_id: &str,
    old_name: &str,
    new_name: &str,
) -> Result<()> {
    // The kind holds no colon: a table may be named like the end of a key.
    const OF_TABLE: &str = "substr(key, -length(?1)) = ?1 COLLATE NOCASE \
         AND length(key) > length(?1) \
         AND instr(substr(key, 1, length(key) - length(?1)), ':') = 0";
    let end = |name: &str| format!(":{database_id}:{}", pintail_types::in_any_case(name));
    let (old, new) = (end(old_name), end(new_name));
    if old == new {
        return Ok(());
    }
    connection
        .execute(&format!("DELETE FROM settings WHERE {OF_TABLE}"), [&new])
        .with_context(|| format!("failed to clear the settings of {database_id}.{new_name}"))?;
    // The table's row already has its new name.
    settle_spellings(connection, database_id, old_name, new_name)?;
    // Of two spellings of another setting, the lower case one, or else one:
    // either says as much, and two would clash below.
    connection
        .execute(
            &format!(
                "DELETE FROM settings WHERE {OF_TABLE} AND EXISTS (\
                   SELECT 1 FROM settings AS kept WHERE \
                     lower(kept.key) = lower(settings.key) AND kept.key != settings.key \
                     AND (substr(kept.key, -length(?1)) = ?1 \
                       OR (substr(settings.key, -length(?1)) != ?1 AND kept.key < settings.key)))"
            ),
            [&old],
        )
        .with_context(|| format!("failed to settle the settings of {database_id}.{old_name}"))?;
    connection
        .execute(
            &format!(
                "UPDATE settings SET key = substr(key, 1, length(key) - length(?1)) || ?2 \
                 WHERE {OF_TABLE}"
            ),
            [&old, &new],
        )
        .with_context(|| format!("failed to move the settings of {database_id}.{old_name}"))?;
    Ok(())
}

impl MetaStore {
    /// What the server this database is of calls itself: the one it was last
    /// read or copied from, or an operator has confirmed. `None` before the
    /// first, and of a database only releases before 0.1.9 have read.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn source_server(&self, database_id: &str) -> Result<Option<String>> {
        self.setting(&source_server_key(database_id))
    }

    /// Notes the [`Self::source_server`], for the guard that has let it pass.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn set_source_server(&self, database_id: &str, server: &str) -> Result<()> {
        self.set_setting(&source_server_key(database_id), server)
    }

    /// What is known of the servers the database is polled from.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn polled_source(&self, database_id: &str) -> Result<PolledSource> {
        let also = self.setting(&source_also_key(database_id))?;
        Ok(PolledSource {
            also: also
                .iter()
                .flat_map(|names| names.lines())
                .map(str::to_owned)
                .collect(),
            seen: self.setting(&source_seen_key(database_id))?,
            any_host: self.setting(&source_any_host_key(database_id))?,
        })
    }

    /// Stores the [`Self::polled_source`].
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn set_polled_source(&self, database_id: &str, polled: &PolledSource) -> Result<()> {
        let also = (!polled.also.is_empty()).then(|| polled.also.join("\n"));
        for (key, value) in [
            (source_also_key(database_id), also.as_ref()),
            (source_seen_key(database_id), polled.seen.as_ref()),
            (source_any_host_key(database_id), polled.any_host.as_ref()),
        ] {
            match value {
                Some(value) => self.set_setting(&key, value)?,
                None => self.delete_setting(&key)?,
            }
        }
        Ok(())
    }

    /// Forgets the servers a database was polled from: by change capture it
    /// is of one, and what was said of the others is not true for good.
    pub(crate) fn forget_polled_source(connection: &Connection, database_id: &str) -> Result<()> {
        for key in [
            source_also_key(database_id),
            source_seen_key(database_id),
            source_any_host_key(database_id),
        ] {
            connection
                .execute("DELETE FROM settings WHERE key = ?1", [&key])
                .with_context(|| format!("failed to clear {key}"))?;
        }
        Ok(())
    }

    /// Does `work`, which reads what is known of the source and writes what
    /// follows, in one step: nobody writes in between, and none of it is
    /// stored where it fails. What `work` calls begins no transaction.
    ///
    /// # Errors
    ///
    /// Returns the error of `work`, and one when the control plane is not to
    /// be had or cannot commit.
    pub fn in_one_step<T, E: From<anyhow::Error>>(
        &self,
        work: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let step = self
            .connection
            .unchecked_transaction()
            .context("failed to begin a step")?;
        let done = work()?;
        step.commit().context("failed to commit a step")?;
        Ok(done)
    }

    /// Why nothing is taken from the server that answers, as the guard
    /// stored it.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn source_wait(&self, database_id: &str) -> Result<Option<String>> {
        self.setting(&source_wait_key(database_id))
    }

    /// Stores the [`Self::source_wait`], or ends it.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn set_source_wait(&self, database_id: &str, wait: Option<&str>) -> Result<()> {
        let key = source_wait_key(database_id);
        match wait {
            Some(wait) => self.set_setting(&key, wait),
            None => self.delete_setting(&key),
        }
    }

    /// What is kept about the server the database's position belongs to, for
    /// a stream that goes on there. Nothing once an earlier release has moved
    /// the position, or while the database is polled, which reads no log.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn source_mark(&self, mark: SourceMark, database_id: &str) -> Result<Option<String>> {
        // Polling reads no log. What a log told of a server holds all the same.
        if mark != SourceMark::Doubted && self.is_polled(database_id)? {
            return Ok(None);
        }
        self.source_mark_of_the_stream(mark, database_id)
    }

    /// The same as the stream has left it, though the database may be polled by
    /// now.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn source_mark_of_the_stream(
        &self,
        mark: SourceMark,
        database_id: &str,
    ) -> Result<Option<String>> {
        let Some(value) = self.setting(&mark.key(database_id))? else {
            return Ok(None);
        };
        if !marks_count(&self.connection, database_id)? {
            return Ok(None);
        }
        Ok(match mark {
            _ if later_marks_count(&self.connection, database_id)? => Some(value),
            SourceMark::UnnamedOn => owed_again(&value),
            SourceMark::Place | SourceMark::Doubted => None,
            _ => Some(value),
        })
    }

    /// The place the position of `database_id` stands for, where that was
    /// recorded with it. One recorded with another position, as an earlier
    /// release leaves it behind, is none.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn log_place(&self, database_id: &str) -> Result<Option<LogPlace>> {
        let stored = self.source_mark(SourceMark::Place, database_id)?;
        let stored = stored.unwrap_or_default();
        let (stored, beside) = match stored.split_once('\n') {
            Some((stored, beside)) => (stored, Some(beside)),
            None => (stored.as_str(), None),
        };
        let Some(mut place) = LogPlace::decoded(stored) else {
            return Ok(None);
        };
        let mut at = (place.file.clone(), place.position);
        if let Some(beside) = beside {
            let Some((position, begun, file)) = read_beside(beside) else {
                return Ok(None);
            };
            at = (file.clone(), position);
            place.went_on = (begun.0 != 0).then_some((file, position, begun));
        }
        let position = self.snapshot_checkpoint(database_id)?;
        let is_its_own = position
            .is_some_and(|position| position.binlog_file.zip(position.binlog_pos) == Some(at));
        Ok(is_its_own.then_some(place))
    }

    /// The servers of [`SourceMark::Doubted`].
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn doubted_servers(&self, database_id: &str) -> Result<Vec<DoubtedServer>> {
        let stored = self.source_mark(SourceMark::Doubted, database_id)?;
        let stored = stored.unwrap_or_default();
        Ok(stored.split('\n').filter_map(read_doubted).collect())
    }

    /// Puts `doubted` among them. What is known of a server that is there
    /// already stays: it is of the log as it was read, and this may be of what
    /// is left of it.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read or written.
    pub fn doubt_server(&self, database_id: &str, doubted: DoubtedServer) -> Result<()> {
        let mut servers = self.doubted_servers(database_id)?;
        if servers.iter().any(|known| known.server == doubted.server) {
            return Ok(());
        }
        servers.push(doubted);
        let stored = doubted_as_text(&servers).unwrap_or_default();
        settle_source_marks(&self.connection, database_id)?;
        self.set_setting(&SourceMark::Doubted.key(database_id), &stored)?;
        follow_source_marks(&self.connection, database_id)
    }

    /// The log of `server` has taken the doubt back.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read or written.
    pub fn server_is_not_doubted(&self, database_id: &str, server: &str) -> Result<()> {
        let key = SourceMark::Doubted.key(database_id);
        match doubted_but(self, database_id, Some(server))? {
            Some(left) => self.set_setting(&key, &left),
            None => self.delete_setting(&key),
        }
    }

    /// The servers of [`SourceMark::UnnamedOn`].
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn servers_owed_for(&self, database_id: &str) -> Result<Vec<Owed>> {
        let stored = self.source_mark(SourceMark::UnnamedOn, database_id)?;
        let stored = stored.unwrap_or_default();
        Ok(stored.split(';').filter_map(read_owed).collect())
    }

    fn change_owed(&self, database_id: &str, change: impl FnOnce(&mut Vec<Owed>)) -> Result<()> {
        let before = self.servers_owed_for(database_id)?;
        let mut servers = before.clone();
        change(&mut servers);
        if servers == before {
            return Ok(());
        }
        let stored = written(&servers);
        self.set_source_mark(SourceMark::UnnamedOn, database_id, stored.as_deref())
    }

    /// Puts `server` among them. Where another one was copied from since, that
    /// stays so: servers that answer in turn, one of them for hours without
    /// `gtid_mode = ON`, would cost a copy each time another one does.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read or written.
    pub fn owe_for_server(&self, database_id: &str, server: &str) -> Result<()> {
        self.change_owed(database_id, |servers| {
            if let Some(known) = servers.iter_mut().find(|known| known.server == server) {
                known.since |= known.copying.is_some() || !known.is_unread();
            } else {
                servers.push(Owed {
                    server: server.to_owned(),
                    ..Owed::default()
                });
            }
        })
    }

    /// The log of `server` was read past the time it was seen so.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read or written.
    pub fn read_what_was_owed(&self, database_id: &str, server: &str) -> Result<()> {
        self.change_owed(database_id, |servers| {
            let Some(at) = servers.iter().position(|known| known.server == server) else {
                return;
            };
            let known = &mut servers[at];
            if known.copying.is_some() {
                return;
            }
            // What was copied from it is here by that alone, and can go with
            // the next copy of a table.
            if known.in_part || known.settled_by.iter().any(|by| by == server) {
                known.settled_by = vec![server.to_owned()];
                known.since = false;
                known.in_part = false;
            } else {
                servers.remove(at);
            }
        })
    }

    /// What is owed from the moment on that a copy of everything from `server`
    /// records its place, `unnamed` being whether that one goes on without
    /// `gtid_mode = ON`: all of it, until every table is whole.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn owed_while_copying(
        &self,
        database_id: &str,
        server: &str,
        unnamed: bool,
    ) -> Result<Option<String>> {
        let mut servers = self.servers_owed_for(database_id)?;
        if unnamed && !servers.iter().any(|known| known.server == server) {
            servers.push(Owed {
                server: server.to_owned(),
                ..Owed::default()
            });
        }
        for known in &mut servers {
            if known.since {
                // What it wrote again came from nowhere yet.
                let own = known.server.clone();
                known.settled_by.retain(|by| *by != own);
            }
            known.copying = Some(server.to_owned());
            known.since = unnamed && known.server == server;
        }
        Ok(written(&servers))
    }

    /// Settles what was owed when a copy of everything was begun, once every
    /// table is whole.
    ///
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read or written.
    pub fn settle_what_was_copied(&self, database_id: &str) -> Result<()> {
        let waits = self.tables(database_id)?.into_iter().any(|table| {
            table.orphaned_at.is_none() && table.state != "excluded" && !table.copy_complete
        });
        if waits {
            return Ok(());
        }
        self.settle_after_a_copy(database_id)
    }

    /// The same when a copy of everything has come to its end, whether or not
    /// it had to leave a table without its rows, as it does with a keyless one
    /// where the global read lock is not to be had. Such a table is copied by
    /// itself later, which has owed again what it cannot settle: see
    /// [`Self::a_table_is_copied_from`]. To wait for it would cost a copy of
    /// everything each time another server answers.
    ///
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read or written.
    pub fn settle_after_a_copy(&self, database_id: &str) -> Result<()> {
        self.change_owed(database_id, |servers| {
            for known in servers {
                let Some(copied) = known.copying.take() else {
                    continue;
                };
                let in_turn = std::mem::take(&mut known.in_turn);
                if copied == known.server {
                    known.settled_by.clear();
                } else {
                    // The rows are the other one's now.
                    known
                        .settled_by
                        .retain(|by| *by != copied && (in_turn || *by != known.server));
                }
                known.settled_by.push(copied);
                known.in_part = false;
            }
        })
    }

    /// A table of the database is about to be copied from `server` by itself,
    /// `unnamed` being whether that one is without `gtid_mode = ON`. What it
    /// wrote then is in that table and not in the others, or the table is from
    /// before it: that is owed for first, as the place in another server's log
    /// says nothing of it.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read or written.
    pub fn a_table_comes_from(&self, database_id: &str, server: &str, unnamed: bool) -> Result<()> {
        if unnamed {
            self.owe_for_server(database_id, server)?;
        }
        self.a_table_is_copied_from(database_id, server)
    }

    /// A table of the database is about to be copied from `server` by itself.
    /// Where the others are from another one, not all of what was written there
    /// without a GTID is here any more, and what is settled by that is owed
    /// again. No place in its log says otherwise.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read or written.
    pub fn a_table_is_copied_from(&self, database_id: &str, server: &str) -> Result<()> {
        let mut servers = self.servers_owed_for(database_id)?;
        let mixed = servers
            .iter()
            .any(|known| known.copying.as_deref().is_some_and(|from| from != server));
        for known in &mut servers {
            known.in_part |= known.server == server;
            if mixed {
                known.copying = None;
                known.in_turn = false;
                known.settled_by.clear();
                known.since = false;
            } else if known.copying.is_none() {
                known.settled_by.retain(|by| by == server);
                known.since &= known.settled_by.contains(&known.server);
            }
        }
        // What a copy brought of a transaction without a GTID goes with the
        // table, and is before the place. Whether the server that wrote it was
        // seen so before that copy or after it makes no difference. Where
        // nothing is owed the place stays: without it, and without a copy, what
        // comes after it would not be told of either.
        let place = self.log_place(database_id)?.map(|place| place.server);
        let says_nothing = place.is_some_and(|place| {
            place != server && servers.iter().any(|known| known.counts_at(&place))
        });
        // Before the debt: without a place it counts whatever becomes of this.
        if says_nothing {
            self.set_source_mark(SourceMark::Place, database_id, None)?;
        }
        self.change_owed(database_id, |before| *before = servers)
    }

    /// Whether the database is polled at the moment. A position in a log that
    /// it still has is of the time before, and says nothing of the source.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be read.
    pub fn is_polled(&self, database_id: &str) -> Result<bool> {
        self.connection
            .query_row(
                "SELECT COUNT(*) > 0 FROM databases \
                 WHERE id = ?1 AND effective_mode = 'polling'",
                [database_id],
                |row| row.get(0),
            )
            .context("failed to read the mode of a database")
    }

    /// Writes a [`Self::source_mark`] of the position as it stands, or
    /// removes it.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn set_source_mark(
        &self,
        mark: SourceMark,
        database_id: &str,
        value: Option<&str>,
    ) -> Result<()> {
        let key = mark.key(database_id);
        let Some(value) = value else {
            return self.delete_setting(&key);
        };
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin writing a mark of the source")?;
        settle_source_marks(&transaction, database_id)?;
        self.set_setting(&key, value)?;
        follow_source_marks(&transaction, database_id)?;
        transaction
            .commit()
            .context("failed to commit a mark of the source")
    }

    /// A position of a table's copy, while the stream has not passed it.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn copy_mark(
        &self,
        mark: CopyMark,
        database_id: &str,
        table: &str,
    ) -> Result<Option<SnapshotFence>> {
        // Two spellings of one position: neither counts, and the table is
        // owed a copy instead.
        if settle_spellings(&self.connection, database_id, table, table)? {
            return Ok(None);
        }
        let Some(stored) = read(&self.connection, &position_key(mark, database_id, table))? else {
            return Ok(None);
        };
        let Some((file, position)) = stored
            .rsplit_once(':')
            .and_then(|(file, position)| Some((file, position.parse().ok()?)))
        else {
            return Ok(None);
        };
        let gtid_set = read(
            &self.connection,
            &transactions_key(mark, database_id, table),
        )?
        .and_then(|value| Some(value.strip_prefix(&stored)?.strip_prefix('|')?.to_owned()));
        Ok(Some(SnapshotFence {
            file: file.to_owned(),
            position,
            gtid_set,
        }))
    }

    /// Records a position of a table's copy.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn set_copy_mark(
        &self,
        mark: CopyMark,
        database_id: &str,
        table: &str,
        fence: &SnapshotFence,
    ) -> Result<()> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin storing a fence")?;
        remove_mark(&transaction, mark, database_id, table)?;
        let position = format!("{}:{}", fence.file, fence.position);
        let transactions = fence.gtid_set.as_ref().map(|set| {
            (
                transactions_key(mark, database_id, table),
                format!("{position}|{set}"),
            )
        });
        for (key, value) in [(position_key(mark, database_id, table), position)]
            .into_iter()
            .chain(transactions)
        {
            transaction
                .execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)",
                    (&key, value),
                )
                .with_context(|| format!("failed to store {key}"))?;
        }
        transaction.commit().context("failed to commit a fence")
    }

    /// Forgets a position of a table's copy: the stream has passed it.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn clear_copy_mark(&self, mark: CopyMark, database_id: &str, table: &str) -> Result<()> {
        remove_mark(&self.connection, mark, database_id, table)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DoubtedServer, LogPlace, Owed, PlaceRead, SourceMark, marks_at_key, position, read_owed,
        written,
    };
    use crate::MetaStore;

    const NOW: &str = "2026-12-26T00:00:00Z";

    /// Two tables that were copied from nowhere yet, and the servers that are
    /// owed for as `a:[b] from c again`.
    struct Mirror {
        _directory: tempfile::TempDir,
        metadata: MetaStore,
    }

    impl Mirror {
        fn new() -> Self {
            let directory = tempfile::tempdir().expect("directory");
            let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
            metadata
                .upsert_database("db", "app", b"unused", NOW)
                .expect("a database");
            for table in ["one", "two"] {
                metadata
                    .upsert_snapshot_table("db", table, None, None)
                    .expect("a table");
            }
            Self {
                _directory: directory,
                metadata,
            }
        }

        fn owed(&self) -> Vec<String> {
            let owed = self.metadata.servers_owed_for("db").expect("read");
            owed.into_iter()
                .map(|owed| {
                    let from = owed
                        .copying
                        .map_or(String::new(), |from| format!(" from {from}"));
                    let again = if owed.since { " again" } else { "" };
                    format!(
                        "{}:[{}]{from}{again}",
                        owed.server,
                        owed.settled_by.join(",")
                    )
                })
                .collect()
        }

        /// The marks of a copy of everything from `server`.
        fn begins(&self, server: &str) {
            let metadata = &self.metadata;
            metadata
                .begin_resnapshot("db", Some(server), NOW)
                .expect("begin");
            let owed = metadata
                .owed_while_copying("db", server, false)
                .expect("owed");
            metadata
                .set_source_mark(SourceMark::UnnamedOn, "db", owed.as_deref())
                .expect("the debt");
            let place = LogPlace {
                server: server.to_owned(),
                file: "bin.000001".to_owned(),
                position: 4,
                begun: (1, 1),
                ahead: String::new(),
                went_on: None,
            };
            metadata
                .set_source_mark(SourceMark::Place, "db", Some(&place.encoded()))
                .expect("the place");
            metadata
                .insert_snapshot_checkpoint_if_absent(
                    "db",
                    "gtid",
                    Some("a:1"),
                    Some("bin.000001"),
                    Some(4),
                    NOW,
                )
                .expect("a position");
        }

        fn is_whole(&self, table: &str) {
            self.metadata
                .finish_table_resnapshot("db", table, "streaming")
                .expect("whole");
        }

        fn settles(&self) {
            self.metadata.settle_what_was_copied("db").expect("settle");
        }

        fn copies(&self, server: &str) {
            self.begins(server);
            self.is_whole("one");
            self.is_whole("two");
            self.settles();
        }
    }

    #[test]
    fn a_debt_is_settled_when_every_table_is_whole() {
        let mirror = Mirror::new();
        mirror.metadata.owe_for_server("db", "a").expect("owed");
        mirror.begins("a");
        mirror.is_whole("one");
        mirror.settles();
        assert_eq!(mirror.owed(), ["a:[] from a"]);
        // The log from there on says nothing of what was written before.
        mirror
            .metadata
            .read_what_was_owed("db", "a")
            .expect("not paid");
        assert_eq!(mirror.owed(), ["a:[] from a"]);
        mirror.is_whole("two");
        mirror.settles();
        assert_eq!(mirror.owed(), ["a:[a]"]);
    }

    /// One table cannot be copied for now. The end of the copy settles what is
    /// owed all the same, and the table owes again when it comes from elsewhere.
    #[test]
    fn a_copy_that_leaves_a_table_out_settles_what_is_owed() {
        let mirror = Mirror::new();
        let metadata = &mirror.metadata;
        metadata.owe_for_server("db", "a").expect("owed");
        mirror.begins("b");
        mirror.is_whole("one");
        metadata.settle_after_a_copy("db").expect("the end");
        assert_eq!(mirror.owed(), ["a:[b]"]);
        metadata.a_table_is_copied_from("db", "c").expect("noted");
        assert_eq!(mirror.owed(), ["a:[]"]);
    }

    #[test]
    fn the_rest_of_a_copy_from_another_server_settles_nothing() {
        let mirror = Mirror::new();
        mirror.metadata.owe_for_server("db", "a").expect("owed");
        mirror.begins("a");
        mirror.is_whole("one");
        mirror
            .metadata
            .a_table_is_copied_from("db", "b")
            .expect("noted");
        mirror.is_whole("two");
        mirror.settles();
        assert_eq!(mirror.owed(), ["a:[]"]);
        assert_eq!(mirror.metadata.log_place("db").expect("read"), None);
        // And after a whole one that single table comes from elsewhere.
        mirror.copies("a");
        assert_eq!(mirror.owed(), ["a:[a]"]);
        mirror
            .metadata
            .a_table_is_copied_from("db", "a")
            .expect("noted");
        assert_eq!(mirror.owed(), ["a:[a]"]);
        assert!(mirror.metadata.log_place("db").expect("read").is_some());
        mirror
            .metadata
            .a_table_is_copied_from("db", "b")
            .expect("noted");
        assert_eq!(mirror.owed(), ["a:[]"]);
        assert_eq!(mirror.metadata.log_place("db").expect("read"), None);
    }

    /// What `a` wrote so is in the table that comes from it, and the place in
    /// the log of `b` tells of what comes after.
    #[test]
    fn a_place_stays_where_nothing_is_owed() {
        let mirror = Mirror::new();
        let metadata = &mirror.metadata;
        metadata.owe_for_server("db", "a").expect("owed");
        mirror.copies("a");
        let mut place = metadata.log_place("db").expect("read").expect("a place");
        place.server = "b".to_owned();
        metadata
            .set_source_mark(SourceMark::Place, "db", Some(&place.encoded()))
            .expect("the place");
        metadata.a_table_is_copied_from("db", "a").expect("noted");
        assert_eq!(metadata.log_place("db").expect("read"), Some(place));
        metadata.a_table_is_copied_from("db", "c").expect("noted");
        assert_eq!(mirror.owed(), ["a:[]"]);
        assert_eq!(metadata.log_place("db").expect("read"), None);
    }

    /// Each of three servers was seen so. They cost one copy each, and a copy
    /// for another reason has the ones before it owed again.
    #[test]
    fn servers_in_turn_are_copied_once_each() {
        let mirror = Mirror::new();
        for server in ["a", "b", "c"] {
            mirror.metadata.owe_for_server("db", server).expect("owed");
        }
        let counts = |server: &str| {
            let owed = mirror.metadata.servers_owed_for("db").expect("read");
            owed.iter().any(|owed| owed.counts_at(server))
        };
        let mut copies = 0;
        for _ in 0..4 {
            for server in ["a", "b", "c"] {
                if counts(server) {
                    mirror.copies(server);
                    copies += 1;
                }
            }
        }
        assert!(copies <= 5, "{copies}: {:?}", mirror.owed());
        assert!(!["a", "b", "c"].into_iter().any(counts));
        // The place is in the log of the last one: a copy from it by itself
        // is for another reason than a debt.
        let last = mirror.metadata.log_place("db").expect("read");
        mirror.copies(&last.expect("a place").server);
        assert!(
            ["a", "b", "c"].into_iter().any(counts),
            "{:?}",
            mirror.owed()
        );
    }

    #[test]
    fn what_is_read_from_the_log_is_paid() {
        let mirror = Mirror::new();
        let metadata = &mirror.metadata;
        metadata.owe_for_server("db", "a").expect("owed");
        metadata.read_what_was_owed("db", "a").expect("paid");
        assert!(mirror.owed().is_empty());
        mirror.metadata.owe_for_server("db", "a").expect("owed");
        mirror.copies("a");
        // Seen so again, and its log read past that: its rows are still here by
        // the copy.
        metadata.owe_for_server("db", "a").expect("owed");
        assert_eq!(mirror.owed(), ["a:[a] again"]);
        metadata.read_what_was_owed("db", "a").expect("paid");
        assert_eq!(mirror.owed(), ["a:[a]"]);
    }

    fn doubted(server: &str) -> DoubtedServer {
        DoubtedServer {
            server: server.to_owned(),
            why: "its log\twent\nback".to_owned(),
            another: true,
            for_good: false,
            since: NOW.to_owned(),
            read: vec![
                PlaceRead {
                    file: "bin with a space.000005".to_owned(),
                    position: 900,
                    begun: Some((70, 1)),
                    needed: true,
                },
                PlaceRead {
                    file: "bin.000004".to_owned(),
                    position: 4,
                    begun: None,
                    needed: false,
                },
            ],
        }
    }

    /// A copy from another server says nothing of a doubt, and one from the
    /// server itself is only made once somebody has let it pass.
    #[test]
    fn a_doubt_outlives_a_copy_from_another_server() {
        let mirror = Mirror::new();
        let metadata = &mirror.metadata;
        mirror.copies("a");
        metadata.doubt_server("db", doubted("a")).expect("a doubt");
        let mut read = doubted("a");
        read.why = "its log went back".to_owned();
        assert_eq!(
            metadata.doubted_servers("db").expect("read"),
            [read.clone()]
        );
        mirror.copies("b");
        assert_eq!(
            metadata.doubted_servers("db").expect("read"),
            [read.clone()]
        );
        // One that is known by more stays.
        let mut later = doubted("a");
        later.read.clear();
        metadata.doubt_server("db", later).expect("known");
        metadata.doubt_server("db", doubted("c")).expect("a doubt");
        assert_eq!(metadata.doubted_servers("db").expect("read")[0], read);
        metadata.server_is_not_doubted("db", "c").expect("over");
        mirror.copies("a");
        assert_eq!(metadata.doubted_servers("db").expect("read"), []);
    }

    /// Release 0.1.9 has opened the data in between: it moved the position and
    /// followed the marks it knows, from whichever server.
    #[test]
    fn what_an_earlier_release_leaves_is_not_taken_for_settled() {
        for moved in [false, true] {
            let mirror = Mirror::new();
            let metadata = &mirror.metadata;
            metadata.owe_for_server("db", "a").expect("owed");
            mirror.copies("a");
            metadata.doubt_server("db", doubted("b")).expect("a doubt");
            assert_eq!(mirror.owed(), ["a:[a]"]);
            if moved {
                metadata
                    .connection
                    .execute("UPDATE checkpoints SET gtid_set = 'a:1-9'", [])
                    .expect("it moves on");
                let at = position(&metadata.connection, "db").expect("read");
                metadata
                    .set_setting(&marks_at_key("db"), &at)
                    .expect("and follows");
            }
            let expected = if moved { "a:[]" } else { "a:[a]" };
            assert_eq!(mirror.owed(), [expected]);
            assert_eq!(metadata.log_place("db").expect("read").is_some(), !moved);
            assert_eq!(
                metadata.doubted_servers("db").expect("read").is_empty(),
                moved
            );
            // Nor by what is written next.
            metadata
                .set_source_mark(SourceMark::LogHeads, "db", Some("{}"))
                .expect("a mark");
            assert_eq!(mirror.owed(), [expected]);
            assert_eq!(metadata.log_place("db").expect("read").is_some(), !moved);
        }
    }

    #[test]
    fn what_is_owed_is_read_as_it_was_written() {
        let owed = [
            Owed {
                server: "a".to_owned(),
                ..Owed::default()
            },
            Owed {
                server: "b".to_owned(),
                settled_by: vec!["a".to_owned(), "b".to_owned()],
                copying: Some("c".to_owned()),
                since: true,
                in_part: true,
                in_turn: true,
            },
        ];
        let stored = written(&owed).expect("servers");
        let read = stored.split(';').filter_map(read_owed).collect::<Vec<_>>();
        assert_eq!(read, owed);
        assert_eq!(written(&[]), None);
        let place = LogPlace {
            server: "a".to_owned(),
            file: "bin with a space.000001".to_owned(),
            position: 900,
            begun: (70, 1),
            ahead: "a:1-9,b:3".to_owned(),
            went_on: None,
        };
        assert_eq!(LogPlace::decoded(&place.encoded()), Some(place.clone()));
        let nothing = LogPlace {
            ahead: String::new(),
            ..place
        };
        assert_eq!(LogPlace::decoded(&nothing.encoded()), Some(nothing));
    }
}
