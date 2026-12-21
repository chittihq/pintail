//! A source outage, reported as one interruption and one recovery.
//!
//! A source that restarts, stops for maintenance or crashes refuses or drops
//! every connection until it is back, and every replication cycle in between
//! fails the same way. Each of those failures used to be reported as its own
//! error: a restart of ten seconds raised forty, a minute's stop nearly three
//! hundred, and none of them said whether replication came back. The stream
//! resumes from its durable checkpoint by itself, so what an operator needs is
//! one warning when it stops, one line when it is back - how long it was down,
//! how stale the replica got, whether it caught up - and an error only when
//! the source stays away long enough to be an incident in its own right.
//!
//! Only failures the source caused by being unreachable open an outage (see
//! `pintail_probe::source_unavailable`). Any other failure is still reported
//! as an error every time it happens.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

/// How long the source may stay unreachable before the outage is reported
/// as an error after all.
const ESCALATE_AFTER: Duration = Duration::from_secs(300);

/// `PINTAIL_SOURCE_OUTAGE_ERROR_SECONDS` overrides [`ESCALATE_AFTER`].
pub(crate) fn escalate_after() -> Duration {
    std::env::var("PINTAIL_SOURCE_OUTAGE_ERROR_SECONDS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(ESCALATE_AFTER, Duration::from_secs)
}

/// What to report about one cycle: an event kind and its message for the
/// event stream and the log line, and the coded report the exporters get.
#[derive(Debug)]
pub(crate) struct Notice {
    pub kind: &'static str,
    pub message: String,
    pub report: pintail_log::Report,
}

struct Outage {
    /// The code of the failure that opened the outage: `cdc.reconnect`,
    /// `cdc.reprobe` or `cdc.resnapshot`.
    code: &'static str,
    started: Instant,
    /// When the replica last advanced before the outage: the staleness the
    /// recovery reports is measured from here.
    held_since: Instant,
    failed_cycles: u64,
    escalated: bool,
}

#[derive(Default)]
struct Databases {
    open: HashMap<String, Outage>,
    last_success: HashMap<String, Instant>,
}

/// Every database's open outage, process-wide like the supervisor itself.
#[derive(Default)]
pub(crate) struct Outages {
    databases: Mutex<Databases>,
}

impl Outages {
    /// A cycle failed because the source was unreachable. Reports the first
    /// failure of an outage as a warning and, once, an outage that outlasted
    /// `escalate_after` as an error; every other failure in between only
    /// counts.
    pub(crate) fn source_unavailable(
        &self,
        database_id: &str,
        code: &'static str,
        error: &str,
        now: Instant,
        escalate_after: Duration,
    ) -> Option<Notice> {
        let mut databases = self
            .databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let held_since = databases
            .last_success
            .get(database_id)
            .copied()
            .unwrap_or(now);
        let outage = databases
            .open
            .entry(database_id.to_owned())
            .or_insert_with(|| Outage {
                code,
                started: now,
                held_since,
                failed_cycles: 0,
                escalated: false,
            });
        outage.failed_cycles += 1;
        if outage.failed_cycles == 1 {
            return Some(Notice {
                kind: "replication.interrupted",
                message: format!(
                    "source unavailable; replication resumes from its checkpoint when it is \
                     back: {error}"
                ),
                report: pintail_log::Report::new(
                    pintail_log::WARN,
                    outage.code,
                    "source unavailable; replication resumes when it is back",
                )
                .module(module_path!()),
            });
        }
        let down = now.saturating_duration_since(outage.started);
        if !outage.escalated && down >= escalate_after {
            outage.escalated = true;
            return Some(Notice {
                kind: "replication.error",
                message: format!(
                    "source unavailable for {:.0}s across {} cycles, still retrying: {error} \
                     down_seconds={:.1} failed_cycles={}",
                    down.as_secs_f64(),
                    outage.failed_cycles,
                    down.as_secs_f64(),
                    outage.failed_cycles
                ),
                report: pintail_log::Report::new(
                    pintail_log::ERROR,
                    outage.code,
                    "source unavailable past the outage limit",
                )
                .kind("outage")
                .module(module_path!())
                .field("down_ms", down)
                .field("failed_cycles", outage.failed_cycles),
            });
        }
        None
    }

    /// A cycle succeeded. Closes an open outage and reports the recovery:
    /// how long the source was unreachable, how many cycles failed, how long
    /// the replica held still (from its last advance before the outage to
    /// this cycle's end - the peak of the replication lag gauge over the
    /// outage), and whether this cycle read the stream to its end.
    pub(crate) fn succeeded(
        &self,
        database_id: &str,
        now: Instant,
        caught_up: bool,
    ) -> Option<Notice> {
        let mut databases = self
            .databases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        databases.last_success.insert(database_id.to_owned(), now);
        let outage = databases.open.remove(database_id)?;
        let down_for = now.saturating_duration_since(outage.started);
        let lag_for = now.saturating_duration_since(outage.held_since);
        let down = down_for.as_secs_f64();
        let lag = lag_for.as_secs_f64();
        let state = if caught_up {
            "caught up with the source"
        } else {
            "still catching up"
        };
        Some(Notice {
            kind: "replication.recovered",
            message: format!(
                "replication recovered after {down:.1}s, lag peaked at {lag:.1}s, {state} \
                 down_seconds={down:.1} failed_cycles={} lag_peak_seconds={lag:.1} \
                 caught_up={caught_up}",
                outage.failed_cycles
            ),
            report: pintail_log::Report::recovered(outage.code, down_for)
                .module(module_path!())
                .field("failed_cycles", outage.failed_cycles)
                .field("lag_peak_ms", lag_for)
                .field("caught_up", caught_up),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: &str = "db_outage";

    #[test]
    fn a_restart_reports_one_warning_and_one_recovery() {
        let outages = Outages::default();
        let start = Instant::now();
        assert!(outages.succeeded(DB, start, true).is_none());
        let first = outages
            .source_unavailable(
                DB,
                "cdc.reconnect",
                "connection closed",
                start + Duration::from_secs(1),
                ESCALATE_AFTER,
            )
            .expect("the first failure is reported");
        assert_eq!(first.kind, "replication.interrupted");
        for second in 2..40 {
            assert!(
                outages
                    .source_unavailable(
                        DB,
                        "cdc.reconnect",
                        "Connection refused",
                        start + Duration::from_millis(1000 + second * 250),
                        ESCALATE_AFTER
                    )
                    .is_none()
            );
        }
        let recovered = outages
            .succeeded(DB, start + Duration::from_secs(12), true)
            .expect("the recovery is reported");
        assert_eq!(recovered.kind, "replication.recovered");
        assert!(
            recovered.message.contains("down_seconds=11.0")
                && recovered.message.contains("failed_cycles=39")
                && recovered.message.contains("lag_peak_seconds=12.0")
                && recovered.message.contains("caught_up=true"),
            "{}",
            recovered.message
        );
        // Closed: the next success reports nothing.
        assert!(
            outages
                .succeeded(DB, start + Duration::from_secs(13), true)
                .is_none()
        );
    }

    #[test]
    fn an_outage_that_outlasts_the_limit_is_an_error_once() {
        let outages = Outages::default();
        let start = Instant::now();
        let limit = Duration::from_secs(60);
        assert!(
            outages
                .source_unavailable(DB, "cdc.reconnect", "refused", start, limit)
                .is_some()
        );
        assert!(
            outages
                .source_unavailable(
                    DB,
                    "cdc.reconnect",
                    "refused",
                    start + Duration::from_secs(30),
                    limit
                )
                .is_none()
        );
        let escalated = outages
            .source_unavailable(
                DB,
                "cdc.reconnect",
                "refused",
                start + Duration::from_secs(61),
                limit,
            )
            .expect("escalated");
        assert_eq!(escalated.kind, "replication.error");
        assert!(
            outages
                .source_unavailable(
                    DB,
                    "cdc.reconnect",
                    "refused",
                    start + Duration::from_secs(120),
                    limit
                )
                .is_none()
        );
        assert_eq!(
            outages
                .succeeded(DB, start + Duration::from_secs(121), false)
                .map(|report| report.kind),
            Some("replication.recovered")
        );
    }
}
