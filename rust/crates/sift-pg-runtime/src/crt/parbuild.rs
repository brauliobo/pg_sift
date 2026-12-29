use super::progress_ops::sift_progress_wait;
use super::set_err;
pub(crate) use crate::crt::host::worker_par::{
    sift_par_end, sift_r3_host_par_barrier_arrive_wait, sift_r3_host_par_barrier_attach,
    sift_r3_host_par_barrier_detach, sift_r3_host_par_barrier_ptrs, sift_r3_host_par_cv_broadcast,
    sift_r3_host_par_cv_cancel, sift_r3_host_par_cv_prepare, sift_r3_host_par_cv_sleep,
    sift_r3_host_par_launch_core, sift_r3_host_par_leader_participation,
    sift_r3_host_par_register_exit, sift_r3_host_par_wait_workers_finish,
};
use core::cell::RefCell;
use core::ffi::c_char;
use core::sync::atomic::Ordering;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub use sift_pg_base::abi::engine::CParMember;
struct ParLocal {
    members: *mut CParMember,
    hooked: bool,
}
sift_pg_base::pg_backend_local! {
    static PAR: RefCell<ParLocal> = const {
        RefCell::new(ParLocal {
            members: core::ptr::null_mut(),
            hooked: false,
        })
    };
}
pub extern "C" fn sift_par_divisor(nworkers: i32) -> f64 {
    let mut divisor = f64::from(nworkers.max(1));
    if nworkers > 0 && sift_r3_host_par_leader_participation() {
        let extra = (1.0 - 0.3 * f64::from(nworkers)).max(0.0);
        divisor = f64::from(nworkers) + extra;
    }
    divisor
}
pub unsafe extern "C" fn sift_par_barrier_join(
    m: *mut CParMember,
    b: *mut sift_abi::handles::SiftParBarrier,
    pcxt: *mut sift_abi::handles::ParallelContext,
) {
    unsafe {
        *m = CParMember {
            b: b.cast(),
            pcxt: pcxt.cast(),
            joined: true,
            next: core::ptr::null_mut(),
        };
        if pcxt.is_null() {
            let need_hook = PAR.with(|c| {
                let mut st = c.borrow_mut();
                let h = !st.hooked;
                st.hooked = true;
                (*m).next = st.members;
                st.members = m;
                h
            });
            if need_hook {
                sift_r3_host_par_register_exit();
            }
        }
        let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
        sift_r3_host_par_barrier_attach(b.cast());
        sift_r3_host_par_barrier_ptrs(b.cast(), &mut joined_ptr, &mut aborted_ptr);
        (*joined_ptr).fetch_add(1, Ordering::AcqRel);
        sift_r3_host_par_cv_broadcast(b.cast());
    }
}
#[inline]
fn is_aborted(m: &CParMember) -> bool {
    let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
    unsafe {
        sift_r3_host_par_barrier_ptrs(m.b.cast(), &mut joined_ptr, &mut aborted_ptr);
        (*aborted_ptr).load(Ordering::Acquire) != 0
    }
}
pub unsafe extern "C" fn sift_par_barrier_finish(m: *mut CParMember) {
    unsafe {
        PAR.with(|c| {
            let mut st = c.borrow_mut();
            let mut cur = &mut st.members;
            while !(*cur).is_null() {
                if *cur == m {
                    *cur = (*m).next;
                    break;
                }
                cur = &mut (**cur).next;
            }
        });
        (*m).joined = false;
        sift_r3_host_par_barrier_detach((*m).b.cast());
    }
}
pub unsafe extern "C" fn sift_par_barrier_leave(m: *mut CParMember) {
    unsafe {
        if !(*m).joined {
            return;
        }
        let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
        sift_r3_host_par_cv_cancel();
        sift_r3_host_par_barrier_ptrs((*m).b.cast(), &mut joined_ptr, &mut aborted_ptr);
        (*aborted_ptr).swap(1, Ordering::AcqRel);
        sift_r3_host_par_cv_broadcast((*m).b.cast());
        sift_par_barrier_finish(m);
    }
}
pub(crate) fn sift_rs_r3_par_members_exit() {
    loop {
        let head = PAR.with(|c| c.borrow().members);
        if head.is_null() {
            break;
        }
        unsafe { sift_par_barrier_leave(head) };
    }
}
unsafe fn raise_abort(m: *mut CParMember, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let pcxt = (*m).pcxt;
        sift_par_barrier_leave(m);
        st_try!(sift_r3_host_par_wait_workers_finish(pcxt.cast(), err));
        set_err(
            err,
            SiftStatus::ErrInvalidParam,
            "a participant of a parallel build stopped without an error",
            None,
            Some("More details may be available in the server log; run the statement again."),
        )
    }
}
pub(crate) unsafe fn sift_rs_r3_par_barrier_await(
    m: *mut CParMember,
    nparticipants: i32,
    wait_event: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let b = (*m).b;
        let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
        sift_r3_host_par_barrier_ptrs(b.cast(), &mut joined_ptr, &mut aborted_ptr);
        sift_progress_wait(wait_event);
        sift_r3_host_par_cv_prepare(b.cast());
        let mut st = SiftStatus::Ok;
        while (*joined_ptr).load(Ordering::Acquire) < nparticipants as u32
            && (*aborted_ptr).load(Ordering::Acquire) == 0
        {
            st = sift_r3_host_par_cv_sleep(b.cast(), wait_event, err);
            if st != SiftStatus::Ok {
                break;
            }
        }
        sift_r3_host_par_cv_cancel();
        sift_progress_wait(0);
        if st != SiftStatus::Ok {
            return st;
        }
        if is_aborted(&*(m)) {
            return raise_abort(m, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_par_barrier_arrive(
    m: *mut CParMember,
    wait_event: u32,
    out_ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !is_aborted(&*(m)) {
            sift_progress_wait(wait_event);
            let st = sift_r3_host_par_barrier_arrive_wait((*m).b.cast(), wait_event, err);
            sift_progress_wait(0);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        *out_ok = !is_aborted(&*(m));
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_rs_r3_par_barrier_lead(
    m: *mut CParMember,
    wait_event: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ok = false;
        st_try!(sift_rs_r3_par_barrier_arrive(m, wait_event, &mut ok, err));
        if !ok {
            return raise_abort(m, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_par_launch(
    ldr: *mut sift_abi::HostParallelLeader,
    what: *const c_char,
    index: *mut HostRel,
    nworkers: i32,
    phase: *mut CParMember,
    out_attached: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut attached = false;
        let st =
            sift_r3_host_par_launch_core(ldr, what, index.cast(), nworkers, &mut attached, err);
        if !attached {
            if !phase.is_null() {
                sift_par_barrier_leave(phase);
            }
            sift_par_end(ldr);
        }
        *out_attached = attached;
        st
    }
}
