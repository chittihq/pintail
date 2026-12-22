//! How the wire surface's failures are filed with the error tracker.
//!
//! Each failure class gets a stable code, and a client's own mistake gets
//! none: a statement naming a table that does not exist, a syntax error, a
//! client whose TLS settings do not overlap ours are answered to that client
//! and written to the local log, not raised as the server's errors. What a
//! report forwards is the code, a coarse kind and hashes; the database name,
//! the key and the statement stay in the local line beside it.

use std::io;

use pintail_log::{ERROR, INFO, Report, WARN};

use crate::QueryError;
use crate::interruption::InterruptCause;

/// The report for a failed statement, or `None` when the failure is the
/// client's own mistake: an unknown database, table or column, a syntax
/// error, a value the statement's types refuse. Those are the client's to
/// see, in its error packet, and the local log's at info.
///
/// `cause` is why an interrupted statement stopped, where that is known: one
/// killed on request did not run past a limit.
///
/// The caller adds what identifies the statement, as hashes.
pub(crate) fn query_failure(error: &QueryError, cause: Option<InterruptCause>) -> Option<Report> {
    let report = match error {
        QueryError::DatabaseNotFound | QueryError::Rejected { .. } => return None,
        QueryError::Invalid(message) => {
            let message = message.to_ascii_lowercase();
            if !(message.contains("unsupported") || message.contains("not supported")) {
                return None;
            }
            Report::new(
                WARN,
                "wire.unsupported",
                "a statement used something Pintail does not support",
            )
        }
        QueryError::NotReady(_) => Report::new(
            WARN,
            "wire.not_ready",
            "a statement reached a replica that was not ready",
        ),
        QueryError::Internal(_) => {
            Report::new(ERROR, "wire.query_failed", "the engine failed a statement")
                .kind("internal")
        }
        QueryError::Interrupted => match cause {
            None | Some(InterruptCause::Timeout) => Report::new(
                WARN,
                "wire.timeout",
                "a statement ran past its execution time limit",
            ),
            Some(cause) => Report::new(
                WARN,
                "wire.cancelled",
                "a statement was cancelled before it finished",
            )
            .kind(cause.as_str()),
        },
        QueryError::Overloaded => Report::new(
            WARN,
            "wire.overloaded",
            "a statement was refused at the concurrency limit",
        ),
    };
    Some(report.module(module_path!()))
}

/// The coarse class of a TLS handshake failure, when `error` is one.
fn tls_failure(error: &io::Error) -> Option<&'static str> {
    use tokio_rustls::rustls::Error;
    let error = error.get_ref()?.downcast_ref::<Error>()?;
    Some(match error {
        Error::PeerIncompatible(_) => "peer_incompatible",
        Error::PeerMisbehaved(_) => "peer_misbehaved",
        Error::AlertReceived(_) => "alert_received",
        Error::InappropriateMessage { .. } | Error::InappropriateHandshakeMessage { .. } => {
            "unexpected_message"
        }
        Error::InvalidCertificate(_) | Error::NoCertificatesPresented => "certificate",
        Error::DecryptError => "decrypt",
        _ => "other",
    })
}

/// One word for an I/O error's kind.
const fn io_kind(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::InvalidData => "invalid_data",
        io::ErrorKind::InvalidInput => "invalid_input",
        io::ErrorKind::TimedOut => "timed_out",
        io::ErrorKind::WouldBlock => "would_block",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::OutOfMemory => "out_of_memory",
        io::ErrorKind::Interrupted => "interrupted",
        _ => "other",
    }
}

/// The report for a wire connection that ended in an I/O failure the peer
/// did not cause by hanging up, or `None` when it stays in the local log.
///
/// A TLS handshake that failed is filed at info as `tls.handshake`: it is
/// almost always a client whose TLS settings share nothing with ours, which
/// that client sees and an operator may want counted, but which is not this
/// server failing. A client that never finished its handshake is the same
/// and is not reported. Anything else is `wire.connection_failed`.
fn connection_report(error: &io::Error) -> Option<Report> {
    let report = if let Some(kind) = tls_failure(error) {
        Report::new(INFO, "tls.handshake", "a client's TLS handshake failed").kind(kind)
    } else if error.kind() == io::ErrorKind::TimedOut {
        return None;
    } else {
        Report::new(ERROR, "wire.connection_failed", "a wire connection failed")
            .kind(io_kind(error.kind()))
    };
    Some(report.module(module_path!()))
}

/// Logs a failed wire connection, reporting it per [`connection_report`].
pub(crate) fn connection_failure(error: &io::Error) {
    let line = format!("wire connection failed ({:?}): {error}", error.kind());
    match connection_report(error) {
        Some(report) => report.emit(&line),
        None => pintail_log::log_info!("{line}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use pintail_log::{ERROR, INFO, Report, WARN};
    use tokio_rustls::rustls;

    use super::{connection_report, query_failure};
    use crate::interruption::InterruptCause;
    use crate::{QueryError, SqlRejection};

    /// What an invented deployment would put in its errors: none of it may
    /// be in a report.
    const IDENTIFIERS: [&str; 6] = [
        "shop_prod",
        "orders",
        "customer_email",
        "db_7f3a9c",
        "SELECT customer_email FROM orders WHERE id = ?",
        "reporting-key",
    ];

    fn finish(report: Report) -> Report {
        // What `record_query` adds.
        report
            .hashed("statement", IDENTIFIERS[4])
            .hashed("database", IDENTIFIERS[3])
    }

    #[test]
    fn client_mistakes_are_not_reported() {
        for error in [
            QueryError::DatabaseNotFound,
            QueryError::Rejected {
                rejection: SqlRejection::UnknownTable,
                message: "Table 'shop_prod.orders' doesn't exist".to_owned(),
            },
            QueryError::Rejected {
                rejection: SqlRejection::UnknownDatabase,
                message: "Unknown database 'shop_prod'".to_owned(),
            },
            QueryError::Rejected {
                rejection: SqlRejection::UnknownColumn,
                message: "Unknown column 'customer_email' in 'field list'".to_owned(),
            },
            QueryError::Invalid("You have an error in your SQL syntax near 'orders'".to_owned()),
        ] {
            assert!(
                query_failure(&error, None).is_none(),
                "{error:?} was reported"
            );
        }
    }

    #[test]
    fn every_reported_class_has_a_code_and_carries_no_identifier() {
        let timeout = Some(InterruptCause::Timeout);
        let cancelled = Some(InterruptCause::Cancelled);
        let memory = Some(InterruptCause::MemoryPressure);
        let cases = [
            (
                QueryError::Internal("decoding column customer_email of orders failed".to_owned()),
                None,
                "wire.query_failed",
                ERROR,
            ),
            (QueryError::Interrupted, timeout, "wire.timeout", WARN),
            (QueryError::Interrupted, cancelled, "wire.cancelled", WARN),
            // One code, but an issue of its own: nobody asked for it.
            (QueryError::Interrupted, memory, "wire.cancelled", WARN),
            (QueryError::Overloaded, None, "wire.overloaded", WARN),
            (
                QueryError::NotReady("shop_prod is still copying orders".to_owned()),
                None,
                "wire.not_ready",
                WARN,
            ),
            (
                QueryError::Invalid(
                    "unsupported expression: customer_email SOUNDS LIKE x".to_owned(),
                ),
                None,
                "wire.unsupported",
                WARN,
            ),
        ];
        let mut codes = Vec::new();
        for (error, cause, code, level) in cases {
            let report = finish(query_failure(&error, cause).expect("reported"));
            assert_eq!(report.code(), code);
            assert_eq!(report.level(), level, "{code}");
            let forwarded = report.forwarded_text();
            for identifier in IDENTIFIERS {
                assert!(
                    !forwarded.contains(identifier),
                    "{code} forwards {identifier}"
                );
            }
            codes.push(report.grouping());
        }
        // Two different statements failing the same way are one issue.
        let one = finish(query_failure(&QueryError::Interrupted, timeout).expect("reported"));
        let two = query_failure(&QueryError::Interrupted, timeout)
            .expect("reported")
            .hashed("statement", "SELECT 1 FROM widgets");
        assert_eq!(one.grouping(), two.grouping());
        codes.dedup();
        assert_eq!(codes.len(), 7, "each class groups on its own");
    }

    #[test]
    fn a_tls_mismatch_is_an_info_report_naming_only_its_class() {
        let error = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::PeerIncompatible(rustls::PeerIncompatible::NoKxGroupsInCommon),
        );
        let report = connection_report(&error).expect("reported");
        assert_eq!(report.level(), INFO);
        assert_eq!(report.grouping(), ["tls.handshake", "peer_incompatible"]);
        assert!(!report.forwarded_text().contains("NoKxGroupsInCommon"));

        // Not TLS: a connection failure, filed by its I/O kind.
        let other = connection_report(&io::Error::new(io::ErrorKind::InvalidData, "orders"))
            .expect("reported");
        assert_eq!(other.grouping(), ["wire.connection_failed", "invalid_data"]);
        assert!(!other.forwarded_text().contains("orders"));
        // A client that stalled its handshake is not reported.
        assert!(connection_report(&io::Error::new(io::ErrorKind::TimedOut, "stalled")).is_none());
    }
}
