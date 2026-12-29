//! Direct PostgreSQL 17/18/19-portable buffer, page, WAL, and transaction helpers.

use core::ffi::c_int;

use sift_abi::handles::BufferAccessStrategyData;
use sift_abi::{HostRel, HostSnap};
use sift_pg_sys::{
    PageHeaderData, RelationData, pg_layout, pg_page_hdr_flags, pg_page_hdr_lower,
    pg_page_hdr_special, pg_page_hdr_upper,
};

use crate::abi::pg_types::CRelFileLocator;

use super::externs;
use super::server;

/// Reads a block from `rel` in `MAIN_FORKNUM` with `RBM_NORMAL` via `ReadBuffer()`.
///
/// # Safety
/// `rel` must be a live PostgreSQL `Relation`. May `ereport(ERROR)`.
#[inline(always)]
pub unsafe fn read_buffer(rel: *mut RelationData, blkno: u32) -> i32 {
    // SAFETY: Caller guarantees `rel` is a live `Relation`.
    unsafe { externs::ReadBuffer(rel, blkno) }
}

/// Reads a block from `rel` via `ReadBufferExtended()`.
///
/// # Safety
/// `rel` must be a live `Relation`; `strategy` may be null. May `ereport(ERROR)`.
#[inline(always)]
pub unsafe fn read_buffer_extended(
    rel: *mut RelationData,
    fork: i32,
    blkno: u32,
    mode: i32,
    strategy: *mut BufferAccessStrategyData,
) -> i32 {
    // SAFETY: Caller guarantees `rel` and optional `strategy` are valid.
    unsafe { externs::ReadBufferExtended(rel, fork as c_int, blkno, mode as c_int, strategy) }
}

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
    unsafe { externs::ReleaseBuffer(buf as c_int) };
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
    unsafe { externs::UnlockReleaseBuffer(buf as c_int) };
}

/// Acquires or releases a content lock on `buf` via `sift_pg_lock_buffer()` (PG 17/18/19-portable).
///
/// No-op for `InvalidBuffer`.
///
/// # Safety
/// `buf` must be `InvalidBuffer` or a valid pinned buffer; `mode` must be `BUFFER_LOCK_*`.
#[inline(always)]
pub unsafe fn lock_buffer(buf: i32, mode: i32) {
    if !buffer_is_valid(buf) {
        return;
    }
    // SAFETY: Caller owns the buffer pin and supplies a valid lock mode.
    unsafe { externs::sift_pg_lock_buffer(buf as c_int, mode as c_int) };
}

/// Attempts to acquire an exclusive lock on `buf` without blocking (`false` for `InvalidBuffer`).
///
/// # Safety
/// `buf` must be `InvalidBuffer` or a valid pinned buffer.
#[inline(always)]
pub unsafe fn conditional_lock_buffer(buf: i32) -> bool {
    if !buffer_is_valid(buf) {
        return false;
    }
    // SAFETY: Caller owns the buffer pin.
    unsafe { externs::ConditionalLockBuffer(buf as c_int) }
}

/// Returns the block number of a pinned buffer via `BufferGetBlockNumber()` (`InvalidBlockNumber` for `InvalidBuffer`).
///
/// # Safety
/// `buf` must be `InvalidBuffer` or a valid pinned buffer.
#[inline(always)]
pub unsafe fn buffer_block_number(buf: i32) -> u32 {
    if !buffer_is_valid(buf) {
        return pg_layout().invalidblocknumber;
    }
    // SAFETY: Caller holds a pin on `buf`.
    unsafe { externs::BufferGetBlockNumber(buf) }
}

/// Reads `(locator, forknum, blknum)` of a pinned buffer via `BufferGetTag()`.
///
/// # Safety
/// `buf` must be `InvalidBuffer` or a valid pinned buffer.
#[inline]
pub unsafe fn buffer_tag(buf: i32) -> (CRelFileLocator, i32, u32) {
    let mut locator = CRelFileLocator {
        spc_oid: 0,
        db_oid: 0,
        rel_number: 0,
    };
    let mut fork: c_int = 0;
    let mut blk: u32 = pg_layout().invalidblocknumber;
    if !buffer_is_valid(buf) {
        return (locator, fork, blk);
    }
    // SAFETY: All three out-parameters are valid stack locals.
    unsafe { externs::BufferGetTag(buf as c_int, &raw mut locator, &raw mut fork, &raw mut blk) };
    (locator, fork, blk)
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
#[inline(always)]
pub unsafe fn page_init(page: *mut u8, page_size: usize, special_size: usize) {
    // SAFETY: Caller guarantees `page` is writable for `page_size` bytes.
    unsafe { externs::PageInit(page, page_size, special_size) };
}

/// Returns free space in bytes on `page` via `PageGetFreeSpace()`.
///
/// # Safety
/// `page` must point to a valid initialized PostgreSQL page.
#[inline(always)]
pub unsafe fn page_free_space(page: *const u8) -> usize {
    // SAFETY: Caller guarantees `page` is an initialized PG page.
    unsafe { externs::PageGetFreeSpace(page) }
}

/// Reads `pd_lower` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
#[inline(always)]
pub unsafe fn page_lower(page: *const PageHeaderData) -> u16 {
    // SAFETY: Caller guarantees `page` is a live `PageHeaderData`.
    unsafe { pg_page_hdr_lower(page) }
}

/// Reads `pd_upper` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
#[inline(always)]
pub unsafe fn page_upper(page: *const PageHeaderData) -> u16 {
    // SAFETY: Caller guarantees `page` is a live `PageHeaderData`.
    unsafe { pg_page_hdr_upper(page) }
}

/// Reads `pd_special` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
#[inline(always)]
pub unsafe fn page_special(page: *const PageHeaderData) -> u16 {
    // SAFETY: Caller guarantees `page` is a live `PageHeaderData`.
    unsafe { pg_page_hdr_special(page) }
}

/// Reads `pd_flags` directly from a `PageHeaderData` (zero FFI).
///
/// # Safety
/// `page` must point to a live `PageHeaderData`.
#[inline(always)]
pub unsafe fn page_flags(page: *const PageHeaderData) -> u16 {
    // SAFETY: Caller guarantees `page` is a live `PageHeaderData`.
    unsafe { pg_page_hdr_flags(page) }
}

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
#[inline(always)]
pub unsafe fn xlog_begin_insert() {
    // SAFETY: Caller upholds PG WAL-insertion protocol.
    unsafe { externs::XLogBeginInsert() };
}

/// Registers a buffer with the current WAL record via `XLogRegisterBuffer()`.
///
/// # Safety
/// Must be called between `xlog_begin_insert()` and `xlog_insert()`.
#[inline(always)]
pub unsafe fn xlog_register_buffer(block_id: u8, buf: i32, flags: u8) {
    // SAFETY: Caller upholds PG WAL-insertion protocol.
    unsafe { externs::XLogRegisterBuffer(block_id, buf as c_int, flags) };
}

/// Registers main WAL record data via `XLogRegisterData()`.
///
/// # Safety
/// `data` must remain valid until `xlog_insert()` returns.
#[inline(always)]
pub unsafe fn xlog_register_data(data: *mut u8, len: u32) {
    // SAFETY: Caller guarantees `data` stays alive through `xlog_insert()`.
    unsafe { externs::XLogRegisterData(data, len) };
}

/// Registers per-buffer WAL data via `XLogRegisterBufData()`.
///
/// # Safety
/// `data` must remain valid until `xlog_insert()` returns.
#[inline(always)]
pub unsafe fn xlog_register_buf_data(block_id: u8, data: *mut u8, len: u32) {
    // SAFETY: Caller guarantees `data` stays alive through `xlog_insert()`.
    unsafe { externs::XLogRegisterBufData(block_id, data, len) };
}

/// Inserts the assembled WAL record via `XLogInsert()`, returning its LSN.
///
/// # Safety
/// Must follow `xlog_begin_insert()` and matching buffer/data registrations.
#[inline(always)]
pub unsafe fn xlog_insert(rmid: u8, info: u8) -> u64 {
    // SAFETY: Caller upholds PG WAL-insertion protocol.
    unsafe { externs::XLogInsert(rmid, info) }
}

/// Sets WAL record flags via `XLogSetRecordFlags()`.
///
/// # Safety
/// Must be called between `xlog_begin_insert()` and `xlog_insert()`.
#[inline(always)]
pub unsafe fn xlog_set_record_flags(flags: u8) {
    // SAFETY: Caller upholds PG WAL-insertion protocol.
    unsafe { externs::XLogSetRecordFlags(flags) };
}

/// Returns the current `CommandId` via `GetCurrentCommandId()`.
///
/// # Safety
/// Must be called inside a PostgreSQL transaction.
#[inline(always)]
pub unsafe fn current_command_id(used: bool) -> u32 {
    // SAFETY: Caller guarantees an active PG transaction.
    unsafe { externs::GetCurrentCommandId(used) }
}

/// Returns the current `SubTransactionId` via `GetCurrentSubTransactionId()`.
///
/// # Safety
/// Must be called inside a PostgreSQL transaction.
#[inline(always)]
pub unsafe fn current_subxid() -> u32 {
    // SAFETY: Caller guarantees an active PG transaction.
    unsafe { externs::GetCurrentSubTransactionId() }
}

/// Returns `true` if `xid` committed via `TransactionIdDidCommit()`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
#[inline(always)]
pub unsafe fn xid_did_commit(xid: u32) -> bool {
    // SAFETY: Caller guarantees a valid backend thread.
    unsafe { externs::TransactionIdDidCommit(xid) }
}

/// Returns `true` if `xid` is currently in progress via `TransactionIdIsInProgress()`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
#[inline(always)]
pub unsafe fn xid_is_in_progress(xid: u32) -> bool {
    // SAFETY: Caller guarantees a valid backend thread.
    unsafe { externs::TransactionIdIsInProgress(xid) }
}

/// Returns `true` if `xid` is treated as in-progress by `snapshot`.
///
/// # Safety
/// `snapshot` must be a live MVCC `Snapshot`.
#[inline(always)]
pub unsafe fn xid_in_mvcc_snapshot(xid: u32, snapshot: *mut HostSnap) -> bool {
    // SAFETY: Caller guarantees `snapshot` is a live MVCC snapshot.
    unsafe { externs::XidInMVCCSnapshot(xid, snapshot) }
}

/// Returns `true` if `a` precedes `b` in modulo-2^32 transaction ID order.
#[inline(always)]
pub fn xid_precedes(a: u32, b: u32) -> bool {
    // SAFETY: Pure arithmetic helper exported by the host.
    unsafe { externs::sift_pg_xid_precedes(a, b) }
}
