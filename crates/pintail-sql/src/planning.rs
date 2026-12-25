//! What binding and planning a statement may take.
//!
//! A bound statement is copied for every reader of a table expression, for
//! every comparison made of an operand and for every form it is rewritten
//! to, and the copies multiply where such things are inside each other. So
//! what a statement holds has little to do with its length, and no rule
//! about its shape foresees it. It is measured: the allocator counts what
//! each thread takes and gives back, and that is looked at wherever a part
//! is copied or a step taken ([`check`]).
//!
//! A copy cannot fail. Where there is too much, or the statement is out of
//! time, the check unwinds to the scope that was opened around the work
//! ([`within`]), which hands out the reason. Nothing that binding and
//! planning change outlives them but through guards, and no lock is held
//! across a check. Outside a scope a check does nothing.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use tikv_jemalloc_ctl::thread::{ThreadLocal, allocatedp, deallocatedp};

/// Why the work was stopped, in the terms of whoever opened the scope.
pub type Reason = Box<dyn Any + Send>;

/// What a scope's work has taken.
#[derive(Clone, Copy, Debug)]
pub struct Taken {
    /// Bytes it holds now.
    pub held: u64,
    /// Bytes it has been given in all, those it gave back included.
    pub given: u64,
}

/// Decides whether the work goes on. It is asked again when the work holds
/// or has been given as much as the answer says, and every [`CHECKS`]
/// checks.
pub type Gate = Box<dyn FnMut(Taken) -> Result<Taken, Reason>>;

/// How many checks pass before the gate is asked whatever was taken, for
/// the time.
const CHECKS: u32 = 1_024;

/// The payload an unwinding check carries, so that no panic is taken for one.
struct Stopped(Reason);

/// The allocator's counts for this thread.
#[derive(Clone, Copy)]
struct Counts {
    given: ThreadLocal<u64>,
    returned: ThreadLocal<u64>,
}

thread_local! {
    /// `None` where the process has another allocator than the server's.
    static COUNTS: Option<Counts> = (|| {
        Some(Counts {
            given: allocatedp::read().ok()?,
            returned: deallocatedp::read().ok()?,
        })
    })();
    static SCOPE: Cell<Option<Scope>> = const { Cell::new(None) };
    static GATE: RefCell<Option<Gate>> = const { RefCell::new(None) };
    static STOP_AT: Cell<Option<u32>> = const { Cell::new(None) };
    static CHECKED: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy)]
struct Scope {
    counts: Counts,
    /// The counts when the scope was opened.
    given: u64,
    /// The least the thread has held since. Memory that was there before is
    /// given back inside as well, a statement's text or what another thread
    /// has made, and would hide as much of what the work takes.
    least: i64,
    /// What the gate is asked at.
    at: Taken,
    /// Checks until it is asked anyway.
    left: u32,
}

impl Scope {
    fn taken(&mut self) -> Taken {
        let (given, returned) = (self.counts.given.get(), self.counts.returned.get());
        let net = given.wrapping_sub(returned).cast_signed();
        self.least = self.least.min(net);
        Taken {
            held: net.wrapping_sub(self.least).cast_unsigned(),
            given: given.wrapping_sub(self.given),
        }
    }
}

/// Looks at what the work has taken. Called wherever a part of a statement
/// is copied and at every step of a walk that can be long.
#[inline]
pub fn check() {
    if let Some(mut scope) = SCOPE.get() {
        let taken = scope.taken();
        scope.left -= 1;
        if scope.left == 0 || taken.held >= scope.at.held || taken.given >= scope.at.given {
            ask(scope, taken);
        } else {
            SCOPE.set(Some(scope));
        }
    }
}

#[cold]
fn ask(mut scope: Scope, taken: Taken) {
    // What the gate does is not checked, nor what unwinding drops.
    SCOPE.set(None);
    if STOP_AT.get().is_some() {
        CHECKED.set(CHECKED.get() + 1);
        if STOP_AT.get() == Some(CHECKED.get()) {
            resume_unwind(Box::new(Stopped(Box::new(()))));
        }
        scope.left = 1;
        SCOPE.set(Some(scope));
        return;
    }
    let answer = GATE.with(|gate| gate.borrow_mut().as_mut().map(|gate| gate(taken)));
    match answer {
        Some(Err(reason)) => resume_unwind(Box::new(Stopped(reason))),
        Some(Ok(at)) => {
            scope.at = at;
            scope.left = CHECKS;
            SCOPE.set(Some(scope));
        }
        None => {}
    }
}

/// Runs `work`, which binds or plans, for as long as `gate` lets it. Inside
/// another scope it is part of that one.
///
/// # Errors
///
/// The reason `gate` gave to stop.
pub fn within<T>(first: Taken, gate: Gate, work: impl FnOnce() -> T) -> Result<T, Reason> {
    /// Closes the scope, also behind a panic.
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            SCOPE.set(None);
            GATE.with(|gate| gate.borrow_mut().take());
        }
    }
    let Some(counts) = COUNTS
        .with(|counts| *counts)
        .filter(|_| SCOPE.get().is_none())
    else {
        return Ok(work());
    };
    let close = Close;
    GATE.with(|held| *held.borrow_mut() = Some(gate));
    let mut scope = Scope {
        counts,
        given: counts.given.get(),
        least: i64::MAX,
        at: first,
        left: if STOP_AT.get().is_some() { 1 } else { CHECKS },
    };
    scope.taken();
    SCOPE.set(Some(scope));
    let answer = catch_unwind(AssertUnwindSafe(work));
    drop(close);
    answer.map_err(|payload| match payload.downcast::<Stopped>() {
        Ok(stopped) => stopped.0,
        Err(panic) => resume_unwind(panic),
    })
}

/// For tests of what a stop leaves behind: runs `work` with this thread's
/// check number `at` stopping it, counted over all its scopes, and returns
/// how many there were. The reason such a stop gives is `()`.
#[doc(hidden)]
pub fn stopping_at<T>(at: u32, work: impl FnOnce() -> T) -> (T, u32) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            STOP_AT.set(None);
        }
    }
    CHECKED.set(0);
    STOP_AT.set(Some(at));
    let _reset = Reset;
    let answer = work();
    (answer, CHECKED.get())
}
