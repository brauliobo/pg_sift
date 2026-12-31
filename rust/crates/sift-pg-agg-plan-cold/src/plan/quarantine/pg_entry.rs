pub use crate::hooks::sift_errctx_scope;
use crate::hooks::{
    core_ereport, core_limits, core_tranche_new, core_tranche_register, sift_cache_lru_clear,
    sift_cache_lru_evict, sift_cache_lru_find, sift_cache_lru_oldest, sift_cache_lru_remove, sift_catalog,
};
pub use crate::hooks::{sift_may_inspect_rel, sift_worker_subject};
pub use crate::pg::externs::{GetCurrentTimestamp, IsTransactionState, RecoveryInProgress, RelationClose};
use crate::pg::externs::{
    GetTopTransactionIdIfAny, LWLockInitialize, sift_shm_host_backoff_no_cfi, sift_shm_host_lwlock_acq,
    sift_shm_host_lwlock_rel,
};
pub use crate::plan::quarantine::pg::*;
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_pg_agg_abi::sys::crt_entry::{
    ERRCODE_OUT_OF_MEM, RelLocatorInfo, entry_pg_database, entry_pg_locator, entry_pg_meta_format,
    entry_pg_quarantine_set, entry_pg_relation_info, entry_pg_tablespace,
};
use sift_pg_agg_abi::sys::root_cache_lru::SiftCacheLru;
use sift_pg_agg_abi::sys::root_cache_slot::PgMemCtxCallback;
use sift_pg_base::abi::consts::PG_ERROR;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, CQuarKey, CQuarShmView};
use sift_quarantine::QUAR_ENTRIES;
const QUAR_HASH_SLOTS: usize = 2 * QUAR_ENTRIES;
const QUAR_SPILL: usize = 64;
pub use crate::abi::consts::SIFT_META_QUARANTINED;
#[repr(C)]
pub(crate) struct CQuarShm {
    lock: UnsafeCell<[u8; 16]>,
    index: UnsafeCell<[u16; QUAR_HASH_SLOTS]>,
    nused: UnsafeCell<u16>,
    _pad0: u16,
    active_count: AtomicU32,
    overflowed: AtomicU32,
    _pad1: u32,
    generation: AtomicU64,
    nspill: AtomicU32,
    spill: UnsafeCell<[CQuarKey; QUAR_SPILL]>,
    _pad2: u32,
    entry: UnsafeCell<[CQuarEntry; QUAR_ENTRIES]>,
}
const _: () = assert!(core::mem::size_of::<CQuarShm>() == 275_248);
struct LwLockGuard(*mut sift_pg_sys::pg::LWLock);
impl LwLockGuard {
    unsafe fn acquire(lock: *mut sift_pg_sys::pg::LWLock, exclusive: bool) -> Self {
        // SAFETY: caller ensures `lock` is an initialized LWLock in shared memory.
        unsafe { sift_shm_host_lwlock_acq(lock, exclusive) };
        Self(lock)
    }
}
impl Drop for LwLockGuard {
    fn drop(&mut self) {
        // SAFETY: this guard owns the lock acquired in `LwLockGuard::acquire`.
        unsafe { sift_shm_host_lwlock_rel(self.0) };
    }
}
pub(crate) struct QuarShmRead<'a> {
    pub entries: &'a [CQuarEntry],
    pub spill: &'a [CQuarKey],
    #[cfg(feature = "testing")]
    pub active_count: u32,
}
impl CQuarShm {
    pub(crate) fn table() -> Option<&'static Self> {
        // SAFETY: `sift_quar_table()` returns null or a backend-lifetime DSM `CQuarShm`.
        unsafe { sift_quar_table().cast::<Self>().as_ref() }
    }
    #[inline]
    pub(crate) fn overflowed(&self) -> u32 {
        self.overflowed.load(Ordering::Relaxed)
    }
    pub(crate) fn view(&self) -> CQuarShmView {
        CQuarShmView {
            index: self.index.get().cast(),
            nused: self.nused.get(),
            active_count: (&raw const self.active_count).cast_mut().cast(),
            overflowed: (&raw const self.overflowed).cast_mut().cast(),
            generation: (&raw const self.generation).cast_mut().cast(),
            nspill: (&raw const self.nspill).cast_mut().cast(),
            spill: self.spill.get().cast(),
            entry: self.entry.get().cast(),
            max_entries: sift_quar_entries(),
        }
    }
    pub(crate) fn with_lock_read<R>(&self, f: impl FnOnce(&QuarShmRead<'_>) -> R) -> R {
        // SAFETY: `self.lock` is an initialized LWLock; shared lock protects `nused`, `entry`, and `spill`.
        let _guard = unsafe { LwLockGuard::acquire(self.lock.get().cast(), false) };
        let max_entries = sift_quar_entries();
        let limit = usize::from(unsafe { *self.nused.get() }).min(max_entries.clamp(0, QUAR_ENTRIES as i32) as usize);
        let nspill = (self.nspill.load(Ordering::Relaxed) as usize).min(QUAR_SPILL);
        let read = QuarShmRead {
            // SAFETY: shared lock is held for the lifetime of `_guard`.
            entries: unsafe { &(&*self.entry.get())[..limit] },
            // SAFETY: shared lock is held for the lifetime of `_guard`.
            spill: unsafe { &(&*self.spill.get())[..nspill] },
            #[cfg(feature = "testing")]
            active_count: self.active_count.load(Ordering::Relaxed),
        };
        f(&read)
    }
}
pub(crate) fn with_local<R>(f: impl FnOnce(&[CQuarEntry; sift_quarantine::QUAR_LOCAL]) -> R) -> R {
    // SAFETY: PostgreSQL backend is single-threaded and callers only run non-reentrant pure logic inside `f`.
    f(unsafe { &*(&raw const sift_quar_local) })
}
pub(crate) fn quar_reap_entries(q: Option<&CQuarShm>, gone: &[CQuarEntry]) {
    if gone.is_empty() {
        return;
    }
    let raw = q.map_or(ptr::null_mut(), |s| core::ptr::from_ref(s).cast_mut().cast());
    // SAFETY: `raw` is null or a valid `CQuarShm`, and `gone` is a valid slice.
    unsafe { crate::plan::quarantine::orch::sift_quar_reap(raw, gone.as_ptr(), gone.len() as c_int) };
}
pub(crate) fn quar_publish_shm(q: Option<&CQuarShm>) {
    let raw = q.map_or(ptr::null_mut(), |s| core::ptr::from_ref(s).cast_mut().cast());
    // SAFETY: `raw` is null or a valid `CQuarShm`.
    unsafe { crate::plan::quarantine::orch::sift_quar_publish(raw) };
}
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
    ctx: *mut c_void,
}
unsafe impl Sync for CCacheKindLru {}
sift_pg_base::pg_backend_local! {
    static QUAR_SHARED: Cell<*mut CQuarShm> = const { Cell::new(ptr::null_mut()) };
    static QUAR_UNAVAIL: Cell<bool> = const { Cell::new(false) };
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
    pub static mut sift_quar_local: [CQuarEntry; 8];
    pub static MyDatabaseId: u32;
    static MyDatabaseTableSpace: u32;
    pub static IsUnderPostmaster: bool;
    static ParallelWorkerNumber: c_int;
    pub fn RelationIdGetRelation(relid: u32) -> *mut sift_abi::HostRel;
    pub fn unpack_sql_state(sqlerrcode: c_int) -> *const c_char;
    pub fn LocalExecuteInvalidationMessage(msg: *mut core::ffi::c_char);
    pub fn sift_result_row(fcinfo: *mut sift_abi::HostCallInfo, vals: *mut u64, nulls: *mut bool) -> u64;
}
/* ---- DSM init callback for QuarShm ---- */
pub unsafe fn quar_init_rs(ptr_raw: *mut sift_abi::PgNode) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(ptr_raw.cast::<u8>(), core::mem::size_of::<CQuarShm>()).fill(0);
        let q = &mut *ptr_raw.cast::<CQuarShm>();
        LWLockInitialize(q.lock.get().cast(), core_tranche_new(c"sift_quarantine_2".as_ptr()));
        q.generation.store(1, Ordering::Relaxed);
    }
}
pub(crate) fn pg_try<T: Default>(f: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_table() -> *mut c_void {
    unsafe {
        let cur = QUAR_SHARED.get();
        if !cur.is_null() || QUAR_UNAVAIL.get() {
            return cur.cast();
        }
        let q = pg_try(|| entry_pg_quarantine_set()).cast::<CQuarShm>();
        if let Some(qref) = sift_pg_base::opt_ref(q) {
            let tranche = i32::from(ptr::read_unaligned(qref.lock.get().cast::<u16>()));
            core_tranche_register(tranche, c"sift_quarantine_2".as_ptr());
            QUAR_SHARED.set(q);
        } else {
            QUAR_UNAVAIL.set(true);
        }
        q.cast()
    }
}
pub unsafe fn quar_host_view(q_raw: *mut sift_abi::PgNode, view_out: *mut CQuarShmView) {
    let q = unsafe { &*q_raw.cast::<CQuarShm>() };
    unsafe {
        *view_out = q.view();
    }
}
pub unsafe fn quar_host_lock(q_raw: *mut sift_abi::PgNode, exclusive: bool, view_out: *mut CQuarShmView) {
    let q = unsafe { &*q_raw.cast::<CQuarShm>() };
    unsafe {
        sift_shm_host_lwlock_acq(q.lock.get().cast(), exclusive);
        *view_out = q.view();
    }
}
pub unsafe fn quar_host_unlock(q_raw: *mut sift_abi::PgNode) {
    unsafe {
        let q = &*q_raw.cast::<CQuarShm>();
        sift_shm_host_lwlock_rel(q.lock.get().cast());
    }
}
pub use self::sift_worker_subject as quar_host_worker_subject;
pub unsafe fn rel_fields(index: *mut HostRel) -> RelLocatorInfo {
    unsafe { entry_pg_locator(index) }
}
pub unsafe fn quar_host_rel_info(
    index: *mut HostRel,
    key_out: *mut CQuarKey,
    oid_out: &mut u32,
    is_temp_out: &mut bool,
    is_ready_out: &mut bool,
    is_unique_out: &mut bool,
) {
    let r = unsafe { rel_fields(index) };
    unsafe {
        *key_out = CQuarKey { db: r.db, spc: r.spc, rel: r.rel };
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
pub fn quar_host_file_current(e: &CQuarEntry) -> Result<bool, sift_host::SiftError> {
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
pub fn quar_host_db_exists(db: u32) -> Result<bool, sift_host::SiftError> {
    // SAFETY: `entry_pg_database` takes an OID and catches PG errors.
    unsafe { entry_pg_database(db) }
}
pub fn quar_host_spill_live(k: &CQuarKey) -> Result<bool, sift_host::SiftError> {
    if k.db != my_database_id() {
        return quar_host_db_exists(k.db);
    }
    // SAFETY: `entry_pg_tablespace` takes OIDs and catches PG errors.
    unsafe { entry_pg_tablespace(k.spc, k.rel) }
}
pub unsafe fn quar_host_peek(index: *mut HostRel) -> Result<(u32, u32, bool), sift_host::SiftError> {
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
                        k.ctx = lp.cast();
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
