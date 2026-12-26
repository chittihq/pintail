//! `MySQL`-dialect SQL frontend for Pintail.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod depth;
pub use depth::{join_all, read_source_statement};
mod binder;
mod bound;
mod hints;
pub mod json_field;
mod text_charset;
pub use text_charset::{
    session_binary_literals, session_character_set, session_client_character_set,
    session_collation_named, set_session_binary_literals, set_session_character_set,
    set_session_client_character_set, set_session_collation_named,
};
mod call_forms;
mod interval;
mod join_groups;
#[cfg(test)]
mod preparse_bounds;
pub use interval::CompoundUnit;
mod spatial;
pub use spatial::{GeometryKind, SpatialFunction};
mod metadata;
mod mode;
pub use mode::{DEFAULT_SQL_MODE, ParseMode, session_parse_mode, with_parse_mode};
pub mod planning;
mod prepared;
pub use prepared::{
    PreparedCommand, PreparedSource, may_be_prepared_command, parse_prepared_command,
};
mod request;
mod reserved;
pub use request::first_statement;

use std::fmt;
use std::ops::ControlFlow;

use sqlparser::dialect::{Dialect, MySqlDialect};
use sqlparser::parser::{Parser, ParserError};

mod admission;
pub use admission::{
    has_bounded_admission_shape, has_bounded_planning_shape, has_bounded_table_less_shape,
};

mod repeatable;
pub use repeatable::is_repeatable_statement;

mod system_variables;
pub use system_variables::{SystemVariables, with_system_variables};

mod user_variables;
pub use user_variables::{
    UserVariableWrites, UserVariables, may_select_into_variables, select_variable_targets,
    user_variable_assignments, user_variable_expression_sql, user_variable_writes,
    with_user_variable_writes, with_user_variables,
};

pub use bound::set_session_database_name;
pub use sqlparser::ast::Statement;

pub use binder::{
    BindError, Binder, CALENDAR_COPY_CHECK, calendar_comparison_text, with_source_indexes,
};
pub use bound::{
    AggregateFunction, BinaryOp, BoundAggregate, BoundColumn, BoundExpr, BoundExprKind,
    BoundFrameBound, BoundFrameOffset, BoundFrom, BoundJoin, BoundJoinKind, BoundJsonTable,
    BoundLimit, BoundOrderKey, BoundProjection, BoundQuery, BoundRecursive, BoundSetOpKind,
    BoundTable, BoundWindow, BoundWindowFrame, BoundWindowOrderKey,
    DEFAULT_DIV_PRECISION_INCREMENT, DEFAULT_TEXT_COLLATION, DatePart, IntervalUnit,
    JSON_TEXT_COLLATION, JsonTableColumn, JsonTableFallback, JsonTableType, MembershipError,
    MembershipLookup, OrderValueKind, OuterSetKind, OuterSetQuery, OuterSetRelation,
    PreparedMembership, ROW_MEMBERS_RELATION, SUPPORTED_TEXT_COLLATIONS, ScalarFunction, UnaryOp,
    WindowFunction, aggregate_column_collations, comparison_collation, session_default_collation,
    session_div_precision_increment, session_select_limit, session_timestamp_zone,
    set_session_default_collation, set_session_div_precision_increment, set_session_select_limit,
    set_session_timestamp_zone,
};
pub use hints::max_execution_time_hint;
pub use metadata::{
    ColumnFacts, ForeignKeyFacts, IndexFacts, MetadataError, MetadataField, MetadataResult,
    SourceFacts, execute_metadata, metadata_relations,
};

/// An error produced while parsing a SQL request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The SQL lexer or parser rejected the input.
    InvalidSql(ParserError),
    /// The input contained no statement.
    Empty,
    /// A single-statement API received more than one statement.
    MultipleStatements {
        /// Number of statements in the input.
        count: usize,
    },
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSql(error) => error.fmt(formatter),
            Self::Empty => formatter.write_str("SQL input contains no statement"),
            Self::MultipleStatements { count } => {
                write!(formatter, "expected one SQL statement, found {count}")
            }
        }
    }
}

impl std::error::Error for ParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSql(error) => Some(error),
            Self::Empty | Self::MultipleStatements { .. } => None,
        }
    }
}

impl From<ParserError> for ParseError {
    fn from(error: ParserError) -> Self {
        Self::InvalidSql(error)
    }
}

/// The executable part of a block-comment body, excluding its version prefix.
/// The compatibility grammar targets `MySQL` 8.4.0. A sixth version digit is
/// consumed only when whitespace follows it; otherwise the prefix has five.
#[must_use]
pub fn executable_comment_body(comment: &[u8]) -> Option<&[u8]> {
    let body = comment.strip_prefix(b"!")?;
    let prefix = if body
        .get(..5)
        .is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
    {
        if body
            .get(..6)
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
            && body
                .get(6)
                .is_some_and(|byte| matches!(byte, b' ' | b'\t'..=b'\r'))
        {
            6
        } else {
            5
        }
    } else {
        0
    };
    let version = body[..prefix]
        .iter()
        .fold(0_u32, |number, byte| number * 10 + u32::from(byte - b'0'));
    (version <= 80_400).then_some(&body[prefix..])
}

/// The text's tokens. Each takes many times the room of its text, so they
/// are counted as they are made.
fn counted_tokens(
    tokenizer: &mut sqlparser::tokenizer::Tokenizer<'_>,
) -> Result<Vec<sqlparser::tokenizer::TokenWithSpan>, sqlparser::tokenizer::TokenizerError> {
    let mut tokens = Vec::new();
    tokenizer.tokenize_with_location_into_buf_with_mapper(&mut tokens, |token| {
        planning::check();
        token
    })?;
    Ok(tokens)
}

/// The SQL escape alphabet does not include the bell or form-feed escapes.
/// Recover affected literals from undecoded tokens so literal control bytes and
/// escaped backslashes remain distinguishable; identifiers keep normal decoding.
fn tokenize_mysql_strings(
    sql: &str,
    dialect: &PintailDialect,
) -> Result<Vec<sqlparser::tokenizer::TokenWithSpan>, ParserError> {
    use sqlparser::tokenizer::{Token, Tokenizer};
    let mut tokens = counted_tokens(&mut Tokenizer::new(dialect, sql))?;
    if dialect.1.no_backslash_escapes || !(sql.contains("\\a") || sql.contains("\\f")) {
        return Ok(tokens);
    }
    let raw = counted_tokens(&mut Tokenizer::new(dialect, sql).with_unescape(false))?;
    for (token, raw) in tokens.iter_mut().zip(raw) {
        let (target, text, quote) = match (&mut token.token, raw.token) {
            (Token::SingleQuotedString(target), Token::SingleQuotedString(text))
            | (Token::NationalStringLiteral(target), Token::NationalStringLiteral(text)) => {
                (target, text, '\'')
            }
            (Token::DoubleQuotedString(target), Token::DoubleQuotedString(text)) => {
                (target, text, '"')
            }
            _ => continue,
        };
        let mut decoded = String::with_capacity(text.len());
        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            if character == '\\' {
                if let Some(escaped) = characters.next() {
                    let value = match escaped {
                        '0' => '\0',
                        'b' => '\u{8}',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'Z' => '\u{1a}',
                        '%' | '_' => {
                            decoded.push('\\');
                            escaped
                        }
                        other => other,
                    };
                    decoded.push(value);
                }
            } else {
                decoded.push(character);
                if character == quote && characters.peek() == Some(&quote) {
                    characters.next();
                }
            }
        }
        *target = decoded;
    }
    Ok(tokens)
}

fn tokenize_mysql(
    sql: &str,
    dialect: &PintailDialect,
) -> Result<Vec<sqlparser::tokenizer::TokenWithSpan>, ParserError> {
    use sqlparser::tokenizer::{Token, Whitespace};
    let mut expanded = tokenize_mysql_strings(sql, dialect)?;
    let runs = |token: &sqlparser::tokenizer::TokenWithSpan| {
        matches!(&token.token, Token::Whitespace(Whitespace::MultiLineComment(comment))
            if executable_comment_body(comment.as_bytes()).is_some())
    };
    // Written again only where a comment is part of the statement.
    let tokens = if expanded.iter().any(runs) {
        let room = expanded.len();
        std::mem::replace(&mut expanded, Vec::with_capacity(room))
    } else {
        Vec::new()
    };
    for token in tokens {
        let Token::Whitespace(Whitespace::MultiLineComment(comment)) = &token.token else {
            expanded.push(token);
            continue;
        };
        let Some(body) = executable_comment_body(comment.as_bytes()) else {
            expanded.push(token);
            continue;
        };
        let prefix = u64::try_from(comment.len() - body.len() + 2).unwrap_or(u64::MAX);
        let body = std::str::from_utf8(body).expect("a comment prefix is ASCII");
        let inner = tokenize_mysql_strings(body, dialect)?;
        for mut inner in inner {
            for location in [&mut inner.span.start, &mut inner.span.end] {
                if location.line == 1 {
                    location.column += token.span.start.column + prefix - 1;
                }
                location.line += token.span.start.line - 1;
            }
            expanded.push(inner);
        }
    }
    // A less-than immediately followed by a user variable is two tokens.
    for index in 0..expanded.len().saturating_sub(1) {
        if expanded[index].token != Token::ArrowAt {
            continue;
        }
        let end = expanded[index].span.end;
        let next = &mut expanded[index + 1];
        if next.span.start == end
            && let Token::Word(word) = &mut next.token
            && word.quote_style.is_none()
        {
            word.value.insert(0, '@');
            word.keyword = sqlparser::keywords::Keyword::NoKeyword;
            next.span.start.column -= 1;
            expanded[index].token = Token::Lt;
            expanded[index].span.end.column -= 1;
        }
    }
    quote_qualified_names(&mut expanded)?;
    Ok(expanded)
}

/// Parse every semicolon-delimited statement using `MySQL` lexical and grammar
/// rules.
///
/// An empty input is valid here and returns an empty vector. Call
/// [`parse_statement`] when the request protocol requires exactly one
/// statement.
///
/// # Errors
///
/// Returns [`ParseError::InvalidSql`] when tokenization or parsing fails.
pub fn parse_statements(sql: &str) -> Result<Vec<Statement>, ParseError> {
    let dialect = PintailDialect(MySqlDialect {}, session_parse_mode());
    let mut tokens = tokenize_mysql(sql, &dialect)?;
    // `||` and `&&` are other spellings of OR and AND.
    for token in &mut tokens {
        use sqlparser::tokenizer::Token;
        if token.token == Token::StringConcat && !dialect.1.pipes_as_concat {
            token.token = Token::make_keyword("OR");
        } else if token.token == Token::Overlap {
            token.token = Token::make_keyword("AND");
        }
    }
    // The passes below read the tokens before the grammar does, so the
    // grammar's own depth limit has not been applied yet.
    refuse_deep_nesting(&tokens)?;
    let levels = depth::levels(&tokens)?;
    combine_prefixed_strings(&mut tokens, dialect.1);
    read_bit_literals(&mut tokens);
    interval::rewrite(&mut tokens);
    call_forms::rewrite(&mut tokens)?;
    join_groups::rewrite(&mut tokens);
    unquote_qualified_names(&mut tokens);
    // The parser grows its own stack, and drops what it had read of a
    // statement that turns out not to parse on ours.
    let mut statements = depth::with_stack_for(levels, || {
        let _attempts = Attempts::allow(tokens.len());
        let parsed = Parser::new(&dialect)
            .with_tokens_with_locations(tokens)
            .parse_statements();
        Attempts::within()?;
        parsed.map_err(ParseError::from)
    })?;
    // sqlparser's MySQL dialect parses the right side of DIV with a full
    // `parse_expr`, swallowing every lower-precedence continuation
    // (`a DIV b AND c` becomes `a DIV (b AND c)`). Rebalance those nodes to
    // MySQL's grammar, where DIV binds at multiplicative precedence.
    for statement in &mut statements {
        let flow: ControlFlow<()> = sqlparser::ast::visit_expressions_mut(statement, |expr| {
            rebalance_integer_divide(expr);
            ControlFlow::Continue(())
        });
        debug_assert!(flow.is_continue());
        // After the repair, which takes a chain on the right for one that
        // DIV swallowed. The grammar and its walks grow their stack on the
        // heap; what comes after this does not.
        depth::balance(statement);
    }
    depth::measure(statements).map_err(ParseError::from)
}

/// Parentheses nested deeper than this are refused before any token is
/// respelled. The grammar refuses nesting far shallower than this, so no
/// statement it reads is turned away here; the bound exists because the
/// passes that respell tokens run before the grammar and do work in
/// proportion to the nesting they meet.
pub(crate) const MAX_PAREN_DEPTH: usize = 256;

/// The error the grammar gives for nesting past its limit, for a statement
/// nested past [`MAX_PAREN_DEPTH`].
fn refuse_deep_nesting(tokens: &[sqlparser::tokenizer::TokenWithSpan]) -> Result<(), ParserError> {
    use sqlparser::tokenizer::Token;
    let mut depth = 0_usize;
    for token in tokens {
        match token.token {
            Token::LParen => {
                depth += 1;
                if depth > MAX_PAREN_DEPTH {
                    return Err(ParserError::RecursionLimitExceeded);
                }
            }
            Token::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

thread_local! {
    /// Tokens looked at by the passes that respell a statement before it
    /// is parsed, on this thread. Tests read it to hold those passes to
    /// work in proportion to the statement.
    static PREPARSE_WORK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Records `tokens` more tokens looked at by a respelling pass.
pub(crate) fn count_preparse_work(tokens: usize) {
    PREPARSE_WORK.set(
        PREPARSE_WORK
            .get()
            .saturating_add(u64::try_from(tokens).unwrap_or(u64::MAX)),
    );
}

/// The work recorded since the last call, which it resets.
#[cfg(test)]
pub(crate) fn take_preparse_work() -> u64 {
    PREPARSE_WORK.replace(0)
}

thread_local! {
    /// The operands the grammar has started to read in the statement being
    /// parsed, and the most it may.
    static ATTEMPTS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, usize::MAX)) };
    /// Inside [`reading_briefly`], whether a text took more than a few.
    static FEW_ATTEMPTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// How often the grammar may start to read an operand of one statement.
///
/// Runs `work`, which reads short text, on a thread that others wait for,
/// and says whether it was cut short: such text is to be read again where
/// nobody waits, and what `work` returned is not its answer.
pub fn reading_briefly<T>(work: impl FnOnce() -> T) -> (T, bool) {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FEW_ATTEMPTS.set(self.0);
        }
    }
    let _restore = Restore(FEW_ATTEMPTS.replace(Some(false)));
    let answer = work();
    (answer, was_cut_short())
}

/// Whether text was given up on inside [`reading_briefly`].
#[must_use]
pub fn was_cut_short() -> bool {
    FEW_ATTEMPTS.get() == Some(true)
}

/// Where a word can begin an expression of its own, `CASE` or `CAST(`, the
/// grammar tries that and reads the word as a name when it fails. Both ways
/// read what follows, so words inside each other double the work every
/// time. So does a query in the second of two parentheses, `((SELECT ..) x
/// JOIN ..)`, which is read once as a query and again as tables.
///
/// The statement's own memory and time stop it sooner where it has a time
/// limit. This is for one that has none, and for the text that a connection
/// reads before the statement is run: a few seconds of work.
struct Attempts;

impl Attempts {
    const PER_TOKEN: usize = 256;
    const ANY_STATEMENT: usize = 2_000_000;
    /// For text read where other connections wait: a few milliseconds.
    const FEW: usize = 5_000;

    fn allow(tokens: usize) -> Self {
        let most = tokens
            .saturating_mul(Self::PER_TOKEN)
            .saturating_add(Self::ANY_STATEMENT);
        let most = if FEW_ATTEMPTS.get().is_some() {
            Self::FEW
        } else {
            most
        };
        ATTEMPTS.set((0, most));
        Self
    }

    /// Counts one, and whether it is too many.
    fn exhausted() -> bool {
        let (taken, most) = ATTEMPTS.get();
        ATTEMPTS.set((taken.saturating_add(1), most));
        taken >= most
    }

    fn within() -> Result<(), ParserError> {
        let (taken, most) = ATTEMPTS.get();
        if taken > most {
            if FEW_ATTEMPTS.get().is_some() {
                FEW_ATTEMPTS.set(Some(true));
            }
            return Err(ParserError::ParserError(
                "the statement can be read in too many ways: words that begin an expression are \
                 nested in one another"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

impl Drop for Attempts {
    fn drop(&mut self) {
        ATTEMPTS.set((0, usize::MAX));
    }
}

/// The quotes of a word that is a name for following a period. No text has
/// them, so they can be taken off again.
const QUALIFIED: char = '.';

/// A word that directly follows a period is a name, whatever it means
/// elsewhere: `t.case` and `t.from` are columns. It is put in quotes, so
/// that no pass over the tokens takes it for a keyword.
///
/// Behind a space or a comment a word keeps its meaning, as it does in
/// `MySQL`, and a reserved one is an error there: `t . from` names nothing.
///
/// The part after `@@global.` is no column's name and is left alone.
fn quote_qualified_names(
    tokens: &mut [sqlparser::tokenizer::TokenWithSpan],
) -> Result<(), ParserError> {
    use sqlparser::{keywords::Keyword, tokenizer::Token};
    // Where the period ends that the next word follows.
    let mut period = None;
    // Whether the name before that period is a scope of system variables.
    let mut scope = false;
    for token in tokens {
        if matches!(token.token, Token::Whitespace(_)) {
            continue;
        }
        let behind = period.take();
        match &mut token.token {
            Token::Period => period = Some(token.span.end),
            Token::Word(word) => {
                if let Some(end) = behind
                    && word.quote_style.is_none()
                    && !scope
                {
                    if end == token.span.start {
                        word.quote_style = Some(QUALIFIED);
                        word.keyword = Keyword::NoKeyword;
                    } else if reserved::is_reserved(&word.value) {
                        return Err(ParserError::ParserError(format!(
                            "Expected: a name after the period, found: {}{}",
                            word.value, token.span.start
                        )));
                    }
                }
                scope = word.quote_style.is_none() && word.value.starts_with("@@");
            }
            _ => scope = false,
        }
    }
    Ok(())
}

/// Takes the quotes of [`quote_qualified_names`] off before the grammar
/// reads the tokens. It knows a name by the word having no keyword, and a
/// message shows the name as it was written.
fn unquote_qualified_names(tokens: &mut [sqlparser::tokenizer::TokenWithSpan]) {
    for token in tokens {
        if let sqlparser::tokenizer::Token::Word(word) = &mut token.token
            && word.quote_style == Some(QUALIFIED)
        {
            word.quote_style = None;
        }
    }
}

/// `0b0101` is a bit literal, the same value as `b'0101'`. The tokenizer
/// reads it as a word, since an identifier may start with a digit. A word
/// that is `0b` and then only binary digits is the literal, as it is in
/// `MySQL`, unless it follows a period, where it names a column; `0b`
/// alone, `0b2` and `0B1` stay names.
fn read_bit_literals(tokens: &mut [sqlparser::tokenizer::TokenWithSpan]) {
    use sqlparser::tokenizer::Token;
    let mut qualified = false;
    for token in tokens {
        let bits = match &token.token {
            Token::Word(word) if !qualified && word.quote_style.is_none() => word
                .value
                .strip_prefix("0b")
                .filter(|bits| {
                    !bits.is_empty() && bits.bytes().all(|bit| matches!(bit, b'0' | b'1'))
                })
                .map(str::to_owned),
            _ => None,
        };
        if !matches!(token.token, Token::Whitespace(_)) {
            qualified = token.token == Token::Period;
        }
        if let Some(bits) = bits {
            token.token = Token::SingleQuotedByteStringLiteral(bits);
        }
    }
}

/// An introducer qualifies the entire adjacent-string sequence. Combining its
/// tokens prevents the next string from being parsed as an implicit alias.
fn combine_prefixed_strings(
    tokens: &mut Vec<sqlparser::tokenizer::TokenWithSpan>,
    mode: ParseMode,
) {
    use sqlparser::tokenizer::Token;
    let string = |token: &Token| match token {
        Token::SingleQuotedString(text) => Some(text.clone()),
        Token::DoubleQuotedString(text) if !mode.ansi_quotes => Some(text.clone()),
        _ => None,
    };
    // The pieces a combined literal absorbed, as (first, last) positions:
    // they are dropped in one rebuild, since removing each run where it
    // stands moves every later token once per run.
    let mut absorbed: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        if !matches!(&tokens[at].token, Token::Word(word) if word.quote_style.is_none() && word.value.starts_with('_'))
        {
            at += 1;
            continue;
        }
        let Some(first) = (at + 1..tokens.len())
            .find(|&index| !matches!(tokens[index].token, Token::Whitespace(_)))
        else {
            break;
        };
        let Some(mut text) = string(&tokens[first].token) else {
            at = first;
            continue;
        };
        let mut last = first;
        while let Some(next) = (last + 1..tokens.len())
            .find(|&index| !matches!(tokens[index].token, Token::Whitespace(_)))
        {
            let Some(part) = string(&tokens[next].token) else {
                break;
            };
            text.push_str(&part);
            last = next;
        }
        if last > first {
            tokens[first].span = tokens[first].span.union(&tokens[last].span);
            tokens[first].token = if matches!(tokens[first].token, Token::DoubleQuotedString(_)) {
                Token::DoubleQuotedString(text)
            } else {
                Token::SingleQuotedString(text)
            };
            absorbed.push((first + 1, last));
        }
        at = last + 1;
    }
    if absorbed.is_empty() {
        return;
    }
    let mut runs = absorbed.into_iter().peekable();
    let original = std::mem::take(tokens);
    for (index, token) in original.into_iter().enumerate() {
        while runs.peek().is_some_and(|&(_, last)| last < index) {
            runs.next();
        }
        if runs.peek().is_none_or(|&(first, _)| index < first) {
            tokens.push(token);
        }
    }
}

/// Repairs sqlparser's `MySQL` `DIV` misparse. The dialect parses the right
/// side of `DIV` with a full-precedence `parse_expr`, swallowing every
/// looser-binding continuation (`a DIV b AND c` becomes `a DIV (b AND c)`,
/// and the damage cascades up through enclosing comparisons). A legitimate
/// left-associative parse never places a bare looser-binding construct as a
/// right child — explicit parentheses arrive as `Expr::Nested` — so any
/// such shape is rotated back to `MySQL`'s grammar.
#[allow(clippy::too_many_lines)] // one exhaustive swallowed-construct match
fn rebalance_integer_divide(expr: &mut sqlparser::ast::Expr) {
    use sqlparser::ast::{BinaryOperator, Expr};

    /// `MySQL` operator precedence (higher binds tighter) for the operators
    /// the `MySQL` dialect can produce. Unknown operators never rotate.
    fn precedence(op: &BinaryOperator) -> Option<u8> {
        match op {
            BinaryOperator::Or => Some(1),
            BinaryOperator::Xor => Some(2),
            BinaryOperator::And => Some(3),
            BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
            | BinaryOperator::Spaceship
            | BinaryOperator::Regexp => Some(COMPARISON_PRECEDENCE),
            BinaryOperator::BitwiseOr => Some(6),
            BinaryOperator::BitwiseAnd => Some(7),
            BinaryOperator::PGBitwiseShiftLeft | BinaryOperator::PGBitwiseShiftRight => Some(8),
            BinaryOperator::Plus | BinaryOperator::Minus => Some(9),
            BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::Modulo
            | BinaryOperator::MyIntegerDivide => Some(10),
            BinaryOperator::BitwiseXor => Some(11),
            _ => None,
        }
    }
    /// `IS NULL`, `BETWEEN`, `IN`, and `LIKE` sit in `MySQL`'s comparison band.
    const COMPARISON_PRECEDENCE: u8 = 5;

    fn rebuilt(left: Box<Expr>, op: BinaryOperator, right: Box<Expr>) -> Box<Expr> {
        let mut node = Expr::BinaryOp { left, op, right };
        // Once for every operator that DIV swallowed.
        depth::with_more_stack(|| rebalance_integer_divide(&mut node));
        Box::new(node)
    }

    loop {
        let Expr::BinaryOp { op, .. } = &*expr else {
            return;
        };
        let Some(parent) = precedence(op) else {
            return;
        };
        let placeholder = Expr::value(sqlparser::ast::Value::Null);
        let Expr::BinaryOp { left, op, right } = std::mem::replace(expr, placeholder) else {
            unreachable!("matched a binary operator above");
        };
        *expr = match *right {
            Expr::BinaryOp {
                left: swallowed,
                op: continuation,
                right: rest,
            } if precedence(&continuation).is_some_and(|inner| inner <= parent) => Expr::BinaryOp {
                left: rebuilt(left, op, swallowed),
                op: continuation,
                right: rest,
            },
            Expr::IsNull(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsNull(rebuilt(left, op, swallowed))
            }
            Expr::IsNotNull(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsNotNull(rebuilt(left, op, swallowed))
            }
            Expr::IsTrue(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsTrue(rebuilt(left, op, swallowed))
            }
            Expr::IsNotTrue(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsNotTrue(rebuilt(left, op, swallowed))
            }
            Expr::IsFalse(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsFalse(rebuilt(left, op, swallowed))
            }
            Expr::IsNotFalse(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsNotFalse(rebuilt(left, op, swallowed))
            }
            Expr::IsUnknown(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsUnknown(rebuilt(left, op, swallowed))
            }
            Expr::IsNotUnknown(swallowed) if COMPARISON_PRECEDENCE <= parent => {
                Expr::IsNotUnknown(rebuilt(left, op, swallowed))
            }
            Expr::AnyOp {
                left: swallowed,
                compare_op,
                right,
                is_some,
            } if COMPARISON_PRECEDENCE <= parent => Expr::AnyOp {
                left: rebuilt(left, op, swallowed),
                compare_op,
                right,
                is_some,
            },
            Expr::AllOp {
                left: swallowed,
                compare_op,
                right,
            } if COMPARISON_PRECEDENCE <= parent => Expr::AllOp {
                left: rebuilt(left, op, swallowed),
                compare_op,
                right,
            },
            Expr::RLike {
                negated,
                expr: swallowed,
                pattern,
                regexp,
            } if COMPARISON_PRECEDENCE <= parent => Expr::RLike {
                negated,
                expr: rebuilt(left, op, swallowed),
                pattern,
                regexp,
            },
            Expr::MemberOf(member) if COMPARISON_PRECEDENCE <= parent => {
                Expr::MemberOf(sqlparser::ast::MemberOf {
                    value: rebuilt(left, op, member.value),
                    array: member.array,
                })
            }
            Expr::Between {
                expr: swallowed,
                negated,
                low,
                high,
            } if COMPARISON_PRECEDENCE <= parent => Expr::Between {
                expr: rebuilt(left, op, swallowed),
                negated,
                low,
                high,
            },
            Expr::InList {
                expr: swallowed,
                list,
                negated,
            } if COMPARISON_PRECEDENCE <= parent => Expr::InList {
                expr: rebuilt(left, op, swallowed),
                list,
                negated,
            },
            Expr::InSubquery {
                expr: swallowed,
                subquery,
                negated,
            } if COMPARISON_PRECEDENCE <= parent => Expr::InSubquery {
                expr: rebuilt(left, op, swallowed),
                subquery,
                negated,
            },
            Expr::Like {
                negated,
                any,
                expr: swallowed,
                pattern,
                escape_char,
            } if COMPARISON_PRECEDENCE <= parent => Expr::Like {
                negated,
                any,
                expr: rebuilt(left, op, swallowed),
                pattern,
                escape_char,
            },
            other => {
                *expr = Expr::BinaryOp {
                    left,
                    op,
                    right: Box::new(other),
                };
                return;
            }
        };
        // The rotation may expose another swallowed continuation at the new
        // top-level operator; loop until the node is stable.
    }
}

/// Parses one expression under the session's dialect, for rewrites that
/// read more clearly written as SQL than assembled node by node.
pub(crate) fn parse_expression(sql: &str) -> Result<sqlparser::ast::Expr, ParseError> {
    let dialect = PintailDialect(MySqlDialect {}, session_parse_mode());
    let mut tokens = tokenize_mysql(sql, &dialect)?;
    unquote_qualified_names(&mut tokens);
    depth::with_stack_for(depth::levels(&tokens)?, || {
        Parser::new(&dialect)
            .with_tokens_with_locations(tokens)
            .parse_expr()
    })
    .map_err(ParseError::from)
}

/// Parse exactly one MySQL-dialect statement.
///
/// # Errors
///
/// Returns [`ParseError::Empty`] or [`ParseError::MultipleStatements`] when
/// the input does not contain exactly one statement, and
/// [`ParseError::InvalidSql`] when tokenization or parsing fails.
pub fn parse_statement(sql: &str) -> Result<Statement, ParseError> {
    let statements = parse_statements(sql)?;
    match statements.len() {
        0 => Err(ParseError::Empty),
        1 => statements.into_iter().next().ok_or(ParseError::Empty),
        count => Err(ParseError::MultipleStatements { count }),
    }
}

#[cfg(test)]
mod tests {
    use sqlparser::ast::{LimitClause, Statement};

    use super::{ParseError, parse_statement, parse_statements};

    /// What follows a `DIV` compares its result, however it is written.
    #[test]
    fn what_follows_div_is_not_part_of_its_divisor() {
        for tail in [
            "= 1",
            "<> ALL (SELECT 1)",
            "= ANY (SELECT 1)",
            "> SOME (SELECT 1)",
            "IS NULL",
            "IS NOT NULL",
            "IS TRUE",
            "IS NOT TRUE",
            "IS FALSE",
            "IS NOT FALSE",
            "IS UNKNOWN",
            "IS NOT UNKNOWN",
            "IN (1, 2)",
            "NOT IN (SELECT 1)",
            "BETWEEN 1 AND 2",
            "LIKE '1'",
            "RLIKE '1'",
            "NOT REGEXP '1'",
            "MEMBER OF ('[1]')",
            "+ 1",
            "* 2 = 4",
            "<> ALL (SELECT 1) AND c",
        ] {
            let text = |sql: &str| match parse_statement(sql) {
                Ok(statement) => format!("{statement:?}"),
                Err(error) => panic!("{sql}: {error}"),
            };
            // Parentheses are a node of their own, which is taken out.
            let bare = text(&format!("SELECT a DIV b {tail}"));
            let written = text(&format!("SELECT (a DIV b) {tail}"));
            let bare = bare.matches("MyIntegerDivide, right: Identifier").count();
            assert!(written.contains("MyIntegerDivide, right: Identifier"));
            assert_eq!(bare, 1, "{tail}");
        }
    }

    #[test]
    fn a_word_after_a_period_is_a_name() {
        use super::parse_statement;
        for word in [
            "case", "interval", "not", "binary", "cast", "convert", "exists", "position", "date",
            "select", "from", "end", "is", "div", "in",
        ] {
            let started = std::time::Instant::now();
            let names = vec![format!("t.{word}"); 200].join(" + ");
            let sql = format!("SELECT {names} FROM t WHERE t.{word} IS NOT NULL");
            let read = parse_statement(&sql).unwrap_or_else(|error| panic!("{word}: {error}"));
            assert!(
                read.to_string()
                    .starts_with(&format!("SELECT t.{word} + t.{word}"))
            );
            assert!(
                started.elapsed().as_secs() < 2,
                "{word}: {:?}",
                started.elapsed()
            );
        }
        // After a table's name the words mean what they do.
        assert!(parse_statement("SELECT t.a IS NULL, t.a DIV 2, t.a IN (1) FROM t").is_ok());
        assert!(parse_statement("SELECT app.date(1), t.* FROM app.t").is_ok());
        assert!(parse_statement("SELECT @@session.sql_mode, `@@t`.from FROM `@@t`").is_ok());
        // Behind a space or a comment a reserved word is none.
        for sql in [
            "SELECT t . from, (1 + 2) * 3 FROM t",
            "SELECT t. case FROM t",
            "SELECT t./* c */null FROM t",
            "SELECT t./*! from */ FROM t",
        ] {
            assert!(parse_statement(sql).is_err(), "{sql}");
        }
        for sql in [
            "SELECT t . date, t .from, t . `from` FROM t",
            "SELECT t . * FROM app . t",
        ] {
            assert!(parse_statement(sql).is_ok(), "{sql}");
        }
    }

    /// Every pass over the tokens takes such a word for a name, so a
    /// statement reads the same as with a word that means nothing.
    #[test]
    fn no_pass_takes_a_word_after_a_period_for_a_keyword() {
        // `END-EXEC` is two words and a sign.
        let words = sqlparser::keywords::ALL_KEYWORDS
            .iter()
            .copied()
            .filter(|word| !word.contains('-'))
            .chain(["DAY_HOUR", "WEIGHT_STRING", "MID", "0b01", "YEAR_MONTH"]);
        for word in words {
            for sql in [
                "SELECT t.{}, t.n, (t.a + 1) * 2, (t.a, t.n) = (1, 2) FROM t",
                "SELECT a.id FROM a JOIN t ON t.{} = a.id LEFT JOIN (b, c) ON b.x = c.x",
                "SELECT a.id FROM a JOIN t ON t.{} = a.id LEFT JOIN b LEFT JOIN c ON c.x = b.x ON b.x = a.id",
                "SELECT t.{} DIV 2, t.{} || t.n, INTERVAL(t.{}, 1, 2) FROM t",
                "SELECT d + INTERVAL t.{} DAY, DATE_ADD(d, INTERVAL t.{} DAY_HOUR) FROM t WHERE t.{} IN (1, 2)",
                "SELECT MID(t.b, t.{}, 1), CAST(t.{} AS CHAR), TRIM(t.{} FROM t.b) FROM app.{} t",
                "SELECT /*! t.{}, */ (t.a + 1) * 2 FROM t ORDER BY t.{}, (t.a + 1) * 2 LIMIT 1",
            ] {
                let read = |word: &str| {
                    parse_statement(&sql.replace("{}", word)).map(|read| read.to_string())
                };
                let plain = read("plain_name").unwrap_or_else(|error| panic!("{sql}: {error}"));
                for word in [word.to_owned(), word.to_ascii_lowercase()] {
                    let expected = plain.replace("plain_name", &word);
                    assert_eq!(read(&word), Ok(expected), "{word}: {sql}");
                }
            }
        }
    }

    #[test]
    fn a_statement_that_can_be_read_in_many_ways_is_refused_soon() {
        use super::parse_statement;
        let nested = |word: &str, count: usize| {
            format!(
                "SELECT {}1{}",
                format!("{word}(").repeat(count),
                ")".repeat(count)
            )
        };
        let open = |word: &str| format!("SELECT {}1", format!("{word}(").repeat(45));
        for word in [
            "CASE", "INTERVAL", "CAST", "CONVERT", "POSITION", "OVERLAY", "DATE", "CEIL",
        ] {
            for sql in [
                nested(word, 45),
                open(word),
                format!("SELECT {}", vec![word; 45].join(" + ")),
            ] {
                let started = std::time::Instant::now();
                let _ = parse_statement(&sql);
                let taken = started.elapsed();
                println!("{taken:?} {}", &sql[..20]);
                assert!(taken.as_secs() < 5, "{taken:?}: {sql}");
            }
        }
        let error = parse_statement(&nested("CAST", 45)).expect_err("too many ways");
        assert!(error.to_string().contains("too many ways"), "{error}");
        // Seven tables in two parentheses, each read twice, round a list.
        let list = (0..5_000).map(|id| id.to_string()).collect::<Vec<_>>();
        let inner = format!("SELECT id FROM t WHERE id IN ({})", list.join(","));
        let joined = (0..7).fold(inner, |inner, level| {
            format!("SELECT x{level}.id FROM (({inner}) x{level} JOIN u ON u.id = x{level}.id)")
        });
        assert!(parse_statement(&joined).is_ok());
        // What is read in one way is not counted by its nesting.
        assert!(parse_statement(&nested("DATE", 8)).is_ok());
        assert!(parse_statement(&nested("ABS", 40)).is_ok());
        let long = vec!["CASE WHEN a = 1 THEN INTERVAL(1, 2) ELSE CAST(b AS CHAR) END"; 3_000];
        assert!(parse_statement(&format!("SELECT {} FROM t", long.join(", "))).is_ok());
    }

    #[test]
    fn mysql_literals_drop_unknown_escape_prefixes_without_changing_control_bytes() {
        use sqlparser::tokenizer::Token;
        let dialect = super::PintailDialect(
            sqlparser::dialect::MySqlDialect {},
            super::ParseMode::default(),
        );
        for (sql, expected) in [
            (r"'\a\f\v'", "afv"),
            (r"'\\a\f'", "\\af"),
            (r"'\a\b\n\r\t\0\Z\%\_'", "a\u{8}\n\r\t\0\u{1a}\\%\\_"),
            (r"'it''s\a'", "it'sa"),
            ("'\u{7}\u{c}\\a'", "\u{7}\u{c}a"),
            (r#""\a\f""#, "af"),
        ] {
            let tokens = super::tokenize_mysql_strings(sql, &dialect).unwrap();
            let (Token::SingleQuotedString(actual) | Token::DoubleQuotedString(actual)) =
                &tokens[0].token
            else {
                panic!("string token")
            };
            assert_eq!(actual, expected, "{sql}");
        }
        let mode = super::ParseMode::from_sql_mode("NO_BACKSLASH_ESCAPES");
        let dialect = super::PintailDialect(sqlparser::dialect::MySqlDialect {}, mode);
        let tokens = super::tokenize_mysql_strings(r"'\a\f'", &dialect).unwrap();
        assert_eq!(tokens[0].token, Token::SingleQuotedString(r"\a\f".into()));
    }

    #[test]
    fn parses_mysql_identifiers_and_limit_offset_count() {
        let statement =
            parse_statement("SELECT `order`, `total` FROM `sales-db`.`daily totals` LIMIT 10, 25")
                .expect("valid MySQL query");

        let Statement::Query(query) = &statement else {
            panic!("expected query");
        };
        assert!(matches!(
            query.limit_clause,
            Some(LimitClause::OffsetCommaLimit { .. })
        ));
        assert_eq!(
            statement.to_string(),
            "SELECT `order`, `total` FROM `sales-db`.`daily totals` LIMIT 10, 25"
        );
    }

    #[test]
    fn parses_mysql_metadata_and_explain_statements() {
        let cases = [
            "SHOW DATABASES",
            "SHOW TABLES FROM `analytics`",
            "SHOW COLUMNS FROM `events`",
            "SHOW INDEX FROM `events`",
            "DESCRIBE `events`",
            "EXPLAIN SELECT * FROM `events`",
        ];

        for sql in cases {
            parse_statement(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
    }

    #[test]
    fn parses_non_recursive_ctes() {
        let statement =
            parse_statement("WITH recent AS (SELECT id FROM events) SELECT id FROM recent")
                .expect("valid common table expression");

        let Statement::Query(query) = statement else {
            panic!("expected query");
        };
        assert!(query.with.is_some());
    }

    #[test]
    fn preserves_statement_batch_boundaries() {
        let statements = parse_statements("SELECT 1; SELECT 2").expect("valid statement batch");
        assert_eq!(statements.len(), 2);
        assert_eq!(
            parse_statement("SELECT 1; SELECT 2"),
            Err(ParseError::MultipleStatements { count: 2 })
        );
    }

    #[test]
    fn rejects_empty_and_invalid_single_statements() {
        assert_eq!(parse_statement(" ; "), Err(ParseError::Empty));
        assert!(matches!(
            parse_statement("SELECT FROM"),
            Err(ParseError::InvalidSql(_))
        ));
    }
}

/// `MySqlDialect` plus custom `EXTRACT` fields.
///
/// sqlparser's `MySQL` dialect only admits its fixed `DateTimeField` set, so
/// composite units (`YEAR_MONTH`, `DAY_HOUR`, ...) die in the parser before
/// the binder can desugar them. This wrapper forwards every method
/// `MySqlDialect` overrides (sqlparser 0.62 - revisit on upgrade) and opts
/// into `allow_extract_custom`, which routes unknown fields through
/// `DateTimeField::Custom` instead.
#[derive(Debug)]
struct PintailDialect(MySqlDialect, ParseMode);

/// An operator written as a word that the grammar does not read as one.
enum WordOperator {
    /// `a MOD b`, the remainder, binding as `%` does.
    Modulo,
    /// `a SOUNDS LIKE b`: whether the two sound alike, binding as `=` does.
    SoundsLike,
}

/// The word operator the parser stands at, after a complete operand.
fn word_operator(parser: &Parser) -> Option<WordOperator> {
    use sqlparser::tokenizer::Token;
    let Token::Word(word) = &parser.peek_token_ref().token else {
        return None;
    };
    if word.quote_style.is_some() {
        return None;
    }
    if word.value.eq_ignore_ascii_case("MOD") {
        return Some(WordOperator::Modulo);
    }
    (word.value.eq_ignore_ascii_case("SOUNDS")
        && matches!(&parser.peek_nth_token_ref(1).token, Token::Word(next)
            if next.quote_style.is_none() && next.value.eq_ignore_ascii_case("LIKE")))
    .then_some(WordOperator::SoundsLike)
}

/// `SOUNDEX(operand)`, which `SOUNDS LIKE` compares on both sides.
fn sound_of(operand: sqlparser::ast::Expr) -> sqlparser::ast::Expr {
    use sqlparser::ast::{
        Expr, Function, FunctionArg, FunctionArgExpr, FunctionArgumentList, FunctionArguments,
        Ident, ObjectName,
    };
    Expr::Function(Function {
        name: ObjectName::from(vec![Ident::new("SOUNDEX")]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(operand))],
            clauses: Vec::new(),
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: Vec::new(),
    })
}

impl Dialect for PintailDialect {
    fn dialect(&self) -> std::any::TypeId {
        self.0.dialect()
    }
    fn is_identifier_start(&self, ch: char) -> bool {
        self.0.is_identifier_start(ch)
    }
    fn is_identifier_part(&self, ch: char) -> bool {
        self.0.is_identifier_part(ch)
    }
    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        (self.1.ansi_quotes && ch == '"') || self.0.is_delimited_identifier_start(ch)
    }
    fn identifier_quote_style(&self, identifier: &str) -> Option<char> {
        self.0.identifier_quote_style(identifier)
    }
    fn supports_string_literal_backslash_escape(&self) -> bool {
        !self.1.no_backslash_escapes
    }
    fn supports_string_literal_concatenation(&self) -> bool {
        self.0.supports_string_literal_concatenation()
    }
    fn ignores_wildcard_escapes(&self) -> bool {
        self.0.ignores_wildcard_escapes()
    }
    // `GROUP BY ... WITH ROLLUP`; the binder refuses the other modifiers.
    fn supports_group_by_with_modifier(&self) -> bool {
        true
    }

    fn supports_numeric_prefix(&self) -> bool {
        self.0.supports_numeric_prefix()
    }
    fn supports_bitwise_shift_operators(&self) -> bool {
        self.0.supports_bitwise_shift_operators()
    }
    fn supports_multiline_comment_hints(&self) -> bool {
        // Version checks and source spans are handled by tokenize_mysql.
        false
    }
    fn prec_value(&self, precedence: sqlparser::dialect::Precedence) -> u8 {
        if matches!(precedence, sqlparser::dialect::Precedence::Xor) {
            return 7;
        }
        if self.1.high_not_precedence
            && matches!(precedence, sqlparser::dialect::Precedence::UnaryNot)
        {
            50
        } else {
            self.0.prec_value(precedence)
        }
    }
    fn parse_prefix(
        &self,
        parser: &mut Parser,
    ) -> Option<Result<sqlparser::ast::Expr, ParserError>> {
        use sqlparser::ast::{Expr, UnaryOperator};
        use sqlparser::tokenizer::Token;
        planning::check();
        // The one error that is not taken for another way to read it.
        if Attempts::exhausted() {
            return Some(Err(ParserError::RecursionLimitExceeded));
        }
        let op = match parser.peek_token().token {
            Token::Plus => UnaryOperator::Plus,
            Token::Minus => UnaryOperator::Minus,
            Token::Tilde => UnaryOperator::BitwiseNot,
            Token::ExclamationMark => UnaryOperator::Not,
            _ => return self.0.parse_prefix(parser),
        };
        let _ = parser.next_token();
        Some(parser.parse_subexpr(50).map(|expr| Expr::UnaryOp {
            op,
            expr: Box::new(expr),
        }))
    }
    fn get_next_precedence(&self, parser: &Parser) -> Option<Result<u8, ParserError>> {
        if matches!(
            parser.peek_token().token,
            sqlparser::tokenizer::Token::ShiftLeft | sqlparser::tokenizer::Token::ShiftRight
        ) {
            return Some(Ok(25));
        }
        if parser.peek_token().token == sqlparser::tokenizer::Token::Caret {
            return Some(Ok(44));
        }
        if let Some(operator) = word_operator(parser) {
            return Some(Ok(self.prec_value(match operator {
                WordOperator::Modulo => sqlparser::dialect::Precedence::MulDivModOp,
                WordOperator::SoundsLike => sqlparser::dialect::Precedence::Eq,
            })));
        }
        (self.1.pipes_as_concat
            && parser.peek_token().token == sqlparser::tokenizer::Token::StringConcat)
            .then_some(Ok(45))
    }
    fn parse_infix(
        &self,
        parser: &mut sqlparser::parser::Parser,
        expr: &sqlparser::ast::Expr,
        precedence: u8,
    ) -> Option<Result<sqlparser::ast::Expr, sqlparser::parser::ParserError>> {
        use sqlparser::ast::{BinaryOperator, Expr};
        let Some(operator) = word_operator(parser) else {
            return self.0.parse_infix(parser, expr, precedence);
        };
        let _ = parser.next_token();
        if matches!(operator, WordOperator::SoundsLike) {
            let _ = parser.next_token();
        }
        Some(
            parser
                .parse_subexpr(precedence)
                .map(|right| match operator {
                    WordOperator::Modulo => Expr::BinaryOp {
                        left: Box::new(expr.clone()),
                        op: BinaryOperator::Modulo,
                        right: Box::new(right),
                    },
                    WordOperator::SoundsLike => Expr::BinaryOp {
                        left: Box::new(sound_of(expr.clone())),
                        op: BinaryOperator::Eq,
                        right: Box::new(sound_of(right)),
                    },
                }),
        )
    }
    fn parse_statement(
        &self,
        parser: &mut sqlparser::parser::Parser,
    ) -> Option<Result<Statement, sqlparser::parser::ParserError>> {
        self.0.parse_statement(parser)
    }
    fn require_interval_qualifier(&self) -> bool {
        self.0.require_interval_qualifier()
    }
    fn supports_limit_comma(&self) -> bool {
        self.0.supports_limit_comma()
    }
    fn supports_create_table_select(&self) -> bool {
        self.0.supports_create_table_select()
    }
    fn supports_insert_set(&self) -> bool {
        self.0.supports_insert_set()
    }
    fn supports_user_host_grantee(&self) -> bool {
        self.0.supports_user_host_grantee()
    }
    fn is_table_factor_alias(
        &self,
        explicit: bool,
        kw: &sqlparser::keywords::Keyword,
        parser: &mut sqlparser::parser::Parser,
    ) -> bool {
        self.0.is_table_factor_alias(explicit, kw, parser)
    }
    fn supports_table_hints(&self) -> bool {
        self.0.supports_table_hints()
    }
    fn requires_single_line_comment_whitespace(&self) -> bool {
        self.0.requires_single_line_comment_whitespace()
    }
    fn supports_match_against(&self) -> bool {
        self.0.supports_match_against()
    }
    fn supports_select_modifiers(&self) -> bool {
        self.0.supports_select_modifiers()
    }
    fn supports_set_names(&self) -> bool {
        self.0.supports_set_names()
    }
    fn supports_comma_separated_set_assignments(&self) -> bool {
        self.0.supports_comma_separated_set_assignments()
    }
    fn supports_update_order_by(&self) -> bool {
        self.0.supports_update_order_by()
    }
    fn supports_data_type_signed_suffix(&self) -> bool {
        self.0.supports_data_type_signed_suffix()
    }
    fn supports_cross_join_constraint(&self) -> bool {
        self.0.supports_cross_join_constraint()
    }
    fn supports_double_ampersand_operator(&self) -> bool {
        self.0.supports_double_ampersand_operator()
    }
    fn supports_binary_kw_as_cast(&self) -> bool {
        self.0.supports_binary_kw_as_cast()
    }
    fn supports_comment_optimizer_hint(&self) -> bool {
        self.0.supports_comment_optimizer_hint()
    }
    fn supports_constraint_keyword_without_name(&self) -> bool {
        self.0.supports_constraint_keyword_without_name()
    }
    fn supports_key_column_option(&self) -> bool {
        self.0.supports_key_column_option()
    }
    fn allow_extract_custom(&self) -> bool {
        true
    }
}

/// A projection of connection variables or zero-argument identity functions.
/// Tables and arbitrary expressions stay on the normal query path.
#[must_use]
pub fn connection_projection(sql: &str) -> Option<Vec<(String, String)>> {
    use sqlparser::ast::{Expr, SelectItem, SetExpr};
    let Statement::Query(query) = parse_statement(sql).ok()? else {
        return None;
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    // `FROM DUAL` is no table, and `LIMIT 1` keeps the one row there is.
    let no_table = match select.from.as_slice() {
        [] => true,
        [only] => only.joins.is_empty() && only.relation.to_string().eq_ignore_ascii_case("dual"),
        _ => false,
    };
    let keeps_the_row = query
        .limit_clause
        .as_ref()
        .is_none_or(|limit| limit.to_string().trim().eq_ignore_ascii_case("LIMIT 1"));
    if !no_table
        || select.selection.is_some()
        || select.having.is_some()
        || !keeps_the_row
        || query.order_by.is_some()
        || !matches!(&select.group_by, sqlparser::ast::GroupByExpr::Expressions(expressions, modifiers) if expressions.is_empty() && modifiers.is_empty())
    {
        return None;
    }
    select
        .projection
        .iter()
        .map(|item| {
            let (expr, alias) = match item {
                SelectItem::UnnamedExpr(expr) => (expr, None),
                SelectItem::ExprWithAlias { expr, alias } => (expr, Some(alias.value.clone())),
                _ => return None,
            };
            let text = expr.to_string();
            let simple = matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
                && text.starts_with("@@");
            if !simple
                && ![
                    "VERSION()",
                    "DATABASE()",
                    "SCHEMA()",
                    "ROW_COUNT()",
                    "CONNECTION_ID()",
                    "USER()",
                    "CURRENT_USER()",
                    "CURRENT_USER",
                    "SESSION_USER()",
                    "SYSTEM_USER()",
                    "CURRENT_ROLE()",
                    "LAST_INSERT_ID()",
                ]
                .iter()
                .any(|name| text.eq_ignore_ascii_case(name))
            {
                return None;
            }
            Some((text.clone(), alias.unwrap_or(text)))
        })
        .collect()
}

/// Resolves the current-database identity in a discovery statement before binding.
pub fn resolve_database_function(statement: &mut Statement, database: &str) {
    use sqlparser::ast::{Expr, FunctionArguments, Value, VisitMut, VisitorMut};
    struct Resolve<'a>(&'a str);
    impl VisitorMut for Resolve<'_> {
        type Break = ();
        fn post_visit_expr(&mut self, expression: &mut Expr) -> ControlFlow<()> {
            if let Expr::Function(function) = expression
                && function.name.to_string().eq_ignore_ascii_case("database")
                && matches!(&function.args, FunctionArguments::List(args) if args.args.is_empty() && args.clauses.is_empty())
                && function.over.is_none()
            {
                *expression = Expr::Value(Value::SingleQuotedString(self.0.to_owned()).into());
            }
            ControlFlow::Continue(())
        }
    }
    let _ = statement.visit(&mut Resolve(database));
}
