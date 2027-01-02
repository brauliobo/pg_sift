//! Work whose failure leaves the transaction usable.
use core::ptr;

use sift_host::{SiftError, SqlState};
use sift_pg_sys::pg::{
    BeginInternalSubTransaction, ProcDiePending, QueryCancelPending, ReleaseCurrentSubTransaction,
    RollbackAndReleaseCurrentSubTransaction,
};

use super::externs::{CurrentMemoryContext, CurrentResourceOwner};
use super::{PgError, guard::guard};

/// Runs `body` in a subtransaction, which commits when it returns `Ok` and rolls back otherwise.
///
/// The inner result is that of `body`, and the caller goes on after an error in it. The outer one is an error
/// that ends the statement: a cancel, a shutdown or a lack of memory.
///
/// `body` runs in the current memory context. As in [`guard`], no frame in it holds a value with a destructor
/// across a PostgreSQL call that can raise.
pub fn subxact<T>(body: impl FnOnce() -> Result<T, SiftError>) -> Result<Result<T, SiftError>, SiftError> {
    // SAFETY: `run` calls it inside the subtransaction that it began.
    run(body, || unsafe { ReleaseCurrentSubTransaction() })
}

/// A [`subxact`] that always rolls back: `body` only reads, and what it opened is closed for it.
pub fn subxact_read<T>(body: impl FnOnce() -> Result<T, SiftError>) -> Result<Result<T, SiftError>, SiftError> {
    run(body, roll_back)
}

fn roll_back() {
    // SAFETY: `run` calls it inside the subtransaction that it began.
    unsafe { RollbackAndReleaseCurrentSubTransaction() }
}

fn run<T>(body: impl FnOnce() -> Result<T, SiftError>, end: impl FnOnce()) -> Result<Result<T, SiftError>, SiftError> {
    // SAFETY: the backend's own state, read and set back on its thread.
    let (done, undone) = unsafe {
        let outer = (CurrentMemoryContext, CurrentResourceOwner);
        guard(|| BeginInternalSubTransaction(ptr::null()))?;
        CurrentMemoryContext = outer.0;
        let done = guard(body).and_then(|result| {
            let value = result.map_err(|error| PgError::from(error).in_current_context())?;
            guard(end)?;
            Ok(value)
        });
        let undone = if done.is_err() { guard(roll_back) } else { Ok(()) };
        CurrentMemoryContext = outer.0;
        CurrentResourceOwner = outer.1;
        (done, undone)
    };
    undone?;
    match done.map_err(SiftError::from) {
        Err(error) if ends_statement(&error)? => Err(error),
        Err(error) => Ok(Err(error)),
        Ok(value) => Ok(Ok(value)),
    }
}

/// A pending interrupt is raised here.
fn ends_statement(error: &SiftError) -> Result<bool, SiftError> {
    const CLASS: i32 = 0xFFF;
    const OPERATOR_INTERVENTION: SqlState = SqlState::new(b"57000");
    const OUT_OF_MEMORY: SqlState = SqlState::new(b"53200");
    // SAFETY: signal handlers set the flags.
    let interrupted = unsafe {
        (&raw const QueryCancelPending).read_volatile() != 0 || (&raw const ProcDiePending).read_volatile() != 0
    };
    if interrupted {
        super::check_interrupts()?;
    }
    let state = error.sqlstate();
    Ok(interrupted || state.0 & CLASS == OPERATOR_INTERVENTION.0 || state == OUT_OF_MEMORY)
}
