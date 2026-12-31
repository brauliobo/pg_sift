//! The state of the running transaction of this backend.

use sift_pg_sys::pg;

pub fn current_subxact() -> u32 {
    // SAFETY: it only reads the transaction state of this process.
    unsafe { pg::GetCurrentSubTransactionId() }
}

pub fn in_parallel_mode() -> bool {
    // SAFETY: as above.
    unsafe { pg::IsInParallelMode() }
}

/// Whether the transaction has written something and so has a number.
pub fn has_own_xid() -> bool {
    // SAFETY: as above.
    unsafe { pg::GetTopFullTransactionIdIfAny() }.value != 0
}
