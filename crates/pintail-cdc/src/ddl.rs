use sqlparser::{
    ast::{
        AlterColumnOperation, AlterTableOperation, ObjectName, ObjectType, RenameTableNameKind,
        Statement, TableConstraint,
    },
    dialect::MySqlDialect,
    parser::Parser,
};

use crate::{
    CdcError,
    head::{Database, Head, Name, Tokens},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AlterKind {
    /// Columns added and dropped by name. The handler checks them against the
    /// refreshed source: the probe reads the schema as it is now, and a later
    /// DDL can already have undone what this statement did.
    AddOrDropColumns {
        added: Vec<String>,
        dropped: Vec<String>,
    },
    /// Pure column renames as `(old name, new name)` pairs: the stable
    /// column IDs carry across, so no resnapshot is needed.
    RenameColumns(Vec<(String, String)>),
    /// Pure `MODIFY COLUMN` (or same-name `CHANGE COLUMN`) type changes.
    /// The handler evolves in place only when every change is
    /// storage-compatible; anything else quarantines for resync.
    ModifyColumns(Vec<String>),
    /// Column renames with redeclarations beside them: a `CHANGE` that
    /// gives a column a new name, alone or with `MODIFY`, `RENAME COLUMN`
    /// or a new default in the same statement, as `(old name, new name)`
    /// pairs. The stable column IDs follow the renames, and the
    /// redeclarations are then judged exactly as `ModifyColumns` judges
    /// them: a `CHANGE` that restates the column's definition under a new
    /// name stores nothing differently.
    RenameAndModifyColumns(Vec<(String, String)>),
    /// Index/constraint-only changes with no storage impact. The handler
    /// adopts the refreshed key metadata; a changed key strategy still
    /// quarantines.
    IndexOnly,
    /// `RENAME TABLE old TO new` within the tracked schema: the store and
    /// its metadata follow the new name, nothing is recopied.
    RenameTable {
        new_name: String,
    },
    RequiresResnapshot,
    /// After a rename that did more than this follows: the table is copied
    /// under its new name. Applied with the rename, before it moves the
    /// table, and never to a table the rename itself copied anew.
    CopyAfterRename,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DdlAction {
    Alter {
        table: String,
        kind: AlterKind,
    },
    Truncate {
        table: String,
    },
    Drop {
        table: String,
    },
    Create {
        table: String,
        /// The servers log a `CREATE TABLE IF NOT EXISTS` also where the
        /// table exists: it does not say that the name was free.
        if_not_exists: bool,
    },
    /// The mirrored database dropped: each of its tables.
    DropDatabase,
}

/// Where an `ADD COLUMN` puts its column.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AddedPosition {
    First,
    After(String),
    Last,
}

/// One column an `ALTER TABLE` adds, as the statement itself declares it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent facts of one declaration
pub(crate) struct AddedColumn {
    pub(crate) name: String,
    /// The declared type as written, for example `DECIMAL(10,2)`.
    pub(crate) declared_type: String,
    /// Nullable with nothing else declared but a comment: no default, no
    /// generated value, nothing the rows the table already holds would need.
    pub(crate) plain_nullable: bool,
    /// Declared with nothing that decides the values of the rows already
    /// stored but its nullability and its default: no generated value, no
    /// `AUTO_INCREMENT`, no key. Such a column's fill follows from the
    /// statement alone.
    pub(crate) fill_declared: bool,
    /// Declared without `NOT NULL`.
    pub(crate) nullable: bool,
    /// Declared with a generated value that is computed on read, not stored.
    pub(crate) virtual_generated: bool,
    pub(crate) position: AddedPosition,
    /// The `DEFAULT` clause as written.
    pub(crate) default: DeclaredDefault,
}

/// The `DEFAULT` clause of a column an `ALTER TABLE` adds, as written.
///
/// The source's catalogue reports the default the column has NOW. A
/// statement the stream reaches after the default has been changed again
/// would take the newer one for the rows the column was added to, so the
/// catalogue's answer is checked against this before it is used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DeclaredDefault {
    /// No `DEFAULT` clause.
    Absent,
    /// `DEFAULT NULL`.
    Null,
    /// A numeric literal, sign included, as written.
    Number(String),
    /// A quoted string literal, its escapes resolved.
    Text(String),
    /// `CURRENT_TIMESTAMP` or one of its synonyms: the time the row was
    /// written, and for the rows already stored, the statement's time.
    CurrentTimestamp,
    /// Anything else: a function, an expression, a literal with an
    /// introducer or in a form this does not read, as written.
    Other(String),
}

fn declared_default(options: &[sqlparser::ast::ColumnOptionDef]) -> DeclaredDefault {
    use sqlparser::ast::{ColumnOption, Expr, UnaryOperator, Value};
    let Some(expression) = options.iter().find_map(|option| match &option.option {
        ColumnOption::Default(expression) => Some(expression),
        _ => None,
    }) else {
        return DeclaredDefault::Absent;
    };
    match expression {
        Expr::Value(value) => match &value.value {
            Value::Null => DeclaredDefault::Null,
            Value::Number(number, _) => DeclaredDefault::Number(number.clone()),
            Value::Boolean(value) => DeclaredDefault::Number(u8::from(*value).to_string()),
            Value::SingleQuotedString(text) | Value::DoubleQuotedString(text) => {
                DeclaredDefault::Text(text.clone())
            }
            _ => DeclaredDefault::Other(expression.to_string()),
        },
        Expr::UnaryOp {
            op: operator @ (UnaryOperator::Minus | UnaryOperator::Plus),
            expr,
        } => match expr.as_ref() {
            Expr::Value(value) => match &value.value {
                Value::Number(number, _) => {
                    DeclaredDefault::Number(if matches!(operator, UnaryOperator::Minus) {
                        format!("-{number}")
                    } else {
                        number.clone()
                    })
                }
                _ => DeclaredDefault::Other(expression.to_string()),
            },
            _ => DeclaredDefault::Other(expression.to_string()),
        },
        Expr::Function(function)
            if matches!(
                function.name.to_string().to_ascii_uppercase().as_str(),
                "CURRENT_TIMESTAMP" | "NOW" | "LOCALTIME" | "LOCALTIMESTAMP"
            ) =>
        {
            DeclaredDefault::CurrentTimestamp
        }
        Expr::Identifier(identifier)
            if matches!(
                identifier.value.to_ascii_uppercase().as_str(),
                "CURRENT_TIMESTAMP" | "LOCALTIME" | "LOCALTIMESTAMP"
            ) =>
        {
            DeclaredDefault::CurrentTimestamp
        }
        _ => DeclaredDefault::Other(expression.to_string()),
    }
}

/// The columns `statement` adds, read from its own text.
///
/// The probe describes the source as it is now. A statement the stream
/// reaches after the source has changed the table again describes a schema
/// the probe no longer shows, and the statement is then the only record of
/// what the column was.
pub(crate) fn added_columns(statement: &str) -> Option<Vec<AddedColumn>> {
    use sqlparser::ast::{ColumnOption, GeneratedExpressionMode, MySQLColumnPosition};
    let mut added = Vec::new();
    for statement in parse_source_ddl(&column_clauses(statement)).ok()? {
        let Statement::AlterTable(alter) = statement else {
            continue;
        };
        for operation in alter.operations {
            let AlterTableOperation::AddColumn {
                column_def,
                column_position,
                ..
            } = operation
            else {
                continue;
            };
            added.push(AddedColumn {
                name: column_def.name.value.clone(),
                declared_type: column_def.data_type.to_string(),
                plain_nullable: column_def.options.iter().all(|option| {
                    matches!(option.option, ColumnOption::Null | ColumnOption::Comment(_))
                }),
                fill_declared: column_def.options.iter().all(|option| {
                    matches!(
                        option.option,
                        ColumnOption::Null
                            | ColumnOption::NotNull
                            | ColumnOption::Default(_)
                            | ColumnOption::Comment(_)
                            | ColumnOption::OnUpdate(_)
                    )
                }),
                nullable: !column_def
                    .options
                    .iter()
                    .any(|option| matches!(option.option, ColumnOption::NotNull)),
                virtual_generated: column_def.options.iter().any(|option| {
                    matches!(
                        &option.option,
                        ColumnOption::Generated {
                            generation_expr: Some(_),
                            generation_expr_mode,
                            ..
                        } if !matches!(generation_expr_mode, Some(GeneratedExpressionMode::Stored))
                    )
                }),
                position: match column_position {
                    Some(MySQLColumnPosition::First) => AddedPosition::First,
                    Some(MySQLColumnPosition::After(column)) => AddedPosition::After(column.value),
                    None => AddedPosition::Last,
                },
                default: declared_default(&column_def.options),
            });
        }
    }
    Some(added)
}

/// What one DDL statement means for the tracked schema.
///
/// Object names qualified to a DIFFERENT schema are dropped during
/// classification rather than filtered by the caller, because the two
/// mistakes they invite are severe and opposite: `DROP TABLE other_db.t`
/// routed by its bare table name orphans the tracked `t`, and
/// `CREATE TABLE other_db.t` reaches the auto-include path, is absent from
/// the tracked schema's probe, and errors the stream without advancing the
/// checkpoint - which retries the same statement forever.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ParsedDdl {
    pub(crate) actions: Vec<DdlAction>,
    /// Whether any surviving action named the tracked schema EXPLICITLY.
    /// The caller's session-schema gate cannot see this on its own: a
    /// statement like `DROP TABLE app.t` issued from a session sitting in
    /// another schema is still the tracked schema's DDL.
    pub(crate) names_tracked_schema: bool,
}

/// The `(schema, table)` an `ALTER TABLE` names, read lexically.
///
/// The statements this is used for are precisely the ones the SQL parser
/// rejects, so it cannot help here. Handles the optional `IF EXISTS`, the
/// schema qualifier, and backtick quoting.
fn alter_table_target(statement: &str) -> Option<(Option<String>, String)> {
    alter_table_parts(statement).map(|(schema, name, _)| (schema, name))
}

/// The schema, table and the clause text that follows the table name, for a
/// statement that begins `ALTER TABLE` (see [`readable_ddl`] for one a tool
/// tagged with a comment or wrote with `ONLINE`/`IGNORE`).
fn alter_table_parts(statement: &str) -> Option<(Option<String>, String, &str)> {
    let (name, clauses) = Tokens::of(statement).alter_parts(statement)?;
    Some((name.schema, name.table, clauses))
}

/// Clauses that rebuild or re-describe a table without changing a row or a
/// column: a forced rebuild, a physical reorder, and table options. The
/// mirror holds decoded rows in its own layout, so none of them has anything
/// to apply; the re-probe adopts whatever metadata they change.
const REBUILD_ONLY_CLAUSES: &[&str] = &[
    "FORCE",
    "ORDER BY",
    "ENGINE",
    "ROW_FORMAT",
    "AUTO_INCREMENT",
    "COMMENT",
    "ALGORITHM",
    "LOCK",
    "KEY_BLOCK_SIZE",
    // A dump's restore around each table's rows: index upkeep switched off
    // and on.
    "DISABLE KEYS",
    "ENABLE KEYS",
    // An index under another name, or hidden from the source's planner.
    "RENAME INDEX",
    "RENAME KEY",
    "ALTER INDEX",
    "STATS_PERSISTENT",
    "STATS_AUTO_RECALC",
    "STATS_SAMPLE_PAGES",
    "AVG_ROW_LENGTH",
    "CHECKSUM",
    "DELAY_KEY_WRITE",
    "PACK_KEYS",
    "MAX_ROWS",
    "MIN_ROWS",
    "COMPRESSION",
    "ENCRYPTION",
    "DEFAULT CHARSET",
    "DEFAULT CHARACTER SET",
    "DEFAULT COLLATE",
    // Re-encodes every text column; see `parse_ddl` on why that is metadata.
    "CONVERT TO CHARACTER SET",
    "CONVERT TO CHARSET",
    "CHARSET",
    "CHARACTER SET",
    "COLLATE",
];

/// Partition maintenance that moves no row out of the table and none into
/// it. Each takes the rest of the statement. Dropping, emptying, exchanging,
/// discarding or importing a partition does change rows, and is copied.
const PARTITION_UPKEEP: &[&str] = &[
    "ADD PARTITION",
    "REORGANIZE PARTITION",
    "COALESCE PARTITION",
    "REBUILD PARTITION",
    "ANALYZE PARTITION",
    "CHECK PARTITION",
    "OPTIMIZE PARTITION",
    "REPAIR PARTITION",
];

/// Whether every clause of an `ALTER TABLE` is rebuild-only. The parser does
/// not read several of these forms, and an unreadable statement quarantines
/// the table it names - so a routine `ALTER TABLE t FORCE` took a table out of
/// service until someone resynchronised it.
fn rebuild_only_alter(statement: &str) -> bool {
    let Some((_, _, clauses)) = alter_table_parts(statement) else {
        return false;
    };
    let clauses = clauses.trim().trim_end_matches(';').trim();
    // `ALTER TABLE t` with no clause is a statement the source accepts and
    // does nothing for; the parser wants a clause and refused it.
    if clauses.is_empty() {
        return true;
    }
    for part in top_level_clauses(clauses) {
        let clause = clause_words(part);
        if starts_with_clause(&clause, PARTITION_UPKEEP) {
            return true;
        }
        if !starts_with_clause(&clause, REBUILD_ONLY_CLAUSES) {
            return false;
        }
        // ORDER BY comes last and its column list is comma-separated.
        if clause.starts_with("ORDER BY") {
            return true;
        }
    }
    true
}

/// The comma-separated clauses of an `ALTER TABLE`, split only at commas
/// outside quotes and parentheses. A backslash inside a quoted string
/// escapes the character after it, so `COMMENT 'a\', b'` stays one clause.
fn top_level_clauses(clauses: &str) -> Vec<&str> {
    let mut depth = 0_i32;
    let mut quote = None;
    let mut escaped = false;
    let mut start = 0;
    let mut parts = Vec::new();
    for (offset, character) in clauses.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, character) {
            (Some(open), '\\') if open != '`' => escaped = true,
            (Some(open), c) if c == open => quote = None,
            (None, '\'' | '"' | '`') => quote = Some(character),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(&clauses[start..offset]);
                start = offset + 1;
            }
            _ => {}
        }
    }
    parts.push(&clauses[start..]);
    parts
}

/// A clause's words, upper-cased and one space apart: a statement may break
/// `CONVERT TO\n  CHARACTER SET` across lines.
fn clause_words(clause: &str) -> String {
    clause
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase()
}

/// Whether an upper-cased clause opens with one of `options` as a whole word.
fn starts_with_clause(clause: &str, options: &[&str]) -> bool {
    options.iter().any(|option| {
        clause
            .strip_prefix(option)
            .is_some_and(|after| after.is_empty() || after.starts_with([' ', '=', '\t', '\n']))
    })
}

const CONVERSION_CLAUSES: &[&str] = &["CONVERT TO CHARACTER SET", "CONVERT TO CHARSET"];

/// An `ALTER TABLE` that converts the table's character set beside other
/// clauses, with the conversion taken out: the parser cannot read the
/// conversion, and classifying the whole statement by it kept a column it
/// added from ever reaching the mirror. The conversion itself changes no
/// stored value, and the re-probe that follows any column change adopts the
/// collation it sets. `None` when the statement has no conversion, or
/// nothing but conversions and rebuild-only clauses.
fn without_conversion(statement: &str) -> Option<String> {
    let statement = readable_ddl(statement);
    let (_, _, clauses) = alter_table_parts(&statement)?;
    let head = &statement[..statement.len() - clauses.len()];
    let clauses = clauses.trim().trim_end_matches(';').trim();
    let parts = top_level_clauses(clauses);
    let kept = parts
        .iter()
        .filter(|part| !starts_with_clause(&clause_words(part), CONVERSION_CLAUSES))
        .map(|part| part.trim())
        .collect::<Vec<_>>();
    (kept.len() < parts.len() && !kept.is_empty())
        .then(|| format!("{} {}", head.trim_end(), kept.join(", ")))
}

/// An `ALTER TABLE` read for what it does to the table's columns.
pub(crate) struct ColumnStatement {
    /// The clauses, apart from a conversion and the clauses that only say
    /// how the source carries the change out. Empty for a statement made
    /// only of rebuild and table-option clauses.
    pub(crate) operations: Vec<AlterTableOperation>,
    /// The character set a `CONVERT TO CHARACTER SET` moves every text
    /// column to.
    pub(crate) converted_to: Option<String>,
}

/// `statement` read clause by clause, or `None` when it is not one
/// `ALTER TABLE` this can read completely.
pub(crate) fn column_statement(statement: &str) -> Option<ColumnStatement> {
    let readable = readable_ddl(statement);
    let (_, _, clauses) = alter_table_parts(&readable)?;
    let mut converted_to = None;
    for part in top_level_clauses(clauses.trim().trim_end_matches(';')) {
        let words = clause_words(part);
        if let Some(option) = CONVERSION_CLAUSES
            .iter()
            .find(|option| starts_with_clause(&words, &[option]))
        {
            let name = words[option.len()..]
                .trim_start_matches([' ', '='])
                .split_whitespace()
                .next()?
                .trim_matches(['`', '\'', '"'])
                .to_ascii_lowercase();
            converted_to = Some(name);
        }
    }
    if rebuild_only_alter(&readable) {
        return Some(ColumnStatement {
            operations: Vec::new(),
            converted_to,
        });
    }
    let mut statements = parse_source_ddl(&column_clauses(&readable)).ok()?;
    if statements.len() != 1 {
        return None;
    }
    let Statement::AlterTable(alter) = statements.pop()? else {
        return None;
    };
    Some(ColumnStatement {
        operations: alter.operations,
        converted_to,
    })
}

/// What a statement does to its table's default character set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TableDefault {
    /// The statement does not set it.
    Unchanged,
    /// The statement sets it to this set.
    Set(String),
    /// The statement may set it, and not in a way read here: a table option
    /// list not read completely, a collation whose set is not plain from
    /// its name, `CHARACTER SET DEFAULT`.
    Unknown,
}

/// Character sets a collation name can begin with, so that the set of a
/// `COLLATE` option is read from the name only where the name says it.
const CHARSETS: &[&str] = &[
    "armscii8", "ascii", "big5", "binary", "cp1250", "cp1251", "cp1256", "cp1257", "cp850",
    "cp852", "cp866", "cp932", "dec8", "eucjpms", "euckr", "gb18030", "gb2312", "gbk", "geostd8",
    "greek", "hebrew", "hp8", "keybcs2", "koi8r", "koi8u", "latin1", "latin2", "latin5", "latin7",
    "macce", "macroman", "sjis", "swe7", "tis620", "ucs2", "ujis", "utf16", "utf16le", "utf32",
    "utf8", "utf8mb3", "utf8mb4",
];

/// The set a collation belongs to, where its name begins with one.
fn collation_charset(collation: &str) -> Option<String> {
    let collation = collation.to_ascii_lowercase();
    CHARSETS
        .iter()
        .filter(|charset| {
            collation == **charset
                || collation
                    .strip_prefix(**charset)
                    .is_some_and(|rest| rest.starts_with('_'))
        })
        .max_by_key(|charset| charset.len())
        .map(|charset| (*charset).to_owned())
}

/// A clause's tokens outside quotes: words, `=`, quoted strings and
/// parenthesised runs, each one token.
fn option_tokens(clause: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut characters = clause.chars().peekable();
    while let Some(&character) = characters.peek() {
        if character.is_whitespace() {
            characters.next();
        } else if character == '=' {
            characters.next();
            tokens.push("=".to_owned());
        } else if matches!(character, '\'' | '"' | '`') {
            let quote = character;
            let mut token = String::new();
            characters.next();
            loop {
                let next = characters.next()?;
                if next == '\\' && quote != '`' {
                    token.push(characters.next()?);
                } else if next == quote {
                    if characters.peek() == Some(&quote) {
                        characters.next();
                        token.push(quote);
                    } else {
                        break;
                    }
                } else {
                    token.push(next);
                }
            }
            tokens.push(format!("{quote}{token}"));
        } else if character == '(' {
            let mut depth = 0_u32;
            let mut token = String::new();
            for next in characters.by_ref() {
                token.push(next);
                match next {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            tokens.push(token);
        } else {
            let mut token = String::new();
            while let Some(&next) = characters.peek() {
                if next.is_whitespace() || matches!(next, '=' | '\'' | '"' | '`' | '(') {
                    break;
                }
                token.push(next);
                characters.next();
            }
            tokens.push(token);
        }
    }
    Some(tokens)
}

/// Clause openings that change columns, indexes or keys rather than
/// table options; a default never stands in them.
const COLUMN_CLAUSES: &[&str] = &[
    "ADD",
    "DROP",
    "MODIFY",
    "CHANGE",
    "ALTER",
    "RENAME",
    "ALGORITHM",
    "LOCK",
    "FORCE",
    "ORDER",
    "DISABLE",
    "ENABLE",
    "DISCARD",
    "IMPORT",
    "VALIDATION",
    "WITH",
    "WITHOUT",
    // Partitioning, which comes last and holds no table option.
    "PARTITION",
    "REMOVE",
    "COALESCE",
    "REORGANIZE",
    "EXCHANGE",
    "ANALYZE",
    "CHECK",
    "OPTIMIZE",
    "REBUILD",
    "REPAIR",
    "TRUNCATE",
    "UPGRADE",
];

/// What `statement` does to its table's default character set, from every
/// form that sets it - `CONVERT TO CHARACTER SET`, `[DEFAULT] CHARACTER
/// SET`, `CHARSET` and `COLLATE` table options - wherever they stand among
/// the other options and however they are separated. The last one wins, as
/// at the source. A table option list that is not read completely makes
/// the answer [`TableDefault::Unknown`].
#[must_use]
pub fn table_default_charset(statement: &str) -> TableDefault {
    // Text MariaDB runs and MySQL reads as a comment: whichever the source
    // is, it may set the default.
    if statement.contains("/*M!") {
        return TableDefault::Unknown;
    }
    // Text a server runs only from some version on: read here, it may not
    // have run there, and left out, it may have.
    if statement
        .match_indices("/*!")
        .any(|(at, _)| statement[at + 3..].starts_with(|c: char| c.is_ascii_digit()))
    {
        return TableDefault::Unknown;
    }
    let readable = readable_ddl(statement);
    let Some((_, _, clauses)) = alter_table_parts(&readable) else {
        return TableDefault::Unchanged;
    };
    let mut outcome = TableDefault::Unchanged;
    // Inside `ORDER BY a, b`, whose commas separate columns, not clauses.
    let mut ordering = false;
    for part in top_level_clauses(clauses.trim().trim_end_matches(';')) {
        // Partition upkeep takes the rest of the statement, and holds no
        // table option.
        if starts_with_clause(&clause_words(part), PARTITION_UPKEEP) {
            return outcome;
        }
        let Some(tokens) = option_tokens(part) else {
            return TableDefault::Unknown;
        };
        let upper = tokens
            .iter()
            .map(|token| token.to_ascii_uppercase())
            .collect::<Vec<_>>();
        let Some(first) = upper.first() else {
            continue;
        };
        if ordering
            && (upper.len() == 1 || upper.len() == 2 && matches!(upper[1].as_str(), "ASC" | "DESC"))
        {
            continue;
        }
        ordering = first == "ORDER";
        if first == "CONVERT" {
            // CONVERT TO {CHARACTER SET | CHAR SET | CHARSET} name
            //   [COLLATE [=] name], and nothing else.
            let Some((TableOption::Charset, width)) = upper
                .get(1)
                .filter(|to| *to == "TO")
                .and_then(|_| upper.get(2..).and_then(table_option))
            else {
                return TableDefault::Unknown;
            };
            let at = 2 + width;
            let rest = &upper[(at + 1).min(upper.len())..];
            let collation_only = match rest {
                [] => true,
                [collate, _] => collate == "COLLATE",
                [collate, equals, _] => collate == "COLLATE" && equals == "=",
                _ => false,
            };
            outcome = match tokens.get(at).map(|name| unquote(name)) {
                Some(name) if collation_only && !name.eq_ignore_ascii_case("default") => {
                    TableDefault::Set(name.to_ascii_lowercase())
                }
                _ => return TableDefault::Unknown,
            };
            continue;
        }
        if COLUMN_CLAUSES.contains(&first.as_str()) {
            continue;
        }
        // A table option list: [DEFAULT] name [=] value, any number of them.
        // Unchanged only if every word is read as a known option: a name not
        // known, or tokens that pair up wrongly, may hide a default.
        let mut at = 0;
        while at < tokens.len() {
            if upper[at] == "DEFAULT" {
                at += 1;
            }
            let Some((option, width)) = table_option(&upper[at..]) else {
                return TableDefault::Unknown;
            };
            at += width;
            if upper.get(at).is_some_and(|token| token == "=") {
                at += 1;
            }
            let Some(mut value) = tokens.get(at).filter(|value| *value != "=") else {
                return TableDefault::Unknown;
            };
            at += 1;
            // A string with a character-set introducer before it.
            if value.starts_with('_')
                && let Some(text) = tokens.get(at).filter(|text| text.starts_with(['\'', '"']))
            {
                value = text;
                at += 1;
            }
            // Adjacent strings are one string.
            if value.starts_with(['\'', '"']) {
                while tokens
                    .get(at)
                    .is_some_and(|text| text.starts_with(['\'', '"']))
                {
                    at += 1;
                }
            }
            let value = unquote(value);
            match option {
                TableOption::Charset if !value.eq_ignore_ascii_case("default") => {
                    outcome = TableDefault::Set(value.to_ascii_lowercase());
                }
                TableOption::Collate => match collation_charset(&value) {
                    Some(charset) => outcome = TableDefault::Set(charset),
                    None => return TableDefault::Unknown,
                },
                TableOption::Charset => return TableDefault::Unknown,
                TableOption::Other => {}
            }
        }
    }
    outcome
}

enum TableOption {
    Charset,
    Collate,
    Other,
}

/// Table options other than the default, one word or two.
const TABLE_OPTIONS: &[&str] = &[
    "AUTOEXTEND_SIZE",
    "AUTO_INCREMENT",
    "AVG_ROW_LENGTH",
    "CHECKSUM",
    "COMMENT",
    "COMPRESSION",
    "CONNECTION",
    "DATA DIRECTORY",
    "DELAY_KEY_WRITE",
    "ENCRYPTED",
    "ENCRYPTION",
    "ENCRYPTION_KEY_ID",
    "ENGINE",
    "ENGINE_ATTRIBUTE",
    "IETF_QUOTES",
    "INDEX DIRECTORY",
    "INSERT_METHOD",
    "KEY_BLOCK_SIZE",
    "MAX_ROWS",
    "MIN_ROWS",
    "PACK_KEYS",
    "PAGE_CHECKSUM",
    "PAGE_COMPRESSED",
    "PAGE_COMPRESSION_LEVEL",
    "PASSWORD",
    "ROW_FORMAT",
    "SECONDARY_ENGINE",
    "SECONDARY_ENGINE_ATTRIBUTE",
    "SEQUENCE",
    "STATS_AUTO_RECALC",
    "STATS_PERSISTENT",
    "STATS_SAMPLE_PAGES",
    "STORAGE",
    "TABLESPACE",
    "TRANSACTIONAL",
    "UNION",
];

/// The table option `words` begin with, and how many words its name takes.
fn table_option(words: &[String]) -> Option<(TableOption, usize)> {
    let first = words.first()?.as_str();
    let second = words.get(1).map(String::as_str);
    match (first, second) {
        ("CHARACTER" | "CHAR", Some("SET")) => return Some((TableOption::Charset, 2)),
        ("CHARSET", _) => return Some((TableOption::Charset, 1)),
        ("COLLATE", _) => return Some((TableOption::Collate, 1)),
        _ => {}
    }
    if let Some(second) = second
        && TABLE_OPTIONS.contains(&format!("{first} {second}").as_str())
    {
        return Some((TableOption::Other, 2));
    }
    TABLE_OPTIONS
        .contains(&first)
        .then_some((TableOption::Other, 1))
}

fn unquote(token: &str) -> String {
    token
        .strip_prefix(['\'', '"', '`'])
        .unwrap_or(token)
        .to_owned()
}

/// Whether a clause changes indexes or constraints and no column.
pub(crate) fn changes_no_column(operation: &AlterTableOperation) -> bool {
    index_only(operation)
}

/// Whether an `ALTER TABLE` converts the table's character set. Such a
/// statement re-describes every text column, so what it says of the
/// columns it names is not the table's whole new shape: the re-probe is.
#[cfg(test)]
pub(crate) fn converts_charset(statement: &str) -> bool {
    alter_table_parts(&readable_ddl(statement)).is_some_and(|(_, _, clauses)| {
        top_level_clauses(clauses.trim().trim_end_matches(';'))
            .iter()
            .any(|part| starts_with_clause(&clause_words(part), CONVERSION_CLAUSES))
    })
}

/// `statement` with any character-set conversion taken out, for the readers
/// of its column clauses: the parser cannot read the conversion, and failing
/// on it lost the column clauses beside it.
fn column_clauses(statement: &str) -> std::borrow::Cow<'_, str> {
    without_conversion(statement).map_or(std::borrow::Cow::Borrowed(statement), Into::into)
}

/// Parses one replicated DDL statement.
///
/// A source running with `ANSI_QUOTES` writes its identifiers in double
/// quotes, which the default lexer reads as string literals - so a perfectly
/// ordinary `CREATE TABLE "x"` did not parse, and the statement's database
/// stopped replicating at that offset. The source's SQL mode is not carried
/// with the statement, so the reading is settled the only way available:
/// parse as written, and on failure parse again with double quotes
/// delimiting identifiers.
///
/// Nothing loses a valid reading to that retry. The first parse rejects a
/// double-quoted token outright - it wants a string literal and does not
/// count one as such - so any statement carrying double quotes has already
/// failed by the time the retry runs, and every statement that parsed as
/// written returns before reaching it.
///
/// `ALGORITHM = ...` and `LOCK = ...` say how the source carries a change
/// out, not what the change is, and are dropped from what is returned. Left
/// in, they sat beside the column clauses as operations of their own, and
/// `MODIFY c VARCHAR(64), ALGORITHM = INPLACE, LOCK = NONE` read as a mixed
/// statement that needed a recopy.
fn parse_source_ddl(statement: &str) -> Result<Vec<Statement>, CdcError> {
    let read = pintail_sql::read_source_statement(statement.len(), || {
        Parser::parse_sql(&MySqlDialect {}, statement)
    });
    let mut statements = match read {
        Ok(statements) => statements,
        Err(default) => {
            let quoted = pintail_sql::ParseMode {
                ansi_quotes: true,
                ..pintail_sql::ParseMode::default()
            };
            pintail_sql::with_parse_mode(quoted, || pintail_sql::parse_statements(statement))
                .map_err(|_| CdcError::Ddl(format!("cannot parse DDL `{statement}`: {default}")))?
        }
    };
    for statement in &mut statements {
        if let Statement::AlterTable(alter) = statement {
            alter.operations.retain(|operation| {
                !matches!(
                    operation,
                    AlterTableOperation::Algorithm { .. } | AlterTableOperation::Lock { .. }
                )
            });
        }
    }
    Ok(statements)
}

/// `statement` as the classification below reads it: comments gone, and its
/// opening words one space apart.
///
/// The source logs a statement as it was sent. A migration tool that tags
/// its statements - `/* step 4 */ ALTER TABLE t ...`, `alter /* tool */
/// table t ...` - or breaks the line after `ALTER` sent one that began with
/// none of the words looked for here, so it was read as no schema change
/// at all and the table's declaration moved without the mirror following.
/// A `/*! ... */` comment is not one to the source: its text is kept.
pub(crate) fn readable_ddl(statement: &str) -> String {
    opening_words_spaced(&without_comments(statement))
}

/// `statement` with its comments gone, white space runs one space, and the
/// text of executable comments kept, itself without comments.
fn without_comments(statement: &str) -> String {
    let mut text = String::with_capacity(statement.len());
    let mut chars = statement.chars().peekable();
    let mut quote = None;
    while let Some(character) = chars.next() {
        if let Some(open) = quote {
            text.push(character);
            if character == '\\' && open != '`' {
                text.extend(chars.next());
            } else if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '\'' | '"' | '`' => {
                quote = Some(character);
                text.push(character);
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let kept = chars.peek() == Some(&'!');
                if kept {
                    chars.next();
                    while chars.peek().is_some_and(char::is_ascii_digit) {
                        chars.next();
                    }
                }
                text.push(' ');
                let mut body = String::new();
                while let Some(inner) = chars.next() {
                    if inner == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        break;
                    }
                    body.push(inner);
                }
                if kept {
                    text.push_str(&without_comments(&body));
                }
                text.push(' ');
            }
            '#' => {
                for inner in chars.by_ref() {
                    if inner == '\n' {
                        break;
                    }
                }
                text.push(' ');
            }
            '-' if chars.peek() == Some(&'-') => {
                let mut ahead = chars.clone();
                ahead.next();
                if ahead.peek().is_none_or(|next| next.is_whitespace()) {
                    for inner in chars.by_ref() {
                        if inner == '\n' {
                            break;
                        }
                    }
                    text.push(' ');
                } else {
                    text.push(character);
                }
            }
            // Every run of white space is one space: a line break or a tab
            // between two words reads as the space between them.
            c if c.is_whitespace() => {
                if !text.ends_with(' ') {
                    text.push(' ');
                }
            }
            _ => text.push(character),
        }
    }
    text
}

/// `text` with the words up to and including TABLE one space apart.
/// `ONLINE`, `OFFLINE` and `IGNORE` between ALTER and TABLE change how the
/// source works, not what the statement does, and are dropped.
fn opening_words_spaced(text: &str) -> String {
    let rest = text.trim_start();
    let mut head = Vec::new();
    let mut remaining = rest;
    for _ in 0..4 {
        let trimmed = remaining.trim_start();
        let end = trimmed
            .find(|character: char| !character.is_ascii_alphabetic())
            .unwrap_or(trimmed.len());
        if end == 0 {
            break;
        }
        let word = &trimmed[..end];
        remaining = &trimmed[end..];
        let table = word.eq_ignore_ascii_case("TABLE");
        if !["ONLINE", "OFFLINE", "IGNORE"]
            .iter()
            .any(|modifier| word.eq_ignore_ascii_case(modifier))
            || !head
                .first()
                .is_some_and(|first: &&str| first.eq_ignore_ascii_case("ALTER"))
        {
            head.push(word);
        }
        if table {
            return format!("{}{remaining}", head.join(" "));
        }
    }
    rest.to_owned()
}

/// Whether `operation` adds an index that identifies no row and needs no
/// reconciliation: a plain, full-text or spatial index, or a check.
fn plain_index_added(operation: &AlterTableOperation) -> bool {
    matches!(
        operation,
        AlterTableOperation::AddConstraint {
            constraint: TableConstraint::Index(_)
                | TableConstraint::FulltextOrSpatial(_)
                | TableConstraint::Check(_),
            ..
        }
    )
}

/// Whether `operation` changes only indexes or constraints, which have no
/// storage here.
fn index_only(operation: &AlterTableOperation) -> bool {
    matches!(
        operation,
        AlterTableOperation::AddConstraint {
            constraint: TableConstraint::Unique(_)
                | TableConstraint::ForeignKey(_)
                | TableConstraint::Check(_)
                | TableConstraint::Index(_)
                | TableConstraint::FulltextOrSpatial(_),
            ..
        } | AlterTableOperation::DropIndex { .. }
            | AlterTableOperation::DropConstraint { .. }
            | AlterTableOperation::DropForeignKey { .. }
    )
}

/// A clause that redeclares a column in place, gives it a new default, or
/// renames it: everything a `ModifyColumns` or `RenameAndModifyColumns`
/// statement is made of.
fn redeclares_or_renames(operation: &AlterTableOperation) -> bool {
    matches!(
        operation,
        AlterTableOperation::ModifyColumn { .. }
            | AlterTableOperation::ChangeColumn { .. }
            | AlterTableOperation::RenameColumn { .. }
            // A new default changes no stored row: the source keeps every
            // value it holds, and so does the mirror.
            | AlterTableOperation::AlterColumn {
                op: AlterColumnOperation::SetDefault { .. } | AlterColumnOperation::DropDefault,
                ..
            }
    )
}

/// The `(old name, new name)` a clause renames a column by, if it does.
fn column_rename(operation: &AlterTableOperation) -> Option<(String, String)> {
    let (old_name, new_name) = match operation {
        AlterTableOperation::ChangeColumn {
            old_name, new_name, ..
        } => (old_name, new_name),
        AlterTableOperation::RenameColumn {
            old_column_name,
            new_column_name,
        } => (old_column_name, new_column_name),
        _ => return None,
    };
    (!old_name.value.eq_ignore_ascii_case(&new_name.value))
        .then(|| (old_name.value.clone(), new_name.value.clone()))
}

/// A clause that redeclares a column under its own name or gives it a new
/// default: everything a `ModifyColumns` statement is made of.
fn redeclares_in_place(operation: &AlterTableOperation) -> bool {
    redeclares_or_renames(operation)
        && !renames_column(operation)
        && !matches!(operation, AlterTableOperation::RenameColumn { .. })
}

/// Whether a clause gives a column a new name.
fn renames_column(operation: &AlterTableOperation) -> bool {
    column_rename(operation).is_some()
}

/// Every rename the clauses make, in statement order.
fn column_renames(operations: &[AlterTableOperation]) -> Vec<(String, String)> {
    operations.iter().filter_map(column_rename).collect()
}

#[cfg(test)]
pub(crate) fn parse_ddl(statement: &str, database: &str) -> Result<ParsedDdl, CdcError> {
    parse_ddl_in(statement, database, "")
}

/// What `statement`, run in the session's database `session` (empty when
/// the log does not say), does to the tables of `database`. A name without
/// a database of its own is the session's.
#[allow(clippy::too_many_lines)] // linear DDL-statement classification table
pub(crate) fn parse_ddl_in<'a>(
    statement: &str,
    database: impl Into<Database<'a>>,
    session: &str,
) -> Result<ParsedDdl, CdcError> {
    let database = database.into();
    let tokens = Tokens::of(statement);
    if let Some(statement) = tokens.after_set_statement(statement) {
        return parse_ddl_in(statement, database, session);
    }
    let head = tokens.head();
    if !head.on_tables() || head.temporary {
        return other_schema_statement(statement, &tokens, &head, database, session);
    }
    if head.of_another_database(database, session) {
        // Every table it names, the new name of a rename too, is of
        // another database.
        return Ok(ParsedDdl::default());
    }
    // Text MariaDB runs and a reader takes for a comment: the statement is
    // one on a table, which is then not read.
    if tokens.mariadb_text {
        return Err(CdcError::Ddl(format!(
            "statement with text only MariaDB runs, not read: {statement}"
        )));
    }
    if head.verb == "RENAME" {
        return renamed_by_tokens(statement, &head, database, session);
    }
    if let Some(plain) = tokens.alter_without_wait(statement) {
        return parse_ddl_in(&plain, database, session);
    }
    let statement = readable_ddl(statement);
    let statement = statement.as_str();
    // `ALTER TABLE ... CONVERT TO CHARACTER SET ...` is valid MySQL that
    // sqlparser 0.62 cannot parse, so it arrived here as a hard error and
    // stopped schema tracking outright - replication failing on a statement
    // the source accepted. It is also exactly what an operator runs to move a
    // table onto a collation this engine can compare, so the fix for one
    // collation problem was triggering another.
    //
    // Classified as metadata-only. Pintail stores decoded values rather than
    // source bytes, so re-encoding a column between character sets leaves the
    // logical value identical; what changes is the collation, and that is
    // metadata the re-probe adopts. A narrowing conversion that MySQL cannot
    // represent losslessly would change values, and needs an operator resync -
    // recorded in docs/limitations.md rather than guessed at here, because the
    // statement alone does not say which kind it is.
    if head.verb == "ALTER" && rebuild_only_alter(statement) {
        return Ok(alter_table_target(statement)
            .map(|(schema, table)| {
                let name = Name {
                    schema: schema.clone(),
                    table: table.clone(),
                };
                if !name.in_database(database, session) {
                    return ParsedDdl::default();
                }
                ParsedDdl {
                    actions: vec![DdlAction::Alter {
                        table,
                        kind: AlterKind::IndexOnly,
                    }],
                    names_tracked_schema: schema.is_some(),
                }
            })
            .unwrap_or_default());
    }
    if head.verb == "ALTER"
        && let Some(rest) = without_conversion(statement)
    {
        // A table renamed and converted in one statement keeps none of its
        // text columns' sets: followed as a rename alone, its rows would be
        // read in the old one.
        let mut parsed = parse_ddl_in(&rest, database, session)?;
        parsed.actions = parsed
            .actions
            .into_iter()
            .flat_map(copied_under_new_name)
            .collect();
        return Ok(parsed);
    }
    let statements = match parse_source_ddl(statement) {
        Ok(statements) => statements,
        // Not read whole, but it renames the table: it is followed to its
        // new name and copied there, never set aside under a name the source
        // no longer has.
        Err(error) => return renamed_and_not_read(statement, database, session).ok_or(error),
    };
    let mut parsed = ParsedDdl::default();
    for statement in statements {
        match statement {
            Statement::AlterTable(mut alter) => {
                let Some(table) = table_in_schema(&alter.name, database, session, &mut parsed)?
                else {
                    // Renamed in from another database: a new table here.
                    for operation in &alter.operations {
                        if let AlterTableOperation::RenameTable {
                            table_name:
                                RenameTableNameKind::As(new_name) | RenameTableNameKind::To(new_name),
                        } = operation
                            && let Some(table) =
                                table_in_schema(new_name, database, session, &mut parsed)?
                        {
                            parsed.actions.push(DdlAction::Create {
                                table,
                                if_not_exists: false,
                            });
                        }
                    }
                    continue;
                };
                // A plain index added beside a column clause - an ORM adds
                // a column and its index in one statement - changes nothing
                // stored here and nothing a row is identified by, so the
                // statement is read by its column clauses. A unique key, a
                // foreign key or a dropped index can change what identifies
                // a row or what has to be reconciled, which the column
                // handlers do not re-read: those stay a mixed statement.
                if !alter.operations.iter().all(index_only) {
                    alter
                        .operations
                        .retain(|operation| !plain_index_added(operation));
                }
                // `ALTER TABLE old RENAME [TO | AS] new` with nothing beside
                // it is `RENAME TABLE old TO new` spelled the other way: the
                // rows stay where they are and only the name moves. Read as
                // a change needing a recopy, the old name was set aside for
                // a copy its source no longer has a table for and retained
                // as dropped, and a table renamed away and back kept that
                // dropped row under its own name, so nothing mirrored it.
                // Beside anything else this does not follow completely, the
                // table is followed to its new name and copied there.
                let renamed_to = alter
                    .operations
                    .iter()
                    .find_map(|operation| match operation {
                        AlterTableOperation::RenameTable { table_name } => Some(table_name.clone()),
                        _ => None,
                    });
                if let Some(table_name) = &renamed_to
                    && alter.operations.iter().any(|operation| {
                        !matches!(
                            operation,
                            AlterTableOperation::RenameTable { .. }
                                | AlterTableOperation::Algorithm { .. }
                                | AlterTableOperation::Lock { .. }
                        )
                    })
                {
                    let (RenameTableNameKind::As(new_name) | RenameTableNameKind::To(new_name)) =
                        table_name;
                    match table_in_schema(new_name, database, session, &mut parsed)? {
                        Some(new_name) => {
                            parsed
                                .actions
                                .extend(copied_under_new_name(DdlAction::Alter {
                                    table,
                                    kind: AlterKind::RenameTable { new_name },
                                }));
                        }
                        None => parsed.actions.push(DdlAction::Drop { table }),
                    }
                    continue;
                }
                // How the source carries a rename out changes nothing here.
                if renamed_to.is_some() {
                    alter.operations.retain(|operation| {
                        !matches!(
                            operation,
                            AlterTableOperation::Algorithm { .. }
                                | AlterTableOperation::Lock { .. }
                        )
                    });
                }
                if let [AlterTableOperation::RenameTable { table_name }] =
                    alter.operations.as_slice()
                {
                    let (RenameTableNameKind::As(new_name) | RenameTableNameKind::To(new_name)) =
                        table_name;
                    match table_in_schema(new_name, database, session, &mut parsed)? {
                        Some(new_name) => parsed.actions.push(DdlAction::Alter {
                            table,
                            kind: AlterKind::RenameTable { new_name },
                        }),
                        None => parsed.actions.push(DdlAction::Drop { table }),
                    }
                    continue;
                }
                let kind = if alter.operations.iter().all(|operation| {
                    matches!(
                        operation,
                        AlterTableOperation::AddColumn { .. }
                            | AlterTableOperation::DropColumn { .. }
                    )
                }) {
                    let mut added = Vec::new();
                    let mut dropped = Vec::new();
                    for operation in &alter.operations {
                        match operation {
                            AlterTableOperation::AddColumn { column_def, .. } => {
                                added.push(column_def.name.value.clone());
                            }
                            AlterTableOperation::DropColumn { column_names, .. } => {
                                dropped.extend(column_names.iter().map(|name| name.value.clone()));
                            }
                            _ => {}
                        }
                    }
                    AlterKind::AddOrDropColumns { added, dropped }
                } else if alter
                    .operations
                    .iter()
                    .all(|operation| matches!(operation, AlterTableOperation::RenameColumn { .. }))
                {
                    AlterKind::RenameColumns(
                        alter
                            .operations
                            .iter()
                            .map(|operation| {
                                let AlterTableOperation::RenameColumn {
                                    old_column_name,
                                    new_column_name,
                                } = operation
                                else {
                                    unreachable!("all operations matched RenameColumn");
                                };
                                (old_column_name.value.clone(), new_column_name.value.clone())
                            })
                            .collect(),
                    )
                } else if alter.operations.iter().all(redeclares_or_renames)
                    && alter.operations.iter().any(renames_column)
                {
                    AlterKind::RenameAndModifyColumns(column_renames(&alter.operations))
                } else if alter.operations.iter().all(redeclares_in_place) {
                    AlterKind::ModifyColumns(
                        alter
                            .operations
                            .iter()
                            .map(|operation| match operation {
                                AlterTableOperation::ModifyColumn { col_name, .. } => {
                                    col_name.value.clone()
                                }
                                AlterTableOperation::ChangeColumn { old_name, .. } => {
                                    old_name.value.clone()
                                }
                                AlterTableOperation::AlterColumn { column_name, .. } => {
                                    column_name.value.clone()
                                }
                                _ => unreachable!("all operations matched modify/change"),
                            })
                            .collect(),
                    )
                } else if alter.operations.iter().all(index_only) {
                    AlterKind::IndexOnly
                } else {
                    AlterKind::RequiresResnapshot
                };
                parsed.actions.push(DdlAction::Alter { table, kind });
            }
            Statement::Truncate(truncate) => {
                for target in truncate.table_names {
                    let Some(table) =
                        table_in_schema(&target.name, database, session, &mut parsed)?
                    else {
                        continue;
                    };
                    parsed.actions.push(DdlAction::Truncate { table });
                }
            }
            Statement::Drop {
                object_type: ObjectType::Table,
                names,
                ..
            } => {
                for name in names {
                    let Some(table) = table_in_schema(&name, database, session, &mut parsed)?
                    else {
                        continue;
                    };
                    parsed.actions.push(DdlAction::Drop { table });
                }
            }
            Statement::CreateTable(create) if !create.temporary => {
                let Some(table) = table_in_schema(&create.name, database, session, &mut parsed)?
                else {
                    continue;
                };
                // MariaDB's CREATE OR REPLACE drops the table first.
                if create.or_replace {
                    parsed.actions.push(DdlAction::Drop {
                        table: table.clone(),
                    });
                }
                parsed.actions.push(DdlAction::Create {
                    table,
                    if_not_exists: create.if_not_exists,
                });
            }
            Statement::RenameTable(renames) => {
                for rename in renames {
                    let Some(table) =
                        table_in_schema(&rename.old_name, database, session, &mut parsed)?
                    else {
                        // In from another database: a new table here.
                        if let Some(table) =
                            table_in_schema(&rename.new_name, database, session, &mut parsed)?
                        {
                            parsed.actions.push(DdlAction::Create {
                                table,
                                if_not_exists: false,
                            });
                        }
                        continue;
                    };
                    // A rename into another schema leaves this one: the
                    // table is gone from the mirror's point of view.
                    match table_in_schema(&rename.new_name, database, session, &mut parsed)? {
                        Some(new_name) => parsed.actions.push(DdlAction::Alter {
                            table,
                            kind: AlterKind::RenameTable { new_name },
                        }),
                        None => parsed.actions.push(DdlAction::Drop { table }),
                    }
                }
            }
            _ => {}
        }
    }
    Ok(parsed)
}

/// A statement that is no CREATE, ALTER, DROP or RENAME of a table and no
/// TRUNCATE, or one of a temporary table. A DROP of the mirrored database
/// drops each of its tables; a DROP INDEX is judged by the key the table is
/// probed with afterwards. A statement whose text may still change a table
/// (it holds TRUNCATE, or TABLE after a verb that changes one) and does not
/// belong wholly to another database is not understood: an error, and the
/// caller copies again every mirrored table it names. Anything else - an
/// index made, a view, a trigger, a routine, a user, a temporary table, or
/// a kind not known here - changes nothing; a kind not known is logged once.
fn other_schema_statement(
    statement: &str,
    tokens: &Tokens,
    head: &Head,
    database: Database<'_>,
    session: &str,
) -> Result<ParsedDdl, CdcError> {
    match (head.verb.as_str(), head.object.as_str()) {
        ("DROP", "DATABASE" | "SCHEMA") => Ok(
            if head
                .names
                .first()
                .is_some_and(|name| database.is(&name.table))
            {
                ParsedDdl {
                    actions: vec![DdlAction::DropDatabase],
                    names_tracked_schema: true,
                }
            } else {
                ParsedDdl::default()
            },
        ),
        // A unique index can be what a table without a primary key is keyed
        // by: the table is probed again, and another key means a copy.
        ("DROP", "INDEX") => Ok(head
            .names
            .first()
            .filter(|name| name.in_database(database, session))
            .map(|name| ParsedDdl {
                actions: vec![DdlAction::Alter {
                    table: name.table.clone(),
                    kind: AlterKind::IndexOnly,
                }],
                names_tracked_schema: name.schema.is_some(),
            })
            .unwrap_or_default()),
        _ if head.temporary || head.changes_no_rows() => Ok(ParsedDdl::default()),
        _ if tokens.may_change_tables() && !head.of_another_database(database, session) => {
            Err(CdcError::Ddl(format!("statement not read: {statement}")))
        }
        (verb, object) => {
            if ["CREATE", "ALTER", "DROP", "RENAME", "TRUNCATE"].contains(&verb) {
                note_kind_not_read(verb, object);
            }
            Ok(ParsedDdl::default())
        }
    }
}

/// `statement` without MariaDB's `SET STATEMENT ... FOR` before it.
pub(crate) fn without_set_statement(statement: &str) -> String {
    Tokens::of(statement)
        .after_set_statement(statement)
        .map_or_else(
            || statement.to_owned(),
            |inner| inner.trim_start().to_owned(),
        )
}

/// A `RENAME TABLE[S]` in every form the servers accept (`IF EXISTS`,
/// MariaDB's `WAIT n` and `NOWAIT`), from the pairs of names its tokens hold.
fn renamed_by_tokens(
    statement: &str,
    head: &Head,
    database: Database<'_>,
    session: &str,
) -> Result<ParsedDdl, CdcError> {
    if head.names.is_empty() || !head.names.len().is_multiple_of(2) {
        return Err(CdcError::Ddl(format!("statement not read: {statement}")));
    }
    let mut parsed = ParsedDdl::default();
    for pair in head.names.chunks(2) {
        let [old, new] = pair else {
            continue;
        };
        let (old_ours, new_ours) = (
            old.in_database(database, session),
            new.in_database(database, session),
        );
        if old.schema.is_some() && old_ours || new.schema.is_some() && new_ours {
            parsed.names_tracked_schema = true;
        }
        parsed.actions.push(match (old_ours, new_ours) {
            (true, true) => DdlAction::Alter {
                table: old.table.clone(),
                kind: AlterKind::RenameTable {
                    new_name: new.table.clone(),
                },
            },
            // Out of this database: gone from the mirror's point of view.
            (true, false) => DdlAction::Drop {
                table: old.table.clone(),
            },
            // In from another database: a new table here.
            (false, true) => DdlAction::Create {
                table: new.table.clone(),
                if_not_exists: false,
            },
            (false, false) => continue,
        });
    }
    Ok(parsed)
}

/// The tables of `database` a table statement names - for a CREATE, the
/// one it makes - read from its tokens. `None` for a statement of another
/// kind, whose tables can only be looked for in its text.
pub(crate) fn tables_named<'a>(
    statement: &str,
    database: impl Into<Database<'a>>,
    session: &str,
) -> Option<Vec<String>> {
    let database = database.into();
    let tokens = Tokens::of(statement);
    if let Some(inner) = tokens.after_set_statement(statement) {
        return tables_named(inner, database, session);
    }
    let head = tokens.head();
    if !head.on_tables() {
        return None;
    }
    let names = if head.verb == "CREATE" {
        &head.names[..head.names.len().min(1)]
    } else {
        &head.names[..]
    };
    Some(
        names
            .iter()
            .filter(|name| name.in_database(database, session))
            .map(|name| name.table.clone())
            .collect(),
    )
}

/// `DROP INDEX ix ON t` as the `ALTER TABLE t DROP INDEX ix` it is, for
/// the readers that know a table's statements in that form only. `None` for
/// any other statement.
pub(crate) fn index_drop_as_alter(statement: &str) -> Option<String> {
    let (index, table) = Tokens::of(statement).dropped_index()?;
    let quote = |name: &str| format!("`{}`", name.replace('`', "``"));
    let table = match &table.schema {
        Some(schema) => format!("{}.{}", quote(schema), quote(&table.table)),
        None => quote(&table.table),
    };
    Some(format!("ALTER TABLE {table} DROP INDEX {}", quote(&index)))
}

/// Logs a kind of schema statement that changes nothing mirrored and is
/// not one of those known to, once per process.
fn note_kind_not_read(verb: &str, object: &str) {
    const KNOWN: &[&str] = &[
        "TABLE",
        "TEMPORARY",
        "INDEX",
        "UNIQUE",
        "FULLTEXT",
        "SPATIAL",
        "VIEW",
        "TRIGGER",
        "FUNCTION",
        "PROCEDURE",
        "EVENT",
        "USER",
        "ROLE",
        "DATABASE",
        "SCHEMA",
        "SERVER",
        "TABLESPACE",
        "LOGFILE",
        "RESOURCE",
        "INSTANCE",
        "SEQUENCE",
        "PACKAGE",
        "DEFINER",
        "ALGORITHM",
        "SQL",
        "AGGREGATE",
    ];
    static SEEN: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let kind = format!("{verb} {object}");
    if !KNOWN.contains(&object) && SEEN.lock().is_ok_and(|mut seen| seen.insert(kind.clone())) {
        pintail_log::log_info!(
            "cdc schema statement of a kind not read, taken to change nothing mirrored: {kind}"
        );
    }
}

/// An `ALTER TABLE` this cannot read whole that has a `RENAME [TO | AS]`
/// clause, as a rename followed by a copy under the new name.
fn renamed_and_not_read(
    statement: &str,
    database: Database<'_>,
    session: &str,
) -> Option<ParsedDdl> {
    let head = Tokens::of(statement).head();
    if head.verb != "ALTER" {
        return None;
    }
    let (old, new) = (head.names.first()?, head.renamed_to.as_ref()?);
    let (ours, new_ours) = (
        old.in_database(database, session),
        new.in_database(database, session),
    );
    let actions = match (ours, new_ours) {
        (true, true) => copied_under_new_name(DdlAction::Alter {
            table: old.table.clone(),
            kind: AlterKind::RenameTable {
                new_name: new.table.clone(),
            },
        }),
        (true, false) => vec![DdlAction::Drop {
            table: old.table.clone(),
        }],
        // In from another database: a new table here.
        (false, true) => vec![DdlAction::Create {
            table: new.table.clone(),
            if_not_exists: false,
        }],
        (false, false) => Vec::new(),
    };
    Some(ParsedDdl {
        actions,
        // Either name in this database by its own qualifier.
        names_tracked_schema: old.schema.is_some() && ours || new.schema.is_some() && new_ours,
    })
}

/// A rename, then a copy of the table under its new name: for a statement
/// that renames a table and does more to it than this follows.
fn copied_under_new_name(action: DdlAction) -> Vec<DdlAction> {
    match action {
        DdlAction::Alter {
            table,
            kind: AlterKind::RenameTable { new_name },
        } => vec![
            DdlAction::Alter {
                table,
                kind: AlterKind::RenameTable {
                    new_name: new_name.clone(),
                },
            },
            DdlAction::Alter {
                table: new_name,
                kind: AlterKind::CopyAfterRename,
            },
        ],
        other => vec![other],
    }
}

/// Resolves a DDL object name against the tracked schema.
///
/// `None` means the name is qualified to a different schema and the action
/// must not exist: routing it by bare table name would apply another
/// schema's DDL to a tracked table of the same name.
fn table_in_schema(
    name: &ObjectName,
    database: Database<'_>,
    session: &str,
    parsed: &mut ParsedDdl,
) -> Result<Option<String>, CdcError> {
    let table = name
        .0
        .last()
        .and_then(|part| part.as_ident())
        .map(|identifier| identifier.value.clone())
        .ok_or_else(|| {
            CdcError::Ddl(format!(
                "DDL object name `{name}` is not a table identifier"
            ))
        })?;
    if name.0.len() > 1 {
        let schema = name.0[..name.0.len() - 1]
            .last()
            .and_then(|part| part.as_ident())
            .ok_or_else(|| {
                CdcError::Ddl(format!(
                    "DDL object name `{name}` has a schema qualifier that is not an identifier"
                ))
            })?;
        if !database.is(&schema.value) {
            return Ok(None);
        }
        parsed.names_tracked_schema = true;
    } else if !session.is_empty() && !database.is(session) {
        // Unqualified, in another database's session.
        return Ok(None);
    }
    Ok(Some(table))
}

#[cfg(test)]
mod table_default_tests {
    use super::{TableDefault, table_default_charset};

    #[test]
    #[allow(clippy::too_many_lines)]
    fn every_form_that_sets_a_default_is_read_wherever_it_stands() {
        let set = |charset: &str| TableDefault::Set(charset.to_owned());
        for (statement, expected) in [
            ("ALTER TABLE t DEFAULT CHARACTER SET latin1", set("latin1")),
            ("ALTER TABLE t CHARACTER SET = latin1", set("latin1")),
            ("ALTER TABLE t CHARSET=latin1", set("latin1")),
            ("ALTER TABLE t DEFAULT CHARSET latin1", set("latin1")),
            (
                "ALTER TABLE t ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                set("utf8mb4"),
            ),
            (
                "ALTER TABLE t ROW_FORMAT=DYNAMIC DEFAULT COLLATE=latin1_bin",
                set("latin1"),
            ),
            (
                "ALTER TABLE t COMMENT='a, b' COLLATE utf8mb4_bin",
                set("utf8mb4"),
            ),
            (
                "ALTER TABLE t ENGINE=InnoDB, DEFAULT CHARSET=latin1",
                set("latin1"),
            ),
            (
                "ALTER /* tool */ TABLE t ENGINE=InnoDB /* x */ CHARSET latin1",
                set("latin1"),
            ),
            (
                "ALTER TABLE t CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
                set("utf8mb4"),
            ),
            ("ALTER TABLE t CONVERT TO CHARSET latin1", set("latin1")),
            (
                "ALTER TABLE t ENGINE=InnoDB CHAR SET = utf8mb4",
                set("utf8mb4"),
            ),
            (
                "ALTER TABLE t ENGINE=InnoDB DEFAULT CHAR SET latin1",
                set("latin1"),
            ),
            (
                "ALTER TABLE t DATA DIRECTORY = '/d' INDEX DIRECTORY '/x' CHARSET=latin1",
                set("latin1"),
            ),
            (
                "ALTER TABLE t TABLESPACE ts STORAGE DISK, CHARSET latin1",
                set("latin1"),
            ),
            (
                "ALTER TABLE t ROW_FORMAT=DEFAULT CHARSET=latin1",
                set("latin1"),
            ),
            (
                "ALTER TABLE t COMMENT 'a' 'b, c' CHARSET latin1",
                set("latin1"),
            ),
            (
                "ALTER TABLE t COMMENT = _utf8mb4'x' DEFAULT CHARSET latin1",
                set("latin1"),
            ),
            ("ALTER TABLE t CONVERT TO CHAR SET latin1", set("latin1")),
            (
                "ALTER TABLE t CONVERT TO CHARSET utf8mb4 COLLATE = utf8mb4_bin",
                set("utf8mb4"),
            ),
            // The last one wins, as at the source.
            (
                "ALTER TABLE t CHARSET latin1 CHARSET utf8mb4",
                set("utf8mb4"),
            ),
            // Not set at all.
            ("ALTER TABLE t ENGINE=InnoDB", TableDefault::Unchanged),
            ("ALTER TABLE t ADD INDEX ix (c)", TableDefault::Unchanged),
            (
                "ALTER TABLE t MODIFY c VARCHAR(10) CHARACTER SET latin1",
                TableDefault::Unchanged,
            ),
            (
                "ALTER TABLE t ADD COLUMN c TEXT COLLATE latin1_bin",
                TableDefault::Unchanged,
            ),
            (
                "ALTER TABLE t ADD COLUMN c INT, ALGORITHM=INPLACE, LOCK=NONE",
                TableDefault::Unchanged,
            ),
            (
                "ALTER TABLE t PARTITION BY HASH(id) PARTITIONS 4",
                TableDefault::Unchanged,
            ),
            (
                "ALTER TABLE t TRUNCATE PARTITION p0",
                TableDefault::Unchanged,
            ),
            (
                "ALTER TABLE t ORDER BY a, b DESC, c",
                TableDefault::Unchanged,
            ),
            (
                "ALTER TABLE t ENGINE=InnoDB /*!80000 CHARSET latin1 */",
                TableDefault::Unknown,
            ),
            (
                "ALTER TABLE t CONVERT TO CHARACTER SET latin1 ENGINE=InnoDB",
                TableDefault::Unknown,
            ),
            // Words that are not read as options, or tokens that pair up
            // wrongly: what they hide may be a default.
            (
                "ALTER TABLE t ENGINE=InnoDB NEW_OPTION=1",
                TableDefault::Unknown,
            ),
            (
                "ALTER TABLE t ENGINE=InnoDB 'x' = latin1",
                TableDefault::Unknown,
            ),
            ("ALTER TABLE t ENGINE = = latin1", TableDefault::Unknown),
            (
                "ALTER TABLE t ENGINE=InnoDB PARTITION BY HASH(id)",
                TableDefault::Unknown,
            ),
            (
                "ALTER TABLE t ENGINE=InnoDB /*M! CHARSET latin1 */",
                TableDefault::Unknown,
            ),
            // Set, but not in a way that names the set.
            ("ALTER TABLE t CHARACTER SET DEFAULT", TableDefault::Unknown),
            (
                "ALTER TABLE t DEFAULT COLLATE = uca1400_ai_ci",
                TableDefault::Unknown,
            ),
            (
                "ALTER TABLE t CONVERT TO CHARACTER SET DEFAULT",
                TableDefault::Unknown,
            ),
        ] {
            assert_eq!(table_default_charset(statement), expected, "{statement}");
        }
    }
}

#[cfg(test)]
mod convert_charset_tests {
    use super::{AlterKind, DdlAction, parse_ddl};

    /// The statement that stopped schema tracking on a live deployment.
    #[test]
    fn whole_table_conversion_is_metadata_only() {
        let actions = parse_ddl(
            "ALTER TABLE `app_db`.`generated_feed` \
             CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci",
            "app_db",
        )
        .expect("a statement MySQL accepts must not fail schema tracking");
        assert_eq!(
            actions.actions,
            vec![DdlAction::Alter {
                table: "generated_feed".to_owned(),
                kind: AlterKind::IndexOnly,
            }],
        );
    }

    #[test]
    fn a_rebuild_or_table_option_changes_no_row() {
        for statement in [
            "ALTER TABLE ledger FORCE",
            "alter table ledger order by amount, id",
            "ALTER TABLE `app`.`ledger` ENGINE=InnoDB",
            "ALTER TABLE ledger ENGINE = InnoDB, ALGORITHM=INPLACE, LOCK=NONE",
            "ALTER TABLE ledger ROW_FORMAT=DYNAMIC KEY_BLOCK_SIZE=8",
            "ALTER TABLE ledger AUTO_INCREMENT = 1000;",
            "ALTER TABLE ledger COMMENT 'a, b', STATS_PERSISTENT=1",
            "ALTER TABLE ledger DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin",
            "ALTER TABLE `ledger`",
            "ALTER TABLE ledger ;",
        ] {
            assert_eq!(
                parse_ddl(statement, "app").expect(statement).actions,
                vec![DdlAction::Alter {
                    table: "ledger".to_owned(),
                    kind: AlterKind::IndexOnly,
                }],
                "{statement}"
            );
        }
        for statement in [
            "ALTER TABLE ledger FORCE, ADD COLUMN note INT",
            "ALTER TABLE ledger ADD PRIMARY KEY (id)",
            "ALTER TABLE ledger ENGINE=InnoDB, DROP COLUMN amount",
        ] {
            assert!(
                !super::rebuild_only_alter(statement),
                "{statement} changes more than options"
            );
        }
    }

    #[test]
    fn the_table_is_read_through_its_quoting_and_qualifier() {
        for statement in [
            "ALTER TABLE orders CONVERT TO CHARACTER SET utf8mb4",
            "ALTER TABLE `orders` CONVERT TO CHARACTER SET utf8mb4",
            "ALTER TABLE shop.orders CONVERT TO CHARACTER SET utf8mb4",
            "ALTER TABLE `shop`.`orders` CONVERT TO CHARSET utf8mb4",
            "alter table orders convert to character set utf8mb4",
        ] {
            let actions = parse_ddl(statement, "shop").expect(statement);
            assert_eq!(
                actions.actions,
                vec![DdlAction::Alter {
                    table: "orders".to_owned(),
                    kind: AlterKind::IndexOnly,
                }],
                "{statement}",
            );
        }
    }

    /// A conversion beside a column clause keeps the column change: the
    /// statement was classified by the conversion alone, so the column it
    /// added never reached the mirror.
    #[test]
    fn a_conversion_beside_a_column_clause_is_read_as_the_column_change() {
        for statement in [
            "ALTER TABLE orders ADD COLUMN c INT, CONVERT TO CHARACTER SET utf8mb4",
            "ALTER TABLE shop.orders CONVERT TO CHARSET utf8mb4 COLLATE utf8mb4_bin, ADD COLUMN c INT",
        ] {
            assert_eq!(
                parse_ddl(statement, "shop").expect(statement).actions,
                vec![DdlAction::Alter {
                    table: "orders".to_owned(),
                    kind: AlterKind::AddOrDropColumns {
                        added: vec!["c".to_owned()],
                        dropped: Vec::new(),
                    },
                }],
                "{statement}",
            );
        }
        // The column readers see the clauses beside the conversion, across
        // line breaks inside it and an escaped quote beside it.
        let statement = "ALTER TABLE orders ADD COLUMN c INT COMMENT 'it\\'s, new', \
                         CONVERT TO\n  CHARACTER SET utf8mb4";
        assert!(super::converts_charset(statement));
        let added = super::added_columns(statement).expect("the column clause is read");
        assert_eq!(added.len(), 1);
        // A tool's leading comment, or ONLINE, does not hide the conversion
        // or the column clause beside it.
        for statement in [
            "/* step 4 */ ALTER TABLE orders CONVERT TO CHARACTER SET utf8mb4, ADD COLUMN c INT",
            "alter online table orders ADD COLUMN c INT, CONVERT TO CHARACTER SET utf8mb4",
        ] {
            assert!(super::converts_charset(statement), "{statement}");
            assert_eq!(
                super::added_columns(statement).map(|added| added.len()),
                Some(1),
                "{statement}"
            );
        }
        // Text that is not an ALTER TABLE is never sliced as one.
        assert!(!super::converts_charset(
            "CREATE TABLE t (a TEXT) CONVERT TO CHARACTER SET utf8mb4"
        ));
        // Nor is a statement that only begins with the same letters.
        assert!(super::alter_table_parts("ALTER TABLESPACE ts ADD DATAFILE 'f.ibd'").is_none());
        assert!(super::alter_table_parts("ALTER TABLE`orders` ADD COLUMN c INT").is_some());
        // A conversion beside rebuild-only clauses is still metadata.
        assert_eq!(
            parse_ddl(
                "ALTER TABLE orders CONVERT TO CHARACTER SET utf8mb4, ALGORITHM=INPLACE",
                "shop",
            )
            .unwrap()
            .actions,
            vec![DdlAction::Alter {
                table: "orders".to_owned(),
                kind: AlterKind::IndexOnly,
            }],
        );
    }

    /// The prefix match must not swallow statements that merely mention the
    /// words, or a real column change would be classified as metadata.
    #[test]
    fn an_ordinary_alter_still_takes_the_parser() {
        let actions = parse_ddl(
            "ALTER TABLE orders ADD COLUMN coupon VARCHAR(24) NULL",
            "app",
        )
        .expect("ordinary DDL still parses");
        let actions = actions.actions;
        assert!(
            !actions.is_empty()
                && actions
                    != vec![DdlAction::Alter {
                        table: "orders".to_owned(),
                        kind: AlterKind::IndexOnly,
                    }],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{AlterKind, DdlAction, parse_ddl, parse_ddl_in};

    /// A replication thread reads what the source has run, however long. A
    /// stack overflow here would end the process again on every start.
    #[test]
    fn a_very_long_condition_in_a_schema_change_is_read_on_a_small_stack() {
        let list = (0..50_000)
            .map(|id| format!("a <> {id}"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!("ALTER TABLE parts ADD CONSTRAINT c CHECK ({list})");
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || assert!(parse_ddl(&sql, "app").is_ok()))
            .expect("thread")
            .join()
            .expect("read");
    }

    /// A source running `ANSI_QUOTES` writes identifiers in double quotes. The
    /// default lexer reads those as string literals, so this statement did
    /// not parse - and an unparseable DDL stopped its database replicating
    /// at that offset until an operator intervened.
    #[test]
    fn a_source_using_ansi_quotes_has_its_identifiers_read_as_identifiers() {
        let created = parse_ddl(
            "CREATE TABLE \"LedgerTemplate\" (\"id\" INT NOT NULL, \"name\" VARCHAR(64))",
            "app",
        )
        .expect("a double-quoted identifier parses");
        assert!(
            !created.actions.is_empty(),
            "the statement is understood, not merely tolerated",
        );
    }

    /// How the source carries a change out is not part of the change.
    #[test]
    fn a_change_beside_algorithm_or_lock_is_read_as_the_change() {
        for statement in [
            "ALTER TABLE events MODIFY note VARCHAR(2048) NULL, ALGORITHM = INPLACE, LOCK = NONE",
            "ALTER TABLE events\r\n    MODIFY note VARCHAR(2048) NULL,\r\n    ALGORITHM=INPLACE, LOCK=NONE",
            "ALTER TABLE events ALGORITHM = INSTANT, MODIFY note VARCHAR(2048)",
        ] {
            assert_eq!(
                parse_ddl(statement, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::ModifyColumns(vec!["note".to_owned()]),
                }],
                "{statement}"
            );
        }
        assert_eq!(
            parse_ddl(
                "ALTER TABLE events ADD COLUMN extra INT NULL, ALGORITHM = INSTANT",
                "app"
            )
            .unwrap()
            .actions,
            vec![DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::AddOrDropColumns {
                    added: vec!["extra".to_owned()],
                    dropped: Vec::new(),
                },
            }]
        );
    }

    /// An index clause beside a column clause leaves the statement its
    /// column clauses' kind.
    #[test]
    fn an_index_clause_beside_a_column_clause_is_read_as_the_column_change() {
        for statement in [
            "ALTER TABLE events ADD COLUMN extra INT NULL, ADD INDEX ix_extra (extra)",
            "ALTER TABLE `events` ADD COLUMN `extra` BIGINT NULL COMMENT 'ref' AFTER `note`, \
             ADD INDEX `ix_extra` (`extra`), ALGORITHM=INPLACE, LOCK=NONE",
            "ALTER TABLE events ADD FULLTEXT INDEX ft_extra (note), ADD COLUMN extra INT NULL",
        ] {
            assert_eq!(
                parse_ddl(statement, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::AddOrDropColumns {
                        added: vec!["extra".to_owned()],
                        dropped: Vec::new(),
                    },
                }],
                "{statement}"
            );
        }
        // A clause that can change what identifies a row, or what has to be
        // reconciled, keeps the statement mixed.
        for statement in [
            "ALTER TABLE events ADD COLUMN extra INT NULL, ADD UNIQUE KEY uq_extra (extra)",
            "ALTER TABLE events ADD COLUMN extra INT NULL, \
             ADD CONSTRAINT fk_extra FOREIGN KEY (extra) REFERENCES owners (id)",
            "ALTER TABLE events DROP COLUMN note, DROP INDEX ix_note",
        ] {
            assert_eq!(
                parse_ddl(statement, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::RequiresResnapshot,
                }],
                "{statement}"
            );
        }
        for statement in [
            "ALTER TABLE events RENAME INDEX ix_a TO ix_b",
            "ALTER TABLE events RENAME KEY ix_a TO ix_b, ALGORITHM=INPLACE",
            "ALTER TABLE events ALTER INDEX ix_a INVISIBLE",
        ] {
            assert_eq!(
                parse_ddl(statement, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::IndexOnly,
                }],
                "{statement}"
            );
        }
    }

    /// A comment or a line break in a statement's opening words does not
    /// hide the statement.
    #[test]
    fn a_tagged_or_wrapped_statement_is_still_read() {
        let added = vec![DdlAction::Alter {
            table: "events".to_owned(),
            kind: AlterKind::AddOrDropColumns {
                added: vec!["extra".to_owned()],
                dropped: Vec::new(),
            },
        }];
        for statement in [
            "/* step 4 */ ALTER TABLE events ADD COLUMN extra INT NULL",
            "alter /* tool */ table events add column extra int null",
            "ALTER\r\n  TABLE events ADD COLUMN extra INT NULL",
            "-- step 4\nALTER  TABLE events ADD COLUMN extra INT NULL",
            "# step 4\nALTER TABLE events ADD COLUMN extra INT NULL -- done",
            "ALTER IGNORE TABLE events ADD COLUMN extra INT NULL",
            "ALTER TABLE events /*!50700 ADD COLUMN extra INT NULL */",
        ] {
            assert_eq!(
                parse_ddl(statement, "app").unwrap().actions,
                added,
                "{statement}"
            );
        }
        // Comment marks inside a string or a name are the string or name.
        assert_eq!(
            super::readable_ddl("ALTER TABLE `a#b` COMMENT '/* kept */ -- kept'"),
            "ALTER TABLE `a#b` COMMENT '/* kept */ -- kept'"
        );
        assert_eq!(
            parse_ddl("/* gone */ DROP  TABLE events", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Drop {
                table: "events".to_owned()
            }]
        );
    }

    #[test]
    fn classifies_supported_mysql_schema_changes() {
        assert_eq!(
            parse_ddl(
                "ALTER TABLE `app`.`events` ADD COLUMN note TEXT NULL",
                "app"
            )
            .unwrap()
            .actions,
            vec![DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::AddOrDropColumns {
                    added: vec!["note".to_owned()],
                    dropped: Vec::new(),
                },
            }]
        );
        assert_eq!(
            parse_ddl("ALTER TABLE events DROP COLUMN note", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::AddOrDropColumns {
                    added: Vec::new(),
                    dropped: vec!["note".to_owned()],
                },
            }]
        );
        assert_eq!(
            parse_ddl("ALTER TABLE events RENAME COLUMN note TO memo", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::RenameColumns(vec![("note".to_owned(), "memo".to_owned())]),
            }]
        );
        // MODIFY and same-name CHANGE classify as in-place candidates; the
        // handler still quarantines unless the change is storage-compatible.
        assert_eq!(
            parse_ddl("ALTER TABLE events MODIFY COLUMN note BIGINT", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::ModifyColumns(vec!["note".to_owned()]),
            }]
        );
        assert_eq!(
            parse_ddl(
                "ALTER TABLE events CHANGE COLUMN note note VARCHAR(200)",
                "app"
            )
            .unwrap()
            .actions,
            vec![DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::ModifyColumns(vec!["note".to_owned()]),
            }]
        );
        for ddl in [
            "ALTER TABLE events ADD INDEX note_index(note)",
            "ALTER TABLE events DROP INDEX note_index",
            "ALTER TABLE events ADD UNIQUE KEY unique_note (note)",
        ] {
            assert_eq!(
                parse_ddl(ddl, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::IndexOnly,
                }],
                "{ddl}"
            );
        }
        for ddl in [
            "ALTER TABLE events CHANGE note memo TEXT, ADD COLUMN extra INT",
            "ALTER TABLE events ADD PRIMARY KEY (id)",
            "ALTER TABLE events MODIFY COLUMN note BIGINT, ADD COLUMN extra INT",
        ] {
            assert_eq!(
                parse_ddl(ddl, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::RequiresResnapshot,
                }]
            );
        }
    }

    /// A CHANGE that renames is a rename and a redeclaration, whether it
    /// restates the definition or changes it.
    #[test]
    fn a_renaming_change_is_a_rename_and_a_redeclaration() {
        for ddl in [
            "ALTER TABLE events CHANGE COLUMN note memo TEXT",
            "ALTER TABLE events CHANGE note memo TINYINT(1) NOT NULL DEFAULT '0'",
            "ALTER TABLE app.events CHANGE `note` `memo` TEXT",
            "ALTER TABLE events CHANGE note memo TEXT, MODIFY other INT, ALGORITHM=INPLACE",
            "ALTER TABLE events RENAME COLUMN note TO memo, MODIFY other INT",
        ] {
            assert_eq!(
                parse_ddl(ddl, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::RenameAndModifyColumns(vec![(
                        "note".to_owned(),
                        "memo".to_owned()
                    )]),
                }],
                "{ddl}"
            );
        }
    }

    #[test]
    fn extracts_create_drop_and_truncate_tables() {
        assert_eq!(
            parse_ddl("TRUNCATE TABLE app.events", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Truncate {
                table: "events".to_owned(),
            }]
        );
        assert_eq!(
            parse_ddl("DROP TABLE app.events, app.audit", "app")
                .unwrap()
                .actions,
            vec![
                DdlAction::Drop {
                    table: "events".to_owned(),
                },
                DdlAction::Drop {
                    table: "audit".to_owned(),
                },
            ]
        );
        assert_eq!(
            parse_ddl("CREATE TABLE app.created (id BIGINT PRIMARY KEY)", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Create {
                table: "created".to_owned(),
                if_not_exists: false,
            }]
        );
        assert!(
            parse_ddl("CREATE TEMPORARY TABLE scratch (id INT)", "app")
                .unwrap()
                .actions
                .is_empty()
        );
        assert!(parse_ddl("COMMIT", "app").unwrap().actions.is_empty());
        assert!(
            parse_ddl("CREATE USER example IDENTIFIED BY 'secret'", "app")
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(
            parse_ddl("RENAME TABLE events TO archived_events", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::RenameTable {
                    new_name: "archived_events".to_owned(),
                },
            }]
        );
        assert_eq!(
            parse_ddl("RENAME TABLE app.events TO archive.events", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Drop {
                table: "events".to_owned(),
            }]
        );
    }

    #[test]
    fn alter_table_rename_alone_is_a_table_rename() {
        for ddl in [
            "ALTER TABLE events RENAME TO archived_events",
            "ALTER TABLE events RENAME AS archived_events",
            "alter table `events` rename as `archived_events`",
            "ALTER TABLE app.events RENAME TO app.archived_events",
        ] {
            assert_eq!(
                parse_ddl(ddl, "app").unwrap().actions,
                vec![DdlAction::Alter {
                    table: "events".to_owned(),
                    kind: AlterKind::RenameTable {
                        new_name: "archived_events".to_owned(),
                    },
                }],
                "{ddl}"
            );
        }
        // Into another schema, the table leaves this one.
        assert_eq!(
            parse_ddl("ALTER TABLE events RENAME TO archive.events", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Drop {
                table: "events".to_owned(),
            }]
        );
        // Beside another change the rows do not stay as they are: the table
        // follows its new name and is copied there, whatever stands beside
        // the rename that this does not follow completely.
        let renamed_and_copied = vec![
            DdlAction::Alter {
                table: "events".to_owned(),
                kind: AlterKind::RenameTable {
                    new_name: "archived_events".to_owned(),
                },
            },
            DdlAction::Alter {
                table: "archived_events".to_owned(),
                kind: AlterKind::CopyAfterRename,
            },
        ];
        for ddl in [
            // Columns.
            "ALTER TABLE events RENAME AS archived_events, DROP note",
            "ALTER TABLE events ADD COLUMN x INT, RENAME TO archived_events",
            "ALTER TABLE events MODIFY note TEXT, RENAME TO archived_events",
            "ALTER TABLE events CHANGE note body TEXT, RENAME TO archived_events",
            // Keys that identify rows.
            "ALTER TABLE events ADD UNIQUE KEY u (note), RENAME TO archived_events",
            "ALTER TABLE events DROP PRIMARY KEY, RENAME TO archived_events",
            // Every text column's set.
            "ALTER TABLE events CONVERT TO CHARACTER SET utf8mb4, RENAME TO archived_events",
            "ALTER TABLE events RENAME TO archived_events, CONVERT TO CHARSET latin1",
            // Table options.
            "ALTER TABLE events DEFAULT CHARSET latin1, RENAME TO archived_events",
            "ALTER TABLE events ENGINE=InnoDB, RENAME TO archived_events",
            "ALTER TABLE events COMMENT 'x', RENAME TO archived_events",
        ] {
            assert_eq!(
                parse_ddl(ddl, "app").unwrap().actions,
                renamed_and_copied,
                "{ddl}"
            );
        }
        // How the source carries it out, or a plain index beside it, leave
        // the rows as they are.
        for ddl in [
            "ALTER TABLE events RENAME TO archived_events, ALGORITHM=INPLACE",
            "ALTER TABLE events RENAME TO archived_events, LOCK=NONE",
            "ALTER TABLE events ADD INDEX ix (note), RENAME TO archived_events",
        ] {
            assert_eq!(
                parse_ddl(ddl, "app").unwrap().actions,
                renamed_and_copied[..1],
                "{ddl}"
            );
        }
    }

    #[test]
    fn mariadb_text_and_other_databases() {
        // Text only MariaDB runs makes a table statement of it: not read.
        for ddl in [
            "CREATE /*M!100005 OR REPLACE */ TABLE events (id INT PRIMARY KEY)",
            "/*M!100000 DROP TABLE events */",
            "/*M!100000 TRUNCATE events */",
        ] {
            assert!(parse_ddl(ddl, "app").is_err(), "{ddl}");
        }
        // Not where the text is in a string, or names another database.
        assert!(parse_ddl("/*M!100000 DROP TABLE other.events */", "app").is_ok());
        assert_eq!(
            parse_ddl(
                "CREATE TABLE notes (c VARCHAR(9) DEFAULT '/*M! x */')",
                "app"
            )
            .unwrap()
            .actions,
            vec![DdlAction::Create {
                table: "notes".to_owned(),
                if_not_exists: false,
            }]
        );
        // Another database's statement, read or not, touches nothing here.
        for ddl in [
            "ALTER TABLE other.events FROB, RENAME TO other.archived",
            "ALTER TABLE other.events CONVERT TO CHARSET latin1, RENAME TO archived",
            "ALTER TABLE other.events FROB, RENAME TO archived",
            "CREATE TABLE other.events (id INT) FROB",
        ] {
            assert_eq!(
                parse_ddl_in(ddl, "app", "other").unwrap().actions,
                vec![],
                "{ddl}"
            );
        }
        // Unless it renames a table into this one: a name without a database
        // is the session's.
        for ddl in [
            "ALTER TABLE other.events CONVERT TO CHARSET latin1, RENAME TO archived",
            "ALTER TABLE other.events FROB, RENAME TO archived",
        ] {
            let actions = parse_ddl_in(ddl, "app", "app").unwrap().actions;
            assert!(
                actions.contains(&DdlAction::Create {
                    table: "archived".to_owned(),
                    if_not_exists: false,
                }),
                "{ddl}: {actions:?}"
            );
        }
    }

    #[test]
    fn statements_beside_the_table_statements_are_read_or_refused() {
        // MariaDB's CREATE OR REPLACE drops the table first.
        assert_eq!(
            parse_ddl("CREATE OR REPLACE TABLE events (id INT PRIMARY KEY)", "app")
                .unwrap()
                .actions,
            vec![
                DdlAction::Drop {
                    table: "events".to_owned()
                },
                DdlAction::Create {
                    table: "events".to_owned(),
                    if_not_exists: false,
                },
            ]
        );
        // A DROP of the mirrored database drops each of its tables.
        for ddl in ["DROP DATABASE app", "DROP SCHEMA IF EXISTS `app`"] {
            assert_eq!(
                parse_ddl(ddl, "app").unwrap().actions,
                vec![DdlAction::DropDatabase],
                "{ddl}"
            );
        }
        // Nothing mirrored changes: indexes, objects without rows, temporary
        // tables, another database, and kinds not known.
        for ddl in [
            "CREATE INDEX ix ON events (note)",
            "CREATE UNIQUE INDEX ix ON events(note)",
            "DROP INDEX ix ON other.events",
            "CREATE VIEW v AS SELECT 1",
            "CREATE OR REPLACE VIEW v AS SELECT 1",
            "CREATE ALGORITHM=UNDEFINED DEFINER=`app`@`%` SQL SECURITY DEFINER VIEW `v` AS select `events`.`id` AS `id` from `events`",
            "CREATE DEFINER=`app`@`%` TRIGGER t BEFORE INSERT ON events FOR EACH ROW SET @x = 1",
            "DROP TEMPORARY TABLE IF EXISTS scratch",
            "CREATE USER 'u'@'%'",
            "DROP DATABASE other",
            "DROP PROCEDURE p",
            "CREATE STUFF events (id INT)",
            "ALTER STUFF events",
        ] {
            assert_eq!(parse_ddl(ddl, "app").unwrap().actions, vec![], "{ddl}");
        }
        // A table statement not read: the tables it names are copied.
        for ddl in [
            "ALTER TABLE events FROB",
            "CREATE OR REPLACE TABLE x LIKE y COMPRESS",
        ] {
            assert!(parse_ddl(ddl, "app").is_err(), "{ddl}");
        }
    }

    /// Every statement kind on a table of this database and of another, in
    /// the spellings the servers accept and log: quoting, qualification,
    /// case, white space and comments between any two tokens, IF EXISTS,
    /// WAIT and NOWAIT, SET STATEMENT, and executable comments. Each form
    /// reads as its plain form does; none reads as nothing.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn every_spelling_of_every_kind_reads_as_its_plain_form() {
        // (template, MariaDB only). `{t}`, `{u}` are table names, `{ix}` an
        // index; words are separated by single spaces, to be varied.
        const KINDS: &[(&str, bool)] = &[
            ("TRUNCATE TABLE {t}", false),
            ("TRUNCATE {t}", false),
            ("DROP TABLE {t}", false),
            ("DROP TABLE IF EXISTS {t} , {u}", false),
            ("RENAME TABLE {t} TO {u}", false),
            ("RENAME TABLES {t} TO {u}", false),
            ("RENAME TABLE IF EXISTS {t} TO {u}", true),
            ("RENAME TABLE {t} WAIT 5 TO {u}", true),
            ("RENAME TABLE {t} NOWAIT TO {u}", true),
            ("ALTER TABLE {t} ADD COLUMN c INT", false),
            ("ALTER TABLE {t} DROP COLUMN c", false),
            ("ALTER TABLE {t} RENAME COLUMN c TO d", false),
            ("ALTER TABLE {t} RENAME TO {u}", false),
            ("ALTER TABLE {t} WAIT 5 RENAME TO {u}", true),
            ("ALTER TABLE {t} FORCE", false),
            ("ALTER TABLE {t} DISABLE KEYS", false),
            // One table of another database beside one named as the rest.
            ("DROP TABLE other.x , {t}", false),
            ("RENAME TABLE other.x TO {t}", false),
            ("ALTER TABLE {t} ENGINE = InnoDB", false),
            ("ALTER TABLE {t} ANALYZE PARTITION p0 , p1", false),
            ("ALTER TABLE {t} ADD INDEX ix ( c )", false),
            ("CREATE TABLE {t} ( id INT PRIMARY KEY )", false),
            ("DROP INDEX {ix} ON {t}", false),
        ];
        // Deterministic choices, so a failure names its form.
        let seed = std::cell::Cell::new(0x9e37_79b9_7f4a_7c15_u64);
        let next = |bound: usize| {
            let mut value = seed.get();
            value ^= value << 13;
            value ^= value >> 7;
            value ^= value << 17;
            seed.set(value);
            usize::try_from(value % bound as u64).unwrap_or(0)
        };
        let separators = [
            " ",
            "\n",
            "\t",
            "  ",
            " /* c */ ",
            "/* c */",
            "\r\n -- c\n",
            " # c\n",
        ];
        let mut forms = 0;
        let mut wrong = Vec::new();
        for (&(template, mariadb), session) in KINDS
            .iter()
            .flat_map(|kind| ["app", "other"].map(|session| (kind, session)))
        {
            for qualified in [None, Some("app"), Some("other")] {
                let plain = |name: &str| match qualified {
                    Some(schema) => format!("{schema}.{name}"),
                    None => name.to_owned(),
                };
                let plain_text = template
                    .replace("{t}", &plain("t"))
                    .replace("{u}", &plain("u"))
                    .replace("{ix}", "ix");
                let plain_read = parse_ddl_in(&plain_text, "app", session)
                    .unwrap_or_else(|error| panic!("{plain_text}: {error}"));
                let (expected, expected_tracked) =
                    (plain_read.actions, plain_read.names_tracked_schema);
                // Ours by its qualifier, or unqualified in our session.
                let ours = qualified.map_or(session, |schema| schema) == "app";
                assert_eq!(
                    !expected.is_empty(),
                    ours,
                    "{plain_text} in {session}: {expected:?}"
                );
                for variant in 0..64 {
                    let quote = ["", "`", "\""][next(3)];
                    let name = |name: &str| {
                        let quoted = |part: &str| format!("{quote}{part}{quote}");
                        match qualified {
                            Some(schema) => format!(
                                "{}{}{}",
                                quoted(schema),
                                [".", " . ", "/**/."][next(3)],
                                quoted(name)
                            ),
                            None => quoted(name),
                        }
                    };
                    let words = template.split(' ').map(|word| match word {
                        "{t}" => name("t"),
                        "{u}" => name("u"),
                        "{ix}" => format!("{quote}ix{quote}"),
                        word => match next(3) {
                            0 => word.to_ascii_lowercase(),
                            1 => word.to_owned(),
                            _ => word
                                .chars()
                                .enumerate()
                                .map(|(at, c)| {
                                    if at % 2 == 0 {
                                        c.to_ascii_lowercase()
                                    } else {
                                        c.to_ascii_uppercase()
                                    }
                                })
                                .collect(),
                        },
                    });
                    let mut text = String::new();
                    for (at, word) in words.enumerate() {
                        if at > 0 {
                            text.push_str(separators[next(separators.len())]);
                        }
                        text.push_str(&word);
                    }
                    let text = match variant % 4 {
                        1 => format!("/* tool */ {text}"),
                        2 if mariadb => format!("SET STATEMENT max_statement_time=60 FOR {text}"),
                        // A comment inside an executable one would end it.
                        3 if !mariadb && !text.contains("/*") => format!("/*!50000 {text} */"),
                        _ => text,
                    };
                    match parse_ddl_in(&text, "app", session) {
                        Ok(parsed)
                            if parsed.actions == expected
                                && parsed.names_tracked_schema == expected_tracked => {}
                        Ok(parsed) => wrong.push(format!(
                            "{text:?} in {session} reads as {:?} ({}), {plain_text:?} as \
                             {expected:?} ({expected_tracked})",
                            parsed.actions, parsed.names_tracked_schema
                        )),
                        Err(error) => {
                            wrong.push(format!("{text:?} not read ({error}); {plain_text:?} is"));
                        }
                    }
                    forms += 1;
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} of {forms} forms:\n{}",
            wrong.len(),
            wrong
                .iter()
                .take(25)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(forms > 7_000, "{forms} forms");
    }

    /// Names are cut from a statement by the tokenizer alone: nothing here
    /// splits raw text at a dot or trims quotes off a name.
    #[test]
    fn no_name_is_cut_from_raw_text() {
        let source = include_str!("ddl.rs");
        // Up to the first test module: test helpers stand between the code.
        let (code, _) = source
            .split_once("#[cfg(test)]\nmod ")
            .unwrap_or((source, ""));
        for pattern in [
            concat!("rsplit_once", "('.')"),
            concat!("trim_matches", "('`')"),
        ] {
            assert!(!code.contains(pattern), "ddl.rs cuts names with {pattern}");
        }
        let lib = include_str!("lib.rs");
        assert!(!lib.contains(concat!("trim_matches", "('`')")));
    }

    #[test]
    fn an_index_drop_reads_as_the_alter_it_is() {
        assert_eq!(
            super::index_drop_as_alter("DROP INDEX `u``x` ON app.t ALGORITHM=INPLACE").as_deref(),
            Some("ALTER TABLE `app`.`t` DROP INDEX `u``x`")
        );
        assert_eq!(super::index_drop_as_alter("DROP TABLE t"), None);
    }

    /// Statements as the servers log them, spelt every way they accept.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn every_spelling_the_servers_log_is_read() {
        let table = |name: &str| name.to_owned();
        let truncate = |name: &str| DdlAction::Truncate { table: table(name) };
        let drop = |name: &str| DdlAction::Drop { table: table(name) };
        let create = |name: &str| DdlAction::Create {
            table: table(name),
            if_not_exists: false,
        };
        let index_only = |name: &str| DdlAction::Alter {
            table: table(name),
            kind: AlterKind::IndexOnly,
        };
        for (statement, session, expected) in [
            // Kinds that change no row, whatever their text holds.
            (
                "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select truncate(`orders`.`price`,2) AS `p` from `orders`",
                "app",
                vec![],
            ),
            (
                "CREATE DEFINER=`root`@`%` TRIGGER tr BEFORE INSERT ON orders FOR EACH ROW SET NEW.total = TRUNCATE(NEW.total, 2)",
                "app",
                vec![],
            ),
            (
                "CREATE DEFINER=`root`@`localhost` PROCEDURE `p`() BEGIN DROP TABLE IF EXISTS tmp_x; TRUNCATE TABLE report; END",
                "app",
                vec![],
            ),
            (
                "CREATE DEFINER=`root`@`%` EVENT e ON SCHEDULE EVERY 1 DAY DO TRUNCATE TABLE report",
                "app",
                vec![],
            ),
            (
                "GRANT CREATE, DROP, LOCK TABLES ON app.* TO 'u'@'%'",
                "app",
                vec![],
            ),
            ("DROP VIEW IF EXISTS v", "app", vec![]),
            // Every form of RENAME the servers accept.
            (
                "RENAME TABLES staging.report TO app.report",
                "app",
                vec![create("report")],
            ),
            (
                "RENAME TABLE staging.report WAIT 5 TO app.report",
                "app",
                vec![create("report")],
            ),
            (
                "RENAME TABLE IF EXISTS t NOWAIT TO t2",
                "app",
                vec![DdlAction::Alter {
                    table: table("t"),
                    kind: AlterKind::RenameTable {
                        new_name: table("t2"),
                    },
                }],
            ),
            ("TRUNCATE`orders`", "app", vec![truncate("orders")]),
            ("TRUNCATE\norders", "app", vec![truncate("orders")]),
            ("TRUNCATE\ttable `orders`", "app", vec![truncate("orders")]),
            (
                "truncate table\r\n  orders;",
                "app",
                vec![truncate("orders")],
            ),
            ("DROP DATABASE`app`", "", vec![DdlAction::DropDatabase]),
            (
                "drop database if exists APP",
                "other",
                vec![DdlAction::DropDatabase],
            ),
            // A neighbour with a hyphen in its name is not this database.
            ("DROP DATABASE `app-staging`", "app", vec![]),
            ("DROP DATABASE IF EXISTS `app_old`", "app", vec![]),
            // The second of a list in this database, the first not.
            ("DROP TABLE other.a, app.b", "other", vec![drop("b")]),
            ("DROP TABLE other.a, b", "app", vec![drop("b")]),
            ("DROP TABLE other.a, b", "other", vec![]),
            // Renamed in from another database: a new table here.
            (
                "RENAME TABLE app.report TO archive.report, staging.report TO app.report",
                "app",
                vec![drop("report"), create("report")],
            ),
            ("RENAME TABLE staging.t TO t", "app", vec![create("t")]),
            (
                "ALTER TABLE other.t RENAME TO app.t",
                "other",
                vec![create("t")],
            ),
            ("ALTER TABLE staging.t RENAME app.t", "", vec![create("t")]),
            // Run in another database's session, unqualified.
            ("TRUNCATE TABLE t", "other", vec![]),
            ("ALTER TABLE t ADD COLUMN c INT", "other", vec![]),
            (
                "ALTER TABLE t PARTITION BY HASH(id) PARTITIONS 2",
                "other",
                vec![],
            ),
            // MariaDB's form for running a statement with variables set.
            (
                "SET STATEMENT max_statement_time=60 FOR TRUNCATE TABLE t",
                "app",
                vec![truncate("t")],
            ),
            // An index that may be a table's key is judged by the probe.
            ("DROP INDEX `ux` ON `t`", "app", vec![index_only("t")]),
            (
                "DROP INDEX ux ON t ALGORITHM=INPLACE LOCK=NONE",
                "app",
                vec![index_only("t")],
            ),
            ("DROP INDEX ux ON t", "other", vec![]),
            // Partition upkeep moves no row.
            (
                "ALTER TABLE t ANALYZE PARTITION p0, p1",
                "app",
                vec![index_only("t")],
            ),
            (
                "ALTER TABLE t REORGANIZE PARTITION p0 INTO (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN MAXVALUE)",
                "app",
                vec![index_only("t")],
            ),
            (
                "ALTER TABLE t COALESCE PARTITION 2",
                "app",
                vec![index_only("t")],
            ),
            (
                "ALTER TABLE t ADD PARTITION (PARTITION p9 VALUES LESS THAN (90))",
                "app",
                vec![index_only("t")],
            ),
            (
                "ALTER TABLE t OPTIMIZE PARTITION p0",
                "app",
                vec![index_only("t")],
            ),
            (
                "ALTER TABLE t REBUILD PARTITION p0",
                "app",
                vec![index_only("t")],
            ),
            (
                "ALTER TABLE t CHECK PARTITION ALL",
                "app",
                vec![index_only("t")],
            ),
            (
                "ALTER TABLE t REPAIR PARTITION p0",
                "app",
                vec![index_only("t")],
            ),
            // A temporary table changes nothing mirrored.
            (
                "DROP /*!40005 TEMPORARY */ TABLE IF EXISTS `t`",
                "app",
                vec![],
            ),
            ("CREATE TEMPORARY TABLE t (id INT)", "app", vec![]),
        ] {
            assert_eq!(
                parse_ddl_in(statement, "app", session)
                    .unwrap_or_else(|error| panic!("{statement}: {error}"))
                    .actions,
                expected,
                "{statement} in {session:?}"
            );
        }
        // Not understood, and it may name a table here: the tables it names
        // are copied.
        for statement in [
            "ALTER OFFLINE TABLE t FROB",
            "DROP TABLE a /*M!100000 , b */",
            "CREATE /*M!100005 OR REPLACE */ TABLE t (id INT)",
            "ALTER TABLE other.events EXCHANGE PARTITION p0 WITH TABLE app.old",
        ] {
            assert!(
                parse_ddl_in(statement, "app", "app").is_err(),
                "{statement}"
            );
        }
        // Not read, its tables are the ones its head names: both sides of an
        // exchange, and of a CREATE only the table it makes.
        assert_eq!(
            super::tables_named(
                "ALTER TABLE other.events EXCHANGE PARTITION p0 WITH TABLE app.old",
                "app",
                "app"
            ),
            Some(vec![table("old")])
        );
        assert_eq!(
            super::tables_named(
                "CREATE /*M!100005 OR REPLACE */ TABLE lines (id INT, order_id INT, \
                 FOREIGN KEY (order_id) REFERENCES orders (id))",
                "app",
                "app"
            ),
            Some(vec![table("lines")])
        );
        assert_eq!(
            super::tables_named("CREATE VIEW v AS SELECT 1", "app", "app"),
            None
        );
        // Partition statements that move rows: the table is copied, whether
        // the statement is read or not.
        for statement in [
            "ALTER TABLE t DROP PARTITION p0",
            "ALTER TABLE t TRUNCATE PARTITION p0",
            "ALTER TABLE t EXCHANGE PARTITION p0 WITH TABLE u",
            "ALTER TABLE t DISCARD PARTITION p0 TABLESPACE",
            "ALTER TABLE t IMPORT PARTITION p0 TABLESPACE",
        ] {
            let copied = parse_ddl_in(statement, "app", "app").map_or(true, |parsed| {
                parsed.actions
                    == vec![DdlAction::Alter {
                        table: table("t"),
                        kind: AlterKind::RequiresResnapshot,
                    }]
            });
            assert!(copied, "{statement}");
        }
        // How long to wait for a lock changes nothing: a rename alone.
        assert_eq!(
            parse_ddl_in("ALTER TABLE t WAIT 5 RENAME TO u", "app", "app")
                .unwrap()
                .actions,
            parse_ddl_in("ALTER TABLE t RENAME TO u", "app", "app")
                .unwrap()
                .actions
        );
        assert_eq!(
            parse_ddl_in("/*!40000 ALTER TABLE `t` DISABLE KEYS */", "app", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Alter {
                table: table("t"),
                kind: AlterKind::IndexOnly,
            }]
        );
        // Read, and the modifier dropped.
        assert_eq!(
            parse_ddl_in("ALTER OFFLINE TABLE t ADD COLUMN c INT", "app", "app")
                .unwrap()
                .actions,
            vec![DdlAction::Alter {
                table: table("t"),
                kind: AlterKind::AddOrDropColumns {
                    added: vec![table("c")],
                    dropped: vec![],
                },
            }]
        );
    }

    #[test]
    fn foreign_schema_ddl_produces_no_actions() {
        // Both directions of the mistake this exists to prevent: a DROP that
        // would orphan the tracked table of the same name, and a CREATE that
        // would reach auto-include, miss the tracked probe, and wedge the
        // stream on a permanent error.
        for ddl in [
            "DROP TABLE other_db.events",
            "CREATE TABLE other_db.events (id INT PRIMARY KEY)",
            "TRUNCATE TABLE other_db.events",
            "ALTER TABLE other_db.events ADD COLUMN note TEXT NULL",
            "ALTER TABLE `other_db`.`events` CONVERT TO CHARACTER SET utf8mb4",
        ] {
            let parsed = parse_ddl(ddl, "app").expect(ddl);
            assert!(parsed.actions.is_empty(), "{ddl}");
            assert!(!parsed.names_tracked_schema, "{ddl}");
        }
        // A mixed DROP keeps only the tracked half.
        let parsed = parse_ddl("DROP TABLE app.events, other_db.events", "app").unwrap();
        assert_eq!(
            parsed.actions,
            vec![DdlAction::Drop {
                table: "events".to_owned(),
            }]
        );
        assert!(parsed.names_tracked_schema);
    }

    #[test]
    fn an_explicit_tracked_qualifier_is_reported() {
        // The caller's session-schema gate needs this to accept
        // `DROP TABLE app.t` issued from a session sitting elsewhere.
        assert!(
            parse_ddl("DROP TABLE app.events", "app")
                .unwrap()
                .names_tracked_schema
        );
        assert!(
            !parse_ddl("DROP TABLE events", "app")
                .unwrap()
                .names_tracked_schema
        );
    }
}

#[cfg(test)]
mod migration_family_tests {
    use super::{AlterKind, DdlAction, parse_ddl};

    /// One statement per migration family an operator actually runs.
    ///
    /// Classification is the gate's first hurdle and the one with the worst
    /// failure mode: a statement the parser cannot read comes back as a hard
    /// error, and the database stops replicating at that offset. Reaching
    /// `ModifyColumns` is all that is asked here - whether the change can then
    /// be adopted in place is the compatibility check's decision, not the
    /// parser's.
    #[test]
    fn every_type_change_reaches_the_compatibility_check() {
        for statement in [
            // Integer width and signedness.
            "ALTER TABLE t MODIFY v BIGINT",
            "ALTER TABLE t MODIFY COLUMN v SMALLINT",
            "ALTER TABLE t MODIFY v INT UNSIGNED",
            // Numeric representation, precision and scale.
            "ALTER TABLE t MODIFY v DECIMAL(14,4)",
            "ALTER TABLE t MODIFY v DOUBLE",
            "ALTER TABLE t MODIFY v FLOAT",
            // String capacity and string/numeric conversion.
            "ALTER TABLE t MODIFY v VARCHAR(8)",
            "ALTER TABLE t MODIFY v LONGTEXT",
            "ALTER TABLE t MODIFY v INT",
            // Text and binary.
            "ALTER TABLE t MODIFY v BLOB",
            "ALTER TABLE t MODIFY v VARBINARY(32)",
            // Temporal flavour and fractional precision.
            "ALTER TABLE t MODIFY v TIMESTAMP NULL",
            "ALTER TABLE t MODIFY v DATETIME(6)",
            "ALTER TABLE t MODIFY v DATE",
            // Labelled types.
            "ALTER TABLE t MODIFY v ENUM('alpha','gamma')",
            "ALTER TABLE t MODIFY v SET('c','b','a')",
            // Per-column character set and collation.
            "ALTER TABLE t MODIFY v VARCHAR(32) CHARACTER SET utf8mb4",
            "ALTER TABLE t MODIFY v VARCHAR(32) COLLATE utf8mb4_bin",
            // Nullability and defaults carried on the same statement.
            "ALTER TABLE t MODIFY v INT NOT NULL",
            "ALTER TABLE t MODIFY v INT NOT NULL DEFAULT 0",
            // A rename that also changes the type, spelled as CHANGE.
            "ALTER TABLE t CHANGE COLUMN v v BIGINT NOT NULL",
        ] {
            let parsed = parse_ddl(statement, "app")
                .unwrap_or_else(|error| panic!("{statement} must classify, not error: {error}"));
            assert!(
                matches!(
                    parsed.actions.as_slice(),
                    [DdlAction::Alter {
                        kind: AlterKind::ModifyColumns(_),
                        ..
                    }]
                ),
                "{statement} classified as {:?}",
                parsed.actions,
            );
        }
    }

    /// A generated column's expression is changed with the same statement
    /// shape, and it is the family whose values move furthest: the source
    /// recomputes every row and emits no row event for any of them.
    #[test]
    fn a_generated_expression_change_classifies_or_resnapshots() {
        for statement in [
            "ALTER TABLE t MODIFY g INT GENERATED ALWAYS AS (base * 100) STORED",
            "ALTER TABLE t MODIFY g INT GENERATED ALWAYS AS (base + 1000) VIRTUAL",
        ] {
            let parsed = parse_ddl(statement, "app")
                .unwrap_or_else(|error| panic!("{statement} must classify, not error: {error}"));
            // Either reading is safe: ModifyColumns hands it to the
            // compatibility check, which refuses a changed expression, and
            // RequiresResnapshot goes straight to the same resync.
            assert!(
                matches!(
                    parsed.actions.as_slice(),
                    [DdlAction::Alter {
                        kind: AlterKind::ModifyColumns(_) | AlterKind::RequiresResnapshot,
                        ..
                    }]
                ),
                "{statement} classified as {:?}",
                parsed.actions,
            );
        }
    }

    /// Several changes in one statement: the classification has to cover all
    /// of them or the strictest reading wins.
    #[test]
    fn a_combined_alter_is_read_as_a_whole() {
        let parsed = parse_ddl(
            "ALTER TABLE t MODIFY a BIGINT, MODIFY b VARCHAR(8), ADD COLUMN c INT NULL",
            "app",
        )
        .expect("a statement MySQL accepts must not fail schema tracking");
        // Mixed operations are not all modifies, so the whole statement takes
        // the conservative route rather than adopting half of it.
        assert!(
            matches!(
                parsed.actions.as_slice(),
                [DdlAction::Alter {
                    kind: AlterKind::RequiresResnapshot,
                    ..
                }]
            ),
            "classified as {:?}",
            parsed.actions,
        );
    }

    /// Only a value computed on read is one a source may leave out of its
    /// row images; a stored one and a plain column are always there.
    #[test]
    fn tells_a_virtual_generated_column_from_a_stored_one() {
        use crate::ddl::added_columns;
        let added = added_columns(
            "ALTER TABLE events ADD COLUMN a INT GENERATED ALWAYS AS (CHAR_LENGTH(name)) VIRTUAL, \
             ADD COLUMN b INT AS (id + 1), ADD COLUMN c INT AS (id + 1) STORED, \
             ADD COLUMN d INT NULL",
        )
        .expect("added columns");
        assert_eq!(
            added
                .iter()
                .map(|column| (column.name.as_str(), column.virtual_generated))
                .collect::<Vec<_>>(),
            vec![("a", true), ("b", true), ("c", false), ("d", false)]
        );
    }

    #[test]
    fn reads_added_columns_from_the_statement() {
        use crate::ddl::{AddedPosition, added_columns};
        let added = added_columns(
            "ALTER TABLE events ADD COLUMN a INT NULL AFTER id, ADD b DECIMAL(10,2) NOT NULL \
             DEFAULT 1 FIRST, ADD COLUMN c BIGINT UNSIGNED COMMENT 'x'",
        )
        .expect("added columns");
        assert_eq!(
            added
                .iter()
                .map(|column| (
                    column.name.as_str(),
                    column.plain_nullable,
                    column.position.clone()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("a", true, AddedPosition::After("id".to_owned())),
                ("b", false, AddedPosition::First),
                ("c", true, AddedPosition::Last),
            ]
        );
    }
}
