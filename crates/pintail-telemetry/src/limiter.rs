//! What Sentry is spared: repeats of one incident, and a storm of them.
//!
//! Grouping and limiting answer different questions. The tracker groups by
//! cause (a report's code and kind), so one cause is one issue whatever it
//! strikes. Repeats are held back per cause *and* affected resource (the
//! hashed database, and table where the report names one), so one database's
//! outage never hides another's.
//!
//! Keying by resource gives up the bound the cause alone used to be: many
//! resources failing together are many first events. A ceiling on events per
//! minute replaces it, and what it drops is itself reported.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use pintail_log::Report;

use crate::Event;

/// How often one cause may send an error event for one resource. Repeats in
/// between are counted, and the next event that is sent carries the count.
const ERROR_INTERVAL: Duration = Duration::from_secs(10);

/// The same for warnings and info: these are counted rather than paged on,
/// so a client stuck retrying a bad handshake costs one event in ten
/// minutes, not one per attempt.
const NOTICE_INTERVAL: Duration = Duration::from_secs(600);

/// How many events may be sent in any [`CEILING_WINDOW`], over all causes
/// and resources. Outside it are only panics, the end of an incident whose
/// start was sent (so at most one per event already counted), and the one
/// report a window of what the ceiling dropped.
const CEILING: usize = 60;

/// The share of [`CEILING`] open to an event whose cause already reported
/// this resource within [`NOTICE_INTERVAL`], and to a recovery nobody was
/// told to wait for. The rest is kept for news, so errors that repeat on a
/// few databases cannot crowd out the first word from another.
const REPEAT_CEILING: usize = CEILING / 2;

const CEILING_WINDOW: Duration = Duration::from_secs(60);

/// How many causes, and how many open incidents, are remembered. Past it the
/// one heard from longest ago is forgotten.
const REMEMBERED: usize = 4_096;

/// The hashed resource a report names; empty for one that names none.
type Resource = Vec<(&'static str, u64)>;

/// One cause striking one resource.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Cause {
    grouping: Vec<String>,
    resource: Resource,
}

/// One failure on one resource, whatever its kind: what a recovery ends.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Incident {
    code: String,
    resource: Resource,
}

struct Seen {
    /// When an event of this cause was last sent, if one was.
    sent: Option<Instant>,
    /// How many were held back since.
    held: u64,
    /// When one last arrived, sent or not.
    last: Instant,
}

/// What was lost with no later event of its own to say so.
struct Lost {
    since: Instant,
    /// Events the ceiling dropped, and how many of those were errors.
    dropped: u64,
    errors: u64,
    /// Held-back repeats whose cause was forgotten before it was sent again.
    forgotten: u64,
}

/// Decides which events Sentry is sent. A panic always is.
#[derive(Default)]
pub(crate) struct Limiter {
    causes: HashMap<Cause, Seen>,
    /// Incidents whose start was sent and whose end was not, by when.
    open: HashMap<Incident, Instant>,
    /// When each event counted against the ceiling was sent, oldest first.
    window: VecDeque<Instant>,
    lost: Option<Lost>,
}

/// Forgets the entry heard from longest ago if `map` is full, returning it.
fn make_room<K, V>(map: &mut HashMap<K, V>, last: impl Fn(&V) -> Instant) -> Option<V>
where
    K: Clone + Eq + std::hash::Hash,
{
    if map.len() < REMEMBERED {
        return None;
    }
    let oldest = map.iter().min_by_key(|(_, value)| last(value))?.0.clone();
    map.remove(&oldest)
}

impl Limiter {
    /// Whether `event` is sent now; if so, how many repeats of its cause on
    /// its resource were held back since the last one sent.
    pub(crate) fn admit(&mut self, event: &Event, now: Instant) -> Option<u64> {
        if event.fatal {
            return Some(0);
        }
        let Some(report) = &event.report else {
            // Nothing tells one of these from another, so only the ceiling
            // applies.
            if self.under_ceiling(CEILING, now) {
                return Some(0);
            }
            self.dropped(event.level, now);
            return None;
        };
        let resource = report.resource();
        let incident = Incident {
            code: report.code().to_owned(),
            resource: resource.clone(),
        };
        // An incident whose start was sent must be seen to end: its recovery
        // passes both the interval and the ceiling.
        let ends_open = report.is_recovery() && self.open.remove(&incident).is_some();
        let cause = Cause {
            grouping: report.grouping(),
            resource,
        };
        let quiet = self
            .causes
            .get(&cause)
            .and_then(|seen| seen.sent)
            .map(|sent| now.saturating_duration_since(sent));
        if !ends_open {
            let interval = if report.level() == pintail_log::ERROR {
                ERROR_INTERVAL
            } else {
                NOTICE_INTERVAL
            };
            if quiet.is_some_and(|quiet| quiet < interval) {
                self.seen(cause, now).held += 1;
                return None;
            }
            let news = !report.is_recovery() && quiet.is_none_or(|quiet| quiet >= NOTICE_INTERVAL);
            if !self.under_ceiling(if news { CEILING } else { REPEAT_CEILING }, now) {
                self.dropped(report.level(), now);
                self.seen(cause, now).held += 1;
                return None;
            }
        }
        if !report.is_recovery() {
            if !self.open.contains_key(&incident) {
                make_room(&mut self.open, |opened| *opened);
            }
            self.open.insert(incident, now);
        }
        let seen = self.seen(cause, now);
        seen.sent = Some(now);
        Some(std::mem::take(&mut seen.held))
    }

    /// The report of what was lost, once a window has passed since the first
    /// loss: at most one per window, however much was lost.
    pub(crate) fn lost(&mut self, now: Instant) -> Option<Report> {
        self.lost
            .as_ref()
            .filter(|lost| now.saturating_duration_since(lost.since) >= CEILING_WINDOW)?;
        let lost = self.lost.take()?;
        Some(
            Report::new(
                pintail_log::WARN,
                "telemetry.held_back",
                "more happened than was sent here; the node's log has all of it",
            )
            .module(module_path!())
            .field("dropped", lost.dropped)
            .field("dropped_errors", lost.errors)
            .field("forgotten_repeats", lost.forgotten),
        )
    }

    /// The memory of `cause`, made if there is none.
    fn seen(&mut self, cause: Cause, now: Instant) -> &mut Seen {
        if !self.causes.contains_key(&cause)
            && let Some(evicted) = make_room(&mut self.causes, |seen| seen.last)
            && evicted.held > 0
        {
            self.losing(now).forgotten += evicted.held;
        }
        let seen = self.causes.entry(cause).or_insert(Seen {
            sent: None,
            held: 0,
            last: now,
        });
        seen.last = now;
        seen
    }

    /// Takes a place under `ceiling` in the current window, if one is free.
    fn under_ceiling(&mut self, ceiling: usize, now: Instant) -> bool {
        while self
            .window
            .front()
            .is_some_and(|sent| now.saturating_duration_since(*sent) >= CEILING_WINDOW)
        {
            self.window.pop_front();
        }
        if self.window.len() >= ceiling {
            return false;
        }
        self.window.push_back(now);
        true
    }

    fn dropped(&mut self, level: u8, now: Instant) {
        let lost = self.losing(now);
        lost.dropped += 1;
        lost.errors += u64::from(level == pintail_log::ERROR);
    }

    fn losing(&mut self, now: Instant) -> &mut Lost {
        self.lost.get_or_insert(Lost {
            since: now,
            dropped: 0,
            errors: 0,
            forgotten: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{CEILING, CEILING_WINDOW, Limiter, REMEMBERED, REPEAT_CEILING};
    use crate::Event;
    use pintail_log::{Report, Value};
    use std::time::{Duration, Instant};

    fn event(report: Report) -> Event {
        Event {
            id: "0".repeat(32),
            at: chrono::Utc::now(),
            level: report.level(),
            message: String::new(),
            backtrace: None,
            fatal: false,
            report: Some(report),
            delivered: None,
        }
    }

    fn interrupted(database: &str) -> Event {
        event(
            Report::new(pintail_log::WARN, "cdc.reconnect", "source unavailable")
                .hashed("database", database),
        )
    }

    fn recovered(database: &str) -> Event {
        event(
            Report::recovered("cdc.reconnect", Duration::from_secs(4)).hashed("database", database),
        )
    }

    fn failed(database: &str) -> Event {
        event(
            Report::new(pintail_log::ERROR, "wire.query_failed", "failed")
                .kind("internal")
                .hashed("database", database),
        )
    }

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    #[test]
    fn two_databases_interrupted_together_are_two_events_of_one_issue() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let (one, two) = (interrupted("db_one"), interrupted("db_two"));
        assert_eq!(limiter.admit(&one, start), Some(0));
        assert_eq!(limiter.admit(&two, start), Some(0));
        let grouping = |event: &Event| event.report.as_ref().map(Report::grouping);
        assert_eq!(grouping(&one), grouping(&two));
        assert_eq!(limiter.admit(&recovered("db_one"), start), Some(0));
        assert_eq!(limiter.admit(&recovered("db_two"), start), Some(0));
    }

    #[test]
    fn repeats_are_counted_for_the_database_that_repeated() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        assert_eq!(limiter.admit(&interrupted("db_one"), start), Some(0));
        assert_eq!(limiter.admit(&interrupted("db_two"), start), Some(0));
        for second in 1..=3 {
            let now = start + seconds(second);
            assert_eq!(limiter.admit(&interrupted("db_one"), now), None);
        }
        let later = start + seconds(601);
        assert_eq!(limiter.admit(&interrupted("db_two"), later), Some(0));
        assert_eq!(limiter.admit(&interrupted("db_one"), later), Some(3));
    }

    #[test]
    fn tables_of_one_database_are_limited_apart() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let quarantined = |table: &str| {
            event(
                Report::new(pintail_log::ERROR, "schema.quarantine", "quarantined")
                    .hashed("database", "db_one")
                    .hashed("table", table),
            )
        };
        assert_eq!(limiter.admit(&quarantined("orders"), start), Some(0));
        assert_eq!(limiter.admit(&quarantined("widgets"), start), Some(0));
        assert_eq!(limiter.admit(&quarantined("orders"), start), None);
    }

    #[test]
    fn a_recovery_follows_every_interruption_that_was_sent() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let at = |second| start + seconds(second);
        assert_eq!(limiter.admit(&interrupted("db_one"), start), Some(0));
        assert_eq!(limiter.admit(&recovered("db_one"), at(5)), Some(0));
        // This interruption is held back, so its recovery may be too.
        assert_eq!(limiter.admit(&interrupted("db_one"), at(60)), None);
        assert_eq!(limiter.admit(&recovered("db_one"), at(65)), None);
        // This one is sent, inside the previous recovery's own interval.
        assert_eq!(limiter.admit(&interrupted("db_one"), at(601)), Some(1));
        assert_eq!(limiter.admit(&recovered("db_one"), at(602)), Some(1));
        // An escalation has a kind of its own; its recovery ends it as well.
        assert_eq!(limiter.admit(&interrupted("db_one"), at(610)), None);
        let escalated = event(
            Report::new(pintail_log::ERROR, "cdc.reconnect", "still unavailable")
                .kind("outage")
                .hashed("database", "db_one"),
        );
        assert_eq!(limiter.admit(&escalated, at(910)), Some(0));
        assert_eq!(limiter.admit(&recovered("db_one"), at(911)), Some(0));
    }

    #[test]
    fn the_ceiling_holds_and_says_what_it_dropped() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let names = (0..300).map(|n| format!("db_{n}")).collect::<Vec<_>>();
        let sent = names
            .iter()
            .filter(|name| limiter.admit(&interrupted(name), start).is_some())
            .collect::<Vec<_>>();
        assert_eq!(sent.len(), CEILING);
        assert!(limiter.lost(start + seconds(59)).is_none());
        // Every interruption that was sent is seen to end, ceiling or not.
        let ended = names
            .iter()
            .filter(|name| {
                limiter
                    .admit(&recovered(name), start + seconds(2))
                    .is_some()
            })
            .collect::<Vec<_>>();
        assert_eq!(ended, sent);
        let lost = limiter
            .lost(start + CEILING_WINDOW)
            .expect("the drops are reported");
        assert_eq!(lost.fields()[0], ("dropped", Value::U64(480)));
        assert_eq!(lost.fields()[1], ("dropped_errors", Value::U64(0)));
        assert!(limiter.lost(start + seconds(600)).is_none(), "said once");
        // A dropped event counts as held back for its own resource.
        assert_eq!(
            limiter.admit(&interrupted("db_299"), start + CEILING_WINDOW),
            Some(1)
        );
    }

    #[test]
    fn repeating_errors_leave_room_for_news() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let noisy = (0..CEILING).map(|n| format!("db_{n}")).collect::<Vec<_>>();
        for name in &noisy {
            assert_eq!(limiter.admit(&failed(name), start), Some(0));
        }
        let later = start + CEILING_WINDOW;
        let repeated = noisy
            .iter()
            .filter(|name| limiter.admit(&failed(name), later).is_some())
            .count();
        assert_eq!(repeated, REPEAT_CEILING);
        assert_eq!(limiter.admit(&interrupted("db_quiet"), later), Some(0));
    }

    #[test]
    fn an_event_without_a_report_is_under_the_ceiling_and_a_panic_is_not() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let mut uncoded = failed("db_one");
        uncoded.report = None;
        let sent = (0..CEILING * 2)
            .filter(|_| limiter.admit(&uncoded, start).is_some())
            .count();
        assert_eq!(sent, CEILING);
        uncoded.fatal = true;
        assert_eq!(limiter.admit(&uncoded, start), Some(0));
    }

    #[test]
    fn memory_is_capped_and_forgotten_counts_are_reported() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        assert_eq!(limiter.admit(&interrupted("db_first"), start), Some(0));
        assert_eq!(limiter.admit(&interrupted("db_first"), start), None);
        // Slow enough that the ceiling lets every one of them through.
        let mut now = start;
        for n in 0..REMEMBERED * 2 {
            now += seconds(1);
            let name = format!("db_{n}");
            assert_eq!(limiter.admit(&interrupted(&name), now), Some(0));
        }
        assert_eq!(limiter.causes.len(), REMEMBERED);
        assert_eq!(limiter.open.len(), REMEMBERED);
        assert!(limiter.window.len() <= CEILING);
        let lost = limiter.lost(now + CEILING_WINDOW).expect("a lost count");
        assert_eq!(lost.fields()[0], ("dropped", Value::U64(0)));
        assert_eq!(lost.fields()[2], ("forgotten_repeats", Value::U64(1)));
    }
}
