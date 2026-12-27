//! Rust cutover of `src/host_pg/core_qset_pg.c` and `src/host_pg/core_quarantine_pg.c`

pub use crate::hooks::sift_may_inspect_rel;
pub use crate::hooks::sift_worker_subject;
pub use crate::pg::externs::{
    GetCurrentTimestamp, IsTransactionState, RecoveryInProgress, RelationClose,
};
use crate::pg::externs::{
    GetTopTransactionIdIfAny, LWLockInitialize, sift_shm_host_backoff_no_cfi,
    sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
pub use crate::plan::quarantine::pg::*;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::num::NonZeroU32;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_pg_agg_abi::sys::crt_entry::EntryDatabase;
use sift_pg_agg_abi::sys::crt_entry::EntryLocator;
use sift_pg_agg_abi::sys::crt_entry::EntryMetaFormat;
use sift_pg_agg_abi::sys::crt_entry::EntryQuarantineArea;
use sift_pg_agg_abi::sys::crt_entry::EntryQuarantineSet;
use sift_pg_agg_abi::sys::crt_entry::EntryRelationInfo;
use sift_pg_agg_abi::sys::crt_entry::EntryTablespace;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_quarantine::QUAR_ENTRIES;
use sift_shm::RelFileLocator;

pub use crate::hooks::sift_errctx_scope;
use crate::hooks::sift_rs_qset_add;
use crate::hooks::{cache_create_context, core_ereport, core_limits, sift_catalog};
use crate::hooks::{core_tranche_new, core_tranche_register, sift_tranche_shared};
use crate::hooks::{
    sift_cache_lru_clear, sift_cache_lru_evict, sift_cache_lru_find, sift_cache_lru_oldest,
    sift_cache_lru_remove,
};
use crate::plan::quarantine::sql::sift_rs_quar_rel_file_matches;
use sift_pg_agg_abi::sys::crt_entry::ERRCODE_OUT_OF_MEM;
use sift_pg_agg_abi::sys::crt_entry::PgConfigEnumEntry;
use sift_pg_agg_abi::sys::root_cache_lru::SiftCacheLru;
use sift_pg_agg_abi::sys::root_cache_slot::PgMemCtxCallback;
use sift_pg_agg_abi::sys::shm_quar_qset::CQSetView;
use sift_pg_base::abi::consts::PG_ERROR;
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, CQuarKey, CQuarShmView};

const QUAR_HASH_SLOTS: usize = 2 * QUAR_ENTRIES;
const QUAR_SPILL: usize = 64;
pub use crate::abi::consts::SIFT_META_QUARANTINED;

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
    area_handle: Option<NonZeroU32>,
    _pad2: u32,
    rel_dp: u64,
    at_dp: u64,
    inline_rel: [RelFileLocator; 256],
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

pub static ON_CORRUPTION_OPTS: [PgConfigEnumEntry; 3] = [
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

use crate::hooks::sift_shm_host_dsa_detach;

unsafe extern "C" {
    pub static mut sift_on_corruption: c_int;
    pub static mut sift_quar_local: [CQuarEntry; 8];
    pub static MyDatabaseId: u32;
    static MyDatabaseTableSpace: u32;
    pub static IsUnderPostmaster: bool;

    static ParallelWorkerNumber: c_int;
    pub fn RelationIdGetRelation(relid: u32) -> *mut c_void;
    pub fn unpack_sql_state(sqlerrcode: c_int) -> *const c_char;
    pub fn LocalExecuteInvalidationMessage(msg: *mut c_void);
    pub fn sift_result_row(
        fcinfo: *mut sift_abi::HostCallInfo,
        vals: *mut u64,
        nulls: *mut bool,
    ) -> u64;
}

#[inline]
pub unsafe fn is_parallel_worker() -> bool {
    unsafe { ParallelWorkerNumber >= 0 }
}

/* ---- DSM init callbacks for QSet & QuarShm ---- */

pub unsafe fn qset_init_rs(ptr_raw: *mut c_void) {
    unsafe {
        ptr::write_bytes(ptr_raw.cast::<u8>(), 0, core::mem::size_of::<CSiftQSet>());
        let q = &mut *ptr_raw.cast::<CSiftQSet>();
        q.generation.store(1, Ordering::Relaxed);
        q.dsa_state.store(0, Ordering::Relaxed);
        q.area_handle = None;
        q.rel_dp = 0;
        q.at_dp = 0;
    }
}

pub unsafe fn quar_init_rs(ptr_raw: *mut c_void) {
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

fn qset_get() -> *mut CSiftQSet {
    let cur = QSET_PTR.get();
    if !cur.is_null() {
        return cur;
    }
    let mut r = EntryQuarantineSet::default();
    r.b0 = true;
    r.u64s_0 = core::mem::size_of::<CSiftQSet>() as u64;
    unsafe { sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err)) };
    let q = r.p0.cast::<CSiftQSet>();
    QSET_PTR.set(q);
    q
}

pub unsafe fn quar_host_qset_view(out: *mut CQSetView) {
    let q = unsafe { &mut *qset_get() };
    unsafe {
        *out = CQSetView {
            raw: core::ptr::from_mut(q).cast(),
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

fn qset_ensure_dsa_lock(q: &mut CSiftQSet) {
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

fn qset_map(q: &mut CSiftQSet, create: bool) {
    if !QSET_DSA.get().is_null() {
        return;
    }
    unsafe { sift_shm_host_lwlock_acq(q.dsa_lock.as_mut_ptr().cast(), false) };
    let mut h = q.area_handle;
    unsafe { sift_shm_host_lwlock_rel(q.dsa_lock.as_mut_ptr().cast()) };
    if h.is_none() && !create {
        return;
    }
    let mut cx = QSET_MIRROR_CX.get();
    if cx.is_null() {
        cx = unsafe { cache_create_context(c"sift cache quarantine mirror".as_ptr()).cast() };
        QSET_MIRROR_CX.set(cx);
    }
    let mut mine = ptr::null_mut();
    if h.is_none() {
        let mut r = EntryQuarantineArea::default();
        r.p0 = cx;
        r.b0 = true;
        r.i32s_0 = q.tranche;
        unsafe { sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err)) };
        mine = r.p1;
        let mine_h = r.u32s_1;
        unsafe { sift_shm_host_lwlock_acq(q.dsa_lock.as_mut_ptr().cast(), true) };
        h = q.area_handle;
        if h.is_none() {
            let mut pr = EntryQuarantineArea::default();
            pr.p0 = cx;
            pr.p1 = mine;
            pr.b1 = true;
            unsafe {
                sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| pr.call(err))
            };
            q.area_handle = NonZeroU32::new(mine_h);
        }
        unsafe { sift_shm_host_lwlock_rel(q.dsa_lock.as_mut_ptr().cast()) };
        if h.is_some() {
            unsafe { sift_shm_host_dsa_detach(mine.cast()) };
        }
    }
    let mut pr = EntryQuarantineArea::default();
    pr.p0 = cx;
    if let Some(handle) = h {
        pr.u32s_0 = handle.get();
    } else {
        pr.p1 = mine;
    }
    pr.b2 = true;
    unsafe { sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| pr.call(err)) };
    QSET_DSA.set(pr.p1);
}

pub unsafe fn quar_host_qset_lock(
    q_raw: *mut c_void,
    exclusive: bool,
    create: bool,
) -> *mut c_void {
    let q = unsafe { &mut *q_raw.cast::<CSiftQSet>() };
    qset_ensure_dsa_lock(q);
    let mut spins = 0u32;
    loop {
        qset_map(q, create);
        unsafe { sift_shm_host_lwlock_acq(q.dsa_lock.as_mut_ptr().cast(), exclusive) };
        let dsa = QSET_DSA.get();
        if !dsa.is_null() || q.area_handle.is_none() {
            return dsa;
        }
        unsafe {
            sift_shm_host_lwlock_rel(q.dsa_lock.as_mut_ptr().cast());
            sift_shm_host_backoff_no_cfi(&mut spins);
        }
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

pub unsafe fn sift_quar_entries() -> c_int {
    unsafe { core_limits()[2] as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_table() -> *mut c_void {
    let cur = QUAR_SHARED.get();
    if !cur.is_null() || QUAR_UNAVAIL.get() {
        return cur.cast();
    }
    let mut r = EntryQuarantineSet::default();
    r.b0 = false;
    unsafe { sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err)) };
    let q = r.p0.cast::<CQuarShm>();
    if q.is_null() {
        QUAR_UNAVAIL.set(true);
    } else {
        let tranche = unsafe { ptr::read_unaligned((*q).lock.as_ptr().cast::<u16>()) as c_int };
        unsafe { core_tranche_register(tranche, c"sift_quarantine_2".as_ptr()) };
        QUAR_SHARED.set(q);
    }
    q.cast()
}

pub unsafe fn quar_host_view(q_raw: *mut c_void, view_out: *mut CQuarShmView) {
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

pub unsafe fn quar_host_lock(q_raw: *mut c_void, exclusive: bool, view_out: *mut CQuarShmView) {
    let q = unsafe { &mut *q_raw.cast::<CQuarShm>() };
    unsafe {
        sift_shm_host_lwlock_acq(q.lock.as_mut_ptr().cast(), exclusive);
        quar_host_view(q_raw, view_out);
    }
}

pub unsafe fn quar_host_unlock(q_raw: *mut c_void) {
    let q = unsafe { &mut *q_raw.cast::<CQuarShm>() };
    unsafe { sift_shm_host_lwlock_rel(q.lock.as_mut_ptr().cast()) };
}

pub fn quar_host_on_corruption() -> c_int {
    unsafe { sift_on_corruption }
}

pub fn quar_host_has_top_xid() -> bool {
    unsafe { GetTopTransactionIdIfAny() != 0 }
}

pub unsafe fn quar_host_worker_subject(index: *mut HostRel) -> *const c_char {
    unsafe { sift_worker_subject(index) }
}

pub unsafe fn rel_fields(index: *mut HostRel) -> EntryLocator {
    let mut r = EntryLocator::default();
    let mut eb = SiftErrBuf::zeroed();
    r.p0 = index.cast();
    let _ = unsafe { r.call(&mut eb) };
    r
}

pub unsafe fn quar_host_rel_info(
    index: *mut HostRel,
    key_out: *mut CQuarKey,
    oid_out: *mut u32,
    is_temp_out: *mut bool,
    is_ready_out: *mut bool,
    is_unique_out: *mut bool,
) {
    let r = unsafe { rel_fields(index) };
    let (db, spc, rel, oid) = (r.u32s_0, r.u32s_1, r.u32s_2, r.u32s_3);
    let (temp, ready, unique) = (r.b0, r.b1, r.b2);
    unsafe {
        *key_out = CQuarKey { db, spc, rel };
        *oid_out = oid;
        *is_temp_out = temp;
        *is_ready_out = ready;
        *is_unique_out = unique;
    }
}

pub unsafe fn quar_host_env(
    in_recovery_out: *mut bool,
    under_pm_out: *mut bool,
    is_par_out: *mut bool,
    now_us_out: *mut i64,
) {
    unsafe {
        *in_recovery_out = RecoveryInProgress();
        *under_pm_out = IsUnderPostmaster;
        *is_par_out = is_parallel_worker();
        *now_us_out = GetCurrentTimestamp();
    }
}

pub unsafe fn sift_quar_is_sift_index(rel: *mut c_void) -> bool {
    let r = unsafe { rel_fields(rel.cast()) };
    if r.i32s_0 != i32::from(b'i') {
        return false;
    }
    let cat = unsafe { &*sift_catalog() };
    let am = r.u32s_4;
    am == cat.am
        || am == cat.col_am
        || am == cat.preagg_am
        || am == cat.proj_am
        || am == cat.scope_am
}

pub unsafe fn quar_host_file_current_try(
    e: *const CQuarEntry,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = EntryRelationInfo::default();
    r.u32s_0 = unsafe { (*e).indexoid };
    let st = unsafe { r.call(err) };
    if st == SiftStatus::Ok {
        let cur = if r.b0 {
            unsafe {
                sift_rs_quar_rel_file_matches(
                    r.u32s_1,
                    r.u32s_2,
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

pub unsafe fn quar_host_db_exists_try(db: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = EntryDatabase::default();
    r.u32s_0 = db;
    let st = unsafe { r.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.b0 };
    }
    st
}

pub unsafe fn quar_host_spill_live_try(
    k: *const CQuarKey,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let key = unsafe { *k };
    if key.db != unsafe { MyDatabaseId } {
        return unsafe { quar_host_db_exists_try(key.db, out, err) };
    }
    let mut r = EntryTablespace::default();
    r.u32s_1 = key.spc;
    r.u32s_2 = key.rel;
    let st = unsafe { r.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.b0 };
    }
    st
}

pub unsafe fn quar_host_peek_try(
    index: *mut HostRel,
    status_out: *mut u32,
    flags_out: *mut u32,
    on_write_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = EntryMetaFormat::default();
    r.p0 = index.cast();
    let st = unsafe { r.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *status_out = r.u32s_0;
            *flags_out = r.u32s_1;
            *on_write_out = r.b0;
        }
    }
    st
}

pub unsafe fn flags_lru_ptr() -> *mut SiftCacheLru {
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

pub unsafe fn flag_forget_rs(arg: *mut c_void) {
    let idx = unsafe { (*arg.cast::<CFlagForget>()).index };
    let lru = unsafe { flags_lru_ptr() };
    let m = unsafe { sift_cache_lru_find(lru, (&raw const idx).cast()) };
    if !m.is_null() {
        unsafe { sift_cache_lru_remove(lru, m) };
    }
}
