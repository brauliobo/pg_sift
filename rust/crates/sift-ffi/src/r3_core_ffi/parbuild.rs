//! Rust cutover of `src/core/parbuild.c`.

pub(crate) use crate::r3_core_ffi::crt::worker_par::{
    sift_par_end, sift_r3_host_par_barrier_arrive_wait, sift_r3_host_par_barrier_attach,
    sift_r3_host_par_barrier_detach, sift_r3_host_par_barrier_ptrs, sift_r3_host_par_cv_broadcast,
    sift_r3_host_par_cv_cancel, sift_r3_host_par_cv_prepare, sift_r3_host_par_cv_sleep,
    sift_r3_host_par_launch_core, sift_r3_host_par_leader_participation,
    sift_r3_host_par_register_exit, sift_r3_host_par_wait_workers_finish,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::progress_ops::sift_progress_wait;
use super::set_err;

#[repr(C)]
#[derive(Debug)]
pub struct CParMember {
    pub b: *mut c_void,
    pub pcxt: *mut c_void,
    pub joined: bool,
    pub next: *mut CParMember,
}

struct ParLocal {
    members: *mut CParMember,
    hooked: bool,
}

thread_local! {
    static PAR: RefCell<ParLocal> = const {
        RefCell::new(ParLocal {
            members: core::ptr::null_mut(),
            hooked: false,
        })
    };
}

/// Replaces `sift_par_divisor` from `src/core/parbuild.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_par_divisor(nworkers: i32) -> f64 {
    let mut divisor = f64::from(nworkers.max(1));
    // SAFETY: reads PG GUC `parallel_leader_participation`.
    if nworkers > 0 && unsafe { sift_r3_host_par_leader_participation() } {
        let extra = (1.0 - 0.3 * f64::from(nworkers)).max(0.0);
        divisor = f64::from(nworkers) + extra;
    }
    divisor
}

/// Replaces `sift_par_barrier_join` from `src/core/parbuild.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_join(
    m: *mut CParMember,
    b: *mut c_void,
    pcxt: *mut c_void,
) {
    // SAFETY: initializes `m`.
    unsafe {
        *m = CParMember {
            b,
            pcxt,
            joined: true,
            next: core::ptr::null_mut(),
        };
    }
    if pcxt.is_null() {
        let need_hook = PAR.with(|c| {
            let mut st = c.borrow_mut();
            let h = !st.hooked;
            st.hooked = true;
            // SAFETY: inserts `m` at head of `members` list.
            unsafe { (*m).next = st.members };
            st.members = m;
            h
        });
        if need_hook {
            // SAFETY: registers `before_shmem_exit` callback.
            unsafe { sift_r3_host_par_register_exit() };
        }
    }
    let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
    // SAFETY: attaches to PG `Barrier`, increments `joined`, broadcasts `joined_cv`.
    unsafe {
        sift_r3_host_par_barrier_attach(b);
        sift_r3_host_par_barrier_ptrs(b, &mut joined_ptr, &mut aborted_ptr);
        (*joined_ptr).fetch_add(1, Ordering::AcqRel);
        sift_r3_host_par_cv_broadcast(b);
    }
}

#[inline]
unsafe fn is_aborted(m: *const CParMember) -> bool {
    let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
    // SAFETY: reads `b->aborted` atomically.
    unsafe {
        sift_r3_host_par_barrier_ptrs((*m).b, &mut joined_ptr, &mut aborted_ptr);
        (*aborted_ptr).load(Ordering::Acquire) != 0
    }
}

/// Replaces `sift_par_barrier_finish` from `src/core/parbuild.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_finish(m: *mut CParMember) {
    PAR.with(|c| {
        let mut st = c.borrow_mut();
        let mut cur = &mut st.members;
        while !(*cur).is_null() {
            if *cur == m {
                // SAFETY: unlinks `m` from list.
                *cur = unsafe { (*m).next };
                break;
            }
            // SAFETY: advances pointer.
            cur = unsafe { &mut (**cur).next };
        }
    });
    // SAFETY: clears joined flag and detaches barrier.
    unsafe {
        (*m).joined = false;
        sift_r3_host_par_barrier_detach((*m).b);
    }
}

/// Replaces `sift_par_barrier_leave` from `src/core/parbuild.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_leave(m: *mut CParMember) {
    // SAFETY: `m` is valid.
    if !unsafe { (*m).joined } {
        return;
    }
    let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
    // SAFETY: cancels sleep, marks barrier aborted, wakes waiters, detaches.
    unsafe {
        sift_r3_host_par_cv_cancel();
        sift_r3_host_par_barrier_ptrs((*m).b, &mut joined_ptr, &mut aborted_ptr);
        (*aborted_ptr).swap(1, Ordering::AcqRel);
        sift_r3_host_par_cv_broadcast((*m).b);
        sift_par_barrier_finish(m);
    }
}

/// Called from C before_shmem_exit hook for parallel build worker members.
pub(crate) extern "C" fn sift_rs_r3_par_members_exit() {
    loop {
        let head = PAR.with(|c| c.borrow().members);
        if head.is_null() {
            break;
        }
        // SAFETY: `head` is a live `CParMember` registered by this backend.
        unsafe { sift_par_barrier_leave(head) };
    }
}

unsafe fn raise_abort(m: *mut CParMember, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: leaves barrier and waits for workers to finish (propagating worker error if any).
    unsafe {
        let pcxt = (*m).pcxt;
        sift_par_barrier_leave(m);
        st_try!(sift_r3_host_par_wait_workers_finish(pcxt, err));
        set_err(
            err,
            SiftStatus::ErrInvalidParam,
            "a participant of a parallel build stopped without an error",
            None,
            Some("More details may be available in the server log; run the statement again."),
        )
    }
}

/// Fallible Rust core of `sift_par_barrier_await`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_par_barrier_await(
    m: *mut CParMember,
    nparticipants: i32,
    wait_event: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let b = unsafe { (*m).b };
    let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
    // SAFETY: resolves atomic pointers inside `SiftParBarrier`.
    unsafe { sift_r3_host_par_barrier_ptrs(b, &mut joined_ptr, &mut aborted_ptr) };

    sift_progress_wait(wait_event);
    // SAFETY: prepares CV sleep.
    unsafe { sift_r3_host_par_cv_prepare(b) };
    let mut st = SiftStatus::Ok;
    // SAFETY: sleeps on CV until `joined >= nparticipants` or aborted.
    while unsafe { (*joined_ptr).load(Ordering::Acquire) } < nparticipants as u32
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        && unsafe { (*aborted_ptr).load(Ordering::Acquire) } == 0
    {
        // SAFETY: CV sleep wrapped in `SIFT_HOST_TRY`.
        st = unsafe { sift_r3_host_par_cv_sleep(b, wait_event, err) };
        if st != SiftStatus::Ok {
            break;
        }
    }
    // SAFETY: always cancels sleep and clears wait progress.
    unsafe { sift_r3_host_par_cv_cancel() };
    sift_progress_wait(0);
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: checks abort flag.
    if unsafe { is_aborted(m) } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        return unsafe { raise_abort(m, err) };
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_par_barrier_arrive`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_par_barrier_arrive(
    m: *mut CParMember,
    wait_event: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks abort flag and arrives at barrier inside `SIFT_HOST_TRY`.
    unsafe {
        if !is_aborted(m) {
            sift_progress_wait(wait_event);
            let st = sift_r3_host_par_barrier_arrive_wait((*m).b, wait_event, err);
            sift_progress_wait(0);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        *out_ok = !is_aborted(m);
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_par_barrier_lead`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_par_barrier_lead(
    m: *mut CParMember,
    wait_event: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    // SAFETY: arrives at barrier; if aborted, raises worker error.
    st_try!(unsafe { sift_rs_r3_par_barrier_arrive(m, wait_event, &mut ok, err) });
    if !ok {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        return unsafe { raise_abort(m, err) };
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_par_launch`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_par_launch(
    ldr: *mut c_void,
    what: *const c_char,
    index: *mut c_void,
    nworkers: i32,
    phase: *mut CParMember,
    out_attached: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut attached = false;
    // SAFETY: launches and awaits worker attachment inside `SIFT_HOST_TRY`.
    let st =
        unsafe { sift_r3_host_par_launch_core(ldr, what, index, nworkers, &mut attached, err) };
    if !attached {
        if !phase.is_null() {
            // SAFETY: leaves barrier on failure or 0 workers.
            unsafe { sift_par_barrier_leave(phase) };
        }
        // SAFETY: ends parallel context.
        unsafe { sift_par_end(ldr) };
    }
    // SAFETY: `out_attached` is writable.
    unsafe { *out_attached = attached };
    st
}
