//! Source connection strings as operators actually hold them.

use mysql_async::{Conn, Opts, OptsBuilder, Pool, prelude::Queryable as _};

/// Query parameters that belong to a client driver rather than to the
/// connection, and that Pintail therefore ignores.
///
/// These configure how a driver decodes or batches on its own side - node
/// `mysql2` spells them this way - so they say nothing about how Pintail
/// should talk to the source. `mysql_async` does not recognise them and
/// refuses the whole URL, which meant an operator could not paste the
/// connection string their application already uses: one deployment reported
/// building its pools "from parsed connection-string components with the
/// query parameters dropped", which is that refusal seen from outside.
const CLIENT_ONLY_PARAMETERS: &[&str] = &[
    "multiplestatements",
    "datestrings",
    "supportbignumbers",
    "bignumberstrings",
    "decimalnumbers",
    "typecast",
    "rowsasarray",
    "namedplaceholders",
    "nestrables",
    "timezone",
    "charset",
    "debug",
    "trace",
    "insecureauth",
    "connectionlimit",
    "queuelimit",
    "waitforconnections",
    "enablekeepalive",
    "keepaliveinitialdelay",
    "maxpreparedstatements",
    "dateformat",
    "flags",
];

/// What every session at a source is set to before anything is read in it.
///
/// A server answers in its own defaults otherwise: `?` for a character its
/// character set lacks, in rows as in the names and types of columns, and a
/// `TIMESTAMP` in its own time zone, where the binary log has UTC. The driver
/// does ask for utf8mb4 when it connects, but the pool resets a connection
/// before it hands it out again, and that restores the server's defaults.
/// Set up here, it is set again after each reset. Statements of their own: a
/// proxy that follows a session's settings can fail to read them in one.
///
/// The last undoes what a server's settings do to reads. Under one of the
/// modes `sql_mode` can hold, a `CHAR` comes back padded to its full length:
/// that one goes. The others stay, because a virtual column is computed at
/// each read in the mode of the session that reads it, and can fail in
/// another than the one it was made for. A limit on how long a statement runs
/// cuts a long copy off each time it is tried. It has another name on either
/// server, and neither knows the other's: `MySQL` runs the text of the first
/// comment and `MariaDB` that of the second.
const SESSION: [&str; 3] = [
    "SET NAMES utf8mb4",
    "SET time_zone = '+00:00'",
    "SET /*!50708 max_execution_time = 0, */ /*M!100101 max_statement_time = 0, */ \
     sql_mode = REPLACE(@@sql_mode, 'PAD_CHAR_TO_FULL_LENGTH', '')",
];

/// What a source's own defaults would have made of the values read from it:
/// releases before 0.1.8 read in them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SourceDefaults {
    /// Its sessions start in another time zone than UTC.
    pub(crate) other_zone: bool,
    /// The character set its sessions start in, where that lacks characters.
    pub(crate) other_charset: Option<String>,
}

impl SourceDefaults {
    /// A session's own time zone, what the host calls its zone, and the
    /// character set the session receives in.
    fn of(zone: &str, system_zone: &str, charset: &str) -> Self {
        let zone = if zone.eq_ignore_ascii_case("SYSTEM") {
            system_zone
        } else {
            zone
        };
        // By name: London is at UTC today, and was not in summer.
        let utc = [
            "UTC",
            "Etc/UTC",
            "Universal",
            "Etc/Universal",
            "Zulu",
            "Etc/Zulu",
            "+00:00",
            "-00:00",
        ];
        Self {
            other_zone: !utc.iter().any(|name| name.eq_ignore_ascii_case(zone)),
            other_charset: (!charset.eq_ignore_ascii_case("utf8mb4"))
                .then(|| charset.to_ascii_lowercase()),
        }
    }

    /// Where nothing could be learned: a comparison or an advice too many
    /// costs less than one too few.
    fn unknown() -> Self {
        Self::of("unknown", "unknown", "unknown")
    }

    fn or(self, other: Self) -> Self {
        Self {
            other_zone: self.other_zone || other.other_zone,
            other_charset: self.other_charset.or(other.other_charset),
        }
    }

    pub(crate) const fn agree(&self) -> bool {
        !self.other_zone && self.other_charset.is_none()
    }
}

fn as_set_up(zone: &str, charset: &str, mode: &str) -> Result<(), String> {
    if mode.contains("PAD_CHAR_TO_FULL_LENGTH") {
        return Err(format!(
            "the source, or a proxy before it, accepted \"{}\" and still answers in sql_mode \
             {mode}: a CHAR read there is padded with spaces it does not hold",
            SESSION[2]
        ));
    }
    if zone == "+00:00" && charset.eq_ignore_ascii_case("utf8mb4") {
        return Ok(());
    }
    Err(format!(
        "the source, or a proxy before it, accepted \"{}\" and still answers in time zone \
         {zone} and character set {charset}: values read there would be stored wrong",
        SESSION[..2].join("; ")
    ))
}

/// Makes sure that a session is the one that was set up. A source that
/// cannot be reached is no reason to refuse it: what the caller does next
/// meets the same fault and reports it.
async fn check_session(pool: &Pool) -> Result<(), String> {
    let asked = async {
        pool.get_conn()
            .await?
            .query_first::<(Option<String>, Option<String>, Option<String>), _>(
                "SELECT @@session.time_zone, @@session.character_set_results, @@session.sql_mode",
            )
            .await
    };
    match asked.await {
        Ok(Some((zone, charset, mode))) => as_set_up(
            zone.as_deref().unwrap_or("NULL"),
            charset.as_deref().unwrap_or("NULL"),
            mode.as_deref().unwrap_or_default(),
        ),
        Err(error) if pintail_probe::source_unavailable(&error) => Ok(()),
        Ok(None) => Err("the source did not say what a session of ours reads in".to_owned()),
        Err(error) => Err(format!(
            "the source did not say what a session of ours reads in: {error}"
        )),
    }
}

/// Said once: it is asked again with every polling cycle.
static RESET_REFUSED: std::sync::Once = std::sync::Once::new();

/// How long the source may take to say it. After that the next cycle asks
/// again, as where it gives no connection.
const DEFAULTS_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

/// What a session has that nobody set up, as every one was before 0.1.8:
/// asked of a connection of its own, as it comes and again after the reset a
/// pool does, because a server can be told to prepare the first and not the
/// second. `None` when the source gives no connection for it, or it breaks:
/// the next cycle asks again.
pub(crate) async fn source_defaults(
    source: &pintail_cdc::Source,
) -> Result<Option<SourceDefaults>, String> {
    tokio::time::timeout(DEFAULTS_WITHIN, defaults_of(source))
        .await
        .unwrap_or(Ok(None))
}

async fn defaults_of(source: &pintail_cdc::Source) -> Result<Option<SourceDefaults>, String> {
    let Ok(mut connection) = source.plain_connection().await else {
        return Ok(None);
    };
    let Some(fresh) = session_of(&mut connection).await else {
        return Ok(None);
    };
    if let Err(error) = connection.reset().await {
        if pintail_probe::source_unavailable(&error) {
            return Ok(None);
        }
        // The pool opens a new connection where a reset is refused, so what a
        // fresh one has is all that was ever read in.
        RESET_REFUSED.call_once(|| {
            pintail_log::log_warn!(
                "the source refuses to reset a connection ({error}); its defaults are taken from \
                 a new one"
            );
        });
        return Ok(Some(fresh));
    }
    let Some(reset) = session_of(&mut connection).await else {
        return Ok(None);
    };
    let _ = connection.disconnect().await;
    // The reset one has the server's character set, which the driver did not
    // ask for: the more telling of the two.
    Ok(Some(reset.or(fresh)))
}

/// `None` when the connection broke: that says nothing about the source.
async fn session_of(connection: &mut Conn) -> Option<SourceDefaults> {
    // As bytes: a host can call its zone by a name in no encoding of ours,
    // and a value the driver cannot convert is a panic.
    let asked = connection
        .query_first::<(Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>), _>(
            "SELECT @@session.time_zone, @@system_time_zone, @@session.character_set_results",
        )
        .await;
    match asked {
        Ok(Some((zone, system_zone, charset))) => {
            let text = |value: Option<Vec<u8>>| {
                value.map_or_else(
                    || "unknown".to_owned(),
                    |value| String::from_utf8_lossy(&value).into_owned(),
                )
            };
            Some(SourceDefaults::of(
                &text(zone),
                &text(system_zone),
                &text(charset),
            ))
        }
        Err(error) if pintail_probe::source_unavailable(&error) => None,
        _ => Some(SourceDefaults::unknown()),
    }
}

/// Opens the connections to a source. Everything read from one goes through
/// a pool made here, and none is handed out whose sessions are not as they
/// were set up.
///
/// # Errors
///
/// Returns why the DSN cannot be read, or that the source, or a proxy before
/// it, takes [`SESSION`] and ignores it.
pub(crate) async fn source_pool(dsn: &str) -> Result<Pool, String> {
    let opts = source_opts(dsn).map_err(|error| format!("invalid MySQL DSN: {error}"))?;
    let pool = Pool::new(opts);
    check_session(&pool).await?;
    Ok(pool)
}

/// Parses a source DSN, ignoring parameters that only configure a client
/// driver.
///
/// Anything else unrecognised still fails. Dropping every unknown parameter
/// would silently swallow a misspelled one that matters - `require_ssl` typed
/// as `requiressl` would connect in plaintext while the operator believed
/// otherwise - so only names known to be client-side are removed.
///
/// # Errors
///
/// Returns the underlying parse failure, with the ignored parameters named so
/// the caller can say what it dropped.
pub(crate) fn source_opts(dsn: &str) -> Result<Opts, String> {
    // Here too, for a caller that is not the server binary.
    crate::install_tls_provider();
    let opts = match Opts::from_url(dsn) {
        Ok(opts) => opts,
        Err(error) => {
            let (stripped, dropped) = strip_client_parameters(dsn);
            if dropped.is_empty() {
                return Err(error.to_string());
            }
            Opts::from_url(&stripped).map_err(|error| error.to_string())?
        }
    };
    let opts = Opts::from(OptsBuilder::from_opts(opts).setup(SESSION.to_vec()));
    // A binlog event is bounded by the source's replication packet limit, not
    // its client one: a large row event arrives bigger than the
    // max_allowed_packet a connection otherwise adopts from the server, and the
    // stream failed on it. Read up to the largest packet the protocol allows,
    // as a replica does, unless the DSN names its own limit.
    if opts.max_allowed_packet().is_some() {
        return Ok(opts);
    }
    Ok(OptsBuilder::from_opts(opts)
        .max_allowed_packet(Some(MAX_PACKET_BYTES))
        .into())
}

/// The largest packet the `MySQL` protocol carries, 1 GiB.
const MAX_PACKET_BYTES: usize = 1 << 30;

/// Returns the DSN without its client-only parameters, and the names removed.
fn strip_client_parameters(dsn: &str) -> (String, Vec<String>) {
    let Some((base, query)) = dsn.split_once('?') else {
        return (dsn.to_owned(), Vec::new());
    };
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let name = pair.split_once('=').map_or(pair, |(name, _)| name);
        if CLIENT_ONLY_PARAMETERS.contains(&name.to_ascii_lowercase().as_str()) {
            dropped.push(name.to_owned());
        } else {
            kept.push(pair);
        }
    }
    let rebuilt = if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    (rebuilt, dropped)
}

#[cfg(test)]
mod tests {
    use super::{source_opts, strip_client_parameters};

    #[test]
    fn a_source_connection_reads_packets_as_large_as_a_replica_does() {
        let opts = source_opts("mysql://app:secret@127.0.0.1:3306/app").expect("parses");
        assert_eq!(opts.max_allowed_packet(), Some(1 << 30));
        let named = source_opts("mysql://app:secret@127.0.0.1:3306/app?max_allowed_packet=4194304")
            .expect("parses");
        assert_eq!(named.max_allowed_packet(), Some(4_194_304));
        for opts in [opts, named] {
            assert_eq!(opts.setup(), super::SESSION);
        }
    }

    #[test]
    fn a_session_that_did_not_take_its_settings_is_refused() {
        assert!(super::as_set_up("+00:00", "utf8mb4", "").is_ok());
        for (zone, charset) in [("SYSTEM", "utf8mb4"), ("+00:00", "latin1")] {
            let refused = super::as_set_up(zone, charset, "").expect_err("must refuse");
            assert!(
                refused.contains(zone) && refused.contains(charset),
                "{refused}"
            );
        }
        let mode = "STRICT_TRANS_TABLES,PAD_CHAR_TO_FULL_LENGTH";
        let refused = super::as_set_up("+00:00", "utf8mb4", mode).expect_err("must refuse");
        assert!(refused.contains(mode), "{refused}");
    }

    #[test]
    fn a_source_in_utc_and_utf8mb4_agrees_and_no_other_does() {
        let of = super::SourceDefaults::of;
        for zone in ["UTC", "Etc/UTC", "Universal", "zulu", "+00:00", "-00:00"] {
            assert!(of(zone, "IST", "utf8mb4").agree(), "{zone}");
            assert!(of("SYSTEM", zone, "utf8mb4").agree(), "{zone}");
        }
        // London's winter time is not what its summer rows were read in.
        for zone in ["IST", "GMT", "Europe/London", "Europe/Berlin", "+05:30"] {
            assert!(of(zone, "UTC", "utf8mb4").other_zone, "{zone}");
            assert!(of("SYSTEM", zone, "utf8mb4").other_zone, "{zone}");
        }
        // Three bytes hold no emoji.
        for charset in ["utf8mb3", "latin1"] {
            let defaults = of("+00:00", "UTC", charset);
            assert_eq!(defaults.other_charset.as_deref(), Some(charset));
        }
        assert!(!super::SourceDefaults::unknown().agree());
        // Either of the two sessions is enough.
        let agree = of("UTC", "UTC", "utf8mb4");
        assert!(!agree.clone().or(of("UTC", "UTC", "latin1")).agree());
        assert!(!of("+05:30", "UTC", "utf8mb4").or(agree).agree());
    }

    /// A session opened elsewhere would read a source in the server's own
    /// character set and time zone, and nothing about the answer shows it. The
    /// guard opens its own to the address, and with the settings, of one that
    /// was opened here.
    #[test]
    fn no_other_code_opens_a_connection_to_a_source() {
        fn walk(directory: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(directory).expect("a source directory") {
                let path = entry.expect("a directory entry").path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs")
                    && !path.ends_with("pintail-api/src/dsn.rs")
                    && !path.ends_with("pintail-cdc/src/guard.rs")
                {
                    let mut text = std::fs::read_to_string(&path).expect("a source file");
                    // One look at a log file, by the options of a connection that
                    // was opened here, and that is given back to no pool.
                    if path.ends_with("pintail-snapshot/src/lib.rs") {
                        text = text.replacen("mysql_async::Conn::new(opts.clone())", "", 1);
                    }
                    for opened in [
                        "Pool::new(",
                        "Pool::from_url(",
                        "Conn::new(",
                        "Conn::from_url(",
                    ] {
                        if text.contains("mysql_async") && text.contains(opened) {
                            found.push(format!("{}: {opened}", path.display()));
                        }
                    }
                }
            }
        }
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the crates directory");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(crates).expect("the crates directory") {
            let source = entry.expect("a crate").path().join("src");
            if source.is_dir() {
                walk(&source, &mut found);
            }
        }
        assert!(found.is_empty(), "use dsn::source_pool: {found:?}");
    }

    /// A connection string as an application typically holds it.
    const REPORTED: &str =
        "mysql://root:root@127.0.0.1:3306/app_main?multipleStatements=true&dateStrings=date";

    #[test]
    fn a_connection_string_from_the_application_parses() {
        let opts = source_opts(REPORTED).expect("client-only parameters must not refuse the DSN");
        assert_eq!(opts.db_name(), Some("app_main"));
        assert_eq!(opts.ip_or_hostname(), "127.0.0.1");
        assert_eq!(opts.tcp_port(), 3306);
        assert_eq!(opts.user(), Some("root"));
    }

    #[test]
    fn parameters_the_connection_needs_are_kept() {
        let (stripped, dropped) = strip_client_parameters(
            "mysql://h/db?multipleStatements=true&require_ssl=true&dateStrings=date",
        );
        assert_eq!(stripped, "mysql://h/db?require_ssl=true");
        assert_eq!(dropped, vec!["multipleStatements", "dateStrings"]);
    }

    #[test]
    fn an_unrecognised_parameter_still_fails() {
        // A misspelled require_ssl must not be silently dropped: the operator
        // would believe the connection is encrypted when it is not.
        let error = source_opts("mysql://h/db?requiressl=true").expect_err("must reject");
        assert!(error.contains("requiressl"), "unexpected error: {error}");
    }

    #[test]
    fn a_dsn_without_parameters_is_untouched() {
        let (stripped, dropped) = strip_client_parameters("mysql://root@h:3306/db");
        assert_eq!(stripped, "mysql://root@h:3306/db");
        assert!(dropped.is_empty());
    }
}
