//! What a schema statement is and which tables it names, read from its
//! tokens.
//!
//! Every question the stream asks of a statement's opening (is it a table
//! statement, which tables does it name, does it belong to another
//! database) is answered here, from one reading of the text. Reading it by prefix
//! and by splitting at characters missed a statement each time it was spelt
//! another way the servers accept: a name quoted right after its verb, a
//! line break or a tab between words, a modifier between ALTER and TABLE,
//! text inside an executable comment.

use pintail_types::TableNames;

/// One token of a statement. White space and comments are dropped; the text
/// of `/*! ... */` and `/*M! ... */`, which the servers run, is read as if
/// the comment were not there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Token {
    /// A bare word as written: a keyword or an unquoted name.
    Word(String),
    /// A quoted identifier's content, in backticks or double quotes.
    Quoted(String),
    /// A string literal.
    Text,
    /// Any other character.
    Mark(char),
}

impl Token {
    /// Whether this is the bare word `keyword`, in any case.
    pub(crate) fn is(&self, keyword: &str) -> bool {
        matches!(self, Self::Word(word) if word.eq_ignore_ascii_case(keyword))
    }

    /// The identifier this token is, quoted or not.
    fn identifier(&self) -> Option<&str> {
        match self {
            Self::Word(word) | Self::Quoted(word) => Some(word),
            Self::Text | Self::Mark(_) => None,
        }
    }
}

/// A statement's tokens, each with the byte offset it starts at.
pub(crate) struct Tokens {
    pub(crate) tokens: Vec<(Token, usize)>,
    /// Whether text only MariaDB runs (`/*M! ... */`) was read.
    pub(crate) mariadb_text: bool,
}

impl Tokens {
    pub(crate) fn of(statement: &str) -> Self {
        let mut tokens = Vec::new();
        let mut mariadb_text = false;
        let bytes = statement.as_bytes();
        let mut at = 0;
        // Inside a comment whose text is read: its `*/` ends it.
        let mut kept_comment = false;
        while at < bytes.len() {
            let byte = bytes[at];
            match byte {
                _ if byte.is_ascii_whitespace() => at += 1,
                b'*' if kept_comment && bytes.get(at + 1) == Some(&b'/') => {
                    kept_comment = false;
                    at += 2;
                }
                b'/' if bytes.get(at + 1) == Some(&b'*') => {
                    let mariadb =
                        bytes.get(at + 2) == Some(&b'M') && bytes.get(at + 3) == Some(&b'!');
                    if bytes.get(at + 2) == Some(&b'!') || mariadb {
                        at += if mariadb { 4 } else { 3 };
                        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                            at += 1;
                        }
                        kept_comment = true;
                        mariadb_text |= mariadb;
                    } else {
                        at = find(bytes, at + 2, b"*/").map_or(bytes.len(), |end| end + 2);
                    }
                }
                b'#' => at = find(bytes, at, b"\n").map_or(bytes.len(), |end| end + 1),
                b'-' if bytes.get(at + 1) == Some(&b'-')
                    && bytes.get(at + 2).is_none_or(u8::is_ascii_whitespace) =>
                {
                    at = find(bytes, at, b"\n").map_or(bytes.len(), |end| end + 1);
                }
                b'`' | b'"' | b'\'' => {
                    let (content, end) = quoted(statement, at);
                    tokens.push((
                        if byte == b'\'' {
                            Token::Text
                        } else {
                            Token::Quoted(content)
                        },
                        at,
                    ));
                    at = end;
                }
                _ if word_byte(byte) => {
                    let start = at;
                    while bytes.get(at).is_some_and(|&next| word_byte(next)) {
                        at += 1;
                    }
                    tokens.push((Token::Word(statement[start..at].to_owned()), start));
                }
                _ => {
                    let character = statement[at..].chars().next().unwrap_or(' ');
                    tokens.push((Token::Mark(character), at));
                    at += character.len_utf8();
                }
            }
        }
        Self {
            tokens,
            mariadb_text,
        }
    }

    fn token(&self, index: usize) -> Option<&Token> {
        self.tokens.get(index).map(|(token, _)| token)
    }

    /// The statement after MariaDB's `SET STATEMENT ... FOR`, which runs it
    /// with some variables set for its length and is logged with them.
    pub(crate) fn after_set_statement<'a>(&self, statement: &'a str) -> Option<&'a str> {
        if !(self.token(0)?.is("SET") && self.token(1)?.is("STATEMENT")) {
            return None;
        }
        let mut depth = 0_i32;
        for (token, at) in &self.tokens[2..] {
            match token {
                Token::Mark('(') => depth += 1,
                Token::Mark(')') => depth -= 1,
                _ if depth == 0 && token.is("FOR") => {
                    return Some(&statement[at + "FOR".len()..]);
                }
                _ => {}
            }
        }
        None
    }

    /// What the statement is: its verb, and the object after the verb's
    /// modifiers.
    pub(crate) fn head(&self) -> Head {
        let verb = self
            .token(0)
            .and_then(|token| match token {
                Token::Word(word) => Some(word.to_ascii_uppercase()),
                _ => None,
            })
            .unwrap_or_default();
        let mut index = 1;
        let mut temporary = false;
        while let Some(token) = self.token(index) {
            if token.is("TEMPORARY") {
                temporary = true;
            } else if token.is("DEFINER") || token.is("ALGORITHM") {
                // `DEFINER = user@host`, `ALGORITHM = MERGE`: a view's,
                // trigger's or routine's.
                index = self.past_assignment(index + 1);
                continue;
            } else if token.is("SQL")
                && self
                    .token(index + 1)
                    .is_some_and(|next| next.is("SECURITY"))
            {
                index += 3;
                continue;
            } else if ![
                "OR",
                "REPLACE",
                "ONLINE",
                "OFFLINE",
                "IGNORE",
                "AGGREGATE",
                "UNIQUE",
                "FULLTEXT",
                "SPATIAL",
            ]
            .iter()
            .any(|modifier| token.is(modifier))
            {
                break;
            }
            index += 1;
        }
        let object = match self.token(index) {
            Some(Token::Word(word)) if verb != "TRUNCATE" || word.eq_ignore_ascii_case("TABLE") => {
                index += 1;
                word.to_ascii_uppercase()
            }
            // `TRUNCATE` may name its table straight away.
            _ if verb == "TRUNCATE" => "TABLE".to_owned(),
            _ => String::new(),
        };
        let mut head = Head {
            verb,
            object,
            temporary,
            names: Vec::new(),
            if_not_exists: self.token(index).is_some_and(|token| token.is("IF"))
                && self.token(index + 1).is_some_and(|token| token.is("NOT")),
            renamed_to: None,
        };
        if head.on_tables() {
            let (names, renamed_to) = self.table_names(&head, index);
            head.names = names;
            head.renamed_to = renamed_to;
        } else if head.object == "DATABASE" || head.object == "SCHEMA" {
            head.names = self
                .name_at(self.past_if_exists(index))
                .map(|(name, _)| {
                    vec![Name {
                        schema: None,
                        table: name.table,
                    }]
                })
                .unwrap_or_default();
        } else if head.object == "INDEX" && head.verb == "DROP" {
            // `DROP INDEX ix ON t`
            let at = self.past_if_exists(index);
            if let Some((_, after)) = self.name_at(at)
                && self.token(after).is_some_and(|token| token.is("ON"))
                && let Some((table, _)) = self.name_at(after + 1)
            {
                head.names.push(table);
            }
        }
        head
    }

    /// For `ALTER [ONLINE | OFFLINE | IGNORE] TABLE [IF EXISTS] name`, the
    /// name and the index of the token after it.
    fn altered(&self) -> Option<(Name, usize)> {
        if !self.token(0)?.is("ALTER") {
            return None;
        }
        let mut index = 1;
        while self
            .token(index)
            .is_some_and(|token| ["ONLINE", "OFFLINE", "IGNORE"].iter().any(|m| token.is(m)))
        {
            index += 1;
        }
        if !self.token(index)?.is("TABLE") {
            return None;
        }
        self.name_at(self.past_if_exists(index + 1))
    }

    fn text_from<'a>(&self, statement: &'a str, index: usize) -> &'a str {
        self.tokens
            .get(index)
            .map_or("", |(_, at)| statement.get(*at..).unwrap_or(""))
    }

    /// For `ALTER [ONLINE | OFFLINE | IGNORE] TABLE [IF EXISTS] name
    /// [WAIT n | NOWAIT] clauses`, the name and the text of the clauses.
    pub(crate) fn alter_parts<'a>(&self, statement: &'a str) -> Option<(Name, &'a str)> {
        let (name, after) = self.altered()?;
        Some((name, self.text_from(statement, self.past_wait(after))))
    }

    /// An ALTER with MariaDB's `WAIT n` or `NOWAIT` after its table, as the
    /// same ALTER without it: how long to wait for a lock changes nothing.
    /// `None` for any other statement.
    pub(crate) fn alter_without_wait(&self, statement: &str) -> Option<String> {
        let (name, after) = self.altered()?;
        let clauses_at = self.past_wait(after);
        if clauses_at == after {
            return None;
        }
        let quote = |part: &str| format!("`{}`", part.replace('`', "``"));
        let table = match &name.schema {
            Some(schema) => format!("{}.{}", quote(schema), quote(&name.table)),
            None => quote(&name.table),
        };
        Some(format!(
            "ALTER TABLE {table} {}",
            self.text_from(statement, clauses_at)
        ))
    }

    /// Whether `table` is one of the statement's names, quoted or not:
    /// for a statement of a kind whose tables have no place.
    pub(crate) fn mentions(&self, database: Database<'_>, table: &str) -> bool {
        self.tokens.iter().any(|(token, _)| {
            token
                .identifier()
                .is_some_and(|name| database.same(name, table))
        })
    }

    /// For `DROP INDEX ix ON t`, the index and the table.
    pub(crate) fn dropped_index(&self) -> Option<(String, Name)> {
        if !(self.token(0)?.is("DROP") && self.token(1)?.is("INDEX")) {
            return None;
        }
        let (index, after) = self.name_at(self.past_if_exists(2))?;
        if !self.token(after)?.is("ON") {
            return None;
        }
        let (table, _) = self.name_at(after + 1)?;
        Some((index.table, table))
    }

    /// Past `= value` at `index`, where the value is a word, a quoted name,
    /// `user@host` or `CURRENT_USER[()]`.
    fn past_assignment(&self, mut index: usize) -> usize {
        if self.token(index) != Some(&Token::Mark('=')) {
            return index;
        }
        index += 1;
        if self
            .token(index)
            .is_some_and(|token| token.identifier().is_some() || *token == Token::Text)
        {
            index += 1;
        }
        if self.token(index) == Some(&Token::Mark('@')) {
            index += 2;
        }
        if self.token(index) == Some(&Token::Mark('('))
            && self.token(index + 1) == Some(&Token::Mark(')'))
        {
            index += 2;
        }
        index
    }

    /// Past MariaDB's `WAIT n` or `NOWAIT` after a name.
    fn past_wait(&self, index: usize) -> usize {
        match self.token(index) {
            Some(token) if token.is("NOWAIT") => index + 1,
            Some(token) if token.is("WAIT") => index + 2,
            _ => index,
        }
    }

    fn past_if_exists(&self, mut index: usize) -> usize {
        if self.token(index).is_some_and(|token| token.is("IF")) {
            index += 1;
            if self.token(index).is_some_and(|token| token.is("NOT")) {
                index += 1;
            }
            if self.token(index).is_some_and(|token| token.is("EXISTS")) {
                index += 1;
            }
        }
        index
    }

    /// The name at `index`, qualified or not, and the index after it.
    fn name_at(&self, index: usize) -> Option<(Name, usize)> {
        let first = self.token(index)?.identifier()?.to_owned();
        if self.token(index + 1) == Some(&Token::Mark('.'))
            && let Some(table) = self.token(index + 2).and_then(Token::identifier)
        {
            return Some((
                Name {
                    schema: Some(first),
                    table: table.to_owned(),
                },
                index + 3,
            ));
        }
        Some((
            Name {
                schema: None,
                table: first,
            },
            index + 1,
        ))
    }

    /// The tables a table statement names: its first, the rest of a list
    /// (DROP, TRUNCATE, RENAME), both sides of each rename, and the new name
    /// an ALTER renames its table to.
    fn table_names(&self, head: &Head, index: usize) -> (Vec<Name>, Option<Name>) {
        let mut names = Vec::new();
        let mut renamed_to = None;
        let Some((first, mut at)) = self.name_at(self.past_if_exists(index)) else {
            return (names, renamed_to);
        };
        names.push(first);
        match head.verb.as_str() {
            "DROP" | "TRUNCATE" => {
                while self.token(at) == Some(&Token::Mark(',')) {
                    let Some((name, next)) = self.name_at(at + 1) else {
                        break;
                    };
                    names.push(name);
                    at = next;
                }
            }
            // `RENAME TABLE[S] [IF EXISTS] a [WAIT n | NOWAIT] TO b, ...`:
            // the names in pairs, old then new.
            "RENAME" => loop {
                at = self.past_wait(at);
                if !self.token(at).is_some_and(|token| token.is("TO")) {
                    break;
                }
                let Some((name, next)) = self.name_at(at + 1) else {
                    break;
                };
                names.push(name);
                at = next;
                if self.token(at) != Some(&Token::Mark(',')) {
                    break;
                }
                let Some((name, next)) = self.name_at(self.past_if_exists(at + 1)) else {
                    break;
                };
                names.push(name);
                at = next;
            },
            "ALTER" => {
                let mut depth = 0_i32;
                while let Some(token) = self.token(at) {
                    match token {
                        Token::Mark('(') => depth += 1,
                        Token::Mark(')') => depth -= 1,
                        _ if depth == 0 && token.is("RENAME") => {
                            let mut next = at + 1;
                            if self.token(next).is_some_and(|token| {
                                ["COLUMN", "INDEX", "KEY"].iter().any(|kind| token.is(kind))
                            }) {
                                at += 1;
                                continue;
                            }
                            if self
                                .token(next)
                                .is_some_and(|token| token.is("TO") || token.is("AS"))
                            {
                                next += 1;
                            }
                            if let Some((name, after)) = self.name_at(next) {
                                renamed_to = Some(name.clone());
                                names.push(name);
                                at = after;
                                continue;
                            }
                        }
                        // A partition exchanged with a table, or one made a
                        // table or a table made one (MariaDB): that table is
                        // named too.
                        _ if depth == 0
                            && (token.is("WITH") || token.is("TO") || token.is("CONVERT"))
                            && self.token(at + 1).is_some_and(|next| next.is("TABLE")) =>
                        {
                            if let Some((name, after)) = self.name_at(at + 2) {
                                names.push(name);
                                at = after;
                                continue;
                            }
                        }
                        _ => {}
                    }
                    at += 1;
                }
            }
            _ => {}
        }
        (names, renamed_to)
    }

    /// Whether a statement of a kind not known may change a table's rows or
    /// shape: it holds TRUNCATE, or TABLE or TABLES after ALTER, DROP, RENAME
    /// or CREATE - but not a temporary table's. A known kind is judged by its
    /// kind alone (see [`Head::changes_no_rows`]).
    pub(crate) fn may_change_tables(&self) -> bool {
        let mut verb_seen = false;
        let mut previous: Option<&Token> = None;
        for (token, _) in &self.tokens {
            if token.is("TRUNCATE") {
                return true;
            }
            if ["ALTER", "DROP", "RENAME", "CREATE"]
                .iter()
                .any(|verb| token.is(verb))
            {
                verb_seen = true;
            } else if verb_seen
                && (token.is("TABLE") || token.is("TABLES"))
                && !previous.is_some_and(|previous| previous.is("TEMPORARY"))
            {
                return true;
            }
            previous = Some(token);
        }
        false
    }
}

/// A statement's verb, object and the tables it names.
#[derive(Debug, Default)]
pub(crate) struct Head {
    /// The first word, upper-cased.
    pub(crate) verb: String,
    /// The object after the verb's modifiers, upper-cased: `TABLE`,
    /// `TABLES`, `INDEX`, `DATABASE`, ... A TRUNCATE's is always `TABLE`.
    pub(crate) object: String,
    pub(crate) temporary: bool,
    /// Whether it says so of the name it makes.
    pub(crate) if_not_exists: bool,
    /// For a table statement the tables it names; for a database statement
    /// the database; for `DROP INDEX` the table it is on.
    pub(crate) names: Vec<Name>,
    /// The name an ALTER renames its table to.
    pub(crate) renamed_to: Option<Name>,
}

/// Kinds of object whose CREATE, ALTER or DROP changes no row of a table,
/// whatever its text holds: a view's or a routine's body runs later, and
/// what it does then is logged by itself.
const KINDS_WITHOUT_ROWS: &[&str] = &[
    "VIEW",
    "TRIGGER",
    "PROCEDURE",
    "FUNCTION",
    "EVENT",
    "USER",
    "ROLE",
    "SERVER",
    "TABLESPACE",
    "LOGFILE",
    "RESOURCE",
    "INSTANCE",
    "SEQUENCE",
    "PACKAGE",
    "INDEX",
    "DATABASE",
    "SCHEMA",
];

impl Head {
    /// Whether the statement is of a kind known to change no table's rows:
    /// CREATE, ALTER or DROP of a view, trigger, routine, event, user and
    /// the like, a GRANT or a REVOKE.
    pub(crate) fn changes_no_rows(&self) -> bool {
        matches!(self.verb.as_str(), "GRANT" | "REVOKE")
            || matches!(self.verb.as_str(), "CREATE" | "ALTER" | "DROP")
                && KINDS_WITHOUT_ROWS.contains(&self.object.as_str())
    }

    /// Whether this is CREATE, ALTER, DROP or RENAME of a table (TABLE or
    /// TABLES), or a TRUNCATE.
    pub(crate) fn on_tables(&self) -> bool {
        matches!(
            self.verb.as_str(),
            "CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE"
        ) && matches!(self.object.as_str(), "TABLE" | "TABLES")
    }

    /// Whether every table the statement names is of another database than
    /// `database`, a name without one being of `session`'s. A statement that
    /// names none belongs to no other.
    pub(crate) fn of_another_database(&self, database: Database<'_>, session: &str) -> bool {
        !self.names.is_empty()
            && self
                .names
                .iter()
                .all(|name| !name.in_database(database, session))
    }
}

/// The mirrored database, and how its server tells names apart.
///
/// With `lower_case_table_names=0`, `App` and `app` are two databases, and a
/// name is the mirrored one's only as it is written. With 1 or 2 they are one,
/// and a statement or a DSN may spell it either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Database<'a> {
    name: &'a str,
    names: TableNames,
}

impl<'a> Database<'a> {
    pub(crate) const fn new(name: &'a str, names: TableNames) -> Self {
        Self { name, names }
    }

    /// Whether `name` is this database.
    pub(crate) fn is(self, name: &str) -> bool {
        self.same(name, self.name)
    }

    /// Whether two names of its tables are of one table: the setting is the
    /// same for both.
    pub(crate) fn same(self, one: &str, other: &str) -> bool {
        self.names.same(one, other)
    }

    /// Whether its server tells two names apart that differ only in case.
    pub(crate) const fn tells_case_apart(self) -> bool {
        self.names.tells_case_apart()
    }
}

/// On a server that does not tell case apart.
#[cfg(test)]
impl<'a> From<&'a str> for Database<'a> {
    fn from(name: &'a str) -> Self {
        Self::new(name, TableNames::default())
    }
}

/// A table's name as a statement writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Name {
    pub(crate) schema: Option<String>,
    pub(crate) table: String,
}

impl Name {
    /// Whether this names a table of `database`. Without a database of its
    /// own the name is of the session's, and an unknown session's (empty) is
    /// taken to be `database`.
    pub(crate) fn in_database(&self, database: Database<'_>, session: &str) -> bool {
        match self.schema.as_deref() {
            Some(schema) => database.is(schema),
            None => session.is_empty() || database.is(session),
        }
    }
}

fn word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// The content of the quoted token at `start`, with doubled quotes and (but
/// in backticks) backslash escapes read, and the offset after it.
fn quoted(statement: &str, start: usize) -> (String, usize) {
    let bytes = statement.as_bytes();
    let quote = bytes[start];
    let mut content = Vec::new();
    let mut at = start + 1;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'\\' && quote != b'`' {
            content.extend(bytes.get(at + 1));
            at += 2;
        } else if byte == quote {
            if bytes.get(at + 1) == Some(&quote) {
                content.push(quote);
                at += 2;
            } else {
                return (String::from_utf8_lossy(&content).into_owned(), at + 1);
            }
        } else {
            content.push(byte);
            at += 1;
        }
    }
    (String::from_utf8_lossy(&content).into_owned(), bytes.len())
}

#[cfg(test)]
mod tests {
    use super::{Name, Tokens};

    fn names(statement: &str) -> Vec<(Option<String>, String)> {
        Tokens::of(statement)
            .head()
            .names
            .into_iter()
            .map(|Name { schema, table }| (schema, table))
            .collect()
    }

    fn of(schema: Option<&str>, table: &str) -> (Option<String>, String) {
        (schema.map(str::to_owned), table.to_owned())
    }

    #[test]
    fn reads_the_head_however_it_is_spelt() {
        for (statement, verb, object) in [
            ("TRUNCATE`orders`", "TRUNCATE", "TABLE"),
            ("TRUNCATE\norders", "TRUNCATE", "TABLE"),
            ("truncate\ttable orders", "TRUNCATE", "TABLE"),
            ("ALTER OFFLINE TABLE t ADD c INT", "ALTER", "TABLE"),
            (
                "alter /* tool */ online ignore table t FORCE",
                "ALTER",
                "TABLE",
            ),
            ("/*!40000 ALTER TABLE `t` DISABLE KEYS */", "ALTER", "TABLE"),
            (
                "DROP /*!40005 TEMPORARY */ TABLE IF EXISTS t",
                "DROP",
                "TABLE",
            ),
            ("/*M!100000 DROP TABLES t */", "DROP", "TABLES"),
            (
                "CREATE /*M!100005 OR REPLACE */ TABLE t (id INT)",
                "CREATE",
                "TABLE",
            ),
            ("DROP DATABASE`app`", "DROP", "DATABASE"),
            (
                "CREATE DEFINER=`root`@`%` TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.v = 1",
                "CREATE",
                "TRIGGER",
            ),
            (
                "CREATE ALGORITHM=UNDEFINED DEFINER=`app`@`%` SQL SECURITY DEFINER VIEW v AS SELECT 1",
                "CREATE",
                "VIEW",
            ),
            (
                "CREATE DEFINER=CURRENT_USER() PROCEDURE p() BEGIN TRUNCATE TABLE t; END",
                "CREATE",
                "PROCEDURE",
            ),
            ("CREATE UNIQUE INDEX ux ON t (v)", "CREATE", "INDEX"),
            ("RENAME TABLES a TO b", "RENAME", "TABLES"),
            ("-- note\nDROP INDEX ix ON t", "DROP", "INDEX"),
        ] {
            let head = Tokens::of(statement).head();
            assert_eq!(
                (head.verb.as_str(), head.object.as_str()),
                (verb, object),
                "{statement}"
            );
        }
        assert!(
            Tokens::of("DROP /*!40005 TEMPORARY */ TABLE t")
                .head()
                .temporary
        );
        assert!(Tokens::of("/*M!100000 DROP TABLES t */").mariadb_text);
    }

    #[test]
    fn reads_every_table_a_statement_names() {
        assert_eq!(names("TRUNCATE`orders`"), [of(None, "orders")]);
        assert_eq!(
            names("DROP TABLES IF EXISTS other.a, `app`.`b`,c"),
            [of(Some("other"), "a"), of(Some("app"), "b"), of(None, "c")]
        );
        assert_eq!(
            names("RENAME TABLE app.report TO archive.report, staging.report TO app.report"),
            [
                of(Some("app"), "report"),
                of(Some("archive"), "report"),
                of(Some("staging"), "report"),
                of(Some("app"), "report"),
            ]
        );
        assert_eq!(
            names("ALTER TABLE other.t ADD c INT, RENAME COLUMN a TO b, RENAME TO app.t"),
            [of(Some("other"), "t"), of(Some("app"), "t")]
        );
        assert_eq!(
            names("DROP DATABASE `app-staging`"),
            [of(None, "app-staging")]
        );
        assert_eq!(
            names(
                "ALTER TABLE other.events EXCHANGE PARTITION p0 WITH TABLE app.old WITHOUT VALIDATION"
            ),
            [of(Some("other"), "events"), of(Some("app"), "old")]
        );
        assert_eq!(
            names("ALTER TABLE other.events CONVERT PARTITION p0 TO TABLE app.old"),
            [of(Some("other"), "events"), of(Some("app"), "old")]
        );
        assert_eq!(
            names("RENAME TABLES IF EXISTS a WAIT 5 TO b, IF EXISTS c NOWAIT TO d"),
            [of(None, "a"), of(None, "b"), of(None, "c"), of(None, "d")]
        );
        assert_eq!(
            names("DROP INDEX `ux` ON app.t ALGORITHM=INPLACE"),
            [of(Some("app"), "t")]
        );
    }

    #[test]
    fn a_name_in_other_letters_is_another_database_only_where_case_counts() {
        use super::{Database, TableNames};
        let statement = Tokens::of("DROP TABLE App.a, `APP`.b").head();
        let (told_apart, one) = (
            Database::new("app", TableNames::new(true)),
            Database::new("app", TableNames::default()),
        );
        assert!(statement.of_another_database(told_apart, "app"));
        assert!(!statement.of_another_database(one, "other"));
        let unqualified = Tokens::of("TRUNCATE t").head();
        assert!(unqualified.of_another_database(told_apart, "App"));
        assert!(!unqualified.of_another_database(told_apart, "app"));
        assert!(!unqualified.of_another_database(one, "App"));
        // A log that does not say whose the session was.
        assert!(!unqualified.of_another_database(told_apart, ""));
    }

    #[test]
    fn a_statement_is_of_another_database_only_when_every_name_is() {
        let other = |statement: &str, session: &str| {
            Tokens::of(statement)
                .head()
                .of_another_database("app".into(), session)
        };
        assert!(other("DROP TABLE other.a, other.b", "app"));
        assert!(!other("DROP TABLE other.a, app.b", "app"));
        assert!(!other("DROP TABLE other.a, b", "app"));
        assert!(other("DROP TABLE other.a, b", "other"));
        assert!(!other("TRUNCATE t", ""));
        assert!(other("TRUNCATE t", "other"));
        assert!(!other("RENAME TABLE other.t TO app.t", "other"));
    }

    #[test]
    fn statements_that_may_change_a_table() {
        for statement in [
            "TRUNCATE`t`",
            "ALTER OFFLINE TABLE t ADD c INT",
            "CREATE TRIGGER tr AFTER INSERT ON a FOR EACH ROW BEGIN TRUNCATE TABLE b; END",
            "/*M!100000 DROP TABLES t */",
        ] {
            assert!(Tokens::of(statement).may_change_tables(), "{statement}");
        }
        for statement in [
            "CREATE INDEX ix ON t (v)",
            "DROP /*!40005 TEMPORARY */ TABLE IF EXISTS t",
            "CREATE VIEW v AS SELECT 'TABLE' FROM t",
            "GRANT SELECT ON app.t TO 'reader'@'%'",
        ] {
            assert!(!Tokens::of(statement).may_change_tables(), "{statement}");
        }
    }

    #[test]
    fn reads_past_set_statement() {
        let statement =
            "SET STATEMENT max_statement_time=60, sql_mode=(SELECT 'x') FOR TRUNCATE TABLE t";
        assert_eq!(
            Tokens::of(statement)
                .after_set_statement(statement)
                .map(str::trim),
            Some("TRUNCATE TABLE t")
        );
        assert_eq!(
            Tokens::of("SET NAMES utf8mb4").after_set_statement("SET NAMES utf8mb4"),
            None
        );
    }
}
