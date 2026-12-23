//! Whether a table's rows are stored under its key's columns in the order the
//! caller has them.
//!
//! What a manifest records of a schema says which columns the key has, and
//! not their order: a table whose key was only reordered opens under either.
//! The record cannot take the order in. Every store written before would no
//! longer match its own, and an earlier release would refuse every store
//! written since. The rows say it as well: each is stored beside its key.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex, PoisonError, atomic::AtomicUsize},
};

use pintail_types::{KeyMode, KeyPart, Value};

use super::TableStore;
use crate::{StoreError, file_identity::FileIdentity, segment};

/// The key order each table was last found to be stored by, and the oldest
/// segment it held then: a copy made anew has another file there.
static FOUND: LazyLock<Mutex<HashMap<PathBuf, Found>>> = LazyLock::new(Mutex::default);

type Found = (Vec<u32>, FileIdentity);

impl TableStore {
    /// Refuses a table whose rows are stored under the key columns
    /// `column_ids` in another order. An update by the wrong one adds a
    /// second version of its row, and a delete misses it.
    ///
    /// The first and last rows by key are looked at, of the whole table and
    /// of its oldest and newest segments. Rows that read the same in both
    /// orders tell nothing, and are where they belong in either.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::IncompatibleSchema`] for another order, and a
    /// failure to read the table's rows.
    pub fn check_key_order(&self, column_ids: &[u32]) -> Result<(), StoreError> {
        if column_ids.len() < 2 || self.schema.key_mode() == KeyMode::AppendRowId {
            return Ok(());
        }
        let columns = column_ids
            .iter()
            .map(|id| {
                self.schema
                    .columns()
                    .iter()
                    .position(|column| column.id() == *id)
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                StoreError::IncompatibleSchema("a key column is absent from the table".to_owned())
            })?;
        let memtable = self.memtable.snapshot();
        let mut rows = memtable.iter().map(|(_, row)| row);
        for row in [rows.next(), rows.next_back()].into_iter().flatten() {
            let values = columns.iter().filter_map(|at| row.values().get(*at));
            refuse_other_order(row.key().parts(), &values.collect::<Vec<_>>())?;
        }
        let segments = &self.manifest.segments;
        let (Some(oldest), Some(newest)) = (segments.first(), segments.last()) else {
            return Ok(());
        };
        let file = std::fs::metadata(self.directory.join(&oldest.file_name))
            .and_then(|metadata| FileIdentity::of(&metadata))
            .map_err(|error| StoreError::io("inspect the oldest segment", error))?;
        let found = (column_ids.to_vec(), file);
        let held = || FOUND.lock().unwrap_or_else(PoisonError::into_inner);
        if held().get(&self.directory) == Some(&found) {
            return Ok(());
        }
        // As the segments hold them: a row that was deleted since still says
        // by which order it was stored.
        let mut ends = vec![(oldest, &oldest.min_key), (oldest, &oldest.max_key)];
        ends.extend([(newest, &newest.min_key), (newest, &newest.max_key)]);
        ends.extend(
            segments
                .iter()
                .map(|segment| (segment, &segment.min_key))
                .min_by_key(|(_, key)| *key),
        );
        ends.extend(
            segments
                .iter()
                .map(|segment| (segment, &segment.max_key))
                .max_by_key(|(_, key)| *key),
        );
        ends.dedup_by_key(|(segment, key)| (&segment.file_name, *key));
        for (segment, key) in ends {
            let memory = AtomicUsize::new(0);
            let budget = segment::ScanMemoryBudget::new(&memory, usize::MAX);
            let headers = segment::read_row_headers_range(
                &self.directory,
                segment,
                &self.schema,
                key,
                key,
                &budget,
            )?;
            let Some(header) = headers.rows.first() else {
                continue;
            };
            let row = segment::read_projected_rows(
                &self.directory,
                segment,
                &self.schema,
                &columns,
                &[header.physical_index],
                &budget,
            )?;
            let values = row.columns.iter().filter_map(|column| column.first());
            refuse_other_order(key.parts(), &values.collect::<Vec<_>>())?;
        }
        held().insert(self.directory.clone(), found);
        Ok(())
    }
}

/// Refuses `values`, the key columns in the caller's order, where the row's
/// key has the same values in another one. A key that has others - of a
/// column whose type changed since - is no proof of an order.
fn refuse_other_order(key: &[KeyPart], values: &[&Value]) -> Result<(), StoreError> {
    if key.len() != values.len() || key.iter().zip(values).all(|(part, value)| is(part, value)) {
        return Ok(());
    }
    let mut left = values.to_vec();
    for part in key {
        let Some(at) = left.iter().position(|value| is(part, value)) else {
            return Ok(());
        };
        left.swap_remove(at);
    }
    Err(StoreError::IncompatibleSchema(
        "its rows are stored under the key's columns in another order".to_owned(),
    ))
}

/// Whether a key part was made from `value`.
fn is(part: &KeyPart, value: &Value) -> bool {
    match (part, value) {
        (KeyPart::Int64(part), Value::Int64(value)) => part == value,
        (KeyPart::UInt64(part), Value::UInt64(value)) => part == value,
        (KeyPart::UInt64(part), Value::Boolean(value)) => *part == u64::from(*value),
        (KeyPart::Utf8(part), Value::Utf8(value) | Value::Enum { label: value, .. }) => {
            part == value
        }
        // As the key was spelled: another number type can hold an equal one.
        (KeyPart::Utf8(part), Value::Float64(value)) => {
            let value = value.get();
            *part == (value + 0.0).to_string()
        }
        (KeyPart::Binary(part), Value::Binary(value)) => part == value,
        _ => false,
    }
}
