pub use crate::abi::consts::SIFT_META_QUARANTINED;
pub use crate::hooks::sift_errctx_scope;
use crate::hooks::{
    core_limits, core_tranche_new, core_tranche_register, dsm_try, sift_cache_lru_clear, sift_cache_lru_evict,
    sift_cache_lru_find, sift_cache_lru_oldest, sift_cache_lru_remove, sift_catalog,
};
pub use crate::hooks::{sift_may_inspect_rel, sift_worker_subject};
pub use crate::pg::externs::{RecoveryInProgress, RelationClose};
pub use crate::plan::quarantine::pg::*;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::sys::root_cache_lru::SiftCacheLru;
use sift_pg_agg_abi::sys::root_cache_slot::PgMemCtxCallback;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::guard;
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, QuarKey, QuarShm, QuarState};
use sift_pg_sys::pg::{GetCurrentTimestamp, GetTopTransactionIdIfAny};
#[inline]
pub(crate) fn my_database_id() -> u32 {
    // SAFETY: `MyDatabaseId` is a plain `Oid` backend global initialized at connection startup.
    unsafe { MyDatabaseId }
}
#[repr(C)]
#[derive(Debug)]
pub struct CFlagMemo {
    pub index: u32,
    _pad: u32,
    node: sift_pg_agg_abi::sys::root_cache_lru::SiftCacheLruNode,
    pub flagged: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct CFlagForget {
    pub cb: PgMemCtxCallback,
    pub index: u32,
}
#[repr(C)]
struct CCacheKindLru {
    name: *const c_char,
    oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    counts: *mut c_void,
    bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    ctx: *mut SiftCacheLru,
}
unsafe impl Sync for CCacheKindLru {}
sift_pg_base::pg_backend_local! {
    static QUAR_SHARED: Cell<Option<Option<&'static QuarShm>>> = const { Cell::new(None) };
    pub static QUAR_XACT_HOOKED: Cell<bool> = const { Cell::new(false) };
    static FLAGS_LRU_INIT: Cell<bool> = const { Cell::new(false) };
    static FLAGS_LRU: core::cell::UnsafeCell<SiftCacheLru> = const {
        core::cell::UnsafeCell::new(SiftCacheLru {
            name: c"sift cache quarantine flags".as_ptr(),
            htab_name: c"sift quarantine flags".as_ptr(),
            keysize: core::mem::size_of::<u32>(),
            entrysize: core::mem::size_of::<CFlagMemo>(),
            node_off: core::mem::offset_of!(CFlagMemo, node),
            drop_fn: None,
            hold_in_xact: false,
            kind: ptr::null(),
            cx: ptr::null_mut(),
            htab: ptr::null_mut(),
            lru: sift_pg_base::pg::dlist::EMPTY,
        })
    };
    static FLAG_KIND: core::cell::UnsafeCell<CCacheKindLru> = const {
        core::cell::UnsafeCell::new(CCacheKindLru {
            name: c"core_quarantine_flags".as_ptr(),
            oldest: Some(sift_cache_lru_oldest),
            evict_one: Some(sift_cache_lru_evict),
            evict_all: Some(sift_cache_lru_clear),
            counts: ptr::null_mut(),
            bytes: None,
            ctx: ptr::null_mut(),
        })
    };
}
unsafe extern "C" {
    pub static mut sift_on_corruption: c_int;
    pub static MyDatabaseId: u32;
    static MyDatabaseTableSpace: u32;
    pub static IsUnderPostmaster: bool;
    static ParallelWorkerNumber: c_int;
    pub fn RelationIdGetRelation(relid: u32) -> *mut sift_abi::HostRel;
    pub fn unpack_sql_state(sqlerrcode: c_int) -> *const c_char;
    pub fn LocalExecuteInvalidationMessage(msg: *mut core::ffi::c_char);
}
pub use sift_pg_base::pg::server::sift_result_row;
const QUAR_TABLE: &CStr = c"sift_quarantine_2";
unsafe extern "C" fn init_quar_table(at: *mut c_void, _arg: *mut c_void) {
    // SAFETY: the registry passes the new segment, which `quar_table` asked for with this size.
    unsafe {
        sift_pg_base::zero::zero_slice(at.cast::<QuarShm>(), 1);
        QuarShm::init(&mut *at.cast(), core_tranche_new(&QUAR_TABLE));
    }
}
pub(crate) fn pg_try<T: Default>(f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = T::default();
    unsafe {
        pg_global::result(|| {
            out = f()?;
            Ok(())
        });
    }
    out
}
#[rustfmt::skip]
unsafe extern "C" {
    safe fn sift_entry_pg_relation_info(u32s_0: u32, b0: &mut bool, u32s_1: &mut u32, u32s_2: &mut u32, err: &mut SiftErrBuf) -> SiftStatus;
    safe fn sift_entry_pg_database(b0: &mut bool, u32s_0: u32, err: &mut SiftErrBuf) -> SiftStatus;
    safe fn sift_entry_pg_tablespace(u32s_1: u32, b0: &mut bool, u32s_2: u32, err: &mut SiftErrBuf) -> SiftStatus;
}
sift_pg_base::pg_status! {
    fn sift_entry_pg_locator(p0: *mut sift_abi::HostRel, u32s_0: *mut u32, u32s_1: *mut u32, u32s_2: *mut u32, u32s_3: *mut u32, u32s_4: *mut u32, u32s_5: *mut u32, i32s_0: *mut i32, b0: *mut bool, b1: *mut bool, b2: *mut bool, p1: *mut *mut c_char, p2: *mut *mut sift_abi::HostMemCtx);
    fn sift_entry_pg_meta_format(p0: *mut sift_abi::HostRel, u32s_0: *mut u32, u32s_1: *mut u32, b0: *mut bool, b1: bool, u32s_2: *mut u32);
    fn sift_entry_pg_quarantine_info(b0: *mut bool, p0: *mut sift_abi::HostRel, i32s_0: *mut i32, p1: *mut c_char, u64s_0: u64);
    fn sift_entry_pg_quarantine_mark(p0: *mut sift_abi::HostRel, i32s_1: i32, p2: *const c_char);
    fn sift_entry_pg_quarantine_worker(i32s_0: i32, u32s_0: *mut u32, p0: *mut *mut sift_abi::PgNode, p1: *mut *mut sift_abi::PgNode, b0: *mut bool, i32s_1: *mut i32, u64s_0: u64);
}

#[derive(Debug, Default, Copy, Clone)]
pub(crate) struct RelLocatorInfo {
    pub db: u32,
    pub spc: u32,
    pub rel: u32,
    pub oid: u32,
    pub am: u32,
    pub heap_oid: u32,
    pub kind: i32,
    pub is_temp: bool,
    pub is_ready: bool,
    pub is_unique: bool,
    pub name: *mut c_char,
    pub index_cxt: *mut sift_abi::HostMemCtx,
}

#[derive(Debug, Default, Copy, Clone)]
pub(crate) struct QuarantineWorkerRes {
    pub u32_val: u32,
    pub p0: *mut sift_abi::PgNode,
    pub p1: *mut sift_abi::PgNode,
    pub b0: bool,
    pub i32_val: i32,
}

pub const ERRCODE_FEATURE_NOT_SUPP: i32 = 1088;
pub const ERRCODE_SERIALIZATION_FAIL: i32 = 16777220;
pub(crate) fn rel_fields(index: &HostRel) -> RelLocatorInfo {
    let (mut info, mut eb) = (RelLocatorInfo::default(), SiftErrBuf::uninit_header());
    // SAFETY: `index` is an open relation and each slot is a field of `info`; a failed call leaves the defaults.
    let _ = unsafe {
        sift_entry_pg_locator(
            index.as_ptr(),
            &mut info.db,
            &mut info.spc,
            &mut info.rel,
            &mut info.oid,
            &mut info.am,
            &mut info.heap_oid,
            &mut info.kind,
            &mut info.is_temp,
            &mut info.is_ready,
            &mut info.is_unique,
            &mut info.name,
            &mut info.index_cxt,
            &mut eb,
        )
    };
    info
}
fn entry_pg_relation_info(index_oid: u32) -> Result<(bool, u32, u32), SiftError> {
    let (mut found, mut rel, mut spc) = (false, 0u32, 0u32);
    sift_pg_base::guard::call_host(|err| sift_entry_pg_relation_info(index_oid, &mut found, &mut rel, &mut spc, err))?;
    Ok((found, rel, spc))
}
fn entry_pg_database(db: u32) -> Result<bool, SiftError> {
    let mut exists = false;
    sift_pg_base::guard::call_host(|err| sift_entry_pg_database(&mut exists, db, err))?;
    Ok(exists)
}
fn entry_pg_tablespace(spc: u32, rel: u32) -> Result<bool, SiftError> {
    let mut live = false;
    sift_pg_base::guard::call_host(|err| sift_entry_pg_tablespace(spc, &mut live, rel, err))?;
    Ok(live)
}
/// The status, the flags, whether a write quarantines, and with `live` the flags as the access method reads them.
pub(crate) fn entry_pg_meta_format(index: &HostRel, live: bool) -> Result<(u32, u32, bool, u32), SiftError> {
    let (mut status, mut flags, mut on_write, mut live_flags) = (0u32, 0u32, false, 0u32);
    // SAFETY: `index` is an open relation and the four slots are live; the call catches server errors.
    unsafe {
        host_result!(sift_entry_pg_meta_format(
            index.as_ptr(),
            &mut status,
            &mut flags,
            &mut on_write,
            live,
            &mut live_flags
        ))
    }?;
    Ok((status, flags, on_write, live_flags))
}
/// Reads the cause that the mark in the index keeps into `reason`, and returns whether there is one and its SQLSTATE.
pub(crate) fn entry_pg_quarantine_info(index: &HostRel, reason: &mut [u8]) -> Result<(bool, i32), SiftError> {
    let (mut found, mut code) = (false, 0i32);
    let (at, cap) = (reason.as_mut_ptr().cast(), reason.len() as u64);
    // SAFETY: `index` is an open relation, and the server writes at most `cap` bytes at `at`.
    unsafe { host_result!(sift_entry_pg_quarantine_info(&mut found, index.as_ptr(), &mut code, at, cap)) }?;
    Ok((found, code))
}
pub(crate) fn entry_pg_quarantine_mark(index: &HostRel, code: i32, reason: &CStr) -> Result<(), SiftError> {
    // SAFETY: `index` is an open relation; the server only reads `reason`.
    unsafe { host_result!(sift_entry_pg_quarantine_mark(index.as_ptr(), code, reason.as_ptr())) }
}
enum QuarantineWorkerOp<'a> {
    HookXact,
    EnqueueAsk(u32, &'a CStr),
    IndexIdent(&'a HostRel),
    RegisterFlagForget(Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::HostMemCtx>>, &'a mut CFlagForget),
    CopyErrdata(&'a mut [u8]),
    OpenListed(u32),
    CloseListed(&'a HostRel),
    BgwConnect(&'a mut [u64; 8], u64),
    BgwOpen(u32),
    BgwFinish(Option<&'a HostRel>),
    BgwAbort,
}
/// Dispatches one typed quarantine worker C-entry op.
fn call_quarantine_worker(op: QuarantineWorkerOp<'_>) -> Result<QuarantineWorkerRes, SiftError> {
    let (code, u32_val, p0, p1, u64_val) = match op {
        QuarantineWorkerOp::HookXact => (0, 0, ptr::null_mut(), ptr::null_mut(), 0),
        QuarantineWorkerOp::EnqueueAsk(oid, subj) => (1, oid, subj.as_ptr().cast_mut().cast(), ptr::null_mut(), 0),
        QuarantineWorkerOp::IndexIdent(index) => (2, 0, index.as_ptr().cast(), ptr::null_mut(), 0),
        QuarantineWorkerOp::RegisterFlagForget(cx, forget) => {
            (3, 0, sift_pg_base::pg::borrow::PgRefOpt::as_ptr(cx).cast(), ptr::from_mut(forget).cast(), 0)
        }
        QuarantineWorkerOp::CopyErrdata(reason) => {
            (4, 0, reason.as_mut_ptr().cast(), ptr::null_mut(), reason.len() as u64)
        }
        QuarantineWorkerOp::OpenListed(oid) => (5, oid, ptr::null_mut(), ptr::null_mut(), 0),
        QuarantineWorkerOp::CloseListed(rel) => (6, 0, rel.as_ptr().cast(), ptr::null_mut(), 0),
        QuarantineWorkerOp::BgwConnect(errctx, arg) => (7, 0, errctx.as_mut_ptr().cast(), ptr::null_mut(), arg),
        QuarantineWorkerOp::BgwOpen(oid) => (8, oid, ptr::null_mut(), ptr::null_mut(), 0),
        QuarantineWorkerOp::BgwFinish(rel) => {
            (9, 0, rel.map_or(ptr::null_mut(), |r| r.as_ptr().cast()), ptr::null_mut(), 0)
        }
        QuarantineWorkerOp::BgwAbort => (10, 0, ptr::null_mut(), ptr::null_mut(), 0),
    };
    let mut res = QuarantineWorkerRes { u32_val, p0, p1, b0: false, i32_val: 0 };
    // SAFETY: each `QuarantineWorkerOp` variant constructs valid pointers/lengths for its op code.
    unsafe {
        host_result!(sift_entry_pg_quarantine_worker(
            code,
            &mut res.u32_val,
            &mut res.p0,
            &mut res.p1,
            &mut res.b0,
            &mut res.i32_val,
            u64_val
        ))
    }?;
    Ok(res)
}
pub(crate) fn worker_hook_xact() -> Result<(), SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::HookXact).map(|_| ())
}
pub(crate) fn worker_enqueue_ask(index_oid: u32, subject: &CStr) -> Result<(), SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::EnqueueAsk(index_oid, subject)).map(|_| ())
}
pub(crate) fn worker_index_ident(index: &HostRel) -> Result<*mut c_char, SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::IndexIdent(index)).map(|r| r.p1.cast())
}
pub(crate) fn worker_register_flag_forget(
    cx: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostMemCtx>>,
    forget: &mut CFlagForget,
) -> Result<(), SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::RegisterFlagForget(cx, forget)).map(|_| ())
}
pub(crate) fn worker_copy_errdata(reason: &mut [u8]) -> Result<i32, SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::CopyErrdata(reason)).map(|r| r.i32_val)
}
pub(crate) fn worker_open_listed(indexoid: u32) -> Result<*mut HostRel, SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::OpenListed(indexoid)).map(|r| r.p1.cast())
}
pub(crate) fn worker_close_listed(rel: &HostRel) -> Result<(), SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::CloseListed(rel)).map(|_| ())
}
pub(crate) fn worker_bgw_connect(errctx: &mut [u64; 8], main_arg: u64) -> Result<u32, SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::BgwConnect(errctx, main_arg)).map(|r| r.u32_val)
}
pub(crate) fn worker_bgw_open(indexoid: u32) -> Result<*mut HostRel, SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::BgwOpen(indexoid)).map(|r| r.p0.cast())
}
pub(crate) fn worker_bgw_finish(rel: Option<&HostRel>) -> Result<(), SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::BgwFinish(rel)).map(|_| ())
}
pub(crate) fn worker_bgw_abort() -> Result<(), SiftError> {
    call_quarantine_worker(QuarantineWorkerOp::BgwAbort).map(|_| ())
}
/* ---- Quarantine host helpers & public APIs (replaces core_quarantine_pg.c) ---- */
/// The shared table of damaged indexes, or `None` when the server has no room for it.
pub fn quar_table() -> Result<Option<&'static QuarShm>, SiftError> {
    if let Some(table) = QUAR_SHARED.get() {
        return Ok(table);
    }
    // SAFETY: the registry calls `init_quar_table` once, before any other process can map the segment.
    let at = unsafe { dsm_try(QUAR_TABLE, size_of::<QuarShm>(), init_quar_table) }?;
    // SAFETY: the segment holds a valid table, and it stays mapped until the process ends.
    let table = unsafe { at.cast::<QuarShm>().as_ref() };
    if let Some(table) = table {
        // SAFETY: names the lock tranche in this process.
        guard(|| unsafe { core_tranche_register(table.tranche, &QUAR_TABLE) })?;
    }
    QUAR_SHARED.set(Some(table));
    Ok(table)
}
pub fn quarantine_state() -> Result<QuarState, SiftError> {
    Ok(QuarState::of(quar_table()?))
}
pub use self::sift_worker_subject as quar_host_worker_subject;
pub(crate) fn in_recovery() -> bool {
    // SAFETY: a read of the server's state on the backend thread.
    unsafe { RecoveryInProgress() }
}
pub(crate) fn under_postmaster() -> bool {
    // SAFETY: a plain `bool` global of the backend.
    unsafe { IsUnderPostmaster }
}
pub(crate) fn current_timestamp() -> i64 {
    GetCurrentTimestamp()
}
pub fn sift_quar_is_sift_index(rel: &HostRel) -> bool {
    use sift_pg_base::pg::RelFields as _;
    if !rel.is_index() {
        return false;
    }
    // SAFETY: the access method OIDs of the extension, which live as long as the backend.
    let cat = unsafe { &*sift_catalog() };
    let am = rel.access_method();
    am == cat.am || am == cat.col_am || am == cat.preagg_am || am == cat.proj_am || am == cat.scope_am
}
pub fn quar_host_file_current(e: &CQuarEntry) -> Result<bool, SiftError> {
    let (found, rel, spc) = entry_pg_relation_info(e.indexoid)?;
    Ok(if found {
        // SAFETY: `MyDatabaseTableSpace` is a plain `Oid` backend global.
        let my_ts = unsafe { MyDatabaseTableSpace };
        sift_quarantine::inspection::rel_file_matches(rel, spc, my_ts, e.file.rel, e.file.spc)
    } else {
        false
    })
}
pub fn quar_host_db_exists(db: u32) -> Result<bool, SiftError> {
    entry_pg_database(db)
}
pub fn quar_host_spill_live(k: &QuarKey) -> Result<bool, SiftError> {
    if k.db != my_database_id() {
        return quar_host_db_exists(k.db);
    }
    entry_pg_tablespace(k.spc, k.rel)
}
pub(crate) fn quar_host_peek(index: &HostRel) -> Result<(u32, u32, bool), SiftError> {
    let (status, flags, on_write, _) = entry_pg_meta_format(index, false)?;
    Ok((status, flags, on_write))
}
pub(crate) fn flags_lru_ptr() -> *mut SiftCacheLru {
    FLAGS_LRU.with(|lru| {
        let lp = lru.get();
        if !FLAGS_LRU_INIT.get() {
            FLAG_KIND.with(|fk| {
                let kp = fk.get();
                // SAFETY: backend-local single-threaded initialization of `FLAGS_LRU` / `FLAG_KIND`.
                unsafe {
                    if let (Some(k), Some(l)) = (sift_pg_base::opt_mut(kp), sift_pg_base::opt_mut(lp)) {
                        k.ctx = lp;
                        l.kind = kp.cast();
                    }
                }
            });
            FLAGS_LRU_INIT.set(true);
        }
        lp
    })
}
pub unsafe fn flag_forget_rs(arg: *mut CFlagForget) {
    // SAFETY: `arg` is a `CFlagForget` callback registered on the index's memory context.
    unsafe {
        let Some(f) = sift_pg_base::opt_ref(arg) else {
            return;
        };
        let idx = f.index;
        let lru = flags_lru_ptr();
        let m = sift_cache_lru_find(lru, (&raw const idx).cast());
        if !m.is_null() {
            sift_cache_lru_remove(lru, m);
        }
    }
}
pub fn quar_host_on_corruption() -> c_int {
    // SAFETY: `sift_on_corruption` is a plain GUC `c_int` backend global.
    unsafe { sift_on_corruption }
}
pub fn quar_host_has_top_xid() -> bool {
    GetTopTransactionIdIfAny() != 0
}
pub fn is_parallel_worker() -> bool {
    // SAFETY: `ParallelWorkerNumber` is a plain `c_int` backend global.
    unsafe { ParallelWorkerNumber >= 0 }
}
pub fn sift_quar_entries() -> c_int {
    core_limits()[2] as i32
}
