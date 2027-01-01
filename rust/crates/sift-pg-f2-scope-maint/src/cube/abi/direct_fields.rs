use super::{SIFT_L2_REL_OFF, SiftPairIterC, SiftPairRunC, SiftScopeL2RootC, SiftScopePoolC, SiftScopeSortC};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
#[inline]
pub(crate) unsafe fn sift_f2a_rjob_free(job: *mut crate::cube::abi::RustRefreshJob) {
    unsafe { crate::f2::cube::pfree(job) };
}
#[inline]
pub(crate) unsafe fn sift_f2a_scpool_len(p: *const SiftScopePoolC) -> u64 {
    unsafe { (&*p).len }
}
#[inline]
pub(crate) fn sift_f2a_scpool_set_limit(p: &mut SiftScopePoolC, limit: u64) {
    p.limit = limit;
}
#[inline]
pub(crate) unsafe fn sift_f2a_scsort_len(s: *const SiftScopeSortC) -> u64 {
    unsafe { (&*s).n as u64 }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scsort_cap(s: *const SiftScopeSortC) -> u64 {
    unsafe { (&*s).cap as u64 }
}
#[inline]
pub(crate) fn sift_f2a_refresh_mpost_hit_cb() -> *const c_void {
    (crate::f2::cube::refresh::sift_rs_f2a_refresh_mpost_hit as *const u8).cast()
}
#[inline]
pub(crate) fn sift_f2a_l2_month_dir_off(r: &SiftScopeL2RootC) -> u64 {
    let rr = r;
    if (rr.flags & SIFT_L2_REL_OFF) != 0 {
        let base = ((rr.reserved1[1] >> 32) << 32) | u64::from(rr.all_cube_off);
        base + u64::from(rr.month_dir_off)
    } else {
        u64::from(rr.month_dir_off)
    }
}
#[inline]
pub(crate) fn sift_f2a_ring_offset(r: &SiftScopeL2RootC) -> u64 {
    let rr = r;
    (u64::from(rr.reserved0) << 32) | u64::from(rr.topk_off)
}
#[repr(C)]
struct F2aIterBox {
    base: SiftPairIterC,
    rs_state: *mut c_void,
    owner: *mut sift_abi::handles::SiftRsOwned,
}
#[inline]
unsafe fn iter_box_next(
    arg: *mut F2aIterBox,
    f: unsafe extern "C" fn(*mut c_void, *mut SiftPairRunC, *mut bool, *mut SiftErrBuf) -> SiftStatus,
) -> Option<SiftPairRunC> {
    let state = unsafe { (&*arg).rs_state };
    let mut run = SiftPairRunC::default();
    let mut has = false;
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| f(state, &mut run, &mut has, eb));
    }
    has.then_some(run)
}
#[inline]
unsafe fn iter_box_close(arg: *mut F2aIterBox, phase: u32) {
    let b = arg;
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_pck2(phase);
        let b_ref = &mut *b;
        if !b_ref.owner.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(b_ref.owner);
            b_ref.owner = ptr::null_mut();
        }
        crate::f2::cube::pfree(b);
    }
}
unsafe extern "C" fn pck2_it_next(arg: *mut c_void, out: *mut SiftPairRunC) -> bool {
    unsafe {
        if let Some(run) = iter_box_next(arg.cast(), crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_iter_next) {
            *out = run;
            true
        } else {
            false
        }
    }
}
unsafe extern "C" fn pck2_it_close(arg: *mut c_void) {
    unsafe { iter_box_close(arg.cast(), 7) }
}
unsafe extern "C" fn spm_it_next(arg: *mut c_void, out: *mut SiftPairRunC) -> bool {
    unsafe {
        if let Some(run) = iter_box_next(arg.cast(), crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_spm_iter_next) {
            *out = run;
            true
        } else {
            false
        }
    }
}
unsafe extern "C" fn spm_it_close(arg: *mut c_void) {
    unsafe { iter_box_close(arg.cast(), 10) }
}
unsafe extern "C" fn route_it_next(arg: *mut c_void, out: *mut SiftPairRunC) -> bool {
    unsafe {
        if let Some(run) = iter_box_next(arg.cast(), crate::f2::cube::pair_ckpt::view::sift_rs_f2a_route_iter_next) {
            *out = run;
            true
        } else {
            false
        }
    }
}
unsafe extern "C" fn route_it_close(arg: *mut c_void) {
    unsafe { iter_box_close(arg.cast(), 10) }
}
unsafe fn iter_box_alloc<T>(
    state: T,
    next_fn: unsafe extern "C" fn(*mut c_void, *mut SiftPairRunC) -> bool,
    close_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut SiftPairIterC, sift_host::SiftError> {
    unsafe {
        let (raw, owner) = sift_pg_base::pg::mcxt::pg_own_box(ptr::null_mut(), state)?;
        let p = crate::f2::cube::palloc(core::mem::size_of::<F2aIterBox>(), true);
        if p.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(owner);
            return Err(crate::err_of(SiftStatus::ErrOom, "palloc failed"));
        }
        let b = p.cast::<F2aIterBox>();
        {
            let b_ref = &mut *b;
            b_ref.base.next = (next_fn as *const u8).cast();
            b_ref.base.close = (close_fn as *const u8).cast();
            b_ref.base.arg = b.cast();
            b_ref.rs_state = raw.cast();
            b_ref.owner = owner;
            Ok(ptr::addr_of_mut!(b_ref.base))
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_pck2_make_iter<T>(
    state: T,
    out: *mut *mut SiftPairIterC,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = iter_box_alloc(state, pck2_it_next, pck2_it_close)? };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_f2a_pck2_make_spm_iter<T>(
    state: T,
    out: *mut *mut SiftPairIterC,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = iter_box_alloc(state, spm_it_next, spm_it_close)? };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_f2a_pck2_make_ent_route_iter<T>(
    state: T,
    out: *mut *mut SiftPairIterC,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = iter_box_alloc(state, route_it_next, route_it_close)? };
    Ok(())
}
