//! A `MODIFY` or `CHANGE` whose new declaration permits a rewrite of stored
//! values, decided from the rows the mirror holds.
//!
//! The source rewrites what the narrower declaration cannot hold and sends
//! no row event for any of it, so the declaration alone has to be read as
//! if it rewrote something, and the table recopied. But the stream stores
//! every change before a schema statement before it applies the statement:
//! at that moment the mirror's rows are the source's rows as the statement
//! found them. If none of them is a NULL under the new `NOT NULL`, outside
//! the narrower integer, longer than the shorter string or a member the
//! `ENUM` dropped, the statement rewrote nothing, and the table is adopted
//! in place.
//!
//! The caller has already established that the source shows exactly the
//! table this statement left, so every narrowing in `proofs` is this
//! statement's own.

use pintail_probe::StoredValueProof;
use pintail_store::{StoreError, TableStore};
use pintail_types::Value;

/// Memory one streamed chunk of the stored values may hold.
const PROOF_SCAN_MEMORY: usize = 64 * 1024 * 1024;

/// Decides a redeclaration whose new declarations permit rewrites, listed
/// in `proofs`. `rows_as_of_statement` is whether the store holds the table
/// as the statement found it, which a table being copied does not.
///
/// `Ok` adopts the table in place. `Err` is why it is recopied.
pub(crate) fn decide(
    store: &TableStore,
    proofs: &[StoredValueProof],
    rows_as_of_statement: bool,
) -> Result<(), String> {
    let Some(first) = proofs.first() else {
        return Ok(());
    };
    if !rows_as_of_statement {
        return Err(first.reason.clone());
    }
    match rewritten_column(store, proofs) {
        Ok(None) => Ok(()),
        Ok(Some(proof)) => Err(format!("{}; the mirror holds such a value", proof.reason)),
        Err(error) => Err(format!(
            "{}; the stored values could not be read: {error}",
            first.reason
        )),
    }
}

/// The first column holding a value its new declaration rewrote, reading
/// only the columns in question, a bounded chunk at a time.
fn rewritten_column<'a>(
    store: &TableStore,
    proofs: &'a [StoredValueProof],
) -> Result<Option<&'a StoredValueProof>, StoreError> {
    let snapshot = store.snapshot();
    let Some((first, last)) = snapshot.key_bounds() else {
        return Ok(None);
    };
    let column_ids = proofs
        .iter()
        .map(|proof| proof.column_id)
        .collect::<Vec<_>>();
    let rewritten = |row: &[Value]| {
        proofs
            .iter()
            .zip(row)
            .find(|(proof, value)| !proof.checks.iter().all(|check| check.admits(value)))
            .map(|(proof, _)| proof)
    };
    if let Some(mut stream) = snapshot.scan_projected_range_stream(&first, &last, &column_ids)? {
        while let Some(chunk) = stream.next_chunk(PROOF_SCAN_MEMORY)? {
            if let Some(proof) = chunk.rows().iter().find_map(|row| rewritten(row)) {
                return Ok(Some(proof));
            }
        }
        return Ok(None);
    }
    let scan = snapshot.scan_projected_range(&first, &last, &column_ids)?;
    Ok(scan.rows().iter().find_map(|row| rewritten(row.values())))
}
