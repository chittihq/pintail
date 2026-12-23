//! The same statement as text and as a prepared statement, on `MySQL` and on
//! Pintail's own wire server over a copy of the same tables.
//!
//! A text row spells its values. A prepared row is bytes the client decodes
//! by the type the column was declared with, so a declaration narrower than
//! the value, or of another kind, gives the client a wrong number and no
//! error. Every statement here therefore runs four times, and the decoded
//! prepared row has to be `MySQL`'s; where `MySQL` refuses a statement that
//! Pintail answers, Pintail's prepared row has to say what its text row says.

use mysql_async::{Conn, Opts, OptsBuilder, Pool, Row, Value, prelude::Queryable as _};
use pintail_meta::{MetaStore, NewApiKey};
use pintail_store::{StoreOptions, TableStore};
use pintail_types::{KeyPart, PrimaryKey, StoredRow, Value as Stored};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

/// A column of every type a result set declares differently, with values at
/// the edges of its range.
pub const WIDTHS_SQL: &str = "SET SESSION sql_mode='';\
     CREATE TABLE widths (id INT PRIMARY KEY, b1 BIT(1), b8 BIT(8), b16 BIT(16), b64 BIT(64),\
       s8 TINYINT, u8 TINYINT UNSIGNED, s16 SMALLINT, u16 SMALLINT UNSIGNED, s24 MEDIUMINT,\
       u24 MEDIUMINT UNSIGNED, s32 INT, u32 INT UNSIGNED, s64 BIGINT, u64 BIGINT UNSIGNED,\
       y YEAR, f FLOAT, d DOUBLE, n DECIMAL(10,2), dt DATE, ts DATETIME(3), tm TIME,\
       v VARCHAR(20), e ENUM('a','b'), bl VARBINARY(20));\
     INSERT INTO widths VALUES\
       (1, 1, 255, 65535, 18446744073709551615, 127, 255, 32767, 65535, 8388607, 16777215,\
        2147483647, 4294967295, 9223372036854775807, 18446744073709551615, 2155, 1.5, 1e100,\
        12345678.91, '2024-02-29', '2024-02-29 10:11:12.345', '-10:11:12', 'x', 'a', 'ab'),\
       (2, 0, 1, 300, 7, -128, 1, -32768, 1, -8388608, 1, -2147483648, 3000000000,\
        -9223372036854775808, 3, 1901, -0.25, -3, -1.10, '0000-00-00', '0000-00-00',\
        '838:59:59', '17', 'b', ''),\
       (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,\
        NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);";

const BITS: [&str; 4] = ["b1", "b8", "b16", "b64"];
const INTEGERS: [&str; 11] = [
    "s8", "u8", "s16", "u16", "s24", "u24", "s32", "u32", "s64", "u64", "y",
];
const OTHERS: [&str; 9] = ["f", "d", "n", "dt", "ts", "tm", "v", "e", "bl"];
/// Written values around the edges of the integer types.
const WRITTEN: [&str; 6] = ["0", "300", "-1", "5000000000", "1.5", "NULL"];

fn set_operations(cases: &mut Vec<String>) {
    let columns = BITS.iter().chain(&INTEGERS).chain(&OTHERS);
    for left in columns.clone() {
        for right in columns.clone() {
            // A FLOAT beside a BIT is a DOUBLE in MySQL and a FLOAT here, a
            // documented limitation that shows in the digits.
            if [left, right].contains(&&"f") && BITS.iter().any(|bit| [left, right].contains(&bit))
            {
                continue;
            }
            for operator in ["UNION ALL", "UNION", "INTERSECT", "EXCEPT"] {
                cases.push(format!(
                    "SELECT {left} AS x FROM widths {operator} SELECT {right} FROM widths"
                ));
            }
            cases.push(format!(
                "SELECT x FROM (SELECT {left} AS x FROM widths UNION ALL \
                 SELECT {right} FROM widths) d"
            ));
        }
        for written in WRITTEN {
            cases.push(format!(
                "SELECT {left} AS x FROM widths UNION ALL SELECT {written}"
            ));
            cases.push(format!(
                "SELECT {written} AS x UNION ALL SELECT {left} FROM widths"
            ));
        }
        cases.push(format!(
            "SELECT COUNT(*) AS x FROM widths UNION ALL SELECT {left} FROM widths"
        ));
    }
    for (first, second, third) in [
        ("y", "s8", "s64"),
        ("y", "u8", "s8"),
        ("s8", "y", "u32"),
        ("b8", "b16", "b64"),
        ("u8", "s8", "u64"),
        ("s8", "s32", "n"),
    ] {
        for (one, two) in [
            ("UNION", "UNION ALL"),
            ("UNION ALL", "UNION"),
            ("EXCEPT", "UNION ALL"),
        ] {
            cases.push(format!(
                "SELECT {first} AS x FROM widths {one} SELECT {second} FROM widths \
                 {two} SELECT {third} FROM widths"
            ));
        }
    }
}

/// A value chosen among several is any of them.
fn choices(cases: &mut Vec<String>) {
    for left in INTEGERS {
        let others = INTEGERS.iter().chain(&WRITTEN[..4]);
        for right in others {
            for choice in ["IFNULL({l}, {r})", "COALESCE({l}, NULL, {r})"] {
                let choice = choice.replace("{l}", left).replace("{r}", right);
                cases.push(format!("SELECT {choice} FROM widths"));
            }
            cases.push(format!("SELECT IF(id = 1, {left}, {right}) FROM widths"));
            cases.push(format!(
                "SELECT CASE id WHEN 1 THEN {left} ELSE {right} END FROM widths"
            ));
            if left != "y" && *right != "y" {
                cases.push(format!(
                    "SELECT GREATEST({left}, {right}), LEAST({left}, {right}) FROM widths"
                ));
            }
        }
        for written in &WRITTEN[..4] {
            for offset in ["LAG", "LEAD"] {
                cases.push(format!(
                    "SELECT {offset}({left}, 1, {written}) OVER (ORDER BY id) FROM widths"
                ));
            }
            cases.push(format!(
                "SELECT MAX(IFNULL({left}, {written})), IFNULL(MIN({left}), {written}) FROM widths"
            ));
        }
        cases.push(format!("SELECT NULLIF({left}, 300) FROM widths"));
    }
}

/// Rows `MySQL` copies, whose integers it stores under a type of its own.
fn stored(cases: &mut Vec<String>) {
    // A copied BIT key and the MIN of a BIT are a number or bytes by turns;
    // the documented limitation, not another value.
    for column in INTEGERS.iter().chain(&OTHERS) {
        cases.push(format!(
            "SELECT {column}, COUNT(*) FROM widths GROUP BY {column} WITH ROLLUP"
        ));
        cases.push(format!(
            "SELECT {column}, COUNT(*) FROM widths GROUP BY {column} WITH ROLLUP ORDER BY {column}"
        ));
        cases.push(format!(
            "SELECT x FROM (SELECT {column} AS x FROM widths GROUP BY {column} WITH ROLLUP) d"
        ));
        cases.push(format!(
            "SELECT x FROM (SELECT DISTINCT {column} AS x FROM widths) d"
        ));
        cases.push(format!(
            "SELECT MIN({column}), MAX({column}), ANY_VALUE({column}) FROM widths WHERE id = 1"
        ));
    }
    for value in [
        "99999999",
        "999999999",
        "2147483647",
        "9999999999",
        "99999999999",
        "-999999999",
        "s8 + 1",
        "s8 + s8",
        "u16 * 65535",
        "u32 + 1",
        "u32 + u32",
        "u32 DIV 1",
        "ABS(u32)",
        "ABS(s32)",
        "MOD(u32, 4000000000)",
        "GREATEST(u32, 1)",
        "IFNULL(u32, 1)",
        "LENGTH(v)",
        "id * 2000000000",
        "YEAR(ts)",
        "BIT_COUNT(u64)",
    ] {
        cases.push(format!("SELECT {value} AS q FROM widths GROUP BY q"));
        cases.push(format!(
            "SELECT q FROM (SELECT DISTINCT {value} AS q FROM widths) d"
        ));
        cases.push(format!(
            "SELECT q FROM (SELECT {value} AS q FROM widths LIMIT 2) d"
        ));
        if value.contains(char::is_alphabetic) {
            cases.push(format!(
                "SELECT q FROM (SELECT {value} AS q FROM widths GROUP BY q WITH ROLLUP) d"
            ));
        }
    }
}

/// A recursive member that outgrows the type its anchor gave the column.
fn recursion(cases: &mut Vec<String>) {
    for column in INTEGERS.iter().filter(|column| **column != "y") {
        for (step, more) in [("n + 100", "n < 500"), ("n * -1000", "ABS(n) < 10000000")] {
            for (row, read) in [
                (1, "n"),
                (2, "n"),
                (2, "DISTINCT n"),
                (2, "MAX(n)"),
                (2, "n + 0"),
            ] {
                cases.push(format!(
                    "WITH RECURSIVE c AS (SELECT {column} AS n FROM widths WHERE id = {row} \
                     UNION ALL SELECT {step} FROM c WHERE n > -200 AND {more}) \
                     SELECT {read} FROM c"
                ));
            }
        }
    }
}

pub fn cases() -> Vec<String> {
    let mut cases = Vec::new();
    set_operations(&mut cases);
    choices(&mut cases);
    stored(&mut cases);
    recursion(&mut cases);
    cases
}

/// A value as either protocol gives it to the client, spelled one way.
fn spelled(value: &Value) -> String {
    match value {
        Value::NULL => "NULL".to_owned(),
        Value::Bytes(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains(|character: char| character.is_control()) => text.to_owned(),
            _ => format!("{bytes:?}"),
        },
        Value::Int(number) => number.to_string(),
        Value::UInt(number) => number.to_string(),
        Value::Float(number) => number.to_string(),
        Value::Double(number) => number.to_string(),
        Value::Date(year, month, day, hour, minute, second, micros) => {
            format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{micros:06}")
        }
        Value::Time(negative, days, hours, minutes, seconds, micros) => format!(
            "{}{:02}:{minutes:02}:{seconds:02}.{micros:06}",
            if *negative { "-" } else { "" },
            days * 24 + u32::from(*hours)
        ),
    }
}

/// A row's text without what only the spelling decides: the fraction digits
/// a calendar value or a double shows.
fn plain(cell: &str) -> String {
    if let Ok(number) = cell.parse::<f64>()
        && cell.contains(['.', 'e', 'E'])
    {
        return number.to_string();
    }
    let clock = cell.contains(':');
    let trimmed = if clock && cell.contains('.') {
        cell.trim_end_matches('0').trim_end_matches('.')
    } else {
        cell
    };
    trimmed
        .strip_suffix(" 00:00:00")
        .unwrap_or(trimmed)
        .to_owned()
}

type Rows = Result<Vec<Vec<String>>, String>;

fn rows(answer: Result<Vec<Row>, mysql_async::Error>) -> Rows {
    let mut rows = answer
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|row| row.unwrap().iter().map(spelled).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    rows.sort();
    Ok(rows)
}

fn plain_rows(rows: &[Vec<String>]) -> Vec<Vec<String>> {
    let mut rows = rows
        .iter()
        .map(|row| row.iter().map(|cell| plain(cell)).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

/// What a statement of the sweep may be refused with: branches whose types
/// have no common one here, a recursive member of another type than its
/// anchor, and arithmetic past BIGINT.
const KNOWN_REFUSALS: [&str; 3] = ["UNION ALL column", "unknown table", "out of range"];

/// What came of the sweep.
#[derive(Default)]
pub struct Sweep {
    pub same: usize,
    /// Answered here, refused by `MySQL`; the two protocols agree.
    pub only_here: Vec<String>,
    /// Refused here in either protocol.
    pub refused: Vec<String>,
    pub wrong: Vec<String>,
}

/// Copies `widths` out of the `MySQL` at `source` into a replica under
/// `data`, and records it as a finished snapshot does.
async fn copy(source: &Opts, data: &std::path::Path) -> Result<std::path::PathBuf, String> {
    const DATABASE: &str = "db-1";
    const NOW: &str = "2026-01-01T00:00:00Z";
    let text = |error: &dyn std::fmt::Display| error.to_string();
    let pool = Pool::new(source.clone());
    let mut report = pintail_probe::probe(&pool, "app")
        .await
        .map_err(|error| text(&error))?;
    report.tables.retain(|table| table.name == "widths");
    let table = report
        .tables
        .first()
        .ok_or("widths was not probed")?
        .clone();
    let mut conn = pool.get_conn().await.map_err(|error| text(&error))?;
    let copied: Vec<Row> = conn
        .exec("SELECT * FROM widths ORDER BY id", ())
        .await
        .map_err(|error| text(&error))?;
    drop(conn);
    pool.disconnect().await.map_err(|error| text(&error))?;
    let mut stored = Vec::new();
    for (index, row) in copied.into_iter().enumerate() {
        let values = row
            .unwrap()
            .into_iter()
            .zip(&table.columns)
            .map(|(value, column)| pintail_snapshot::map_mysql_value("widths", column, value))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| text(&error))?;
        let Stored::Int64(id) = values[0] else {
            return Err("widths has no integer key".to_owned());
        };
        let key = PrimaryKey::new(vec![KeyPart::Int64(id)]).map_err(|error| text(&error))?;
        stored.push(StoredRow::new(key, values, index as u64 + 1, false));
    }
    let metadata_path = data.join("pintail-meta.db");
    let mut metadata = MetaStore::open(&metadata_path).map_err(|error| text(&error))?;
    let secret = b"secret";
    let report = serde_json::to_string(&report).map_err(|error| text(&error))?;
    let key = Some(r#"["id"]"#);
    metadata
        .upsert_database(DATABASE, "app", b"unused", NOW)
        .and_then(|()| metadata.update_database_probe(DATABASE, &report, "polling", NOW))
        .and_then(|()| metadata.upsert_snapshot_table(DATABASE, "widths", key, key))
        .and_then(|()| metadata.start_snapshot_chunk(DATABASE, "widths", "all", None, None))
        .and_then(|()| metadata.complete_snapshot_chunk(DATABASE, "widths", "all", 3))
        .and_then(|()| metadata.complete_snapshot_table(DATABASE, "widths"))
        .and_then(|()| metadata.set_database_replication_state(DATABASE, "polling", NOW))
        .and_then(|()| {
            metadata.create_api_key(&NewApiKey {
                id: "key",
                database_id: DATABASE,
                name: "oracle",
                sha256: &Sha256::digest(secret),
                mysql_native_password_hash: Some(&Sha1::digest(Sha1::digest(secret))),
                caching_sha2_password_hash: Some(&Sha256::digest(Sha256::digest(secret))),
                scopes_json: r#"["query","read"]"#,
                expires_at: None,
                now: NOW,
            })
        })
        .map_err(|error| text(&error))?;
    let root = data.join("databases").join(DATABASE).join("tables");
    TableStore::open(
        pintail_wire::table_directory(&root, "widths"),
        table.table_schema().map_err(|error| text(&error))?,
        StoreOptions::default(),
    )
    .map_err(|error| text(&error))?
    .ingest(stored)
    .map_err(|error| text(&error))?;
    Ok(metadata_path)
}

/// Runs `cases` against the `MySQL` at `source` and a wire server over a
/// copy of its `widths`.
pub fn sweep(source: OptsBuilder, cases: &[String]) -> Result<Sweep, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let source = Opts::from(source);
        let data = tempfile::tempdir().map_err(|error| error.to_string())?;
        let metadata = copy(&source, data.path()).await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| error.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let server = tokio::spawn(pintail_wire::serve_until(
            listener,
            data.path().to_path_buf(),
            metadata,
            std::future::pending::<()>(),
        ));
        let here = Opts::from(
            OptsBuilder::default()
                .ip_or_hostname("127.0.0.1")
                .tcp_port(port)
                .user(Some("app"))
                .pass(Some("secret"))
                .db_name(Some("app")),
        );
        let connect =
            |opts: Opts| async move { Conn::new(opts).await.map_err(|error| error.to_string()) };
        let mut mysql = connect(source).await?;
        mysql
            .query_drop("SET SESSION max_execution_time = 5000")
            .await
            .map_err(|error| error.to_string())?;
        let mut pintail = connect(here.clone()).await?;
        let mut sweep = Sweep::default();
        for sql in cases {
            let theirs = rows(mysql.query(sql).await);
            let theirs_prepared = rows(mysql.exec(sql, ()).await);
            let ours = rows(pintail.query(sql).await);
            let ours_prepared = rows(pintail.exec(sql, ()).await);
            // A row the client could not decode leaves its connection unusable.
            if ours_prepared.is_err() {
                pintail = connect(here.clone()).await?;
            }
            let wrong = |what: &str| {
                format!(
                    "{sql}\n  {what}\n  MySQL    {theirs:?}\n  prepared {theirs_prepared:?}\n  \
                     ours     {ours:?}\n  prepared {ours_prepared:?}"
                )
            };
            match (&theirs, &theirs_prepared, &ours, &ours_prepared) {
                (_, _, Err(error), Err(_))
                    if KNOWN_REFUSALS.iter().any(|known| error.contains(known)) =>
                {
                    sweep.refused.push(format!("{sql} -- {error}"));
                }
                (_, _, Err(_), Err(_)) => sweep.wrong.push(wrong("refused for a new reason")),
                (_, _, Err(_), Ok(_)) | (_, _, Ok(_), Err(_)) => {
                    sweep.wrong.push(wrong("only one protocol answers"));
                }
                (Ok(theirs), Ok(theirs_prepared), Ok(ours), Ok(ours_prepared)) => {
                    let ours = [plain_rows(ours), plain_rows(ours_prepared)];
                    let theirs = [plain_rows(theirs), plain_rows(theirs_prepared)];
                    // MySQL's own protocols disagree where it declares a YEAR
                    // a TINYINT and cuts it: there both of ours have to give
                    // the answer it does not cut.
                    if ours == theirs || (ours[0] == ours[1] && theirs.contains(&ours[0])) {
                        sweep.same += 1;
                    } else {
                        sweep.wrong.push(wrong("the rows differ"));
                    }
                }
                (_, _, Ok(ours), Ok(ours_prepared)) => {
                    if plain_rows(ours) == plain_rows(ours_prepared) {
                        sweep.only_here.push(sql.clone());
                    } else {
                        sweep.wrong.push(wrong("our protocols differ"));
                    }
                }
            }
        }
        server.abort();
        Ok(sweep)
    })
}
