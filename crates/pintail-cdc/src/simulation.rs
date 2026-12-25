//! Change capture against a reference model, in process.
//!
//! A seeded generator plays the source: typed inserts, updates that keep or
//! move the key, deletes, multi-table transactions large enough to spill,
//! added columns and truncates. Every transaction goes through the real apply
//! path - `stage_row_change`, `seal_transaction`, `flush_batch`, `apply_column_change`,
//! `truncate_target` - and between transactions the store is flushed,
//! compacted, reclaimed or reopened. A crash stops the apply at one recovery
//! point; the restart reopens every table from its tracked schema, resumes at
//! the durable checkpoint and replays the source log from there, as a
//! reconnecting stream would. After every step each table must hold exactly
//! the rows the source holds.
//!
//! Row images are handed over decoded, so the binlog decoder is outside the
//! simulation; everything from a decoded row to a durable checkpoint is
//! inside it. `PINTAIL_CDC_SIM_SEEDS`, `PINTAIL_CDC_SIM_SEED_BASE` and `PINTAIL_CDC_SIM_STEPS`
//! widen a run;
//! `PINTAIL_CDC_SIM_SEED` replays one seed.

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::{Path, PathBuf},
};

use pintail_meta::{GenerationMark, MetaStore, SnapshotCheckpointRecord, SourceMark};
use pintail_probe::{SourceColumn, SourceFlavor, SourceKey, SourceTable};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{DataType, KeyMode, KeyPart, PrimaryKey, StoredRow, Value};

use crate::{
    ApplyBatch, CdcError, CdcTarget, DurablePoint, GtidIdentity, PendingTransaction, PhaseTimes,
    StreamPosition, apply_column_change, flush_batch, gtid::MysqlGtidSet, resume_floor,
    seal_transaction, stage_row_change, stored_version_floor, truncate_target,
};

thread_local! {
    static ARMED: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Fails the apply once at `site` when the simulation armed it.
pub(crate) fn crash_if_armed(site: &'static str) -> Result<(), CdcError> {
    if ARMED.with(Cell::get) == Some(site) {
        ARMED.with(|armed| armed.set(None));
        return Err(CdcError::Decode(format!("{CRASH_MARKER} {site}")));
    }
    Ok(())
}

const CRASH_MARKER: &str = "simulated crash at";
const DATABASE: &str = "sim";
const SID: [u8; 16] = [0x5a; 16];
const BINLOG_FILE: &str = "mysql-bin.000001";
const RECOVERY_POINTS: [&str; 8] = [
    "cdc.after_stage",
    "cdc.after_staged_publish",
    "cdc.after_ingest",
    "cdc.after_first_table_sync",
    "cdc.before_checkpoint_commit",
    "cdc.after_checkpoint_commit",
    "cdc.ddl.after_history",
    "cdc.ddl.after_evolve",
];
/// The recovery points inside one batch flush.
const BATCH_RECOVERY_POINTS: [&str; 6] = [
    "cdc.after_stage",
    "cdc.after_staged_publish",
    "cdc.after_ingest",
    "cdc.after_first_table_sync",
    "cdc.before_checkpoint_commit",
    "cdc.after_checkpoint_commit",
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Gtid,
    FilePosition,
}

#[derive(Clone, Debug)]
struct RowOp {
    table: usize,
    before: Option<Vec<Value>>,
    after: Option<Vec<Value>>,
}

#[derive(Clone, Debug)]
enum Change {
    Rows(Vec<RowOp>),
    AddColumn(usize),
    Truncate(usize),
    /// The table's default character set changes; no column does.
    TableDefault(usize, &'static str),
}

#[derive(Clone, Debug)]
struct Transaction {
    sequence: u64,
    change: Change,
}

impl Transaction {
    /// The binlog position of the transaction's commit event. Events inside
    /// it sit below this, and the next transaction starts above it.
    fn commit_position(&self) -> u64 {
        self.sequence * 100_000 + 99_999
    }
}

/// What the source holds for one table.
struct TableModel {
    keyed: bool,
    rows: BTreeMap<PrimaryKey, Vec<Value>>,
    appended: Vec<Vec<Value>>,
}

fn column(id: u32, name: &str, pintail_type: DataType, nullable: bool) -> SourceColumn {
    let (data, column) = match pintail_type {
        DataType::Utf8 => ("varchar", "varchar(64)"),
        _ => ("bigint", "bigint"),
    };
    SourceColumn {
        id,
        name: name.to_owned(),
        mysql_data_type: data.to_owned(),
        mysql_column_type: column.to_owned(),
        pintail_type,
        nullable,
        character_set: None,
        collation: None,
        generated_stored: false,
        generation_expression: String::new(),
        // The simulation builds this column rather than probing for it, so
        // an empty expression here means the column has none.
        generation_captured: true,
        extra: String::new(),
        auto_increment: false,
        default_value: None,
        default_generated: false,
        absent_fill: None,
        ordinal: id.saturating_sub(1),
    }
}

fn table(name: &str, columns: Vec<SourceColumn>, key: &[&str]) -> SourceTable {
    let mode = if key.is_empty() {
        KeyMode::AppendRowId
    } else {
        KeyMode::Primary
    };
    SourceTable {
        name: name.to_owned(),
        engine: Some("InnoDB".to_owned()),
        estimated_rows: Some(0),
        rows_are_exact: true,
        source_column_count: u32::try_from(columns.len()).expect("column count"),
        columns,
        key: SourceKey {
            mode,
            index_name: (!key.is_empty()).then(|| "PRIMARY".to_owned()),
            columns: key.iter().map(|&column| column.to_owned()).collect(),
        },
        unique_keys: Vec::new(),
        requires_reconciliation: false,
        foreign_keys: Vec::new(),
        secondary_indexes: Vec::new(),
        warnings: Vec::new(),
    }
}

/// A keyed table, a composite-keyed table and a keyless one.
fn initial_sources() -> Vec<SourceTable> {
    vec![
        table(
            "orders",
            vec![
                column(1, "id", DataType::Int64, false),
                column(2, "qty", DataType::Int64, true),
                column(3, "note", DataType::Utf8, true),
            ],
            &["id"],
        ),
        table(
            "lines",
            vec![
                column(1, "order_id", DataType::Int64, false),
                column(2, "line", DataType::Utf8, false),
                column(3, "amount", DataType::Int64, true),
            ],
            &["order_id", "line"],
        ),
        table(
            "events",
            vec![
                column(1, "kind", DataType::Utf8, true),
                column(2, "n", DataType::Int64, true),
            ],
            &[],
        ),
    ]
}

fn store_options(rng: &mut Rng) -> StoreOptions {
    StoreOptions {
        // Small memtables flush inside ingest as well as on request.
        memtable_bytes: [1 << 12, 1 << 16, 1 << 22][usize::try_from(rng.below(3)).expect("index")],
        compaction_fan_in: 2,
        background_compaction: false,
        ..StoreOptions::default()
    }
}

/// Ordinal bits of a GTID version slot for a seed. One seed in four gets
/// slots of four mutations, so its ordinary transactions run on into the
/// slots after their own and the carry is live at every crash site; the
/// rest keep the real width. Half of either have more than one count, see
/// [`identity`].
const fn slot_bits(seed: u64) -> u32 {
    if matches!(seed % 8, 2 | 4) { 2 } else { 24 }
}

/// Who committed the source's `sequence`th transaction, and which number it
/// has there. For half of the seeds one server commits them all. For the
/// rest three counts alternate at random: a server's own, far ahead, the one
/// it keeps for a tag, and another server's.
fn identity(seed: u64, sequence: u64) -> GtidIdentity {
    let origin = |sequence: u64| {
        let mixed = (sequence ^ seed.wrapping_mul(0x9E37_79B9)).wrapping_mul(0xD6E8_FEB8_6659_FD93);
        if seed & 2 == 0 { 0 } else { (mixed >> 32) % 3 }
    };
    let own = origin(sequence);
    let count = (1..=sequence).filter(|&other| origin(other) == own).count() as u64;
    let ahead = if own == 0 && seed & 2 != 0 { 700 } else { 0 };
    GtidIdentity {
        sid: if own == 2 { [0x6b; 16] } else { SID },
        tag: (own == 1).then(|| "nightly".to_owned()),
        sequence: ahead + count,
    }
}

struct Simulation {
    /// The version each transaction's first row had when it was first read.
    versions: BTreeMap<u64, u64>,
    seed: u64,
    rng: Rng,
    mode: Mode,
    directory: PathBuf,
    metadata_path: PathBuf,
    options: StoreOptions,
    maximum_bytes: usize,
    /// Row bytes of a spilled transaction held before a table's share is
    /// staged. A couple of kilobytes stages most spilled transactions in
    /// more than one piece.
    stage_bytes: usize,
    sources: Vec<SourceTable>,
    models: Vec<TableModel>,
    metadata: MetaStore,
    targets: Vec<CdcTarget>,
    blocked: BTreeSet<usize>,
    position: StreamPosition,
    durable: DurablePoint,
    pending: PendingTransaction,
    log: Vec<Transaction>,
    trace: Vec<String>,
}

impl Simulation {
    fn new(seed: u64, directory: &Path) -> Self {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mode = if rng.chance(50) {
            Mode::Gtid
        } else {
            Mode::FilePosition
        };
        let options = store_options(&mut rng);
        // A few kilobytes forces most multi-row transactions to spill.
        let maximum_bytes = if rng.chance(30) { 1 << 12 } else { 1 << 24 };
        let metadata_path = directory.join("pintail-meta.db");
        let mut metadata = MetaStore::open(&metadata_path).expect("simulation metadata");
        metadata
            .upsert_database(DATABASE, "app", b"unused", "2026-09-13T00:00:00Z")
            .expect("simulation database");
        let sources = initial_sources();
        let mut targets = Vec::new();
        let mut models = Vec::new();
        for source in &sources {
            metadata
                .upsert_snapshot_table(DATABASE, &source.name, None, None)
                .expect("simulation table");
            let store = TableStore::open(
                directory.join(&source.name),
                source.table_schema().expect("simulation schema"),
                options,
            )
            .expect("simulation store");
            // As a copy does: its shape is the table's first generation.
            crate::freeze_first_generation(&mut metadata, DATABASE, source)
                .expect("simulation first generation");
            targets.push(CdcTarget::new(source.clone(), store).expect("simulation target"));
            models.push(TableModel {
                keyed: source.key.mode != KeyMode::AppendRowId,
                rows: BTreeMap::new(),
                appended: Vec::new(),
            });
        }
        let mut position =
            StreamPosition::from_checkpoint(initial_checkpoint(mode), SourceFlavor::Mysql)
                .expect("simulation position");
        position.slot_bits = slot_bits(seed);
        Self {
            versions: BTreeMap::new(),
            seed,
            rng,
            mode,
            directory: directory.to_path_buf(),
            metadata_path,
            options,
            maximum_bytes,
            stage_bytes: if maximum_bytes == 1 << 12 {
                1 << 11
            } else {
                1 << 25
            },
            sources,
            models,
            metadata,
            targets,
            blocked: BTreeSet::new(),
            durable: DurablePoint {
                file: position.file.clone(),
                pos: position.pos,
                floor: 0,
                carry: 0,
                stored_at_resume: 0,
                place: None,
            },
            position,
            pending: PendingTransaction::default(),
            log: Vec::new(),
            trace: Vec::new(),
        }
    }

    fn fail(&self, step: usize, message: &str) -> ! {
        let mut report = format!(
            "cdc simulation seed={} mode={:?} step={step}: {message}\nlast operations:\n",
            self.seed, self.mode
        );
        for line in self.trace.iter().rev().take(16).rev() {
            let _ = writeln!(report, "  {line}");
        }
        panic!("{report}");
    }

    fn value(&mut self, data_type: DataType, nullable: bool) -> Value {
        if nullable && self.rng.chance(15) {
            return Value::Null;
        }
        match data_type {
            DataType::Utf8 => {
                let words = [
                    "",
                    "a",
                    "A",
                    "ä",
                    "mixed Case",
                    "trailing ",
                    "ß",
                    "long-text-value",
                ];
                Value::Utf8(
                    words[usize::try_from(self.rng.below(words.len() as u64)).expect("index")]
                        .to_owned(),
                )
            }
            _ => Value::Int64(i64::try_from(self.rng.below(2_000)).expect("small") - 1_000),
        }
    }

    fn key_values(&mut self, table: usize) -> Vec<Value> {
        match table {
            0 => vec![Value::Int64(
                i64::try_from(self.rng.below(48)).expect("small"),
            )],
            _ => vec![
                Value::Int64(i64::try_from(self.rng.below(6)).expect("small")),
                Value::Utf8(
                    ["a", "b", "c", "d"][usize::try_from(self.rng.below(4)).expect("index")]
                        .to_owned(),
                ),
            ],
        }
    }

    fn model_key(&self, table: usize, values: &[Value]) -> PrimaryKey {
        let source = &self.sources[table];
        let parts = source
            .key
            .columns
            .iter()
            .map(|name| {
                let index = source
                    .columns
                    .iter()
                    .position(|column| &column.name == name)
                    .expect("key column");
                match &values[index] {
                    Value::Int64(value) => KeyPart::Int64(*value),
                    Value::Utf8(value) => KeyPart::Utf8(value.clone()),
                    other => panic!("unexpected key value {other:?}"),
                }
            })
            .collect();
        PrimaryKey::new(parts).expect("model key")
    }

    /// A full row for `table` with the given key values and random payload.
    fn row(&mut self, table: usize, key: &[Value]) -> Vec<Value> {
        let columns = self.sources[table].columns.clone();
        let key_width = key.len();
        columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                if index < key_width {
                    key[index].clone()
                } else {
                    self.value(column.pintail_type, column.nullable)
                }
            })
            .collect()
    }

    fn generate_rows(&mut self) -> Change {
        let count = if self.rng.chance(5) {
            200 + self.rng.below(400)
        } else {
            1 + self.rng.below(12)
        };
        let mut ops = Vec::new();
        for _ in 0..count {
            let table = usize::try_from(self.rng.below(3)).expect("table");
            if !self.models[table].keyed {
                let after = self.row(table, &[]);
                self.models[table].appended.push(after.clone());
                ops.push(RowOp {
                    table,
                    before: None,
                    after: Some(after),
                });
                continue;
            }
            let existing = self.models[table].rows.len() as u64;
            let roll = self.rng.below(100);
            if existing == 0 || roll < 45 {
                let key = self.key_values(table);
                let row = self.row(table, &key);
                let model_key = self.model_key(table, &row);
                if self.models[table].rows.contains_key(&model_key) {
                    continue;
                }
                self.models[table].rows.insert(model_key, row.clone());
                ops.push(RowOp {
                    table,
                    before: None,
                    after: Some(row),
                });
            } else {
                let pick = usize::try_from(self.rng.below(existing)).expect("pick");
                let (model_key, before) = self.models[table]
                    .rows
                    .iter()
                    .nth(pick)
                    .map(|(key, row)| (key.clone(), row.clone()))
                    .expect("existing row");
                if roll < 75 {
                    let key_width = self.sources[table].key.columns.len();
                    let key = if self.rng.chance(25) {
                        self.key_values(table)
                    } else {
                        before[..key_width].to_vec()
                    };
                    let after = self.row(table, &key);
                    let after_key = self.model_key(table, &after);
                    if after_key != model_key && self.models[table].rows.contains_key(&after_key) {
                        continue;
                    }
                    self.models[table].rows.remove(&model_key);
                    self.models[table].rows.insert(after_key, after.clone());
                    ops.push(RowOp {
                        table,
                        before: Some(before),
                        after: Some(after),
                    });
                } else {
                    self.models[table].rows.remove(&model_key);
                    ops.push(RowOp {
                        table,
                        before: Some(before),
                        after: None,
                    });
                }
            }
        }
        Change::Rows(ops)
    }

    fn generate_add_column(&mut self) -> Option<Change> {
        let table = usize::try_from(self.rng.below(3)).expect("table");
        if self.sources[table].columns.len() >= 7 {
            return None;
        }
        let id = self.sources[table]
            .columns
            .iter()
            .map(|c| c.id)
            .max()
            .unwrap_or(0)
            + 1;
        let data_type = if self.rng.chance(50) {
            DataType::Utf8
        } else {
            DataType::Int64
        };
        self.sources[table]
            .columns
            .push(column(id, &format!("added_{id}"), data_type, true));
        self.sources[table].source_column_count += 1;
        let model = &mut self.models[table];
        for row in model.rows.values_mut().chain(model.appended.iter_mut()) {
            row.push(Value::Null);
        }
        Some(Change::AddColumn(table))
    }

    fn generate_table_default(&mut self) -> Change {
        let table = usize::try_from(self.rng.below(3)).expect("table");
        let charset = if self.rng.chance(50) {
            "latin1"
        } else {
            "utf8mb4"
        };
        Change::TableDefault(table, charset)
    }

    /// The default character set recorded for `table` has to be the one the
    /// last default change at or before `resume` set, or none before any:
    /// it is committed with the checkpoint, so a crash never leaves one the
    /// durable position has not reached.
    fn verify_table_defaults(&self, step: usize, resume: u64) {
        for (table, source) in self.sources.iter().enumerate() {
            let wanted = self
                .log
                .iter()
                .rev()
                .filter(|transaction| transaction.commit_position() <= resume)
                .find_map(|transaction| match &transaction.change {
                    Change::TableDefault(changed, charset) if *changed == table => Some(*charset),
                    _ => None,
                });
            let recorded = self
                .metadata
                .generation_mark(DATABASE, &source.name, GenerationMark::TableCharset)
                .expect("read the recorded default");
            if recorded.as_deref() != wanted {
                self.fail(
                    step,
                    &format!(
                        "{} records the default {recorded:?} at {resume}, where the source's \
                         was {wanted:?}",
                        source.name
                    ),
                );
            }
        }
    }

    fn generate_truncate(&mut self) -> Change {
        let table = usize::try_from(self.rng.below(3)).expect("table");
        self.models[table].rows.clear();
        self.models[table].appended.clear();
        Change::Truncate(table)
    }

    fn open_transaction(&mut self, transaction: &Transaction) {
        if self.mode == Mode::Gtid {
            self.position.pending_gtid = Some(identity(self.seed, transaction.sequence));
        }
        self.pending = PendingTransaction::default();
    }

    /// Applies one source transaction through the real apply path, as a
    /// batch of its own.
    fn deliver(&mut self, index: usize) -> Result<(), CdcError> {
        let mut batch = ApplyBatch::default();
        self.stage(index, &mut batch)?;
        self.flush(&mut batch)
    }

    /// Stores a batch and checkpoints it, as the stream does.
    fn flush(&mut self, batch: &mut ApplyBatch) -> Result<(), CdcError> {
        // A transaction that staged was stored the moment it was sealed.
        if batch.is_empty() {
            return Ok(());
        }
        flush_batch(
            &mut self.targets,
            &mut self.metadata,
            DATABASE,
            &self.position,
            batch,
            &mut self.durable,
            &mut PhaseTimes::default(),
        )
        .map(drop)
    }

    /// Reads one source transaction and closes it into `batch`. A schema
    /// change applies as it is read, so it only ever meets an empty batch.
    fn stage(&mut self, index: usize, batch: &mut ApplyBatch) -> Result<(), CdcError> {
        let transaction = self.log[index].clone();
        self.open_transaction(&transaction);
        let base = transaction.sequence * 100_000;
        // Above everything stored; and where a crash may have left this
        // transaction's rows stored past the checkpoint, at the version they
        // have.
        let given = self.position.version(base, 0)?;
        let first = *self.versions.entry(transaction.sequence).or_insert(given);
        if given <= self.position.floor
            || (first <= self.durable.stored_at_resume && given != first)
        {
            return Err(CdcError::Decode(format!(
                "transaction {} versions at {given}, first at {first}, above {} stored",
                transaction.sequence, self.position.floor
            )));
        }
        if !matches!(transaction.change, Change::Rows(_)) {
            // As the stream finds for every statement in the database.
            self.position.touched = true;
        }
        let statement = format!("-- simulated transaction {}", transaction.sequence);
        match &transaction.change {
            Change::Rows(ops) => {
                for (offset, op) in ops.iter().enumerate() {
                    if self.blocked.contains(&op.table) {
                        let read = crate::mutations_of(op.before.is_some(), op.after.is_some());
                        crate::pass_over(&mut self.position, &mut self.pending, read);
                        continue;
                    }
                    // A row image older than the table's current shape is
                    // narrower; the decoder aligns it by padding the columns
                    // it lacks, which is what replay after a schema change
                    // sees.
                    let width = self.targets[op.table].source.columns.len();
                    let pad = |image: &Option<Vec<Value>>| {
                        image.clone().map(|mut values| {
                            values.resize(width, Value::Null);
                            values
                        })
                    };
                    let event = base + 1 + offset as u64;
                    self.position.pos = event;
                    stage_row_change(
                        &self.targets[op.table].source,
                        op.table,
                        (pad(&op.before), pad(&op.after)),
                        &self.position,
                        event,
                        &mut self.pending,
                        self.maximum_bytes,
                    )?;
                }
            }
            Change::AddColumn(table) => {
                apply_column_change(
                    &mut self.metadata,
                    DATABASE,
                    &mut self.targets,
                    *table,
                    &mut self.blocked,
                    (&statement, &format!("simulated:{}", transaction.sequence)),
                    // The live source, as the refreshed probe would read it.
                    self.sources[*table].clone(),
                    &crate::added_fill::FillContext {
                        mysql_catalogue: true,
                        ..crate::added_fill::FillContext::default()
                    },
                )?;
            }
            Change::TableDefault(table, charset) => {
                let name = self.targets[*table].source.name.clone();
                crate::defer_table_default(
                    &self.metadata,
                    DATABASE,
                    &name,
                    &format!("ALTER TABLE {name} DEFAULT CHARACTER SET {charset}"),
                    &mut batch.settings,
                )?;
            }
            Change::Truncate(table) => {
                truncate_target(
                    &mut self.metadata,
                    DATABASE,
                    &mut self.targets[*table],
                    &statement,
                )?;
            }
        }
        self.position.pos = transaction.commit_position();
        // As the stream does: the batch is stored before a spilled
        // transaction is sealed, and again straight after one that staged.
        if self.pending.spill.is_some() {
            self.flush(batch)?;
        }
        seal_transaction(
            &mut self.position,
            &mut self.pending,
            batch,
            &mut self.targets,
            self.stage_bytes,
        )?;
        if !batch.staged.is_empty() {
            self.flush(batch)?;
        }
        Ok(())
    }

    /// Reopens everything from disk and replays the source past the durable
    /// checkpoint. Every other time one table is passed over by the replay,
    /// as one that was paused, excluded, set aside or copied again since is,
    /// and copied once the replay is done.
    fn restart(&mut self, step: usize) {
        let replay = self.reopen(step);
        let passed_over = self
            .rng
            .chance(50)
            .then(|| usize::try_from(self.rng.below(3)).expect("table"))
            // Its copy would bring the column, which this one does not.
            .filter(|table| {
                !replay.iter().any(|&index| {
                    matches!(self.log[index].change, Change::AddColumn(added) if added == *table)
                })
            });
        self.replay_passing_over(step, &replay, passed_over);
    }

    /// Reads `replay` again without the table `passed_over`, which is copied
    /// afterwards.
    fn replay_passing_over(&mut self, step: usize, replay: &[usize], passed_over: Option<usize>) {
        if let Some(table) = passed_over {
            self.trace
                .push(format!("the replay passes over table {table}"));
            self.blocked.insert(table);
        }
        for &index in replay {
            if let Err(error) = self.deliver(index) {
                self.fail(
                    step,
                    &format!(
                        "replaying transaction {} failed: {error}",
                        self.log[index].sequence
                    ),
                );
            }
        }
        if let Some(table) = passed_over {
            self.copy(table);
        }
    }

    /// Copies one table from the source as it is now, beside the stream.
    fn copy(&mut self, table: usize) {
        let model = &self.models[table];
        let rows = if model.keyed {
            model
                .rows
                .iter()
                .map(|(key, values)| StoredRow::new(key.clone(), values.clone(), 0, false))
                .collect::<Vec<_>>()
        } else {
            // Far from the versions, which are the keys of streamed rows.
            (1_u64 << 60..)
                .zip(&model.appended)
                .map(|(offset, values)| {
                    let key = PrimaryKey::new(vec![KeyPart::UInt64(offset)]).expect("append key");
                    StoredRow::new(key, values.clone(), 0, false)
                })
                .collect()
        };
        let store = &mut self.targets[table].store;
        store.reset_for_resnapshot().expect("empty for the copy");
        store.bulk_ingest_snapshot(rows).expect("copy");
        self.blocked.remove(&table);
    }

    /// Reopens everything from disk at the durable checkpoint, and returns
    /// the transactions the source holds past it.
    fn reopen(&mut self, step: usize) -> Vec<usize> {
        ARMED.with(|armed| armed.set(None));
        self.targets.clear();
        self.pending = PendingTransaction::default();
        self.metadata = MetaStore::open(&self.metadata_path).expect("reopen metadata");
        for source in initial_sources() {
            let directory = self.directory.join(&source.name);
            match CdcTarget::open_tracked(
                &self.metadata_path,
                DATABASE,
                source,
                directory,
                self.options,
            ) {
                Ok(target) => self.targets.push(target),
                Err(error) => {
                    self.fail(step, &format!("reopening a tracked table failed: {error}"))
                }
            }
        }
        let resync = self
            .metadata
            .tables_needing_resync(DATABASE)
            .expect("resync set");
        self.blocked = self
            .targets
            .iter()
            .enumerate()
            .filter(|(_, target)| resync.contains(&target.source.name))
            .map(|(index, _)| index)
            .collect();
        let checkpoint = self
            .metadata
            .snapshot_checkpoint(DATABASE)
            .expect("read checkpoint")
            .unwrap_or_else(|| initial_checkpoint(self.mode));
        let resume = checkpoint.binlog_pos.unwrap_or(0);
        self.position = StreamPosition::from_checkpoint(checkpoint, SourceFlavor::Mysql)
            .expect("resume position");
        let stored_at_resume = stored_version_floor(&self.targets);
        self.position.floor =
            resume_floor(&self.metadata, DATABASE, &self.position, stored_at_resume)
                .expect("resume floor");
        self.position.slot_bits = slot_bits(self.seed);
        self.position.carry = self
            .metadata
            .cdc_version_carry(DATABASE)
            .expect("resume carry");
        self.position.without_effect =
            crate::lineage::without_effect(&self.metadata, DATABASE).expect("without effect");
        let recorded = self
            .metadata
            .source_mark(SourceMark::VersionFloor, DATABASE)
            .expect("recorded floor");
        if let Some(reason) =
            super::rows_past_the_position(&self.position, stored_at_resume, recorded.as_deref())
        {
            self.fail(step, &reason);
        }
        self.durable = DurablePoint {
            file: self.position.file.clone(),
            pos: self.position.pos,
            floor: self.position.floor,
            carry: self.position.carry,
            stored_at_resume,
            place: None,
        };
        self.verify_table_defaults(step, resume);
        let replay = (0..self.log.len())
            .filter(|&index| self.log[index].commit_position() > resume)
            .collect::<Vec<_>>();
        self.trace.push(format!(
            "restart: replay {} transactions past {resume}",
            replay.len()
        ));
        replay
    }

    fn verify(&self, step: usize) {
        for index in 0..self.models.len() {
            self.verify_table(step, index);
        }
        if self.mode == Mode::Gtid
            && let Some(last) = self.log.last()
            && let Some(checkpoint) = self
                .metadata
                .snapshot_checkpoint(DATABASE)
                .expect("checkpoint")
        {
            let text = checkpoint.gtid_set.unwrap_or_default();
            let set = MysqlGtidSet::parse(&text).expect("the stored set");
            let named = (1..=last.sequence).all(|sequence| {
                let gtid = identity(self.seed, sequence);
                set.contains(gtid.sid, gtid.tag.as_deref(), gtid.sequence)
            });
            if !named || set.len() != last.sequence {
                self.fail(
                    step,
                    &format!(
                        "checkpoint GTID set {text} is not the {} transactions committed",
                        last.sequence
                    ),
                );
            }
        }
    }

    fn verify_table(&self, step: usize, index: usize) {
        let model = &self.models[index];
        {
            if self.blocked.contains(&index) {
                self.fail(
                    step,
                    &format!("{} was quarantined", self.sources[index].name),
                );
            }
            let target = &self.targets[index];
            let names = target
                .store
                .schema()
                .columns()
                .iter()
                .map(|c| c.name().to_owned())
                .collect::<Vec<_>>();
            let expected_names = self.sources[index]
                .columns
                .iter()
                .map(|c| c.name.clone())
                .collect::<Vec<_>>();
            if names != expected_names {
                self.fail(
                    step,
                    &format!(
                        "{} columns {names:?}, source has {expected_names:?}",
                        target.source.name
                    ),
                );
            }
            let rows = match target.store.snapshot().scan() {
                Ok(rows) => rows,
                Err(error) => self.fail(
                    step,
                    &format!("scan of {} failed: {error}", target.source.name),
                ),
            };
            if model.keyed {
                let actual = rows
                    .iter()
                    .map(|row| (row.key().clone(), row.values().to_vec()))
                    .collect::<BTreeMap<_, _>>();
                if actual != model.rows {
                    let missing = model
                        .rows
                        .iter()
                        .find(|(key, row)| actual.get(*key) != Some(row));
                    let extra = actual
                        .iter()
                        .find(|(key, row)| model.rows.get(*key) != Some(row));
                    self.fail(
                        step,
                        &format!(
                            "{} holds {} rows, source {}; first source row not matched {missing:?}; first stored row not in source {extra:?}",
                            target.source.name,
                            actual.len(),
                            model.rows.len()
                        ),
                    );
                }
            } else {
                let mut actual = rows
                    .iter()
                    .map(|row| format!("{:?}", row.values()))
                    .collect::<Vec<_>>();
                let mut expected = model
                    .appended
                    .iter()
                    .map(|row| format!("{row:?}"))
                    .collect::<Vec<_>>();
                actual.sort();
                expected.sort();
                if actual != expected {
                    self.fail(
                        step,
                        &format!(
                            "{} holds {} appended rows, source {}",
                            target.source.name,
                            actual.len(),
                            expected.len()
                        ),
                    );
                }
            }
        }
    }

    fn run(&mut self, steps: usize) {
        for step in 0..steps {
            let roll = self.rng.below(100);
            let crash = roll >= 92;
            if (60..72).contains(&roll) || roll >= 96 {
                self.burst(step, crash);
                self.verify(step);
                continue;
            }
            let change = match self.rng.below(100) {
                _ if (72..92).contains(&roll) => None,
                0..=5 => self.generate_add_column(),
                6..=8 => Some(self.generate_truncate()),
                9..=11 => Some(self.generate_table_default()),
                _ => Some(self.generate_rows()),
            };
            if let Some(change) = change {
                self.transaction(step, change, crash);
            } else {
                self.maintenance(step);
            }
            self.verify(step);
        }
    }

    /// Commits one source transaction, optionally dying at a recovery point.
    fn transaction(&mut self, step: usize, change: Change, crash: bool) {
        let sequence = self.log.len() as u64 + 1;
        self.log.push(Transaction { sequence, change });
        let site = crash.then(|| {
            RECOVERY_POINTS
                [usize::try_from(self.rng.below(RECOVERY_POINTS.len() as u64)).expect("site")]
        });
        ARMED.with(|armed| armed.set(site));
        let description = describe(&self.log[self.log.len() - 1]);
        self.trace.push(format!(
            "{description}{}",
            site.map(|s| format!(" crash@{s}")).unwrap_or_default()
        ));
        match self.deliver(self.log.len() - 1) {
            Ok(()) => {
                ARMED.with(|armed| armed.set(None));
                if site.is_some() {
                    self.restart(step);
                }
            }
            Err(error) if error.to_string().contains(CRASH_MARKER) => self.restart(step),
            Err(error) => self.fail(step, &format!("apply failed: {error}")),
        }
    }

    /// Commits several source transactions as one batch - one WAL record per
    /// table, one checkpoint for all of them - optionally dying at a
    /// recovery point inside the flush.
    fn burst(&mut self, step: usize, crash: bool) {
        let first = self.log.len();
        for _ in 0..2 + self.rng.below(5) {
            let change = self.generate_rows();
            let sequence = self.log.len() as u64 + 1;
            self.log.push(Transaction { sequence, change });
        }
        let site = crash.then(|| {
            BATCH_RECOVERY_POINTS
                [usize::try_from(self.rng.below(BATCH_RECOVERY_POINTS.len() as u64)).expect("site")]
        });
        ARMED.with(|armed| armed.set(site));
        self.trace.push(format!(
            "batch of {}: {}{}",
            self.log.len() - first,
            self.log[first..]
                .iter()
                .map(describe)
                .collect::<Vec<_>>()
                .join("; "),
            site.map(|s| format!(" crash@{s}")).unwrap_or_default()
        ));
        let mut batch = ApplyBatch::default();
        let outcome = (first..self.log.len())
            .try_for_each(|index| self.stage(index, &mut batch))
            .and_then(|()| self.flush(&mut batch));
        match outcome {
            Ok(()) => {
                ARMED.with(|armed| armed.set(None));
                if site.is_some() {
                    self.restart(step);
                }
            }
            Err(error) if error.to_string().contains(CRASH_MARKER) => self.restart(step),
            Err(error) => self.fail(step, &format!("batched apply failed: {error}")),
        }
    }

    /// Flushes, compacts or reclaims one table, or restarts everything.
    fn maintenance(&mut self, step: usize) {
        let table = usize::try_from(self.rng.below(3)).expect("table");
        let action = self.rng.below(4);
        self.trace.push(format!(
            "maintenance {action} on {}",
            self.sources[table].name
        ));
        if action == 3 {
            self.restart(step);
            return;
        }
        let store = &mut self.targets[table].store;
        let outcome = match action {
            0 => store.flush().map(|_| ()),
            1 => store.compact().map(|_| ()),
            _ => store.reclaim_obsolete_segments().map(|_| ()),
        };
        if let Err(error) = outcome {
            self.fail(step, &format!("maintenance failed: {error}"));
        }
    }
}

fn initial_checkpoint(mode: Mode) -> SnapshotCheckpointRecord {
    SnapshotCheckpointRecord {
        kind: match mode {
            Mode::Gtid => "gtid",
            Mode::FilePosition => "filepos",
        }
        .to_owned(),
        gtid_set: (mode == Mode::Gtid).then(String::new),
        binlog_file: Some(BINLOG_FILE.to_owned()),
        binlog_pos: Some(4),
    }
}

fn describe(transaction: &Transaction) -> String {
    match &transaction.change {
        Change::Rows(ops) => {
            let tables = ops.iter().map(|op| op.table).collect::<BTreeSet<_>>();
            format!(
                "tx {}: {} row changes over tables {tables:?}",
                transaction.sequence,
                ops.len()
            )
        }
        Change::AddColumn(table) => {
            format!("tx {}: add column to table {table}", transaction.sequence)
        }
        Change::Truncate(table) => format!("tx {}: truncate table {table}", transaction.sequence),
        Change::TableDefault(table, charset) => format!(
            "tx {}: table {table} defaults to {charset}",
            transaction.sequence
        ),
    }
}

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(default)
}

#[test]
fn change_capture_matches_the_source_through_crashes_restarts_and_schema_changes() {
    let steps = usize::try_from(env_number("PINTAIL_CDC_SIM_STEPS", 120)).expect("steps");
    let seeds = std::env::var("PINTAIL_CDC_SIM_SEED")
        .ok()
        .and_then(|raw| raw.parse().ok())
        .map_or_else(
            || {
                let base = env_number("PINTAIL_CDC_SIM_SEED_BASE", 1);
                (base..base + env_number("PINTAIL_CDC_SIM_SEEDS", 16)).collect()
            },
            |seed| vec![seed],
        );
    for seed in seeds {
        let workspace = tempfile::tempdir().expect("simulation workspace");
        Simulation::new(seed, workspace.path()).run(steps);
    }
}

#[test]
fn a_keyless_table_refuses_updates_and_deletes_instead_of_guessing() {
    let workspace = tempfile::tempdir().expect("simulation workspace");
    let mut simulation = Simulation::new(7, workspace.path());
    let row = vec![Value::Utf8("x".to_owned()), Value::Int64(1)];
    for (before, after) in [(Some(row.clone()), None), (Some(row.clone()), Some(row))] {
        let refusal = stage_row_change(
            &simulation.targets[2].source,
            2,
            (before, after),
            &simulation.position,
            10,
            &mut simulation.pending,
            simulation.maximum_bytes,
        )
        .expect_err("keyless change");
        assert!(
            refusal.to_string().contains("requires resnapshot"),
            "{refusal}"
        );
    }
}

/// A process killed while it replays a batch an earlier process stored and
/// never checkpointed leaves those rows above the checkpoint a second time:
/// under the intent of a smaller replayed batch, or past a checkpoint the
/// replay already moved. The next restart is still a replay of the same
/// transactions, not a control plane older than its tables.
#[test]
fn a_restart_killed_while_replaying_an_unfinished_batch_replays_again() {
    const BATCH: usize = 5;
    for seed in 1..=6 {
        for (replayed, site) in [
            (0, "cdc.after_ingest"),
            (0, "cdc.before_checkpoint_commit"),
            (1, "cdc.after_ingest"),
            (1, "cdc.after_checkpoint_commit"),
            (2, "cdc.before_checkpoint_commit"),
            (BATCH - 1, "cdc.before_checkpoint_commit"),
        ] {
            let workspace = tempfile::tempdir().expect("simulation workspace");
            let mut simulation = Simulation::new(seed, workspace.path());
            let first = simulation.log.len();
            for _ in 0..BATCH {
                let change = simulation.generate_rows();
                let sequence = simulation.log.len() as u64 + 1;
                simulation.log.push(Transaction { sequence, change });
            }
            ARMED.with(|armed| armed.set(Some("cdc.before_checkpoint_commit")));
            let mut batch = ApplyBatch::default();
            let died = (first..simulation.log.len())
                .try_for_each(|index| simulation.stage(index, &mut batch))
                .and_then(|()| simulation.flush(&mut batch))
                .expect_err("the batch dies before its checkpoint");
            assert!(died.to_string().contains(CRASH_MARKER), "{died}");

            let replay = simulation.reopen(0);
            assert_eq!(replay.len(), BATCH, "seed {seed}: nothing was checkpointed");
            for &index in &replay[..replayed] {
                simulation.deliver(index).expect("replay");
            }
            ARMED.with(|armed| armed.set(Some(site)));
            let died = simulation
                .deliver(replay[replayed])
                .expect_err("the replay dies");
            assert!(
                died.to_string().contains(CRASH_MARKER),
                "seed {seed}, {replayed} replayed, {site}: {died}"
            );

            simulation.restart(0);
            simulation.verify(0);
        }
    }
}

/// A table can be paused, excluded, set aside or copied again between a kill
/// and the replay. What the replay passes over must not move the versions of
/// the transactions after it: at a lower one, the first change that is new
/// would lose to a row the killed process stored.
#[test]
fn a_replay_that_passes_a_table_over_gives_the_others_their_versions() {
    for seed in (1..=16).filter(|seed| seed % 4 != 0) {
        for passed_over in 0..3 {
            let workspace = tempfile::tempdir().expect("simulation workspace");
            let mut simulation = Simulation::new(seed, workspace.path());
            let commit = |simulation: &mut Simulation| {
                let change = simulation.generate_rows();
                let sequence = simulation.log.len() as u64 + 1;
                simulation.log.push(Transaction { sequence, change });
                simulation.log.len() - 1
            };
            for _ in 0..4 {
                let index = commit(&mut simulation);
                simulation.deliver(index).expect("before");
            }
            let batched = (0..6).map(|_| commit(&mut simulation)).collect::<Vec<_>>();
            ARMED.with(|armed| armed.set(Some("cdc.before_checkpoint_commit")));
            let mut batch = ApplyBatch::default();
            let died = batched
                .iter()
                .try_for_each(|&index| simulation.stage(index, &mut batch))
                .and_then(|()| simulation.flush(&mut batch))
                .expect_err("killed before the checkpoint");
            assert!(died.to_string().contains(CRASH_MARKER), "{died}");
            let replay = simulation.reopen(0);
            simulation.replay_passing_over(0, &replay, Some(passed_over));
            simulation.verify(0);
            for step in 1..=8 {
                let index = commit(&mut simulation);
                simulation.deliver(index).expect("after");
                simulation.verify(step);
            }
        }
    }
}

/// A child of a cascade is known to be stale from the moment its parent's
/// change can be read, not from the checkpoint after it. The entry is there
/// before the change is stored, outlives a stop at either point, and is made
/// again by the replay, for a pass that came in between.
#[test]
fn a_child_is_owed_before_its_parents_change_can_be_read() {
    for site in ["cdc.after_cascade_queue", "cdc.after_ingest"] {
        let workspace = tempfile::tempdir().expect("simulation workspace");
        let mut simulation = Simulation::new(3, workspace.path());
        let child = simulation.sources[1].name.clone();
        let change = simulation.generate_rows();
        let sequence = simulation.log.len() as u64 + 1;
        simulation.log.push(Transaction { sequence, change });
        let key = || pintail_meta::CascadeKeyRecord {
            child: child.clone(),
            parent: "parent".to_owned(),
            key_json: "[1]".to_owned(),
        };
        let mut batch = ApplyBatch::default();
        simulation.stage(0, &mut batch).expect("stage");
        batch.cascade_keys.push(key());
        let before = stored_version_floor(&simulation.targets);
        ARMED.with(|armed| armed.set(Some(site)));
        let died = simulation.flush(&mut batch).expect_err("it dies");
        assert!(died.to_string().contains(site), "{died}");
        let stored = stored_version_floor(&simulation.targets) > before;
        assert_eq!(stored, site == "cdc.after_ingest", "{site}");
        let owed = |simulation: &Simulation| {
            let pending = simulation.metadata.cascade_pending(DATABASE, &child);
            pending.expect("queue")
        };
        let first = owed(&simulation);
        assert_eq!(first.keys.len(), 1, "{site}");

        let replay = simulation.reopen(0);
        assert_eq!(replay, [0], "{site}: nothing was checkpointed");
        let mut batch = ApplyBatch::default();
        simulation.stage(0, &mut batch).expect("stage");
        batch.cascade_keys.push(key());
        simulation.flush(&mut batch).expect("replay");
        // A pass that had read the first entry leaves the second.
        simulation
            .metadata
            .consume_cascade_pending(DATABASE, &child, first.through)
            .expect("consume");
        assert_eq!(owed(&simulation).keys.len(), 1, "{site}");
    }
}
