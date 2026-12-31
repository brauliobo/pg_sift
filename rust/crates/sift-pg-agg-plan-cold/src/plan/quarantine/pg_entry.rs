pub use crate::abi::consts::SIFT_META_QUARANTINED;
pub use crate::hooks::sift_errctx_scope;
use crate::hooks::{
    core_limits, core_tranche_new, core_tranche_register, dsm_try, sift_cache_lru_clear, sift_cache_lru_evict,
    sift_cache_lru_find, sift_cache_lru_oldest, sift_cache_lru_remove, sift_catalog,
};
pub use crate::hooks::{sift_may_inspect_rel, sift_worker_subject};
use crate::pg::externs::GetTopTransactionIdIfAny;
pub use crate::pg::externs::{GetCurrentTimestamp, IsTransactionState, RecoveryInProgress, RelationClose};
pub use crate::plan::quarantine::pg::*;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_agg_abi::sys::crt_entry::{
    RelLocatorInfo, entry_pg_database, entry_pg_locator, entry_pg_meta_format, entry_pg_relation_info,
    entry_pg_tablespace,
};
use sift_pg_agg_abi::sys::root_cache_lru::SiftCacheLru;
use sift_pg_agg_abi::sys::root_cache_slot::PgMemCtxCallback;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::guard;
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, QuarKey, QuarShm, QuarState};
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
            lru: sift_pg_agg_abi::sys::root_cache_lru::DListHead {
                head: sift_pg_agg_abi::sys::root_cache_lru::DListNode {
                    prev: ptr::null_mut(),
                    next: ptr::null_mut(),
                },
            },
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
    pub fn sift_result_row(fcinfo: *mut sift_abi::HostCallInfo, vals: *mut u64, nulls: *mut bool) -> u64;
}
const QUAR_TABLE: &CStr = c"sift_quarantine_2";
unsafe extern "C" fn init_quar_table(at: *mut c_void, _arg: *mut c_void) {
    // SAFETY: the registry passes the new segment, which `quar_table` asked for with this size.
    unsafe {
        sift_pg_base::zero::zero_slice(at.cast::<QuarShm>(), 1);
        QuarShm::init(at.cast(), core_tranche_new(QUAR_TABLE.as_ptr()));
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
        guard(|| unsafe { core_tranche_register(table.tranche, QUAR_TABLE.as_ptr()) })?;
    }
    QUAR_SHARED.set(Some(table));
    Ok(table)
}
pub fn quarantine_state() -> Result<QuarState, SiftError> {
    Ok(QuarState::of(quar_table()?))
}
pub use self::sift_worker_subject as quar_host_worker_subject;
pub unsafe fn rel_fields(index: *mut HostRel) -> RelLocatorInfo {
    unsafe { entry_pg_locator(index) }
}
pub unsafe fn quar_host_rel_info(
    index: *mut HostRel,
    key_out: *mut QuarKey,
    oid_out: &mut u32,
    is_temp_out: &mut bool,
    is_ready_out: &mut bool,
    is_unique_out: &mut bool,
) {
    let r = unsafe { rel_fields(index) };
    unsafe {
        *key_out = QuarKey { db: r.db, spc: r.spc, rel: r.rel };
        *oid_out = r.oid;
        *is_temp_out = r.is_temp;
        *is_ready_out = r.is_ready;
        *is_unique_out = r.is_unique;
    }
}
pub unsafe fn quar_host_env(
    in_recovery_out: &mut bool,
    under_pm_out: &mut bool,
    is_par_out: &mut bool,
    now_us_out: &mut i64,
) {
    unsafe {
        *in_recovery_out = RecoveryInProgress();
        *under_pm_out = IsUnderPostmaster;
        *is_par_out = is_parallel_worker();
        *now_us_out = GetCurrentTimestamp();
    }
}
pub unsafe fn sift_quar_is_sift_index(rel: *mut sift_abi::HostRel) -> bool {
    unsafe {
        let r = rel_fields(rel);
        if r.kind != i32::from(b'i') {
            return false;
        }
        let cat = &*sift_catalog();
        let am = r.am;
        am == cat.am || am == cat.col_am || am == cat.preagg_am || am == cat.proj_am || am == cat.scope_am
    }
}
pub fn quar_host_file_current(e: &CQuarEntry) -> Result<bool, SiftError> {
    // SAFETY: `entry_pg_relation_info` takes an OID and catches PG errors; `MyDatabaseTableSpace` is a backend global.
    let (found, rel, spc) = unsafe { entry_pg_relation_info(e.indexoid) }?;
    Ok(if found {
        // SAFETY: `MyDatabaseTableSpace` is a plain `Oid` backend global.
        let my_ts = unsafe { MyDatabaseTableSpace };
        sift_quarantine::inspection::rel_file_matches(rel, spc, my_ts, e.file.rel, e.file.spc)
    } else {
        false
    })
}
pub fn quar_host_db_exists(db: u32) -> Result<bool, SiftError> {
    // SAFETY: `entry_pg_database` takes an OID and catches PG errors.
    unsafe { entry_pg_database(db) }
}
pub fn quar_host_spill_live(k: &QuarKey) -> Result<bool, SiftError> {
    if k.db != my_database_id() {
        return quar_host_db_exists(k.db);
    }
    // SAFETY: `entry_pg_tablespace` takes OIDs and catches PG errors.
    unsafe { entry_pg_tablespace(k.spc, k.rel) }
}
pub unsafe fn quar_host_peek(index: *mut HostRel) -> Result<(u32, u32, bool), SiftError> {
    let (u0, u1, b0, _) = unsafe { entry_pg_meta_format(index, false) }?;
    Ok((u0, u1, b0))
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
    // SAFETY: `GetTopTransactionIdIfAny` is a read-only PostgreSQL backend query.
    unsafe { GetTopTransactionIdIfAny() != 0 }
}
pub fn is_parallel_worker() -> bool {
    // SAFETY: `ParallelWorkerNumber` is a plain `c_int` backend global.
    unsafe { ParallelWorkerNumber >= 0 }
}
pub fn sift_quar_entries() -> c_int {
    // SAFETY: `core_limits()` returns a fixed 4-element copy of backend GUC limits.
    unsafe { core_limits()[2] as i32 }
}
