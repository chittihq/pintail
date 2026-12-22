//! Whether the source, as probed now, is the table one schema statement left.
//!
//! A statement that changes a table's columns is read seconds, minutes or a
//! whole outage after the source ran it, and the probe that follows shows the
//! table as the source has it NOW, after every later statement too. The rows
//! the stream carries between this statement and the next were written in the
//! shape this one left: as many values, in that order, under those
//! declarations. Adopting anything else reads them wrongly, and nothing later
//! corrects them.
//!
//! So every column-changing statement is held to one comparison. The table it
//! leaves is built from the tracked table and the statement's own text, and
//! the change is adopted in place only when the probe shows exactly that:
//! every source column, the ones the mirror does not hold included, in the
//! same order, under the same names, with the same declarations. Anything
//! else - the source has moved on, or the statement cannot be read well
//! enough to say - is a reason, and the table is copied again.
//!
//! Defaults are left out of the comparison. A default rewrites no stored
//! value and changes how no row is read; the one place it matters, the fill
//! an added column gives the rows already stored, is decided from the
//! statement by the code that fills added columns, which checks the
//! catalogue against it.

use pintail_probe::{SourceColumn, SourceTable};
use sqlparser::ast::{
    AlterColumnOperation, AlterTableOperation, ColumnOption, ColumnOptionDef, MySQLColumnPosition,
};

use crate::ddl;

/// What the statement's caller knows beyond the two tables.
pub(crate) struct Context<'a> {
    /// Whether the mirror holds every source column, so the tracked columns
    /// in order are the source's whole row.
    pub(crate) every_column_tracked: bool,
    /// The table's default character set, which a text column redeclared
    /// without one takes.
    pub(crate) table_charset: Option<&'a str>,
    /// Whether `table_charset` is the default as of the statement - its own,
    /// or the one recorded with the tracked generation - rather than the
    /// source's current default, which a later statement may have changed.
    pub(crate) default_known: bool,
}

/// One source column in the table the statement leaves.
#[derive(Clone, Debug)]
enum Slot {
    /// A source column the mirror does not hold.
    Unmirrored,
    /// A column the statement left as it was tracked.
    Kept {
        column: SourceColumn,
        /// Its name before the statement, which the statement's clauses use.
        original: String,
        /// The character set a conversion moved it to.
        converted_to: Option<String>,
    },
    /// A column the statement declares.
    Declared {
        name: String,
        original: Option<String>,
        data_type: String,
        options: Vec<ColumnOptionDef>,
    },
}

impl Slot {
    fn current_name(&self) -> Option<&str> {
        match self {
            Self::Unmirrored => None,
            Self::Kept { column, .. } => Some(&column.name),
            Self::Declared { name, .. } => Some(name),
        }
    }

    fn original_name(&self) -> Option<&str> {
        match self {
            Self::Unmirrored => None,
            Self::Kept { original, .. } => Some(original),
            Self::Declared { original, .. } => original.as_deref(),
        }
    }
}

/// `Ok` when `probed` is exactly the table `statement` leaves of `tracked`;
/// otherwise why the table has to be copied again.
pub(crate) fn statement_left(
    tracked: &SourceTable,
    probed: &SourceTable,
    statement: &str,
    context: &Context<'_>,
) -> Result<(), String> {
    let mut slots = tracked_slots(tracked, context)?;
    let read = ddl::column_statement(statement)
        .ok_or_else(|| "the statement cannot be read clause by clause".to_owned())?;
    for operation in &read.operations {
        if let AlterTableOperation::AddColumn { column_def, .. } = operation
            && tracked
                .columns
                .iter()
                .any(|column| column.name.eq_ignore_ascii_case(&column_def.name.value))
        {
            // Dropped and added again, or renamed away and added again: the
            // stable ID follows the name, and the old values would come back
            // under the new column.
            return Err(format!(
                "the statement adds a column {} under a name the table already had",
                column_def.name.value
            ));
        }
        apply(&mut slots, operation)?;
    }
    if let Some(charset) = &read.converted_to {
        for slot in &mut slots {
            if let Slot::Kept { converted_to, .. } = slot {
                *converted_to = Some(charset.clone());
            }
        }
    }
    let mut names = std::collections::BTreeSet::new();
    for name in slots.iter().filter_map(Slot::current_name) {
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(format!("the statement leaves two columns named {name}"));
        }
    }
    compare(&slots, tracked, probed, context)
}

/// `Ok` when `probed` is exactly the tracked table: a statement read again
/// after it was applied, as a restart between the change and its
/// checkpoint does, finds nothing left to do.
pub(crate) fn same_table(
    tracked: &SourceTable,
    probed: &SourceTable,
    context: &Context<'_>,
) -> Result<(), String> {
    compare(&tracked_slots(tracked, context)?, tracked, probed, context)
}

/// The tracked table as source columns in order.
fn tracked_slots(tracked: &SourceTable, context: &Context<'_>) -> Result<Vec<Slot>, String> {
    let kept = |column: &SourceColumn| Slot::Kept {
        column: column.clone(),
        original: column.name.clone(),
        converted_to: None,
    };
    if context.every_column_tracked {
        return Ok(tracked.columns.iter().map(kept).collect());
    }
    // The source declares columns the mirror skips; only the ordinals say
    // where the held ones sit among them.
    let count = usize::try_from(tracked.source_column_count).unwrap_or(0);
    if count == 0 || count < tracked.columns.len() {
        return Err("the tracked table does not record where its columns sit".to_owned());
    }
    let mut slots = vec![Slot::Unmirrored; count];
    for column in &tracked.columns {
        let slot = usize::try_from(column.ordinal)
            .ok()
            .and_then(|ordinal| ordinal.checked_sub(1))
            .and_then(|position| slots.get_mut(position))
            .ok_or_else(|| "the tracked table does not record where its columns sit".to_owned())?;
        if !matches!(slot, Slot::Unmirrored) {
            return Err("the tracked table records two columns in one place".to_owned());
        }
        *slot = kept(column);
    }
    Ok(slots)
}

/// The slot a clause names: by the name the column had before the
/// statement, as the source resolves it, or else by a name an earlier clause
/// gave it.
fn find(slots: &[Slot], name: &str) -> Result<usize, String> {
    slots
        .iter()
        .position(|slot| {
            slot.original_name()
                .is_some_and(|original| original.eq_ignore_ascii_case(name))
        })
        .or_else(|| {
            slots.iter().position(|slot| {
                slot.current_name()
                    .is_some_and(|current| current.eq_ignore_ascii_case(name))
            })
        })
        .ok_or_else(|| format!("the statement names a column {name} the mirror does not hold"))
}

fn place(
    slots: &mut Vec<Slot>,
    slot: Slot,
    position: Option<&MySQLColumnPosition>,
    at: usize,
) -> Result<(), String> {
    let index = match position {
        None => at,
        Some(MySQLColumnPosition::First) => 0,
        Some(MySQLColumnPosition::After(after)) => find(slots, &after.value)? + 1,
    };
    slots.insert(index.min(slots.len()), slot);
    Ok(())
}

fn apply(slots: &mut Vec<Slot>, operation: &AlterTableOperation) -> Result<(), String> {
    match operation {
        operation if ddl::changes_no_column(operation) => Ok(()),
        AlterTableOperation::AddColumn {
            column_def,
            column_position,
            ..
        } => {
            let end = slots.len();
            place(
                slots,
                Slot::Declared {
                    name: column_def.name.value.clone(),
                    original: None,
                    data_type: column_def.data_type.to_string(),
                    options: column_def.options.clone(),
                },
                column_position.as_ref(),
                end,
            )
        }
        AlterTableOperation::DropColumn {
            column_names,
            if_exists,
            ..
        } => {
            for name in column_names {
                match find(slots, &name.value) {
                    Ok(index) => {
                        slots.remove(index);
                    }
                    Err(_) if *if_exists => {}
                    Err(reason) => return Err(reason),
                }
            }
            Ok(())
        }
        AlterTableOperation::ModifyColumn {
            col_name,
            data_type,
            options,
            column_position,
        } => redeclare(
            slots,
            (&col_name.value, &col_name.value),
            data_type,
            options,
            column_position.as_ref(),
        ),
        AlterTableOperation::ChangeColumn {
            old_name,
            new_name,
            data_type,
            options,
            column_position,
        } => redeclare(
            slots,
            (&old_name.value, &new_name.value),
            data_type,
            options,
            column_position.as_ref(),
        ),
        AlterTableOperation::RenameColumn {
            old_column_name,
            new_column_name,
        } => {
            let index = find(slots, &old_column_name.value)?;
            match &mut slots[index] {
                Slot::Kept { column, .. } => column.name.clone_from(&new_column_name.value),
                Slot::Declared { name, .. } => name.clone_from(&new_column_name.value),
                Slot::Unmirrored => unreachable!("an unmirrored column has no name"),
            }
            Ok(())
        }
        AlterTableOperation::AlterColumn { column_name, op } => {
            if !matches!(
                op,
                AlterColumnOperation::SetDefault { .. } | AlterColumnOperation::DropDefault
            ) {
                return Err(format!(
                    "the statement changes column {column_name} in a way not read here"
                ));
            }
            // A default decides no stored value and how no row is read; the
            // column must still be one the mirror holds.
            find(slots, &column_name.value)?;
            Ok(())
        }
        _ => Err("the statement carries a clause not read here".to_owned()),
    }
}

fn redeclare(
    slots: &mut Vec<Slot>,
    (old_name, new_name): (&str, &str),
    data_type: &sqlparser::ast::DataType,
    options: &[ColumnOption],
    position: Option<&MySQLColumnPosition>,
) -> Result<(), String> {
    let index = find(slots, old_name)?;
    let removed = slots.remove(index);
    let original = removed.original_name().map(str::to_owned);
    place(
        slots,
        Slot::Declared {
            name: new_name.to_owned(),
            original,
            data_type: data_type.to_string(),
            options: options
                .iter()
                .map(|option| ColumnOptionDef {
                    name: None,
                    option: option.clone(),
                })
                .collect(),
        },
        position,
        index,
    )
}

fn compare(
    slots: &[Slot],
    tracked: &SourceTable,
    probed: &SourceTable,
    context: &Context<'_>,
) -> Result<(), String> {
    let moved_on = |detail: String| {
        format!(
            "the source no longer shows the table this statement left ({detail}), so the rows \
             written after it cannot be told from later ones"
        )
    };
    let probed_count = usize::try_from(probed.source_column_count).unwrap_or(0);
    if probed_count != 0 && probed_count != slots.len() {
        return Err(moved_on(format!(
            "{probed_count} source columns where it leaves {}",
            slots.len()
        )));
    }
    let held = slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| !matches!(slot, Slot::Unmirrored))
        .collect::<Vec<_>>();
    if held.len() != probed.columns.len() {
        return Err(moved_on(format!(
            "{} columns where it leaves {}",
            probed.columns.len(),
            held.len()
        )));
    }
    for ((position, slot), column) in held.into_iter().zip(&probed.columns) {
        let name = slot.current_name().unwrap_or_default();
        if !column.name.eq_ignore_ascii_case(name) {
            return Err(moved_on(format!(
                "column {} where it leaves {name}",
                column.name
            )));
        }
        if !context.every_column_tracked
            && usize::try_from(column.ordinal).ok() != Some(position + 1)
        {
            return Err(moved_on(format!("column {name} at another position")));
        }
        let differs = match slot {
            Slot::Unmirrored => unreachable!("filtered above"),
            Slot::Kept {
                column: kept,
                converted_to,
                ..
            } => kept_differs(kept, column, converted_to.as_deref()),
            Slot::Declared {
                data_type,
                options,
                original,
                ..
            } => declared_differs(
                column,
                (data_type, options),
                original.as_deref().and_then(|original| {
                    tracked
                        .columns
                        .iter()
                        .find(|column| column.name.eq_ignore_ascii_case(original))
                }),
                tracked,
                context,
            ),
        };
        if let Some(detail) = differs {
            return Err(moved_on(format!("column {name} {detail}")));
        }
    }
    Ok(())
}

/// How a column the statement left alone differs from its tracked
/// declaration.
fn kept_differs(
    kept: &SourceColumn,
    probed: &SourceColumn,
    converted_to: Option<&str>,
) -> Option<String> {
    let same = |left: &str, right: &str| left.eq_ignore_ascii_case(right);
    let same_option = |left: &Option<String>, right: &Option<String>| match (left, right) {
        (Some(left), Some(right)) => same(left, right),
        (None, None) => true,
        _ => false,
    };
    if kept.nullable != probed.nullable {
        return Some("is declared with other nullability".to_owned());
    }
    if kept.generated_stored != probed.generated_stored
        || kept.generation_expression != probed.generation_expression
    {
        return Some("is generated differently".to_owned());
    }
    if kept.auto_increment != probed.auto_increment {
        return Some("changed AUTO_INCREMENT".to_owned());
    }
    if let Some(charset) = converted_to
        && text_family(&kept.mysql_data_type)
    {
        // A conversion re-describes the column's character set, and moves a
        // TEXT type up one size when the wider encoding needs it. Every
        // other part of the declaration - length, ENUM and SET members in
        // their order - is the column's own and must be what it was.
        if !probed
            .character_set
            .as_deref()
            .is_some_and(|probed| same_charset(probed, charset))
        {
            return Some("is not in the character set the statement converted to".to_owned());
        }
        let size = |data_type: &str| {
            TEXT_SIZES
                .iter()
                .position(|size| size.eq_ignore_ascii_case(data_type))
        };
        // The size is the proof: a set with more bytes a character always
        // moves the type up exactly one size, and one with no more keeps it.
        // A TEXT type the probe shows at another size was changed again by
        // a later statement, which may have truncated rows in between.
        let wider = kept
            .character_set
            .as_deref()
            .is_some_and(|before| charset_bytes(charset) > charset_bytes(before));
        let kept_declaration = match (size(&kept.mysql_data_type), size(&probed.mysql_data_type)) {
            (Some(before), Some(after)) => {
                after
                    == if wider {
                        (before + 1).min(TEXT_SIZES.len() - 1)
                    } else {
                        before
                    }
            }
            (None, None) => {
                same(&kept.mysql_data_type, &probed.mysql_data_type)
                    && same(&kept.mysql_column_type, &probed.mysql_column_type)
            }
            _ => false,
        };
        return (!kept_declaration).then(|| format!("is declared {}", probed.mysql_column_type));
    }
    // The same declaration may be spelled with or without an integer's
    // display width; read both where the reading is known.
    let same_type = match (
        TypeTerms::read(&kept.mysql_column_type),
        TypeTerms::read(&probed.mysql_column_type),
    ) {
        (Some(left), Some(right)) => left.same_type(&right),
        _ => {
            same(&kept.mysql_data_type, &probed.mysql_data_type)
                && same(&kept.mysql_column_type, &probed.mysql_column_type)
        }
    };
    if !same_type || kept.pintail_type != probed.pintail_type {
        return Some(format!("is declared {}", probed.mysql_column_type));
    }
    if !same_option(&kept.character_set, &probed.character_set)
        || !same_option(&kept.collation, &probed.collation)
    {
        return Some("has another character set or collation".to_owned());
    }
    None
}

/// How a column the statement declares differs from the declaration.
fn declared_differs(
    probed: &SourceColumn,
    (data_type, options): (&str, &[ColumnOptionDef]),
    before: Option<&SourceColumn>,
    tracked: &SourceTable,
    context: &Context<'_>,
) -> Option<String> {
    if options
        .iter()
        .any(|option| matches!(option.option, ColumnOption::Generated { .. }))
    {
        return Some("is declared with a generated value".to_owned());
    }
    let option_text = options
        .iter()
        .map(|option| option.option.to_string().to_ascii_uppercase())
        .collect::<Vec<_>>();
    let Some(declared) = TypeTerms::read(data_type) else {
        return Some(format!("is declared {data_type}, a type not read here"));
    };
    let Some(shown) = TypeTerms::read(&probed.mysql_column_type) else {
        return Some(format!(
            "is declared {}, a type not read here",
            probed.mysql_column_type
        ));
    };
    if !declared.same_type(&shown) {
        return Some(format!("is declared {}", probed.mysql_column_type));
    }
    if text_family(&declared.base) {
        let named = options.iter().find_map(|option| match &option.option {
            ColumnOption::CharacterSet(name) => Some(name.to_string()),
            ColumnOption::Collation(name) => Some(
                name.to_string()
                    .split('_')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            ),
            _ => None,
        });
        let explicit = declared.charset.clone().or(named);
        // Without one the column takes the table's default as it was when
        // the statement ran, which only the source's current default stands
        // in for. A later default change would make the two agree on the
        // wrong set, so a column the table already had must also keep the
        // set it was tracked in.
        // Known as of the statement, the default decides alone. Otherwise
        // the current default stands in, and that is sound only where the
        // table has no text in another set for a later default change to
        // have come from.
        if explicit.is_none()
            && !context.default_known
            && tracked.columns.iter().any(|column| {
                text_family(&column.mysql_data_type)
                    && !column
                        .character_set
                        .as_deref()
                        .zip(context.table_charset)
                        .is_some_and(|(column, table)| same_charset(column, table))
            })
        {
            return Some(
                "takes the table's default character set as it was when the statement ran, \
                 which is not recorded, and the table holds text in another set"
                    .to_owned(),
            );
        }
        if explicit.is_none()
            && !context.default_known
            && let Some(before) = before
            && !before
                .character_set
                .as_deref()
                .zip(probed.character_set.as_deref())
                .is_some_and(|(before, probed)| same_charset(before, probed))
        {
            return Some("is in another character set than before".to_owned());
        }
        let expected = explicit.or_else(|| context.table_charset.map(str::to_owned));
        let Some(expected) = expected else {
            return Some("takes a character set not known here".to_owned());
        };
        if !probed
            .character_set
            .as_deref()
            .is_some_and(|probed| same_charset(probed, expected.trim_matches(['`', '\'', '"'])))
        {
            return Some("is in another character set".to_owned());
        }
    }
    let key = |name: &str| {
        tracked
            .key
            .columns
            .iter()
            .any(|key| key.eq_ignore_ascii_case(name))
    };
    let not_null = options
        .iter()
        .any(|option| matches!(option.option, ColumnOption::NotNull))
        || option_text.iter().any(|text| text.contains("PRIMARY KEY"))
        || key(&probed.name);
    if probed.nullable == not_null {
        return Some("is declared with other nullability".to_owned());
    }
    if option_text
        .iter()
        .any(|text| text.contains("AUTO_INCREMENT"))
        != probed.auto_increment
    {
        return Some("changed AUTO_INCREMENT".to_owned());
    }
    None
}

/// Widest encoding of one character in a character set; an unknown one is
/// read as the widest, which never hides a growth.
fn charset_bytes(name: &str) -> u8 {
    match name.to_ascii_lowercase().as_str() {
        "ascii" | "latin1" | "latin2" | "latin5" | "latin7" | "binary" | "cp1250" | "cp1251"
        | "cp1256" | "cp1257" | "cp850" | "cp852" | "cp866" | "dec8" | "greek" | "hebrew"
        | "hp8" | "keybcs2" | "koi8r" | "koi8u" | "macce" | "macroman" | "swe7" | "tis620"
        | "geostd8" | "armscii8" => 1,
        "ucs2" | "big5" | "cp932" | "euckr" | "gb2312" | "gbk" | "sjis" => 2,
        "utf8" | "utf8mb3" | "ujis" | "eucjpms" => 3,
        _ => 4,
    }
}

/// The `TEXT` types from smallest to largest.
const TEXT_SIZES: [&str; 4] = ["tinytext", "text", "mediumtext", "longtext"];

fn same_charset(left: &str, right: &str) -> bool {
    let canonical = |name: &str| {
        let name = name.to_ascii_lowercase();
        if name == "utf8" {
            "utf8mb3".to_owned()
        } else {
            name
        }
    };
    canonical(left) == canonical(right)
}

fn text_family(data_type: &str) -> bool {
    matches!(
        data_type.to_ascii_lowercase().as_str(),
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
    )
}

/// A column type in terms both a declaration and the catalogue can be read
/// in.
#[derive(Debug, PartialEq, Eq)]
struct TypeTerms {
    base: String,
    numbers: Vec<u64>,
    unsigned: bool,
    labels: Option<Vec<String>>,
    charset: Option<String>,
}

impl TypeTerms {
    #[allow(clippy::too_many_lines)] // one arm per type family
    fn read(text: &str) -> Option<Self> {
        let text = text.trim();
        let lower = text.to_ascii_lowercase();
        let word_end = lower
            .find(|c: char| c == '(' || c.is_whitespace())
            .unwrap_or(lower.len());
        let mut base = lower[..word_end].to_owned();
        let mut rest = &text[word_end..];
        // Two-word spellings.
        let trimmed = rest.trim_start().to_ascii_lowercase();
        if base == "double" && trimmed.starts_with("precision") {
            rest = &rest.trim_start()["precision".len()..];
        } else if base == "character" && trimmed.starts_with("varying") {
            "varchar".clone_into(&mut base);
            rest = &rest.trim_start()["varying".len()..];
        }
        let rest = rest.trim_start();
        let (inner, after) = if let Some(open) = rest.strip_prefix('(') {
            let close = closing(open)?;
            (Some(&open[..close]), &open[close + 1..])
        } else {
            (None, rest)
        };
        let mut unsigned = false;
        let mut charset = None;
        let mut words = after
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .peekable();
        while let Some(word) = words.next() {
            match word.as_str() {
                "unsigned" => unsigned = true,
                "signed" => {}
                "character" => {
                    if words.next().as_deref() != Some("set") {
                        return None;
                    }
                    charset = Some(words.next()?.trim_matches(['`', '\'', '"']).to_owned());
                }
                "charset" => {
                    charset = Some(words.next()?.trim_matches(['`', '\'', '"']).to_owned());
                }
                "collate" => {
                    let collation = words.next()?;
                    charset.get_or_insert_with(|| {
                        collation
                            .trim_matches(['`', '\'', '"'])
                            .split('_')
                            .next()
                            .unwrap_or_default()
                            .to_owned()
                    });
                }
                _ => return None,
            }
        }
        let numbers = |inner: Option<&str>| -> Option<Vec<u64>> {
            inner.map_or(Some(Vec::new()), |inner| {
                inner
                    .split(',')
                    .map(|number| number.trim().parse::<u64>().ok())
                    .collect()
            })
        };
        let (base, numbers, labels) = match base.as_str() {
            "bool" | "boolean" => ("tinyint".to_owned(), vec![1], None),
            "tinyint" => {
                // Only a width of one changes how the column is read.
                let width = numbers(inner)?;
                (
                    "tinyint".to_owned(),
                    if width == [1] { vec![1] } else { Vec::new() },
                    None,
                )
            }
            "smallint" | "mediumint" | "bigint" => {
                numbers(inner)?;
                (base, Vec::new(), None)
            }
            "int" | "integer" => {
                numbers(inner)?;
                ("int".to_owned(), Vec::new(), None)
            }
            "decimal" | "dec" | "numeric" | "fixed" => {
                let numbers = match numbers(inner)?.as_slice() {
                    [] => vec![10, 0],
                    [precision] => vec![*precision, 0],
                    [precision, scale] => vec![*precision, *scale],
                    _ => return None,
                };
                ("decimal".to_owned(), numbers, None)
            }
            "float" => match numbers(inner)?.as_slice() {
                [] => ("float".to_owned(), Vec::new(), None),
                [precision] if *precision <= 24 => ("float".to_owned(), Vec::new(), None),
                [_] => ("double".to_owned(), Vec::new(), None),
                _ => return None,
            },
            "double" | "real" => {
                if !numbers(inner)?.is_empty() {
                    return None;
                }
                ("double".to_owned(), Vec::new(), None)
            }
            "bit" | "char" | "binary" => {
                let numbers = numbers(inner)?;
                (
                    base,
                    if numbers.is_empty() { vec![1] } else { numbers },
                    None,
                )
            }
            "varchar" | "varbinary" => {
                let numbers = numbers(inner)?;
                if numbers.len() != 1 {
                    return None;
                }
                (base, numbers, None)
            }
            "tinytext" | "text" | "mediumtext" | "longtext" | "tinyblob" | "blob"
            | "mediumblob" | "longblob" | "date" | "json" => {
                if inner.is_some() {
                    return None;
                }
                (base, Vec::new(), None)
            }
            "year" => (base, Vec::new(), None),
            "datetime" | "timestamp" | "time" => {
                let numbers = numbers(inner)?;
                (
                    base,
                    if numbers.is_empty() { vec![0] } else { numbers },
                    None,
                )
            }
            "enum" | "set" => {
                let labels = labels(inner?)?;
                (base, Vec::new(), Some(labels))
            }
            _ => return None,
        };
        Some(Self {
            base,
            numbers,
            unsigned,
            labels,
            charset,
        })
    }

    fn same_type(&self, other: &Self) -> bool {
        self.base == other.base
            && self.numbers == other.numbers
            && self.unsigned == other.unsigned
            && self.labels == other.labels
    }
}

/// Where the parenthesis opened just before `text` closes, outside quotes.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0_u32;
    let mut quote = false;
    let mut characters = text.char_indices().peekable();
    while let Some((offset, character)) = characters.next() {
        match character {
            '\'' if quote && characters.peek().is_some_and(|(_, next)| *next == '\'') => {
                characters.next();
            }
            '\'' => quote = !quote,
            '(' if !quote => depth += 1,
            ')' if !quote && depth == 0 => return Some(offset),
            ')' if !quote => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The members of an `ENUM` or `SET`, as written between its parentheses.
fn labels(inner: &str) -> Option<Vec<String>> {
    let mut labels = Vec::new();
    let mut characters = inner.trim().chars().peekable();
    loop {
        while characters.peek().is_some_and(|c| c.is_whitespace()) {
            characters.next();
        }
        if characters.next()? != '\'' {
            return None;
        }
        let mut label = String::new();
        loop {
            match characters.next()? {
                '\'' if characters.peek() == Some(&'\'') => {
                    characters.next();
                    label.push('\'');
                }
                '\'' => break,
                '\\' => label.push(characters.next()?),
                character => label.push(character),
            }
        }
        labels.push(label);
        while characters.peek().is_some_and(|c| c.is_whitespace()) {
            characters.next();
        }
        match characters.next() {
            None => return Some(labels),
            Some(',') => {}
            Some(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TypeTerms;

    #[test]
    fn a_declaration_and_the_catalogue_read_alike() {
        let same = |declared: &str, catalogue: &str| {
            TypeTerms::read(declared)
                .zip(TypeTerms::read(catalogue))
                .is_some_and(|(left, right)| left.same_type(&right))
        };
        assert!(same("INT", "int(11)"));
        assert!(same("INT UNSIGNED", "int unsigned"));
        assert!(!same("INT UNSIGNED", "int"));
        assert!(same("TINYINT(1)", "tinyint(1)"));
        assert!(same("BOOLEAN", "tinyint(1)"));
        assert!(!same("TINYINT", "tinyint(1)"));
        assert!(same("TINYINT", "tinyint(4)"));
        assert!(same("DECIMAL", "decimal(10,0)"));
        assert!(same("DEC(8,2)", "decimal(8,2)"));
        assert!(!same("DECIMAL(10,0)", "decimal(10,2)"));
        assert!(same("VARCHAR(50)", "varchar(50)"));
        assert!(!same("VARCHAR(50)", "varchar(64)"));
        assert!(same("CHAR", "char(1)"));
        assert!(same("DATETIME", "datetime"));
        assert!(!same("DATETIME(6)", "datetime"));
        assert!(same("TIMESTAMP(3)", "timestamp(3)"));
        assert!(same("ENUM('p', 'q')", "enum('p','q')"));
        assert!(!same("ENUM('q', 'p')", "enum('p','q')"));
        assert!(same("SET('a','it''s')", "set('a','it''s')"));
        assert!(same("DOUBLE PRECISION", "double"));
        assert!(same("FLOAT(30)", "double"));
        assert!(same("YEAR", "year(4)"));
        assert!(TypeTerms::read("POINT").is_none());
        assert!(TypeTerms::read("TEXT(100)").is_none());
        assert_eq!(
            TypeTerms::read("VARCHAR(10) CHARACTER SET latin1").and_then(|terms| terms.charset),
            Some("latin1".to_owned())
        );
    }
}
