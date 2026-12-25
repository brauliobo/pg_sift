//! Rust orchestration and unified leaf adapters replacing `src/host_pg/shm_host.c`
//! and `src/host_pg/shm_pg.c` (exit-callback registry, cluster memory admission,
//! manifest/epoch/dhash/combiner/retired/lease/tid_dyn host adapters).

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    OP_INIT_SUBSYS, OP_SHM_CHECK_INT, OP_SHM_COMB_APPLY_TRY, OP_SHM_EPOCH_HOLD,
    OP_SHM_LEASE_GROW_TRY, OP_SHM_POSTWAL_FAULT, OP_SHM_RETHROW_ED, OP_SHM_TEST_EPOCH_LEAVE,
    OP_SHM_TEST_EPOCH_STATS, Q_GUC_MAX_SRV_MEM, Q_MCXT_DELETE, Q_PHASE_VISIT,
    Q_SHM_BUDGET_REG_XACT, Q_SHM_COMB_BACKOFF, Q_SHM_COMB_GATHER, Q_SHM_COMB_QINIT,
    Q_SHM_COMB_QVIEW, Q_SHM_COMB_REG_EXIT, Q_SHM_COMB_WAIT, Q_SHM_COMB_WAIT_DONE,
    Q_SHM_DHASH_ATTACH, Q_SHM_DHASH_CTRL_INIT, Q_SHM_DHASH_CTRL_V, Q_SHM_DHASH_SH_V,
    Q_SHM_DSA_DETACH, Q_SHM_ENSURE_EXIT, Q_SHM_EPOCH_ATTACH, Q_SHM_EPOCH_INFO, Q_SHM_EPOCH_REL_LOC,
    Q_SHM_EPOCH_VIEW, Q_SHM_EPOCH_XACT_TOUCH, Q_SHM_EXIT_AFTER_CONN, Q_SHM_HOLD_INT,
    Q_SHM_INT_PEND, Q_SHM_LEASE_CLAIM_LK, Q_SHM_LEASE_FILL_EXIT, Q_SHM_LEASE_NSLOTS,
    Q_SHM_LEASE_REG, Q_SHM_LEASE_RET_PAUSE, Q_SHM_LEASE_RET_PTR, Q_SHM_LEASE_SLOT_AT,
    Q_SHM_LEASE_SLOT_V, Q_SHM_LEDGER_GET, Q_SHM_LOC_HASH, Q_SHM_LWLOCK_TRY, Q_SHM_MY_PROCNO,
    Q_SHM_RES_INT, Q_SHM_RET_INIT, Q_SHM_RET_OVF_ATTACH, Q_SHM_RET_SHARD, Q_SHM_RET_VIEW,
    Q_SHM_TID_DYN_AREA, Q_SHM_TID_DYN_NOTE, Q_SHM_TID_DYN_READY, Q_SHM_TID_DYN_SH_V,
    Q_SHM_TID_IDX_V, Q_SHM_TID_REG, Q_SHM_TID_TBL_V, Q_SHM_USLEEP10, Q_SHM_WAKE, Q_SHM_XACT_TRACK,
    crt_call, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_void, set_invariant,
    sift_r3_host_now_us, sift_r3_host_recovery_in_progress, sift_shm_host_backoff_no_cfi,
};
use crate::core_runtime::shm_budget::{
    sift_rs_admit_limit_bytes, sift_rs_admit_pressure, sift_rs_admit_sub_sat,
    sift_rs_admit_take_bytes,
};
use crate::r3_core_ffi::{pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;
use crate::tbc_rest_ffi::shm_combiner::{
    CCombArena, CCombHdr, CCombOps, CCombQueueView, sift_rs_comb_lead_exit, sift_rs_comb_submit,
};
use crate::tbc_rest_ffi::shm_dhash::{CDHashCtrlView, CDHashLocal, CDHashShardView};
use crate::tbc_rest_ffi::shm_lease::{
    CLeaseSlotView, sift_rs_lease_fill_exit, sift_rs_lease_grow_commit, sift_rs_lease_take_step,
};
use crate::tbc_rest_ffi::shm_manifest_epoch::{
    CBackendReaderView, CStructEpochStats, sift_rs_struct_epoch_advance,
    sift_rs_struct_epoch_clear, sift_rs_struct_epoch_enter, sift_rs_struct_epoch_floor,
    sift_rs_struct_epoch_leave,
};
use crate::tbc_rest_ffi::shm_retired::CRetiredPoolsView;
use crate::tbc_rest_ffi::shm_tid::{
    CTidDynShardView, CTidIdxView, CTidTableView, sift_rs_shm_tid_lease_floor,
};
use sift_shm::RelFileLocator;

// =========================================================================
// 1. Exit-callback registry & Cluster memory admission (`shm_pg.c` -> Rust)
// =========================================================================

pub type PgOnExitCb = unsafe extern "C" fn(c_int, usize);
pub type CacheReclaimFn = unsafe extern "C" fn();

const SHM_BEFORE_EXIT_CBS_MAX: usize = 128;
const SHM_DSA_EXIT_CBS_MAX: usize = 32;

#[derive(Copy, Clone)]
struct ExitCb {
    func: PgOnExitCb,
    arg: usize,
}

#[repr(C)]
struct CAdmitLedger {
    committed: AtomicU64,
    admit_spills: AtomicU64,
    admit_denials: AtomicU64,
}

struct BudgetState {
    before_cbs: [Option<ExitCb>; SHM_BEFORE_EXIT_CBS_MAX],
    nbefore: usize,
    dsa_cbs: [Option<ExitCb>; SHM_DSA_EXIT_CBS_MAX],
    ndsa: usize,
    exit_gen: c_int,
    exiting: bool,
    local_admitted: i64,
    local_backend_cache: usize,
    cache_reclaim: Option<CacheReclaimFn>,
    exit_registered: bool,
}

impl BudgetState {
    const fn new() -> Self {
        Self {
            before_cbs: [None; SHM_BEFORE_EXIT_CBS_MAX],
            nbefore: 0,
            dsa_cbs: [None; SHM_DSA_EXIT_CBS_MAX],
            ndsa: 0,
            exit_gen: 0,
            exiting: false,
            local_admitted: 0,
            local_backend_cache: 0,
            cache_reclaim: None,
            exit_registered: false,
        }
    }
}

thread_local! {
    static BUDGET: RefCell<BudgetState> = const { RefCell::new(BudgetState::new()) };
}

#[inline]
unsafe fn ledger_get() -> *mut CAdmitLedger {
    unsafe { crt_q_ptr(Q_SHM_LEDGER_GET, ptr::null(), ptr::null(), 0).cast() }
}

#[inline]
fn ensure_exit_hook() {
    let need = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        if s.exit_gen == 0 {
            s.exit_gen = 1;
            Some(s.exit_gen)
        } else {
            None
        }
    });
    if let Some(g) = need {
        unsafe {
            crt_q(Q_SHM_ENSURE_EXIT, ptr::null(), ptr::null(), i64::from(g));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_is_exiting() -> bool {
    BUDGET.with(|c| c.borrow().exiting)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_exit_after_connect() {
    let next = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        if s.exit_gen != 0 {
            s.exit_gen += 1;
            Some(s.exit_gen)
        } else {
            None
        }
    });
    if let Some(g) = next {
        unsafe {
            crt_q(
                Q_SHM_EXIT_AFTER_CONN,
                ptr::null(),
                ptr::null(),
                i64::from(g),
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_register_before_exit(func: PgOnExitCb, arg: usize) {
    let dup = BUDGET.with(|c| {
        let s = c.borrow();
        (0..s.nbefore).any(|i| {
            s.before_cbs[i].is_some_and(|e| e.func as usize == func as usize && e.arg == arg)
        })
    });
    if dup {
        return;
    }
    ensure_exit_hook();
    let ok = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        if s.nbefore >= SHM_BEFORE_EXIT_CBS_MAX {
            return false;
        }
        let idx = s.nbefore;
        s.before_cbs[idx] = Some(ExitCb { func, arg });
        s.nbefore += 1;
        true
    });
    if !ok {
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                set_invariant(eb, "sift: too many shared memory exit callbacks")
            });
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_register_dsa_exit(func: PgOnExitCb, arg: usize) {
    let dup = BUDGET.with(|c| {
        let s = c.borrow();
        (0..s.ndsa)
            .any(|i| s.dsa_cbs[i].is_some_and(|e| e.func as usize == func as usize && e.arg == arg))
    });
    if dup {
        return;
    }
    ensure_exit_hook();
    BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        if s.ndsa < SHM_DSA_EXIT_CBS_MAX {
            let idx = s.ndsa;
            s.dsa_cbs[idx] = Some(ExitCb { func, arg });
            s.ndsa += 1;
        }
    });
}

unsafe fn return_credits(include_cache: bool) {
    let l = unsafe { ledger_get() };
    if l.is_null() {
        return;
    }
    let (adm, cache) = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        let a = if s.local_admitted > 0 {
            let v = s.local_admitted as u64;
            s.local_admitted = 0;
            v
        } else {
            0
        };
        let b = if include_cache && s.local_backend_cache > 0 {
            let v = s.local_backend_cache as u64;
            s.local_backend_cache = 0;
            v
        } else {
            0
        };
        (a, b)
    });
    if adm > 0 {
        unsafe { sift_rs_admit_sub_sat((&raw const (*l).committed).cast_mut().cast(), adm) };
    }
    if cache > 0 {
        unsafe { sift_rs_admit_sub_sat((&raw const (*l).committed).cast_mut().cast(), cache) };
    }
}

unsafe extern "C" fn return_credits_exit_cb(_code: c_int, arg: usize) {
    unsafe { return_credits(arg != 0) };
}

pub(crate) unsafe extern "C" fn sift_crt_shm_before_exit_dispatch(code: c_int, gen_arg: c_int) {
    let expected = BUDGET.with(|c| c.borrow().exit_gen);
    if gen_arg != expected {
        return;
    }
    loop {
        let cb = BUDGET.with(|c| {
            let mut s = c.borrow_mut();
            if s.nbefore == 0 {
                None
            } else {
                let idx = s.nbefore - 1;
                s.nbefore = idx;
                s.before_cbs[idx].take()
            }
        });
        let Some(cb) = cb else { break };
        unsafe { (cb.func)(code, cb.arg) };
    }
    BUDGET.with(|c| c.borrow_mut().exiting = true);
    let mut i = BUDGET.with(|c| c.borrow().ndsa);
    while i > 0 {
        i -= 1;
        let cb = BUDGET.with(|c| c.borrow().dsa_cbs[i]);
        if let Some(cb) = cb {
            unsafe { (cb.func)(code, cb.arg) };
        }
    }
    unsafe { return_credits(true) };
}

pub(crate) unsafe extern "C" fn sift_crt_shm_budget_xact_end() {
    let lim = sift_shm_server_memory_limit();
    unsafe { return_credits(lim == 0) };
}

pub(crate) unsafe extern "C" fn sift_crt_shm_max_mem_assign(newval: c_int) {
    let new_limit = sift_rs_admit_limit_bytes(newval);
    let (local_cache, reclaim) = BUDGET.with(|c| {
        let s = c.borrow();
        (s.local_backend_cache, s.cache_reclaim)
    });
    if local_cache == 0 {
        return;
    }
    let l = unsafe { ledger_get() };
    if new_limit == 0 {
        if !l.is_null() {
            unsafe {
                sift_rs_admit_sub_sat(
                    (&raw const (*l).committed).cast_mut().cast(),
                    local_cache as u64,
                );
            }
        }
        BUDGET.with(|c| c.borrow_mut().local_backend_cache = 0);
        return;
    }
    let used = if l.is_null() {
        0
    } else {
        unsafe { (*l).committed.load(Ordering::Relaxed) as usize }
    };
    if (local_cache > new_limit || used > new_limit)
        && let Some(rc) = reclaim
    {
        unsafe { rc() };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_budget_define_gucs() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[9], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_server_memory_limit() -> usize {
    let kb = unsafe { crt_q(Q_GUC_MAX_SRV_MEM, ptr::null(), ptr::null(), 0) as i32 };
    sift_rs_admit_limit_bytes(kb)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_server_memory_used() -> usize {
    let l = unsafe { ledger_get() };
    if l.is_null() {
        0
    } else {
        unsafe { (*l).committed.load(Ordering::Relaxed) as usize }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_mem_pressure(extra: usize) -> c_int {
    let limit = sift_shm_server_memory_limit();
    if limit == 0 {
        return 0; // SIFT_ADMIT_OK
    }
    if unsafe { ledger_get() }.is_null() {
        return 2; // SIFT_ADMIT_DENY
    }
    c_int::from(sift_rs_admit_pressure(
        limit as u64,
        sift_shm_server_memory_used() as u64,
        extra as u64,
    ))
}

unsafe fn reserve_bytes(bytes: usize, limit: usize, count_denial: bool) -> bool {
    let l = unsafe { ledger_get() };
    if l.is_null() {
        return false;
    }
    let need_reg = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        if !s.exit_registered {
            s.exit_registered = true;
            true
        } else {
            false
        }
    });
    if need_reg {
        unsafe {
            sift_shm_register_before_exit(return_credits_exit_cb, 1);
            crt_q(Q_SHM_BUDGET_REG_XACT, ptr::null(), ptr::null(), 0);
        }
    }
    unsafe {
        super::runtime::sift_r3_host_xact_touch();
        crt_q(Q_PHASE_VISIT, ptr::null(), ptr::null(), 29); // take_bytes_visits
        sift_rs_admit_take_bytes(
            (&raw const (*l).committed).cast_mut().cast(),
            (&raw const (*l).admit_spills).cast_mut().cast(),
            (&raw const (*l).admit_denials).cast_mut().cast(),
            bytes as u64,
            limit as u64,
            count_denial,
        )
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_register_cache_reclaim(func: Option<CacheReclaimFn>) {
    BUDGET.with(|c| c.borrow_mut().cache_reclaim = func);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_mem_admit(bytes: usize) -> bool {
    let limit = sift_shm_server_memory_limit();
    if limit == 0 || bytes == 0 {
        return true;
    }
    let (reclaim, local_cache) = BUDGET.with(|c| {
        let s = c.borrow();
        (s.cache_reclaim, s.local_backend_cache)
    });
    if let Some(rc) = reclaim
        && local_cache > 0
    {
        if !unsafe { reserve_bytes(bytes, limit, false) } {
            unsafe { rc() };
            if !unsafe { reserve_bytes(bytes, limit, true) } {
                return false;
            }
        }
    } else if !unsafe { reserve_bytes(bytes, limit, true) } {
        return false;
    }
    BUDGET.with(|c| c.borrow_mut().local_admitted += bytes as i64);
    true
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_mem_admitted() -> usize {
    BUDGET.with(|c| c.borrow().local_admitted.max(0) as usize)
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_backend_cache_reserved() -> usize {
    BUDGET.with(|c| c.borrow().local_backend_cache)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_mem_release(bytes: usize) {
    if bytes == 0 {
        return;
    }
    let admitted = BUDGET.with(|c| c.borrow().local_admitted);
    if admitted <= 0 {
        return;
    }
    let l = unsafe { ledger_get() };
    if l.is_null() {
        return;
    }
    let give = bytes.min(admitted as usize);
    BUDGET.with(|c| c.borrow_mut().local_admitted -= give as i64);
    unsafe { sift_rs_admit_sub_sat((&raw const (*l).committed).cast_mut().cast(), give as u64) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_backend_cache_reserve(mut bytes: usize) -> bool {
    let limit = sift_shm_server_memory_limit();
    if limit == 0 {
        bytes = 0;
    }
    let cur = BUDGET.with(|c| c.borrow().local_backend_cache);
    if bytes > cur && !unsafe { reserve_bytes(bytes - cur, limit, true) } {
        return false;
    }
    if bytes < cur {
        let l = unsafe { ledger_get() };
        if !l.is_null() {
            unsafe {
                sift_rs_admit_sub_sat(
                    (&raw const (*l).committed).cast_mut().cast(),
                    (cur - bytes) as u64,
                );
            }
        }
    }
    BUDGET.with(|c| c.borrow_mut().local_backend_cache = bytes);
    true
}
