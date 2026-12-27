use crate::crt::host::pg;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU64;

use sift_abi::ffi::CRelFileLocator;

use crate::crt::CLockRelId;
use crate::crt::dispatch::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::crt::host::cb_sql::hor_subxact_cb;
use crate::crt::host::cb_sql::hor_xact_cb;
use crate::crt::host::cb_sql::index_retire_begin;
use crate::crt::host::cb_sql::par_members_exit_cb;
use crate::crt::host::cb_sql::syscache_cb;
use crate::crt::host::cb_sql::worker_exit_cb;
use crate::crt::host::pg_syms::BarrierAttach;
use crate::crt::host::pg_syms::BarrierDetach;
use crate::crt::host::pg_syms::BarrierInit;
use crate::crt::host::pg_syms::CacheMemoryContext;
use crate::crt::host::pg_syms::CacheRegisterSyscacheCallback;
use crate::crt::host::pg_syms::ConditionVariableBroadcast;
use crate::crt::host::pg_syms::ConditionVariableCancelSleep;
use crate::crt::host::pg_syms::ConditionVariableInit;
use crate::crt::host::pg_syms::ConditionVariablePrepareToSleep;
use crate::crt::host::pg_syms::ConditionalLockPage;
use crate::crt::host::pg_syms::EXCLUSIVE_LOCK;
use crate::crt::host::pg_syms::IndexGetRelation;
use crate::crt::host::pg_syms::IsTransactionState;
use crate::crt::host::pg_syms::LWLockConditionalAcquire;
use crate::crt::host::pg_syms::LockHeldByMe;
use crate::crt::host::pg_syms::LockRelease;
use crate::crt::host::pg_syms::MemoryContextMemAllocated;
use crate::crt::host::pg_syms::MessageContext;
use crate::crt::host::pg_syms::MyDatabaseId;
use crate::crt::host::pg_syms::MyProcPid;
use crate::crt::host::pg_syms::ProcDiePending;
use crate::crt::host::pg_syms::QueryCancelPending;
use crate::crt::host::pg_syms::SIFT_MAINT_MAX_WORKERS;
use crate::crt::host::pg_syms::TopMemoryContext;
use crate::crt::host::pg_syms::TopTransactionContext;
use crate::crt::host::pg_syms::TransactionIdDidCommit;
use crate::crt::host::pg_syms::TransactionIdIsCurrentTransactionId;
use crate::crt::host::pg_syms::TransactionIdIsInProgress;
use crate::crt::host::pg_syms::UnlockPage;
use crate::crt::host::pg_syms::UnlockRelationForExtension;
use crate::crt::host::pg_syms::WaitEventExtensionNew;
use crate::crt::host::pg_syms::XidInMVCCSnapshot;
use crate::crt::host::pg_syms::appendBinaryStringInfo;
use crate::crt::host::pg_syms::autovacuum_work_mem;
use crate::crt::host::pg_syms::error_context_stack;
use crate::crt::host::pg_syms::get_database_name;
use crate::crt::host::pg_syms::get_rel_name;
use crate::crt::host::pg_syms::get_rel_relkind;
use crate::crt::host::pg_syms::getrusage;
use crate::crt::host::pg_syms::initStringInfo;
use crate::crt::host::pg_syms::pg_global_prng_state;
use crate::crt::host::pg_syms::pg_prng_uint64_range;
use crate::crt::host::pg_syms::sift_catalog;
use crate::crt::host::pg_syms::sift_dsm_try;
use crate::crt::host::pg_syms::sift_f2_pace_begin;
use crate::crt::host::pg_syms::sift_f2_pace_reset;
use crate::crt::host::pg_syms::sift_maint_standby_info;
use crate::crt::host::pg_syms::smgrGetPendingDeletes;

use crate::abi::consts::{
    LOCKTAG_ADVISORY, LOCKTAG_PAGE, LOCKTAG_RELATION_EXTEND, SIFT_F2_VACUUM_READ_LOCK_BLKNO,
    SIFT_NJOBS,
};
use crate::abi::pg_types::CCtxSum;
use crate::abi::pg_types::CLockTag;
use crate::abi::sift_types::CWorkerSlotsLocal;

static WORKER_SLOTS_FALLBACK: CWorkerSlotsLocal = CWorkerSlotsLocal {
    claim: [const { AtomicU64::new(0) }; SIFT_MAINT_MAX_WORKERS],
};
static WORKER_REFUSED_FALLBACK: [AtomicU64; SIFT_NJOBS] = [const { AtomicU64::new(0) }; SIFT_NJOBS];
std::thread_local! {
    static WORKER_SLOTS_PTR: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static WORKER_REFUSED_PTR: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static HOR_CBS_DONE: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn worker_slots_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe { ptr::write_bytes(ptr.cast::<u8>(), 0, SIFT_MAINT_MAX_WORKERS * 8) };
}
unsafe extern "C" fn worker_refused_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe { ptr::write_bytes(ptr.cast::<u8>(), 0, SIFT_NJOBS * 8) };
}
#[inline]
unsafe fn mcxt_alloc_or_zero(cx: *mut sift_abi::HostMemCtx) -> usize {
    if cx.is_null() {
        0
    } else {
        // SAFETY: `cx` is a non-null PG `MemoryContext`.
        unsafe { MemoryContextMemAllocated(cx, true) }
    }
}

unsafe fn walk_sift_ctxs(
    parent: *mut sift_abi::HostMemCtx,
    sums: *mut CCtxSum,
    max_sums: c_int,
    nsums: *mut c_int,
) -> usize {
    let mut total = 0usize;

    unsafe {
        let mut cx = pg::sift_crt_pg_first_child(parent) as usize as *mut sift_abi::HostMemCtx;
        while !cx.is_null() {
            let name_p = pg::sift_crt_pg_context_name(cx) as usize as *const c_char;
            let name_b = if name_p.is_null() {
                &b""[..]
            } else {
                CStr::from_ptr(name_p).to_bytes()
            };
            if name_b.starts_with(b"sift") {
                let b = MemoryContextMemAllocated(cx, true);
                let cur_n = *nsums;
                let mut found = cur_n;
                for i in 0..cur_n {
                    let sp = (*sums.add(i as usize)).name;
                    if !sp.is_null() && CStr::from_ptr(sp).to_bytes() == name_b {
                        found = i;
                        break;
                    }
                }
                if found == cur_n && cur_n < max_sums {
                    *sums.add(cur_n as usize) = CCtxSum {
                        name: name_p,
                        n: 0,
                        bytes: 0,
                    };
                    *nsums = cur_n + 1;
                }
                if found < *nsums {
                    let e = &mut *sums.add(found as usize);
                    e.n += 1;
                    e.bytes += b;
                }
                total += b;
            } else {
                total += walk_sift_ctxs(cx, sums, max_sums, nsums);
            }
            cx = pg::sift_crt_pg_next_child(cx) as usize as *mut sift_abi::HostMemCtx;
        }
    }
    total
}

///
/// # Safety
/// Caller must pass pointers and arguments valid for `op`.
#[inline]

unsafe extern "C" fn maint_errctx_cb(arg: *mut c_void) {
    unsafe {
        let name = crate::crt::host::memory_transactions::sift_errctx_name(arg as usize as u32);
        pg::sift_crt_pg_worker_context(name.cast());
        crate::crt::host::pg_syms::pfree(name.cast());
    }
}

unsafe fn copy_cstr_raw(dst: *mut u8, src: *const c_char, cap: usize) {
    if cap == 0 || dst.is_null() {
        return;
    }
    if src.is_null() {
        // SAFETY: `cap > 0` and `dst` is writable.
        unsafe { *dst = 0 };
        return;
    }
    // SAFETY: `src` is a NUL-terminated C string; `dst` has `cap` writable bytes.
    unsafe {
        let bytes = CStr::from_ptr(src).to_bytes();
        let n = bytes.len().min(cap - 1);
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n);
        *dst.add(n) = 0;
    }
}

pub(crate) unsafe fn explain_init_buf(p0: *const c_void) -> u64 {
    unsafe {
        initStringInfo(p0.cast_mut());
        0
    }
}

pub(crate) unsafe fn explain_append(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        appendBinaryStringInfo(p0.cast_mut(), p1.cast(), i0 as c_int);
        0
    }
}

pub(crate) unsafe fn wait_event_new(p0: *const c_void) -> u64 {
    unsafe { u64::from(WaitEventExtensionNew(p0.cast())) }
}

pub(crate) fn op_memo_valid(i0: i64) -> u64 {
    unsafe {
        let g = i0 as u64;
        pg::sift_crt_pg_memo_valid((&raw const g).cast())
    }
}

pub(crate) unsafe fn census_sample(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        #[repr(C)]
        struct CSample {
            hwm: i64,
            top: usize,
            kept: usize,
            cache: usize,
            pid: i32,
            db: *const c_char,
        }
        let out = &mut *p0.cast_mut().cast::<CSample>();
        let mut ru = core::mem::MaybeUninit::<crate::crt::host::pg_syms::CRusage>::zeroed();
        out.hwm = if getrusage(0, ru.as_mut_ptr()) == 0 {
            ru.assume_init().ru_maxrss
        } else {
            0
        };
        let mut portals = 0usize;
        let top_cx = TopMemoryContext;
        if !top_cx.is_null() {
            let mut cx = pg::sift_crt_pg_first_child(top_cx) as usize as *mut sift_abi::HostMemCtx;
            while !cx.is_null() {
                let np = pg::sift_crt_pg_context_name(cx) as usize as *const c_char;
                if !np.is_null() && CStr::from_ptr(np).to_bytes() == b"TopPortalContext" {
                    portals = MemoryContextMemAllocated(cx, true);
                    break;
                }
                cx = pg::sift_crt_pg_next_child(cx) as usize as *mut sift_abi::HostMemCtx;
            }
            out.top = MemoryContextMemAllocated(top_cx, true);
        } else {
            out.top = 0;
        }
        let msg = mcxt_alloc_or_zero(MessageContext.cast());
        let tx = mcxt_alloc_or_zero(TopTransactionContext);
        out.kept = out.top.saturating_sub(msg + tx + portals);
        out.cache = mcxt_alloc_or_zero(CacheMemoryContext);
        out.pid = MyProcPid;
        out.db = if i0 != 0 {
            get_database_name(MyDatabaseId)
        } else {
            ptr::null()
        };
        0
    }
}

pub(crate) unsafe fn census_ctxs(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let top_cx = TopMemoryContext;
        if top_cx.is_null() {
            0
        } else {
            walk_sift_ctxs(
                top_cx,
                p0.cast_mut().cast(),
                i0 as c_int,
                p1.cast_mut().cast(),
            ) as u64
        }
    }
}

pub(crate) unsafe fn limit_info(_p0: *const c_void) -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        #[repr(C)]
        struct CLimInfo {
            rows: *const c_void,
            defs: *const i64,
            eff: *const i64,
            count: usize,
        }
        let out = &mut *_p0.cast_mut().cast::<CLimInfo>();
        out.rows = pg::sift_crt_pg_limit_rows() as usize as *const c_void;
        out.defs = pg::sift_crt_pg_defaults() as usize as *const i64;
        out.eff = pg::sift_crt_pg_effective() as usize as *const i64;
        out.count = pg::sift_crt_pg_limit_count() as usize;
    }
    0
}

pub(crate) fn xact_touch() -> u64 {
    sift_xact_touch();
    0
}

pub(crate) unsafe fn xid_mvcc_stat(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let xid = (i0 & 0xFFFF_FFFF) as u32;
        let has_own = ((i0 >> 32) & 1) != 0;
        if has_own && TransactionIdIsCurrentTransactionId(xid) {
            return 4; // SIFT_XSTAT_SELF
        }
        if XidInMVCCSnapshot(xid, p0.cast_mut().cast()) {
            return 2; // SIFT_XSTAT_NOT_SEEN
        }
        if TransactionIdDidCommit(xid) { 1 } else { 3 }
    }
}

pub(crate) fn xid_foreign_stat(i0: i64) -> u64 {
    unsafe {
        let xid = i0 as u32;
        if TransactionIdIsInProgress(xid) {
            5 // SIFT_XSTAT_RUNNING
        } else if TransactionIdDidCommit(xid) {
            1 // SIFT_XSTAT_COMMITTED
        } else {
            3 // SIFT_XSTAT_ABORTED
        }
    }
}

pub(crate) unsafe fn lwlock_cond(p0: *const c_void, i0: i64) -> u64 {
    unsafe { u64::from(LWLockConditionalAcquire(p0.cast_mut(), i0 as c_int)) }
}

pub(crate) unsafe fn part_lock_rel(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let tag = partition_lock_tag(p0, p1, i0);
        let mode = (i0 & 0xFFFF_FFFF) as c_int;
        LockRelease((&raw const tag).cast(), mode, false);
        0
    }
}

pub(crate) unsafe fn part_lock_mode_held(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let tag = partition_lock_tag(p0, p1, i0);
        let mode = (i0 & 0xFFFF_FFFF) as c_int;
        u64::from(LockHeldByMe((&raw const tag).cast(), mode, false))
    }
}

pub(crate) unsafe fn prng_range(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let lo = *p0.cast::<u64>();
        let hi = *p1.cast::<u64>();
        pg_prng_uint64_range((&raw mut pg_global_prng_state).cast(), lo, hi)
    }
}

pub(crate) unsafe fn meta_reads_get(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        // `SiftMetaPageData.reads` at offset 624; `SiftMetaReads` is 16 bytes each (kind 0..3).
        let src = p0.cast::<u8>().add(624 + (i0 as usize) * 16);
        ptr::copy_nonoverlapping(src, p1.cast_mut().cast::<u8>(), 16);
        0
    }
}

pub(crate) unsafe fn vac_lock_held(p0: *const c_void) -> u64 {
    unsafe {
        let lr = &*p0.cast::<CLockRelId>();
        let tag = CLockTag {
            f1: lr.db_id,
            f2: lr.rel_id,
            f3: SIFT_F2_VACUUM_READ_LOCK_BLKNO,
            f4: 0,
            locktag_type: LOCKTAG_PAGE,
            lockmethodid: 1,
        };
        u64::from(LockHeldByMe(
            (&raw const tag).cast(),
            crate::crt::host::pg_syms::SHARE_LOCK,
            false,
        ))
    }
}

pub(crate) unsafe fn vac_unlock_share(p0: *const c_void) -> u64 {
    unsafe {
        UnlockPage(
            p0.cast_mut().cast(),
            SIFT_F2_VACUUM_READ_LOCK_BLKNO,
            crate::crt::host::pg_syms::SHARE_LOCK,
        );
        0
    }
}

pub(crate) unsafe fn vac_unlock_lr(p0: *const c_void) -> u64 {
    unsafe {
        let lr = &*p0.cast::<CLockRelId>();
        let tag = CLockTag {
            f1: lr.db_id,
            f2: lr.rel_id,
            f3: SIFT_F2_VACUUM_READ_LOCK_BLKNO,
            f4: 0,
            locktag_type: LOCKTAG_PAGE,
            lockmethodid: 1,
        };
        if LockHeldByMe(
            (&raw const tag).cast(),
            crate::crt::host::pg_syms::SHARE_LOCK,
            false,
        ) {
            LockRelease(
                (&raw const tag).cast(),
                crate::crt::host::pg_syms::SHARE_LOCK,
                false,
            );
        }
        0
    }
}

pub(crate) unsafe fn vac_cond_excl(p0: *const c_void) -> u64 {
    unsafe {
        let ok = ConditionalLockPage(
            p0.cast_mut().cast(),
            SIFT_F2_VACUUM_READ_LOCK_BLKNO,
            EXCLUSIVE_LOCK,
        );
        if ok {
            UnlockPage(
                p0.cast_mut().cast(),
                SIFT_F2_VACUUM_READ_LOCK_BLKNO,
                EXCLUSIVE_LOCK,
            );
        }
        u64::from(ok)
    }
}

pub(crate) fn reg_hor_cbs() -> u64 {
    if !HOR_CBS_DONE.with(Cell::get) {
        HOR_CBS_DONE.with(|c| c.set(true));
        sift_xact_callback(Some(hor_xact_cb), ptr::null_mut());
        sift_subxact_callback(Some(hor_subxact_cb), ptr::null_mut());
    }
    0
}

pub(crate) fn standby_floor() -> u64 {
    unsafe {
        let mut floor = u64::MAX;
        let _ = sift_maint_standby_info(ptr::null_mut(), &mut floor);
        floor
    }
}

pub(crate) fn maint_autovac() -> u64 {
    unsafe {
        u64::from(
            crate::crt::host::pg_syms::MyBackendType == crate::crt::host::pg_syms::B_AUTOVAC_WORKER
                && autovacuum_work_mem != -1,
        )
    }
}

pub(crate) fn malloc_trim() -> u64 {
    unsafe {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let _ = crate::crt::host::pg_syms::malloc_trim(0);
        0
    }
}

pub(crate) fn heap_free_bytes() -> u64 {
    unsafe {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            crate::crt::host::pg_syms::mallinfo2().fordblks as u64
        }
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        {
            0
        }
    }
}

pub(crate) fn have_mallinfo2() -> u64 {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        1
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        0
    }
}

pub(crate) unsafe fn errctx_set(p0: *const c_void) -> u64 {
    unsafe {
        error_context_stack = p0.cast_mut();
        0
    }
}

pub(crate) unsafe fn sift_r3_host_errctx_lookup_name(
    relid: u32,
    out_kind: &mut c_char,
    buf: *mut c_char,
    cap: usize,
) -> bool {
    unsafe {
        let name = get_rel_name(relid);
        let schema = if !name.is_null() {
            let ns = crate::crt::host::pg_syms::get_rel_namespace(relid);
            crate::crt::host::pg_syms::get_namespace_name(ns)
        } else {
            ptr::null_mut()
        };
        *out_kind = get_rel_relkind(relid);
        if schema.is_null() {
            if !name.is_null() {
                crate::crt::host::pg_syms::pfree(name.cast());
            }
            return false;
        }
        if !buf.is_null() && cap > 0 {
            let full = std::format!(
                "{}.{}\0",
                CStr::from_ptr(schema).to_string_lossy(),
                CStr::from_ptr(name).to_string_lossy()
            );
            copy_cstr_raw(buf.cast(), full.as_ptr().cast(), cap);
        }
        crate::crt::host::pg_syms::pfree(name.cast());
        crate::crt::host::pg_syms::pfree(schema.cast());
        true
    }
}

pub(crate) unsafe fn unlock_rel_ext(p0: *const c_void) -> u64 {
    unsafe {
        UnlockRelationForExtension(p0.cast_mut().cast(), EXCLUSIVE_LOCK);
        0
    }
}

pub(crate) unsafe fn ext_held(p0: *const c_void) -> u64 {
    unsafe {
        let lr = &*p0.cast::<CLockRelId>();
        let tag = CLockTag {
            f1: lr.db_id,
            f2: lr.rel_id,
            f3: 0,
            f4: 0,
            locktag_type: LOCKTAG_RELATION_EXTEND,
            lockmethodid: 1,
        };
        u64::from(LockHeldByMe((&raw const tag).cast(), EXCLUSIVE_LOCK, false))
    }
}

pub(crate) fn check_is_prob(i0: i64) -> u64 {
    let code = i0 as c_int;
    // `ERRCODE_DATA_CORRUPTED` (XX001) or `ERRCODE_INDEX_CORRUPTED` (XX002).
    let c1 = crate::crt::host::pg_sqlstate(b"XX001") as c_int;
    let c2 = crate::crt::host::pg_sqlstate(b"XX002") as c_int;
    u64::from(code == c1 || code == c2)
}

pub(crate) unsafe fn subxact_must_rethrow(p0: *const sift_abi::PgErrorData) -> u64 {
    unsafe {
        if p0.is_null() {
            return u64::from(QueryCancelPending != 0 || ProcDiePending != 0);
        }
        let ed = &*p0.cast::<crate::crt::host::pg_syms::CErrorDataHead>();
        let cat_op_int = crate::crt::host::pg_sqlstate(b"57000") as c_int;
        let oom = crate::crt::host::pg_sqlstate(b"53200") as c_int;
        let err_cat = ed.sqlerrcode & 0x0FFF;
        u64::from(
            QueryCancelPending != 0
                || ProcDiePending != 0
                || err_cat == cat_op_int
                || ed.sqlerrcode == oom,
        )
    }
}

pub(crate) fn wrk_slots() -> u64 {
    unsafe {
        worker_table(
            &WORKER_SLOTS_PTR,
            c"sift_workers_2".as_ptr(),
            SIFT_MAINT_MAX_WORKERS * 8,
            worker_slots_init,
            (&raw const WORKER_SLOTS_FALLBACK).cast_mut().cast(),
        )
    }
}

pub(crate) fn wrk_refused() -> u64 {
    unsafe {
        worker_table(
            &WORKER_REFUSED_PTR,
            c"sift_refused_2".as_ptr(),
            SIFT_NJOBS * 8,
            worker_refused_init,
            (&raw const WORKER_REFUSED_FALLBACK).cast_mut().cast(),
        )
    }
}

pub(crate) fn wrk_lease_ms() -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        i64::from(crate::crt::host::pg_syms::sift_test_worker_lease_ms) as u64
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

pub(crate) fn wrk_reg_held_exit() -> u64 {
    unsafe {
        crate::crt::host::shm_budget::sift_shm_register_before_exit(worker_exit_cb, 0);
        0
    }
}

pub(crate) fn wrk_queue_enter_io() -> u64 {
    sift_f2_pace_reset();
    sift_f2_pace_begin();
    0
}

pub(crate) fn par_reg_exit() -> u64 {
    unsafe {
        crate::crt::host::shm_budget::sift_shm_register_before_exit(par_members_exit_cb, 0);
        0
    }
}

pub(crate) unsafe fn par_bar_attach(p0: *const c_void) -> u64 {
    unsafe {
        let _ = BarrierAttach(p0.cast_mut());
        0
    }
}

pub(crate) unsafe fn par_bar_detach(p0: *const c_void) -> u64 {
    unsafe {
        let _ = BarrierDetach(p0.cast_mut());
        0
    }
}

pub(crate) unsafe fn par_cv_bcast(p0: *const c_void) -> u64 {
    unsafe {
        let mut ptrs = [ptr::null_mut::<c_void>(); 2];
        pg::sift_crt_pg_barrier(p0, ptrs.as_mut_ptr().cast());
        let cv = ptrs[1].cast::<u8>().add(4).cast::<c_void>();
        ConditionVariableBroadcast(cv);
        0
    }
}

pub(crate) unsafe fn par_cv_prep(p0: *const c_void) -> u64 {
    unsafe {
        let mut ptrs = [ptr::null_mut::<c_void>(); 2];
        pg::sift_crt_pg_barrier(p0, ptrs.as_mut_ptr().cast());
        let cv = ptrs[1].cast::<u8>().add(4).cast::<c_void>();
        ConditionVariablePrepareToSleep(cv);
        0
    }
}

pub(crate) fn par_cv_cancel() -> u64 {
    unsafe {
        let _ = ConditionVariableCancelSleep();
        0
    }
}

pub(crate) unsafe fn par_bar_init(p0: *const c_void) -> u64 {
    unsafe {
        BarrierInit(p0.cast_mut(), 0);
        let mut ptrs = [ptr::null_mut::<c_void>(); 2];
        pg::sift_crt_pg_barrier(p0, ptrs.as_mut_ptr().cast());
        *ptrs[0].cast::<u32>() = 0;
        *ptrs[1].cast::<u32>() = 0;
        let cv = ptrs[1].cast::<u8>().add(4).cast::<c_void>();
        ConditionVariableInit(cv);
        0
    }
}

pub(crate) unsafe fn terminate_workers(p0: *const sift_abi::HostParallelLeader, wait: bool) -> u64 {
    unsafe {
        let ldr = &*p0.cast::<crate::crt::host::pg_syms::CSiftParLeader>();
        if !ldr.pcxt.is_null() {
            let nw = *ldr.pcxt.cast::<u8>().add(28).cast::<c_int>() as usize;
            let workers = *ldr.pcxt.cast::<u8>().add(96).cast::<*mut *mut c_void>();
            if !workers.is_null() {
                for i in 0..nw {
                    let h = *workers.cast::<u8>().add(i * 16).cast::<*mut c_void>();
                    if !h.is_null() {
                        crate::crt::host::pg_syms::TerminateBackgroundWorker(h);
                    }
                }
                if !wait {
                    return 0;
                }
                for i in 0..nw {
                    let h = *workers.cast::<u8>().add(i * 16).cast::<*mut c_void>();
                    if !h.is_null() {
                        let _ = crate::crt::host::pg_syms::WaitForBackgroundWorkerShutdown(h);
                    }
                }
            }
        }
        0
    }
}

pub(crate) fn reg_syscache_cb(i0: i64) -> u64 {
    unsafe {
        CacheRegisterSyscacheCallback(i0 as c_int, syscache_cb, 0);
        0
    }
}

pub(crate) unsafe fn rel_is_plain_slow(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let mut o = [0u64; 5];
        if pg::sift_crt_pg_rel_info(i0 as u32, o.as_mut_ptr()) == 0 {
            *p0.cast_mut().cast::<bool>() = false;
            return 0;
        }
        let rk = o[0] as u8;
        let has_sub = o[1] != 0;
        let relam = o[2] as u32;
        let has_idx = o[3] != 0;
        let rel = o[4] as usize as *mut c_void;
        let cat = &*sift_catalog();
        let mut plain = (rk == b'r' || rk == b'm') && !has_sub && relam != cat.tbl_am;
        if plain && has_idx {
            let mut eb = sift_abi::SiftErrBuf::default();
            let mut la_ret: u64 = 0;

            let mut la_p0: *mut c_void = rel;
            if pg::sift_crt_pg_index_list(la_p0, &mut la_p0, &mut la_ret, &mut eb)
                == sift_abi::SiftStatus::Ok
                && la_ret > 0
                && !la_p0.is_null()
            {
                let oids = core::slice::from_raw_parts(la_p0.cast::<u32>(), la_ret as usize);
                for &id in oids {
                    let am = crate::crt::host::leaf::queries::relid_relam(id);
                    if am == cat.am
                        || am == cat.col_am
                        || crate::crt::host::pg_syms::sift_am_oid_is_derived(am)
                    {
                        plain = false;
                        break;
                    }
                }
                crate::crt::host::pg_syms::pfree(la_p0);
            }
        }
        crate::crt::host::pg_syms::RelationClose(rel.cast());
        *p0.cast_mut().cast::<bool>() = true;
        u64::from(plain)
    }
}

pub(crate) fn ops_can_track() -> u64 {
    unsafe {
        u64::from(
            IsTransactionState()
                && !crate::crt::host::pg_syms::sift_catalog_absent()
                && crate::crt::host::pg_syms::sift_db_has_extension(),
        )
    }
}

pub(crate) unsafe fn ops_in_pend_del(p0: *const c_void) -> u64 {
    unsafe {
        let target = &*p0.cast::<CRelFileLocator>();
        let mut files = ptr::null_mut();
        let n = smgrGetPendingDeletes(false, &mut files);
        let mut found = false;
        if n > 0 && !files.is_null() {
            for f in sift_pg_base::guard::opt_slice(files, n as usize) {
                if f.spc_oid == target.spc_oid
                    && f.db_oid == target.db_oid
                    && f.rel_number == target.rel_number
                {
                    found = true;
                    break;
                }
            }
            crate::crt::host::pg_syms::pfree(files.cast());
        }
        u64::from(found)
    }
}

pub(crate) unsafe fn maint_ctx_push(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let ec = p0.cast_mut().cast::<*mut c_void>();
        *ec.add(0) = error_context_stack;
        *ec.add(1) = maint_errctx_cb as *mut c_void;
        *ec.add(2) = i0 as usize as *mut c_void;
        error_context_stack = p0.cast_mut();
        0
    }
}

pub(crate) fn pg_index_retire_begin() -> u64 {
    index_retire_begin();
    0
}

pub(crate) fn test_disk_check(_i0: i64) -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        let lim = crate::crt::host::pg_syms::sift_test_disk_blocks;
        u64::from(lim > 0 && (_i0 as u32) > (lim as u32))
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

pub(crate) fn rel_kind_and_name(i0: i64) -> u64 {
    unsafe {
        let relid = (i0 & 0xFFFF_FFFF) as u32;
        let mode = i0 >> 32;
        if mode == 0 {
            get_rel_relkind(relid) as u8 as u64
        } else {
            get_rel_name(relid) as usize as u64
        }
    }
}

pub(crate) fn heap_of_rel(relid: u32) -> u32 {
    unsafe {
        match rel_kind_and_name(i64::from(relid)) as u8 {
            b'i' | b'I' => IndexGetRelation(relid, true),
            _ => relid,
        }
    }
}

unsafe fn partition_lock_tag(p0: *const c_void, p1: *const c_void, i0: i64) -> CLockTag {
    unsafe {
        let mut lr = CLockRelId::default();
        pg::sift_crt_pg_lock_id(p0, (&raw mut lr).cast());
        CLockTag {
            f1: lr.db_id,
            f2: lr.rel_id,
            f3: p1 as usize as u32,
            f4: ((i0 >> 32) & 0xFFFF) as u16,
            locktag_type: LOCKTAG_ADVISORY,
            lockmethodid: 2,
        }
    }
}

unsafe fn worker_table(
    cache: &'static std::thread::LocalKey<Cell<*mut c_void>>,
    name: *const c_char,
    bytes: usize,
    init: crate::crt::host::pg_syms::SiftDsmInitFn,
    fallback: *mut c_void,
) -> u64 {
    let cur = cache.with(Cell::get);
    if !cur.is_null() {
        return cur as usize as u64;
    }
    let ptr = unsafe { sift_dsm_try(name, bytes, init) };
    let table = if ptr.is_null() { fallback } else { ptr };
    cache.with(|c| c.set(table));
    table as usize as u64
}
