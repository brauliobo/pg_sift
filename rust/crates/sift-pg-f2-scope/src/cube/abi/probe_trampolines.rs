//! Rust-side `SiftScopePairProbe` vtable trampolines for `pck2`, `cow`, and `route`.
//!
//! Each trampoline receives `arg = *mut F2aProbeBox` whose first field at offset 0
//! is `rs_state: *mut c_void` (independent of `#ifdef SIFT_TESTING` fields in
//! `SiftScopePairProbe`), eliminating 16 `#[no_mangle]` micro-FFI exports and
//! ~190 lines of C trampolines.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    SiftRouteViewC, SiftScopeMemberSpanC, SiftScopePairMapC, SiftScopeWriteC, sift_f2a_phase_visit,
};
use crate::f2::cube::route_api::{rs_out, rs_void};

/// C-ABI vtable descriptor passed to `sift_f2a_probe_box_new` in `host_pg/f2_cube_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2aProbeVtableC {
    pub lower_bound: *const c_void,
    pub member_at: *const c_void,
    pub key_at: *const c_void,
    pub ordinal_at: *const c_void,
    pub close: *const c_void,
    pub lookup_member: *const c_void,
    pub range_hits: *const c_void,
    pub write_pck2: *const c_void,
    pub materialize: *const c_void,
    pub scan_range: *const c_void,
    pub nsingle: u32,
    pub repeat: bool,
    pub has_multi: bool,
    pub lazy_keys: bool,
    pub first_multi: i64,
}

impl Default for F2aProbeVtableC {
    fn default() -> Self {
        Self {
            lower_bound: ptr::null(),
            member_at: ptr::null(),
            key_at: ptr::null(),
            ordinal_at: ptr::null(),
            close: ptr::null(),
            lookup_member: ptr::null(),
            range_hits: ptr::null(),
            write_pck2: ptr::null(),
            materialize: ptr::null(),
            scan_range: ptr::null(),
            nsingle: 0,
            repeat: false,
            has_multi: false,
            lazy_keys: false,
            first_multi: 0,
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_probe_box_new(
    vt: *const F2aProbeVtableC,
    rs_state: *mut c_void,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = super::SiftF2aPgArgs::new(&[nmembers, nkeys], &[vt.cast_mut().cast(), rs_state])
        .unsigned(&[npairs]);
    // SAFETY: `SIFT_HOST_TRY`-guarded op 6 constructs `F2aProbeBox`.
    let st = unsafe { super::f2a_op(6, &mut a, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is valid.
        unsafe { *out = a.p[2].cast() };
    }
    st
}

#[inline]
unsafe fn box_state(arg: *mut c_void) -> *mut c_void {
    // SAFETY: `F2aProbeBox` stores `rs_state` at offset 0.
    unsafe { *arg.cast::<*mut c_void>() }
}

unsafe extern "C" fn pck2_pr_lb(arg: *mut c_void, member: i64) -> u32 {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_lower_bound(
                st.cast(),
                member,
                o,
                eb,
            )
        })
    }
}

unsafe extern "C" fn pck2_pr_mem(arg: *mut c_void, pos: u32) -> SiftScopeMemberSpanC {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(
            MaybeUninit::<SiftScopeMemberSpanC>::zeroed().assume_init(),
            |o, eb| {
                crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_member_at(
                    st.cast(),
                    pos,
                    o,
                    eb,
                )
            },
        )
    }
}

unsafe extern "C" fn pck2_pr_ord(arg: *mut c_void, pos: u64) -> u32 {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_ordinal_at(
                st.cast(),
                pos,
                o,
                eb,
            )
        })
    }
}

unsafe extern "C" fn pck2_pr_key(arg: *mut c_void, pos: u32) -> i64 {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates directly to `sift_rs_f2a_pck2_probe_key_at`.
    unsafe { crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_key_at(st.cast(), pos) }
}

unsafe extern "C" fn pck2_pr_close(arg: *mut c_void) {
    // SAFETY: closes Rust state and frees PG-allocated `F2aProbeBox`.
    unsafe {
        let st = box_state(arg);
        crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_close(st.cast());
        crate::f2::cube::pfree(arg);
    }
}

unsafe extern "C" fn cow_pr_lookup(
    arg: *mut c_void,
    member: i64,
    first: *mut u64,
    end: *mut u64,
) -> bool {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |f, eb| {
            crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_lookup_member(
                st.cast(),
                member,
                first,
                end,
                f,
                eb,
            )
        })
    }
}

unsafe extern "C" fn cow_pr_ord(arg: *mut c_void, pos: u64) -> u32 {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_ordinal_at(st, pos)
}

unsafe extern "C" fn cow_pr_key(arg: *mut c_void, pos: u32) -> i64 {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates directly to `sift_rs_f2a_cow_key_at`.
    unsafe { crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_key_at(st.cast(), pos) }
}

unsafe extern "C" fn cow_pr_range(arg: *mut c_void, lo: i64, hi: i64) -> bool {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |h, eb| {
            crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_range_hits(st.cast(), lo, hi, h, eb)
        })
    }
}

unsafe extern "C" fn cow_pr_scan(
    arg: *mut c_void,
    lo: i64,
    hi: i64,
    cb: *const c_void,
    ctx: *mut c_void,
) {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_scan_range(
                st.cast(),
                lo,
                hi,
                cb,
                ctx,
                eb,
            )
        });
    }
}

unsafe extern "C" fn cow_pr_write(arg: *mut c_void, out: *mut SiftScopeWriteC) {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_cow_write_pck2(
                st.cast(),
                out.cast(),
                eb,
            )
        });
    }
}

unsafe extern "C" fn cow_pr_mat(arg: *mut c_void) -> *mut SiftScopePairMapC {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_cow_materialize(st, o, eb)
        })
    }
}

unsafe extern "C" fn cow_pr_close(arg: *mut c_void) {
    // SAFETY: closes Rust state and frees PG-allocated `F2aProbeBox`.
    unsafe {
        let st = box_state(arg);
        crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_close(st.cast());
        crate::f2::cube::pfree(arg);
    }
}

unsafe extern "C" fn route_pr_mem(arg: *mut c_void, pos: u32) -> SiftScopeMemberSpanC {
    // SAFETY: `arg` points to a valid `F2aProbeBox` whose `rs_state` is `*mut SiftRouteViewC`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(
            MaybeUninit::<SiftScopeMemberSpanC>::zeroed().assume_init(),
            |o, eb| crate::f2::cube::route::ops::sift_rs_f2a_route_member(st.cast(), pos, o, eb),
        )
    }
}

unsafe extern "C" fn route_pr_ord(arg: *mut c_void, pos: u64) -> u32 {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2::cube::route::ops::sift_rs_f2a_route_ordinal(st.cast(), pos, o, eb)
        })
    }
}

unsafe extern "C" fn route_pr_key(arg: *mut c_void, pos: u32) -> i64 {
    // SAFETY: `arg` points to a valid `F2aProbeBox`.
    let st = unsafe { box_state(arg) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0i64, |o, eb| {
            crate::f2::cube::route::ops::sift_rs_f2a_route_key(st.cast(), pos, o, eb)
        })
    }
}

unsafe extern "C" fn route_pr_close(arg: *mut c_void) {
    // SAFETY: records `route_close_visits` (id 168), frees `SiftRouteViewC` and `F2aProbeBox`.
    unsafe {
        sift_f2a_phase_visit(168);
        let st = box_state(arg);
        crate::f2::cube::pfree(st);
        crate::f2::cube::pfree(arg);
    }
}

#[allow(clippy::too_many_arguments)]
fn indexed_probe_vt(
    lower_bound: *const c_void,
    member_at: *const c_void,
    ordinal_at: *const c_void,
    key_at: *const c_void,
    close: *const c_void,
    nsingle: u32,
    repeat: bool,
    has_multi: bool,
    first_multi: i64,
) -> F2aProbeVtableC {
    F2aProbeVtableC {
        lower_bound,
        member_at,
        ordinal_at,
        key_at,
        close,
        nsingle,
        repeat,
        has_multi,
        first_multi,
        ..F2aProbeVtableC::default()
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2a_pck2_init_probe(
    state: *mut c_void,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
    nsingle: u32,
    repeat: bool,
    has_multi: bool,
    first_multi: i64,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let vt = indexed_probe_vt(
        pck2_pr_lb as *const c_void,
        pck2_pr_mem as *const c_void,
        pck2_pr_ord as *const c_void,
        pck2_pr_key as *const c_void,
        pck2_pr_close as *const c_void,
        nsingle,
        repeat,
        has_multi,
        first_multi,
    );
    // SAFETY: delegates allocation of `F2aProbeBox` + `SiftScopePairMap` to C.
    unsafe { sift_f2a_probe_box_new(&vt, state, nmembers, nkeys, npairs, out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_cow_init_probe(
    state: *mut c_void,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
    repeat: bool,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let vt = F2aProbeVtableC {
        lookup_member: cow_pr_lookup as *const c_void,
        ordinal_at: cow_pr_ord as *const c_void,
        key_at: cow_pr_key as *const c_void,
        range_hits: cow_pr_range as *const c_void,
        scan_range: cow_pr_scan as *const c_void,
        write_pck2: cow_pr_write as *const c_void,
        materialize: cow_pr_mat as *const c_void,
        close: cow_pr_close as *const c_void,
        repeat,
        lazy_keys: true,
        ..F2aProbeVtableC::default()
    };
    // SAFETY: delegates allocation of `F2aProbeBox` + `SiftScopePairMap` to C.
    unsafe { sift_f2a_probe_box_new(&vt, state, nmembers, nkeys, npairs, out, err) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2a_route_init_probe(
    v: *const SiftRouteViewC,
    npairs: u64,
    nsingle: u32,
    repeat: bool,
    has_multi: bool,
    first_multi: i64,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates a PG-owned copy of `SiftRouteViewC`.
    let view = unsafe { crate::f2::cube::palloc(core::mem::size_of::<SiftRouteViewC>(), false) };
    if view.is_null() {
        return crate::f2::cube::set_err(err, SiftStatus::ErrOom, "palloc failed");
    }
    // SAFETY: `v` and `view` are valid non-overlapping `SiftRouteViewC` pointers.
    let (nmembers, nkeys) = unsafe {
        ptr::copy_nonoverlapping(v, view.cast::<SiftRouteViewC>(), 1);
        ((*v).h.nentities, (*v).h.nhome_keys)
    };
    let vt = indexed_probe_vt(
        ptr::null(),
        route_pr_mem as *const c_void,
        route_pr_ord as *const c_void,
        route_pr_key as *const c_void,
        route_pr_close as *const c_void,
        nsingle,
        repeat,
        has_multi,
        first_multi,
    );
    // SAFETY: delegates allocation of `F2aProbeBox` + `SiftScopePairMap` to C.
    unsafe { sift_f2a_probe_box_new(&vt, view.cast(), nmembers, nkeys, npairs, out, err) }
}
