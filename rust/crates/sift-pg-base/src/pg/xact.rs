//! What the running transaction is, and the counters of the backend.

use core::marker::PhantomData;
use sift_abi::HostMemCtx;
use sift_abi::ffi::CRelFileLocator;
use sift_host::SiftError;
use sift_pg_sys::pg;

use super::guard;
use crate::backend_cell::assert_backend_thread;

macro_rules! backend_global {
    ($(#[$doc:meta])* $vis:vis $name:ident -> $ty:ty, $global:ident) => {
        $(#[$doc])*
        #[inline]
        $vis fn $name() -> $ty {
            assert_backend_thread();
            // SAFETY: only the backend thread writes this global, and this is that thread.
            unsafe { (&raw const pg::$global).read() }
        }
    };
}

macro_rules! backend_state {
    ($(#[$doc:meta])* $name:ident($($arg:ident: $arg_ty:ty)?) -> $ty:ty, $call:expr) => {
        $(#[$doc])*
        pub fn $name($($arg: $arg_ty)?) -> $ty {
            assert_backend_thread();
            // SAFETY: the call reads the state of this backend and raises nothing.
            unsafe { $call }
        }
    };
}

backend_global!(
    /// Counts the invalidation messages that this backend has read.
    pub invalidation_count -> u64, SharedInvalidMessageCounter
);
backend_global!(pub interrupt_holdoff_count -> u32, InterruptHoldoffCount);
backend_global!(
    /// `temp_file_limit` in kB, or -1 for none.
    pub temp_file_limit -> i32, temp_file_limit
);
backend_global!(isolation_level -> i32, XactIsoLevel);
backend_global!(top_transaction_context -> pg::MemoryContext, TopTransactionContext);
backend_global!(current_memory_context -> pg::MemoryContext, CurrentMemoryContext);

backend_state!(recovery_in_progress() -> bool, pg::RecoveryInProgress());
backend_state!(current_command_id() -> u32, pg::GetCurrentCommandId(false));
backend_state!(current_subxact() -> u32, pg::GetCurrentSubTransactionId());
backend_state!(in_parallel_mode() -> bool, pg::IsInParallelMode());
backend_state!(
    /// Whether the transaction has written something and so has a number.
    has_own_xid() -> bool, pg::GetTopFullTransactionIdIfAny().value != 0
);
backend_state!(xid_is_current(xid: u32) -> bool, pg::TransactionIdIsCurrentTransactionId(xid));
backend_state!(
    /// The next transaction id of the cluster, with its epoch.
    next_full_xid() -> u64, pg::ReadNextFullTransactionId().value
);
backend_state!(
    /// How many transactions of the cluster with an id have ended; other backends change it.
    completion_count() -> u64, (&raw const (*pg::TransamVariables).xactCompletionCount).read_volatile()
);

/// Does a transaction with this id run anywhere in the cluster?
pub fn xid_runs(xid: u32) -> Result<bool, SiftError> {
    // SAFETY: a search in the shared state; its first call can find no memory.
    guard(|| unsafe { pg::TransactionIdIsInProgress(xid) }).map_err(SiftError::from)
}

pub fn is_serializable() -> bool {
    isolation_level() == pg::XACT_SERIALIZABLE as i32
}

/// The context that lives as long as the top transaction, or null outside one.
pub fn top_context() -> *mut HostMemCtx {
    top_transaction_context().cast()
}

/// The context that `palloc` takes memory from now.
pub fn current_context() -> *mut HostMemCtx {
    current_memory_context().cast()
}

/// The id of the current subtransaction, assigned now when it has none.
pub fn current_xid() -> Result<u32, SiftError> {
    assert_backend_thread();
    // SAFETY: the backend is in a transaction or the call raises, and `guard` catches that.
    Ok(guard(|| unsafe { pg::GetCurrentTransactionId() })?)
}

/// The files that the running transaction deletes when it commits, or when it or its subtransaction aborts.
pub fn files_to_delete(on_commit: bool) -> Result<Vec<CRelFileLocator>, SiftError> {
    assert_backend_thread();
    let mut files = core::ptr::null_mut();
    // SAFETY: the call writes the place it is given, and `guard` catches what it raises.
    let count = guard(|| unsafe { pg::smgrGetPendingDeletes(on_commit, &raw mut files) })?;
    // SAFETY: the call returned that many files, or null for none.
    let list = unsafe { crate::guard::opt_slice(files, usize::try_from(count).unwrap_or(0)) };
    let file =
        |at: &pg::RelFileLocator| CRelFileLocator { spc_oid: at.spcOid, db_oid: at.dbOid, rel_number: at.relNumber };
    let copy = list.iter().map(file).collect();
    if !files.is_null() {
        // SAFETY: the list is palloc memory, and its last use was above.
        guard(|| unsafe { pg::pfree(files.cast()) })?;
    }
    Ok(copy)
}

/// Keeps interrupts waiting until it is dropped.
#[derive(Debug)]
#[must_use]
pub struct InterruptHold(PhantomData<*mut ()>);

fn change_interrupt_holdoff(change: impl FnOnce(u32) -> u32) {
    let count = change(interrupt_holdoff_count());
    // SAFETY: only the backend thread writes this global, and `interrupt_holdoff_count` checked the thread.
    unsafe { pg::InterruptHoldoffCount = count };
}

pub fn hold_interrupts() -> InterruptHold {
    change_interrupt_holdoff(|count| count + 1);
    InterruptHold(PhantomData)
}

impl Drop for InterruptHold {
    fn drop(&mut self) {
        change_interrupt_holdoff(|count| count - 1);
    }
}
