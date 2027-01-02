use core::ffi::{c_char, c_int, c_void};

use super::{
    Bitmapset, BlockNumber, Buffer, Datum, FormData_pg_attribute, GlobalVisState, HASH_SEQ_STATUS, HASHCTL, IndexInfo,
    IndexStmt, LWLock, List, MemoryContext, Node, NodeTag, OffsetNumber, Oid, RangeVar, Relation,
    SharedInvalRelcacheMsg, SharedInvalidationMessage, SysCacheIdentifier, TableScanDescData, TransactionId,
    XLogRecPtr,
};

pub const PG_LWLOCK_XACT_TRUNCATION: usize = 44;
pub const T_INDEX_ELEM: NodeTag = NodeTag(NodeTag::T_DefElem.0 - 1);

#[repr(C)]
pub struct IndexElem {
    pub type_: NodeTag,
    pub name: *mut c_char,
    pub expr: *mut Node,
    pub indexcolname: *mut c_char,
    pub collation: *mut List,
    pub opclass: *mut List,
    pub opclassopts: *mut List,
    pub ordering: c_int,
    pub nulls_ordering: c_int,
}

#[repr(C)]
pub struct FormData_pg_description {
    pub objoid: Oid,
    pub classoid: Oid,
    pub objsubid: i32,
}

#[repr(C)]
pub struct MemoryContextHeader {
    pub type_: NodeTag,
    pub is_reset: bool,
    pub allow_in_crit_section: bool,
    pub mem_allocated: usize,
    pub methods: *const c_void,
    pub parent: *mut MemoryContextHeader,
    pub firstchild: *mut MemoryContextHeader,
    pub prevchild: *mut MemoryContextHeader,
    pub nextchild: *mut MemoryContextHeader,
}

#[repr(C)]
pub struct HeapScanDescPrefix {
    pub rs_base: TableScanDescData,
    pub rs_nblocks: BlockNumber,
    pub rs_startblock: BlockNumber,
    pub rs_numblocks: BlockNumber,
    pub rs_inited: bool,
    pub rs_coffset: OffsetNumber,
    pub rs_cblock: BlockNumber,
    pub rs_cbuf: Buffer,
}

/// Increments `scan->instrument->nsearches` on PG 18+ (no-op on PG 17).
///
/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[inline]
pub unsafe fn index_scan_count_search(scan: *mut super::IndexScanDescData) {
    #[cfg(feature = "pg17")]
    {
        let _ = scan;
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        if !(*scan).instrument.is_null() {
            (*(*scan).instrument).nsearches += 1;
        }
    }
}

/// Returns whether a column attribute is a virtual generated column (PG 18+).
#[inline]
pub const fn attr_is_virtual(att: &FormData_pg_attribute) -> bool {
    #[cfg(feature = "pg17")]
    {
        let _ = att;
        false
    }
    #[cfg(not(feature = "pg17"))]
    {
        att.attgenerated == b'v' as c_char
    }
}

#[repr(C)]
struct FfiFramePrefix {
    prev: *mut FfiFramePrefix,
    caller_cx: *mut c_void,
    rel: *mut c_void,
}

unsafe extern "C" {
    fn sift_ffi_frame_slot() -> *mut *mut FfiFramePrefix;
}

/// Records `rel` on the innermost FFI frame when none is set yet.
#[inline]
pub fn note_corrupt_rel(rel: *mut c_void) {
    // SAFETY: `sift_ffi_frame_slot` returns the active frame slot for the current backend.
    unsafe {
        let top = *sift_ffi_frame_slot();
        if !top.is_null() && (*top).rel.is_null() {
            (*top).rel = rel;
        }
    }
}

pub type RawVoid = c_void;

#[macro_export]
macro_rules! c_pg_callbacks {
    (@one $(#[$meta:meta])* $vis:vis [export] $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr) => {
        $(#[$meta])*
        const _: () = {
            #[unsafe(export_name = concat!("sift.export.", stringify!($name)))]
            static MARK: u8 = 0;
        };
        $(#[$meta])*
        #[unsafe(no_mangle)]
        #[allow(unused_braces)]
        $vis extern "C" fn $name($($arg: $ty),*) -> $ret {
            // SAFETY: invoked by PostgreSQL on the backend thread with valid handles.
            unsafe { $body }
        }
    };
    (@one $(#[$meta:meta])* $vis:vis [c] $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr) => {
        $(#[$meta])*
        #[allow(unused_braces)]
        $vis extern "C" fn $name($($arg: $ty),*) -> $ret {
            // SAFETY: invoked by PostgreSQL on the backend thread with valid handles.
            unsafe { $body }
        }
    };
    (@one $(#[$meta:meta])* $vis:vis [unwind] $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr) => {
        $(#[$meta])*
        #[allow(unused_braces)]
        $vis extern "C-unwind" fn $name($($arg: $ty),*) -> $ret {
            // SAFETY: invoked by PostgreSQL on the backend thread with valid handles.
            unsafe { $body }
        }
    };
    ($($(#[$meta:meta])* $vis:vis [$kind:ident] $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $($crate::c_pg_callbacks!(@one $(#[$meta])* $vis [$kind] $name($($arg: $ty),*) -> $ret => $body);)*
    };
}

/// Converts a raw function pointer from C FFI to a typed function pointer `F`.
///
/// # Safety
/// `p` must be a valid function pointer with ABI matching `F`.
#[inline]
pub unsafe fn fn_from_ptr<F: Copy>(p: *mut u8) -> F {
    // SAFETY: caller guarantees `p` has the ABI of `F` and `F` is a function pointer.
    unsafe { core::ptr::read((&raw const p).cast()) }
}

/// Returns a zero-initialized `MaybeUninit<HASHCTL>`.
#[inline]
pub fn zeroed_hashctl() -> core::mem::MaybeUninit<HASHCTL> {
    core::mem::MaybeUninit::zeroed()
}

/// Returns a zero-initialized `MaybeUninit<HASH_SEQ_STATUS>`.
#[inline]
pub fn zeroed_hash_seq() -> core::mem::MaybeUninit<HASH_SEQ_STATUS> {
    core::mem::MaybeUninit::zeroed()
}

/// Sends and locally executes a relcache invalidation message.
///
/// # Safety
/// Must be called on the backend thread inside a valid transaction.
#[inline]
pub unsafe fn send_relcache_inval(db_id: Oid, rel_id: Oid) {
    // SAFETY: `SharedInvalidationMessage` is a C union whose `rc` member is `SharedInvalRelcacheMsg`.
    unsafe {
        let mut msg = core::mem::MaybeUninit::<SharedInvalidationMessage>::zeroed();
        *msg.as_mut_ptr().cast::<SharedInvalRelcacheMsg>() =
            SharedInvalRelcacheMsg { id: -2, dbId: db_id, relId: rel_id };
        SendSharedInvalidMessages(msg.as_ptr(), 1);
        super::LocalExecuteInvalidationMessage(msg.as_mut_ptr());
    }
}

#[repr(C)]
pub struct SharedInvalCatcacheMsg {
    pub id: i8,
    pub dbId: Oid,
    pub hashValue: u32,
}

/// Sends a catcache shared invalidation message.
///
/// # Safety
/// Must be called on the backend thread inside a valid transaction.
#[inline]
pub unsafe fn send_catcache_inval(cache_id: i8, db_id: Oid, hash_value: u32) {
    // SAFETY: `SharedInvalidationMessage` is a C union whose `cc` member is `SharedInvalCatcacheMsg`.
    unsafe {
        let mut msg = core::mem::MaybeUninit::<SharedInvalidationMessage>::zeroed();
        *msg.as_mut_ptr().cast::<SharedInvalCatcacheMsg>() =
            SharedInvalCatcacheMsg { id: cache_id, dbId: db_id, hashValue: hash_value };
        SendSharedInvalidMessages(msg.as_ptr(), 1);
    }
}

unsafe extern "C-unwind" {
    pub static mut PortalContext: MemoryContext;

    pub fn errhint_internal(fmt: *const c_char, ...) -> c_int;
    pub fn ReleaseAndReadBuffer(buffer: Buffer, relation: Relation, blockNum: BlockNumber) -> Buffer;
    pub fn SendSharedInvalidMessages(msgs: *const SharedInvalidationMessage, n: c_int);
    pub fn XLogFlush(record: XLogRecPtr);
    pub fn GetXLogInsertEndRecPtr() -> XLogRecPtr;
    pub fn index_insert_cleanup(indexRelation: Relation, indexInfo: *mut IndexInfo);

    pub fn GetComment(oid: Oid, classoid: Oid, subid: c_int) -> *mut c_char;
    pub fn ChooseRelationName(
        name1: *const c_char,
        name2: *const c_char,
        label: *const c_char,
        namespaceid: Oid,
        isconstraint: bool,
    ) -> *mut c_char;
    pub fn transformIndexStmt(relid: Oid, stmt: *mut IndexStmt, queryString: *const c_char) -> *mut IndexStmt;
    pub fn WaitForOlderSnapshots(limitXmin: TransactionId, progress: bool);
    pub fn bms_next_member(a: *const Bitmapset, prevbit: c_int) -> c_int;
    pub fn GetUserNameFromId(roleid: Oid, noerr: bool) -> *mut c_char;
    pub fn GetSysCacheHashValue(cacheId: SysCacheIdentifier, key1: Datum, key2: Datum, key3: Datum, key4: Datum)
    -> u32;
    pub fn makeRangeVar(schemaname: *mut c_char, relname: *mut c_char, location: c_int) -> *mut RangeVar;
    pub fn IsSubTransaction() -> bool;

    #[cfg(feature = "pg17")]
    pub fn GlobalVisTestIsRemovableXid(state: *mut GlobalVisState, xid: TransactionId) -> bool;
    #[cfg(not(feature = "pg17"))]
    pub fn GlobalVisTestIsRemovableXid(state: *mut GlobalVisState, xid: TransactionId, update: bool) -> bool;
}

/// Returns a pointer to `XactTruncationLock`.
///
/// # Safety
/// Must be called after PostgreSQL shared memory initialization.
#[inline]
pub unsafe fn xact_truncation_lock() -> *mut LWLock {
    // SAFETY: `MainLWLockArray` is initialized by PostgreSQL and `PG_LWLOCK_XACT_TRUNCATION` is a fixed main lock.
    unsafe { &raw mut (*super::MainLWLockArray.add(PG_LWLOCK_XACT_TRUNCATION)).lock }
}

/// Cross-version `BufferLockMode` constructor (`i32` on PG 17/18, `u32` on PG 19).
#[inline]
pub const fn buf_lock_mode(mode: c_int) -> super::BufferLockMode {
    #[cfg(feature = "pg19")]
    {
        super::BufferLockMode(mode as u32)
    }
    #[cfg(not(feature = "pg19"))]
    {
        super::BufferLockMode(mode)
    }
}

/// Cross-version `TransactionIdPrecedes` (inline in PG 19).
#[inline]
pub const fn xid_precedes(a: TransactionId, b: TransactionId) -> bool {
    if a < 3 || b < 3 { a < b } else { (a.wrapping_sub(b) as i32) < 0 }
}

/// Cross-version wrapper for `GlobalVisTestIsRemovableXid`.
///
/// # Safety
/// `state` must be a valid `GlobalVisState`.
#[inline]
pub unsafe fn global_vis_test_is_removable_xid(state: *mut GlobalVisState, xid: TransactionId) -> bool {
    #[cfg(feature = "pg17")]
    // SAFETY: caller guarantees `state` is valid.
    unsafe {
        GlobalVisTestIsRemovableXid(state, xid)
    }
    #[cfg(not(feature = "pg17"))]
    // SAFETY: caller guarantees `state` is valid.
    unsafe {
        GlobalVisTestIsRemovableXid(state, xid, true)
    }
}
