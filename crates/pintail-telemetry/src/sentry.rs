//! Sentry, spoken directly over its envelope endpoint.
//!
//! No SDK. The wire format is three newline-delimited JSON documents and one
//! header, and the SDK's value is in the integrations and context capture this
//! codebase does not use - while its cost is a dependency tree in the process
//! that has to stay running when everything else is failing.

use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    time::{Duration, Instant},
};

use crate::Event;

/// A parsed Sentry DSN.
///
/// `https://<public_key>@<host>/<project_id>`, optionally with a port and a
/// path prefix in front of the project id.
#[derive(Clone, Debug)]
pub(crate) struct Dsn {
    envelope_url: String,
    public_key: String,
}

impl Dsn {
    /// Parses a DSN.
    ///
    /// # Errors
    ///
    /// Returns a description of what was wrong. The DSN itself is never
    /// included: it carries the public key, and a startup error is copied into
    /// issue reports more often than any other line this process prints.
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        let (scheme, rest) = raw
            .split_once("://")
            .ok_or("a Sentry DSN must start with https:// or http://")?;
        if !matches!(scheme, "https" | "http") {
            return Err("a Sentry DSN must use https or http".to_owned());
        }
        let (public_key, host_and_path) = rest
            .split_once('@')
            .ok_or("a Sentry DSN must contain a public key before @")?;
        // A secret half (`key:secret@`) is legacy and ignored by modern
        // Sentry; accept it and keep only the public key.
        let public_key = public_key.split(':').next().unwrap_or_default();
        if public_key.is_empty() {
            return Err("the Sentry DSN public key is empty".to_owned());
        }
        let (host, path) = host_and_path
            .split_once('/')
            .ok_or("a Sentry DSN must end with /<project_id>")?;
        if host.is_empty() {
            return Err("the Sentry DSN host is empty".to_owned());
        }
        let path = path.trim_matches('/');
        let (prefix, project_id) = match path.rsplit_once('/') {
            Some((prefix, project)) => (format!("/{prefix}"), project),
            None => (String::new(), path),
        };
        if project_id.is_empty() || !project_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("the Sentry DSN project id must be numeric".to_owned());
        }
        Ok(Self {
            envelope_url: format!("{scheme}://{host}{prefix}/api/{project_id}/envelope/"),
            public_key: public_key.to_owned(),
        })
    }

    pub(crate) fn envelope_url(&self) -> &str {
        &self.envelope_url
    }

    /// The `X-Sentry-Auth` header value. Sentry accepts the key in a header or
    /// a query parameter; the header keeps it out of proxy access logs.
    pub(crate) fn auth_header(&self) -> String {
        format!(
            "Sentry sentry_version=7, sentry_client=pintail/{}, sentry_key={}",
            env!("CARGO_PKG_VERSION"),
            self.public_key
        )
    }
}

/// One stack frame, as Sentry wants it.
struct Frame {
    function: String,
    file: Option<String>,
    line: Option<u32>,
}

/// Parses a `std::backtrace::Backtrace` rendering into frames.
///
/// The format is stable enough in practice to be worth parsing: an unparsed
/// backtrace in a message field is a wall of text, while frames give Sentry
/// grouping, a readable stack and the file and line to click through to.
///
/// Anything unrecognised is skipped rather than guessed at. The raw text is
/// attached separately regardless, so a format change degrades to what the
/// text-only version would have given rather than losing the crash.
fn parse_backtrace(rendered: &str) -> Vec<Frame> {
    let mut frames = Vec::new();
    for line in rendered.lines() {
        let trimmed = line.trim();
        if let Some((index, symbol)) = trimmed.split_once(": ")
            && index.bytes().all(|byte| byte.is_ascii_digit())
            && !index.is_empty()
        {
            frames.push(Frame {
                function: symbol.trim().to_owned(),
                file: None,
                line: None,
            });
        } else if let Some(location) = trimmed.strip_prefix("at ")
            && let Some(frame) = frames.last_mut()
        {
            // `at /path/to/file.rs:120:9` - the column is not used.
            let mut parts = location.rsplitn(3, ':');
            let column_or_line = parts.next().unwrap_or_default();
            let line_or_file = parts.next().unwrap_or_default();
            let remainder = parts.next().unwrap_or_default();
            if remainder.is_empty() {
                frame.file = Some(location.to_owned());
            } else {
                frame.file = Some(remainder.to_owned());
                frame.line = line_or_file
                    .parse()
                    .ok()
                    .or_else(|| column_or_line.parse().ok());
            }
        }
    }
    frames
}

/// Whether Sentry receives this event at all: a panic, anything that
/// carries a report, and an error line that somehow carries none.
pub(crate) fn forwarded(event: &Event) -> bool {
    event.fatal || event.report.is_some() || event.level == pintail_log::ERROR
}

/// How often one cause may send an error event. Repeats in between are
/// counted, and the next event that is sent carries the count.
const ERROR_INTERVAL: Duration = Duration::from_secs(10);

/// The same for warnings and info: these are counted rather than paged on,
/// so a client stuck retrying a bad handshake costs one event in ten
/// minutes, not one per attempt.
const NOTICE_INTERVAL: Duration = Duration::from_secs(600);

/// Holds back repeats of one cause, keyed by its grouping. A panic is never
/// held back.
#[derive(Default)]
pub(crate) struct Limiter {
    last: HashMap<Vec<String>, (Instant, u64)>,
}

impl Limiter {
    /// Whether `event` is sent now; if so, how many repeats of its cause
    /// were held back since the last one sent.
    pub(crate) fn admit(&mut self, event: &Event, now: Instant) -> Option<u64> {
        let Some(report) = event.report.as_ref().filter(|_| !event.fatal) else {
            return Some(0);
        };
        let interval = if report.level() == pintail_log::ERROR {
            ERROR_INTERVAL
        } else {
            NOTICE_INTERVAL
        };
        match self.last.entry(report.grouping()) {
            Entry::Vacant(entry) => {
                entry.insert((now, 0));
                Some(0)
            }
            Entry::Occupied(mut entry) => {
                let (sent, held) = entry.get_mut();
                if now.duration_since(*sent) < interval {
                    *held += 1;
                    None
                } else {
                    let suppressed = *held;
                    *entry.get_mut() = (now, 0);
                    Some(suppressed)
                }
            }
        }
    }
}

/// What an error line without a report is filed as. Its text is the local
/// log's, so it is withheld rather than guessed safe.
const WITHHELD: &str = "an error was logged without a report; its text stays in the node's log";

/// Builds the JSON body of a Sentry envelope for one event.
///
/// A panic carries its message and stack. Anything else carries only its
/// [`pintail_log::Report`]: the line itself never leaves through here.
pub(crate) fn envelope(
    event: &Event,
    context: &BTreeMap<String, String>,
    environment: &str,
    suppressed: u64,
) -> String {
    let event_id = event.id.clone();
    let timestamp = event.at.to_rfc3339();
    let level = match (&event.report, event.fatal) {
        (_, true) => "fatal",
        (Some(report), false) => match report.level() {
            pintail_log::ERROR => "error",
            pintail_log::WARN => "warning",
            _ => "info",
        },
        (None, false) => "error",
    };
    let mut tags = context.clone();
    tags.insert("environment".to_owned(), environment.to_owned());
    let (message, fingerprint) = match (&event.report, event.fatal) {
        (_, true) => (event.message.clone(), None),
        (Some(report), false) => {
            tags.insert("code".to_owned(), report.code().to_owned());
            if let Some(kind) = report.kind_name() {
                tags.insert("kind".to_owned(), kind.to_owned());
            }
            if !report.module_name().is_empty() {
                tags.insert("module".to_owned(), report.module_name().to_owned());
            }
            (report.summary().to_owned(), Some(report.grouping()))
        }
        (None, false) => (
            WITHHELD.to_owned(),
            Some(vec!["unclassified".to_owned(), "withheld".to_owned()]),
        ),
    };

    let mut payload = serde_json::json!({
        "event_id": event_id,
        "timestamp": timestamp,
        "platform": "other",
        "level": level,
        "logger": "pintail",
        "release": context.get("release"),
        "environment": environment,
        "server_name": context.get("server_name"),
        "message": { "formatted": message },
        "tags": tags,
    });
    if let Some(fingerprint) = fingerprint {
        payload["fingerprint"] = serde_json::json!(fingerprint);
    }
    if let Some(report) = &event.report
        && !report.fields().is_empty()
    {
        let fields = report
            .fields()
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    pintail_log::Value::U64(number) => serde_json::json!(number),
                    pintail_log::Value::I64(number) => serde_json::json!(number),
                    pintail_log::Value::F64(number) => serde_json::json!(number),
                    pintail_log::Value::Bool(flag) => serde_json::json!(flag),
                    other => serde_json::json!(other.to_string()),
                };
                ((*name).to_owned(), value)
            })
            .collect::<serde_json::Map<_, _>>();
        payload["extra"] = serde_json::Value::Object(fields);
    }
    if suppressed > 0 {
        payload["extra"]["suppressed"] = serde_json::json!(suppressed);
    }

    if let Some(backtrace) = &event.backtrace {
        // Sentry renders frames oldest-first; a Rust backtrace is
        // newest-first, so the order is reversed here rather than in the
        // parser, which stays a faithful reading of the input.
        let frames = parse_backtrace(backtrace)
            .into_iter()
            .rev()
            .map(|frame| {
                serde_json::json!({
                    "function": frame.function,
                    "filename": frame.file,
                    "lineno": frame.line,
                    // Frames inside this workspace are the ones worth showing
                    // expanded; std and backtrace internals are noise.
                    "in_app": frame.file.as_deref().is_some_and(|file| {
                        file.contains("/crates/pintail") || file.starts_with("crates/pintail")
                    }),
                })
            })
            .collect::<Vec<_>>();
        payload["exception"] = serde_json::json!({
            "values": [{
                "type": if event.fatal { "panic" } else { "error" },
                "value": event.message,
                "stacktrace": { "frames": frames },
            }]
        });
        // Kept alongside the parsed frames: if the rendering ever changes
        // shape, this is what makes the report still actionable.
        payload["extra"] = serde_json::json!({ "backtrace": backtrace });
    }

    let header = serde_json::json!({ "event_id": event_id, "sent_at": timestamp });
    let item = serde_json::json!({ "type": "event", "content_type": "application/json" });
    format!("{header}\n{item}\n{payload}\n")
}

#[cfg(test)]
mod tests {
    use super::{Dsn, Limiter, envelope, forwarded, parse_backtrace};
    use crate::Event;
    use pintail_log::Report;
    use std::{
        collections::BTreeMap,
        time::{Duration, Instant},
    };

    /// Names an invented deployment would hold: none may reach Sentry.
    const IDENTIFIERS: [&str; 7] = [
        "shop_prod",
        "orders",
        "customer_email",
        "db_7f3a9c",
        "reporting-key",
        "SELECT customer_email FROM orders",
        "NoKxGroupsInCommon",
    ];

    fn event(level: u8, report: Option<Report>) -> Event {
        Event {
            id: "0".repeat(32),
            at: chrono::Utc::now(),
            level,
            // The local line, naming everything.
            message: "wire query failed db=shop_prod key=reporting-key db_7f3a9c table=orders \
                      Unknown column 'customer_email': SELECT customer_email FROM orders \
                      peer is incompatible: NoKxGroupsInCommon"
                .to_owned(),
            backtrace: None,
            fatal: false,
            report,
            delivered: None,
        }
    }

    fn payload(event: &Event) -> serde_json::Value {
        let mut context = BTreeMap::new();
        context.insert("release".to_owned(), "0.1.8".to_owned());
        context.insert("server_name".to_owned(), "node".to_owned());
        let body = envelope(event, &context, "staging", 0);
        serde_json::from_str(body.lines().nth(2).expect("an event item")).expect("json")
    }

    #[test]
    fn a_payload_carries_no_identifier_from_its_line() {
        let reports = [
            Report::new(
                pintail_log::ERROR,
                "wire.query_failed",
                "a statement failed",
            )
            .kind("internal")
            .hashed("statement", "SELECT customer_email FROM orders")
            .hashed("database", "db_7f3a9c"),
            Report::new(pintail_log::WARN, "wire.timeout", "a statement timed out")
                .field("elapsed_ms", Duration::from_secs(30)),
            Report::new(pintail_log::INFO, "tls.handshake", "a TLS handshake failed")
                .kind("peer_incompatible"),
            Report::new(
                pintail_log::ERROR,
                "schema.quarantine",
                "table quarantined db={} table={}: {reason}",
            ),
            Report::recovered("cdc.reconnect", Duration::from_secs(9)),
            Report::unclassified(
                "cdc reconnect db={database_id} reason={error}",
                "pintail_cdc",
            ),
        ];
        for report in reports {
            let code = report.code().to_owned();
            let grouping = report.grouping();
            let sent = payload(&event(report.level(), Some(report)));
            let text = sent.to_string();
            for identifier in IDENTIFIERS {
                assert!(
                    !text.contains(identifier),
                    "{code} sent {identifier}: {text}"
                );
            }
            assert_eq!(sent["environment"], "staging");
            assert_eq!(sent["tags"]["code"], code.as_str());
            assert_eq!(sent["fingerprint"], serde_json::json!(grouping));
        }
    }

    #[test]
    fn repeats_of_one_cause_are_held_back_and_counted() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let timeout = || {
            event(
                pintail_log::WARN,
                Some(Report::new(pintail_log::WARN, "wire.timeout", "timed out")),
            )
        };
        assert_eq!(limiter.admit(&timeout(), start), Some(0));
        assert_eq!(
            limiter.admit(&timeout(), start + Duration::from_secs(1)),
            None
        );
        assert_eq!(
            limiter.admit(&timeout(), start + Duration::from_secs(2)),
            None
        );
        // Another cause is not held back by the first.
        let failed = event(
            pintail_log::ERROR,
            Some(Report::new(
                pintail_log::ERROR,
                "wire.query_failed",
                "failed",
            )),
        );
        assert_eq!(
            limiter.admit(&failed, start + Duration::from_secs(2)),
            Some(0)
        );
        assert_eq!(
            limiter.admit(&failed, start + Duration::from_secs(13)),
            Some(0)
        );
        // Past the interval the next one goes, carrying the count.
        assert_eq!(
            limiter.admit(&timeout(), start + Duration::from_secs(601)),
            Some(2)
        );
        // Errors without a report and panics are never held back.
        let uncoded = event(pintail_log::ERROR, None);
        assert_eq!(limiter.admit(&uncoded, start), Some(0));
        assert_eq!(limiter.admit(&uncoded, start), Some(0));
    }

    #[test]
    fn levels_follow_the_report_and_an_uncoded_error_is_withheld() {
        let warning = payload(&event(
            pintail_log::WARN,
            Some(Report::new(
                pintail_log::WARN,
                "wire.timeout",
                "a statement timed out",
            )),
        ));
        assert_eq!(warning["level"], "warning");
        let recovered = payload(&event(
            pintail_log::INFO,
            Some(Report::recovered("cdc.reconnect", Duration::from_secs(3))),
        ));
        assert_eq!(recovered["level"], "info");
        assert_eq!(recovered["extra"]["after_ms"], 3000);

        let uncoded = event(pintail_log::ERROR, None);
        assert!(forwarded(&uncoded));
        let sent = payload(&uncoded).to_string();
        for identifier in IDENTIFIERS {
            assert!(
                !sent.contains(identifier),
                "withheld line sent {identifier}"
            );
        }
        // A plain info or warn line is the local log's business only.
        assert!(!forwarded(&event(pintail_log::WARN, None)));
        assert!(!forwarded(&event(pintail_log::INFO, None)));
    }

    #[test]
    fn a_dsn_becomes_an_envelope_url() {
        let dsn = Dsn::parse("https://abc123@o1.ingest.sentry.io/456").expect("valid DSN");
        assert_eq!(
            dsn.envelope_url(),
            "https://o1.ingest.sentry.io/api/456/envelope/"
        );
        assert!(dsn.auth_header().contains("sentry_key=abc123"));
    }

    #[test]
    fn a_path_prefix_is_preserved() {
        let dsn = Dsn::parse("https://key@sentry.example.com/prefix/42").expect("valid DSN");
        assert_eq!(
            dsn.envelope_url(),
            "https://sentry.example.com/prefix/api/42/envelope/"
        );
    }

    #[test]
    fn malformed_dsns_are_refused_without_echoing_them() {
        for raw in [
            "",
            "not-a-url",
            "https://sentry.example.com/42",
            "https://key@sentry.example.com",
            "https://key@sentry.example.com/not-numeric",
            "ftp://key@sentry.example.com/42",
        ] {
            let error = Dsn::parse(raw).expect_err("must be refused");
            assert!(
                !error.contains(raw) || raw.is_empty(),
                "the error echoed the DSN: {error}",
            );
        }
    }

    #[test]
    fn backtrace_frames_carry_their_file_and_line() {
        let rendered = "   0: pintail_cdc::stream::run\n             at ./crates/pintail-cdc/src/lib.rs:412:9\n   1: core::ops::function::FnOnce::call_once\n";
        let frames = parse_backtrace(rendered);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].function, "pintail_cdc::stream::run");
        assert_eq!(
            frames[0].file.as_deref(),
            Some("./crates/pintail-cdc/src/lib.rs")
        );
        assert_eq!(frames[0].line, Some(412));
        assert_eq!(frames[1].line, None);
    }
}
