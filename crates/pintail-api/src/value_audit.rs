//! Replicated tables that may hold values change capture stored wrong
//! before the decoder fixes of copy generation 1
//! ([`pintail_meta::COPY_GENERATION`]).
//!
//! Two decoding defects stored a streamed value wrong while the copy stored
//! the same value right: a negative signed `MEDIUMINT` arrived 2^24 too
//! high, and a `BINARY(n)` value lost its trailing zero bytes. Only rows a
//! stream inserted or updated after the copy are affected, so a table is a
//! candidate when all of these hold:
//!
//! - its schema - the one Pintail stores and the decoder reads, which is
//!   where a signed `MEDIUMINT` gets its sign under minimal row metadata -
//!   has a column of either type;
//! - its copy was not completed by a binary with the fixes
//!   (`copy_generation` below 1);
//! - it replicates by change capture, not polling, which reads values as
//!   text;
//! - its files show a change applied since its copy
//!   ([`pintail_store::changes_applied_at_rest`]).
//!
//! The remedy is a resync of the table; nothing here starts one. A resync
//! records the current generation, which is what clears the advice.
//!
//! A second shape is named the same way. A `NOT NULL` column added in
//! place without a default holds the type's implicit value (0, the empty
//! string, the zero date) in every row the source already had; a binary
//! older than 0.1.8 recorded no fill for it, so those rows read NULL, and
//! merges since have stored that NULL. A table is a candidate when its
//! schema has a `NOT NULL` column with no recorded fill that its first
//! recorded schema lacked, and a published segment holds a live row that
//! reads NULL for it. A resync stores the source's values, which clears it.
//!
//! A third is the copy's own. Before copy generation 2 a source was read in
//! the time zone and character set its server starts a session in: where
//! that is not UTC a copied `TIMESTAMP` is off by the difference, and where
//! it is not utf8mb4 a copied text can hold `?` for what the set lacks. The
//! source is asked once after the upgrade; polling compares its tables in
//! full by itself, so only change capture is advised.
//!
//! A fourth are rows a copy passed over. Before 0.1.9 a copy asked for the
//! next page of a table with an ENUM or a SET in its key by the label's text,
//! where the source sorts by its place in the declaration. The copy's journal
//! says where its pages ended; a table such a release copied is a candidate
//! when a page ended on a label with another after it in the declaration that
//! is not after it as text. Which of its declarations it was copied under is
//! not recorded, so any it has had counts.
//!
//! A fifth goes on: a stream that reads the text of a table in another
//! character set than the source writes it in ([`crate::stream_charsets`]).
//! The source has to be asked for it, so no start names it, but the first
//! cycles after it do.

use std::path::Path;

use pintail_meta::{DatabaseRecord, MetaStore, TableRecord};
use pintail_probe::{ProbeReport, SourceColumn};
use serde::Serialize;

/// The release whose binary first records a copy's generation.
const FIXED_IN: &str = "0.1.7-rc3";

/// The release whose binary first records the fill of a column added in
/// place.
const FILL_RECORDED_IN: &str = "0.1.8";

/// The release whose binary first copies a table with labels in its key in the
/// order its source has.
const PAGED_IN_ORDER_IN: &str = "0.1.9";

/// The copy generation from which a stream's values are decoded right.
const DECODED_RIGHT: u32 = 1;

/// The copy generation from which a source is read in UTC and utf8mb4.
const READ_RIGHT: u32 = 2;

/// The copy generation from which a copy passes over no label of a key.
const PAGED_IN_ORDER: u32 = 3;

/// One decoding defect a column's declared type exposed it to.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ValueDefect {
    /// A negative signed `MEDIUMINT` stored 2^24 (16777216) too high.
    NegativeMediumint,
    /// A `BINARY(n)` value stored without its trailing zero bytes.
    BinaryTrailingZeros,
    /// A `NOT NULL` column added in place before fills were recorded: rows
    /// stored before it read NULL instead of the type's implicit value.
    NotNullReadAsNull,
    /// A `TIMESTAMP` copied in the source's own time zone.
    CopiedInServerZone,
    /// Text copied in the source's own character set.
    CopiedInServerCharset,
    /// Rows under labels of the key that the copy passed over.
    RowsPassedOver,
    /// Text that the stream reads in another character set than the source
    /// writes it in: see [`crate::stream_charsets`].
    StreamedInOtherCharset,
}

impl ValueDefect {
    const fn copied(self) -> bool {
        matches!(self, Self::CopiedInServerZone | Self::CopiedInServerCharset)
    }

    fn of(column: &SourceColumn) -> Option<Self> {
        if column.mysql_data_type.eq_ignore_ascii_case("mediumint") {
            let unsigned = column
                .mysql_column_type
                .to_ascii_lowercase()
                .contains("unsigned");
            return (!unsigned).then_some(Self::NegativeMediumint);
        }
        column
            .mysql_data_type
            .eq_ignore_ascii_case("binary")
            .then_some(Self::BinaryTrailingZeros)
    }

    const fn declared(self) -> &'static str {
        match self {
            Self::NegativeMediumint => "signed MEDIUMINT",
            Self::BinaryTrailingZeros => "BINARY(n)",
            Self::NotNullReadAsNull => "NOT NULL, added in place",
            Self::CopiedInServerZone => "TIMESTAMP",
            Self::CopiedInServerCharset | Self::StreamedInOtherCharset => "text",
            Self::RowsPassedOver => "ENUM or SET, in the key",
        }
    }

    const fn effect(self) -> &'static str {
        match self {
            Self::NegativeMediumint => "a negative signed MEDIUMINT was stored 16777216 too high",
            Self::BinaryTrailingZeros => "a BINARY(n) value lost its trailing zero bytes",
            Self::NotNullReadAsNull | Self::RowsPassedOver | Self::StreamedInOtherCharset => "",
            Self::CopiedInServerZone => {
                "a TIMESTAMP was stored in the source's time zone instead of UTC"
            }
            Self::CopiedInServerCharset => {
                "a character the source's default character set lacks was stored as ?"
            }
        }
    }

    const fn streamed(self) -> bool {
        matches!(self, Self::NegativeMediumint | Self::BinaryTrailingZeros)
    }
}

/// A column whose streamed values may be wrong.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct AffectedColumn {
    pub(crate) name: String,
    pub(crate) defect: ValueDefect,
}

/// A table to resync, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SuspectTable {
    pub(crate) database_id: String,
    pub(crate) database_name: String,
    pub(crate) table: String,
    pub(crate) columns: Vec<AffectedColumn>,
}

/// What the table status reports for a suspect table.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ResyncAdvice {
    pub(crate) reason: &'static str,
    pub(crate) columns: Vec<AffectedColumn>,
}

impl SuspectTable {
    pub(crate) fn advice(&self) -> ResyncAdvice {
        let streamed = self.columns.iter().any(|column| column.defect.streamed());
        let copied = self.columns.iter().any(|column| column.defect.copied());
        let unfilled = self
            .columns
            .iter()
            .any(|column| column.defect == ValueDefect::NotNullReadAsNull);
        let passed_over = self
            .columns
            .iter()
            .all(|column| column.defect == ValueDefect::RowsPassedOver);
        let garbled =
            |column: &AffectedColumn| column.defect == ValueDefect::StreamedInOtherCharset;
        ResyncAdvice {
            reason: match (streamed, unfilled, copied) {
                _ if passed_over => "copy_passed_rows_over",
                _ if self.columns.iter().all(garbled) => "streamed_in_another_character_set",
                _ if self.columns.iter().any(garbled) => "values_stored_wrong_before_upgrade",
                (true, false, false) => "stream_values_before_decoder_fixes",
                (false, false, true) => "copied_in_the_sources_own_defaults",
                (false, _, false) => "added_column_read_as_null",
                _ => "values_stored_wrong_before_upgrade",
            },
            columns: self.columns.clone(),
        }
    }

    /// The warning logged for this table at startup. Names, never values.
    pub(crate) fn warning(&self) -> String {
        let columns = self
            .columns
            .iter()
            .map(|column| format!("{} ({})", column.name, column.defect.declared()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut effects = Vec::new();
        for column in &self.columns {
            if column.defect.streamed() && !effects.contains(&column.defect.effect()) {
                effects.push(column.defect.effect());
            }
        }
        let mut causes = Vec::new();
        if !effects.is_empty() {
            causes.push(format!(
                "rows inserted or updated through change capture by a binary older than \
                 {FIXED_IN} may be stored wrong ({}); rows copied by a snapshot are right",
                effects.join("; ")
            ));
        }
        let mut copied = Vec::new();
        for column in &self.columns {
            if column.defect.copied() && !copied.contains(&column.defect.effect()) {
                copied.push(column.defect.effect());
            }
        }
        if !copied.is_empty() {
            causes.push(format!(
                "rows copied by a binary older than {FILL_RECORDED_IN} may be stored wrong ({})",
                copied.join("; ")
            ));
        }
        if self
            .columns
            .iter()
            .any(|column| column.defect == ValueDefect::NotNullReadAsNull)
        {
            causes.push(format!(
                "rows the source held when a NOT NULL column was added without a default \
                 hold the type's implicit value there (0, the empty string, the zero date), \
                 but a binary older than {FILL_RECORDED_IN} recorded no fill for it and they \
                 read NULL"
            ));
        }
        if self
            .columns
            .iter()
            .any(|column| column.defect == ValueDefect::RowsPassedOver)
        {
            causes.push(format!(
                "a binary older than {PAGED_IN_ORDER_IN} copied it in several pages and can have \
                 passed over rows under some labels of its key: they are missing here"
            ));
        }
        if self
            .columns
            .iter()
            .any(|column| column.defect == ValueDefect::StreamedInOtherCharset)
        {
            causes.push(format!(
                "the source converted it to another character set and the change was not \
                 recorded here, as by a binary older than {FILL_RECORDED_IN}: text written since \
                 is stored garbled, and goes on being so"
            ));
        }
        format!(
            "replication.resync_advised database={} ({}) table={} columns={columns}: {}. \
             Resync this table to repair it: its Resync action in the dashboard, or \
             POST /api/databases/{}/tables/{}/resync",
            self.database_name,
            self.database_id,
            self.table,
            causes.join("; "),
            self.database_id,
            self.table,
        )
    }

    /// Logs the warning, where it is about text in another character set. The
    /// others were said at startup.
    pub(crate) fn warn_of_character_sets(mut self) {
        self.columns
            .retain(|column| column.defect == ValueDefect::StreamedInOtherCharset);
        if !self.columns.is_empty() {
            pintail_log::log_warn!("{}", self.warning());
        }
    }
}

/// The summary logged after the per-table warnings, when there are any.
pub(crate) fn summary(count: usize) -> String {
    format!(
        "replication.resync_advised {count} replicated table(s) may hold values an older \
         binary stored wrong, each named above; resync them to repair. A table warns until \
         it is copied again, including one copied by {FIXED_IN} itself, which did not record \
         the binary that copied it"
    )
}

/// Every suspect table of `database`, in name order.
///
/// # Errors
///
/// Returns an error when the metadata cannot be read.
pub(crate) fn suspect_tables(
    data_dir: &Path,
    metadata: &MetaStore,
    database: &DatabaseRecord,
) -> anyhow::Result<Vec<SuspectTable>> {
    // A local database is written through the wire, never streamed; a
    // polling one reads values as text.
    let mode = database
        .effective_mode
        .as_deref()
        .unwrap_or(database.mode.as_str());
    if database.kind != "replicated" || mode == "polling" {
        return Ok(Vec::new());
    }
    let mut probe: Option<Option<ProbeReport>> = None;
    let root = data_dir.join("databases").join(&database.id).join("tables");
    let mut suspects = Vec::new();
    // Until the source has been asked nothing is known, and nothing said.
    let recorded = metadata
        .setting(&defaults_key(&database.id))?
        .unwrap_or_else(|| "agree".to_owned());
    for table in metadata.tables(&database.id)? {
        if !may_hold_wrong_values(&table) {
            continue;
        }
        let probed = |probe: &mut Option<Option<ProbeReport>>| {
            let report = probe.get_or_insert_with(|| {
                let json = database.probe_json.as_deref();
                json.and_then(|json| serde_json::from_str(json).ok())
            });
            report.as_ref().and_then(|report| {
                let mut tables = report.tables.iter();
                tables
                    .find(|source| report.names().same(&source.name, &table.name))
                    .map(|source| source.columns.clone())
            })
        };
        let directory = crate::snapshot::table_directory(&root, &table.name);
        let history = metadata.schema_history(&database.id, &table.name)?;
        let mut affected = unfilled_columns_read_as_null(&history, &directory);
        let read_otherwise = recorded != "agree" && table.copy_generation < READ_RIGHT;
        let columns = match history.last() {
            _ if !may_hold_stream_values(&table) && !read_otherwise => Some(Vec::new()),
            // The status page asks this on every refresh: a schema that
            // names neither type anywhere is not decoded at all.
            Some(record) if !read_otherwise && !mentions_affected_type(&record.columns_json) => {
                Some(Vec::new())
            }
            Some(record) => serde_json::from_str::<Vec<SourceColumn>>(&record.columns_json).ok(),
            None => probed(&mut probe),
        };
        let columns = columns.unwrap_or_default();
        if table.copy_generation < PAGED_IN_ORDER {
            // The status page asks this on every refresh: only what names such
            // a type is decoded.
            let mut declared = history
                .iter()
                .map(|record| record.columns_json.as_str())
                .filter(|json| json.contains("\"enum\"") || json.contains("\"set\""))
                .filter_map(|json| serde_json::from_str::<Vec<SourceColumn>>(json).ok())
                .collect::<Vec<_>>();
            if history.is_empty() {
                declared.extend(probed(&mut probe));
            }
            affected.extend(labels_passed_over(metadata, &table, &declared)?);
        }
        affected.extend(columns_copied_in(&recorded, &columns));
        let streamed = columns
            .into_iter()
            .filter(|_| may_hold_stream_values(&table))
            .filter_map(|column| {
                ValueDefect::of(&column).map(|defect| AffectedColumn {
                    name: column.name,
                    defect,
                })
            })
            .collect::<Vec<_>>();
        // A file that cannot be read cannot clear the table.
        if !streamed.is_empty()
            && pintail_store::changes_applied_at_rest(&directory).unwrap_or(true)
        {
            affected.splice(0..0, streamed);
        }
        let garbled =
            crate::stream_charsets::read_wrong(data_dir, &database.id, &table.name, &history);
        affected.extend(garbled.into_iter().map(|name| AffectedColumn {
            name,
            defect: ValueDefect::StreamedInOtherCharset,
        }));
        if affected.is_empty() {
            continue;
        }
        suspects.push(SuspectTable {
            database_id: database.id.clone(),
            database_name: database.name.clone(),
            table: table.name,
            columns: affected,
        });
    }
    Ok(suspects)
}

/// The ENUM and SET columns of the table's key under which its copy can have
/// passed rows over, under any of the declarations it has had.
fn labels_passed_over(
    metadata: &MetaStore,
    table: &TableRecord,
    declared: &[Vec<SourceColumn>],
) -> anyhow::Result<Vec<AffectedColumn>> {
    let key = table.primary_key_json.as_deref();
    let Some(key) = key.and_then(|json| serde_json::from_str::<Vec<String>>(json).ok()) else {
        return Ok(Vec::new());
    };
    let labelled = declared
        .iter()
        .flat_map(|columns| key.iter().enumerate().map(move |key| (columns, key)))
        .filter_map(|(columns, (at, name))| {
            let mut columns = columns.iter();
            let column = columns.find(|column| column.name.eq_ignore_ascii_case(name))?;
            let kind = column.mysql_data_type.to_ascii_lowercase();
            let labels = matches!(kind.as_str(), "enum" | "set")
                .then(|| pintail_types::declaration_labels(&column.mysql_column_type, &kind))??;
            Some((at, column, kind, labels))
        })
        .collect::<Vec<_>>();
    if labelled.is_empty() {
        return Ok(Vec::new());
    }
    let mut chunks = metadata.snapshot_chunks(&table.database_id, &table.name)?;
    // Nothing was asked for after a last page that was not full.
    let full = match chunks.as_slice() {
        [] => return Ok(Vec::new()),
        [_] => pintail_snapshot::SnapshotOptions::default().chunk_rows as u64,
        [first, ..] => first.rows,
    };
    chunks.pop_if(|last| last.rows < full);
    let ends = chunks
        .iter()
        .filter_map(|chunk| chunk.hi_key_json.as_deref())
        .filter_map(|json| serde_json::from_str::<Vec<serde_json::Value>>(json).ok())
        .collect::<Vec<_>>();
    let passed = |at: usize, column: &SourceColumn, kind: &str, labels: &[String]| {
        ends.iter().any(|end| {
            // With its number beside it the copy went by that.
            let label = end.get(at).filter(|value| value.get("number").is_none());
            let label = label.and_then(|value| value.get("bytes_hex")?.as_str());
            label.is_some_and(|label| {
                if kind == "set" {
                    // Members with one another sort by no text.
                    return labels.len() > 1;
                }
                let collation = column.collation.as_deref();
                labels
                    .iter()
                    .position(|declared| hex(declared) == label)
                    .is_some_and(|at| {
                        let (label, after) = (&labels[at], &labels[at + 1..]);
                        after
                            .iter()
                            .any(|later| !surely_after(later, label, collation))
                    })
            })
        })
    };
    let mut affected = Vec::<AffectedColumn>::new();
    for (at, column, kind, labels) in &labelled {
        if affected.iter().all(|other| other.name != column.name)
            && passed(*at, column, kind, labels)
        {
            affected.push(AffectedColumn {
                name: column.name.clone(),
                defect: ValueDefect::RowsPassedOver,
            });
        }
    }
    Ok(affected)
}

/// Text as the copy's journal has it.
fn hex(text: &str) -> String {
    use std::fmt::Write as _;
    text.bytes().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// Whether `label` sorts after `other` as text: it goes on where the other
/// ends, or has the greater letter or digit in the first place where they
/// differ. A binary collation has the capital letters before all others, and
/// where none is known both orders have to say so.
fn surely_after(label: &str, other: &str, collation: Option<&str>) -> bool {
    let after = |binary: bool| {
        let same = |one: char, two: char| {
            if binary {
                one == two
            } else {
                one.eq_ignore_ascii_case(&two)
            }
        };
        let mut others = other.chars();
        for one in label.chars() {
            let Some(two) = others.next() else {
                return true;
            };
            if !same(one, two) {
                return one.is_ascii_alphanumeric()
                    && two.is_ascii_alphanumeric()
                    && if binary {
                        one > two
                    } else {
                        one.to_ascii_lowercase() > two.to_ascii_lowercase()
                    };
            }
        }
        false
    };
    match collation.map(str::to_ascii_lowercase) {
        Some(name) => after(name == "binary" || name.ends_with("_bin")),
        None => after(true) && after(false),
    }
}

fn mentions_affected_type(columns_json: &str) -> bool {
    let lower = columns_json.to_ascii_lowercase();
    lower.contains("mediumint") || lower.contains("binary")
}

/// Whether a table's rows can be advised at all: an owed copy replaces
/// every row before the table answers again; excluded tables are not
/// replicated and polled ones read text; a table whose source dropped it
/// keeps its rows but cannot be resynced.
fn may_hold_wrong_values(table: &TableRecord) -> bool {
    !table.copy_pending
        && !matches!(table.state.as_str(), "excluded" | "polling")
        && table.orphaned_at.is_none()
}

/// Whether a table's rows may include ones a stream decoded before the
/// fixes, as far as its control-plane record can say.
fn may_hold_stream_values(table: &TableRecord) -> bool {
    table.copy_generation < DECODED_RIGHT
}

fn defaults_key(database_id: &str) -> String {
    format!("source_defaults:{database_id}")
}

/// The columns of a table copied by an older binary that its source's own
/// defaults, as recorded after the upgrade, can have changed.
fn columns_copied_in(recorded: &str, columns: &[SourceColumn]) -> Vec<AffectedColumn> {
    let (zone, charset) = recorded.split_once(',').unwrap_or((recorded, ""));
    columns
        .iter()
        .filter_map(|column| {
            let defect = if zone == "zone"
                && column.mysql_data_type.eq_ignore_ascii_case("timestamp")
            {
                ValueDefect::CopiedInServerZone
            } else if !charset.is_empty()
                && (column.mysql_data_type.eq_ignore_ascii_case("json")
                    || column
                        .character_set
                        .as_deref()
                        // A set holds every character of its own columns.
                        .is_some_and(|set| {
                            !set.eq_ignore_ascii_case("ascii") && !set.eq_ignore_ascii_case(charset)
                        }))
            {
                ValueDefect::CopiedInServerCharset
            } else {
                return None;
            };
            Some(AffectedColumn {
                name: column.name.clone(),
                defect,
            })
        })
        .collect()
}

/// Whether [`settle_after_upgrade`] has been done for a database.
///
/// # Errors
///
/// Returns an error when the metadata cannot be read.
pub(crate) fn asked_after_upgrade(metadata: &MetaStore, database_id: &str) -> anyhow::Result<bool> {
    Ok(metadata.setting(&defaults_key(database_id))?.is_some())
}

/// Records what a source's own defaults are, the first time a binary that
/// no longer reads in them sees it, and names the tables an older one may
/// have copied wrong. Said once; the table status goes on saying it.
///
/// # Errors
///
/// Returns an error when the metadata cannot be read or written.
pub(crate) fn settle_after_upgrade(
    data_dir: &Path,
    metadata: &MetaStore,
    database: &DatabaseRecord,
    defaults: &crate::dsn::SourceDefaults,
) -> anyhow::Result<()> {
    if asked_after_upgrade(metadata, &database.id)? {
        return Ok(());
    }
    let recorded = if defaults.agree() {
        "agree".to_owned()
    } else {
        format!(
            "{},{}",
            if defaults.other_zone { "zone" } else { "" },
            defaults.other_charset.as_deref().unwrap_or_default()
        )
    };
    metadata.set_setting(&defaults_key(&database.id), &recorded)?;
    let suspects = suspect_tables(data_dir, metadata, database);
    if suspects.is_err() {
        // Said by the next cycle instead.
        metadata.delete_setting(&defaults_key(&database.id))?;
    }
    for mut suspect in suspects? {
        suspect.columns.retain(|column| column.defect.copied());
        if !suspect.columns.is_empty() {
            pintail_log::log_warn!("{}", suspect.warning());
        }
    }
    Ok(())
}

/// The `NOT NULL` columns of the table's current schema that its first
/// recorded schema lacked and that carry no fill, whose stored rows read
/// NULL somewhere. A column a newer binary added in place carries its fill;
/// one added before fills were recorded does not, and a NULL in it is a
/// value the source cannot hold. A file that cannot be read proves nothing.
fn unfilled_columns_read_as_null(
    history: &[pintail_meta::SchemaHistoryRecord],
    directory: &Path,
) -> Vec<AffectedColumn> {
    let (Some(first), Some(last)) = (history.first(), history.last()) else {
        return Vec::new();
    };
    if first.version == last.version {
        return Vec::new();
    }
    let parse = |json: &str| serde_json::from_str::<Vec<SourceColumn>>(json).ok();
    let (Some(first), Some(last)) = (parse(&first.columns_json), parse(&last.columns_json)) else {
        return Vec::new();
    };
    let candidates = last
        .into_iter()
        .filter(|column| {
            !column.nullable
                && column.absent_fill.is_none()
                && !first.iter().any(|original| original.id == column.id)
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Vec::new();
    }
    let ids = candidates
        .iter()
        .map(|column| column.id)
        .collect::<Vec<_>>();
    let Ok(holding_null) = pintail_store::columns_with_null_rows_at_rest(directory, &ids) else {
        return Vec::new();
    };
    candidates
        .into_iter()
        .filter(|column| holding_null.contains(&column.id))
        .map(|column| AffectedColumn {
            name: column.name,
            defect: ValueDefect::NotNullReadAsNull,
        })
        .collect()
}

/// Logs one warning per suspect table across every database, then a
/// summary when there was any. Returns how many tables it named.
pub(crate) fn warn_at_startup(data_dir: &Path, metadata: &MetaStore) -> usize {
    let databases = match metadata.databases() {
        Ok(databases) => databases,
        Err(error) => {
            pintail_log::log_error!(
                "replication.resync_advised could not list databases: {error:#}"
            );
            return 0;
        }
    };
    let mut count = 0;
    for database in databases {
        match suspect_tables(data_dir, metadata, &database) {
            Ok(suspects) => {
                for mut suspect in suspects {
                    suspect.columns.retain(|column| !column.defect.copied());
                    if !suspect.columns.is_empty() {
                        pintail_log::log_warn!("{}", suspect.warning());
                        count += 1;
                    }
                }
            }
            Err(error) => pintail_log::log_error!(
                database = &database.id;
                "replication.resync_advised could not check database {}: {error:#}",
                database.id
            ),
        }
    }
    if count > 0 {
        pintail_log::log_warn!("{}", summary(count));
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use pintail_store::{StoreOptions, TableStore};
    use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

    const DB: &str = "db-1";

    fn column(id: u32, name: &str, data_type: &str, column_type: &str) -> SourceColumn {
        SourceColumn {
            id,
            name: name.to_owned(),
            mysql_data_type: data_type.to_owned(),
            mysql_column_type: column_type.to_owned(),
            pintail_type: DataType::Int64,
            nullable: true,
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
            ordinal: id,
        }
    }

    struct Fixture {
        directory: tempfile::TempDir,
        metadata: MetaStore,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let metadata = MetaStore::open(&directory.path().join("pintail-meta.db")).unwrap();
            metadata
                .upsert_database(DB, "inventory", b"secret", "2026-10-03T00:00:00Z")
                .unwrap();
            Self {
                directory,
                metadata,
            }
        }

        fn store_directory(&self, table: &str) -> std::path::PathBuf {
            crate::snapshot::table_directory(
                &self
                    .directory
                    .path()
                    .join("databases")
                    .join(DB)
                    .join("tables"),
                table,
            )
        }

        /// Copies `table` the way the current binary does: a version-zero
        /// copy, then the copy marker and this binary's generation.
        fn copy(&self, table: &str, columns: &[SourceColumn]) {
            self.metadata
                .upsert_snapshot_table(DB, table, Some("[\"id\"]"), Some("[\"id\"]"))
                .unwrap();
            self.metadata
                .record_first_schema_generation(
                    DB,
                    table,
                    &serde_json::to_string(columns).unwrap(),
                    "2026-10-03T00:00:00Z",
                )
                .unwrap();
            let mut store = self.open(table);
            store.reset_for_resnapshot().unwrap();
            store.bulk_ingest_snapshot(vec![row(1, 0)]).unwrap();
            self.metadata.complete_snapshot_table(DB, table).unwrap();
        }

        /// What a binary older than the generation record left behind.
        fn forget_generation(&self, table: &str) {
            let connection =
                rusqlite::Connection::open(self.directory.path().join("pintail-meta.db")).unwrap();
            connection
                .execute(
                    "UPDATE tables SET copy_generation = 0 WHERE db_id = ?1 AND name = ?2",
                    (DB, table),
                )
                .unwrap();
        }

        fn open_metadata(&self) -> MetaStore {
            MetaStore::open(&self.directory.path().join("pintail-meta.db")).unwrap()
        }

        /// The journal of a copy whose pages ended on these labels of `k`,
        /// the last of them not full, and its end.
        fn copied_in_pages(&self, table: &str, ends: &[&str], number: bool) {
            self.metadata
                .upsert_snapshot_table(DB, table, Some(r#"["k","id"]"#), None)
                .unwrap();
            for (at, end) in ends.iter().enumerate() {
                let mut metadata = self.open_metadata();
                let chunk = format!("chunk-{at:020}");
                let number = if number { r#","number":1"# } else { "" };
                let end = format!(r#"[{{"bytes_hex":"{}"{number}}},{{"int":7}}]"#, hex(end));
                metadata
                    .start_snapshot_chunk(DB, table, &chunk, None, Some(&end))
                    .unwrap();
                metadata
                    .complete_snapshot_chunk(DB, table, &chunk, u64::from(at + 1 < ends.len()) + 1)
                    .unwrap();
            }
            self.metadata.complete_snapshot_table(DB, table).unwrap();
        }

        fn copied_by_an_older_binary(&self, table: &str) {
            let path = self.directory.path().join("pintail-meta.db");
            rusqlite::Connection::open(path)
                .unwrap()
                .execute(
                    "UPDATE tables SET copy_generation = 2 WHERE db_id = ?1 AND name = ?2",
                    (DB, table),
                )
                .unwrap();
        }

        /// A table whose schema was recorded by no binary, only probed.
        fn forget_history(&self, table: &str, columns: &[SourceColumn]) {
            let path = self.directory.path().join("pintail-meta.db");
            rusqlite::Connection::open(path)
                .unwrap()
                .execute("DELETE FROM schema_history WHERE table_name = ?1", [table])
                .unwrap();
            let mut report = crate::supervisor::baskets("CASCADE");
            table.clone_into(&mut report.tables[0].name);
            report.tables[0].columns = columns.to_vec();
            let report = serde_json::to_string(&report).unwrap();
            self.metadata
                .update_database_probe(DB, &report, "cdc", "2026-10-04T00:00:00Z")
                .unwrap();
        }

        fn open(&self, table: &str) -> TableStore {
            let schema =
                TableSchema::new(1, vec![Column::new(1, "id", DataType::UInt64, false)]).unwrap();
            TableStore::open(self.store_directory(table), schema, StoreOptions::default()).unwrap()
        }

        /// One change applied by the stream after the copy.
        fn stream_change(&self, table: &str) {
            let mut store = self.open(table);
            store.ingest_cdc_in_order(vec![row(2, 5)]).unwrap();
            store.flush().unwrap();
        }

        fn suspects(&self) -> Vec<SuspectTable> {
            let database = self.metadata.database(DB).unwrap().unwrap();
            suspect_tables(self.directory.path(), &self.metadata, &database).unwrap()
        }
    }

    fn row(id: u64, version: u64) -> StoredRow {
        StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
            vec![Value::UInt64(id)],
            version,
            false,
        )
    }

    fn affected_columns() -> Vec<SourceColumn> {
        vec![
            column(1, "id", "int", "int"),
            column(2, "delta", "mediumint", "mediumint"),
            column(3, "stock", "mediumint", "mediumint unsigned"),
            column(4, "token", "binary", "binary(16)"),
            column(5, "label", "varbinary", "varbinary(16)"),
        ]
    }

    #[test]
    fn an_old_copy_with_streamed_changes_is_advised_until_it_is_resynced() {
        let fixture = Fixture::new();
        fixture.copy("ledger", &affected_columns());
        fixture.forget_generation("ledger");
        fixture.stream_change("ledger");

        let suspects = fixture.suspects();
        assert_eq!(suspects.len(), 1);
        assert_eq!(suspects[0].table, "ledger");
        // Only the signed MEDIUMINT and the BINARY(n): the unsigned one
        // and VARBINARY were decoded right all along.
        assert_eq!(
            suspects[0].columns,
            vec![
                AffectedColumn {
                    name: "delta".to_owned(),
                    defect: ValueDefect::NegativeMediumint,
                },
                AffectedColumn {
                    name: "token".to_owned(),
                    defect: ValueDefect::BinaryTrailingZeros,
                },
            ]
        );
        let warning = suspects[0].warning();
        assert!(warning.contains("database=inventory (db-1) table=ledger"));
        assert!(warning.contains("columns=delta (signed MEDIUMINT), token (BINARY(n)):"));
        assert!(warning.contains("16777216 too high; a BINARY(n) value lost its trailing zero"));
        assert!(warning.contains("POST /api/databases/db-1/tables/ledger/resync"));
        assert_eq!(
            warn_at_startup(fixture.directory.path(), &fixture.metadata),
            1
        );

        // The resync: begin, recopy, finish.
        fixture
            .metadata
            .begin_table_resnapshot(DB, "ledger")
            .unwrap();
        let mut store = fixture.open("ledger");
        store.reset_for_resnapshot().unwrap();
        store.bulk_ingest_snapshot(vec![row(1, 0)]).unwrap();
        drop(store);
        fixture
            .metadata
            .finish_table_resnapshot(DB, "ledger", "streaming")
            .unwrap();
        // Changes applied after it were decoded by this binary.
        fixture.stream_change("ledger");
        assert!(fixture.suspects().is_empty());
        assert_eq!(
            warn_at_startup(fixture.directory.path(), &fixture.metadata),
            0
        );
    }

    /// A table is named when its copy asked for the page after a label that
    /// another one follows in the declaration and not in the alphabet. Not
    /// every table with labels in its key is.
    #[test]
    fn tables_whose_copy_passed_labels_over_are_advised() {
        let fixture = Fixture::new();
        let ordered = "enum('draft','open','shut')";
        let unordered = "enum('open','draft','shut')";
        for (name, declared, collation, ends, number) in [
            (
                "alphabetical",
                ordered,
                "utf8mb4_0900_ai_ci",
                vec!["draft", "open", "shut"],
                false,
            ),
            ("one_page", unordered, "", vec!["shut"], false),
            ("ends_late", unordered, "", vec!["shut", "shut"], false),
            ("lacking", unordered, "", vec!["open", "shut"], false),
            ("by_number", unordered, "", vec!["open", "shut"], true),
            ("members", "set('a','b')", "", vec!["a", "a,b"], false),
            (
                "other_signs",
                "enum('a_b','ab')",
                "",
                vec!["a_b", "ab"],
                false,
            ),
            (
                "capitals",
                "enum('open','Shut')",
                "utf8mb4_general_ci",
                vec!["open", "Shut"],
                false,
            ),
            (
                "capitals_first",
                "enum('open','Shut')",
                "utf8mb4_0900_bin",
                vec!["open", "Shut"],
                false,
            ),
        ] {
            let kind = &declared[..declared.find('(').unwrap()];
            let mut k = column(2, "k", kind, declared);
            k.collation = (!collation.is_empty()).then(|| collation.to_owned());
            fixture.copy(name, &[column(1, "id", "bigint", "bigint"), k]);
            fixture.copied_in_pages(name, &ends, number);
            fixture.copied_by_an_older_binary(name);
        }
        let suspects = fixture.suspects();
        let named = suspects
            .iter()
            .map(|suspect| suspect.table.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            named,
            ["capitals_first", "lacking", "members", "other_signs"]
        );
        assert_eq!(suspects[0].advice().reason, "copy_passed_rows_over");
        assert!(suspects[0].warning().contains("older than 0.1.9"));
        assert_eq!(
            warn_at_startup(fixture.directory.path(), &fixture.metadata),
            4
        );
    }

    /// The key's declaration may have changed before an older binary copied
    /// the table again, or since; a table without a recorded history has its
    /// probe. Whatever it was, a copy by this binary ends the advice, also of
    /// a key that is no list of labels any more and has no numbers to show.
    #[test]
    fn a_copy_that_passed_labels_over_is_advised_until_the_next_one() {
        let labels = "enum('open','draft')";
        let text = "varchar(20)";
        for declared in [&[labels, text][..], &[labels], &[text, labels], &[]] {
            let fixture = Fixture::new();
            let columns = |k: &str| {
                let kind = &k[..k.find('(').unwrap()];
                vec![column(1, "id", "bigint", "bigint"), column(2, "k", kind, k)]
            };
            fixture.copy("jobs", &columns(declared.first().unwrap_or(&labels)));
            let recorded = |version: usize, k: &str| {
                fixture
                    .open_metadata()
                    .record_schema_history(
                        DB,
                        "jobs",
                        u32::try_from(version).unwrap(),
                        None,
                        &serde_json::to_string(&columns(k)).unwrap(),
                        "2026-10-04T00:00:00Z",
                    )
                    .unwrap();
            };
            for (at, k) in declared.iter().enumerate().skip(1) {
                recorded(at + 1, k);
            }
            if declared.is_empty() {
                fixture.forget_history("jobs", &columns(labels));
            }
            fixture.copied_in_pages("jobs", &["open", "open"], false);
            fixture.copied_by_an_older_binary("jobs");
            assert_eq!(fixture.suspects().len(), 1, "{declared:?}");

            let numbered = declared.last() != Some(&text);
            fixture.metadata.begin_table_resnapshot(DB, "jobs").unwrap();
            fixture.copied_in_pages("jobs", &["open", "open"], numbered);
            assert!(fixture.suspects().is_empty(), "{declared:?}");
        }
    }

    /// The source is asked once after the upgrade. A table this binary
    /// copied, and a column that reads the same either way, is not named.
    #[test]
    fn tables_copied_in_the_sources_own_defaults_are_advised_once() {
        let fixture = Fixture::new();
        let mut label = column(2, "label", "varchar", "varchar(40)");
        label.character_set = Some("utf8mb4".to_owned());
        let mut code = column(6, "code", "varchar", "varchar(8)");
        code.character_set = Some("latin1".to_owned());
        let columns = [
            column(1, "id", "bigint", "bigint"),
            label,
            column(3, "at", "timestamp", "timestamp"),
            column(4, "day", "datetime", "datetime"),
            column(5, "payload", "json", "json"),
            // On a latin1 source a latin1 column lost nothing.
            code,
        ];
        for table in ["ledger", "recent"] {
            fixture.copy(table, &columns);
        }
        rusqlite::Connection::open(fixture.directory.path().join("pintail-meta.db"))
            .unwrap()
            .execute(
                "UPDATE tables SET copy_generation = 1 WHERE name = 'ledger'",
                [],
            )
            .unwrap();
        // Not asked yet: nothing is claimed.
        assert!(fixture.suspects().is_empty());
        let database = fixture.metadata.database(DB).unwrap().unwrap();
        let advise = |other_zone, other_charset: bool| {
            settle_after_upgrade(
                fixture.directory.path(),
                &fixture.metadata,
                &database,
                &crate::dsn::SourceDefaults {
                    other_zone,
                    other_charset: other_charset.then(|| "latin1".to_owned()),
                },
            )
            .unwrap();
            fixture.suspects()
        };
        let suspects = advise(true, true);
        assert_eq!(suspects.len(), 1);
        assert_eq!(suspects[0].table, "ledger");
        assert_eq!(
            suspects[0]
                .columns
                .iter()
                .map(|column| (column.name.as_str(), column.defect))
                .collect::<Vec<_>>(),
            [
                ("label", ValueDefect::CopiedInServerCharset),
                ("at", ValueDefect::CopiedInServerZone),
                ("payload", ValueDefect::CopiedInServerCharset),
            ]
        );
        assert_eq!(
            suspects[0].advice().reason,
            "copied_in_the_sources_own_defaults"
        );
        // The first answer stands: what the source is set to later is not
        // what the table was copied in. And a start does not repeat it.
        assert_eq!(advise(false, false), suspects);
        assert_eq!(
            warn_at_startup(fixture.directory.path(), &fixture.metadata),
            0
        );
    }

    /// What the source shows counts once the stream has read up to there, and
    /// only for a table whose recorded schema no statement has changed since.
    #[test]
    fn a_table_read_in_another_character_set_is_advised_once_the_stream_has_come_past() {
        use crate::stream_charsets::{Due, asked, forget, not_answered, reached};
        let fixture = Fixture::new();
        let declared = |name: &str, set: &str| {
            let mut column = column(2, name, "varchar", "varchar(40)");
            column.character_set = Some(set.to_owned());
            column
        };
        let mut shown = Vec::new();
        for (name, stored, now) in [
            ("garbled", "latin1", "utf8mb4"),
            ("ahead", "latin1", "utf8mb4"),
            ("to_and_fro", "latin1", "utf8mb4"),
            ("made_again", "latin1", "utf8mb4"),
            ("renamed_set", "utf8", "utf8mb3"),
            ("part_of_it", "ascii", "utf8mb4"),
            ("same", "latin1", "latin1"),
        ] {
            let plain = declared("plain", "latin1");
            fixture.copy(name, &[declared("body", stored), plain]);
            for (column, set) in [("BODY", now), ("plain", "latin1")] {
                shown.push((name.to_owned(), column.to_owned(), set.to_owned()));
            }
        }
        let path = fixture.directory.path();
        let database = fixture.metadata.database(DB).unwrap().unwrap();
        let reached = || reached(path, &fixture.metadata, &database).unwrap();
        assert_eq!(reached(), Due::Ask);
        not_answered(path, DB);
        assert_eq!(reached(), Due::Nothing, "a source that did not answer");
        forget(DB);
        let names = pintail_types::TableNames::default();
        asked(path, &fixture.metadata, DB, names, shown).unwrap();
        assert!(fixture.suspects().is_empty(), "the stream has yet to come");
        let next = |table: &str, version: u32, columns: &[SourceColumn]| {
            let columns = serde_json::to_string(columns).unwrap();
            let at = format!("2026-10-04T00:00:0{version}Z");
            fixture
                .open_metadata()
                .record_schema_history(DB, table, version, None, &columns, &at)
                .unwrap();
        };
        // A TRUNCATE begins a new version of the same columns, and a column
        // that is added is no other one's.
        let same = [declared("body", "latin1"), declared("plain", "latin1")];
        next("garbled", 2, &same);
        // The statement that converted this one was still to be read.
        let converted = [declared("body", "utf8mb4")];
        next("ahead", 2, &converted);
        next("to_and_fro", 2, &converted);
        next("to_and_fro", 3, &same);
        // Another table by the name, which the source does have in latin1.
        fixture
            .metadata
            .supersede_table_generation(DB, "made_again", false)
            .unwrap();
        next("made_again", 1, &same);
        fixture
            .metadata
            .complete_snapshot_table(DB, "made_again")
            .unwrap();
        assert_eq!(reached(), Due::Nothing);
        let suspects = fixture.suspects();
        assert_eq!(suspects.len(), 1, "{suspects:?}");
        assert_eq!(suspects[0].table, "garbled");
        assert_eq!(suspects[0].columns.len(), 1);
        assert_eq!(suspects[0].columns[0].name, "body");
        assert_eq!(
            suspects[0].advice().reason,
            "streamed_in_another_character_set"
        );
        assert!(suspects[0].warning().contains("is stored garbled"));
        next("garbled", 3, &same);
        let more = [&same[..], &[declared("more", "utf8mb4")]].concat();
        next("garbled", 4, &more);
        assert_eq!(fixture.suspects().len(), 1, "it is read as before");
        // As its copy does.
        next("garbled", 5, &converted);
        assert!(fixture.suspects().is_empty());
        assert_eq!(reached(), Due::Nothing, "once in a process");
        forget(DB);
    }

    #[test]
    fn a_table_without_the_column_types_is_not_advised() {
        let fixture = Fixture::new();
        fixture.copy(
            "plain",
            &[
                column(1, "id", "int", "int"),
                column(2, "stock", "mediumint", "mediumint unsigned"),
                column(3, "label", "varbinary", "varbinary(16)"),
            ],
        );
        fixture.forget_generation("plain");
        fixture.stream_change("plain");
        assert!(fixture.suspects().is_empty());
    }

    #[test]
    fn a_fresh_copy_by_this_binary_is_not_advised() {
        let fixture = Fixture::new();
        fixture.copy("ledger", &affected_columns());
        fixture.stream_change("ledger");
        assert!(fixture.suspects().is_empty());
    }

    #[test]
    fn an_old_copy_that_never_applied_a_change_is_not_advised() {
        let fixture = Fixture::new();
        fixture.copy("ledger", &affected_columns());
        fixture.forget_generation("ledger");
        assert!(fixture.suspects().is_empty());
        // The first applied change makes it one.
        fixture.stream_change("ledger");
        assert_eq!(fixture.suspects().len(), 1);
    }

    #[test]
    fn an_old_copy_that_replicates_by_polling_is_not_advised() {
        let fixture = Fixture::new();
        fixture.copy("ledger", &affected_columns());
        fixture.forget_generation("ledger");
        fixture.stream_change("ledger");
        fixture
            .metadata
            .update_database_probe(DB, "{}", "polling", "2026-10-03T00:00:00Z")
            .unwrap();
        assert!(fixture.suspects().is_empty());
    }

    /// The store's schema once `rank` joined the table.
    fn ranked_schema() -> TableSchema {
        TableSchema::new(
            2,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "rank", DataType::Int64, true),
            ],
        )
        .unwrap()
    }

    /// Records schema `version` of `orders` with a `NOT NULL` column `rank`
    /// added in place, carrying `fill` when one was recorded.
    fn add_rank(fixture: &Fixture, version: u32, fill: Option<Value>) {
        let mut rank = column(2, "rank", "int", "int");
        rank.nullable = false;
        rank.absent_fill = fill;
        let columns = vec![column(1, "id", "int", "int"), rank];
        let mut metadata =
            MetaStore::open(&fixture.directory.path().join("pintail-meta.db")).unwrap();
        metadata
            .record_schema_history(
                DB,
                "orders",
                version,
                Some("ALTER TABLE orders ADD COLUMN rank INT NOT NULL"),
                &serde_json::to_string(&columns).unwrap(),
                "2026-10-03T00:00:01Z",
            )
            .unwrap();
    }

    #[test]
    fn a_not_null_column_added_without_a_recorded_fill_is_advised_until_resynced() {
        let fixture = Fixture::new();
        fixture.copy("orders", &[column(1, "id", "int", "int")]);
        // The copy's segment predates the column, and nothing fills it.
        add_rank(&fixture, 2, None);

        let suspects = fixture.suspects();
        assert_eq!(suspects.len(), 1);
        assert_eq!(
            suspects[0].columns,
            vec![AffectedColumn {
                name: "rank".to_owned(),
                defect: ValueDefect::NotNullReadAsNull,
            }]
        );
        assert_eq!(suspects[0].advice().reason, "added_column_read_as_null");
        let warning = suspects[0].warning();
        assert!(warning.contains("table=orders columns=rank (NOT NULL, added in place):"));
        assert!(warning.contains("recorded no fill for it and they read NULL"));
        assert!(!warning.contains("change capture"));
        assert!(warning.contains("POST /api/databases/db-1/tables/orders/resync"));

        // A merge that stored the NULL leaves it named.
        let mut store = TableStore::open(
            fixture.store_directory("orders"),
            ranked_schema(),
            StoreOptions::default(),
        )
        .unwrap();
        store
            .ingest_cdc_in_order(vec![StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(2)]).unwrap(),
                vec![Value::UInt64(2), Value::Null],
                5,
                false,
            )])
            .unwrap();
        store.flush().unwrap();
        assert_eq!(fixture.suspects().len(), 1);

        // The resync stores the source's values in every row.
        store.reset_for_resnapshot().unwrap();
        store
            .bulk_ingest_snapshot(
                (1..=2)
                    .map(|id| {
                        StoredRow::new(
                            PrimaryKey::new(vec![KeyPart::UInt64(id)]).unwrap(),
                            vec![Value::UInt64(id), Value::Int64(0)],
                            0,
                            false,
                        )
                    })
                    .collect(),
            )
            .unwrap();
        drop(store);
        assert!(fixture.suspects().is_empty());
        assert_eq!(
            warn_at_startup(fixture.directory.path(), &fixture.metadata),
            0
        );
    }

    #[test]
    fn a_column_with_its_fill_recorded_or_nullable_is_not_advised() {
        let fixture = Fixture::new();
        fixture.copy("orders", &[column(1, "id", "int", "int")]);
        add_rank(&fixture, 2, Some(Value::Int64(0)));
        assert!(fixture.suspects().is_empty());

        let fixture = Fixture::new();
        fixture.copy("orders", &[column(1, "id", "int", "int")]);
        let columns = vec![
            column(1, "id", "int", "int"),
            column(2, "rank", "int", "int"),
        ];
        let mut metadata =
            MetaStore::open(&fixture.directory.path().join("pintail-meta.db")).unwrap();
        metadata
            .record_schema_history(
                DB,
                "orders",
                2,
                None,
                &serde_json::to_string(&columns).unwrap(),
                "2026-10-03T00:00:01Z",
            )
            .unwrap();
        assert!(fixture.suspects().is_empty());
    }
}
