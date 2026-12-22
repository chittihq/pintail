use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use pintail_meta::MetaStore;

fn sleep_until(moment: Instant) {
    thread::sleep(moment.saturating_duration_since(Instant::now()));
}

/// A statement that has waited long still gets a lock that keeps coming
/// free.
///
/// `SQLite`'s busy timeout asks again 228 ms after the first refusal and then
/// every 100 ms, with one last try at its limit of five seconds. The rival
/// here holds the lock for 35 ms around each of those moments and leaves it
/// free for the other 65, so a waiter on that schedule is refused every time
/// and fails with "database is locked", though the lock was free for two
/// thirds of the wait.
#[test]
fn a_long_waiter_takes_a_lock_that_keeps_coming_free() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("meta.db");
    let store = MetaStore::open(&path).expect("open");
    store.set_setting("k", "0").expect("seed");
    let rival = rusqlite::Connection::open(&path).expect("rival");
    rival.busy_timeout(Duration::ZERO).expect("no waiting");
    rival.execute_batch("BEGIN IMMEDIATE").expect("lock");

    let (started, start) = mpsc::channel();
    let waiter = thread::spawn(move || {
        started.send(Instant::now()).expect("start");
        store.set_setting("k", "1")
    });
    let start = start.recv().expect("start");
    let mut ask = start + Duration::from_millis(228);
    loop {
        let last_try = ask.duration_since(start) > Duration::from_millis(4_900);
        sleep_until(ask + Duration::from_millis(if last_try { 200 } else { 25 }));
        rival.execute_batch("ROLLBACK").expect("release");
        ask += Duration::from_millis(100);
        sleep_until(ask.checked_sub(Duration::from_millis(10)).expect("time"));
        if waiter.is_finished() || rival.execute_batch("BEGIN IMMEDIATE").is_err() {
            break;
        }
    }
    waiter
        .join()
        .expect("waiter")
        .expect("the waiter takes the lock while it is free");
}

/// A lock that is never released still fails the statement, after the limit
/// and not before.
#[test]
fn a_lock_held_past_the_limit_fails_the_statement() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("meta.db");
    let store = MetaStore::open(&path).expect("open");
    let rival = rusqlite::Connection::open(&path).expect("rival");
    rival.execute_batch("BEGIN IMMEDIATE").expect("lock");

    let start = Instant::now();
    let error = store.set_setting("k", "1").expect_err("the lock is held");
    assert!(pintail_meta::is_lock_contention(&error), "{error:#}");
    assert!(start.elapsed() >= Duration::from_millis(4_900));
}
