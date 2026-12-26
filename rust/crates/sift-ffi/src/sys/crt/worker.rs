//! Rust cutover of `src/core/worker.c`.

use crate::r3_ajsp_ffi::maint_orch_ext::sift_maint_async_enabled;
pub(crate) use crate::sys::crt::host::cache_prog::sift_r3_host_my_db;
pub(crate) use crate::sys::crt::host::worker_par::{
    sift_r3_host_worker_bgw_type, sift_r3_host_worker_lease_ms, sift_r3_host_worker_log_refused,
    sift_r3_host_worker_max_guc, sift_r3_host_worker_max_procs, sift_r3_host_worker_nap_io,
    sift_r3_host_worker_queue_enter_io, sift_r3_host_worker_refused,
    sift_r3_host_worker_register_bgw, sift_r3_host_worker_register_held_exit,
    sift_r3_host_worker_slots, sift_r3_host_worker_stamp_ok,
};
use crate::sys::maint::pacer::sift_pacer_note_starved;
use crate::sys::maint::pacer::sift_pacer_should_yield;
use crate::sys::maint::runtime::sift_maint_active_workers;
use crate::sys::maint::runtime::sift_maint_other_bgworkers;
use crate::sys::maint::step_drain::sift_maint_wake_quiet;
use crate::sys::shm::maint_db::sift_maint_effective_max;
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::sync::atomic::Ordering;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{cstr_or_empty, sift_r3_host_now_us};
pub use crate::abi::consts::{
    SIFT_JOB_NONE, SIFT_JOB_ROLLUP, SIFT_MAINT_MAX_WORKERS, SIFT_NJOBS, SIFT_TIER_P0, SIFT_TIER_P1,
    SIFT_TIER_P2, SIFT_TIER_P3,
};

pub const SIFT_WK_N: usize = 10;
pub const SIFT_JOB_ORPHANS: i32 = 7;

const SLOT_STARTED: u64 = 1;
const SLOT_START_LEASE_US: i64 = 30 * 1_000_000;
const REFUSED_LOG_INTERVAL: u64 = 60 * 60 * 1_000_000;
const NOT_A_QUEUE_WORKER: i32 = -1;

struct KindDesc {
    job: i32,
    tier: i32,
    stays: bool,
}

const WORKER_KINDS: [KindDesc; SIFT_WK_N] = [
    KindDesc {
        job: 2,
        tier: SIFT_TIER_P1,
        stays: true,
    }, // BM25_MAINT
    KindDesc {
        job: 1,
        tier: SIFT_TIER_P0,
        stays: true,
    }, // BM25_READ_PROMOTE
    KindDesc {
        job: 2,
        tier: SIFT_TIER_P1,
        stays: true,
    }, // COL_MAINT
    KindDesc {
        job: 1,
        tier: SIFT_TIER_P0,
        stays: true,
    }, // COL_READ_PROMOTE
    KindDesc {
        job: 5,
        tier: SIFT_TIER_P1,
        stays: false,
    }, // COL_TRACK
    KindDesc {
        job: 6,
        tier: SIFT_TIER_P1,
        stays: false,
    }, // COL_ROLLUP
    KindDesc {
        job: 7,
        tier: SIFT_TIER_P3,
        stays: false,
    }, // COL_ORPHANS
    KindDesc {
        job: 8,
        tier: SIFT_TIER_P2,
        stays: false,
    }, // TBL_MAINT
    KindDesc {
        job: 8,
        tier: SIFT_TIER_P0,
        stays: false,
    }, // TBL_SETTLE
    KindDesc {
        job: 9,
        tier: SIFT_TIER_P0,
        stays: false,
    }, // QUARANTINE
];

const JOB_NAMES: [&[u8]; SIFT_NJOBS] = [
    b"\0",
    b"promote\0",
    b"merge\0",
    b"rewrite\0",
    b"vacuum\0",
    b"track\0",
    b"rollup\0",
    b"orphans\0",
    b"table\0",
    b"quarantine\0",
];

const JOB_HINTS: [&[u8]; SIFT_NJOBS] = [
    b"\0",
    b"The inserting sessions promote and merge instead.\0",
    b"The inserting sessions promote and merge instead, and VACUUM merges.\0",
    b"Run SELECT * FROM sift.maintain(index), or REINDEX INDEX CONCURRENTLY.\0",
    b"\0",
    b"The next read of the log asks for it again.\0",
    b"The requests stay queued; SELECT * FROM sift.maintain(index) refreshes them now.\0",
    b"The triggers do nothing; the next statement of their table that fires one asks again.\0",
    b"The next write asks for it again, and VACUUM does the same work.\0",
    b"The index stays out of service in the registry of the server only (persisted = false in sift.quarantine); the next plan that leaves it out asks again, at most every 10 seconds, and a restart before the flag is written forgets it until the damage is read again.\0",
];

pub type CWorkerMainFn = Option<unsafe extern "C" fn(usize)>;

struct WorkerLocal {
    mains: [CWorkerMainFn; SIFT_WK_N],
    my_slot: i32,
    my_claim: u64,
    my_kind: usize,
    queue_tier: i32,
    #[cfg(feature = "testing")]
    held: [(i32, u64); SIFT_MAINT_MAX_WORKERS],
    #[cfg(feature = "testing")]
    nheld: usize,
    #[cfg(feature = "testing")]
    held_hooked: bool,
}

impl WorkerLocal {
    const fn new() -> Self {
        Self {
            mains: [None; SIFT_WK_N],
            my_slot: -1,
            my_claim: 0,
            my_kind: SIFT_WK_N,
            queue_tier: NOT_A_QUEUE_WORKER,
            #[cfg(feature = "testing")]
            held: [(0, 0); SIFT_MAINT_MAX_WORKERS],
            #[cfg(feature = "testing")]
            nheld: 0,
            #[cfg(feature = "testing")]
            held_hooked: false,
        }
    }
}

thread_local! {
    static WORKER: RefCell<WorkerLocal> = const { RefCell::new(WorkerLocal::new()) };
}

unsafe extern "C" {}

/// Replaces `sift_worker_define` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_define(kind: i32, main: CWorkerMainFn) {
    if (kind as usize) < SIFT_WK_N {
        WORKER.with(|c| c.borrow_mut().mains[kind as usize] = main);
    }
}

/// Returns the registered worker main function for `kind`.
pub(crate) extern "C" fn sift_rs_r3_worker_get_main(kind: i32) -> CWorkerMainFn {
    if (kind as usize) < SIFT_WK_N {
        WORKER.with(|c| c.borrow().mains[kind as usize])
    } else {
        None
    }
}

/// Replaces `sift_job_name` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_job_name(job: i32) -> *const c_char {
    if job > SIFT_JOB_NONE && (job as usize) < SIFT_NJOBS {
        JOB_NAMES[job as usize].as_ptr().cast::<c_char>()
    } else {
        core::ptr::null()
    }
}

/// Replaces `sift_worker_stays` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_stays(kind: i32) -> bool {
    if (kind as usize) < SIFT_WK_N {
        WORKER_KINDS[kind as usize].stays
    } else {
        false
    }
}

#[inline]
fn start_lease_us() -> i64 {
    // SAFETY: reads test lease knob.
    let ms = unsafe { sift_r3_host_worker_lease_ms() };
    if ms > 0 {
        i64::from(ms) * 1000
    } else {
        SLOT_START_LEASE_US
    }
}

#[inline]
fn slot_lapsed(word: u64, now: i64) -> bool {
    word != 0 && (word & SLOT_STARTED) == 0 && (now - (word >> 1) as i64) > start_lease_us()
}

fn slots_taken() -> i32 {
    // SAFETY: returns pointer to `SIFT_MAINT_MAX_WORKERS` atomic words.
    let base = unsafe { sift_r3_host_worker_slots() };
    let mut n = 0i32;
    for i in 0..SIFT_MAINT_MAX_WORKERS {
        // SAFETY: `i < SIFT_MAINT_MAX_WORKERS`.
        if unsafe { (*base.add(i)).load(Ordering::Relaxed) } != 0 {
            n += 1;
        }
    }
    n
}

fn workers_cap(tier: i32) -> i32 {
    // SAFETY: reads GUCs and active bgworker count.
    let mut cap = unsafe {
        sift_maint_effective_max(
            sift_r3_host_worker_max_guc(),
            sift_r3_host_worker_max_procs(),
            sift_maint_other_bgworkers(),
        )
    };
    if tier > SIFT_TIER_P1 && cap >= 2 {
        cap -= 1;
    }
    cap
}

/// Replaces `sift_worker_legacy_active` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_legacy_active() -> i32 {
    slots_taken()
}

fn slot_claim(tier: i32) -> Option<(i32, u64)> {
    // SAFETY: returns atomic slot array + timestamp.
    let (base, now) = unsafe { (sift_r3_host_worker_slots(), sift_r3_host_now_us()) };
    let cap = workers_cap(tier);
    for i in 0..SIFT_MAINT_MAX_WORKERS {
        // SAFETY: `i < SIFT_MAINT_MAX_WORKERS`.
        let slot = unsafe { &*base.add(i) };
        let seen = slot.load(Ordering::Relaxed);
        if slot_lapsed(seen, now) {
            let _ = slot.compare_exchange(seen, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }
    // SAFETY: reads active queue workers.
    if cap <= 0 || slots_taken() + sift_maint_active_workers() >= cap {
        return None;
    }
    let claim = (now as u64) << 1;
    for i in 0..(cap as usize).min(SIFT_MAINT_MAX_WORKERS) {
        // SAFETY: `i < SIFT_MAINT_MAX_WORKERS`.
        let slot = unsafe { &*base.add(i) };
        let mut seen = slot.load(Ordering::Relaxed);
        if slot_lapsed(seen, now)
            && slot
                .compare_exchange(seen, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            seen = 0;
        }
        if seen == 0
            && slot
                .compare_exchange(0, claim, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            // SAFETY: re-checks total worker count after claiming.
            if slots_taken() + sift_maint_active_workers() <= cap {
                return Some((i as i32, claim));
            }
            let _ = slot.compare_exchange(claim, 0, Ordering::AcqRel, Ordering::Relaxed);
            return None;
        }
    }
    None
}

fn slot_give_back(slot_idx: i32, claim: u64) {
    if slot_idx < 0 || (slot_idx as usize) >= SIFT_MAINT_MAX_WORKERS {
        return;
    }
    // SAFETY: `slot_idx < SIFT_MAINT_MAX_WORKERS`.
    let slot = unsafe { &*sift_r3_host_worker_slots().add(slot_idx as usize) };
    let seen = slot.load(Ordering::Relaxed);
    if (seen >> 1) == (claim >> 1) {
        let _ = slot.compare_exchange(seen, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

/// Called by C worker main when worker process starts.
pub(crate) extern "C" fn sift_rs_r3_worker_started(slot: i32, claim: u64, kind: i32) {
    WORKER.with(|c| {
        let mut st = c.borrow_mut();
        st.my_slot = slot;
        st.my_claim = claim;
        st.my_kind = kind as usize;
    });
    // SAFETY: registers `before_shmem_exit` callback so the worker always releases its slot on exit.
    unsafe { sift_r3_host_worker_register_held_exit() };
    if slot >= 0 && (slot as usize) < SIFT_MAINT_MAX_WORKERS {
        // SAFETY: marks `SLOT_STARTED` bit in shared slot word.
        let s = unsafe { &*sift_r3_host_worker_slots().add(slot as usize) };
        let _ = s.compare_exchange(
            claim,
            claim | SLOT_STARTED,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
    }
}

/// Called by C before_shmem_exit hook for a worker.
pub(crate) extern "C" fn sift_rs_r3_worker_release_self() {
    let (slot, claim) = WORKER.with(|c| {
        let st = c.borrow();
        (st.my_slot, st.my_claim)
    });
    slot_give_back(slot, claim);
    // SAFETY: wakes launcher quietly.
    sift_maint_wake_quiet();
}

fn emit_refused(job: i32, subject: *const c_char) {
    // SAFETY: rate-limits refusal LOG line to once per hour per job.
    let is_log = unsafe {
        let arr = sift_r3_host_worker_refused();
        let now = sift_r3_host_now_us() as u64;
        let cell = &*arr.add(job as usize);
        let seen = cell.load(Ordering::Relaxed);
        now.wrapping_sub(seen) >= REFUSED_LOG_INTERVAL
            && cell
                .compare_exchange(seen, now, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
    };
    let for_index = job != SIFT_JOB_ROLLUP && job != SIFT_JOB_ORPHANS;
    // SAFETY: logs refused worker message via PG ereport.
    unsafe {
        sift_r3_host_worker_log_refused(
            is_log,
            for_index,
            JOB_NAMES[job as usize].as_ptr().cast::<c_char>(),
            subject,
            sift_r3_host_worker_max_guc(),
            slots_taken(),
            sift_r3_host_worker_max_procs(),
            JOB_HINTS[job as usize].as_ptr().cast::<c_char>(),
        );
    }
}

/// Fallible Rust core of `sift_worker_register`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_worker_register(
    kind: i32,
    subject: *const c_char,
    main_arg: usize,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let desc = &WORKER_KINDS[kind as usize];
    let Some((slot, claim)) = slot_claim(desc.tier) else {
        // SAFETY: notes starvation and logs refusal.
        unsafe {
            sift_pacer_note_starved(
                desc.tier as u32,
                sift_r3_host_my_db(),
                sift_r3_host_now_us(),
            );
        }
        emit_refused(desc.job, subject);
        // SAFETY: `out_ok` is writable.
        unsafe { *out_ok = false };
        return SiftStatus::Ok;
    };
    let mut ok = false;
    // SAFETY: registers dynamic PG background worker inside `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_r3_host_worker_register_bgw(
            kind,
            JOB_NAMES[desc.job as usize].as_ptr().cast::<c_char>(),
            subject,
            main_arg,
            slot,
            claim,
            &mut ok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        slot_give_back(slot, claim);
        return st;
    }
    if !ok {
        slot_give_back(slot, claim);
        emit_refused(desc.job, subject);
    }
    // SAFETY: `out_ok` is writable.
    unsafe { *out_ok = ok };
    SiftStatus::Ok
}

/// Replaces `sift_worker_test_hold` from `src/core/worker.c`.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_test_hold(n: i32) -> i32 {
    let need_hook = WORKER.with(|c| !core::mem::replace(&mut c.borrow_mut().held_hooked, true));
    if need_hook {
        // SAFETY: registers exit hook to release held test slots.
        unsafe { sift_r3_host_worker_register_held_exit() };
    }
    let to_release: Vec<(i32, u64)> = WORKER.with(|c| {
        let mut st = c.borrow_mut();
        let mut v = Vec::new();
        while st.nheld > 0 {
            st.nheld -= 1;
            v.push(st.held[st.nheld]);
        }
        v
    });
    for (slot, claim) in to_release {
        slot_give_back(slot, claim);
    }
    let target = (n.max(0) as usize).min(SIFT_MAINT_MAX_WORKERS);
    let mut count = 0usize;
    while count < target {
        if let Some((slot, claim)) = slot_claim(SIFT_TIER_P0) {
            WORKER.with(|c| {
                let mut st = c.borrow_mut();
                let idx = st.nheld;
                st.held[idx] = (slot, claim);
                st.nheld = idx + 1;
            });
            count += 1;
        } else {
            break;
        }
    }
    count as i32
}

/// Replaces `sift_worker_queue_enter` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_queue_enter() {
    WORKER.with(|c| c.borrow_mut().queue_tier = SIFT_TIER_P0);
    // SAFETY: opens maintenance ring & resets/begins f2 pacing.
    unsafe { sift_r3_host_worker_queue_enter_io() };
}

/// Replaces `sift_worker_queue_tier` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_queue_tier(tier: i32) {
    WORKER.with(|c| c.borrow_mut().queue_tier = tier);
}

/// Replaces `sift_worker_queue_leave` from `src/core/worker.c`.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_queue_leave() {
    WORKER.with(|c| c.borrow_mut().queue_tier = NOT_A_QUEUE_WORKER);
}

/// Replaces `sift_worker_in_queue` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_in_queue() -> bool {
    WORKER.with(|c| c.borrow().queue_tier != NOT_A_QUEUE_WORKER)
}

fn worker_job() -> i32 {
    // SAFETY: returns `MyBgworkerEntry->bgw_type` if `MyBackendType == B_BG_WORKER`, else null.
    let ptr = unsafe { sift_r3_host_worker_bgw_type() };
    if ptr.is_null() {
        return SIFT_JOB_NONE;
    }
    // SAFETY: `ptr` is NUL-terminated.
    let s = unsafe { cstr_or_empty(ptr) };
    let Some(rest) = s.strip_prefix("sift ") else {
        return SIFT_JOB_NONE;
    };
    for (j, name) in JOB_NAMES.iter().enumerate().skip(1) {
        if rest.as_bytes() == &name[..name.len() - 1] {
            return j as i32;
        }
    }
    SIFT_JOB_NONE
}

/// Replaces `sift_worker_paced` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_paced() -> bool {
    sift_worker_in_queue() || worker_job() != SIFT_JOB_NONE
}

/// Replaces `sift_worker_tier` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_tier() -> i32 {
    WORKER.with(|c| {
        let st = c.borrow();
        if st.queue_tier != NOT_A_QUEUE_WORKER {
            st.queue_tier
        } else if st.my_kind >= SIFT_WK_N {
            SIFT_TIER_P0
        } else {
            WORKER_KINDS[st.my_kind].tier
        }
    })
}

/// Replaces `sift_worker_should_yield` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_should_yield(db: u32) -> bool {
    let (qt, mk) = WORKER.with(|c| {
        let st = c.borrow();
        (st.queue_tier, st.my_kind)
    });
    // SAFETY: reads `GetCurrentTimestamp` and pacer/maint state.
    unsafe {
        if qt != NOT_A_QUEUE_WORKER {
            return !sift_maint_async_enabled()
                || sift_pacer_should_yield(qt as u32, db, sift_r3_host_now_us());
        }
        mk < SIFT_WK_N
            && sift_pacer_should_yield(WORKER_KINDS[mk].tier as u32, db, sift_r3_host_now_us())
    }
}

/// Replaces `sift_worker_nap` from `src/core/worker.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_worker_nap(ms: i64) {
    // SAFETY: reports IDLE, naps, reports RUNNING.
    unsafe { sift_r3_host_worker_nap_io(ms) };
}

/// Fallible Rust core of `sift_worker_ok`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_worker_ok(
    index: *mut c_void,
    job: i32,
    start: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads timestamp and updates metapage inside `SIFT_HOST_TRY`.
    unsafe {
        let now = sift_r3_host_now_us();
        let ms = ((now - start) / 1000).clamp(0, i64::from(u32::MAX)) as u32;
        sift_r3_host_worker_stamp_ok(index, job, now, ms, err)
    }
}
