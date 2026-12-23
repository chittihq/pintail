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

/// A row whose key columns hold the same number in two spellings, and one
/// with it in two types: each part is matched with the value it was made of.
#[test]
fn equal_numbers_of_other_types_still_tell_the_order() {
    let (amount, rate) = (1, 2);
    let decimal = DataType::Decimal {
        precision: 6,
        scale: 2,
    };
    let text = |value: &str| KeyPart::Utf8(value.to_owned());
    let double = |value| Value::Float64(pintail_types::Float64::new(value));
    for (types, key, values) in [
        (
            [decimal, DataType::Float64],
            [text("1.50"), text("1.5")],
            [Value::Utf8("1.50".to_owned()), double(1.5)],
        ),
        (
            [DataType::Int32, DataType::UInt32],
            [KeyPart::Int64(5), KeyPart::UInt64(5)],
            [Value::Int64(5), Value::UInt64(5)],
        ),
    ] {
        let directory = tempfile::tempdir().expect("directory");
        let columns = vec![
            Column::new(amount, "amount", types[0], false),
            Column::new(rate, "rate", types[1], false),
        ];
        let schema = TableSchema::with_key_mode(1, columns, KeyMode::Primary).expect("schema");
        let mut store =
            TableStore::open(directory.path(), schema, StoreOptions::default()).expect("open");
        let key = PrimaryKey::new(key.to_vec()).expect("key");
        store
            .ingest(vec![StoredRow::new(key, values.to_vec(), 1, false)])
            .expect("row");
        store.flush().expect("flush");
        assert!(!refused(&store, &[amount, rate]), "{types:?}");
        assert!(refused(&store, &[rate, amount]), "{types:?}");
    }
}

/// The first and the last row of a table are gone: they still say by which
/// order they were stored.
#[test]
fn deleted_rows_at_both_ends_still_tell_the_order() {
    let directory = tempfile::tempdir().expect("directory");
    let mut store = open(directory.path());
    let rows = [(1, 10), (2, 20), (3, 30), (5, 999)];
    store
        .ingest(rows.map(|at| row(at, [at.0, at.1], 1)).to_vec())
        .expect("rows");
    store.flush().expect("flush");
    let gone = [(1, 10), (5, 999)].map(|at: (i64, i64)| {
        let row = row(at, [at.0, at.1], 2);
        StoredRow::new(row.key().clone(), row.values().to_vec(), 2, true)
    });
    store.ingest(gone.to_vec()).expect("deletes");
    store.flush().expect("flush");
    assert!(refused(&store, &[ID, TENANT]));
    assert!(!refused(&store, &[TENANT, ID]));
}
