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

use crate::MetaStore;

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
    /// there was read under a name that was another table's before.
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

/// `file:offset`. Of the fence, the only key releases before 0.1.8 know.
fn position_key(mark: CopyMark, database_id: &str, table: &str) -> String {
    format!(
        "{}:{database_id}:{}",
        mark.key(),
        table.to_ascii_lowercase()
    )
}

/// `file:offset|set`. The position repeats the other key's, and the set
/// counts only while the two agree: a release that does not know this key
/// moves the other one alone.
fn transactions_key(mark: CopyMark, database_id: &str, table: &str) -> String {
    format!(
        "{}_gtids:{database_id}:{}",
        mark.key(),
        table.to_ascii_lowercase()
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

/// Removes the fences of every table of a database whose copies all go.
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
    let end = |name: &str| format!(":{database_id}:{}", name.to_ascii_lowercase());
    let (old, new) = (end(old_name), end(new_name));
    if old == new {
        return Ok(());
    }
    connection
        .execute(&format!("DELETE FROM settings WHERE {OF_TABLE}"), [&new])
        .with_context(|| format!("failed to clear the settings of {database_id}.{new_name}"))?;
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
