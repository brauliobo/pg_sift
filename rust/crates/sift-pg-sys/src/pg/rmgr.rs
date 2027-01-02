use super::{
    BlockNumber, Buffer, EState, GlobalVisState, HeapTuple, ItemPointer, LWLock, List, Page, Relation, Snapshot,
    StringInfo, TransactionId, TupleTableSlot, XLogReaderState,
};
use core::ffi::{c_char, c_int};

pub const DEFAULT_LOCKMETHOD: c_int = 1;
pub const NUM_AUX_PROCS: c_int = if cfg!(feature = "pg17") { 6 } else { 38 };
pub const FATAL: c_int = if cfg!(feature = "pg19") { 23 } else { 22 };

unsafe extern "C-unwind" {
    pub fn RegisterCustomRmgr(rmid: u8, rmgr: *const RmgrData);
    pub fn LWLockHeldByMe(lock: *mut LWLock) -> bool;
    pub fn mask_page_lsn_and_checksum(page: Page);
    pub fn mask_unused_space(page: Page);
    pub static ParallelLeaderProcNumber: c_int;
    pub static process_shared_preload_libraries_in_progress: bool;
    #[cfg(not(feature = "pg19"))]
    pub static BufferDescriptors: *mut u8;
    #[cfg(feature = "pg19")]
    pub fn BufferIsLockedByMe(buffer: Buffer) -> bool;
    pub fn GlobalVisTestFor(rel: Relation) -> *mut GlobalVisState;
    pub fn PredicateLockTID(relation: Relation, tid: ItemPointer, snapshot: Snapshot, tuple_xid: TransactionId);
    pub fn ExecStoreBufferHeapTuple(tuple: HeapTuple, slot: *mut TupleTableSlot, buffer: Buffer)
    -> *mut TupleTableSlot;
    pub fn ExecPrepareExprList(nodes: *mut List, estate: *mut EState) -> *mut List;
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RmgrData {
    pub rm_name: *const c_char,
    pub rm_redo: Option<unsafe extern "C" fn(*mut XLogReaderState)>,
    pub rm_desc: Option<unsafe extern "C" fn(StringInfo, *mut XLogReaderState)>,
    pub rm_identify: Option<unsafe extern "C" fn(u8) -> *const c_char>,
    pub rm_startup: Option<unsafe extern "C" fn()>,
    pub rm_cleanup: Option<unsafe extern "C" fn()>,
    pub rm_mask: Option<unsafe extern "C" fn(*mut c_char, BlockNumber)>,
    pub rm_decode: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *mut core::ffi::c_void)>,
}

// SAFETY: `RmgrData` holds immutable function pointers and a static C string name.
unsafe impl Sync for RmgrData {}

#[cfg(not(feature = "pg19"))]
#[inline]
unsafe fn buf_content_lock(buf: Buffer) -> *mut LWLock {
    const CONTENT_LOCK_OFF: usize = if cfg!(feature = "pg17") { 36 } else { 48 };
    unsafe { BufferDescriptors.add(((buf - 1) as usize) * 64 + CONTENT_LOCK_OFF).cast() }
}

/// Returns whether the current backend holds the content lock on `buf`.
pub unsafe fn buf_locked_by_me(buf: Buffer) -> bool {
    #[cfg(feature = "pg19")]
    unsafe {
        BufferIsLockedByMe(buf)
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        LWLockHeldByMe(buf_content_lock(buf))
    }
}

/// Conditionally acquires the shared content lock on `buf`.
pub unsafe fn buf_share_now(buf: Buffer) -> bool {
    #[cfg(feature = "pg19")]
    unsafe {
        super::ConditionalLockBuffer(buf)
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        super::LWLockConditionalAcquire(buf_content_lock(buf), super::LWLockMode::LW_SHARED)
    }
}
