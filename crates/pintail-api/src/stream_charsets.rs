//! Tables whose text a stream reads in another character set than the source
//! writes it in.
//!
//! A stream reads the text of a row by the character set in the table's
//! recorded schema. Releases before 0.1.8 passed over `ALTER TABLE ... CONVERT
//! TO CHARACTER SET` without recording it, and so does anything that changes a
//! table past the binary log. From then on new text is stored garbled, and
//! nothing about the table says so: every row can be read, and its shape is
//! the one that is recorded.
//!
//! So the source is asked once by every process, for each database it streams.
//! A difference by itself proves nothing, as the statement that made it can be
//! still to be read. It is looked for when a stream has come to the end of the
//! log, and counts once it has come there again: whatever led to what the
//! source showed has been read by then, and would have been recorded.
//!
//! It is advice, and a stream waits for it: only the columns of text are asked
//! for, the source has seconds to answer, and one that does not is asked again
//! after a while that grows each time.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use pintail_meta::{DatabaseRecord, MetaStore, SchemaHistoryRecord};
use pintail_probe::SourceColumn;
use pintail_types::TableNames;

/// The columns of one table that differ.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Differs {
    /// When the table's first schema was recorded: a table that is copied as a
    /// new one starts over, and has the source's own.
    since: String,
    /// The latest schema by then.
    version: u32,
    /// Each with the character set that it is read in.
    columns: Vec<(String, String)>,
}

type Tables = BTreeMap<String, Differs>;

/// What is known of a database in this process.
#[derive(Clone, Debug)]
enum Known {
    /// Nothing: the source did not answer. It is not asked before then.
    Unanswered { until: Instant, waits: Duration },
    /// These differed when the source was asked.
    Asked(Tables),
    /// And still did once the stream had read up to there.
    Settled(Tables),
}

/// By the data directory and the database.
static KNOWN: LazyLock<Mutex<HashMap<(PathBuf, String), Known>>> = LazyLock::new(Mutex::default);

fn known() -> MutexGuard<'static, HashMap<(PathBuf, String), Known>> {
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key(data_dir: &Path, database_id: &str) -> (PathBuf, String) {
    (data_dir.to_owned(), database_id.to_owned())
}

/// Drops what is known of a database that was deleted or is read another way.
pub(crate) fn forget(database_id: &str) {
    known().retain(|(_, id), _| id != database_id);
}

/// How long the source is left alone after it did not answer, at first and at
/// most.
const ASKED_AGAIN_AFTER: Duration = Duration::from_mins(5);
const ASKED_AGAIN_AFTER_AT_MOST: Duration = Duration::from_hours(12);

/// A copy of the table has finished: its text was read as the source has it, and
/// the copy recorded what that is in.
pub(crate) fn copied(database_id: &str, table: &str) {
    for ((_, id), known) in known().iter_mut() {
        if id == database_id
            && let Known::Asked(tables) | Known::Settled(tables) = known
        {
            tables.retain(|name, _| !name.eq_ignore_ascii_case(table));
        }
    }
}

/// What a cycle that has read to the end of the log has left to do.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Due {
    /// Ask the source, and hand the answer to [`asked`], or say that there was
    /// none: [`not_answered`].
    Ask,
    Nothing,
}

/// Called when a stream has read to the end of its source's log. Settles what
/// was asked before, and names the tables that differ.
///
/// # Errors
///
/// Returns an error when the metadata cannot be read.
pub(crate) fn reached(
    data_dir: &Path,
    metadata: &MetaStore,
    database: &DatabaseRecord,
) -> anyhow::Result<Due> {
    let key = key(data_dir, &database.id);
    let mut tables = match known().get(&key) {
        Some(Known::Unanswered { until, .. }) if Instant::now() < *until => {
            return Ok(Due::Nothing);
        }
        None | Some(Known::Unanswered { .. }) => return Ok(Due::Ask),
        Some(Known::Settled(_)) => return Ok(Due::Nothing),
        Some(Known::Asked(tables)) => tables.clone(),
    };
    for name in tables.keys().cloned().collect::<Vec<_>>() {
        let history = metadata.schema_history(&database.id, &name)?;
        if tables[&name].still(&history).is_empty() {
            tables.remove(&name);
        }
    }
    let found = !tables.is_empty();
    known().insert(key, Known::Settled(tables));
    if found {
        for suspect in crate::value_audit::suspect_tables(data_dir, metadata, database)? {
            suspect.warn_of_character_sets();
        }
    }
    Ok(Due::Nothing)
}

/// Takes the character sets the source has for its columns of text, by table
/// and column. The stream must not have moved since [`reached`] wanted them.
///
/// # Errors
///
/// Returns an error when the metadata cannot be read.
pub(crate) fn asked(
    data_dir: &Path,
    metadata: &MetaStore,
    database_id: &str,
    names: TableNames,
    shown: Vec<(String, String, String)>,
) -> anyhow::Result<()> {
    let mut written = BTreeMap::<String, Vec<(String, String)>>::new();
    for (table, column, set) in shown {
        let columns = written.entry(names.key(&table)).or_default();
        columns.push((column, set));
    }
    let mut tables = Tables::new();
    for row in metadata.tables(database_id)? {
        let Some(shown) = written.get(&names.key(&row.name)) else {
            continue;
        };
        let history = metadata.schema_history(database_id, &row.name)?;
        if let Some(differs) = differs(&history, shown) {
            tables.insert(row.name, differs);
        }
    }
    known().insert(key(data_dir, database_id), Known::Asked(tables));
    Ok(())
}

/// The source did not answer: it is left alone for a while, and for longer
/// each time.
pub(crate) fn not_answered(data_dir: &Path, database_id: &str) {
    let mut known = known();
    let key = key(data_dir, database_id);
    let waits = match known.get(&key) {
        Some(Known::Unanswered { waits, .. }) => (*waits * 3).min(ASKED_AGAIN_AFTER_AT_MOST),
        _ => ASKED_AGAIN_AFTER,
    };
    let until = Instant::now() + waits;
    known.insert(key, Known::Unanswered { until, waits });
}

/// The columns of a table that its stream reads wrong, for as long as its
/// recorded schemas, `history`, have them in the character set that they were
/// compared with.
pub(crate) fn read_wrong(
    data_dir: &Path,
    database_id: &str,
    table: &str,
    history: &[SchemaHistoryRecord],
) -> Vec<String> {
    match known().get(&key(data_dir, database_id)) {
        Some(Known::Settled(tables)) => tables
            .get(table)
            .map(|differs| differs.still(history))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

impl Differs {
    /// The columns that are still read as they were, by every schema since. A
    /// statement that leaves them alone, a TRUNCATE among them, changes nothing
    /// about that. One that converts them has recorded it, even if they were
    /// converted back, and so has a copy.
    fn still(&self, history: &[SchemaHistoryRecord]) -> Vec<String> {
        if history.first().map(|first| &first.applied_at) != Some(&self.since) {
            return Vec::new();
        }
        let mut columns = self.columns.clone();
        for record in history.iter().filter(|one| one.version >= self.version) {
            let read = read_in(record);
            columns.retain(|(name, set)| {
                read.iter()
                    .any(|(other, now)| other == name && now.eq_ignore_ascii_case(set))
            });
        }
        columns.into_iter().map(|(name, _)| name).collect()
    }
}

/// The character set that each column of a table is read in by a recorded
/// schema.
fn read_in(record: &SchemaHistoryRecord) -> Vec<(String, String)> {
    let columns = serde_json::from_str::<Vec<SourceColumn>>(&record.columns_json);
    let columns = columns.unwrap_or_default().into_iter();
    columns
        .filter_map(|column| Some((column.name, column.character_set?)))
        .collect()
}

fn differs(history: &[SchemaHistoryRecord], shown: &[(String, String)]) -> Option<Differs> {
    let latest = history.last()?;
    let mut columns = read_in(latest);
    columns.retain(|(name, read)| {
        shown
            .iter()
            .find(|(other, _)| other.eq_ignore_ascii_case(name))
            .is_some_and(|(_, written)| !read_alike(written, read))
    });
    (!columns.is_empty()).then(|| Differs {
        since: history[0].applied_at.clone(),
        version: latest.version,
        columns,
    })
}

/// Whether text of the two sets is the same bytes to a stream. A server that
/// was upgraded calls utf8 by another name, and ASCII is a part of it.
fn read_alike(one: &str, other: &str) -> bool {
    let utf8 = |set: &str| {
        ["utf8mb4", "utf8mb3", "utf8", "ascii"]
            .iter()
            .any(|known| set.eq_ignore_ascii_case(known))
    };
    one.eq_ignore_ascii_case(other) || (utf8(one) && utf8(other))
}
