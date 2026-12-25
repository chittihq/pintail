//! Whether the threads that run statements can be made here.

use std::sync::Arc;

use anyhow::{Context, Result};

/// The pools that each have as many threads as there are processors: the
/// runtime's, the parallel workers and the scan's.
const POOLS: usize = 3;

/// Makes as many threads as the server starts with, all at once, and ends
/// them again.
///
/// Their stacks are reserved and not used, which costs nothing where memory
/// may be promised beyond what there is. Where it may not, or the address
/// space of the process is limited, making them fails, and a pool that
/// cannot make its thread ends the process later, in the middle of its work.
///
/// # Errors
///
/// When one cannot be made, with what to change.
pub fn check_threads() -> Result<()> {
    let threads = POOLS * std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    make_threads(threads, pintail_exec::STATEMENT_STACK_BYTES)
}

fn make_threads(threads: usize, stack: usize) -> Result<()> {
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Arc::new(std::sync::Mutex::new(wait));
    let mut made = Vec::with_capacity(threads);
    let mut failed = None;
    for _ in 0..threads {
        let wait = Arc::clone(&wait);
        match std::thread::Builder::new()
            .name("pintail-stack-check".to_owned())
            .stack_size(stack)
            .spawn(move || {
                // Returns once `release` is gone.
                let _ = wait
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv();
            }) {
            Ok(thread) => made.push(thread),
            Err(error) => {
                failed = Some(error);
                break;
            }
        }
    }
    drop(release);
    let count = made.len();
    for thread in made {
        let _ = thread.join();
    }
    match failed {
        None => Ok(()),
        Some(error) => Err(error).with_context(|| {
            format!(
                "Pintail cannot start: it needs {threads} threads that each reserve {} MB of \
                 address space for their stack, and this system made {count}. Allow memory to be \
                 overcommitted (vm.overcommit_memory = 0 or 1) or raise the limit on the \
                 process's address space (ulimit -v) and on its threads",
                stack >> 20
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn threads_that_cannot_be_made_are_an_error_that_says_why() {
        super::make_threads(4, 1 << 20).expect("small stacks");
        let error = super::make_threads(2, 1 << 50).expect_err("more than there is");
        assert!(error.to_string().contains("cannot start"), "{error}");
        super::check_threads().expect("the server's own");
    }
}
