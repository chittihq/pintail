//! The limits a statement is bound and planned within: its memory limit,
//! the server's shared budget, its time and its cancellation.

use pintail_sql::planning::{Gate, Reason, Taken, within};

use crate::execution::{ExecutionCancellation, thread_cancellation};
use crate::{ExecError, MemoryScope, shared_memory_budget};

/// What is held between two looks, and what the shared budget is charged
/// in. A statement that holds less is not charged.
const STEP: u64 = 8 << 20;

/// The least a statement may plan with, however little it may run with: a
/// limit of a few kilobytes makes an operator spill, and no plan smaller.
const LEAST: u64 = 32 << 20;

/// How many times its limit a statement may be given in all, what it gave
/// back included. The largest reports take a few times what they hold.
const TURNOVER: u64 = 256;

/// What planning holds of the shared budget, given back when it ends.
#[derive(Default)]
struct Charged(u64);

impl Charged {
    fn cover(&mut self, held: u64) -> Result<(), ExecError> {
        let wanted = held / STEP * STEP;
        if wanted > self.0 {
            shared_memory_budget().reserve_for_planning(bytes(wanted - self.0))?;
            self.0 = wanted;
        }
        Ok(())
    }
}

impl Drop for Charged {
    fn drop(&mut self) {
        if self.0 > 0 {
            shared_memory_budget().release(bytes(self.0));
        }
    }
}

fn bytes(count: u64) -> usize {
    usize::try_from(count).unwrap_or(usize::MAX)
}

fn gate(limit: u64, cancellation: Option<ExecutionCancellation>) -> Gate {
    let mut charged = Charged::default();
    Box::new(move |taken: Taken| {
        let mut look = || {
            if let Some(cancellation) = &cancellation {
                cancellation.interruption()?;
            }
            if taken.held >= limit || taken.given >= limit.saturating_mul(TURNOVER) {
                return Err(ExecError::MemoryLimitExceeded {
                    used: bytes(taken.held.max(limit)),
                    requested: 0,
                    limit: bytes(limit),
                    scope: MemoryScope::Planning,
                });
            }
            charged.cover(taken.held)
        };
        look()
            .map(|()| Taken {
                held: (taken.held / STEP + 1).saturating_mul(STEP).min(limit),
                given: limit.saturating_mul(TURNOVER),
            })
            .map_err(|error| Box::new(error) as Reason)
    })
}

/// Holds the statement this thread runs to `deadline` from now on.
pub fn limit_statement_to(deadline: std::time::Instant) {
    if let Some(cancellation) = thread_cancellation() {
        cancellation.limit_to(deadline);
    }
}

/// Runs `work`, which binds or plans, within `memory_limit` bytes and the
/// time of the statement this thread runs.
///
/// # Errors
///
/// [`ExecError::MemoryLimitExceeded`], or the interruption.
pub fn plan_within<T>(memory_limit: usize, work: impl FnOnce() -> T) -> Result<T, ExecError> {
    let limit = u64::try_from(memory_limit).unwrap_or(u64::MAX).max(LEAST);
    let first = Taken {
        held: STEP,
        given: limit.saturating_mul(TURNOVER),
    };
    within(first, gate(limit, thread_cancellation()), work).map_err(|reason| {
        reason
            .downcast::<ExecError>()
            // Only a test stops for another reason.
            .map_or(ExecError::QueryCancelled, |error| *error)
    })
}
