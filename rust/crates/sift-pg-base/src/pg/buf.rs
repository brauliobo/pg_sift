//! Direct PostgreSQL 17/18/19-portable buffer, page, WAL, and transaction helpers.

use core::ffi::c_int;

use sift_abi::HostRel;
use sift_pg_sys::{PageHeaderData, RelationData, pg_layout};

use super::externs;
use super::server;

/// Reads a block from `rel` in `MAIN_FORKNUM` with `RBM_NORMAL` via `ReadBuffer()`.
///
/// # Safety
/// `rel` must be a live PostgreSQL `Relation`. May `ereport(ERROR)`.
pub use externs::ReadBuffer as read_buffer;

/// Reads a block from `rel` via `ReadBufferExtended()`.
///
/// # Safety
/// `rel` must be a live `Relation`; `strategy` may be null. May `ereport(ERROR)`.
pub use externs::ReadBufferExtended as read_buffer_extended;

#[inline(always)]
fn buffer_is_valid(buf: i32) -> bool {
    buf != pg_layout().invalidbuffer
}

/// Releases a pinned buffer via `ReleaseBuffer()` (no-op for `InvalidBuffer`).
///
/// # Safety
/// `buf` must be `InvalidBuffer` or a valid pinned buffer held by the current backend.
#[inline(always)]
pub unsafe fn release_buffer(buf: i32) {
    if !buffer_is_valid(buf) {
        return;
    }
    // SAFETY: Caller owns the buffer pin.
    unsafe { sift_pg_sys::pg::ReleaseBuffer(buf as c_int) };
}

/// Unlocks and releases a pinned, locked buffer via `UnlockReleaseBuffer()` (no-op for `InvalidBuffer`).
///
/// # Safety
/// `buf` must be `InvalidBuffer` or a valid pinned and locked buffer held by the current backend.
#[inline(always)]
pub unsafe fn unlock_release_buffer(buf: i32) {
    if !buffer_is_valid(buf) {
        return;
    }
    // SAFETY: Caller owns the buffer pin and lock.
    unsafe { sift_pg_sys::pg::UnlockReleaseBuffer(buf as c_int) };
}

/// Returns the number of blocks in `fork` of `rel` via `RelationGetNumberOfBlocksInFork()`.
///
/// # Safety
/// `rel` must be a live PostgreSQL `Relation`.
#[inline(always)]
pub unsafe fn rel_nblocks(rel: *mut RelationData, fork: i32) -> u32 {
    // SAFETY: `RelationData` and `HostRel` are both opaque PG `RelationData` handles.
    unsafe { server::RelationGetNumberOfBlocksInFork(rel.cast::<HostRel>(), fork as c_int) }
}

/// Initializes a PostgreSQL page header via `PageInit()`.
///
/// # Safety
/// `page` must be a writable buffer of at least `page_size` bytes.
pub use externs::PageInit as page_init;

/// Returns free space in bytes on `page` via `PageGetFreeSpace()`.
///
/// # Safety
/// `page` must point to a valid initialized PostgreSQL page.
pub use externs::PageGetFreeSpace as page_free_space;

/// Reads `pd_lower` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
pub use sift_pg_sys::pg_page_hdr_lower as page_lower;

/// Reads `pd_upper` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
pub use sift_pg_sys::pg_page_hdr_upper as page_upper;

/// Reads `pd_special` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
pub use sift_pg_sys::pg_page_hdr_special as page_special;

/// Reads `pd_flags` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
pub use sift_pg_sys::pg_page_hdr_flags as page_flags;

/// Reads the 64-bit page LSN directly from `PageHeaderData.pd_lsn` (zero FFI).
///
/// # Safety
/// `page` must be null or point to a live `PageHeaderData`.
#[inline(always)]
pub unsafe fn page_lsn(page: *const PageHeaderData) -> u64 {
    if page.is_null() {
        return 0;
    }
    // SAFETY: `PageXLogRecPtr` consists of two `u32`s (`xlogid`, `xrecoff`).
    unsafe {
        let ptr = page.byte_add(pg_layout().page_lsn).cast::<u32>();
        let hi = ptr.read_unaligned();
        let lo = ptr.add(1).read_unaligned();
        (u64::from(hi) << 32) | u64::from(lo)
    }
}

/// Begins a WAL record assembly via `XLogBeginInsert()`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread inside a critical section.
pub use externs::XLogBeginInsert as xlog_begin_insert;

/// Registers a buffer with the current WAL record via `XLogRegisterBuffer()`.
///
/// # Safety
/// Must be called between `xlog_begin_insert()` and `xlog_insert()`.
pub use externs::XLogRegisterBuffer as xlog_register_buffer;

/// Registers main WAL record data via `XLogRegisterData()`.
///
/// # Safety
/// `data` must remain valid until `xlog_insert()` returns.
pub use externs::XLogRegisterData as xlog_register_data;

/// Registers per-buffer WAL data via `XLogRegisterBufData()`.
///
/// # Safety
/// `data` must remain valid until `xlog_insert()` returns.
pub use externs::XLogRegisterBufData as xlog_register_buf_data;

/// Inserts the assembled WAL record via `XLogInsert()`, returning its LSN.
///
/// # Safety
/// Must follow `xlog_begin_insert()` and matching buffer/data registrations.
pub use externs::XLogInsert as xlog_insert;

/// Sets WAL record flags via `XLogSetRecordFlags()`.
///
/// # Safety
/// Must be called between `xlog_begin_insert()` and `xlog_insert()`.
pub use externs::XLogSetRecordFlags as xlog_set_record_flags;

/// Returns the current `CommandId` via `GetCurrentCommandId()`.
///
/// # Safety
/// Must be called inside a PostgreSQL transaction.
pub use externs::GetCurrentCommandId as current_command_id;

/// Returns the current `SubTransactionId` via `GetCurrentSubTransactionId()`.
///
/// # Safety
/// Must be called inside a PostgreSQL transaction.
pub use externs::GetCurrentSubTransactionId as current_subxid;

/// Returns `true` if `xid` committed via `TransactionIdDidCommit()`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
pub use externs::TransactionIdDidCommit as xid_did_commit;

/// Returns `true` if `xid` is currently in progress via `TransactionIdIsInProgress()`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
pub use externs::TransactionIdIsInProgress as xid_is_in_progress;

/// Returns `true` if `xid` is treated as in-progress by `snapshot`.
///
/// # Safety
/// `snapshot` must be a live MVCC `Snapshot`.
pub use externs::XidInMVCCSnapshot as xid_in_mvcc_snapshot;
