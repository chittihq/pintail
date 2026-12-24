//! The stored probe of a live database: the inventory every cycle opens its
//! tables from, and the catalog queries are answered by.
//!
//! The stream, a copy, a repair and an operator each take probes, and an
//! operator's runs beside all others. So whatever is stored is made from what
//! is stored in the same transaction, and only here.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};

use chrono::Utc;
use pintail_meta::{MetaStore, TableRecord};
use pintail_probe::{ProbeReport, SourceColumn, SourceTable};
use pintail_types::{TableNames, in_any_case};
use serde::{Deserialize, Serialize};

use crate::CdcError;

/// The warning on the entry of a table that a probe did not find and whose
/// `DROP` has not been read.
const NOT_IN_LATEST_PROBE: &str = "the latest probe did not find this table at the source";

/// The report as it is stored, with when it was read.
#[derive(Deserialize, Serialize)]
struct Stored {
    #[serde(flatten)]
    report: ProbeReport,
    /// Of the latest probe in it. Other releases neither write nor mind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read: Option<Span>,
    /// The retired tables it found: see [`here_again`]. As above.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    here_again: HereAgain,
}

/// When a probe read the source: counted, as the clock can be set back, by
/// the process it ran in, which no probe outlives.
#[derive(Clone, Deserialize, Serialize)]
struct Span {
    process: String,
    begun: u64,
    ended: u64,
}

static PROCESS: LazyLock<String> = LazyLock::new(|| {
    let started = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    format!("{}-{started}", std::process::id())
});

fn count() -> u64 {
    static COUNT: AtomicU64 = AtomicU64::new(1);
    COUNT.fetch_add(1, Ordering::SeqCst)
}

/// Taken before a probe reads the source.
pub struct ProbeStart {
    begun: u64,
    /// When each row had been retired by then, if it had, by its name as it
    /// is spelled: how the source compares names is for the probe to say.
    tracked: BTreeMap<String, Option<String>>,
}

impl ProbeStart {
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read.
    pub fn now(metadata: &MetaStore, database_id: &str) -> Result<Self, CdcError> {
        let tables = metadata.tables(database_id)?.into_iter();
        Ok(Self {
            begun: count(),
            tracked: tables
                .map(|table| (table.name, table.orphaned_at))
                .collect(),
        })
    }

    /// What the probe found, as soon as it has read the source.
    #[must_use]
    pub fn found(self, report: ProbeReport) -> TakenProbe {
        TakenProbe {
            start: self,
            ended: count(),
            report,
            given: BTreeSet::new(),
        }
    }

    /// The same of a probe that was given the columns and keys of the tables
    /// `known`, and did not read them.
    pub(crate) fn found_beside(self, known: &[SourceTable], report: ProbeReport) -> TakenProbe {
        TakenProbe {
            given: known.iter().map(|table| table.name.clone()).collect(),
            ..self.found(report)
        }
    }
}

/// A probe, and when it read the source.
pub struct TakenProbe {
    start: ProbeStart,
    ended: u64,
    pub report: ProbeReport,
    /// The tables whose columns and keys it was given: they are older than it.
    given: BTreeSet<String>,
}

impl TakenProbe {
    /// When each table had been retired as the probe began, if it had, by
    /// its key at this source.
    fn tracked(&self) -> BTreeMap<String, &Option<String>> {
        let names = self.report.names();
        by_key(&self.start.tracked, |(name, retired)| {
            (names.key(name), retired, retired.is_none())
        })
    }
}

/// `rows` by the key of their names. Where an earlier release left one table
/// a second row in other letters, the row that is not retired counts.
fn by_key<R, T>(
    rows: impl IntoIterator<Item = R>,
    of: impl Fn(R) -> (String, T, bool),
) -> BTreeMap<String, T> {
    let mut keyed = BTreeMap::new();
    for (key, row, live) in rows.into_iter().map(of) {
        if live || !keyed.contains_key(&key) {
            keyed.insert(key, row);
        }
    }
    keyed
}

/// The tables a probe is stored for: listed whatever another probe found, as
/// a cycle has to open them and their own `DROP` is still to be read.
#[derive(Clone, Copy)]
pub enum Own<'a> {
    None,
    Table(&'a SourceTable),
    /// Everything it found: all of it is to be copied.
    All,
}

fn stored(metadata: &MetaStore, database_id: &str) -> Result<Option<Stored>, CdcError> {
    let json = metadata
        .database(database_id)?
        .and_then(|database| database.probe_json);
    Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
}

fn encode(stored: &Stored) -> Result<String, CdcError> {
    serde_json::to_string(stored).map_err(|error| CdcError::Ddl(error.to_string()))
}

fn listed<'a>(
    names: TableNames,
    tables: &'a mut [SourceTable],
    name: &str,
) -> Option<&'a mut SourceTable> {
    tables
        .iter_mut()
        .find(|table| names.same(&table.name, name))
}

fn missed(table: &SourceTable) -> bool {
    table
        .warnings
        .iter()
        .any(|note| note == NOT_IN_LATEST_PROBE)
}

/// Whether a probe read `shown` as the stream has the table `open`, so that no
/// statement read since is about its columns or keys. One that the last probe
/// did not find does not count: another may have the name by now.
pub(crate) fn is_as_shown(shown: &SourceTable, open: &SourceTable) -> bool {
    let same = |one: &SourceColumn, other: &SourceColumn| {
        // What only the mirror knows of a column.
        let mut one = one.clone();
        one.id = other.id;
        one.absent_fill.clone_from(&other.absent_fill);
        one == *other
    };
    !missed(shown)
        && shown.key == open.key
        && shown.unique_keys == open.unique_keys
        && shown.secondary_indexes == open.secondary_indexes
        // It counts the columns the mirror leaves out as well: one that was
        // added is in nothing else here, and the rows are placed by it.
        && shown.source_column_count == open.source_column_count
        && shown.columns.len() == open.columns.len()
        && shown
            .columns
            .iter()
            .zip(&open.columns)
            .all(|(one, other)| same(one, other))
}

fn mark_missed(table: &mut SourceTable) {
    if !missed(table) {
        table.warnings.push(NOT_IN_LATEST_PROBE.to_owned());
    }
}

/// A probe taken while a database is live, as it is to be stored.
///
/// Every cycle opens its tables from the stored probe. A probe reads the
/// source as it is now, which can be long after the place the stream has come
/// to. So a whole table is not given up because a probe does not show it: only
/// the stream's own statement about that table, or a copy of that table, does
/// that. What a probe does show is taken from it.
///
/// - The probe lacks it: dropped or renamed ahead of the stream, or away for
///   a moment. It stays until its DROP or RENAME is read; a polled table,
///   until it answers for itself that it is gone. One that was no longer
///   opened kept its rows for good, read as caught up.
/// - The probe shows it and an earlier one did not: it stays marked as missed,
///   so that it goes with its DROP.
/// - The probe shows it with another key: taken as shown, though the rows are
///   stored by the old one until the stream has read the DROP and the CREATE.
///   Nothing here tells that table from one the stream has just copied by the
///   new key. By another key a table does not open, one with the same columns
///   in another order included, which is loud, and it is copied again.
/// - The probe shows other foreign keys, or another engine: taken as shown.
///   No statement the stream applies brings either, so the entry reached
///   would never learn of one that was added.
/// - The probe shows a name nobody tracks: it enters, and may be copied ahead
///   of the stream. The CREATE or RENAME that brings the name later finds
///   that copy, which is of a place past it.
/// - The probe was given its columns and keys, as the statement it was taken
///   for is about another table: those stay as they are stored. A probe that
///   did read them can have been stored since they were taken from there.
/// - The table was retired since the probe began: left out. What the probe saw
///   is the table that is gone, and its DROP is not read again.
///
/// Probes are not stored in the order they read the source in. One that ended
/// before the stored one began says nothing that counts: not of a table it
/// shows, and not of one it missed, which can have been made since. Of two that read at the same
/// time, nothing says which saw a table last: a table that only one of them
/// shows stays listed, and one that both show is as the one that began later
/// has it. A change of it in between is a statement still to be read, which
/// takes a probe of its own.
///
/// Columns are not in question: they are opened from the recorded history.
///
/// # Errors
///
/// Returns an error when the control plane cannot be read.
pub fn live_probe_json(
    metadata: &MetaStore,
    database_id: &str,
    fresh: &TakenProbe,
    own: Own<'_>,
) -> Result<String, CdcError> {
    encode(&merged(metadata, database_id, fresh, own)?)
}

fn merged(
    metadata: &MetaStore,
    database_id: &str,
    fresh: &TakenProbe,
    own: Own<'_>,
) -> Result<Stored, CdcError> {
    let names = fresh.report.names();
    let rows = rows_of(metadata, database_id, names)?;
    let tracked = fresh.tracked();
    let here_again = here_again(&rows, fresh);
    let row = |table: &SourceTable| rows.get(&names.key(&table.name));
    let retired = |table: &SourceTable| row(table).is_some_and(|row| row.orphaned_at.is_some());
    let then = |table: &SourceTable| tracked.get(&names.key(&table.name)).copied();

    let mut report = fresh.report.clone();
    report
        .tables
        .retain(|table| !retired(table) || then(table) == row(table).map(|row| &row.orphaned_at));
    let owned = match own {
        Own::None => Vec::new(),
        Own::Table(table) => vec![table.clone()],
        Own::All => report.tables.clone(),
    };
    let span = Span {
        process: PROCESS.clone(),
        begun: fresh.start.begun,
        ended: fresh.ended,
    };
    let mut result = match stored(metadata, database_id)? {
        None => Stored {
            report,
            read: Some(span),
            here_again,
        },
        Some(mut known) => {
            // Not read for this probe, but as they were stored when its cycle
            // began. Whatever is stored of them by now is no older.
            for table in &mut report.tables {
                if fresh.given.contains(&table.name)
                    && let Some(shape) = listed(names, &mut known.report.tables, &table.name)
                    && !missed(shape)
                {
                    *table = table.clone().in_shape_of(shape);
                }
            }
            let same = known.read.as_ref().filter(|read| read.process == *PROCESS);
            let earlier = same.is_some_and(|read| span.begun < read.begun);
            let together =
                same.is_some_and(|read| span.begun < read.ended && read.begun < span.ended);
            // Shown by one of two probes that ran together: listed, unless the
            // table has been renamed or removed here since.
            let stays = |table: &SourceTable| {
                together
                    && match row(table) {
                        Some(row) => row.orphaned_at.is_none(),
                        None => then(table).is_none(),
                    }
            };
            if earlier {
                let mut later = known;
                if together {
                    stay_with_the_later(names, &mut later.report, report, &rows, stays);
                    if let Some(read) = later.read.as_mut() {
                        read.ended = read.ended.max(span.ended);
                    }
                }
                // Retired with this probe, as a full copy does, and missed by
                // the one that is stored.
                later
                    .report
                    .tables
                    .retain(|table| !(missed(table) && retired(table)));
                later
            } else {
                Stored {
                    report: take_the_later(names, report, known.report, &rows, stays),
                    read: Some(Span {
                        ended: same.map_or(span.ended, |read| read.ended.max(span.ended)),
                        ..span
                    }),
                    here_again,
                }
            }
        }
    };
    for mut table in owned {
        if listed(names, &mut result.report.tables, &table.name).is_none() {
            table.warnings = vec![NOT_IN_LATEST_PROBE.to_owned()];
            result.report.tables.push(table);
        }
    }
    Ok(result)
}

type Rows = BTreeMap<String, TableRecord>;

/// When each table was retired that is at the source again, by its name in
/// lower case.
type HereAgain = BTreeMap<String, String>;

/// The tables `fresh` shows that had been retired before it read the source,
/// for whatever reason, and still are: the source has them again, and they
/// are owed a copy.
///
/// Every probe that is stored is asked, whoever took it, and what it says is
/// kept with it, until a later one, or the table's next life. A `CREATE` or a
/// `RENAME` still to be read may be what brought the table back, and says
/// more of it than a probe does: so a stream has to read past the probe
/// first. If the table is retired then, nothing in the log brings it back:
/// that part was purged, or another server wrote it.
///
/// One that is paused is held still, retired or not.
fn here_again(rows: &Rows, fresh: &TakenProbe) -> HereAgain {
    let (names, tracked) = (fresh.report.names(), fresh.tracked());
    let tables = fresh.report.tables.iter();
    tables
        .filter_map(|table| {
            let name = names.key(&table.name);
            let row = rows.get(&name).filter(|row| waits_to_be_back(row))?;
            let then = tracked.get(&name).copied()?;
            (*then == row.orphaned_at).then(|| Some((name, row.orphaned_at.clone()?)))?
        })
        .collect()
}

fn waits_to_be_back(row: &TableRecord) -> bool {
    row.orphaned_at.is_some() && row.paused.is_none()
}

fn rows_of(metadata: &MetaStore, database_id: &str, names: TableNames) -> Result<Rows, CdcError> {
    let rows = metadata.tables(database_id)?;
    Ok(by_key(rows, |row| {
        let live = row.orphaned_at.is_none();
        (names.key(&row.name), row, live)
    }))
}

/// The retired tables of a database that a probe found at the source again.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct RetiredTables {
    /// Found there, and not followed again yet.
    pub here_again: Vec<String>,
    /// Not found there so far, though it may have them by now.
    pub away: Vec<String>,
}

impl RetiredTables {
    /// As the probe `stored` with the database says, see [`here_again`].
    ///
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read.
    pub fn of(
        metadata: &MetaStore,
        database_id: &str,
        stored: Option<&str>,
    ) -> Result<Self, CdcError> {
        let Some(known) = stored.and_then(|json| serde_json::from_str::<Stored>(json).ok()) else {
            return Ok(Self::among(
                &rows_of(metadata, database_id, TableNames::default())?,
                &HereAgain::new(),
            ));
        };
        let rows = rows_of(metadata, database_id, known.report.names())?;
        Ok(Self::among(&rows, &known.here_again))
    }

    /// As `fresh` says, which is not stored.
    ///
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read.
    pub fn found_by(
        metadata: &MetaStore,
        database_id: &str,
        fresh: &TakenProbe,
    ) -> Result<Self, CdcError> {
        let names = fresh.report.names();
        let rows = rows_of(metadata, database_id, names)?;
        let known = here_again(&rows, fresh);
        Ok(Self::among(&rows, &known))
    }

    fn among(rows: &Rows, known: &HereAgain) -> Self {
        let mut tables = Self::default();
        // Of names that differ only in their letters one is mirrored: the live
        // one, or else that of the table that was retired last. The others
        // wait until it goes.
        let mut live = rows
            .values()
            .filter(|row| row.orphaned_at.is_none())
            .map(|row| in_any_case(&row.name))
            .collect::<BTreeSet<_>>();
        let mut retired = rows
            .iter()
            .filter(|(_, row)| waits_to_be_back(row))
            .collect::<Vec<_>>();
        retired.sort_by(|(_, one), (_, other)| other.orphaned_at.cmp(&one.orphaned_at));
        for (name, row) in retired {
            if live.contains(&in_any_case(&row.name)) {
                continue;
            }
            if known.get(name) == row.orphaned_at.as_ref() {
                live.insert(in_any_case(&row.name));
                tables.here_again.push(row.name.clone());
            } else {
                tables.away.push(row.name.clone());
            }
        }
        tables.here_again.sort();
        tables.away.sort();
        tables
    }
}

/// `later` over what was `known`, whose whole tables stay.
fn take_the_later(
    names: TableNames,
    mut later: ProbeReport,
    known: ProbeReport,
    rows: &Rows,
    stays: impl Fn(&SourceTable) -> bool,
) -> ProbeReport {
    let whole = rows
        .iter()
        .filter(|(_, row)| row.copy_complete && row.state != "excluded")
        .map(|(name, _)| name.as_str())
        .collect::<BTreeSet<_>>();
    for mut reached in known.tables {
        if let Some(table) = listed(names, &mut later.tables, &reached.name) {
            if missed(&reached) && (stays(&reached) || is_whole(names, &whole, &reached)) {
                mark_missed(table);
            }
        } else if stays(&reached) || is_whole(names, &whole, &reached) {
            reached.warnings = vec![NOT_IN_LATEST_PROBE.to_owned()];
            later.tables.push(reached);
        }
    }
    later
}

fn is_whole(names: TableNames, whole: &BTreeSet<&str>, table: &SourceTable) -> bool {
    whole.contains(names.key(&table.name).as_str())
}

/// What is `known` from a probe that began later, with one that began `earlier`
/// and ran beside it. Whole tables that one missed count as missed.
fn stay_with_the_later(
    names: TableNames,
    known: &mut ProbeReport,
    earlier: ProbeReport,
    rows: &Rows,
    stays: impl Fn(&SourceTable) -> bool,
) {
    let mut earlier = earlier.tables;
    for table in &mut known.tables {
        let followed = rows
            .get(&names.key(&table.name))
            .is_some_and(|row| row.copy_complete || row.orphaned_at.is_some());
        if followed && listed(names, &mut earlier, &table.name).is_none() {
            mark_missed(table);
        }
    }
    for mut table in earlier {
        if listed(names, &mut known.tables, &table.name).is_none() && stays(&table) {
            table.warnings = vec![NOT_IN_LATEST_PROBE.to_owned()];
            known.tables.push(table);
        }
    }
}

/// Stores [`live_probe_json`], in one transaction with what it is made from.
///
/// # Errors
///
/// Returns an error when the control plane cannot be read or written.
pub fn store_live_probe(
    metadata: &MetaStore,
    database_id: &str,
    fresh: &TakenProbe,
    own: Own<'_>,
) -> Result<(), CdcError> {
    metadata.rebuild_database_probe_json(database_id, &Utc::now().to_rfc3339(), || {
        Ok(live_probe_json(metadata, database_id, fresh, own)?)
    })?;
    Ok(())
}

/// [`live_probe_json`] once a statement has renamed `old_name` to what
/// `renamed` is called. A source that renamed or dropped it again since does
/// not show it, and has it listed until that is read; the old name goes,
/// unless the probe found another table by it.
pub(crate) fn probe_json_after_rename(
    metadata: &MetaStore,
    database_id: &str,
    fresh: &TakenProbe,
    old_name: &str,
    renamed: &SourceTable,
) -> Result<String, CdcError> {
    let mut stored = merged(metadata, database_id, fresh, Own::Table(renamed))?;
    let names = stored.report.names();
    stored
        .report
        .tables
        .retain(|table| !names.same(&table.name, old_name) || table.warnings.is_empty());
    encode(&stored)
}

/// Changes the stored probe where `edit` says that it did, in one transaction
/// with what it read. Nothing is written otherwise: each write has every
/// reader look at its tables again.
pub(crate) fn edit_stored_probe(
    metadata: &MetaStore,
    database_id: &str,
    edit: impl Fn(&mut ProbeReport) -> bool,
) -> Result<(), CdcError> {
    let edited = || -> Result<Option<(String, bool)>, CdcError> {
        let Some(mut stored) = stored(metadata, database_id)? else {
            return Ok(None);
        };
        let changed = edit(&mut stored.report);
        Ok(Some((encode(&stored)?, changed)))
    };
    if edited()?.is_some_and(|(_, changed)| changed) {
        metadata.rebuild_database_probe_json(database_id, &Utc::now().to_rfc3339(), || {
            let Some((json, _)) = edited()? else {
                anyhow::bail!("the stored probe went while it was edited");
            };
            Ok(json)
        })?;
    }
    Ok(())
}

/// Takes `table`, which was just retired, out of the stored probe if a probe
/// had already missed it. A dropped table is served until a probe is taken
/// that lacks it; one that was taken before the drop had been read counts too.
///
/// # Errors
///
/// Returns an error when the control plane cannot be read or written.
pub fn forget_missed_table(
    metadata: &MetaStore,
    database_id: &str,
    table: &str,
) -> Result<(), CdcError> {
    edit_stored_probe(metadata, database_id, |report| {
        let (names, before) = (report.names(), report.tables.len());
        report
            .tables
            .retain(|entry| !(names.same(&entry.name, table) && missed(entry)));
        report.tables.len() < before
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-22T00:00:00Z";

    /// What a probe of `tables` found.
    fn report(tables: &[&str]) -> ProbeReport {
        let table = |name: &&str| {
            serde_json::json!({
                "name": name, "engine": "InnoDB", "estimated_rows": 1, "columns": [],
                "key": {"mode": "primary", "index_name": "PRIMARY", "columns": ["id"]},
                "unique_keys": [], "requires_reconciliation": false, "foreign_keys": [],
                "warnings": [],
            })
        };
        serde_json::from_value(serde_json::json!({
            "database": "shop",
            "server": {"version": "8.4.0", "version_comment": "test", "flavor": "mysql"},
            "variables": {}, "grants": [],
            "capabilities": {
                "log_bin": true, "row_binlog": true, "full_row_image": true,
                "full_row_metadata": true, "replication_grants": true,
                "global_read_lock": true, "gtid_available": true,
                "recommended_mode": "cdc", "reasons": [],
            },
            "tables": tables.iter().map(table).collect::<Vec<_>>(), "warnings": [],
        }))
        .expect("report")
    }

    struct Node {
        path: std::path::PathBuf,
        metadata: MetaStore,
        _directory: tempfile::TempDir,
    }

    /// A live database whose whole tables are `stays`, `dropped` and `gone`.
    fn live() -> Node {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("meta.db");
        let metadata = MetaStore::open(&path).expect("open");
        metadata
            .upsert_database("db", "shop", b"unused", NOW)
            .expect("database");
        let node = Node {
            path,
            metadata,
            _directory: directory,
        };
        node.start_over();
        node
    }

    const ALL: &[&str] = &["stays", "dropped", "gone"];

    impl Node {
        fn start_over(&self) {
            for name in ALL {
                self.metadata.remove_table("db", name).expect("remove");
                self.track(name);
                self.metadata
                    .complete_snapshot_table("db", name)
                    .expect("whole");
            }
            let before = serde_json::to_string(&report(ALL)).expect("json");
            self.metadata
                .update_database_probe("db", &before, "cdc", NOW)
                .expect("stored");
        }

        fn track(&self, name: &str) {
            self.metadata
                .upsert_snapshot_table("db", name, Some("[\"id\"]"), None)
                .expect("table");
        }

        fn lists(&self, name: &str) -> bool {
            self.entry(name).is_some()
        }

        fn entry(&self, name: &str) -> Option<SourceTable> {
            let mut stored = stored(&self.metadata, "db").expect("read").expect("stored");
            listed(TableNames::default(), &mut stored.report.tables, name).cloned()
        }

        fn names(&self) -> Vec<String> {
            let stored = stored(&self.metadata, "db").expect("read").expect("stored");
            let mut names = stored
                .report
                .tables
                .into_iter()
                .map(|table| table.name)
                .collect::<Vec<_>>();
            names.sort();
            names
        }

        fn store(&self, probe: &TakenProbe) {
            store_live_probe(&self.metadata, "db", probe, Own::None).expect("store");
        }

        fn begun(&self) -> ProbeStart {
            ProbeStart::now(&self.metadata, "db").expect("begun")
        }

        /// One that begins and ends now.
        fn probe(&self, tables: &[&str]) -> TakenProbe {
            self.begun().found(report(tables))
        }
    }

    /// As the stream retires a table whose `DROP` it reads. At a time that
    /// tells nothing: the clock can have been set back.
    fn read_the_drop(metadata: &MetaStore, name: &str) {
        metadata
            .mark_table_orphaned("db", name, "DROP TABLE", NOW)
            .expect("retire");
        forget_missed_table(metadata, "db", name).expect("forget");
    }

    /// How often of 300 times `dropped` stayed listed when a probe that
    /// missed it was stored beside `other`, and its `DROP` was read `after`.
    /// `other` gets the start of a probe that runs together with that one.
    fn kept_beside(
        other: impl Fn(&MetaStore, ProbeStart) + Sync,
        after: impl Fn(&MetaStore),
    ) -> usize {
        let node = live();
        let path = &node.path;
        (0..300)
            .filter(|round| {
                node.start_over();
                let (first, second) = (node.begun(), node.begun());
                let (beside, begun) = if round % 2 == 0 {
                    (first, second)
                } else {
                    (second, first)
                };
                let together = std::sync::Barrier::new(2);
                std::thread::scope(|threads| {
                    threads.spawn(|| {
                        let metadata = MetaStore::open(path).expect("open");
                        together.wait();
                        other(&metadata, beside);
                    });
                    threads.spawn(|| {
                        let metadata = MetaStore::open(path).expect("open");
                        together.wait();
                        let probe = begun.found(report(&["stays"]));
                        store_live_probe(&metadata, "db", &probe, Own::None).expect("store");
                    });
                });
                after(&node.metadata);
                node.lists("dropped")
            })
            .count()
    }

    /// A look at the source that finds nothing new leaves every cached plan:
    /// readers go by the signature. One that finds something does not.
    #[test]
    fn a_probe_that_finds_nothing_new_has_no_reader_look_again() {
        let node = live();
        node.store(&node.probe(ALL));
        let signature = || node.metadata.replica_signature("db").expect("signature");
        let before = signature();
        let read = || node.metadata.database("db").expect("read").expect("row");
        let json = read().probe_json;
        node.store(&node.probe(ALL));
        assert_ne!(read().probe_json, json, "when it was read is kept");
        assert_eq!(signature(), before);
        let mut found = report(ALL);
        found.tables[0].estimated_rows = Some(7);
        node.store(&node.begun().found(found));
        assert_ne!(signature(), before);
        // With what stands behind the note, too.
        node.store(&node.probe(ALL));
        assert_eq!(signature(), before);
        node.metadata
            .mark_table_orphaned("db", "gone", "DROP TABLE", NOW)
            .expect("retire");
        let retired = signature();
        node.store(&node.probe(ALL));
        let here_again = signature();
        assert_ne!(here_again, retired);
        node.store(&node.probe(ALL));
        assert_eq!(signature(), here_again);
    }

    /// On a server that tells `Gone` from `gone`, the retired one stays as it
    /// is beside the other, which is mirrored: the stream has one place for
    /// both, and one of them would read as current without its changes.
    #[test]
    fn a_retired_table_stays_away_beside_a_live_one_in_other_letters() {
        let node = live();
        node.metadata
            .mark_table_orphaned("db", "gone", "DROP TABLE", NOW)
            .expect("retire");
        node.track("Gone");
        let look = || {
            let mut found = report(&["stays", "dropped", "gone", "Gone"]);
            let setting = "lower_case_table_names".to_owned();
            found.variables.insert(setting, "0".to_owned());
            node.store(&node.begun().found(found));
            let stored = node.metadata.database("db").expect("read").expect("row");
            RetiredTables::of(&node.metadata, "db", stored.probe_json.as_deref()).expect("retired")
        };
        assert_eq!(look(), RetiredTables::default());
        // Of two that are both retired and both there again the later one is.
        for (at, back) in [
            ("2026-12-22T00:00:01Z", "Gone"),
            ("2020-01-01T00:00:00Z", "gone"),
        ] {
            node.metadata.remove_table("db", "Gone").expect("remove");
            node.track("Gone");
            node.metadata
                .mark_table_orphaned_as_spelled("db", "Gone", "DROP TABLE", at)
                .expect("retire");
            assert_eq!(look().here_again, [back]);
        }
        node.metadata.remove_table("db", "Gone").expect("remove");
        assert_eq!(look().here_again, ["gone"]);
    }

    #[test]
    fn a_probe_beside_the_stream_keeps_no_table_whose_drop_is_read() {
        let read = |metadata: &MetaStore, _| read_the_drop(metadata, "dropped");
        assert_eq!(kept_beside(read, |_| {}), 0);
    }

    /// A statement's own probe, or a repair's, still saw the table; an
    /// operator's missed it. In whichever order they are stored, it is marked.
    #[test]
    fn a_probe_beside_another_writer_loses_no_mark() {
        let other = |metadata: &MetaStore, begun: ProbeStart| {
            let probe = begun.found(report(ALL));
            store_live_probe(metadata, "db", &probe, Own::None).expect("store");
        };
        let after = |metadata: &MetaStore| read_the_drop(metadata, "dropped");
        assert_eq!(kept_beside(other, after), 0);
    }

    /// Another table leaves the stored probe while the probe is stored.
    #[test]
    fn a_probe_beside_another_tables_drop_loses_no_mark() {
        let leaves = |metadata: &MetaStore, begun: ProbeStart| {
            let probe = begun.found(report(&["stays", "dropped"]));
            store_live_probe(metadata, "db", &probe, Own::None).expect("store");
            read_the_drop(metadata, "gone");
        };
        let after = |metadata: &MetaStore| read_the_drop(metadata, "dropped");
        assert_eq!(kept_beside(leaves, after), 0);
    }

    /// A probe that counts large tables can end long after the table it saw
    /// at its start was dropped, and retired here.
    #[test]
    fn a_probe_from_before_a_drop_does_not_bring_the_table_back() {
        for beside_another in [false, true] {
            let node = live();
            let begun = node.begun();
            if beside_another {
                node.store(&node.probe(&["stays", "gone"]));
            }
            read_the_drop(&node.metadata, "dropped");
            node.store(&begun.found(report(ALL)));
            assert!(!node.lists("dropped"), "{beside_another}");
            // One begun since then found a new table of that name.
            node.store(&node.probe(ALL));
            assert!(node.lists("dropped"), "{beside_another}");
        }
    }

    /// Of two probes one missed the table. Whichever began first, whichever
    /// is stored first, and whether they ran together or not: it is listed
    /// until its `DROP` is read, and no longer. Only where the later one saw it
    /// and is stored already does the other not count: it is a table no probe
    /// has missed.
    #[test]
    fn a_table_missed_by_one_of_two_probes_goes_with_its_drop() {
        for order in 0..8 {
            let (missed_first, together, stored_first) =
                (order & 1 == 0, order & 2 == 0, order & 4 == 0);
            let tables: [&[&str]; 2] = if missed_first {
                [&["stays", "gone"], ALL]
            } else {
                [ALL, &["stays", "gone"]]
            };
            let node = live();
            let (first, second) = if together {
                let (first, second) = (node.begun(), node.begun());
                (
                    first.found(report(tables[0])),
                    second.found(report(tables[1])),
                )
            } else {
                (node.probe(tables[0]), node.probe(tables[1]))
            };
            let mut probes = [first, second];
            if !stored_first {
                probes.reverse();
            }
            for probe in &probes {
                node.store(probe);
                assert!(node.lists("dropped"), "{order}: until its DROP is read");
            }
            let outdated = missed_first && !together && !stored_first;
            let entry = node.entry("dropped").expect("listed");
            assert_eq!(missed(&entry), !outdated, "{order}");
            read_the_drop(&node.metadata, "dropped");
            assert_eq!(node.lists("dropped"), outdated, "{order}");
        }
    }

    /// A retired table is back at the source, as a stored probe saw. One that
    /// ended before that probe began, and missed it, does not take it away.
    #[test]
    fn a_probe_from_before_a_retired_table_was_back_does_not_take_it_away() {
        let node = live();
        read_the_drop(&node.metadata, "dropped");
        let earlier = node.probe(&["stays", "gone"]);
        node.store(&node.probe(ALL));
        node.store(&earlier);
        let entry = node.entry("dropped").expect("listed");
        assert!(!missed(&entry));
    }

    /// A table is retired because a copy did not find it. The first probe that
    /// began afterwards and shows it says that the source has it again.
    #[test]
    fn a_retired_table_is_here_again_for_a_probe_that_began_after_it_went() {
        let node = live();
        let retire = |name: &str, reason: &str, at: &str| {
            node.metadata
                .mark_table_orphaned("db", name, reason, at)
                .expect("retire");
        };
        let tables = || {
            let stored = node.metadata.database("db").expect("read").expect("there");
            let tables = RetiredTables::of(&node.metadata, "db", stored.probe_json.as_deref());
            tables.expect("retired tables")
        };
        let of = |here: &[&str], away: &[&str]| RetiredTables {
            here_again: here.iter().map(|name| (*name).to_owned()).collect(),
            away: away.iter().map(|name| (*name).to_owned()).collect(),
        };
        // Its own copy's probe began while it was followed, and says nothing.
        let before = node.probe(ALL);
        retire("gone", pintail_meta::SOURCE_LACKS_TABLE, NOW);
        retire("dropped", "DROP TABLE dropped", NOW);
        node.store(&before);
        assert_eq!(tables(), of(&[], &["dropped", "gone"]));
        node.store(&node.probe(&["stays"]));
        assert_eq!(tables(), of(&[], &["dropped", "gone"]), "really away");
        let shows = node.probe(ALL);
        let found = RetiredTables::found_by(&node.metadata, "db", &shows);
        assert_eq!(found.expect("found"), of(&["dropped", "gone"], &[]));
        node.store(&shows);
        assert_eq!(tables(), of(&["dropped", "gone"], &[]));
        // Retired once more: what was seen is the table before.
        retire("gone", "DROP TABLE gone", "2026-12-22T01:00:00Z");
        assert_eq!(tables(), of(&["dropped"], &["gone"]));
        // Not one that is held still, and none once it is followed again.
        node.store(&node.probe(ALL));
        node.metadata.pause_table("db", "gone").expect("pause");
        assert_eq!(tables(), of(&["dropped"], &[]));
        node.metadata.resume_table("db", "gone").expect("resume");
        assert_eq!(tables(), of(&["dropped", "gone"], &[]));
        for name in ["dropped", "gone"] {
            assert!(node.metadata.take_table_back("db", name).expect("back"));
        }
        assert_eq!(tables(), RetiredTables::default());
    }

    /// The copy's probe is the earlier one, and it retires what it missed.
    #[test]
    fn a_table_retired_with_an_earlier_probe_goes_if_the_later_missed_it() {
        let node = live();
        let earlier = node.probe(&["stays", "gone"]);
        node.store(&node.probe(&["stays", "gone"]));
        assert!(node.lists("dropped"), "still whole");
        node.metadata
            .mark_table_orphaned("db", "dropped", pintail_meta::SOURCE_LACKS_TABLE, NOW)
            .expect("retire");
        node.store(&earlier);
        assert!(!node.lists("dropped"));
    }

    /// An operator adds a table while a statement, a repair or a copy that
    /// read the source before the table existed is at work, and stores last.
    #[test]
    fn a_probe_from_before_a_table_existed_does_not_take_it_away() {
        let node = live();
        let earlier = node.probe(ALL);
        node.store(&node.probe(&["stays", "dropped", "gone", "added"]));
        node.store(&earlier);
        assert!(node.lists("added"));
        assert!(!missed(&node.entry("added").expect("added")));
        // Dropped before a later probe, which nothing here tracked.
        node.store(&node.probe(ALL));
        assert!(!node.lists("added"));
        // What an earlier process stored is older than any probe of this one.
        let other_release = serde_json::to_string(&report(&["stays", "added"])).expect("json");
        node.metadata
            .refresh_database_probe_json("db", &other_release, NOW)
            .expect("stored");
        node.store(&earlier);
        assert!(!node.lists("added"));
    }

    /// Two probes ran together, and which began first does not say which read
    /// the source first. A new table that one of them saw is listed.
    #[test]
    fn a_new_table_one_of_two_probes_at_once_saw_is_listed() {
        for order in 0..4 {
            let (seen_by_first, stored_first) = (order & 1 == 0, order & 2 == 0);
            let with: &[&str] = &["stays", "dropped", "gone", "added"];
            let tables = if seen_by_first {
                [with, ALL]
            } else {
                [ALL, with]
            };
            let node = live();
            let (first, second) = (node.begun(), node.begun());
            let mut probes = [
                first.found(report(tables[0])),
                second.found(report(tables[1])),
            ];
            if !stored_first {
                probes.reverse();
            }
            for probe in &probes {
                node.store(probe);
            }
            assert!(node.lists("added"), "{order}");
            node.store(&node.probe(ALL));
            assert!(!node.lists("added"), "{order}: a later one missed it");
        }
    }

    /// Dropped, made again with another key and copied while a probe that saw
    /// the first one was still to be stored.
    #[test]
    fn a_probe_from_before_a_table_was_made_again_does_not_describe_it() {
        let node = live();
        let earlier = node.probe(ALL);
        let mut again = report(ALL);
        for table in &mut again.tables {
            table.key.columns = vec!["other".to_owned()];
        }
        node.store(&node.begun().found(again));
        node.store(&earlier);
        let entry = node.entry("dropped").expect("listed");
        assert_eq!(entry.key.columns, ["other"]);
    }

    /// The stream has renamed a table, whose files are still to move, when an
    /// older probe is stored: before or beside the statement's own. The new
    /// name stays listed, and the old one does not come back.
    #[test]
    fn a_probe_from_before_a_rename_does_not_undo_it() {
        for together in [false, true] {
            let node = live();
            let (older, own) = if together {
                let (older, own) = (node.begun(), node.begun());
                (
                    older.found(report(ALL)),
                    own.found(report(&["stays", "gone", "moved"])),
                )
            } else {
                (node.probe(ALL), node.probe(&["stays", "gone", "moved"]))
            };
            let renamed = own.report.tables.last().expect("moved").clone();
            let rename = pintail_meta::TableRename {
                step: "server:7#1",
                probe_json: &|| {
                    Ok(probe_json_after_rename(
                        &node.metadata,
                        "db",
                        &own,
                        "dropped",
                        &renamed,
                    )?)
                },
                old_name_followed: false,
                tells_case_apart: false,
                now: NOW,
            };
            let standing = node
                .metadata
                .rename_table("db", "dropped", "moved", &rename)
                .expect("rename");
            node.store(&older);
            node.metadata
                .finish_table_rename("db", "moved", &standing)
                .expect("moved");
            assert_eq!(node.names(), ["gone", "moved", "stays"], "{together}");
        }
    }

    /// The stream copied a new table that the source has dropped again since,
    /// as a later probe knew. It is listed until that `DROP` is read. So is
    /// every table a copy of many is made from.
    #[test]
    fn a_probes_own_tables_are_listed_whatever_a_later_one_found() {
        for of_all in [false, true] {
            let node = live();
            let statement = node.probe(&["stays", "dropped", "gone", "made"]);
            node.store(&node.probe(ALL));
            let own = if of_all {
                Own::All
            } else {
                Own::Table(statement.report.tables.last().expect("made"))
            };
            store_live_probe(&node.metadata, "db", &statement, own).expect("store");
            assert!(missed(&node.entry("made").expect("listed")));
            node.track("made");
            read_the_drop(&node.metadata, "made");
            assert!(!node.lists("made"));
        }
    }

    /// An earlier release reads what is stored here, and what it stores is
    /// read.
    #[test]
    fn the_stored_probe_is_a_report_with_one_field_more() {
        let node = live();
        node.store(&node.probe(ALL));
        let database = node.metadata.database("db").expect("read");
        let json = database.expect("database").probe_json.expect("stored");
        let plain = serde_json::from_str::<ProbeReport>(&json).expect("a report");
        assert_eq!(plain, report(ALL));
        let fields = |json: &str| {
            let value = serde_json::from_str::<serde_json::Value>(json).expect("json");
            let object = value.as_object().expect("object").keys().cloned();
            object.collect::<BTreeSet<_>>()
        };
        let fewer = fields(&serde_json::to_string(&plain).expect("json"));
        let more = fields(&json)
            .difference(&fewer)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(more, ["read"]);
    }

    /// A cycle takes a table from the report it began with, for a probe that is
    /// taken long after another one read it.
    #[test]
    fn a_shape_that_was_not_read_does_not_replace_one_that_was() {
        let node = live();
        let known = report(ALL).tables;
        let mut read = report(ALL);
        read.tables[0].key.columns = vec!["code".to_owned()];
        read.tables[0].source_column_count = 7;
        node.store(&node.begun().found(read));
        let mut beside = report(ALL);
        for table in &mut beside.tables[..2] {
            table.requires_reconciliation = true;
            table.unique_keys = vec![vec!["now".to_owned()]];
        }
        let given = [known[0].clone()];
        node.store(&node.begun().found_beside(&given, beside));
        let kept = node.entry("stays").expect("listed");
        assert_eq!(kept.key.columns, ["code"]);
        assert_eq!((kept.source_column_count, kept.unique_keys.len()), (7, 0));
        assert!(kept.requires_reconciliation, "its foreign keys are read");
        let read = node.entry("dropped").expect("listed");
        assert_eq!(read.unique_keys.len(), 1, "this one was read");
    }

    /// What a statement can change of a table without a column of the mirror's.
    #[test]
    fn a_table_with_another_count_of_columns_is_not_as_it_was_shown() {
        let shown = report(&["stays"]).tables.remove(0);
        let mut open = shown.clone();
        assert!(is_as_shown(&shown, &open));
        open.source_column_count += 1;
        assert!(!is_as_shown(&shown, &open));
    }

    /// `Report` was dropped, and the source has a `report`: where it tells
    /// the two apart that is another table, and nothing brings the first back.
    /// Of two rows, as they are left then or by an earlier release, the one
    /// that is not retired is the table's.
    #[test]
    fn a_table_in_other_letters_is_back_only_where_the_source_has_one_name_for_both() {
        for (setting, one_table) in [("0", false), ("1", true), ("2", true)] {
            for with_its_own_row in [false, true] {
                let node = live();
                node.track("Report");
                read_the_drop(&node.metadata, "Report");
                if with_its_own_row {
                    node.track("report");
                }
                let mut shows = report(&["stays", "dropped", "gone", "report"]);
                let variables = &mut shows.variables;
                variables.insert("lower_case_table_names".to_owned(), setting.to_owned());
                let shows = node.begun().found(shows);
                let found = RetiredTables::found_by(&node.metadata, "db", &shows).expect("found");
                node.store(&shows);
                let stored = node.metadata.database("db").expect("read").expect("row");
                let kept = RetiredTables::of(&node.metadata, "db", stored.probe_json.as_deref());
                assert_eq!(found, kept.expect("kept"));
                let back = one_table && !with_its_own_row;
                let at = format!("{setting} {with_its_own_row}");
                assert_eq!(found.here_again, ["Report"][..usize::from(back)], "{at}");
                assert!(node.names().contains(&"report".to_owned()), "{at}");
            }
        }
    }
}
