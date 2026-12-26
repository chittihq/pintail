//! The limits a statement is bound and planned within: its memory limit,
//! the server's shared budget, its time and its cancellation.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use pintail_sql::planning::{Gate, Reason, Taken, within};

use crate::execution::{ExecutionCancellation, thread_cancellation};
use crate::{ExecError, MemoryScope, shared_memory_budget};

/// What is held between two looks, and what the shared budget is charged
/// in.
const STEP: u64 = 8 << 20;

/// The least a statement may plan with, however little it may run with: a
/// limit of a few kilobytes makes an operator spill, and no plan smaller.
const LEAST: u64 = 32 << 20;

/// How many times its limit a statement may be given in all, what it gave
/// back included. The largest reports take a few times what they hold.
const TURNOVER: u64 = 256;

/// What planning and then the plan hold of the shared budget and in the
/// name of their statement, given back when they end.
#[derive(Debug, Default)]
struct Charged {
    bytes: u64,
    statement: Option<ExecutionCancellation>,
}

impl Charged {
    /// What is charged for `held`. The first step is not: a statement of
    /// ordinary size is planned however full the server is.
    const fn of(held: u64) -> u64 {
        (held / STEP).saturating_sub(1) * STEP
    }

    fn cover(&mut self, held: u64) -> Result<(), ExecError> {
        let wanted = Self::of(held);
        if wanted > self.bytes {
            let more = bytes(wanted - self.bytes);
            shared_memory_budget().reserve_for_planning(more, self.statement.as_ref())?;
            if let Some(statement) = &self.statement {
                statement.reserve(more);
            }
            self.bytes = wanted;
        }
        Ok(())
    }

    /// Gives back what is not needed for `held`.
    fn settle(&mut self, held: u64) {
        let wanted = Self::of(held);
        if wanted < self.bytes {
            let less = bytes(self.bytes - wanted);
            shared_memory_budget().release_planned(less);
            if let Some(statement) = &self.statement {
                statement.release(less);
            }
            self.bytes = wanted;
        }
    }
}

impl Drop for Charged {
    fn drop(&mut self) {
        self.settle(0);
    }
}

/// What planning made, measured. It stays charged to the statement and the
/// server for as long as this is kept, which is to be as long as the plan.
#[derive(Debug, Default)]
#[must_use = "the plan is charged for as long as this is kept"]
pub struct PlanHeld {
    bytes: u64,
    charged: Charged,
}

impl PlanHeld {
    /// The bytes it holds.
    #[must_use]
    pub fn bytes(&self) -> usize {
        bytes(self.bytes)
    }

    /// Charges a plan that is about to run for what its operators copy out of
    /// it, expressions and columns, which is about as much as the plan. The
    /// operators themselves are counted as they are built.
    ///
    /// # Errors
    ///
    /// As planning, where the server has no room for them.
    pub fn with_operators(mut self) -> Result<Self, ExecError> {
        self.charged.cover(self.bytes.saturating_mul(2))?;
        Ok(self)
    }
}

/// What the operators of one execution hold before they read a row, charged
/// as they are built. A join of few rows takes little for its rows and
/// several times its plan for its operators, so the plan's size does not
/// tell it.
#[derive(Debug)]
pub(crate) struct Operators {
    /// What they may hold: the statement's limit, whatever is left of it
    /// for the rows a worker reads.
    most: u64,
    state: Mutex<(u64, Charged)>,
}

impl Operators {
    pub(crate) fn new(memory_limit: usize, statement: Option<ExecutionCancellation>) -> Self {
        Self {
            most: u64::try_from(memory_limit).unwrap_or(u64::MAX).max(LEAST),
            state: Mutex::new((
                0,
                Charged {
                    bytes: 0,
                    statement,
                },
            )),
        }
    }

    /// Counts `size` bytes more.
    ///
    /// # Errors
    ///
    /// [`ExecError::MemoryLimitExceeded`], or what the shared budget says.
    pub(crate) fn built(&self, size: usize) -> Result<(), ExecError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (held, charged) = &mut *state;
        *held = held.saturating_add(u64::try_from(size).unwrap_or(u64::MAX));
        if *held > self.most {
            return Err(ExecError::MemoryLimitExceeded {
                used: bytes(*held),
                requested: 0,
                limit: bytes(self.most),
                scope: MemoryScope::Planning,
            });
        }
        charged.cover(*held)
    }

    /// The bytes counted so far.
    pub(crate) fn held(&self) -> u64 {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    /// Counts what was built since `held` no longer: it is gone.
    pub(crate) fn back_to(&self, held: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.0 = held;
        state.1.settle(held);
    }
}

fn bytes(count: u64) -> usize {
    usize::try_from(count).unwrap_or(usize::MAX)
}

fn gate(limit: u64, charged: Rc<RefCell<Charged>>) -> Gate {
    Box::new(move |taken: Taken| {
        let look = || {
            let mut charged = charged.borrow_mut();
            if let Some(statement) = &charged.statement {
                statement.interruption()?;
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
/// time of the statement this thread runs. The answer comes with what it
/// holds.
///
/// # Errors
///
/// [`ExecError::MemoryLimitExceeded`], or the interruption.
pub fn plan_within<T>(
    memory_limit: usize,
    work: impl FnOnce() -> T,
) -> Result<(T, PlanHeld), ExecError> {
    let limit = u64::try_from(memory_limit).unwrap_or(u64::MAX).max(LEAST);
    let first = Taken {
        held: STEP,
        given: limit.saturating_mul(TURNOVER),
    };
    let charged = Rc::new(RefCell::new(Charged {
        bytes: 0,
        statement: thread_cancellation(),
    }));
    let (answer, held) =
        within(first, gate(limit, Rc::clone(&charged)), work).map_err(|reason| {
            reason
                .downcast::<ExecError>()
                // Only a test stops for another reason.
                .map_or(ExecError::QueryCancelled, |error| *error)
        })?;
    let mut charged = charged.take();
    charged.settle(held);
    Ok((
        answer,
        PlanHeld {
            bytes: held,
            charged,
        },
    ))
}
