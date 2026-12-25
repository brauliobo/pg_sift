//! Rust cutover of `src/host_pg/core_qset_pg.c` and `src/host_pg/core_quarantine_pg.c`
//! orchestration, backed by `sift_pg_core_op` in `src/host_pg/core_entry_pg.c`.

pub use super::quar_pg_ops::*;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_quarantine::QUAR_ENTRIES;
use sift_shm::RelFileLocator;

use crate::core_runtime::quarantine::{
    C_QUAR_REASON_LEN, CQuarEntry, CQuarKey, CQuarShmView, sift_rs_quar_consume_damage,
    sift_rs_quar_drain_asks, sift_rs_quar_enqueue_ask, sift_rs_quar_find,
    sift_rs_quar_guard_decision, sift_rs_quar_is_damaged, sift_rs_quar_note_damage,
    sift_rs_quar_persisting_get, sift_rs_quar_persisting_set, sift_rs_quar_record_local,
    sift_rs_quar_unpublished_set,
};
use crate::flip7_core_root::cache_lru::{
    SiftCacheLru, sift_cache_lru_clear, sift_cache_lru_enter, sift_cache_lru_evict,
    sift_cache_lru_find, sift_cache_lru_oldest, sift_cache_lru_remove, sift_cache_lru_touch,
};
use crate::flip7_core_root::cache_slot::PgMemCtxCallback;
use crate::flip7_core_root::host_alloc_in;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined;
use crate::r3_ajsp_ffi::quar_orch::{
    sift_index_known_out, sift_quar_is_spilled, sift_quar_publish, sift_rs_quar_ask_due_locked,
    sift_rs_quar_mark_unflaggable_locked, sift_rs_quar_orch_mark_persisted, sift_rs_quar_orch_skip,
};
use crate::r3_ajsp_ffi::quar_sql::{
    sift_rs_quar_active_audit, sift_rs_quar_collect_and_reap, sift_rs_quar_rel_file_matches,
};
use crate::r3_core_ffi::core_entry_pg_ops::{
    ERRCODE_FEATURE_NOT_SUPP, ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_OUT_OF_MEM,
    ERRCODE_SERIALIZATION_FAIL, PG_ERROR, PG_LOG, PG_WARNING, PgConfigEnumEntry, SiftCorePgReq,
    core_clear_saved_err, core_ereport, core_ereport_err, core_limits, core_op, core_op_err,
    flip7_cache_create_context, guc_enum, sift_catalog,
};
use crate::r3_core_ffi::core_vis_dsm_ops::{
    core_tranche_new, core_tranche_register, sift_tranche_shared,
};
use crate::r3_core_ffi::dispatch::sift_xact_touch;
pub(super) use crate::r3_core_ffi::errctx_extlock::sift_errctx_scope;
use crate::r3_core_ffi::pg_rs_call;
use crate::tbc_rest_ffi::quar_qset::{CQSetView, sift_rs_qset_add};

const QSET_INLINE: usize = 256;
const QUAR_HASH_SLOTS: usize = 2 * QUAR_ENTRIES;
const QUAR_SPILL: usize = 64;
pub(super) const SIFT_META_QUARANTINED: u32 = 262_144;
const DSA_HANDLE_INVALID: u32 = 0;

#[repr(C)]
struct CSiftQSet {
    lock: u8,
    _pad0: [u8; 7],
    generation: AtomicU64,
    dsa_state: AtomicU32,
    n: u32,
    cap: u32,
    hcap: u32,
    tranche: c_int,
    _pad1: u32,
    dsa_lock: [u8; 16],
    area_handle: u32,
    _pad2: u32,
    rel_dp: u64,
    at_dp: u64,
    inline_rel: [RelFileLocator; QSET_INLINE],
}

#[repr(C)]
struct CQuarShm {
    lock: [u8; 16],
    index: [u16; QUAR_HASH_SLOTS],
    nused: u16,
    _pad0: u16,
    active_count: AtomicU32,
    overflowed: AtomicU32,
    _pad1: u32,
    generation: AtomicU64,
    nspill: AtomicU32,
    spill: [CQuarKey; QUAR_SPILL],
    _pad2: u32,
    entry: [CQuarEntry; QUAR_ENTRIES],
}

const _: () = assert!(core::mem::size_of::<CQuarShm>() == 275_248);

#[repr(C)]
pub(super) struct CFlagMemo {
    pub(super) index: u32,
    _pad: u32,
    node: crate::flip7_core_root::cache_lru::SiftCacheLruNode,
    pub(super) flagged: bool,
}

#[repr(C)]
pub(super) struct CFlagForget {
    pub(super) cb: PgMemCtxCallback,
    pub(super) index: u32,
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

pub(super) static ON_CORRUPTION_OPTS: [PgConfigEnumEntry; 3] = [
    PgConfigEnumEntry {
        name: c"quarantine".as_ptr(),
        val: 1,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: c"error".as_ptr(),
        val: 0,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: ptr::null(),
        val: 0,
        hidden: false,
    },
];

thread_local! {
    static QSET_PTR: Cell<*mut CSiftQSet> = const { Cell::new(ptr::null_mut()) };
    static QSET_DSA: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static QSET_TRANCHE_REG: Cell<bool> = const { Cell::new(false) };
    static QSET_MIRROR_CX: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static QUAR_SHARED: Cell<*mut CQuarShm> = const { Cell::new(ptr::null_mut()) };
    static QUAR_UNAVAIL: Cell<bool> = const { Cell::new(false) };
    pub(super) static QUAR_XACT_HOOKED: Cell<bool> = const { Cell::new(false) };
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
            lru: crate::flip7_core_root::cache_lru::DListHead {
                head: crate::flip7_core_root::cache_lru::DListNode {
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

use crate::r3_core_ffi::crt::shm_host::sift_shm_host_dsa_detach;

unsafe extern "C" {
    pub(super) static mut sift_on_corruption: c_int;
    pub(crate) static mut sift_quar_local: [CQuarEntry; 8];
    pub(super) static MyDatabaseId: u32;
    static MyDatabaseTableSpace: u32;
    pub(super) static IsUnderPostmaster: bool;

    pub(super) fn RecoveryInProgress() -> bool;
    static ParallelWorkerNumber: c_int;
    fn GetTopTransactionIdIfAny() -> u32;
    pub(super) fn GetCurrentTimestamp() -> i64;
    pub(super) fn IsTransactionState() -> bool;
    pub(super) fn RelationIdGetRelation(relid: u32) -> *mut c_void;
    pub(super) fn RelationClose(rel: *mut c_void);
    fn LWLockInitialize(lock: *mut c_void, tranche: c_int);
    fn sift_shm_host_lwlock_acq(lock: *mut c_void, exclusive: bool);
    fn sift_shm_host_lwlock_rel(lock: *mut c_void);
    fn sift_shm_host_backoff_no_cfi(spins: *mut u32);
    pub(super) fn sift_worker_subject(index: *mut c_void) -> *const c_char;
    pub(super) fn sift_may_inspect_rel(relid: u32) -> bool;
    pub(super) fn unpack_sql_state(sqlerrcode: c_int) -> *const c_char;
    pub(super) fn LocalExecuteInvalidationMessage(msg: *mut c_void);
    pub(super) fn sift_result_row(fcinfo: *mut c_void, vals: *mut u64, nulls: *mut bool) -> u64;
}

#[inline]
pub(super) unsafe fn IsParallelWorker() -> bool {
    unsafe { ParallelWorkerNumber >= 0 }
}

/* ---- DSM init callbacks for QSet & QuarShm ---- */

pub(crate) unsafe fn qset_init_rs(ptr_raw: *mut c_void) {
    unsafe {
        ptr::write_bytes(ptr_raw.cast::<u8>(), 0, core::mem::size_of::<CSiftQSet>());
        let q = &mut *ptr_raw.cast::<CSiftQSet>();
        q.generation.store(1, Ordering::Relaxed);
        q.dsa_state.store(0, Ordering::Relaxed);
        q.area_handle = DSA_HANDLE_INVALID;
        q.rel_dp = 0;
        q.at_dp = 0;
    }
}

pub(crate) unsafe fn quar_init_rs(ptr_raw: *mut c_void) {
    unsafe {
        ptr::write_bytes(ptr_raw.cast::<u8>(), 0, core::mem::size_of::<CQuarShm>());
        let q = &mut *ptr_raw.cast::<CQuarShm>();
        LWLockInitialize(
            q.lock.as_mut_ptr().cast(),
            core_tranche_new(c"sift_quarantine_2".as_ptr()),
        );
        q.generation.store(1, Ordering::Relaxed);
    }
}

/* ---- QSet host helpers (replaces core_qset_pg.c) ---- */

unsafe fn qset_get() -> *mut CSiftQSet {
    let cur = QSET_PTR.get();
    if !cur.is_null() {
        return cur;
    }
    let mut r = SiftCorePgReq::default();
    r.b[0] = true;
    r.u64s[0] = core::mem::size_of::<CSiftQSet>() as u64;
    unsafe { core_op(70, &mut r) };
    let q = r.p[0].cast::<CSiftQSet>();
    QSET_PTR.set(q);
    q
}

pub(crate) unsafe fn quar_host_qset_view(out: *mut CQSetView) {
    let q = unsafe { &mut *qset_get() };
    unsafe {
        *out = CQSetView {
            raw: (q as *mut CSiftQSet).cast(),
            spin_lock: (&raw mut q.lock).cast(),
            generation: &raw mut q.generation,
            dsa_state: &raw mut q.dsa_state,
            n: &raw mut q.n,
            cap: &raw mut q.cap,
            hcap: &raw mut q.hcap,
            dsa_lock: q.dsa_lock.as_mut_ptr().cast(),
            rel_dp: &raw mut q.rel_dp,
            at_dp: &raw mut q.at_dp,
            inline_rel: q.inline_rel.as_mut_ptr(),
        };
    }
}

unsafe fn qset_ensure_dsa_lock(q: &mut CSiftQSet) {
    if QSET_TRANCHE_REG.get() {
        return;
    }
    let tranche = unsafe { sift_tranche_shared(c"sift_qset".as_ptr()) };
    let mut spins = 0u32;
    while q.dsa_state.load(Ordering::Acquire) != 2 {
        if q.dsa_state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            q.tranche = tranche;
            unsafe { LWLockInitialize(q.dsa_lock.as_mut_ptr().cast(), tranche) };
            q.dsa_state.store(2, Ordering::Release);
            break;
        }
        unsafe { sift_shm_host_backoff_no_cfi(&mut spins) };
    }
    QSET_TRANCHE_REG.set(true);
}

unsafe fn qset_map(q: &mut CSiftQSet, create: bool) {
    if !QSET_DSA.get().is_null() {
        return;
    }
    unsafe { sift_shm_host_lwlock_acq(q.dsa_lock.as_mut_ptr().cast(), false) };
    let mut h = q.area_handle;
    unsafe { sift_shm_host_lwlock_rel(q.dsa_lock.as_mut_ptr().cast()) };
    if h == DSA_HANDLE_INVALID && !create {
        return;
    }
    let mut cx = QSET_MIRROR_CX.get();
    if cx.is_null() {
        cx = unsafe { flip7_cache_create_context(c"sift cache quarantine mirror".as_ptr()).cast() };
        QSET_MIRROR_CX.set(cx);
    }
    let mut mine = ptr::null_mut();
    if h == DSA_HANDLE_INVALID {
        let mut r = SiftCorePgReq::default();
        r.p[0] = cx;
        r.b[0] = true;
        r.i32s[0] = q.tranche;
        unsafe { core_op(71, &mut r) };
        mine = r.p[1];
        let mine_h = r.u32s[1];
        unsafe { sift_shm_host_lwlock_acq(q.dsa_lock.as_mut_ptr().cast(), true) };
        h = q.area_handle;
        if h == DSA_HANDLE_INVALID {
            let mut pr = SiftCorePgReq::default();
            pr.p[0] = cx;
            pr.p[1] = mine;
            pr.b[1] = true;
            unsafe { core_op(71, &mut pr) };
            q.area_handle = mine_h;
        }
        unsafe { sift_shm_host_lwlock_rel(q.dsa_lock.as_mut_ptr().cast()) };
        if h != DSA_HANDLE_INVALID {
            unsafe { sift_shm_host_dsa_detach(mine) };
        }
    }
    let mut pr = SiftCorePgReq::default();
    pr.p[0] = cx;
    if h == DSA_HANDLE_INVALID {
        pr.p[1] = mine;
    } else {
        pr.u32s[0] = h;
    }
    pr.b[2] = true;
    unsafe { core_op(71, &mut pr) };
    QSET_DSA.set(pr.p[1]);
}

pub(crate) unsafe fn quar_host_qset_lock(
    q_raw: *mut c_void,
    exclusive: bool,
    create: bool,
) -> *mut c_void {
    let q = unsafe { &mut *q_raw.cast::<CSiftQSet>() };
    unsafe { qset_ensure_dsa_lock(q) };
    let mut spins = 0u32;
    loop {
        unsafe { qset_map(q, create) };
        unsafe { sift_shm_host_lwlock_acq(q.dsa_lock.as_mut_ptr().cast(), exclusive) };
        let dsa = QSET_DSA.get();
        if !dsa.is_null() || q.area_handle == DSA_HANDLE_INVALID {
            return dsa;
        }
        unsafe { sift_shm_host_lwlock_rel(q.dsa_lock.as_mut_ptr().cast()) };
        unsafe { sift_shm_host_backoff_no_cfi(&mut spins) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_qset_add(loc: *const RelFileLocator) {
    if !unsafe { sift_rs_qset_add(loc) } {
        unsafe {
            core_ereport(
                PG_ERROR,
                ERRCODE_OUT_OF_MEM,
                c"sift: out of shared memory growing quarantine set",
                None,
                None,
            );
        }
    }
}

/* ---- Quarantine host helpers & public APIs (replaces core_quarantine_pg.c) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_entries() -> c_int {
    unsafe { core_limits()[2] as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_table() -> *mut c_void {
    let cur = QUAR_SHARED.get();
    if !cur.is_null() || QUAR_UNAVAIL.get() {
        return cur.cast();
    }
    let mut r = SiftCorePgReq::default();
    r.b[0] = false;
    unsafe { core_op(70, &mut r) };
    let q = r.p[0].cast::<CQuarShm>();
    if q.is_null() {
        QUAR_UNAVAIL.set(true);
    } else {
        let tranche = unsafe { ptr::read_unaligned((*q).lock.as_ptr().cast::<u16>()) as c_int };
        unsafe { core_tranche_register(tranche, c"sift_quarantine_2".as_ptr()) };
        QUAR_SHARED.set(q);
    }
    q.cast()
}

pub(crate) unsafe fn quar_host_view(q_raw: *mut c_void, view_out: *mut CQuarShmView) {
    let q = unsafe { &mut *q_raw.cast::<CQuarShm>() };
    unsafe {
        *view_out = CQuarShmView {
            index: q.index.as_mut_ptr(),
            nused: &raw mut q.nused,
            active_count: (&raw mut q.active_count).cast(),
            overflowed: (&raw mut q.overflowed).cast(),
            generation: (&raw mut q.generation).cast(),
            nspill: (&raw mut q.nspill).cast(),
            spill: q.spill.as_mut_ptr(),
            entry: q.entry.as_mut_ptr(),
            max_entries: sift_quar_entries(),
        };
    }
}

pub(crate) unsafe fn quar_host_lock(
    q_raw: *mut c_void,
    exclusive: bool,
    view_out: *mut CQuarShmView,
) {
    let q = unsafe { &mut *q_raw.cast::<CQuarShm>() };
    unsafe {
        sift_shm_host_lwlock_acq(q.lock.as_mut_ptr().cast(), exclusive);
        quar_host_view(q_raw, view_out);
    }
}

pub(crate) unsafe fn quar_host_unlock(q_raw: *mut c_void) {
    let q = unsafe { &mut *q_raw.cast::<CQuarShm>() };
    unsafe { sift_shm_host_lwlock_rel(q.lock.as_mut_ptr().cast()) };
}

pub(crate) fn quar_host_on_corruption() -> c_int {
    unsafe { sift_on_corruption }
}

pub(crate) fn quar_host_has_top_xid() -> bool {
    unsafe { GetTopTransactionIdIfAny() != 0 }
}

pub(crate) unsafe fn quar_host_worker_subject(index: *mut c_void) -> *const c_char {
    unsafe { sift_worker_subject(index) }
}

pub(super) unsafe fn rel_fields(index: *mut c_void) -> SiftCorePgReq {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.p[0] = index;
    let _ = unsafe { core_op_err(72, &mut r, &mut eb) };
    r
}

pub(crate) unsafe fn quar_host_rel_info(
    index: *mut c_void,
    key_out: *mut CQuarKey,
    oid_out: *mut u32,
    is_temp_out: *mut bool,
    is_ready_out: *mut bool,
    is_unique_out: *mut bool,
) {
    let r = unsafe { rel_fields(index) };
    unsafe {
        *key_out = CQuarKey {
            db: r.u32s[0],
            spc: r.u32s[1],
            rel: r.u32s[2],
        };
        *oid_out = r.u32s[3];
        *is_temp_out = r.b[0];
        *is_ready_out = r.b[1];
        *is_unique_out = r.b[2];
    }
}

pub(crate) unsafe fn quar_host_env(
    in_recovery_out: *mut bool,
    under_pm_out: *mut bool,
    is_par_out: *mut bool,
    now_us_out: *mut i64,
) {
    unsafe {
        *in_recovery_out = RecoveryInProgress();
        *under_pm_out = IsUnderPostmaster;
        *is_par_out = IsParallelWorker();
        *now_us_out = GetCurrentTimestamp();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_is_sift_index(rel: *mut c_void) -> bool {
    let r = unsafe { rel_fields(rel) };
    if r.i32s[0] != i32::from(b'i') {
        return false;
    }
    let cat = unsafe { &*sift_catalog() };
    let am = r.u32s[4];
    am == cat.am
        || am == cat.col_am
        || am == cat.preagg_am
        || am == cat.proj_am
        || am == cat.scope_am
}

pub(crate) unsafe fn quar_host_file_current_try(
    e: *const CQuarEntry,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.u32s[0] = unsafe { (*e).indexoid };
    let st = unsafe { core_op_err(73, &mut r, err) };
    if st == SiftStatus::Ok {
        let cur = if r.b[0] {
            unsafe {
                sift_rs_quar_rel_file_matches(
                    r.u32s[1],
                    r.u32s[2],
                    MyDatabaseTableSpace,
                    (*e).file.rel,
                    (*e).file.spc,
                )
            }
        } else {
            false
        };
        unsafe { *out = cur };
    }
    st
}

pub(crate) unsafe fn quar_host_db_exists_try(
    db: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.u32s[0] = db;
    let st = unsafe { core_op_err(74, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.b[0] };
    }
    st
}

pub(crate) unsafe fn quar_host_spill_live_try(
    k: *const CQuarKey,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let key = unsafe { *k };
    if key.db != unsafe { MyDatabaseId } {
        return unsafe { quar_host_db_exists_try(key.db, out, err) };
    }
    let mut r = SiftCorePgReq::default();
    r.u32s[0] = key.db;
    r.u32s[1] = key.spc;
    r.u32s[2] = key.rel;
    let st = unsafe { core_op_err(75, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.b[0] };
    }
    st
}

pub(crate) unsafe fn quar_host_peek_try(
    index: *mut c_void,
    status_out: *mut u32,
    flags_out: *mut u32,
    on_write_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.p[0] = index;
    let st = unsafe { core_op_err(76, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *status_out = r.u32s[0];
            *flags_out = r.u32s[1];
            *on_write_out = r.b[0];
        }
    }
    st
}

pub(super) unsafe fn flags_lru_ptr() -> *mut SiftCacheLru {
    FLAGS_LRU.with(|lru| {
        let lp = lru.get();
        if !FLAGS_LRU_INIT.get() {
            FLAG_KIND.with(|fk| {
                let kp = fk.get();
                unsafe {
                    (*kp).ctx = lp.cast();
                    (*lp).kind = kp.cast();
                }
            });
            FLAGS_LRU_INIT.set(true);
        }
        lp
    })
}

pub(crate) unsafe fn flag_forget_rs(arg: *mut c_void) {
    let idx = unsafe { (*arg.cast::<CFlagForget>()).index };
    let lru = unsafe { flags_lru_ptr() };
    let m = unsafe { sift_cache_lru_find(lru, (&raw const idx).cast()) };
    if !m.is_null() {
        unsafe { sift_cache_lru_remove(lru, m) };
    }
}
