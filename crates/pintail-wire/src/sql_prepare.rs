use super::{
    Backend, pagination_placeholders, parameter_literal, preview_literals, record_prepared_refused,
    substitute_parameters,
};
use pintail_protocol::{BinaryValue, ErrorKind, OkPacket, Response};
use pintail_sql::{ParseMode, PreparedCommand, PreparedSource, with_parse_mode};
use sqlparser::ast::Value;
use std::sync::Arc;

pub(super) struct NamedStatement {
    sql: String,
    mode: ParseMode,
    /// For each of its parameters whether it counts rows.
    pagination: Vec<bool>,
}

impl Backend {
    /// Checks a text to prepare, and says which of its parameters count
    /// rows.
    async fn read_preparable(
        &self,
        sql: &str,
        mode: ParseMode,
    ) -> Result<Result<Vec<bool>, String>, super::QueryError> {
        self.read_ahead(sql, move |sql| {
            with_parse_mode(mode, || {
                let pagination = pagination_placeholders(sql);
                let preview = substitute_parameters(sql, &preview_literals(&pagination))?;
                pintail_sql::parse_statement(&preview)
                    .map(|_| pagination)
                    .map_err(|error| error.to_string())
            })
        })
        .await
    }

    pub(super) async fn named_statement(
        &mut self,
        command: Result<PreparedCommand, String>,
        mode: ParseMode,
    ) -> Response {
        let command = match command {
            Ok(command) => command,
            Err(error) => return Response::Error(ErrorKind::ErParseError, error),
        };
        match command {
            PreparedCommand::Prepare { name, source } => {
                if let Some(old) = self.named_prepared.remove(&name) {
                    self.prepared_bytes -= old.sql.len();
                }
                let sql = match source {
                    PreparedSource::Literal(sql) => sql,
                    PreparedSource::Variable(variable) => {
                        let value = self
                            .session
                            .lock()
                            .ok()
                            .and_then(|session| session.user_variables.get(&variable).cloned());
                        match value {
                            Some(
                                Value::SingleQuotedString(sql) | Value::DoubleQuotedString(sql),
                            ) => sql,
                            _ => {
                                return Response::Error(
                                    ErrorKind::ErParseError,
                                    "prepared statement source is not text".into(),
                                );
                            }
                        }
                    }
                };
                if let Some(refusal) = self.prepared_statement_refusal(sql.len()) {
                    record_prepared_refused();
                    return Response::Error(ErrorKind::ErMaxPreparedStmtCountReached, refusal);
                }
                let pagination = match self.read_preparable(&sql, mode).await {
                    Ok(Ok(pagination)) => pagination,
                    Ok(Err(error)) => return Response::Error(ErrorKind::ErParseError, error),
                    Err(error) => {
                        return Response::Error(super::error_kind(&error), error.to_string());
                    }
                };
                self.prepared_bytes += sql.len();
                self.named_prepared.insert(
                    name,
                    Arc::new(NamedStatement {
                        sql,
                        mode,
                        pagination,
                    }),
                );
            }
            PreparedCommand::Execute { name, variables } => {
                return match self.named_prepared.get(&name).cloned() {
                    Some(statement) => self.execute_named(statement, variables).await,
                    None => unknown_statement(&name),
                };
            }
            PreparedCommand::Deallocate { name } => {
                let Some(statement) = self.named_prepared.remove(&name) else {
                    return unknown_statement(&name);
                };
                self.prepared_bytes -= statement.sql.len();
            }
        }
        if let Ok(mut session) = self.session.lock() {
            session.row_count = 0;
            session.conditions.clear();
            session.condition_count = 0;
        }
        Response::Ok(OkPacket::default(), String::new())
    }

    async fn execute_named(
        &mut self,
        statement: Arc<NamedStatement>,
        variables: Vec<String>,
    ) -> Response {
        let values = match self.session.lock() {
            Ok(session) => session.user_variables.clone(),
            Err(error) => {
                return Response::Error(ErrorKind::ErWrongArguments, error.to_string());
            }
        };
        // A variable may be read by many parameters, so the text can be far
        // longer than what it is made of. Each parameter is work, also where
        // it is NULL or an empty text.
        let length = variables
            .iter()
            .map(|name| parameter_length(values.get(name)))
            .fold(statement.sql.len(), usize::saturating_add);
        let work = {
            let statement = statement.clone();
            move || {
                with_parse_mode(statement.mode, || {
                    let parameters = variable_literals(&statement, &variables, &values)?;
                    substitute_parameters(&statement.sql, &parameters)
                })
            }
        };
        let sql = if length <= crate::engine::INLINE_STATEMENT_BYTES {
            Ok(work())
        } else {
            self.within_limits(work).await
        };
        match sql {
            Ok(Ok(sql)) => {
                self.text_answer(&sql, Some(statement.mode), &statement.sql)
                    .await
            }
            Ok(Err(error)) => Response::Error(ErrorKind::ErWrongArguments, error),
            Err(error) => Response::Error(super::error_kind(&error), error.to_string()),
        }
    }
}

/// The least that a variable takes in the text of the statement it is a
/// parameter of; one that is not set is NULL.
fn parameter_length(value: Option<&Value>) -> usize {
    match value {
        Some(
            Value::SingleQuotedString(text)
            | Value::DoubleQuotedString(text)
            | Value::Number(text, _),
        ) => text.len().max("NULL".len()),
        Some(Value::HexStringLiteral(text)) => text.len() + "X''".len(),
        _ => "NULL".len(),
    }
}

fn unknown_statement(name: &str) -> Response {
    Response::Error(
        ErrorKind::ErUnknownStmtHandler,
        format!("Unknown prepared statement handler ({name})"),
    )
}

/// The `USING` variables of `EXECUTE` as the SQL text substituted for its
/// parameters. As a LIMIT or OFFSET count `MySQL` refuses a string, DECIMAL
/// or floating-point variable here (where the binary protocol reads a
/// number from text), and reads NULL or an unset variable as 0. A variable's
/// literal carries its type (see `user_variable_literal`): a DECIMAL has a
/// point and a double an exponent.
fn variable_literals(
    statement: &NamedStatement,
    variables: &[String],
    values: &std::collections::HashMap<String, Value>,
) -> Result<Vec<String>, String> {
    variables
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let value = values.get(name).unwrap_or(&Value::Null);
            let count = statement.pagination.get(index) == Some(&true);
            let literal = match value {
                Value::Null if count => Ok("0".to_owned()),
                Value::SingleQuotedString(_) | Value::DoubleQuotedString(_) if count => {
                    Err("Incorrect arguments to EXECUTE".to_owned())
                }
                Value::Number(text, _) if count && text.contains(['.', 'e', 'E']) => {
                    Err("Incorrect arguments to EXECUTE".to_owned())
                }
                Value::SingleQuotedString(text) | Value::DoubleQuotedString(text) => {
                    parameter_literal(&BinaryValue::Bytes(text.as_bytes().to_vec()))
                }
                value => Ok(value.to_string()),
            };
            pintail_sql::planning::check();
            literal
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::diagnostics::tests::local_backend;
    use pintail_protocol::{Handler, Response};
    use pintail_types::Value;

    #[tokio::test]
    async fn named_statements_execute_parameters_without_running_at_prepare() {
        let (_directory, mut backend) = local_backend();
        assert!(matches!(
            backend
                .query(b"CREATE TABLE clocks (duration TIME(6))")
                .await,
            Response::Ok(..)
        ));
        assert!(matches!(
            backend
                .query(b"PREPARE add_clock FROM 'INSERT INTO clocks VALUES (?)'")
                .await,
            Response::Ok(..)
        ));
        assert!(
            backend
                .execute("SELECT * FROM clocks")
                .await
                .unwrap()
                .rows
                .is_empty()
        );
        backend.query(b"SET @duration='11:22:33.123456'").await;
        assert!(matches!(
            backend.query(b"EXECUTE add_clock USING @duration").await,
            Response::Ok(..)
        ));
        assert_eq!(
            backend.execute("SELECT * FROM clocks").await.unwrap().rows[0][0],
            Value::Utf8("11:22:33.123456".into())
        );
        assert!(matches!(
            backend.query(b"DEALLOCATE PREPARE add_clock").await,
            Response::Ok(..)
        ));
        assert!(matches!(
            backend.query(b"EXECUTE add_clock USING @duration").await,
            Response::Error(..)
        ));
    }

    /// An alias of a comparison read back in HAVING (with and without GROUP
    /// BY) and in ORDER BY answers as MySQL 8.4 does, prepared too; the
    /// HAVING forms failed at execution ("invalid physical type").
    #[tokio::test]
    async fn a_truth_alias_reads_back_in_having_and_order_by() {
        let (_directory, mut backend) = local_backend();
        for sql in [
            "CREATE TABLE scores (id INT PRIMARY KEY, grp INT, total INT)",
            "INSERT INTO scores VALUES (1, 1, 10), (2, 1, 30), (3, 2, 50)",
            "PREPARE above FROM 'SELECT id, total > ? AS p FROM scores HAVING p ORDER BY id'",
            "SET @floor = 20",
        ] {
            assert!(
                !matches!(backend.query(sql.as_bytes()).await, Response::Error(..)),
                "{sql}"
            );
        }
        for (sql, rows) in [
            (
                "SELECT id, total > 20 AS p FROM scores HAVING p ORDER BY id",
                2,
            ),
            (
                "SELECT id, total > 20 AS p FROM scores HAVING p > 0 ORDER BY id",
                2,
            ),
            (
                "SELECT id, NOT total > 20 AS p FROM scores HAVING p ORDER BY id",
                1,
            ),
            (
                "SELECT grp, COUNT(*) > 1 AS p FROM scores GROUP BY grp HAVING p",
                1,
            ),
            ("SELECT id, total > 20 AS p FROM scores ORDER BY p, id", 3),
        ] {
            let answer = backend
                .execute(sql)
                .await
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
            assert_eq!(answer.rows.len(), rows, "{sql}");
        }
        assert!(!matches!(
            backend.query(b"EXECUTE above USING @floor").await,
            Response::Error(..)
        ));
    }

    /// Measured against MySQL 8.4: as a LIMIT count, `EXECUTE ... USING`
    /// refuses a string, DECIMAL or floating-point variable with 1210 and
    /// reads NULL as 0; an integer variable is the count. The type is the
    /// one the variable was last stored with, by whichever writer: SET,
    /// `:=`, SELECT ... INTO, GET DIAGNOSTICS, or a copy of another.
    #[tokio::test]
    async fn a_limit_variable_is_a_count_only_when_it_is_an_integer_or_null() {
        let (_directory, mut backend) = local_backend();
        for sql in [
            "CREATE TABLE pages (id INT)",
            "INSERT INTO pages VALUES (1), (2), (3)",
            "PREPARE page FROM 'SELECT id FROM pages LIMIT ?'",
            "SET @whole = 2, @none = NULL, @text = '2'",
            "SET @exact = CAST(2 AS DECIMAL(3,0)), @approximate = 2e0",
            "SET @copy = @exact, @plain = 2",
            "SELECT @assigned := CAST(2 AS DECIMAL(3,0)), @copied := @plain",
            "SELECT CAST(2 AS DECIMAL(3,0)) INTO @into",
            "SET @back = 2.5, @nulled = 2.5, @counted = 2.5",
            "SELECT 2, NULL INTO @back, @nulled",
            "GET DIAGNOSTICS @counted = NUMBER",
            // Reassigned to an integer, then copied in the same statement:
            // the copy reads it as the DECIMAL it was typed as when the
            // statement began, as MySQL does.
            "SET @mixed = 2.5",
            "SELECT @mixed := 2, @mixed_copy := @mixed",
        ] {
            assert!(
                !matches!(backend.query(sql.as_bytes()).await, Response::Error(..)),
                "{sql}"
            );
        }
        for refused in [
            "text",
            "exact",
            "approximate",
            "copy",
            "assigned",
            "into",
            "mixed_copy",
        ] {
            assert!(
                matches!(
                    backend
                        .query(format!("EXECUTE page USING @{refused}").as_bytes())
                        .await,
                    Response::Error(pintail_protocol::ErrorKind::ErWrongArguments, _)
                ),
                "@{refused} must be refused"
            );
        }
        for (name, rows) in [
            ("whole", 2),
            ("none", 0),
            ("unset", 0),
            ("copied", 2),
            ("back", 2),
            ("nulled", 0),
            ("counted", 0),
            ("mixed", 2),
        ] {
            let variables = backend.session.lock().unwrap().user_variables.clone();
            let count = super::variable_literals(
                &backend.named_prepared["page"],
                &[name.to_owned()],
                &variables,
            )
            .unwrap_or_else(|error| panic!("@{name}: {error}"));
            let answer = backend
                .execute(&format!("SELECT id FROM pages LIMIT {}", count[0]))
                .await
                .unwrap();
            assert_eq!(answer.rows.len(), rows, "@{name}");
        }
    }

    /// A DECIMAL variable given a truth value or a double earlier in the
    /// same statement is still read as the DECIMAL it is typed as, as in
    /// MySQL 8.4 (`SELECT @a := TRUE, @b := @a` answers 1 and 1).
    #[tokio::test]
    async fn a_decimal_variable_reassigned_in_one_statement_keeps_its_type() {
        let (_directory, mut backend) = local_backend();
        for (assigned, copied) in [("TRUE", "1."), ("1.5e0", "1.5")] {
            assert!(matches!(
                backend.query(b"SET @a = 2.5").await,
                Response::Ok(..)
            ));
            let response = backend
                .query(format!("SELECT @a := {assigned}, @b := @a").as_bytes())
                .await;
            assert!(!matches!(response, Response::Error(..)), "{assigned}");
            let variables = backend.session.lock().unwrap().user_variables.clone();
            assert_eq!(
                variables.get("b"),
                Some(&sqlparser::ast::Value::Number(copied.to_owned(), false)),
                "{assigned}"
            );
        }
    }

    /// The other readers of a stored variable's text, measured against
    /// MySQL 8.4: a DECIMAL condition number is rounded (a whole DECIMAL
    /// is stored as `1.`), and an integer setting refuses a DECIMAL.
    #[tokio::test]
    async fn a_decimal_variable_reads_as_a_number_where_one_is_read() {
        let (_directory, mut backend) = local_backend();
        for sql in [
            "SET sql_mode = 'ERROR_FOR_DIVISION_BY_ZERO'",
            "SET @first = CAST(1 AS DECIMAL(3,0)), @second = 1.5",
            "SELECT 1/0",
            "GET DIAGNOSTICS CONDITION @first @found = MESSAGE_TEXT",
            "SELECT 1/0",
            "GET DIAGNOSTICS CONDITION @second @missing = MESSAGE_TEXT",
        ] {
            backend.query(sql.as_bytes()).await;
        }
        let variables = backend.session.lock().unwrap().user_variables.clone();
        assert!(
            matches!(variables.get("found"), Some(sqlparser::ast::Value::SingleQuotedString(text)) if text == "Division by 0"),
            "{:?}",
            variables.get("found")
        );
        assert!(
            !matches!(
                variables.get("missing"),
                Some(sqlparser::ast::Value::SingleQuotedString(_))
            ),
            "condition 2 does not exist"
        );
        assert!(matches!(
            backend.query(b"SET max_execution_time = @first").await,
            Response::Error(..)
        ));
        let state = backend.session.lock().unwrap().max_execution_time_ms;
        assert_eq!(state, 0);
        // A setting MySQL holds as a double takes the fractional value.
        assert!(matches!(
            backend.query(b"SET @fraction = 0.5").await,
            Response::Ok(..)
        ));
        assert!(matches!(
            backend
                .query(b"SET SESSION long_query_time = @fraction")
                .await,
            Response::Ok(..)
        ));
    }

    /// A binary EXECUTE's LIMIT parameter, through the server's own decoding
    /// of the declared types: NULL is 0 whatever type it is declared as (a
    /// client binding a NULL DECIMAL declares 246), a DECIMAL is refused,
    /// and text is the count it reads as.
    #[tokio::test]
    async fn a_binary_limit_parameter_is_read_by_its_declared_type() {
        let (_directory, mut backend) = local_backend();
        assert!(matches!(
            backend.query(b"CREATE TABLE pages (id INT)").await,
            Response::Ok(..)
        ));
        let statement = backend
            .prepare(b"SELECT id FROM pages LIMIT ?")
            .await
            .expect("prepare");
        // flags, iteration count, NULL bitmap, types bound, then the type
        // (246 NEWDECIMAL, 253 VAR_STRING) and the value.
        let header = |null: u8, column_type: u8| vec![0, 1, 0, 0, 0, null, 1, column_type, 0];
        let null_decimal = header(1, 246);
        let mut decimal = header(0, 246);
        decimal.extend_from_slice(&[1, b'2']);
        let mut text = header(0, 253);
        text.extend_from_slice(&[3, b' ', b'2', b' ']);
        for (body, refused) in [(null_decimal, false), (decimal, true), (text, false)] {
            let response = Handler::execute(&mut backend, statement.id, &body).await;
            assert_eq!(
                matches!(
                    response,
                    Response::Error(pintail_protocol::ErrorKind::ErWrongArguments, _)
                ),
                refused,
                "{body:?}"
            );
            assert!(
                refused || !matches!(response, Response::Error(..)),
                "{body:?}"
            );
        }
    }

    #[tokio::test]
    async fn named_statement_handles_share_limits_and_reset() {
        let (_directory, mut backend) = local_backend();
        backend.limits.max_prepared_statements = 1;
        assert!(matches!(
            backend.query(b"PREPARE item FROM 'SELECT 1'").await,
            Response::Ok(..)
        ));
        assert!(backend.prepare(b"SELECT 2").await.is_err());
        assert!(matches!(
            backend.query(b"PREPARE item FROM 'SELECT 2'").await,
            Response::Ok(..)
        ));
        assert_eq!(backend.prepared_bytes, "SELECT 2".len());
        assert!(matches!(
            backend.query(b"PREPARE item FROM 'SELECT ('").await,
            Response::Error(..)
        ));
        assert!(backend.named_prepared.is_empty());
        assert_eq!(backend.prepared_bytes, 0);
        backend.prepare(b"SELECT 2").await.unwrap();
        assert!(matches!(
            backend.query(b"PREPARE item FROM 'SELECT 1'").await,
            Response::Error(..)
        ));
        backend.reset_connection().await;
        assert_eq!(backend.prepared_bytes, 0);
        assert!(backend.named_prepared.is_empty());
        assert!(matches!(
            backend.query(b"EXECUTE item").await,
            Response::Error(..)
        ));
    }

    /// A variable that many parameters read makes a text far longer than
    /// what it is made of; it is made within the statement's memory.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_text_execute_makes_counts_against_the_statements_memory() {
        let (_directory, mut backend) = local_backend();
        backend.query_memory_limit = 32 << 20;
        let sql = format!("PREPARE s FROM 'SELECT {}'", vec!["?"; 1_000].join(", "));
        assert!(matches!(
            backend.query(sql.as_bytes()).await,
            Response::Ok(..)
        ));
        let execute = format!("EXECUTE s USING {}", vec!["@text"; 1_000].join(", "));
        for (length, answers) in [(10, true), (1 << 20, false)] {
            std::sync::Arc::make_mut(&mut backend.session.lock().unwrap().user_variables).insert(
                "text".into(),
                sqlparser::ast::Value::SingleQuotedString("x".repeat(length)),
            );
            let response = backend.query(execute.as_bytes()).await;
            match response {
                Response::Error(_, message) => {
                    assert!(!answers && message.contains("memory"), "{message}");
                }
                _ => assert!(answers, "{length}"),
            }
        }
    }

    /// A long value of any kind is counted for what it is in the text, or
    /// the text is made where no limit is looked at.
    #[test]
    fn a_long_variable_is_counted_by_its_length() {
        use pintail_types::{DataType, Value};
        for (value, data_type) in [
            (Value::Utf8("x".repeat(5_000)), DataType::Utf8),
            (Value::Binary(vec![7; 5_000]), DataType::Binary),
            (
                Value::Utf8("1".repeat(5_000)),
                DataType::Decimal {
                    precision: 65,
                    scale: 0,
                },
            ),
        ] {
            let literal = crate::server::user_variable_literal(value, Some(data_type));
            let (counted, made) = (
                super::parameter_length(Some(&literal)),
                literal.to_string().len(),
            );
            assert!(counted + 2 >= made, "{data_type:?}: {counted} of {made}");
        }
    }

    /// Its last parameter and the text itself count as well, and a parameter
    /// that is NULL is one like any other.
    #[tokio::test(flavor = "multi_thread")]
    async fn all_of_the_text_execute_makes_is_counted() {
        let (_directory, mut backend) = local_backend();
        backend.query_memory_limit = 32 << 20;
        let statement = |parameters: usize| {
            std::sync::Arc::new(super::NamedStatement {
                sql: format!("SELECT {}", vec!["?"; parameters].join(", ")),
                mode: pintail_sql::ParseMode::default(),
                pagination: Vec::new(),
            })
        };
        let values = std::collections::HashMap::from([(
            "text".to_owned(),
            sqlparser::ast::Value::SingleQuotedString("x".repeat(1 << 20)),
        )]);
        let mut made = 0;
        for parameters in 1..=40 {
            let held = crate::engine::read_within(32 << 20, || {
                let statement = statement(parameters);
                let names = vec!["text".to_owned(); parameters];
                let literals =
                    super::variable_literals(&statement, &names, &values).expect("literals");
                let text = super::super::substitute_parameters(&statement.sql, &literals)
                    .expect("as many parameters");
                literals.iter().map(String::capacity).sum::<usize>() + text.capacity()
            });
            if let Ok(held) = held {
                assert!(held <= 33 << 20, "{parameters}: {held} bytes were held");
                made += 1;
            }
        }
        assert!((1..40).contains(&made), "{made}");
        let unset = vec!["unset".to_owned(); 2_000_000];
        match backend.execute_named(statement(1), unset).await {
            Response::Error(_, message) => assert!(message.contains("memory"), "{message}"),
            _ => panic!("two million parameters for one"),
        }
    }

    #[tokio::test]
    async fn named_statements_capture_mode_and_read_current_parameters() {
        let (_directory, mut backend) = local_backend();
        for sql in [
            "SET sql_mode='NO_BACKSLASH_ESCAPES'",
            "SET @source='INSERT INTO notes VALUES (?)'",
            "CREATE TABLE notes (body TEXT)",
            "PREPARE append_note FROM @source",
            "SET sql_mode=''",
            "SET @body='first'",
            "EXECUTE append_note USING @body",
            "SET @body='second'",
            "EXECUTE append_note USING @body",
        ] {
            assert!(
                matches!(backend.query(sql.as_bytes()).await, Response::Ok(..)),
                "{sql}"
            );
        }
        assert!(matches!(
            backend.query(b"EXECUTE append_note").await,
            Response::Error(..)
        ));
        let rows = backend
            .execute("SELECT body FROM notes ORDER BY body")
            .await
            .unwrap()
            .rows;
        assert_eq!(
            rows,
            vec![
                vec![Value::Utf8("first".into())],
                vec![Value::Utf8("second".into())]
            ]
        );
        let escaped = "a\\b'c";
        {
            let mut session = backend.session.lock().unwrap();
            std::sync::Arc::make_mut(&mut session.user_variables).insert(
                "body".into(),
                sqlparser::ast::Value::SingleQuotedString(escaped.into()),
            );
        }
        assert!(matches!(
            backend.query(b"EXECUTE append_note USING @body").await,
            Response::Ok(..)
        ));
        assert_eq!(
            backend
                .execute("SELECT body FROM notes ORDER BY body LIMIT 1")
                .await
                .unwrap()
                .rows[0][0],
            Value::Utf8(escaped.into())
        );
        let (_other_directory, mut other) = local_backend();
        assert!(matches!(
            other.query(b"EXECUTE append_note USING @body").await,
            Response::Error(..)
        ));
        backend.query(b"SET @counter=0").await;
        assert!(matches!(
            backend
                .query(b"PREPARE advance FROM 'SELECT @counter:=@counter+1'")
                .await,
            Response::Ok(..)
        ));
        assert_eq!(
            backend.execute("SELECT @counter").await.unwrap().rows[0][0],
            Value::Int64(0)
        );
        let response = backend.query(b"EXECUTE advance").await;
        assert!(!matches!(response, Response::Error(..)));
        assert_eq!(
            backend.execute("SELECT @counter").await.unwrap().rows[0][0],
            Value::Int64(1)
        );
    }
}
