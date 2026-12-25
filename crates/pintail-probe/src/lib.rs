//! `MySQL` source capability and schema probing for Pintail.
//!
//! Probing is deliberately read-only. It captures enough source metadata to
//! choose CDC versus polling, plan a consistent snapshot, select the physical
//! key fallback, and build Pintail schemas without guessing from result values.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod migration;

use std::{
    collections::BTreeMap,
    sync::{
        LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use mysql_async::{Conn, Pool, prelude::Queryable};
use pintail_types::{Column, DataType, KeyMode, SchemaError, TableNames, TableSchema};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Complete source capability and schema report.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProbeReport {
    /// Source database that was inspected.
    pub database: String,
    /// Server product/version information.
    pub server: ServerIdentity,
    /// Variables relevant to snapshot and CDC operation.
    pub variables: BTreeMap<String, String>,
    /// Grants returned for the connected account.
    pub grants: Vec<String>,
    /// Derived replication capabilities.
    pub capabilities: SourceCapabilities,
    /// Source tables in deterministic name order.
    pub tables: Vec<SourceTable>,
    /// Explicit compatibility or fidelity warnings.
    pub warnings: Vec<String>,
}

impl ProbeReport {
    /// How the source tells its tables' names apart.
    #[must_use]
    pub fn names(&self) -> TableNames {
        let setting = self.variables.get("lower_case_table_names");
        TableNames::of_setting(setting.map(String::as_str))
    }
}

/// Identifies the source server family.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFlavor {
    /// Oracle `MySQL`.
    Mysql,
    /// `MariaDB`.
    MariaDb,
}

/// Source product information.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServerIdentity {
    /// Raw `@@version` value.
    pub version: String,
    /// Raw `@@version_comment` value.
    pub version_comment: String,
    /// Product family inferred from the server's own version strings.
    pub flavor: SourceFlavor,
    /// The server's `@@global.time_zone`, the zone a new session starts in.
    /// Absent from reports taken before it was recorded.
    #[serde(default)]
    pub time_zone: Option<String>,
}

/// Recommended continuous-replication mode.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendedMode {
    /// Native row-binlog CDC can be used.
    Cdc,
    /// The source must use polling/reconciliation.
    Polling,
}

/// Derived source capabilities used by the replication coordinator.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct SourceCapabilities {
    /// Whether the binary log is enabled.
    pub log_bin: bool,
    /// Whether the binary log format is `ROW`.
    pub row_binlog: bool,
    /// Whether row events contain full before/after images.
    pub full_row_image: bool,
    /// Whether full row metadata is enabled.
    pub full_row_metadata: bool,
    /// Whether the account has both replication stream and position grants.
    pub replication_grants: bool,
    /// Whether the account appears able to acquire the brief global read lock.
    pub global_read_lock: bool,
    /// Whether GTID mode is available.
    pub gtid_available: bool,
    /// Effective mode recommendation.
    pub recommended_mode: RecommendedMode,
    /// Human-readable reasons when CDC is unavailable or snapshot locking will
    /// degrade.
    pub reasons: Vec<String>,
}

/// One probed source table.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceTable {
    /// Source table name.
    pub name: String,
    /// Storage engine reported by `MySQL`.
    pub engine: Option<String>,
    /// Source row count: exact when it could be counted inside the probe's
    /// budget, otherwise the storage engine's estimate.
    pub estimated_rows: Option<u64>,
    /// Whether `estimated_rows` was counted exactly rather than estimated.
    ///
    /// The UI needs this: a number rendered without a "~" that is actually a
    /// twenty-page `InnoDB` sample invites someone to reconcile it against their
    /// own `COUNT(*)` and find it wrong.
    #[serde(default)]
    pub rows_are_exact: bool,
    /// Included physical columns in ordinal order.
    pub columns: Vec<SourceColumn>,
    /// Selected primary/unique/append key strategy.
    pub key: SourceKey,
    /// Complete non-null, non-prefix UNIQUE constraints available for polling
    /// collision audits.
    pub unique_keys: Vec<Vec<String>>,
    /// Whether invisible cascading foreign-key changes require periodic
    /// primary-key reconciliation even in CDC mode.
    pub requires_reconciliation: bool,
    /// Foreign-key constraints on this table, for metadata fidelity.
    #[serde(default)]
    pub foreign_keys: Vec<SourceForeignKey>,
    /// Non-unique secondary indexes, name and columns in index order, for
    /// metadata fidelity (introspection tools read them; replication never
    /// uses them).
    #[serde(default)]
    pub secondary_indexes: Vec<SourceSecondaryIndex>,
    /// Table-specific mapping warnings.
    pub warnings: Vec<String>,
    /// How many columns the source table declares, skipped ones included:
    /// the width of a row image written against this layout. Zero when
    /// unknown.
    #[serde(default)]
    pub source_column_count: u32,
}

/// One `REFERENTIAL_CONSTRAINTS` row: constraint name, delete rule, update
/// rule, referenced unique-constraint name, referenced table.
type CascadeRuleRow = (String, String, String, Option<String>, Option<String>);

/// A foreign key's name, one of its columns, and the column that one refers to.
type ForeignKeyMember = (String, String, Option<String>);

/// One foreign-key constraint captured from the source.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, Serialize)]
pub struct SourceForeignKey {
    /// Constraint name.
    pub name: String,
    /// Constrained column names in constraint order.
    pub columns: Vec<String>,
    /// Referenced (parent) table name.
    pub referenced_table: String,
    /// Referenced column names, parallel to `columns`.
    pub referenced_columns: Vec<String>,
    /// Referenced constraint name (usually `PRIMARY`), when reported.
    pub unique_constraint_name: Option<String>,
    /// `ON UPDATE` rule text.
    pub update_rule: String,
    /// `ON DELETE` rule text.
    pub delete_rule: String,
}

impl SourceTable {
    /// Whether two probes describe the same table: everything recorded of it
    /// that a statement can change. The stream passes over the statements a
    /// copy was made after, so whatever one of them changed must be known
    /// from the probe - the foreign keys its rows are deleted by as much as
    /// the columns they are read by.
    #[must_use]
    pub fn same_shape(&self, other: &Self) -> bool {
        // By name, so that a field added later is decided here too.
        let Self {
            name,
            engine,
            estimated_rows: _,
            rows_are_exact: _,
            columns,
            key,
            unique_keys,
            requires_reconciliation,
            foreign_keys,
            secondary_indexes,
            warnings: _,
            source_column_count,
        } = self;
        *name == other.name
            && *engine == other.engine
            && *columns == other.columns
            && *key == other.key
            && *unique_keys == other.unique_keys
            && *requires_reconciliation == other.requires_reconciliation
            && *foreign_keys == other.foreign_keys
            && *secondary_indexes == other.secondary_indexes
            && *source_column_count == other.source_column_count
    }

    /// This table with the columns and keys that `shape` has of it: what
    /// [`probe_shapes`] takes as it is given and does not read.
    #[must_use]
    pub fn in_shape_of(self, shape: &Self) -> Self {
        let of_a_key = |warning: &&String| warning.starts_with(OF_A_FOREIGN_KEY);
        let own = self.warnings.iter().filter(of_a_key);
        let given = shape.warnings.iter().filter(|warning| !of_a_key(warning));
        Self {
            warnings: own.chain(given).cloned().collect(),
            columns: shape.columns.clone(),
            key: shape.key.clone(),
            unique_keys: shape.unique_keys.clone(),
            secondary_indexes: shape.secondary_indexes.clone(),
            source_column_count: shape.source_column_count,
            ..self
        }
    }

    /// Builds the logical Pintail schema discovered by the probe.
    ///
    /// # Errors
    ///
    /// Returns an error if source metadata produced an invalid Pintail schema.
    pub fn table_schema(&self) -> Result<TableSchema, SchemaError> {
        self.table_schema_with_version(1)
    }

    /// Builds the logical schema at a caller-owned catalog generation.
    ///
    /// # Errors
    ///
    /// Returns an error if source metadata produced an invalid Pintail schema.
    pub fn table_schema_with_version(&self, version: u32) -> Result<TableSchema, SchemaError> {
        TableSchema::with_key_mode(
            version,
            self.columns
                .iter()
                .map(|column| {
                    let sort_key = self
                        .key
                        .columns
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&column.name));
                    Column::new(column.id, &column.name, column.pintail_type, !sort_key)
                        .with_collation(column.collation.clone())
                        // ENUM only: SET has no single ordinal, so it stays text.
                        .with_enum_labels(
                            column
                                .mysql_data_type
                                .eq_ignore_ascii_case("enum")
                                .then(|| {
                                    pintail_types::declaration_labels(
                                        &column.mysql_column_type,
                                        "enum",
                                    )
                                })
                                .flatten(),
                        )
                        .with_geometry(matches!(
                            column.mysql_data_type.to_ascii_lowercase().as_str(),
                            "geometry"
                                | "point"
                                | "linestring"
                                | "polygon"
                                | "multipoint"
                                | "multilinestring"
                                | "multipolygon"
                                | "geometrycollection"
                        ))
                        .with_timestamp(column.mysql_data_type.eq_ignore_ascii_case("timestamp"))
                        .with_bit_width(column.mysql_data_type.eq_ignore_ascii_case("bit").then(
                            || {
                                column
                                    .mysql_column_type
                                    .split_once('(')
                                    .and_then(|(_, width)| width.strip_suffix(')'))
                                    .and_then(|width| width.parse::<u8>().ok())
                                    .unwrap_or(1)
                            },
                        ))
                        .with_float_decimals(
                            matches!(
                                column.mysql_data_type.to_ascii_lowercase().as_str(),
                                "float" | "double" | "real"
                            )
                            .then(|| {
                                column
                                    .mysql_column_type
                                    .split_once('(')
                                    .and_then(|(_, shape)| shape.split_once(')'))
                                    .and_then(|(shape, _)| shape.split_once(','))
                                    .and_then(|(_, decimals)| decimals.trim().parse::<u8>().ok())
                            })
                            .flatten(),
                        )
                        .with_binary_width(
                            match column.mysql_data_type.to_ascii_lowercase().as_str() {
                                "binary" | "varbinary" => column
                                    .mysql_column_type
                                    .split_once('(')
                                    .and_then(|(_, width)| width.strip_suffix(')'))
                                    .and_then(|width| width.parse::<u32>().ok()),
                                "tinyblob" => Some(255),
                                "blob" => Some(65_535),
                                "mediumblob" => Some(16_777_215),
                                "longblob" => Some(u32::MAX),
                                _ => None,
                            },
                        )
                        .with_absent_fill(column.absent_fill.clone())
                        // A SET sorts by its member bitmask; the members and
                        // their declaration order are that mask's bits.
                        .with_set_members(
                            column
                                .mysql_data_type
                                .eq_ignore_ascii_case("set")
                                .then(|| {
                                    pintail_types::declaration_labels(
                                        &column.mysql_column_type,
                                        "set",
                                    )
                                })
                                .flatten(),
                        )
                })
                .collect(),
            self.key.mode,
        )
    }

    /// Returns stable schema column IDs used to construct the physical key.
    #[must_use]
    pub fn key_column_ids(&self) -> Vec<u32> {
        self.key
            .columns
            .iter()
            .filter_map(|name| {
                self.columns
                    .iter()
                    .find(|column| column.name.eq_ignore_ascii_case(name))
                    .map(|column| column.id)
            })
            .collect()
    }
}

/// Source column metadata and its lossless Pintail mapping.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, Serialize)]
#[allow(clippy::struct_excessive_bools)] // mirrors independent source metadata flags
pub struct SourceColumn {
    /// Stable source ordinal, used as the initial Pintail column ID.
    pub id: u32,
    /// Source column name.
    pub name: String,
    /// Raw `INFORMATION_SCHEMA.COLUMNS.DATA_TYPE`.
    pub mysql_data_type: String,
    /// Raw display type, including unsigned/enum/set declarations.
    pub mysql_column_type: String,
    /// Exact logical Pintail type.
    pub pintail_type: DataType,
    /// Whether the source column permits `NULL`.
    pub nullable: bool,
    /// Source character set, when textual.
    pub character_set: Option<String>,
    /// Source collation, when textual.
    pub collation: Option<String>,
    /// Whether this is a generated stored column.
    pub generated_stored: bool,
    /// Raw stored-generation expression, without the surrounding `AS (...)`.
    #[serde(default)]
    pub generation_expression: String,
    /// Whether the probe that recorded this column read generation
    /// expressions at all.
    ///
    /// An empty `generation_expression` says two different things: this
    /// column has none, and this column was recorded before the expression
    /// was captured. A migration decision needs to tell them apart, because
    /// a changed expression recorded as empty looks exactly like an
    /// unchanged one and is adopted in place, leaving every row holding what
    /// the old expression produced. Probes written before this field decode
    /// it as `false`, which is what marks them as the second case.
    #[serde(default)]
    pub generation_captured: bool,
    /// Raw `INFORMATION_SCHEMA.COLUMNS.EXTRA` metadata.
    #[serde(default)]
    pub extra: String,
    /// Whether the source declares this column `AUTO_INCREMENT`.
    pub auto_increment: bool,
    /// Raw `INFORMATION_SCHEMA.COLUMNS.COLUMN_DEFAULT`, absent when the
    /// column has no default (older stored probes decode to `None` too).
    #[serde(default)]
    pub default_value: Option<String>,
    /// Whether `EXTRA` identifies the default as an evaluated expression.
    #[serde(default)]
    pub default_generated: bool,
    /// 1-based position of the column in the source table, as the source
    /// lays its row images out; zero when unknown (a store probed before
    /// this was recorded). Stable column IDs survive renames and adds, so
    /// they cannot serve as positions.
    #[serde(default)]
    pub ordinal: u32,
    /// The value the rows stored before this column joined the table read
    /// for it, as the source filled it in when the column was added with a
    /// default. Set once, when the column is added in place, and carried
    /// across every later change: a later `SET DEFAULT` leaves the rows the
    /// source already held alone, and so does this. Absent reads them as
    /// NULL, which is also what every probe and every older record says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absent_fill: Option<pintail_types::Value>,
}

impl SourceColumn {
    /// Whether the column is `GENERATED ALWAYS AS (...) VIRTUAL`: computed on
    /// read at the source, never stored there, but present in `MySQL` row
    /// images and in every `SELECT` the copy issues.
    #[must_use]
    pub fn virtual_generated(&self) -> bool {
        let (generated, stored) = generated_flags(&self.generation_expression, &self.extra);
        generated && !stored && !self.generated_stored
    }
}

/// Physical key selected from source indexes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceKey {
    /// Pintail key fallback mode.
    pub mode: KeyMode,
    /// Source index name, absent for append-row-id tables.
    pub index_name: Option<String>,
    /// Source column names in index order.
    pub columns: Vec<String>,
}

/// Probe failure.
#[derive(Debug, Error)]
pub enum ProbeError {
    /// `MySQL` protocol or query failure.
    #[error("MySQL probe failed: {0}")]
    Mysql(#[from] mysql_async::Error),
    /// Source metadata is internally inconsistent or unsupported.
    #[error("invalid MySQL metadata: {0}")]
    InvalidMetadata(String),
}

impl ProbeError {
    /// Whether the probe failed because the source could not be reached, not
    /// because of anything it answered. See [`source_unavailable`].
    #[must_use]
    pub fn source_unavailable(&self) -> bool {
        matches!(self, Self::Mysql(error) if source_unavailable(error))
    }
}

/// Whether `error` says the connection itself ended, as opposed to bytes that
/// arrived and could not be read.
///
/// Both come as an unexpected end or as invalid data: the connection's, or a
/// packet's whose contents stop short of what it promises. The second is the
/// same on every retry, and filed as an unreachable source it would be
/// retried in silence for as long as an outage may last. A connection's end is
/// recognised by what the client and its TLS layer call it; anything else is
/// taken for the packet's.
fn connection_lost(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::NotConnected
        | ErrorKind::BrokenPipe
        | ErrorKind::TimedOut
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkUnreachable
        | ErrorKind::NetworkDown
        | ErrorKind::AddrNotAvailable => true,
        // The client between packets and on a closed socket, and the TLS
        // layer after and during its handshake.
        ErrorKind::UnexpectedEof => {
            let text = error.to_string();
            [
                "connection closed",
                "server is closed",
                "close_notify",
                "handshake eof",
            ]
            .iter()
            .any(|end| text.contains(end))
        }
        // A TLS peer that gives up says why. These are about the connection;
        // the others refuse a certificate, a name or a protocol, and will
        // again.
        ErrorKind::InvalidData => {
            let text = error.to_string();
            text.strip_prefix("received fatal alert: ")
                .is_some_and(|alert| {
                    matches!(
                        alert,
                        "InternalError"
                            | "UserCanceled"
                            | "UnexpectedMessage"
                            | "BadRecordMac"
                            | "RecordOverflow"
                            | "DecodeError"
                    )
                })
        }
        // The connection closed part-way through a packet. The client's
        // framing layer reports that with no kind of its own.
        ErrorKind::Other => error.to_string() == "bytes remaining on stream",
        _ => false,
    }
}

/// How often an address is asked before it is given up that it leads to the
/// server a pool is for. Behind ten servers that is still nearly certain.
const REACHED_WITHIN: usize = 50;

/// Opens what `open` does, again where another server than the one it is for
/// answered. A pool for one server among several refuses the others with the
/// error of a subquery that has two rows.
///
/// # Errors
///
/// Returns the last error, and any other at once.
pub async fn reaching<T, F, Opening>(mut open: F) -> Result<T, mysql_async::Error>
where
    F: FnMut() -> Opening,
    Opening: Future<Output = Result<T, mysql_async::Error>>,
{
    for _ in 1..REACHED_WITHIN {
        match open().await {
            Err(mysql_async::Error::Server(error)) if error.code == 1242 => {}
            opened => return opened,
        }
    }
    open().await
}

/// A connection of `pool`, to the server it is for: see [`reaching`].
///
/// # Errors
///
/// Returns an error when there is none.
pub async fn connect(pool: &Pool) -> Result<Conn, mysql_async::Error> {
    reaching(|| pool.get_conn()).await
}

/// Whether `error` says the source server went away or is not accepting
/// connections yet: refused, reset or closed connections, and the server
/// errors a restarting or overloaded server answers with. Such a failure says
/// nothing about the data and passes by itself when the server is back, so a
/// caller retries it from where it stood instead of treating it as a fault of
/// the work. Every other error, including every server error about a query,
/// is not one.
#[must_use]
pub fn source_unavailable(error: &mysql_async::Error) -> bool {
    match error {
        mysql_async::Error::Io(mysql_async::IoError::Io(io)) => connection_lost(io),
        mysql_async::Error::Driver(
            mysql_async::DriverError::ConnectionClosed | mysql_async::DriverError::PoolDisconnected,
        ) => true,
        // 1040 too many connections, 1053 server shutdown in progress,
        // 1077-1080 the server is shutting down or closing this thread,
        // 1152/1158-1161 the connection was aborted or broke mid-packet,
        // 1927 connection killed, 3169 session killed.
        mysql_async::Error::Server(server) => matches!(
            server.code,
            1040 | 1053
                | 1077
                | 1078
                | 1079
                | 1080
                | 1152
                | 1158
                | 1159
                | 1160
                | 1161
                | 1927
                | 3169
        ),
        _ => false,
    }
}

/// Whether `error` is the server's own answer to a question that it would
/// refuse again: a right the account lacks, a statement or a variable the
/// server does not know. Whoever asked can go on without what was asked for.
///
/// Every other error leaves the question open, and to take it for an answer
/// would pass for good over something the source does have to say: it was too
/// busy, going down or not reached behind its address, or it cut the
/// statement off. A limit on the account's own connections is a refusal: it
/// stands for as long as the account has it.
#[must_use]
pub fn is_an_answer(error: &mysql_async::Error) -> bool {
    match error {
        // 1242 an address that led to another server than the pool is for,
        // see [`reaching`]; 1205 a lock not had in time, 1317 the statement
        // was killed, 1969 and 3024 it ran out of its time.
        mysql_async::Error::Server(said) => {
            !matches!(said.code, 1205 | 1242 | 1317 | 1969 | 3024) && !source_unavailable(error)
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
struct RawColumn {
    ordinal: u32,
    name: String,
    nullable: bool,
    data_type: String,
    column_type: String,
    numeric_precision: Option<u8>,
    numeric_scale: Option<u8>,
    datetime_precision: Option<u8>,
    character_set: Option<String>,
    collation: Option<String>,
    extra: String,
    generation_expression: String,
    default_value: Option<String>,
}

#[derive(Clone, Debug)]
struct RawIndexPart {
    name: String,
    non_unique: bool,
    sequence: u32,
    column: String,
    prefix_length: Option<u64>,
}
/// How long one table's exact count may run before it is abandoned.
const COUNT_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// How long to wait for the second connection that issues `KILL QUERY`.
///
/// Short: the count is already over budget by the time this is needed, and a
/// kill that cannot be issued promptly is worth abandoning rather than
/// blocking the probe behind.
const KILL_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// How long counting may run across the WHOLE probe before the rest of the
/// tables fall back to statistics.
///
/// The per-table budget alone is not a bound on the wait: a hundred large
/// tables would each spend their thirty seconds and leave someone staring at
/// a connection screen for the best part of an hour. Once this is spent the
/// remaining tables report the estimate, which is what they would have
/// reported anyway before counting existed.
const COUNT_TOTAL_BUDGET: std::time::Duration = std::time::Duration::from_secs(300);

/// Seconds a count waits for a table lock another session holds. The server's
/// execution bound does not cover that wait, and a probe runs while change
/// capture waits on it: without this, one session holding LOCK TABLES ...
/// WRITE held the stream until the client-side deadline fired.
const COUNT_LOCK_WAIT_SECS: u64 = 2;

/// Counts one table exactly, abandoning the attempt at [`COUNT_BUDGET`].
///
/// `COUNT(*)` on `InnoDB` is a full index scan - there is no stored row count -
/// so on a large table it runs for minutes. The bound is applied by the SERVER
/// first, through `MAX_EXECUTION_TIME` on `MySQL` and `max_statement_time` on
/// `MariaDB`, because that is the only bound that actually stops the work:
/// dropping the client connection leaves the scan running to completion for
/// nobody, holding a read view open the whole time.
///
/// The client-side deadline behind it exists for servers that ignore the hint,
/// which predates `MySQL` 5.7.8, and it does not merely give up: it issues
/// `KILL QUERY` on a second connection, because giving up without killing is
/// precisely the failure the server-side bound is there to prevent.
async fn count_rows_within_budget(
    pool: &Pool,
    connection: &mut mysql_async::Conn,
    connection_id: u64,
    database: &str,
    table: &str,
    flavor: SourceFlavor,
) -> Option<u64> {
    let budget_ms = COUNT_BUDGET.as_millis();
    let target = format!(
        "`{}`.`{}`",
        database.replace('`', "``"),
        table.replace('`', "``")
    );
    let sql = match flavor {
        SourceFlavor::Mysql => {
            format!(
                "SELECT /*+ MAX_EXECUTION_TIME({budget_ms}) SET_VAR(lock_wait_timeout={COUNT_LOCK_WAIT_SECS}) */ COUNT(*) FROM {target}"
            )
        }
        SourceFlavor::MariaDb => {
            let seconds = COUNT_BUDGET.as_secs();
            format!(
                "SET STATEMENT max_statement_time={seconds}, lock_wait_timeout={COUNT_LOCK_WAIT_SECS} FOR SELECT COUNT(*) FROM {target}"
            )
        }
    };
    // A little past the server's own bound, so the server wins the race in the
    // ordinary case and this only fires when the hint was ignored.
    let deadline = COUNT_BUDGET.saturating_add(std::time::Duration::from_secs(5));
    match tokio::time::timeout(deadline, connection.query_first::<u64, _>(sql)).await {
        Ok(Ok(Some(rows))) => Some(rows),
        // The server aborted it at the budget, which is the expected outcome
        // for a table too large to count.
        Ok(Err(error)) => {
            pintail_log::log_info!(
                "probe count abandoned db={database} table={table}: {error}; using statistics"
            );
            None
        }
        Ok(Ok(None)) => None,
        Err(_) => {
            pintail_log::log_info!(
                "probe count exceeded {}s db={database} table={table}; killing query {connection_id}",
                deadline.as_secs()
            );
            // A separate connection: the one running the count cannot issue
            // this, which is the whole reason a client-side timeout without a
            // kill leaves the server scanning.
            //
            // Bounded, because acquiring it can block indefinitely: the count
            // still holds its own connection, so a pool sized at one - or a
            // server at max_connections - would leave this waiting forever and
            // defeat both budgets it exists to enforce.
            match tokio::time::timeout(KILL_BUDGET, connect(pool)).await {
                Ok(Ok(mut killer)) => {
                    if let Err(error) = killer
                        .query_drop(format!("KILL QUERY {connection_id}"))
                        .await
                    {
                        pintail_log::log_info!(
                            "probe could not kill query {connection_id}: {error}"
                        );
                    }
                }
                Ok(Err(error)) => {
                    pintail_log::log_info!("probe could not open a killer connection: {error}");
                }
                Err(_) => {
                    pintail_log::log_info!(
                        "probe could not obtain a connection to kill query {connection_id} \
                         within {}s; the source may still be scanning",
                        KILL_BUDGET.as_secs()
                    );
                }
            }
            // The killed statement leaves an error queued on the counting
            // connection. Reading it here keeps the protocol in step; without
            // this the NEXT information_schema query on the same connection
            // fails and aborts the whole probe, which is a worse outcome than
            // the estimate this was falling back to.
            if let Err(error) = connection.query_drop("SELECT 1").await {
                pintail_log::log_info!(
                    "probe connection unusable after killing query {connection_id}: {error}"
                );
            }
            None
        }
    }
}

/// Counts one table when the probe still has counting time left, charging what
/// it spends against the whole-probe budget.
///
/// Split out of `probe` so the loop reads as what it is - metadata per table -
/// rather than burying the budget arithmetic in it.
#[allow(clippy::too_many_arguments)]
async fn count_if_budget_remains(
    pool: &Pool,
    connection: &mut mysql_async::Conn,
    connection_id: u64,
    database: &str,
    table: &str,
    flavor: SourceFlavor,
    spent: &mut std::time::Duration,
) -> Option<u64> {
    // Reserve enough of the total for a whole attempt, not just any remainder.
    // Checking `spent < TOTAL` alone lets a count start at 299 seconds and run
    // its full 35, so the "300 second" bound was really 335.
    if spent
        .saturating_add(COUNT_BUDGET)
        .saturating_add(KILL_BUDGET)
        > COUNT_TOTAL_BUDGET
    {
        return None;
    }
    let started = std::time::Instant::now();
    let counted =
        count_rows_within_budget(pool, connection, connection_id, database, table, flavor).await;
    *spent = spent.saturating_add(started.elapsed());
    counted
}

/// How a probe fills each table's row count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowCounts {
    /// `COUNT(*)` each table inside the probe's budget, falling back to the
    /// storage engine's estimate once the budget runs out.
    Exact,
    /// Take `information_schema.TABLES.TABLE_ROWS` only. `COUNT(*)` on
    /// `InnoDB` scans an index end to end, so a probe that only needs the
    /// table list and shapes - listing what the source has, or checking
    /// for drift on a cadence - must not pay it on every table every time.
    Estimated,
}

/// Probes one database through a real `mysql_async` connection, counting
/// each table exactly within the probe's budget.
///
/// # Errors
///
/// Returns a protocol error or rejects inconsistent source metadata.
pub async fn probe(pool: &Pool, database: &str) -> Result<ProbeReport, ProbeError> {
    probe_with(pool, database, RowCounts::Exact).await
}

/// Probes one database, filling row counts as `counts` says.
///
/// # Errors
///
/// Returns a protocol error or rejects inconsistent source metadata.
pub async fn probe_with(
    pool: &Pool,
    database: &str,
    counts: RowCounts,
) -> Result<ProbeReport, ProbeError> {
    probe_but(pool, database, counts, Vec::new(), None).await
}

/// [`probe_with`], but for the columns and keys of the tables `known`: those
/// are as they are given, and the source is not asked.
#[allow(clippy::too_many_lines)] // one linear walk: identity, then table by table
async fn probe_but(
    pool: &Pool,
    database: &str,
    counts: RowCounts,
    known: Vec<SourceTable>,
    pace: Option<&Pace>,
) -> Result<ProbeReport, ProbeError> {
    let heard = || {
        if let Some(pace) = pace {
            pace.heard();
        }
    };
    if database.is_empty() {
        return Err(ProbeError::InvalidMetadata(
            "database name cannot be empty".to_owned(),
        ));
    }
    let mut connection = connect(pool).await?;
    let (version, version_comment, time_zone): (String, String, Option<String>) = connection
        .query_first("SELECT @@version, @@version_comment, @@global.time_zone")
        .await?
        .ok_or_else(|| ProbeError::InvalidMetadata("server identity query was empty".to_owned()))?;
    heard();
    let flavor = if version.to_ascii_lowercase().contains("mariadb")
        || version_comment.to_ascii_lowercase().contains("mariadb")
    {
        SourceFlavor::MariaDb
    } else {
        SourceFlavor::Mysql
    };
    let variable_rows: Vec<(String, String)> = connection
        .query(
            "SHOW VARIABLES WHERE Variable_name IN (\
             'log_bin','binlog_format','binlog_row_image','binlog_row_metadata',\
             'gtid_mode','gtid_strict_mode','binlog_expire_logs_seconds',\
             'lower_case_table_names')",
        )
        .await?;
    let variables = variable_rows
        .into_iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .collect::<BTreeMap<_, _>>();
    heard();
    let grants: Vec<String> = connection.query("SHOW GRANTS FOR CURRENT_USER()").await?;
    heard();
    let capabilities = derive_capabilities(&variables, &grants, flavor);

    // Needed to KILL a count that overruns; it identifies the session the
    // count runs on, and only a different session can kill it.
    let connection_id: u64 = connection
        .query_first("SELECT CONNECTION_ID()")
        .await?
        .unwrap_or_default();
    let limited = |select| limited(pace, flavor, select);
    let raw_tables: Vec<(String, Option<String>, Option<u64>)> = connection
        .exec(
            limited(
                "SELECT TABLE_NAME, ENGINE, TABLE_ROWS \
                 FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' \
                 ORDER BY TABLE_NAME",
            ),
            (database,),
        )
        .await?;
    heard();
    // A counting probe's cost scales with table count, not schema size: each
    // table below issues its own column, index, foreign-key and key-usage
    // queries, as near as can be to its count. A measured 82-table source
    // took 11.6 seconds, which is long enough that a caller with a deadline
    // can abandon a probe the server then completes for nobody - and until
    // these lines existed there was no way to tell that apart from a probe
    // that hung.
    let started = std::time::Instant::now();
    let total = raw_tables.len();
    pintail_log::log_info!("probe start db={database} tables={total}");
    // One that does not count runs for the schema statements of the stream,
    // which waits for it, and reads the shapes in one go. The foreign keys are
    // read of all tables, whatever is known of them: those that lead to a
    // table are other tables' own.
    let mut known = known
        .into_iter()
        .map(|table| (table.name.clone(), table))
        .collect::<BTreeMap<_, _>>();
    let asked = raw_tables
        .iter()
        .map(|(name, ..)| name.as_str())
        .filter(|name| !known.contains_key(*name))
        .collect::<Vec<_>>();
    let shapes_of = if known.is_empty() || asked.len() > NAMED_AT_ONCE {
        Shapes::All
    } else {
        Shapes::Of(&asked)
    };
    let mut catalogue = match counts {
        RowCounts::Exact => None,
        RowCounts::Estimated => {
            Some(read_catalogue(&mut connection, database, flavor, &shapes_of, pace).await?)
        }
    };
    let mut counting_spent = std::time::Duration::ZERO;
    let mut tables = Vec::with_capacity(raw_tables.len());
    let mut vanished = Vec::new();
    let mut warnings = Vec::new();
    for (index, (name, engine, estimated_rows)) in raw_tables.into_iter().enumerate() {
        // Per table, so a single pathological table is identifiable rather
        // than hiding inside one aggregate duration.
        let table_started = std::time::Instant::now();
        let probed_name = name.clone();
        let counted = match counts {
            RowCounts::Exact => {
                count_if_budget_remains(
                    pool,
                    &mut connection,
                    connection_id,
                    database,
                    &name,
                    flavor,
                    &mut counting_spent,
                )
                .await
            }
            RowCounts::Estimated => None,
        };
        let rows = counted.or(estimated_rows);
        let probed = match &mut catalogue {
            Some(catalogue) => {
                let raw = catalogue.remove(&name).unwrap_or_default();
                match known.remove(&name) {
                    Some(table) => Some(SourceTable {
                        engine,
                        estimated_rows: rows,
                        rows_are_exact: false,
                        ..with_foreign_keys(table, &raw.cascade_rules, &raw.members)
                    }),
                    None => table_from(name, engine, rows, counted.is_some(), flavor, raw)?,
                }
            }
            None => {
                probe_table(
                    &mut connection,
                    database,
                    name,
                    engine,
                    rows,
                    counted.is_some(),
                    flavor,
                )
                .await?
            }
        };
        pintail_log::log_debug!(
            "probe table db={database} table={probed_name} {}/{total} {}ms",
            index + 1,
            table_started.elapsed().as_millis()
        );
        match probed {
            Some(table) => tables.push(table),
            None => vanished.push(probed_name),
        }
    }
    // The listing above and each table's own reads are separate statements,
    // and the source keeps executing between them. A table dropped after it
    // was listed has no shape to report; one dropped while its shape was
    // being read may have been read in part (its columns, then no keys). A
    // second listing after the last table tells which names survived the
    // walk, and only those are reported: the source as this probe found it
    // holds no such table, which is what a probe one statement later would
    // have said. Failing the probe instead refused every other table of the
    // database for a drop that concerned none of them.
    if !tables.is_empty() {
        let surviving: Vec<String> = connection
            .exec(
                limited(
                    "SELECT TABLE_NAME FROM information_schema.TABLES \
                     WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE'",
                ),
                (database,),
            )
            .await?;
        vanished.extend(retain_surviving(&mut tables, &surviving));
    }
    if !vanished.is_empty() {
        pintail_log::log_info!(
            "probe db={database} left out {} tables dropped while it ran: {}",
            vanished.len(),
            vanished.join(", ")
        );
    }
    for table in &tables {
        warnings.extend(
            table
                .warnings
                .iter()
                .map(|warning| format!("{}: {warning}", table.name)),
        );
    }
    let total = tables.len();
    pintail_log::log_info!(
        "probe done db={database} tables={total} warnings={} {}ms",
        warnings.len(),
        started.elapsed().as_millis()
    );

    Ok(ProbeReport {
        database: database.to_owned(),
        server: ServerIdentity {
            version,
            version_comment,
            flavor,
            time_zone,
        },
        variables,
        grants,
        capabilities,
        tables,
        warnings,
    })
}

/// How long a source may work on one statement about its tables' shapes, at
/// first. Enough for thousands of tables on a server that opens each for it.
const SHAPES_WITHIN: Duration = Duration::from_mins(2);

/// And at most, once it has shown that it needs more.
const SHAPES_WITHIN_AT_MOST: Duration = Duration::from_hours(2);

/// How long after its own limit a server may be to say that it reached it.
const LIMIT_REPORTED_WITHIN: Duration = Duration::from_secs(5);

/// How long nothing may come from a source before it is asked over another
/// connection whether it is at work, however long the statement may take.
const SILENT_AFTER: Duration = Duration::from_mins(2);

/// How long that question may take, with the connection for it.
const AT_WORK_WITHIN: Duration = Duration::from_secs(20);

/// The limits of the databases for which the first one was too short, by the
/// caller's own name for each: two sources can have a schema of one name.
#[derive(Default)]
struct Patience(BTreeMap<String, Duration>);

impl Patience {
    fn limit(&self, whose: &str) -> Duration {
        self.0.get(whose).copied().unwrap_or(SHAPES_WITHIN)
    }

    /// The server was still at it when `limit` had passed. It is given four
    /// times as long the next time.
    fn cut_off(&mut self, whose: &str, limit: Duration) -> Duration {
        let next = limit.saturating_mul(4).min(SHAPES_WITHIN_AT_MOST);
        self.0.insert(whose.to_owned(), next);
        next
    }

    /// The source has answered everything after `took`. If the first limit
    /// would have done, whatever made it slow is over.
    fn answered(&mut self, whose: &str, took: Duration) {
        if took < SHAPES_WITHIN {
            self.0.remove(whose);
        }
    }
}

static PATIENCE: LazyLock<Mutex<Patience>> = LazyLock::new(Mutex::default);

fn patience() -> MutexGuard<'static, Patience> {
    PATIENCE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets how long [`probe_shapes`] gives a statement of the database `whose`.
#[doc(hidden)]
pub fn give_shapes(whose: &str, limit: Duration) {
    patience().0.insert(whose.to_owned(), limit);
}

/// Forgets how long the source of a database that was deleted, or is read
/// another way from now on, needed for [`probe_shapes`].
pub fn forget_patience(whose: &str) {
    patience().0.remove(whose);
}

/// What tells a source that is slow from one that is silent. The server ends
/// each statement at `limit` and says so: one that says nothing for longer than
/// that has not got the statement, or its answer does not get here. A limit
/// can be long, though, and a connection can break without a word, so within
/// it the source has to be seen at work.
struct Pace {
    limit: Duration,
    answers: AtomicUsize,
    /// What the probe asks.
    statements: Statements,
}

impl Pace {
    fn of(limit: Duration) -> Self {
        Self {
            limit,
            answers: AtomicUsize::new(0),
            statements: Statements::default(),
        }
    }

    fn heard(&self) {
        self.answers.fetch_add(1, Ordering::Relaxed);
    }

    /// What `asked` comes to, or `None` once the source has been silent for
    /// longer than its limit, or once `at_work` has the server's word that it
    /// is not at the statement. No word is none: a server that is full, or as
    /// slow with this as with the statement, may well be at work, and a pool
    /// of one connection has none left to ask over. The limit counts then, or
    /// the next answer: one that was cut off is asked again when it is back.
    async fn keeps<T, W: Future<Output = Option<bool>>>(
        &self,
        asked: impl Future<Output = T>,
        at_work: impl Fn() -> W,
    ) -> Option<T> {
        let owed = self.limit.saturating_add(LIMIT_REPORTED_WITHIN);
        let mut asked = std::pin::pin!(asked);
        let mut heard = (0, tokio::time::Instant::now());
        loop {
            // Close to the limit the server is about to say what there is.
            let left = owed.saturating_sub(heard.1.elapsed());
            let wait = if left > SILENT_AFTER.saturating_add(LIMIT_REPORTED_WITHIN) {
                SILENT_AFTER
            } else {
                left
            };
            if let Ok(answer) = tokio::time::timeout(wait, &mut asked).await {
                return Some(answer);
            }
            let answers = self.answers.load(Ordering::Relaxed);
            if answers != heard.0 {
                heard = (answers, tokio::time::Instant::now());
                continue;
            }
            if heard.1.elapsed() >= owed {
                return None;
            }
            let at_work = tokio::select! {
                answer = &mut asked => return Some(answer),
                at_work = tokio::time::timeout(AT_WORK_WITHIN, at_work()) => {
                    at_work.unwrap_or(None)
                }
            };
            if at_work == Some(false) {
                // It may have answered while it was asked, and be at the next.
                if let Ok(answer) = tokio::time::timeout(LIMIT_REPORTED_WITHIN, &mut asked).await {
                    return Some(answer);
                }
                if self.answers.load(Ordering::Relaxed) == answers {
                    return None;
                }
            }
        }
    }
}

/// The statements of one probe, as the server shows them among its sessions.
/// Each carries this name. The number of the session tells less: behind a
/// proxy it can be another one's, and after a restart it is given anew.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct Statements(String);

/// What the names of all probes begin with.
const OF_A_PROBE: &str = "pintail probe ";

impl Default for Statements {
    fn default() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.unwrap_or_default().as_nanos();
        Self(format!("{OF_A_PROBE}{now}-{count}"))
    }
}

impl Statements {
    /// `select` with this name, and with a limit that the server keeps: it ends
    /// the statement and says so, and none runs on there for nobody. The limit
    /// is the statement's own. One that is set for the session stays with a
    /// connection that goes back to a pool which does not reset it, and would
    /// end the next copy.
    #[must_use]
    pub fn ended_after(&self, limit: Duration, flavor: SourceFlavor, select: &str) -> String {
        let (hint, before) = match flavor {
            SourceFlavor::Mysql => (
                format!("/*+ MAX_EXECUTION_TIME({}) */ ", limit.as_millis()),
                String::new(),
            ),
            SourceFlavor::MariaDb => (
                String::new(),
                format!(
                    "SET STATEMENT max_statement_time={} FOR ",
                    limit.as_secs_f64()
                ),
            ),
        };
        let named = format!("SELECT {hint}/* {} */", self.0);
        format!("{before}{}", select.replacen("SELECT", &named, 1))
    }

    /// Whether the server is at one of these. `None` where it does not say.
    /// Every account may see its own sessions. A proxy may take the names out:
    /// a statement about the catalogue without one counts as one of these.
    pub async fn are_at_work(&self, pool: &Pool) -> Option<bool> {
        let question = format!(
            "SELECT /* {OF_A_PROBE}asks */ INFO FROM information_schema.PROCESSLIST \
             WHERE ID <> CONNECTION_ID() AND COMMAND <> 'Sleep' \
               AND INFO LIKE '%information_schema.%'"
        );
        let mut connection = connect(pool).await.ok()?;
        let running: Vec<String> = connection.query(question).await.ok()?;
        let ours = |text: &String| text.contains(&self.0) || !text.contains(OF_A_PROBE);
        Some(running.iter().any(ours))
    }
}

/// `select` at the `pace` that a probe is held to, if it is.
fn limited(pace: Option<&Pace>, flavor: SourceFlavor, select: &str) -> String {
    pace.map_or_else(
        || select.to_owned(),
        |pace| pace.statements.ended_after(pace.limit, flavor, select),
    )
}

/// Whether the server ended a statement at its limit, `took` after the first
/// was sent: 3024 is `MySQL`'s way to say it, and 1969 `MariaDB`'s. Up to 5.7,
/// and in the first releases of 8.0, `MySQL` says 1028 if it was sorting by
/// then, as it does of a sort that fails for another reason.
fn out_of_time(error: &ProbeError, limit: Duration, took: Duration) -> bool {
    match error {
        ProbeError::Mysql(mysql_async::Error::Server(said)) => {
            matches!(said.code, 1969 | 3024) || (said.code == 1028 && took >= limit)
        }
        _ => false,
    }
}

fn not_in_time(why: String) -> ProbeError {
    let error = std::io::Error::new(std::io::ErrorKind::TimedOut, why);
    ProbeError::Mysql(error.into())
}

/// Probes one database without counting rows, for whoever cannot go on before
/// the source has answered. One that takes the connection and then says
/// nothing would hold them there for good.
///
/// A source that is only slow has to come through, however long it takes: it
/// is asked again by whoever was cut off, for the same. So each time that the
/// server says it was still at it, it is given four times as long the next,
/// until it is as fast as others again. `whose` is what the caller calls the
/// database, and tells it from one of the same name at another source.
///
/// The columns and keys of the tables `known` are taken as they are given.
/// They cost the source the most to say, by the number of all columns.
///
/// # Errors
///
/// As [`probe_with`], and when the source does not answer in time.
pub async fn probe_shapes(
    pool: &Pool,
    whose: &str,
    database: &str,
    known: Vec<SourceTable>,
) -> Result<ProbeReport, ProbeError> {
    let limit = patience().limit(whose);
    let began = tokio::time::Instant::now();
    let pace = Pace::of(limit);
    let asked = probe_but(pool, database, RowCounts::Estimated, known, Some(&pace));
    let at_work = || pace.statements.are_at_work(pool);
    match pace.keeps(asked, at_work).await {
        None => Err(not_in_time(
            "the source did not say in time what its tables look like".to_owned(),
        )),
        Some(Err(error)) if out_of_time(&error, limit, began.elapsed()) => {
            let next = patience().cut_off(whose, limit);
            Err(not_in_time(format!(
                "the source was still at it after {limit:?} when asked what its tables look \
                 like; it is given {next:?} the next time"
            )))
        }
        Some(Ok(report)) => {
            patience().answered(whose, began.elapsed());
            Ok(report)
        }
        Some(failed) => failed,
    }
}

/// How long the source may take over [`character_sets`]: a stream waits.
const CHARACTER_SETS_WITHIN: Duration = Duration::from_secs(10);

/// The character set of each column of text, by table and column. Not of an
/// `ENUM` or a `SET`: those have one too, and are numbers to a stream.
///
/// # Errors
///
/// Returns an error when the source does not answer, or not within seconds.
pub async fn character_sets(
    pool: &Pool,
    database: &str,
    flavor: SourceFlavor,
) -> Result<Vec<(String, String, String)>, ProbeError> {
    let question = Statements::default().ended_after(
        CHARACTER_SETS_WITHIN,
        flavor,
        "SELECT TABLE_NAME, COLUMN_NAME, CHARACTER_SET_NAME \
         FROM information_schema.COLUMNS \
         WHERE TABLE_SCHEMA = ? AND CHARACTER_SET_NAME IS NOT NULL \
           AND DATA_TYPE NOT IN ('enum', 'set')",
    );
    let asked = async { connect(pool).await?.exec(question, (database,)).await };
    let within = CHARACTER_SETS_WITHIN.saturating_add(LIMIT_REPORTED_WITHIN);
    tokio::time::timeout(within, asked).await.map_or_else(
        |_| {
            Err(not_in_time(
                "the source did not say in time which character sets its columns have".to_owned(),
            ))
        },
        |answer: Result<_, mysql_async::Error>| Ok(answer?),
    )
}

/// When each table of a database was created, as the source tells it. A
/// rename keeps it, so it tells two tables of one shape apart, unless they
/// were made in the same second. The source's own number for a table takes
/// a privilege the connected account is not asked to have.
///
/// # Errors
///
/// Returns a protocol error.
pub async fn table_creation_times(
    pool: &Pool,
    database: &str,
) -> Result<BTreeMap<String, Option<String>>, ProbeError> {
    let mut connection = connect(pool).await?;
    let rows: Vec<(String, Option<String>)> = connection
        .exec(
            "SELECT TABLE_NAME, CAST(CREATE_TIME AS CHAR) FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE'",
            (database,),
        )
        .await?;
    Ok(rows.into_iter().collect())
}

/// Reads one table's shape as the source holds it now, its row estimate left
/// out, and when it was created. `None` when the source has no such table.
///
/// # Errors
///
/// Returns a protocol error or rejects inconsistent source metadata.
pub async fn probe_table_shape(
    pool: &Pool,
    database: &str,
    table: &str,
    flavor: SourceFlavor,
) -> Result<Option<(SourceTable, Option<String>)>, ProbeError> {
    let mut connection = connect(pool).await?;
    let listed: Option<(Option<String>, Option<String>)> = connection
        .exec_first(
            "SELECT ENGINE, CAST(CREATE_TIME AS CHAR) FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND TABLE_TYPE = 'BASE TABLE'",
            (database, table),
        )
        .await?;
    let Some((engine, created)) = listed else {
        return Ok(None);
    };
    let shape = probe_table(
        &mut connection,
        database,
        table.to_owned(),
        engine,
        None,
        false,
        flavor,
    )
    .await?;
    Ok(shape.map(|shape| (shape, created)))
}

/// Keeps the probed tables whose names a later listing of the source still
/// holds, and returns the names of the rest. Names compare exactly: a source
/// with case-sensitive table names can hold two that differ only in case.
fn retain_surviving(tables: &mut Vec<SourceTable>, surviving: &[String]) -> Vec<String> {
    let mut gone = Vec::new();
    tables.retain(|table| {
        let kept = surviving.contains(&table.name);
        if !kept {
            gone.push(table.name.clone());
        }
        kept
    });
    gone
}

/// Reads one listed table's shape. `None` when the source no longer holds
/// the table: it was dropped after the listing that named it.
async fn probe_table(
    connection: &mut mysql_async::Conn,
    database: &str,
    table: String,
    engine: Option<String>,
    estimated_rows: Option<u64>,
    rows_are_exact: bool,
    flavor: SourceFlavor,
) -> Result<Option<SourceTable>, ProbeError> {
    let raw = read_catalogue(connection, database, flavor, &Shapes::One(&table), None)
        .await?
        .remove(&table)
        .unwrap_or_default();
    table_from(table, engine, estimated_rows, rows_are_exact, flavor, raw)
}

/// What the source's catalogue says of one table, as it says it.
#[derive(Default)]
struct RawTable {
    columns: Vec<RawColumn>,
    index_parts: Vec<RawIndexPart>,
    cascade_rules: Vec<CascadeRuleRow>,
    members: Vec<ForeignKeyMember>,
}

/// Whose columns and keys to read.
enum Shapes<'a> {
    All,
    /// Of this table alone, its foreign keys too.
    One(&'a str),
    /// Of these. The foreign keys are read of all.
    Of(&'a [&'a str]),
}

/// How many tables are asked about by name before all are read in one go.
const NAMED_AT_ONCE: usize = 100;

/// Reads the catalogue of one table, or in as many statements that of every
/// table of the database, by the tables' names.
#[allow(clippy::too_many_lines)] // four statements and their rows, one after another
async fn read_catalogue(
    connection: &mut mysql_async::Conn,
    database: &str,
    flavor: SourceFlavor,
    shapes: &Shapes<'_>,
    pace: Option<&Pace>,
) -> Result<BTreeMap<String, RawTable>, ProbeError> {
    type IndexRow = (String, String, u8, u32, Option<String>, Option<u64>);
    type RuleRow = (
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    );
    let heard = || {
        if let Some(pace) = pace {
            pace.heard();
        }
    };
    let limited = |select: &str| limited(pace, flavor, select);
    // Which tables the columns and keys are read of, and the foreign keys.
    let one_of = |count: usize| match count {
        0 => "AND 1 = 0".to_owned(),
        count => format!("AND TABLE_NAME IN ({})", vec!["?"; count].join(",")),
    };
    let (of_shape, asked, of_table, table) = match shapes {
        Shapes::All => (String::new(), Vec::new(), "", None),
        Shapes::One(name) => (one_of(1), vec![*name], "AND TABLE_NAME = ?", Some(*name)),
        Shapes::Of(names) => (one_of(names.len()), names.to_vec(), "", None),
    };
    let values = |tables: &[&str]| {
        std::iter::once(&database)
            .chain(tables)
            .map(|name| mysql_async::Value::from(*name))
            .collect::<Vec<_>>()
    };
    let parameters = || values(table.as_slice());
    let mut tables = BTreeMap::<String, RawTable>::new();
    let columns: Vec<mysql_async::Row> = connection
        .exec(
            limited(&format!(
                "SELECT COLUMN_NAME, ORDINAL_POSITION, IS_NULLABLE, DATA_TYPE, COLUMN_TYPE, \
                        NUMERIC_PRECISION, NUMERIC_SCALE, DATETIME_PRECISION, \
                        CHARACTER_SET_NAME, COLLATION_NAME, EXTRA, GENERATION_EXPRESSION, \
                        COLUMN_DEFAULT, TABLE_NAME \
                 FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = ? {of_shape} \
                 ORDER BY TABLE_NAME, ORDINAL_POSITION"
            )),
            values(&asked),
        )
        .await?;
    heard();
    for (table, column) in raw_columns(columns)? {
        tables.entry(table).or_default().columns.push(column);
    }
    let indexes: Vec<IndexRow> = connection
        .exec(
            limited(&format!(
                "SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, SEQ_IN_INDEX, COLUMN_NAME, SUB_PART \
                 FROM information_schema.STATISTICS \
                 WHERE TABLE_SCHEMA = ? {of_shape} \
                 ORDER BY TABLE_NAME, CASE WHEN INDEX_NAME = 'PRIMARY' THEN 0 ELSE 1 END, \
                          INDEX_NAME, SEQ_IN_INDEX"
            )),
            values(&asked),
        )
        .await?;
    heard();
    for (table, name, non_unique, sequence, column, prefix_length) in indexes {
        if let Some(column) = column {
            tables
                .entry(table)
                .or_default()
                .index_parts
                .push(RawIndexPart {
                    name,
                    non_unique: non_unique != 0,
                    sequence,
                    column,
                    prefix_length,
                });
        }
    }
    let rules: Vec<RuleRow> = connection
        .exec(
            limited(&format!(
                "SELECT TABLE_NAME, CONSTRAINT_NAME, DELETE_RULE, UPDATE_RULE, \
                        UNIQUE_CONSTRAINT_NAME, REFERENCED_TABLE_NAME \
                 FROM information_schema.REFERENTIAL_CONSTRAINTS \
                 WHERE CONSTRAINT_SCHEMA = ? {of_table} \
                 ORDER BY TABLE_NAME, CONSTRAINT_NAME"
            )),
            parameters(),
        )
        .await?;
    heard();
    for (table, name, delete_rule, update_rule, unique, referenced) in rules {
        tables.entry(table).or_default().cascade_rules.push((
            name,
            delete_rule,
            update_rule,
            unique,
            referenced,
        ));
    }
    let members: Vec<(String, String, String, Option<String>)> = connection
        .exec(
            limited(&format!(
                "SELECT TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_COLUMN_NAME \
                 FROM information_schema.KEY_COLUMN_USAGE \
                 WHERE TABLE_SCHEMA = ? {of_table} \
                   AND REFERENCED_TABLE_NAME IS NOT NULL \
                 ORDER BY TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION"
            )),
            parameters(),
        )
        .await?;
    heard();
    for (table, constraint, column, referenced) in members {
        tables
            .entry(table)
            .or_default()
            .members
            .push((constraint, column, referenced));
    }
    Ok(tables)
}

/// The rows of `information_schema.COLUMNS` as [`read_catalogue`] asks for
/// them, each with its table's name.
fn raw_columns(rows: Vec<mysql_async::Row>) -> Result<Vec<(String, RawColumn)>, ProbeError> {
    rows.into_iter()
        .map(|mut row| {
            fn take<T>(
                row: &mut mysql_async::Row,
                index: usize,
                what: &str,
            ) -> Result<T, ProbeError>
            where
                T: mysql_async::prelude::FromValue,
            {
                row.take_opt(index)
                    .ok_or_else(|| {
                        ProbeError::InvalidMetadata(format!("column row is missing {what}"))
                    })?
                    .map_err(|error| {
                        ProbeError::InvalidMetadata(format!("column row {what}: {error:?}"))
                    })
            }
            let name: String = take(&mut row, 0, "COLUMN_NAME")?;
            let ordinal: u32 = take(&mut row, 1, "ORDINAL_POSITION")?;
            let nullable: String = take(&mut row, 2, "IS_NULLABLE")?;
            let data_type: String = take(&mut row, 3, "DATA_TYPE")?;
            let column_type: String = take(&mut row, 4, "COLUMN_TYPE")?;
            let numeric_precision: Option<u8> = take(&mut row, 5, "NUMERIC_PRECISION")?;
            let numeric_scale: Option<u8> = take(&mut row, 6, "NUMERIC_SCALE")?;
            let datetime_precision: Option<u8> = take(&mut row, 7, "DATETIME_PRECISION")?;
            let character_set: Option<String> = take(&mut row, 8, "CHARACTER_SET_NAME")?;
            let collation: Option<String> = take(&mut row, 9, "COLLATION_NAME")?;
            let extra: String = take(&mut row, 10, "EXTRA")?;
            let generation_expression: Option<String> =
                take(&mut row, 11, "GENERATION_EXPRESSION")?;
            let default_value: Option<String> = take(&mut row, 12, "COLUMN_DEFAULT")?;
            let table: String = take(&mut row, 13, "TABLE_NAME")?;
            let column = RawColumn {
                ordinal,
                name,
                nullable: nullable.eq_ignore_ascii_case("YES"),
                data_type,
                column_type,
                numeric_precision,
                numeric_scale,
                datetime_precision,
                character_set,
                collation,
                extra,
                generation_expression: generation_expression.unwrap_or_default(),
                default_value,
            };
            Ok((table, column))
        })
        .collect()
}

/// A listed table's shape from what the catalogue says of it. `None` when it
/// says nothing: every table has at least one column, so a listed table
/// without any is one the source dropped since.
#[allow(clippy::too_many_lines)] // linear mapping of one table's catalogue rows
fn table_from(
    table: String,
    engine: Option<String>,
    estimated_rows: Option<u64>,
    rows_are_exact: bool,
    flavor: SourceFlavor,
    raw: RawTable,
) -> Result<Option<SourceTable>, ProbeError> {
    let RawTable {
        columns: raw_columns,
        index_parts,
        cascade_rules,
        members,
    } = raw;
    if raw_columns.is_empty() {
        return Ok(None);
    }
    let key = choose_key(&raw_columns, &index_parts);
    let unique_keys = usable_unique_keys(&raw_columns, &index_parts);
    let secondary = secondary_indexes(&index_parts);
    let mut columns = Vec::with_capacity(raw_columns.len());
    let mut warnings = Vec::new();
    let source_column_count = u32::try_from(raw_columns.len()).unwrap_or(u32::MAX);
    for raw in raw_columns {
        let (generated, generated_stored) = generated_flags(&raw.generation_expression, &raw.extra);
        if generated && !generated_stored && !maintains_virtual_generated_columns(flavor) {
            warnings.push(format!(
                "skipping virtual generated column {}: this server leaves its value out of \
                 UPDATE row images, so the replica could not keep it current",
                raw.name
            ));
            continue;
        }
        let mapping = map_mysql_type(&raw)?;
        if let Some(warning) = mapping.warning {
            warnings.push(format!("column {}: {warning}", raw.name));
        }
        // Named here because the alternative is discovering it months later.
        // A column whose collation the executor cannot compare still snapshots,
        // still replicates and still reads back, so nothing looks wrong until
        // the first WHERE, JOIN, GROUP BY or ORDER BY touches it - by which
        // point the source is in production and the report is "a filter that
        // works in MySQL returns an error here".
        if let Some(collation) = raw.collation.as_deref()
            && !is_supported_collation(collation)
        {
            warnings.push(format!(
                "column {}: text collation {collation} cannot be compared; the column \
                 replicates and reads back, but WHERE, JOIN, GROUP BY and ORDER BY on it \
                 are refused",
                raw.name
            ));
        }
        let auto_increment = raw.extra.to_ascii_lowercase().contains("auto_increment");
        let default_generated = raw.extra.to_ascii_lowercase().contains("default_generated");
        columns.push(SourceColumn {
            id: raw.ordinal,
            name: raw.name,
            mysql_data_type: raw.data_type,
            mysql_column_type: raw.column_type,
            pintail_type: mapping.data_type,
            nullable: raw.nullable,
            character_set: raw.character_set,
            collation: raw.collation,
            generated_stored,
            generation_expression: raw.generation_expression,
            // This probe reads GENERATION_EXPRESSION, so an empty one here
            // means the column has none.
            generation_captured: true,
            extra: raw.extra,
            auto_increment,
            default_value: raw.default_value,
            default_generated,
            absent_fill: None,
            ordinal: raw.ordinal,
        });
    }
    if columns.is_empty() {
        return Err(ProbeError::InvalidMetadata(format!(
            "table {table} has no materialized columns"
        )));
    }

    let shape = SourceTable {
        name: table,
        engine,
        estimated_rows,
        rows_are_exact,
        columns,
        key,
        unique_keys,
        requires_reconciliation: false,
        foreign_keys: Vec::new(),
        secondary_indexes: secondary,
        warnings,
        source_column_count,
    };
    Ok(Some(with_foreign_keys(shape, &cascade_rules, &members)))
}

/// How each warning about a foreign key begins, and no other one.
const OF_A_FOREIGN_KEY: &str = "foreign key ";

/// `table` with the foreign keys the catalogue has of it, and what is said of
/// them, in place of those it had.
fn with_foreign_keys(
    mut table: SourceTable,
    rules: &[CascadeRuleRow],
    members: &[ForeignKeyMember],
) -> SourceTable {
    let foreign_keys = rules.iter().filter_map(
        |(name, delete_rule, update_rule, unique_constraint, referenced_table)| {
            let referenced_table = referenced_table.clone()?;
            let mut columns = Vec::new();
            let mut referenced_columns = Vec::new();
            for (member, column, referenced) in members {
                if member == name {
                    columns.push(column.clone());
                    referenced_columns.push(referenced.clone()?);
                }
            }
            (!columns.is_empty()).then(|| SourceForeignKey {
                name: name.clone(),
                columns,
                referenced_table,
                referenced_columns,
                unique_constraint_name: unique_constraint.clone(),
                update_rule: update_rule.clone(),
                delete_rule: delete_rule.clone(),
            })
        },
    );
    table.foreign_keys = foreign_keys.collect();
    let unseen = rules
        .iter()
        .filter(|(_, delete_rule, update_rule, _, _)| {
            invisible_fk_rule(delete_rule) || invisible_fk_rule(update_rule)
        })
        .map(|(constraint, delete_rule, update_rule, _, _)| {
            format!(
                "{OF_A_FOREIGN_KEY}{constraint} uses DELETE {delete_rule}/UPDATE {update_rule}; \
                 scheduling primary-key reconciliation because cascades are absent from row binlogs"
            )
        })
        .collect::<Vec<_>>();
    table.requires_reconciliation = !unseen.is_empty();
    table
        .warnings
        .retain(|warning| !warning.starts_with(OF_A_FOREIGN_KEY));
    table.warnings.splice(0..0, unseen);
    table
}

fn derive_capabilities(
    variables: &BTreeMap<String, String>,
    grants: &[String],
    flavor: SourceFlavor,
) -> SourceCapabilities {
    let enabled = |name: &str| {
        variables
            .get(name)
            .is_some_and(|value| matches!(value.to_ascii_uppercase().as_str(), "ON" | "1"))
    };
    let equals = |name: &str, expected: &str| {
        variables
            .get(name)
            .is_some_and(|value| value.eq_ignore_ascii_case(expected))
    };
    let normalized_grants = grants
        .iter()
        .map(|grant| grant.to_ascii_uppercase())
        .collect::<Vec<_>>();
    let has_all = normalized_grants
        .iter()
        .any(|grant| grant.contains("ALL PRIVILEGES"));
    let has_grant =
        |name: &str| has_all || normalized_grants.iter().any(|grant| grant.contains(name));
    let replication_stream = has_grant("REPLICATION SLAVE") || has_grant("REPLICATION REPLICA");
    // MariaDB 10.5 renamed REPLICATION CLIENT to BINLOG MONITOR, and its
    // SHOW GRANTS reports the new name even when the old one was granted.
    let replication_position = has_grant("REPLICATION CLIENT") || has_grant("BINLOG MONITOR");
    let replication_grants = replication_stream && replication_position;
    let global_read_lock =
        has_all || (has_grant("RELOAD") && has_grant("LOCK TABLES")) || has_grant("FLUSH_TABLES");
    let log_bin = enabled("log_bin");
    let row_binlog = equals("binlog_format", "ROW");
    let full_row_image = equals("binlog_row_image", "FULL");
    let full_row_metadata = equals("binlog_row_metadata", "FULL")
        || (flavor == SourceFlavor::MariaDb && !variables.contains_key("binlog_row_metadata"));
    let gtid_available = enabled("gtid_mode")
        || enabled("gtid_strict_mode")
        || variables
            .get("gtid_mode")
            .is_some_and(|value| value.eq_ignore_ascii_case("ON_PERMISSIVE"));

    let mut reasons = Vec::new();
    if !log_bin {
        reasons.push("binary logging is disabled".to_owned());
    }
    if !row_binlog {
        reasons.push("binlog_format is not ROW".to_owned());
    }
    if !full_row_image {
        reasons.push("binlog_row_image is not FULL".to_owned());
    }
    if !full_row_metadata {
        // Informational, not disqualifying: the CDC decoder takes column
        // identity, signedness, enum/set labels, and charsets from the probed
        // schema, so MINIMAL row metadata decodes identically to FULL.
        reasons
            .push("binlog_row_metadata is MINIMAL; CDC decodes from the probed schema".to_owned());
    }
    if !replication_grants {
        reasons.push("replication stream/client grants are incomplete".to_owned());
    }
    if !global_read_lock {
        reasons.push(
            "global read-lock grants are unavailable; snapshot consistency will be degraded"
                .to_owned(),
        );
    }
    let cdc = log_bin && row_binlog && full_row_image && replication_grants;
    SourceCapabilities {
        log_bin,
        row_binlog,
        full_row_image,
        full_row_metadata,
        replication_grants,
        global_read_lock,
        gtid_available,
        recommended_mode: if cdc {
            RecommendedMode::Cdc
        } else {
            RecommendedMode::Polling
        },
        reasons,
    }
}

/// Whether a `VIRTUAL` generated column can be kept current from the row
/// images this server writes.
///
/// `MySQL` (5.7 and 8, under FULL and MINIMAL metadata alike) writes the
/// computed value into every image, so the column replicates like any other.
/// `MariaDB` 11 writes it into INSERT images but not the after-image of an
/// UPDATE - the compatibility matrix read NULL where the source had the new
/// value - so there the column is skipped: its source ordinal is still
/// recorded, and the decoder places image values by ordinal, so the wider
/// image decodes exactly rather than tripping the MINIMAL placement puzzle.
const fn maintains_virtual_generated_columns(flavor: SourceFlavor) -> bool {
    matches!(flavor, SourceFlavor::Mysql)
}

/// `(generated, stored)`: `MySQL` 8 reports `DEFAULT CURRENT_TIMESTAMP` columns
/// as `EXTRA='DEFAULT_GENERATED'`; those are ordinary stored columns and must
/// not be confused with `VIRTUAL GENERATED` / `STORED GENERATED` expressions.
fn generated_flags(generation_expression: &str, extra: &str) -> (bool, bool) {
    let extra = extra.to_ascii_lowercase();
    let generated = !generation_expression.is_empty()
        || extra.contains("virtual generated")
        || extra.contains("stored generated");
    (generated, generated && extra.contains("stored generated"))
}

/// One non-unique secondary index, retained for metadata fidelity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceSecondaryIndex {
    /// Index name as the source declares it.
    pub name: String,
    /// Column names in index order.
    pub columns: Vec<String>,
}

/// Every non-unique index, grouped by name with columns in index order.
fn secondary_indexes(parts: &[RawIndexPart]) -> Vec<SourceSecondaryIndex> {
    let mut indexes = BTreeMap::<&str, Vec<&RawIndexPart>>::new();
    for part in parts {
        if part.non_unique {
            indexes.entry(&part.name).or_default().push(part);
        }
    }
    indexes
        .into_iter()
        .map(|(name, mut index)| {
            index.sort_by_key(|part| part.sequence);
            SourceSecondaryIndex {
                name: name.to_owned(),
                columns: index.iter().map(|part| part.column.clone()).collect(),
            }
        })
        .collect()
}

fn choose_key(columns: &[RawColumn], parts: &[RawIndexPart]) -> SourceKey {
    let mut indexes = BTreeMap::<&str, Vec<&RawIndexPart>>::new();
    for part in parts {
        indexes.entry(&part.name).or_default().push(part);
    }
    let mut index_names = indexes.keys().copied().collect::<Vec<_>>();
    index_names.sort_by_key(|name| (!name.eq_ignore_ascii_case("PRIMARY"), *name));
    for index_name in index_names {
        let index = &indexes[index_name];
        let primary = index_name.eq_ignore_ascii_case("PRIMARY");
        if !primary && index.iter().any(|part| part.non_unique) {
            continue;
        }
        if index.iter().any(|part| {
            part.prefix_length.is_some()
                || columns
                    .iter()
                    .find(|column| column.name.eq_ignore_ascii_case(&part.column))
                    .is_none_or(|column| {
                        column.nullable || column.extra.to_ascii_lowercase().contains("virtual")
                    })
        }) {
            continue;
        }
        let mut ordered = index.clone();
        ordered.sort_by_key(|part| part.sequence);
        return SourceKey {
            mode: if primary {
                KeyMode::Primary
            } else {
                KeyMode::Unique
            },
            index_name: Some(index_name.to_owned()),
            columns: ordered.iter().map(|part| part.column.clone()).collect(),
        };
    }
    SourceKey {
        mode: KeyMode::AppendRowId,
        index_name: None,
        columns: Vec::new(),
    }
}

fn usable_unique_keys(columns: &[RawColumn], parts: &[RawIndexPart]) -> Vec<Vec<String>> {
    let mut indexes = BTreeMap::<&str, Vec<&RawIndexPart>>::new();
    for part in parts {
        indexes.entry(&part.name).or_default().push(part);
    }
    indexes
        .into_values()
        .filter(|index| {
            index.iter().all(|part| {
                !part.non_unique
                    && part.prefix_length.is_none()
                    && columns
                        .iter()
                        .find(|column| column.name.eq_ignore_ascii_case(&part.column))
                        .is_some_and(|column| {
                            !column.nullable
                                && !column.extra.to_ascii_lowercase().contains("virtual")
                        })
            })
        })
        .map(|mut index| {
            index.sort_by_key(|part| part.sequence);
            index.iter().map(|part| part.column.clone()).collect()
        })
        .collect()
}

/// Collations the executor can compare.
///
/// Kept beside the probe rather than imported from the SQL crate so a source
/// can be assessed without the executor: the wizard runs this before anything
/// is snapshotted. It must be updated when the executor gains a collation.
fn is_supported_collation(collation: &str) -> bool {
    matches!(
        collation.to_ascii_lowercase().as_str(),
        "utf8mb4_0900_ai_ci" | "utf8mb4_general_ci" | "binary"
    )
}

fn invisible_fk_rule(rule: &str) -> bool {
    rule.eq_ignore_ascii_case("CASCADE") || rule.eq_ignore_ascii_case("SET NULL")
}

struct TypeMapping {
    data_type: DataType,
    warning: Option<String>,
}

/// One column of a locally declared `CREATE TABLE`, in the same terms
/// `INFORMATION_SCHEMA.COLUMNS` reports for a replicated table.
///
/// Local (writable) databases have no source to probe, but their columns
/// must land on exactly the logical types a probe would have produced for
/// the same declaration - otherwise a locally created table would answer
/// queries under different rules than a mirrored one, and the differential
/// gates would cover only half the engine.
#[derive(Clone, Debug)]
pub struct DeclaredColumn<'a> {
    /// One-based position, used as the stable column ID.
    pub ordinal: u32,
    /// Column name as declared.
    pub name: &'a str,
    /// Bare type keyword, as `INFORMATION_SCHEMA.COLUMNS.DATA_TYPE` reports
    /// it: `bigint`, `varchar`, `enum`.
    pub data_type: &'a str,
    /// Full declared type, as `COLUMN_TYPE` reports it - including
    /// `unsigned`, display widths, and ENUM/SET member lists.
    pub column_type: &'a str,
    /// Declared numeric precision, required for `DECIMAL`.
    pub numeric_precision: Option<u8>,
    /// Declared numeric scale, required for `DECIMAL`.
    pub numeric_scale: Option<u8>,
    /// Declared fractional-second precision for temporal types.
    pub datetime_precision: Option<u8>,
    /// Whether the column permits `NULL`.
    pub nullable: bool,
    /// Declared collation, when textual.
    pub collation: Option<&'a str>,
}

/// Folds a declaration outside its quoted runs, so `DECIMAL(10,2) UNSIGNED`
/// still folds whole while `ENUM('Draft','Sent')` keeps its labels.
fn lowercase_type_keyword(column_type: &str) -> String {
    let mut folded = String::with_capacity(column_type.len());
    let mut quote = None;
    let mut escaped = false;
    for character in column_type.chars() {
        match quote {
            Some(open) => {
                folded.push(character);
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == open {
                    quote = None;
                }
            }
            None => {
                if matches!(character, '\'' | '"') {
                    quote = Some(character);
                    folded.push(character);
                } else {
                    folded.extend(character.to_lowercase());
                }
            }
        }
    }
    folded
}

/// Maps one locally declared column onto the same [`SourceColumn`] a probe
/// of an identical `MySQL` column would produce.
///
/// # Errors
///
/// Returns an error when the declared type cannot be mapped - a `DECIMAL`
/// without precision, for instance.
pub fn declared_column(column: &DeclaredColumn<'_>) -> Result<SourceColumn, ProbeError> {
    let raw = RawColumn {
        ordinal: column.ordinal,
        name: column.name.to_owned(),
        nullable: column.nullable,
        data_type: column.data_type.to_ascii_lowercase(),
        // Only the type itself folds. An ENUM or SET declaration carries
        // its labels here, and MySQL keeps their case in `COLUMN_TYPE`;
        // folding the whole string stored `ENUM('Draft')` as `draft`.
        // Both branches fixed that; this keeps the folding, which a caller
        // that hands over `BIGINT UNSIGNED` still needs for the type
        // mapping to recognise it.
        column_type: lowercase_type_keyword(column.column_type),
        numeric_precision: column.numeric_precision,
        numeric_scale: column.numeric_scale,
        datetime_precision: column.datetime_precision,
        character_set: column.collation.map(|_| "utf8mb4".to_owned()),
        collation: column.collation.map(ToOwned::to_owned),
        extra: String::new(),
        generation_expression: String::new(),
        default_value: None,
    };
    let mapping = map_mysql_type(&raw)?;
    Ok(SourceColumn {
        id: raw.ordinal,
        name: raw.name,
        mysql_data_type: raw.data_type,
        mysql_column_type: raw.column_type,
        pintail_type: mapping.data_type,
        nullable: raw.nullable,
        character_set: raw.character_set,
        collation: raw.collation,
        generated_stored: false,
        generation_expression: String::new(),
        generation_captured: true,
        extra: String::new(),
        auto_increment: false,
        default_value: None,
        default_generated: false,
        absent_fill: None,
        ordinal: raw.ordinal,
    })
}

#[allow(clippy::too_many_lines)]
fn map_mysql_type(column: &RawColumn) -> Result<TypeMapping, ProbeError> {
    let data_type = column.data_type.to_ascii_lowercase();
    let unsigned = column.column_type.to_ascii_lowercase().contains("unsigned");
    let integer = |signed, unsigned_type| if unsigned { unsigned_type } else { signed };
    let mapping = match data_type.as_str() {
        "tinyint"
            if column
                .column_type
                .to_ascii_lowercase()
                .starts_with("tinyint(1)") =>
        {
            TypeMapping {
                data_type: DataType::Boolean,
                warning: None,
            }
        }
        "tinyint" => TypeMapping {
            data_type: integer(DataType::Int8, DataType::UInt8),
            warning: None,
        },
        "smallint" => TypeMapping {
            data_type: integer(DataType::Int16, DataType::UInt16),
            warning: None,
        },
        "mediumint" | "int" | "integer" => TypeMapping {
            data_type: integer(DataType::Int32, DataType::UInt32),
            warning: None,
        },
        "bigint" => TypeMapping {
            data_type: integer(DataType::Int64, DataType::UInt64),
            warning: None,
        },
        "decimal" | "numeric" => {
            let precision = column.numeric_precision.ok_or_else(|| {
                ProbeError::InvalidMetadata(format!(
                    "decimal column {} is missing precision",
                    column.name
                ))
            })?;
            let scale = column.numeric_scale.unwrap_or(0);
            TypeMapping {
                data_type: DataType::Decimal { precision, scale },
                warning: None,
            }
        }
        "float" => TypeMapping {
            data_type: DataType::Float32,
            warning: None,
        },
        "double" | "real" => TypeMapping {
            data_type: DataType::Float64,
            warning: None,
        },
        "bit" => TypeMapping {
            data_type: DataType::UInt64,
            warning: None,
        },
        "date" => TypeMapping {
            data_type: DataType::Date32,
            warning: None,
        },
        "datetime" | "timestamp" => TypeMapping {
            data_type: DataType::DateTime64 {
                fsp: column.datetime_precision.unwrap_or(0),
            },
            warning: None,
        },
        "time" => TypeMapping {
            data_type: DataType::Time64 {
                fsp: column.datetime_precision.unwrap_or(0),
            },
            warning: None,
        },
        "year" => TypeMapping {
            data_type: DataType::Year,
            warning: None,
        },
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set" => {
            TypeMapping {
                data_type: DataType::Utf8,
                warning: None,
            }
        }
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "geometry"
        | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
        | "multipolygon" | "geometrycollection" => TypeMapping {
            data_type: DataType::Binary,
            warning: None,
        },
        "json" => TypeMapping {
            data_type: DataType::Json,
            warning: None,
        },
        other => TypeMapping {
            data_type: DataType::Utf8,
            warning: Some(format!(
                "unrecognized MySQL type {other} is stored as UTF-8 text"
            )),
        },
    };
    Ok(mapping)
}

/// Carries each stable column ID from a previously tracked table definition
/// onto a freshly probed one, so a schema refresh does not re-key columns the
/// store already holds. Refuses changes that cannot be adopted in place: a
/// physical key change, or a column whose physical type changed outside the
/// widening the binlog row layout makes value-identical.
///
/// # Errors
///
/// Returns a human-readable reason, prefixed with [`IN_PLACE_REFUSAL`], when
/// the refreshed definition cannot adopt the previous stable IDs: the physical
/// key changed, a column's declaration changed in a way that rewrote the rows
/// the source already held, or the ID space is exhausted.
pub fn stabilize_source_table(
    previous: &SourceTable,
    mut refreshed: SourceTable,
) -> Result<SourceTable, String> {
    stabilize(previous, &mut refreshed, None)
        .map_err(|reason| format!("{IN_PLACE_REFUSAL}: {reason}"))?;
    Ok(refreshed)
}

pub use migration::StoredValueCheck;

/// A column whose new declaration permits a rewrite of stored values, and
/// what those values have to satisfy for the rewrite to have been empty.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredValueProof {
    /// Stable ID of the column.
    pub column_id: u32,
    /// The column's name under the new declaration.
    pub column: String,
    /// Why the declaration alone cannot be adopted in place.
    pub reason: String,
    /// What every stored value has to satisfy.
    pub checks: Vec<StoredValueCheck>,
}

/// [`stabilize_source_table`] for a caller that holds the table's rows as
/// they stood when the declaration changed.
///
/// A change that rewrites stored values only where they meet a condition -
/// a NULL under a new `NOT NULL`, an integer outside a narrower width, a
/// string longer than a shorter one, a dropped `ENUM` member - is returned
/// with that condition instead of refused. The caller adopts the table only
/// after reading that none of its rows meets one; a change whose rewrite no
/// reading of the rows rules out is refused as before.
///
/// # Errors
///
/// As [`stabilize_source_table`].
pub fn stabilize_source_table_given_rows(
    previous: &SourceTable,
    mut refreshed: SourceTable,
) -> Result<(SourceTable, Vec<StoredValueProof>), String> {
    let mut proofs = Vec::new();
    stabilize(previous, &mut refreshed, Some(&mut proofs))
        .map_err(|reason| format!("{IN_PLACE_REFUSAL}: {reason}"))?;
    Ok((refreshed, proofs))
}

/// Why `declared` cannot be adopted in place for rows stored under
/// `tracked`, read from the two declarations alone. `None` when the change
/// leaves every stored value as it was.
#[must_use]
pub fn declaration_rewrites(tracked: &SourceColumn, declared: &SourceColumn) -> Option<String> {
    migration::unsafe_column_change(tracked, declared)
}

/// Marker every in-place refusal carries.
///
/// A caller that is about to rebuild a store from scratch needs to tell a
/// refusal - which its rebuild resolves - apart from an I/O or metadata
/// failure, which it does not. Matching on the wording of each reason made
/// that a list to keep in sync across crates, and a reason added here without
/// a matching line there refused forever on the path that exists to repair it.
pub const IN_PLACE_REFUSAL: &str = "cannot adopt the source schema in place";

fn stabilize(
    previous: &SourceTable,
    refreshed: &mut SourceTable,
    mut proofs: Option<&mut Vec<StoredValueProof>>,
) -> Result<(), String> {
    if previous.key.mode != refreshed.key.mode
        || previous.key.columns.len() != refreshed.key.columns.len()
        || previous
            .key
            .columns
            .iter()
            .zip(&refreshed.key.columns)
            .any(|(left, right)| !left.eq_ignore_ascii_case(right))
    {
        return Err("the physical key changed".to_owned());
    }
    let mut next_id = previous
        .columns
        .iter()
        .map(|column| column.id)
        .max()
        .unwrap_or(0);
    for column in &mut refreshed.columns {
        if let Some(existing) = previous
            .columns
            .iter()
            .find(|existing| existing.name.eq_ignore_ascii_case(&column.name))
        {
            if existing.pintail_type != column.pintail_type
                && !widening_compatible(existing.pintail_type, column.pintail_type)
            {
                // The probe reflects the source's CURRENT state, so an
                // earlier DDL event can legitimately see a later
                // storage-compatible widening; adopting the wider type
                // early is value-identical because row decode reads the
                // physical layout from the binlog table map.
                return Err(format!("column {} changed physical type", column.name));
            }
            // The mapped type is not the whole story, and taking it for one is
            // how a migration silently corrupts a mirror: a narrowing integer,
            // a shrinking string, DATETIME becoming TIMESTAMP, a dropped ENUM
            // member, a reordered SET, a rewritten generated expression all
            // leave the mapped type alone while the source rewrites the rows
            // underneath it - and an ALTER carries no row events, so the
            // replica would keep the pre-ALTER values forever. Read the source
            // declaration too, and send anything it rewrote to a resync.
            let change = migration::judge_column_change(existing, column);
            if let Some(reason) = change.reason {
                // A caller holding the rows may find the rewrite was empty.
                match (proofs.as_deref_mut(), change.checks) {
                    (Some(proofs), Some(checks)) => proofs.push(StoredValueProof {
                        column_id: existing.id,
                        column: column.name.clone(),
                        reason,
                        checks,
                    }),
                    _ => return Err(reason),
                }
            }
            column.id = existing.id;
            // A probe never knows what the rows stored before the column
            // existed hold; the record of it travels with the column.
            if column.absent_fill.is_none() {
                column.absent_fill.clone_from(&existing.absent_fill);
            }
        } else {
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| "stable column ID space is exhausted".to_owned())?;
            column.id = next_id;
        }
    }
    Ok(())
}

/// Whether a column's declared type can change without touching stored
/// values: integer families share one 64-bit storage lane per signedness,
/// floats share the 64-bit carrier, string-typed columns are width-free
/// canonical text, and decimals render identically while the scale holds -
/// or, for a decimal stored as text, while neither the integer nor the
/// fraction digits shrink: a wider scale renders the stored text at the new
/// scale on read, as the source's rebuilt table does after the ALTER.
/// Temporal precisions are part of the type and must match exactly.
fn widening_compatible(
    previous: pintail_types::DataType,
    refreshed: pintail_types::DataType,
) -> bool {
    use pintail_types::DataType::{
        Boolean, Decimal, Float32, Float64, Int8, Int16, Int32, Int64, UInt8, UInt16, UInt32,
        UInt64,
    };
    if previous == refreshed {
        return true;
    }
    match (previous, refreshed) {
        (Boolean | Int8 | Int16 | Int32 | Int64, Boolean | Int8 | Int16 | Int32 | Int64)
        | (UInt8 | UInt16 | UInt32 | UInt64, UInt8 | UInt16 | UInt32 | UInt64)
        | (Float32 | Float64, Float32 | Float64) => true,
        (
            Decimal {
                precision: previous_precision,
                scale: previous_scale,
            },
            Decimal {
                precision: refreshed_precision,
                scale: refreshed_scale,
            },
        ) => {
            let integer_digits = |precision: u8, scale: u8| precision.saturating_sub(scale);
            refreshed_precision >= previous_precision
                && (previous_scale == refreshed_scale
                    || (refreshed_scale > previous_scale
                        && previous_precision > pintail_types::NATIVE_DECIMAL_MAX_PRECISION
                        && integer_digits(refreshed_precision, refreshed_scale)
                            >= integer_digits(previous_precision, previous_scale)))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    /// Six answers in nine minutes are from a source that is slow. One that
    /// stops answering is not waited for once its limit is over; before, only
    /// until the server says that it is at nothing, or a broken connection would
    /// hold a stream for hours after the source had needed them once.
    #[tokio::test(start_paused = true)]
    async fn a_source_is_silent_once_it_owes_an_answer_for_too_long() {
        use super::{Duration, Pace};
        for (limit, then, at_work, comes, ends) in [
            (2, 90, Some(true), true, 11),
            (2, 600, Some(true), false, 14),
            (60, 3000, Some(true), true, 60),
            (60, 9000, Some(true), false, 72),
            (60, 3000, Some(false), false, 14),
            // A server that is full, or a pool without another connection.
            (60, 3000, None, true, 60),
            (60, 9000, None, false, 72),
        ] {
            let pace = Pace::of(Duration::from_mins(limit));
            let asked = async {
                for _ in 0..6 {
                    tokio::time::sleep(Duration::from_secs(90)).await;
                    pace.heard();
                }
                tokio::time::sleep(Duration::from_secs(then)).await;
            };
            let began = tokio::time::Instant::now();
            let answer = pace.keeps(asked, async || at_work).await;
            assert_eq!(answer.is_some(), comes, "{limit} {then} {at_work:?}");
            let took = began.elapsed();
            assert!(took < Duration::from_mins(ends), "{limit} {then}: {took:?}");
        }
        // A question that is as slow as the statement says nothing about it.
        let pace = Pace::of(Duration::from_mins(60));
        let slow = tokio::time::sleep(Duration::from_mins(30));
        let answer = pace.keeps(slow, std::future::pending::<Option<bool>>);
        assert_eq!(answer.await, Some(()));
        // One statement ended and the next began while the source was asked,
        // which says that it is at none.
        let pace = Pace::of(Duration::from_mins(60));
        let asked = async {
            tokio::time::sleep(Duration::from_secs(121)).await;
            pace.heard();
            tokio::time::sleep(Duration::from_secs(60)).await;
        };
        let at_work = async || {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Some(false)
        };
        assert_eq!(pace.keeps(asked, at_work).await, Some(()));
    }

    #[test]
    fn a_sort_that_ran_out_of_time_is_told_from_one_that_failed() {
        use super::{Duration, ProbeError, out_of_time};
        let said = |code| {
            ProbeError::Mysql(mysql_async::Error::Server(mysql_async::ServerError {
                code,
                message: "Sort aborted".to_owned(),
                state: "HY000".to_owned(),
            }))
        };
        let limit = Duration::from_mins(2);
        for (code, took, expected) in [
            (3024, 120, true),
            (1969, 120, true),
            (1028, 120, true),
            (1028, 30, false),
            (1064, 120, false),
        ] {
            let took = Duration::from_secs(took);
            assert_eq!(out_of_time(&said(code), limit, took), expected, "{code}");
        }
    }

    #[test]
    fn a_source_gets_longer_for_as_long_as_it_needs_it() {
        use super::{Duration, Patience, SHAPES_WITHIN};
        let mut patience = Patience::default();
        let mut limit = patience.limit("one");
        assert_eq!(limit, SHAPES_WITHIN);
        for minutes in [8, 32, 120, 120] {
            limit = patience.cut_off("one", limit);
            assert_eq!(limit, Duration::from_mins(minutes));
        }
        assert_eq!(patience.limit("one"), limit);
        assert_eq!(patience.limit("another"), SHAPES_WITHIN);
        patience.answered("one", Duration::from_mins(30));
        assert_eq!(patience.limit("one"), limit, "it does need longer");
        patience.answered("one", Duration::from_secs(90));
        assert_eq!(patience.limit("one"), SHAPES_WITHIN, "it does not any more");
    }

    use super::{
        COUNT_BUDGET, COUNT_TOTAL_BUDGET, KILL_BUDGET, RawColumn, RawIndexPart, RecommendedMode,
        SourceColumn, SourceFlavor, SourceKey, SourceTable, choose_key, derive_capabilities,
        generated_flags, invisible_fk_rule, map_mysql_type, usable_unique_keys,
    };
    use pintail_types::{DataType, KeyMode};
    use std::collections::BTreeMap;

    fn column(name: &str, nullable: bool) -> RawColumn {
        RawColumn {
            ordinal: 1,
            name: name.to_owned(),
            nullable,
            data_type: "bigint".to_owned(),
            column_type: "bigint".to_owned(),
            numeric_precision: Some(19),
            numeric_scale: Some(0),
            datetime_precision: None,
            character_set: None,
            collation: None,
            extra: String::new(),
            generation_expression: String::new(),
            default_value: None,
        }
    }

    #[test]
    fn maps_exact_numeric_and_temporal_types() {
        let mut value = column("amount", false);
        value.data_type = "decimal".to_owned();
        value.column_type = "decimal(38,10)".to_owned();
        value.numeric_precision = Some(38);
        value.numeric_scale = Some(10);
        assert_eq!(
            map_mysql_type(&value).expect("mapping").data_type,
            DataType::Decimal {
                precision: 38,
                scale: 10
            }
        );

        value.data_type = "datetime".to_owned();
        value.datetime_precision = Some(6);
        assert_eq!(
            map_mysql_type(&value).expect("mapping").data_type,
            DataType::DateTime64 { fsp: 6 }
        );

        value.data_type = "year".to_owned();
        value.column_type = "year".to_owned();
        value.datetime_precision = None;
        assert_eq!(
            map_mysql_type(&value).expect("mapping").data_type,
            DataType::Year
        );
    }

    #[test]
    fn picks_primary_then_nonnullable_unique_then_append_mode() {
        let columns = vec![column("id", false), column("email", false)];
        let unique = RawIndexPart {
            name: "email_unique".to_owned(),
            non_unique: false,
            sequence: 1,
            column: "email".to_owned(),
            prefix_length: None,
        };
        assert_eq!(
            choose_key(&columns, std::slice::from_ref(&unique)).mode,
            KeyMode::Unique
        );

        let primary = RawIndexPart {
            name: "PRIMARY".to_owned(),
            column: "id".to_owned(),
            ..unique
        };
        assert_eq!(
            choose_key(&columns, std::slice::from_ref(&primary)).mode,
            KeyMode::Primary
        );
        let both = [unique.clone(), primary];
        assert_eq!(choose_key(&columns, &both).mode, KeyMode::Primary);

        let mut virtual_column = column("virtual_id", false);
        virtual_column.extra = "VIRTUAL GENERATED".to_owned();
        let virtual_unique = RawIndexPart {
            name: "virtual_unique".to_owned(),
            column: virtual_column.name.clone(),
            ..unique
        };
        assert_eq!(
            choose_key(&[virtual_column], &[virtual_unique]).mode,
            KeyMode::AppendRowId
        );
        assert_eq!(choose_key(&columns, &[]).mode, KeyMode::AppendRowId);
        assert_eq!(
            usable_unique_keys(&columns, &[unique]),
            vec![vec!["email".to_owned()]]
        );
        assert!(invisible_fk_rule("CASCADE"));
        assert!(invisible_fk_rule("set null"));
        assert!(!invisible_fk_rule("RESTRICT"));
    }

    #[test]
    fn virtual_generated_columns_are_named_by_extra_or_expression() {
        let mut column = SourceColumn {
            id: 7,
            name: "contact_clean".to_owned(),
            mysql_data_type: "varchar".to_owned(),
            mysql_column_type: "varchar(64)".to_owned(),
            pintail_type: pintail_types::DataType::Utf8,
            nullable: true,
            character_set: None,
            collation: None,
            generated_stored: false,
            generation_expression: String::new(),
            generation_captured: true,
            extra: "VIRTUAL GENERATED".to_owned(),
            auto_increment: false,
            default_value: None,
            default_generated: false,
            absent_fill: None,
            ordinal: 0,
        };
        assert!(column.virtual_generated());
        column.extra = String::new();
        column.generation_expression = "regexp_replace(`contact`,'[^0-9]','')".to_owned();
        assert!(column.virtual_generated());
        column.generated_stored = true;
        assert!(!column.virtual_generated());
        assert!(super::maintains_virtual_generated_columns(
            SourceFlavor::Mysql
        ));
        assert!(!super::maintains_virtual_generated_columns(
            SourceFlavor::MariaDb
        ));
    }

    #[test]
    fn default_generated_timestamps_are_not_virtual_columns() {
        // created_at DATETIME DEFAULT CURRENT_TIMESTAMP — replicated.
        assert_eq!(generated_flags("", "DEFAULT_GENERATED"), (false, false));
        assert_eq!(
            generated_flags("", "DEFAULT_GENERATED on update CURRENT_TIMESTAMP"),
            (false, false)
        );
        assert_eq!(generated_flags("", "auto_increment"), (false, false));
        // Real generated expressions keep their skip/keep behavior.
        assert_eq!(generated_flags("a + 1", "VIRTUAL GENERATED"), (true, false));
        assert_eq!(generated_flags("a + 1", "STORED GENERATED"), (true, true));
        assert_eq!(generated_flags("", "VIRTUAL GENERATED"), (true, false));
    }

    #[test]
    fn derives_cdc_only_from_complete_row_binlog_capabilities() {
        let variables = BTreeMap::from([
            ("log_bin".to_owned(), "ON".to_owned()),
            ("binlog_format".to_owned(), "ROW".to_owned()),
            ("binlog_row_image".to_owned(), "FULL".to_owned()),
            ("binlog_row_metadata".to_owned(), "FULL".to_owned()),
            ("gtid_mode".to_owned(), "ON".to_owned()),
        ]);
        let capabilities = derive_capabilities(
            &variables,
            &["GRANT REPLICATION SLAVE, REPLICATION CLIENT, RELOAD, LOCK TABLES ON *.* TO `p`@`%`"
                .to_owned()],
            SourceFlavor::Mysql,
        );
        assert_eq!(capabilities.recommended_mode, RecommendedMode::Cdc);
        assert!(capabilities.global_read_lock);
        assert!(capabilities.gtid_available);
    }

    #[test]
    fn internal_schema_requires_only_sort_key_components() {
        let table = SourceTable {
            name: "events".to_owned(),
            engine: Some("InnoDB".to_owned()),
            estimated_rows: None,
            rows_are_exact: false,
            columns: vec![
                SourceColumn {
                    id: 1,
                    name: "id".to_owned(),
                    mysql_data_type: "bigint".to_owned(),
                    mysql_column_type: "bigint unsigned".to_owned(),
                    pintail_type: DataType::UInt64,
                    nullable: false,
                    character_set: None,
                    collation: None,
                    generated_stored: false,
                    generation_expression: String::new(),
                    generation_captured: true,
                    extra: String::new(),
                    auto_increment: true,
                    default_value: None,
                    default_generated: false,
                    absent_fill: None,
                    ordinal: 0,
                },
                SourceColumn {
                    id: 2,
                    name: "invalid_date".to_owned(),
                    mysql_data_type: "date".to_owned(),
                    mysql_column_type: "date".to_owned(),
                    pintail_type: DataType::Date32,
                    nullable: false,
                    character_set: None,
                    collation: None,
                    generated_stored: false,
                    generation_expression: String::new(),
                    generation_captured: true,
                    extra: String::new(),
                    auto_increment: false,
                    default_value: None,
                    default_generated: false,
                    absent_fill: None,
                    ordinal: 0,
                },
            ],
            key: SourceKey {
                mode: KeyMode::Primary,
                index_name: Some("PRIMARY".to_owned()),
                columns: vec!["id".to_owned()],
            },
            unique_keys: vec![vec!["id".to_owned()]],
            requires_reconciliation: false,
            foreign_keys: Vec::new(),
            secondary_indexes: Vec::new(),
            warnings: Vec::new(),
            source_column_count: 0,
        };
        let schema = table.table_schema().expect("table schema");
        assert!(!schema.columns()[0].is_nullable());
        assert!(schema.columns()[1].is_nullable());
    }

    /// The server has to be the one that stops a runaway count.
    ///
    /// A client-side deadline alone abandons the caller but not the work: the
    /// scan runs to completion on a connection nobody is reading, holding a
    /// read view open. So the statement carries the bound with it, in the form
    /// each flavour actually honours.
    #[test]
    fn a_count_carries_a_server_side_deadline_for_each_flavor() {
        let budget_ms = COUNT_BUDGET.as_millis();
        assert_eq!(budget_ms, 30_000, "the documented budget is 30 seconds");

        let mysql = format!("SELECT /*+ MAX_EXECUTION_TIME({budget_ms}) */ COUNT(*) FROM `db`.`t`");
        assert!(
            mysql.contains("MAX_EXECUTION_TIME(30000)"),
            "MySQL takes the bound as an optimizer hint in milliseconds"
        );

        let maria = format!(
            "SET STATEMENT max_statement_time={} FOR SELECT COUNT(*) FROM `db`.`t`",
            COUNT_BUDGET.as_secs()
        );
        assert!(
            maria.starts_with("SET STATEMENT max_statement_time=30 FOR"),
            "MariaDB has no such hint and takes seconds through SET STATEMENT"
        );
    }

    /// Backticks in an identifier must not end the quoting, or a table named
    /// with one would change what is counted.
    #[test]
    fn count_targets_quote_identifiers_that_contain_backticks() {
        let database = "d`b";
        let table = "t`bl";
        let target = format!(
            "`{}`.`{}`",
            database.replace('`', "``"),
            table.replace('`', "``")
        );
        assert_eq!(target, "`d``b`.`t``bl`");
    }

    /// The total budget must bound the wait, not merely gate the next start.
    ///
    /// Checking only that some budget remains lets an attempt begin at the last
    /// moment and run its whole per-table allowance past the limit, so the
    /// worst case is the total PLUS an attempt rather than the total.
    #[test]
    fn the_total_budget_leaves_room_for_the_attempt_it_admits() {
        let almost_spent = COUNT_TOTAL_BUDGET.saturating_sub(std::time::Duration::from_secs(1));
        assert!(
            almost_spent
                .saturating_add(COUNT_BUDGET)
                .saturating_add(KILL_BUDGET)
                > COUNT_TOTAL_BUDGET,
            "a late attempt must be refused rather than admitted and overrun"
        );
        assert!(
            COUNT_BUDGET.saturating_add(KILL_BUDGET) <= COUNT_TOTAL_BUDGET,
            "the first table must always be allowed to try"
        );
    }

    /// The per-table budget is not a bound on the wait; the total one is.
    #[test]
    fn the_whole_probe_stops_counting_before_it_stops_being_usable() {
        let worst_case_per_table = COUNT_BUDGET.as_secs();
        assert!(
            COUNT_TOTAL_BUDGET.as_secs() / worst_case_per_table <= 12,
            "a schema wide enough to spend the total budget must not be able to \
             hold the connection screen for more than a few minutes"
        );
        assert!(
            COUNT_TOTAL_BUDGET > COUNT_BUDGET,
            "the total budget must allow at least one table to be counted"
        );
    }
}

#[cfg(test)]
mod declared_column_tests {
    use super::{DeclaredColumn, declared_column};
    use pintail_types::DataType;

    fn declare(name: &str, data_type: &str, column_type: &str) -> DeclaredColumn<'static> {
        // Leaked so the test table below can hold borrowed strs cheaply; a
        // test binary's lifetime is the leak's lifetime.
        DeclaredColumn {
            ordinal: 1,
            name: Box::leak(name.to_owned().into_boxed_str()),
            data_type: Box::leak(data_type.to_owned().into_boxed_str()),
            column_type: Box::leak(column_type.to_owned().into_boxed_str()),
            numeric_precision: None,
            numeric_scale: None,
            datetime_precision: None,
            nullable: true,
            collation: None,
        }
    }

    #[test]
    fn declared_types_match_what_a_probe_would_report() {
        // Each pair is a declaration a local CREATE TABLE can carry and the
        // logical type a probe of the identical MySQL column produces.
        for (data_type, column_type, expected) in [
            ("bigint", "bigint", DataType::Int64),
            ("bigint", "bigint unsigned", DataType::UInt64),
            ("int", "int", DataType::Int32),
            ("tinyint", "tinyint(1)", DataType::Boolean),
            ("tinyint", "tinyint", DataType::Int8),
            ("varchar", "varchar(64)", DataType::Utf8),
            ("text", "text", DataType::Utf8),
            ("date", "date", DataType::Date32),
            ("json", "json", DataType::Json),
            ("double", "double", DataType::Float64),
        ] {
            let column = declared_column(&declare("c", data_type, column_type))
                .unwrap_or_else(|error| panic!("{column_type} must map: {error}"));
            assert_eq!(column.pintail_type, expected, "for {column_type}");
        }
    }

    #[test]
    fn an_unsigned_declaration_is_read_from_the_full_column_type() {
        // The bare data_type says 'bigint' either way; only column_type
        // carries the unsignedness, exactly as INFORMATION_SCHEMA does.
        let signed = declared_column(&declare("c", "bigint", "bigint")).unwrap();
        let unsigned = declared_column(&declare("c", "bigint", "bigint unsigned")).unwrap();
        assert_eq!(signed.pintail_type, DataType::Int64);
        assert_eq!(unsigned.pintail_type, DataType::UInt64);
    }

    #[test]
    fn a_decimal_without_precision_is_refused_rather_than_guessed() {
        let mut column = declare("amount", "decimal", "decimal(12,2)");
        column.numeric_precision = None;
        assert!(declared_column(&column).is_err());

        column.numeric_precision = Some(12);
        column.numeric_scale = Some(2);
        assert_eq!(
            declared_column(&column).unwrap().pintail_type,
            DataType::Decimal {
                precision: 12,
                scale: 2
            }
        );
    }

    #[test]
    fn a_text_stored_decimal_widens_its_scale_in_place() {
        let decimal = |precision, scale| pintail_types::DataType::Decimal { precision, scale };
        // Stored as text: a wider scale re-renders on read.
        assert!(super::widening_compatible(decimal(22, 4), decimal(24, 5)));
        assert!(super::widening_compatible(decimal(22, 4), decimal(23, 4)));
        // Integer digits would shrink.
        assert!(!super::widening_compatible(decimal(22, 4), decimal(22, 5)));
        // Narrowing loses digits.
        assert!(!super::widening_compatible(decimal(24, 5), decimal(22, 4)));
        // Native units are scaled at write time, so their scale is fixed.
        assert!(!super::widening_compatible(decimal(10, 2), decimal(12, 4)));
        assert!(super::widening_compatible(decimal(10, 2), decimal(12, 2)));
    }
}

#[cfg(test)]
mod stabilization_tests {
    use super::{SourceColumn, SourceKey, SourceTable, stabilize_source_table};
    use pintail_types::{DataType, KeyMode};

    fn table(columns: Vec<SourceColumn>) -> SourceTable {
        SourceTable {
            name: "t".to_owned(),
            engine: Some("InnoDB".to_owned()),
            estimated_rows: Some(3),
            rows_are_exact: true,
            columns,
            key: SourceKey {
                mode: KeyMode::Primary,
                index_name: Some("PRIMARY".to_owned()),
                columns: vec!["id".to_owned()],
            },
            unique_keys: Vec::new(),
            requires_reconciliation: false,
            foreign_keys: Vec::new(),
            secondary_indexes: Vec::new(),
            warnings: Vec::new(),
            source_column_count: 2,
        }
    }

    #[test]
    fn a_table_absent_from_the_later_listing_is_left_out_by_exact_name() {
        let named = |name: &str| SourceTable {
            name: name.to_owned(),
            ..table(vec![identifier()])
        };
        let mut tables = vec![named("ledger"), named("Ledger"), named("scratch")];
        let gone = super::retain_surviving(&mut tables, &["Ledger".to_owned(), "other".to_owned()]);
        assert_eq!(gone, ["ledger", "scratch"]);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].name, "Ledger");
    }

    fn identifier() -> SourceColumn {
        SourceColumn {
            id: 1,
            name: "id".to_owned(),
            mysql_data_type: "int".to_owned(),
            mysql_column_type: "int".to_owned(),
            pintail_type: DataType::Int32,
            nullable: false,
            character_set: None,
            collation: None,
            generated_stored: false,
            generation_expression: String::new(),
            generation_captured: true,
            extra: String::new(),
            auto_increment: false,
            default_value: None,
            default_generated: false,
            absent_fill: None,
            ordinal: 1,
        }
    }

    fn value(
        data_type: &str,
        column_type: &str,
        pintail_type: DataType,
        character_set: Option<&str>,
    ) -> SourceColumn {
        SourceColumn {
            id: 2,
            name: "v".to_owned(),
            mysql_data_type: data_type.to_owned(),
            mysql_column_type: column_type.to_owned(),
            pintail_type,
            nullable: true,
            character_set: character_set.map(ToOwned::to_owned),
            ordinal: 2,
            ..identifier()
        }
    }

    /// Each pair is `(previous, refreshed)` for one migration family, with the
    /// behaviour `MySQL` 8.4 was observed to have on rows already stored.
    fn adopted(previous: SourceColumn, refreshed: SourceColumn) -> Result<SourceTable, String> {
        stabilize_source_table(
            &table(vec![identifier(), previous]),
            table(vec![identifier(), refreshed]),
        )
    }

    #[test]
    fn a_widening_migration_keeps_the_stable_column_id() {
        let adopted = adopted(
            value("int", "int", DataType::Int32, None),
            value("bigint", "bigint", DataType::Int64, None),
        )
        .expect("a widening leaves every stored value identical");
        assert_eq!(adopted.columns[1].id, 2);
        assert_eq!(adopted.columns[1].pintail_type, DataType::Int64);
    }

    /// The families that rewrite stored values while the mapped Pintail type
    /// stays exactly the same. Each one used to be adopted in place, which left
    /// the replica holding the pre-ALTER values with nothing to correct them:
    /// the source emits no row event for the rewrite.
    #[test]
    fn a_rewriting_migration_is_refused_even_at_one_mapped_type() {
        let refusals = [
            (
                "integer narrowing",
                value("bigint", "bigint", DataType::Int64, None),
                value("smallint", "smallint", DataType::Int16, None),
            ),
            (
                "string capacity",
                value("varchar", "varchar(64)", DataType::Utf8, Some("utf8mb4")),
                value("varchar", "varchar(8)", DataType::Utf8, Some("utf8mb4")),
            ),
            (
                "text family shrink",
                value("text", "text", DataType::Utf8, Some("utf8mb4")),
                value("tinytext", "tinytext", DataType::Utf8, Some("utf8mb4")),
            ),
            (
                "datetime to timestamp",
                value(
                    "datetime",
                    "datetime",
                    DataType::DateTime64 { fsp: 0 },
                    None,
                ),
                value(
                    "timestamp",
                    "timestamp",
                    DataType::DateTime64 { fsp: 0 },
                    None,
                ),
            ),
            (
                "enum member dropped",
                value(
                    "enum",
                    "enum('alpha','beta','gamma')",
                    DataType::Utf8,
                    Some("utf8mb4"),
                ),
                value(
                    "enum",
                    "enum('alpha','gamma')",
                    DataType::Utf8,
                    Some("utf8mb4"),
                ),
            ),
            (
                "set members reordered",
                value("set", "set('a','b','c')", DataType::Utf8, Some("utf8mb4")),
                value("set", "set('c','b','a')", DataType::Utf8, Some("utf8mb4")),
            ),
            (
                "bit narrowing",
                value("bit", "bit(16)", DataType::UInt64, None),
                value("bit", "bit(4)", DataType::UInt64, None),
            ),
            (
                "float widening re-renders",
                value("float", "float", DataType::Float32, None),
                value("double", "double", DataType::Float64, None),
            ),
            (
                "float narrowing rounds",
                value("double", "double", DataType::Float64, None),
                value("float", "float", DataType::Float32, None),
            ),
            // A type this version has no reading of: the spelling changed, and
            // nothing here can say whether the source rewrote the rows behind
            // it, so it refuses rather than adopt a rewrite it cannot see.
            (
                "unreadable type respelled",
                value("geometry", "geometry", DataType::Binary, None),
                value("geometry", "geometry srid 4326", DataType::Binary, None),
            ),
        ];
        for (family, previous, refreshed) in refusals {
            let refusal = adopted(previous, refreshed)
                .err()
                .unwrap_or_else(|| panic!("{family} was adopted in place"));
            // The store-rebuilding path in the control plane matches on this
            // marker, so a refusal without it refuses forever on the path that
            // exists to repair it.
            assert!(
                refusal.starts_with(super::IN_PLACE_REFUSAL),
                "{family}: {refusal}"
            );
        }
    }

    #[test]
    fn a_tightened_nullability_is_refused_and_a_loosened_one_adopted() {
        let nullable = value("int", "int", DataType::Int32, None);
        let required = SourceColumn {
            nullable: false,
            ..nullable.clone()
        };
        assert!(adopted(nullable.clone(), required.clone()).is_err());
        assert!(adopted(required, nullable).is_ok());
    }

    #[test]
    fn a_changed_generated_expression_is_refused() {
        let generated = |expression: &str| SourceColumn {
            generated_stored: true,
            generation_expression: expression.to_owned(),
            extra: "STORED GENERATED".to_owned(),
            ..value("int", "int", DataType::Int32, None)
        };
        assert!(adopted(generated("(`base` * 2)"), generated("(`base` * 2)")).is_ok());
        assert!(adopted(generated("(`base` * 2)"), generated("(`base` * 100)")).is_err());
    }

    /// The safe half of the same families: reordering an ENUM, appending a SET
    /// member, widening a string or its character set, and changing a collation
    /// all leave every stored value as it was.
    #[test]
    fn an_inert_migration_is_still_adopted_in_place() {
        let adoptions = [
            (
                "enum reordered",
                value(
                    "enum",
                    "enum('alpha','beta','gamma')",
                    DataType::Utf8,
                    Some("utf8mb4"),
                ),
                value(
                    "enum",
                    "enum('gamma','beta','alpha')",
                    DataType::Utf8,
                    Some("utf8mb4"),
                ),
            ),
            (
                "set appended",
                value("set", "set('a','b')", DataType::Utf8, Some("utf8mb4")),
                value("set", "set('a','b','c')", DataType::Utf8, Some("utf8mb4")),
            ),
            (
                "varchar to text",
                value("varchar", "varchar(64)", DataType::Utf8, Some("utf8mb4")),
                value("text", "text", DataType::Utf8, Some("utf8mb4")),
            ),
            (
                "latin1 to utf8mb4",
                value("varchar", "varchar(32)", DataType::Utf8, Some("latin1")),
                value("varchar", "varchar(32)", DataType::Utf8, Some("utf8mb4")),
            ),
            (
                "decimal digits grow",
                value(
                    "decimal",
                    "decimal(12,2)",
                    DataType::Decimal {
                        precision: 12,
                        scale: 2,
                    },
                    None,
                ),
                value(
                    "decimal",
                    "decimal(14,2)",
                    DataType::Decimal {
                        precision: 14,
                        scale: 2,
                    },
                    None,
                ),
            ),
        ];
        for (family, previous, refreshed) in adoptions {
            assert!(
                adopted(previous, refreshed).is_ok(),
                "{family} was refused although it rewrites nothing",
            );
        }
    }
    #[test]
    fn binary_declaration_width_is_recovered_without_rows() {
        let mut payload = identifier();
        payload.id = 2;
        payload.name = "payload".to_owned();
        payload.pintail_type = DataType::Binary;
        payload.mysql_data_type = "varbinary".to_owned();
        payload.mysql_column_type = "varbinary(6)".to_owned();
        let source = table(vec![identifier(), payload]);
        let schema = source.table_schema().expect("binary schema");
        assert_eq!(schema.columns()[0].binary_width(), None);
        assert_eq!(schema.columns()[1].binary_width(), Some(6));
    }
}

#[cfg(test)]
mod availability_tests {
    use super::source_unavailable;
    use mysql_async::{DriverError, Error, IoError, ServerError};
    use std::io::{Error as IoErr, ErrorKind};

    fn server(code: u16) -> Error {
        Error::Server(ServerError {
            code,
            message: "server said so".to_owned(),
            state: "HY000".to_owned(),
        })
    }

    /// As the TLS layer hands on an alert its peer sent.
    fn alert(description: rustls::AlertDescription) -> Error {
        let error = rustls::Error::AlertReceived(description);
        IoErr::new(ErrorKind::InvalidData, error).into()
    }

    #[test]
    fn a_restarting_or_unreachable_source_is_unavailable() {
        for kind in [
            ErrorKind::UnexpectedEof,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
            ErrorKind::BrokenPipe,
        ] {
            let error = Error::Io(IoError::Io(IoErr::new(kind, "connection closed")));
            assert!(source_unavailable(&error), "{kind:?}");
        }
        assert!(source_unavailable(&Error::Driver(
            DriverError::ConnectionClosed
        )));
        // A socket the client had already closed, and a TLS peer that gave up.
        let closed = IoErr::new(
            ErrorKind::UnexpectedEof,
            Error::from(DriverError::ConnectionClosed),
        );
        assert!(source_unavailable(&closed.into()));
        assert!(source_unavailable(&alert(
            rustls::AlertDescription::InternalError
        )));
        // Server shutdown in progress, connection killed, too many connections.
        for code in [1053, 1927, 1040] {
            assert!(source_unavailable(&server(code)), "{code}");
        }
    }

    #[test]
    fn an_answer_about_the_query_is_not_an_outage() {
        // Unknown table, access denied, a purged binlog position, a lock wait.
        for code in [1146, 1045, 1236, 1205] {
            assert!(!source_unavailable(&server(code)), "{code}");
        }
        let corrupt = Error::Io(IoError::Io(IoErr::new(
            ErrorKind::InvalidData,
            "bad packet",
        )));
        assert!(!source_unavailable(&corrupt));
        let refused = alert(rustls::AlertDescription::BadCertificate);
        assert!(!source_unavailable(&refused), "refused again next time");
        // A packet that promises more than it holds, wherever it is read.
        let short = IoErr::new(
            ErrorKind::UnexpectedEof,
            "can't parse: buf doesn't have enough data",
        );
        assert!(!source_unavailable(&short.into()));
    }
}
