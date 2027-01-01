use crate::abi::consts::SIFT_ADMIT_DENY;
use crate::abi::sift_types::CAdmitLedger;
use crate::crt::dispatch::sift_xact_callback;
use crate::crt::host::cb_sql::shm_budget_xact_cb;
use crate::crt::host::leaf::queries;
use crate::crt::host::pg_syms::{self, before_shmem_exit};
use crate::runtime::shm_budget::{
    sift_rs_admit_give, sift_rs_admit_limit_bytes, sift_rs_admit_lower, sift_rs_admit_pressure, sift_rs_admit_take,
};
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_alloc::{Full, Source};
pub use sift_pg_agg_exec::shared::sys::shm_budget::PgOnExitCb;
use sift_pg_base::pg::frame::global as pg_global;
use std::sync::Arc;
pub type CacheReclaimFn = unsafe fn();
const SHM_BEFORE_EXIT_CBS_MAX: usize = 128;
const SHM_DSA_EXIT_CBS_MAX: usize = 32;
#[derive(Copy, Clone)]
struct ExitCb {
    func: PgOnExitCb,
    arg: usize,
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
sift_pg_base::pg_backend_local! {
    static BUDGET: RefCell<BudgetState> = const { RefCell::new(BudgetState::new()) };
}
#[inline]
fn ledger(attach: bool) -> Option<&'static CAdmitLedger> {
    // SAFETY: the segment stays mapped until the backend exits, and all its fields are atomic.
    unsafe { queries::shm_ledger_get(attach).cast::<CAdmitLedger>().as_ref() }
}
fn ledger_attached() -> Option<&'static CAdmitLedger> {
    ledger(false)
}
fn ledger_get() -> Option<&'static CAdmitLedger> {
    ledger(true)
}
#[inline]
unsafe extern "C" fn leave_cb(code: c_int, generation: usize) {
    sift_crt_shm_before_exit_dispatch(code, generation as c_int);
}
/// Asks PostgreSQL to call `leave_cb`: the first time, or again after a connection added callbacks of its own.
fn call_at_exit(first: bool) {
    let generation = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        ((s.exit_gen == 0) == first).then(|| {
            s.exit_gen += 1;
            s.exit_gen as usize
        })
    });
    if let Some(generation) = generation {
        // SAFETY: the callback only takes a number.
        unsafe { before_shmem_exit(leave_cb, generation) };
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_is_exiting() -> bool {
    BUDGET.with(|c| c.borrow().exiting)
}
pub extern "C" fn sift_shm_exit_after_connect() {
    call_at_exit(false);
}
fn register_exit_cb(
    pick: impl Fn(&mut BudgetState) -> (&mut [Option<ExitCb>], &mut usize),
    func: PgOnExitCb,
    arg: usize,
) -> bool {
    let dup = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        let (cbs, n) = pick(&mut s);
        cbs.iter().take(*n).any(|slot| slot.is_some_and(|e| e.func as usize == func as usize && e.arg == arg))
    });
    if dup {
        return true;
    }
    call_at_exit(true);
    BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        let (cbs, n) = pick(&mut s);
        let Some(slot) = cbs.get_mut(*n) else {
            return false;
        };
        *slot = Some(ExitCb { func, arg });
        *n += 1;
        true
    })
}
/// Calls `func` before the process leaves the shared memory.
///
/// # Safety
/// `func` must be callable with `arg` until the process ends.
pub(crate) unsafe fn before_exit(func: PgOnExitCb, arg: usize) -> Result<(), sift_host::SiftError> {
    register_exit_cb(|s| (&mut s.before_cbs, &mut s.nbefore), func, arg)
        .then_some(())
        .ok_or_else(|| sift_host::SiftError::invariant("sift: too many shared memory exit callbacks"))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_register_before_exit(func: PgOnExitCb, arg: usize) {
    // SAFETY: as the caller promises.
    unsafe { pg_global::result(|| before_exit(func, arg)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_register_dsa_exit(func: PgOnExitCb, arg: usize) {
    let _ = register_exit_cb(|s| (&mut s.dsa_cbs, &mut s.ndsa), func, arg);
}
fn return_credits(include_cache: bool) {
    let bytes = BUDGET.with(|c| {
        let mut s = c.borrow_mut();
        let admitted = core::mem::take(&mut s.local_admitted).max(0) as u64;
        admitted + if include_cache { core::mem::take(&mut s.local_backend_cache) as u64 } else { 0 }
    });
    if bytes > 0
        && let Some(ledger) = ledger_attached()
    {
        sift_rs_admit_give(ledger, bytes);
    }
}
unsafe extern "C" fn return_credits_exit_cb(_code: c_int, arg: usize) {
    return_credits(arg != 0);
}
pub(crate) fn sift_crt_shm_before_exit_dispatch(code: c_int, gen_arg: c_int) {
    unsafe {
        let expected = BUDGET.with(|c| c.borrow().exit_gen);
        if gen_arg != expected {
            return;
        }
        // A backend exiting from an aborted transaction still has CurrentResourceOwner pointing to a
        // releasing owner; clear it so exit-time DSM/DSA teardown never triggers ResourceOwnerEnlarge.
        let saved = crate::pg::externs::CurrentResourceOwner;
        crate::pg::externs::CurrentResourceOwner = ptr::null_mut();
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
            (cb.func)(code, cb.arg);
        }
        BUDGET.with(|c| c.borrow_mut().exiting = true);
        let mut i = BUDGET.with(|c| c.borrow().ndsa);
        while i > 0 {
            i -= 1;
            let cb = BUDGET.with(|c| c.borrow().dsa_cbs[i]);
            if let Some(cb) = cb {
                (cb.func)(code, cb.arg);
            }
        }
        return_credits(true);
        let budgeted = BUDGETED.swap(0, Ordering::Relaxed);
        if budgeted > 0
            && let Some(ledger) = ledger_attached()
        {
            sift_rs_admit_give(ledger, budgeted);
        }
        crate::pg::externs::CurrentResourceOwner = saved;
    }
}
pub(crate) fn sift_crt_shm_budget_xact_end() {
    let lim = sift_shm_server_memory_limit();
    return_credits(lim == 0);
}
pub(crate) fn sift_crt_shm_max_mem_assign(newval: c_int) {
    unsafe {
        let new_limit = sift_rs_admit_limit_bytes(newval);
        let (local_cache, reclaim) = BUDGET.with(|c| {
            let s = c.borrow();
            (s.local_backend_cache, s.cache_reclaim)
        });
        if local_cache == 0 {
            return;
        }
        if new_limit == 0 {
            if let Some(ledger) = ledger_attached() {
                sift_rs_admit_give(ledger, local_cache as u64);
            }
            BUDGET.with(|c| c.borrow_mut().local_backend_cache = 0);
            return;
        }
        if (local_cache > new_limit || sift_shm_server_memory_used() > new_limit)
            && let Some(rc) = reclaim
        {
            rc();
        }
    }
}
pub(crate) use crate::crt::host::leaf::op_par::init_shm_budget as sift_shm_budget_define_gucs;
pub extern "C" fn sift_shm_server_memory_limit() -> usize {
    let kb = unsafe { pg_syms::sift_max_server_memory_usage };
    sift_rs_admit_limit_bytes(kb)
}
pub extern "C" fn sift_shm_server_memory_used() -> usize {
    ledger_get().map_or(0, |ledger| ledger.committed.load(Ordering::Relaxed) as usize)
}
pub extern "C" fn sift_shm_mem_pressure(extra: usize) -> c_int {
    let limit = sift_shm_server_memory_limit();
    if limit == 0 {
        return 0; // SIFT_ADMIT_OK
    }
    if ledger_get().is_none() {
        return SIFT_ADMIT_DENY;
    }
    c_int::from(sift_rs_admit_pressure(limit as u64, sift_shm_server_memory_used() as u64, extra as u64))
}
fn return_at_exit() {
    if !BUDGET.with(|c| core::mem::replace(&mut c.borrow_mut().exit_registered, true)) {
        // SAFETY: the callback is a static function that takes any argument.
        unsafe { sift_shm_register_before_exit(return_credits_exit_cb, 1) };
        sift_xact_callback(Some(shm_budget_xact_cb), ptr::null_mut());
    }
}
fn reserve_bytes(bytes: usize, limit: usize, count_denial: bool) -> bool {
    let Some(ledger) = ledger_get() else { return false };
    return_at_exit();
    crate::crt::dispatch::sift_xact_touch();
    crate::crt::host::cache_prog::sift_r3_host_phase_visit(29); // take_bytes_visits
    sift_rs_admit_take(ledger, bytes as u64, limit as u64, count_denial)
}
/// What the budgets of this backend hold of the limit of the server. It goes back at exit, before the last contexts are deleted.
static BUDGETED: AtomicU64 = AtomicU64::new(0);
/// `sift.max_server_memory_usage` as the source of budgets, also on helper threads and while a memory context is reset.
#[derive(Debug)]
struct ServerMemory {
    ledger: Option<&'static CAdmitLedger>,
    limit: u64,
}
impl Source for ServerMemory {
    fn take(&self, bytes: usize) -> Result<(), Full> {
        let used = match self.ledger {
            Some(ledger) if sift_rs_admit_take(ledger, bytes as u64, self.limit, true) => {
                BUDGETED.fetch_add(bytes as u64, Ordering::Relaxed);
                return Ok(());
            }
            Some(ledger) => ledger.committed.load(Ordering::Relaxed),
            None => self.limit,
        };
        Err(Full { needed: bytes, free: self.limit.saturating_sub(used) as usize })
    }
    fn give(&self, bytes: usize) {
        if let Some(ledger) = self.ledger {
            sift_rs_admit_give(ledger, sift_rs_admit_lower(&BUDGETED, bytes as u64));
        }
    }
}
/// The limit of the server for a budget that starts with `minimum` bytes. The caches of this backend make room for them.
pub(crate) fn server_memory(minimum: usize) -> Option<Arc<dyn Source>> {
    let limit = sift_shm_server_memory_limit();
    if limit == 0 {
        return None;
    }
    return_at_exit();
    let (reclaim, cached) = BUDGET.with(|c| (c.borrow().cache_reclaim, c.borrow().local_backend_cache));
    if let Some(reclaim) = reclaim
        && cached > 0
        && sift_shm_mem_pressure(minimum) == SIFT_ADMIT_DENY
    {
        // SAFETY: the callback evicts entries that no statement holds, on the backend thread.
        unsafe { reclaim() };
    }
    Some(Arc::new(ServerMemory { ledger: ledger_get(), limit: limit as u64 }))
}
pub fn sift_shm_register_cache_reclaim(func: Option<CacheReclaimFn>) {
    BUDGET.with(|c| c.borrow_mut().cache_reclaim = func);
}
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
        if !reserve_bytes(bytes, limit, false) {
            unsafe { rc() };
            if !reserve_bytes(bytes, limit, true) {
                return false;
            }
        }
    } else if !reserve_bytes(bytes, limit, true) {
        return false;
    }
    BUDGET.with(|c| c.borrow_mut().local_admitted += bytes as i64);
    true
}
#[cfg(feature = "testing")]
pub fn sift_shm_mem_admitted() -> usize {
    BUDGET.with(|c| c.borrow().local_admitted.max(0) as usize)
}
#[cfg(feature = "testing")]
pub extern "C" fn sift_shm_backend_cache_reserved() -> usize {
    BUDGET.with(|c| c.borrow().local_backend_cache)
}
pub unsafe extern "C" fn sift_shm_mem_release(bytes: usize) {
    if bytes == 0 {
        return;
    }
    let admitted = BUDGET.with(|c| c.borrow().local_admitted);
    if admitted <= 0 {
        return;
    }
    let Some(ledger) = ledger_attached() else { return };
    let give = bytes.min(admitted as usize);
    BUDGET.with(|c| c.borrow_mut().local_admitted -= give as i64);
    sift_rs_admit_give(ledger, give as u64);
}
pub unsafe fn sift_shm_backend_cache_reserve(mut bytes: usize) -> bool {
    let limit = sift_shm_server_memory_limit();
    if limit == 0 {
        bytes = 0;
    }
    let cur = BUDGET.with(|c| c.borrow().local_backend_cache);
    if bytes > cur && !reserve_bytes(bytes - cur, limit, true) {
        return false;
    }
    if bytes < cur
        && let Some(ledger) = ledger_attached()
    {
        sift_rs_admit_give(ledger, (cur - bytes) as u64);
    }
    BUDGET.with(|c| c.borrow_mut().local_backend_cache = bytes);
    true
}
