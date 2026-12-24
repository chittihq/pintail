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

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use pintail_meta::{DatabaseRecord, MetaStore, SchemaHistoryRecord};
use pintail_probe::{ProbeReport, SourceColumn};

/// The columns of one table that differ, and the schema they were compared by.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Differs {
    version: u32,
    columns_json: String,
    columns: Vec<String>,
}

type Tables = BTreeMap<String, Differs>;

/// What is known of a database in this process.
#[derive(Clone, Debug)]
enum Known {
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

/// What a cycle that has read to the end of the log has left to do.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Due {
    /// Ask the source, and hand the answer to [`asked`].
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
        None => return Ok(Due::Ask),
        Some(Known::Settled(_)) => return Ok(Due::Nothing),
        Some(Known::Asked(tables)) => tables.clone(),
    };
    for name in tables.keys().cloned().collect::<Vec<_>>() {
        let history = metadata.schema_history(&database.id, &name)?;
        if !tables[&name].stands(history.last()) {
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

/// Takes what the source says its tables look like. The stream must not have
/// moved since [`reached`] wanted it.
///
/// # Errors
///
/// Returns an error when the metadata cannot be read.
pub(crate) fn asked(
    data_dir: &Path,
    metadata: &MetaStore,
    database_id: &str,
    report: &ProbeReport,
) -> anyhow::Result<()> {
    let names = report.names();
    let mut tables = Tables::new();
    for row in metadata.tables(database_id)? {
        let mut shown = report.tables.iter();
        let Some(source) = shown.find(|source| names.same(&source.name, &row.name)) else {
            continue;
        };
        let history = metadata.schema_history(database_id, &row.name)?;
        if let Some(differs) = differs(history.last(), &source.columns) {
            tables.insert(row.name, differs);
        }
    }
    known().insert(key(data_dir, database_id), Known::Asked(tables));
    Ok(())
}

/// The columns of a table that its stream reads wrong, while the schema it
/// reads them by is the one that was compared: a copy records the source's.
pub(crate) fn read_wrong(
    data_dir: &Path,
    database_id: &str,
    table: &str,
    recorded: Option<&SchemaHistoryRecord>,
) -> Vec<String> {
    match known().get(&key(data_dir, database_id)) {
        Some(Known::Settled(tables)) => tables
            .get(table)
            .filter(|differs| differs.stands(recorded))
            .map(|differs| differs.columns.clone())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

impl Differs {
    fn stands(&self, recorded: Option<&SchemaHistoryRecord>) -> bool {
        recorded.is_some_and(|recorded| {
            recorded.version == self.version && recorded.columns_json == self.columns_json
        })
    }
}

fn differs(recorded: Option<&SchemaHistoryRecord>, shown: &[SourceColumn]) -> Option<Differs> {
    let recorded = recorded?;
    let stored = serde_json::from_str::<Vec<SourceColumn>>(&recorded.columns_json).ok()?;
    let columns = stored
        .into_iter()
        .filter(|column| {
            shown
                .iter()
                .find(|other| other.name.eq_ignore_ascii_case(&column.name))
                .and_then(|other| other.character_set.as_deref())
                .zip(column.character_set.as_deref())
                .is_some_and(|(written, read)| !read_alike(written, read))
        })
        .map(|column| column.name)
        .collect::<Vec<_>>();
    (!columns.is_empty()).then(|| Differs {
        version: recorded.version,
        columns_json: recorded.columns_json.clone(),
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
