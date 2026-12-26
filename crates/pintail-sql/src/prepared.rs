//! Connection-scoped SQL prepared statement commands.
use sqlparser::ast::Value;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

#[derive(Debug, PartialEq)]
pub enum PreparedCommand {
    Prepare {
        name: String,
        source: PreparedSource,
    },
    Execute {
        name: String,
        variables: Vec<String>,
    },
    Deallocate {
        name: String,
    },
}

#[derive(Debug, PartialEq)]
pub enum PreparedSource {
    Literal(String),
    Variable(String),
}

fn variable(parser: &mut Parser<'_>) -> Result<String, String> {
    if let Token::Word(word) = parser.next_token().token
        && let Some(name) = word.value.strip_prefix('@')
        && !name.is_empty()
        && !name.starts_with('@')
    {
        return Ok(name.to_ascii_lowercase());
    }
    Err("expected a user variable".into())
}

/// Whether [`parse_prepared_command`] has to read `sql` to answer. Every
/// statement a connection sends is asked this, and all but a few are
/// answered by their first word: a statement that opens with any other word
/// is not one of these commands. Text that opens with anything but a plain
/// word - a comment, a parenthesis - is still read in full.
#[must_use]
pub fn may_be_prepared_command(sql: &str) -> bool {
    let head = sql.trim_start_matches([' ', '\t', '\r', '\n']);
    let word = head
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    word == 0
        || ["PREPARE", "EXECUTE", "DEALLOCATE", "DROP"]
            .iter()
            .any(|keyword| head[..word].eq_ignore_ascii_case(keyword))
}

/// Recognizes SQL PREPARE, EXECUTE, DEALLOCATE and DROP PREPARE.
/// Other statement families are left to the ordinary statement parser.
#[must_use]
pub fn parse_prepared_command(sql: &str) -> Option<Result<PreparedCommand, String>> {
    if !may_be_prepared_command(sql) {
        return None;
    }
    let dialect = crate::PintailDialect(
        sqlparser::dialect::MySqlDialect {},
        crate::session_parse_mode(),
    );
    let mut tokens = crate::tokenize_mysql(sql, &dialect).ok()?;
    crate::unquote_qualified_names(&mut tokens);
    let mut parser = Parser::new(&dialect).with_tokens_with_locations(tokens);
    let prepare = parser.parse_keyword(Keyword::PREPARE);
    let execute = !prepare && parser.parse_keyword(Keyword::EXECUTE);
    let deallocate = !prepare && !execute && parser.parse_keyword(Keyword::DEALLOCATE);
    let drop_prepare = !prepare
        && !execute
        && !deallocate
        && parser.parse_keywords(&[Keyword::DROP, Keyword::PREPARE]);
    if !prepare && !execute && !deallocate && !drop_prepare {
        return None;
    }
    Some((|| {
        if deallocate {
            parser
                .expect_keyword(Keyword::PREPARE)
                .map_err(|error| error.to_string())?;
        }
        let name = parser
            .parse_identifier()
            .map_err(|error| error.to_string())?
            .value
            .to_ascii_lowercase();
        let command = if prepare {
            parser
                .expect_keyword(Keyword::FROM)
                .map_err(|error| error.to_string())?;
            // Nothing else is allowed here, so no expression is read.
            let source = if matches!(
                parser.peek_token_ref().token,
                Token::SingleQuotedString(_) | Token::DoubleQuotedString(_)
            ) {
                match parser
                    .parse_value()
                    .map_err(|error| error.to_string())?
                    .value
                {
                    Value::SingleQuotedString(text) | Value::DoubleQuotedString(text) => {
                        PreparedSource::Literal(text)
                    }
                    _ => return Err("expected statement text or a user variable".into()),
                }
            } else {
                PreparedSource::Variable(variable(&mut parser)?)
            };
            PreparedCommand::Prepare { name, source }
        } else if execute {
            let mut variables = Vec::new();
            if parser.parse_keyword(Keyword::USING) {
                loop {
                    crate::planning::check();
                    variables.push(variable(&mut parser)?);
                    if !parser.consume_token(&Token::Comma) {
                        break;
                    }
                }
            }
            PreparedCommand::Execute { name, variables }
        } else {
            PreparedCommand::Deallocate { name }
        };
        let _ = parser.consume_token(&Token::SemiColon);
        if parser.peek_token().token != Token::EOF {
            return Err("unexpected tokens after prepared statement command".into());
        }
        Ok(command)
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_statement_that_is_no_command_is_left_to_the_parser() {
        // `||` is OR in a statement and an operator like any other here.
        let list = vec!["id = 1"; 3_000].join(" || ");
        let sql = format!("/* app */ SELECT 1 FROM t WHERE {list}");
        assert_eq!(parse_prepared_command(&sql), None);
        assert!(crate::parse_statement(&sql).is_ok());
    }

    /// Text and variables are all that is read, so that what can be read in
    /// many ways or is deep takes no longer than its length.
    #[test]
    fn a_source_or_parameter_that_is_no_text_or_variable_is_refused_at_once() {
        let nested = |word: &str| format!("{}1{}", format!("{word}(").repeat(45), ")".repeat(45));
        let sums = vec!["1"; 200_000].join(" + ");
        let started = std::time::Instant::now();
        for command in ["PREPARE s FROM ", "EXECUTE s USING "] {
            for operand in [nested("CAST"), nested("CASE"), nested(""), sums.clone()] {
                let read = parse_prepared_command(&format!("{command}{operand}"));
                assert!(matches!(read, Some(Err(_))), "{command}{read:?}");
            }
        }
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        assert_eq!(
            parse_prepared_command("PREPARE s FROM 'SELECT ' '1'"),
            Some(Ok(PreparedCommand::Prepare {
                name: "s".into(),
                source: PreparedSource::Literal("SELECT 1".into())
            }))
        );
        for sql in ["PREPARE s FROM 'SELECT 1' + 1", "EXECUTE s USING @a + 1"] {
            assert!(parse_prepared_command(sql).unwrap().is_err(), "{sql}");
        }
    }

    #[test]
    fn commands_follow_mysql_grammar_and_lexical_mode() {
        assert_eq!(
            parse_prepared_command("/* x */ PREPARE `Read` FROM @source;"),
            Some(Ok(PreparedCommand::Prepare {
                name: "read".into(),
                source: PreparedSource::Variable("source".into())
            }))
        );
        assert_eq!(
            parse_prepared_command("EXECUTE read USING @first, @SECOND"),
            Some(Ok(PreparedCommand::Execute {
                name: "read".into(),
                variables: vec!["first".into(), "second".into()]
            }))
        );
        assert_eq!(
            parse_prepared_command("DROP PREPARE read"),
            Some(Ok(PreparedCommand::Deallocate {
                name: "read".into()
            }))
        );
        assert!(parse_prepared_command("DROP TABLE read").is_none());
        for sql in [
            "PREPARE read AS SELECT 1",
            "DEALLOCATE read",
            "DROP PREPARE PREPARE read",
            "EXECUTE read USING 1",
            "EXECUTE read USING @@sql_mode",
            "EXECUTE read; SELECT 1",
            "PREPARE read FROM CONCAT('SELECT ', '1')",
        ] {
            assert!(parse_prepared_command(sql).unwrap().is_err(), "{sql}");
        }
        crate::with_parse_mode(crate::ParseMode::from_sql_mode("ANSI_QUOTES"), || {
            assert!(
                parse_prepared_command("PREPARE read FROM \"SELECT 1\"")
                    .unwrap()
                    .is_err()
            );
        });
    }
}
