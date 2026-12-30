use super::progress_ops::sift_progress_wait;
pub(crate) use crate::crt::host::worker_par::{
    sift_par_end, sift_r3_host_par_barrier_arrive_wait, sift_r3_host_par_barrier_attach,
    sift_r3_host_par_barrier_detach, sift_r3_host_par_barrier_ptrs, sift_r3_host_par_cv_broadcast,
    sift_r3_host_par_cv_cancel, sift_r3_host_par_cv_prepare, sift_r3_host_par_cv_sleep,
    sift_r3_host_par_launch_core, sift_r3_host_par_leader_participation,
    sift_r3_host_par_register_exit, sift_r3_host_par_wait_workers_finish,
};
use crate::crt::host::{ERRCODE_INVALID_PARAM, pg_err};
use core::cell::RefCell;
use core::ffi::c_char;
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_host::SiftError;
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
                (&mut *m).next = st.members;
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
        (&*joined_ptr).fetch_add(1, Ordering::AcqRel);
        sift_r3_host_par_cv_broadcast(b.cast());
    }
}
#[inline]
fn is_aborted(m: &CParMember) -> bool {
    let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
    unsafe {
        sift_r3_host_par_barrier_ptrs(m.b.cast(), &mut joined_ptr, &mut aborted_ptr);
        (&*aborted_ptr).load(Ordering::Acquire) != 0
    }
}
pub unsafe extern "C" fn sift_par_barrier_finish(m: *mut CParMember) {
    unsafe {
        let member = &mut *m;
        PAR.with(|c| {
            let mut st = c.borrow_mut();
            let mut cur = &mut st.members;
            while !cur.is_null() {
                if *cur == m {
                    *cur = member.next;
                    break;
                }
                cur = &mut (&mut **cur).next;
            }
        });
        member.joined = false;
        sift_r3_host_par_barrier_detach(member.b.cast());
    }
}
pub unsafe extern "C" fn sift_par_barrier_leave(m: *mut CParMember) {
    unsafe {
        let (joined, b) = {
            let member = &*m;
            (member.joined, member.b)
        };
        if !joined {
            return;
        }
        let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
        sift_r3_host_par_cv_cancel();
        sift_r3_host_par_barrier_ptrs(b.cast(), &mut joined_ptr, &mut aborted_ptr);
        (&*aborted_ptr).swap(1, Ordering::AcqRel);
        sift_r3_host_par_cv_broadcast(b.cast());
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
unsafe fn raise_abort(m: *mut CParMember) -> Result<(), SiftError> {
    unsafe {
        let pcxt = (&*m).pcxt;
        sift_par_barrier_leave(m);
        sift_r3_host_par_wait_workers_finish(pcxt.cast())?;
        Err(pg_err(
            ERRCODE_INVALID_PARAM,
            "a participant of a parallel build stopped without an error",
            None,
            Some("More details may be available in the server log; run the statement again."),
        ))
    }
}
pub(crate) unsafe fn sift_rs_r3_par_barrier_await(
    m: *mut CParMember,
    nparticipants: i32,
    wait_event: u32,
) -> Result<(), SiftError> {
    unsafe {
        let b = (&*m).b;
        let (mut joined_ptr, mut aborted_ptr) = (core::ptr::null_mut(), core::ptr::null_mut());
        sift_r3_host_par_barrier_ptrs(b.cast(), &mut joined_ptr, &mut aborted_ptr);
        let (joined, aborted) = (&*joined_ptr, &*aborted_ptr);
        sift_progress_wait(wait_event);
        sift_r3_host_par_cv_prepare(b.cast());
        let mut res = Ok(());
        while joined.load(Ordering::Acquire) < nparticipants as u32
            && aborted.load(Ordering::Acquire) == 0
        {
            res = sift_r3_host_par_cv_sleep(b.cast(), wait_event);
            if res.is_err() {
                break;
            }
        }
        sift_r3_host_par_cv_cancel();
        sift_progress_wait(0);
        res?;
        if is_aborted(&*m) {
            return raise_abort(m);
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_r3_par_barrier_arrive(
    m: *mut CParMember,
    wait_event: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let member = &*m;
        if !is_aborted(member) {
            sift_progress_wait(wait_event);
            let res = sift_r3_host_par_barrier_arrive_wait(member.b.cast(), wait_event);
            sift_progress_wait(0);
            res?;
        }
        Ok(!is_aborted(member))
    }
}
pub(crate) unsafe fn sift_rs_r3_par_barrier_lead(
    m: *mut CParMember,
    wait_event: u32,
) -> Result<(), SiftError> {
    unsafe {
        if !sift_rs_r3_par_barrier_arrive(m, wait_event)? {
            return raise_abort(m);
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_r3_par_launch(
    ldr: *mut sift_abi::HostParallelLeader,
    what: *const c_char,
    index: *mut HostRel,
    nworkers: i32,
    phase: *mut CParMember,
) -> Result<bool, SiftError> {
    unsafe {
        let res = sift_r3_host_par_launch_core(ldr, what, index.cast(), nworkers);
        let attached = matches!(res, Ok(true));
        if !attached {
            if !phase.is_null() {
                sift_par_barrier_leave(phase);
            }
            sift_par_end(ldr);
        }
        res
    }
}
