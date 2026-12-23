use pintail_store::{StoreError, StoreOptions, TableStore};
use pintail_types::{
    Column, DataType, KeyMode, KeyPart, PrimaryKey, StoredRow, TableSchema, Value,
};

const TENANT: u32 = 1;
const ID: u32 = 2;

fn open(directory: &std::path::Path) -> TableStore {
    let columns = vec![
        Column::new(TENANT, "tenant", DataType::Int32, false),
        Column::new(ID, "id", DataType::Int32, false),
        Column::new(3, "active", DataType::Boolean, true),
    ];
    let schema = TableSchema::with_key_mode(1, columns, KeyMode::Primary).expect("schema");
    TableStore::open(directory, schema, StoreOptions::default()).expect("open")
}

fn row((tenant, id): (i64, i64), key: [i64; 2], version: u64) -> StoredRow {
    StoredRow::new(
        PrimaryKey::new(key.map(KeyPart::Int64).to_vec()).expect("key"),
        vec![Value::Int64(tenant), Value::Int64(id), Value::Null],
        version,
        false,
    )
}

fn refused(store: &TableStore, key: &[u32]) -> bool {
    match store.check_key_order(key) {
        Ok(()) => false,
        Err(StoreError::IncompatibleSchema(reason)) => {
            assert!(reason.contains("another order"), "{reason}");
            true
        }
        Err(error) => panic!("{error}"),
    }
}

/// The key's columns are the same in either order and so is the schema: the
/// rows tell which one they are stored by, in the log and in a segment, at
/// once and after the table was opened again.
#[test]
fn a_table_is_opened_by_the_order_its_rows_are_stored_in() {
    let directory = tempfile::tempdir().expect("directory");
    let mut store = open(directory.path());
    assert!(!refused(&store, &[ID, TENANT]), "nothing is stored yet");
    store
        .ingest(vec![row((1, 7), [1, 7], 1), row((2, 2), [2, 2], 1)])
        .expect("rows");
    for flushed in [false, true] {
        if flushed {
            store.flush().expect("flush");
        }
        for _ in 0..2 {
            assert!(!refused(&store, &[TENANT, ID]), "flushed: {flushed}");
            assert!(refused(&store, &[ID, TENANT]), "flushed: {flushed}");
        }
        drop(store);
        store = open(directory.path());
    }
    assert!(!refused(&store, &[TENANT]), "a key of one column");
}

/// Rows that a stream added by the new order stand beside those of the old:
/// neither order is right for the table, and it is copied again.
#[test]
fn a_table_that_holds_rows_by_both_orders_is_refused_by_the_newer() {
    let directory = tempfile::tempdir().expect("directory");
    let mut store = open(directory.path());
    store.ingest(vec![row((1, 7), [1, 7], 1)]).expect("old");
    store.flush().expect("flush");
    store.ingest(vec![row((1, 7), [7, 1], 2)]).expect("new");
    store.flush().expect("flush");
    assert!(refused(&store, &[ID, TENANT]));
}

/// A copy made anew by the other order is told from the rows it replaced,
/// even when its segment has the same number.
#[test]
fn a_table_copied_anew_is_looked_at_again() {
    let directory = tempfile::tempdir().expect("directory");
    let mut store = open(directory.path());
    let copied = |by_id: bool| {
        [(1, 7), (3, 9)].map(|(tenant, id)| {
            let key = if by_id { [id, tenant] } else { [tenant, id] };
            row((tenant, id), key, 0)
        })
    };
    store
        .bulk_ingest_snapshot(copied(false).to_vec())
        .expect("copy");
    assert!(!refused(&store, &[TENANT, ID]));
    drop(store);
    std::fs::remove_dir_all(directory.path()).expect("remove");
    let mut store = open(directory.path());
    store
        .bulk_ingest_snapshot(copied(true).to_vec())
        .expect("copy");
    assert!(refused(&store, &[TENANT, ID]));
    assert!(!refused(&store, &[ID, TENANT]));
}
