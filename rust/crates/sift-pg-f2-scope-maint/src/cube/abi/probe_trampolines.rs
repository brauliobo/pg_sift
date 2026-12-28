use super::{
    SiftRouteViewC, SiftScopeMemberSpanC, SiftScopePairMapC, SiftScopeWriteC, sift_f2a_phase_visit,
};
use crate::f2::cube::abi::pg::cube;
use crate::f2::cube::route_api::{rs_out, rs_void};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a_ptr2: *mut u8 = core::ptr::null_mut();
    let st = unsafe {
        cube::sift_pg_cube_palloc0(
            vt.cast_mut().cast(),
            rs_state,
            (&raw mut a_ptr2).cast(),
            npairs,
            nmembers,
            nkeys,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = a_ptr2.cast() };
    }
    st
}
#[inline]
unsafe fn box_state(arg: *mut c_void) -> *mut c_void {
    unsafe { *arg.cast::<*mut c_void>() }
}
unsafe extern "C" fn pck2_pr_lb(arg: *mut c_void, member: i64) -> u32 {
    unsafe {
        let st = box_state(arg);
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
    unsafe {
        let st = box_state(arg);
        rs_out(SiftScopeMemberSpanC::default(), |o, eb| {
            crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_member_at(
                st.cast(),
                pos,
                o,
                eb,
            )
        })
    }
}
unsafe extern "C" fn pck2_pr_ord(arg: *mut c_void, pos: u64) -> u32 {
    unsafe {
        let st = box_state(arg);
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
    unsafe {
        let st = box_state(arg);
        crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_key_at(st.cast(), pos)
    }
}
unsafe extern "C" fn pck2_pr_close(arg: *mut c_void) {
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
    unsafe {
        let st = box_state(arg);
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
    let st = unsafe { box_state(arg) };
    crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_ordinal_at(st, pos)
}
unsafe extern "C" fn cow_pr_key(arg: *mut c_void, pos: u32) -> i64 {
    unsafe {
        let st = box_state(arg);
        crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_key_at(st.cast(), pos)
    }
}
unsafe extern "C" fn cow_pr_range(arg: *mut c_void, lo: i64, hi: i64) -> bool {
    unsafe {
        let st = box_state(arg);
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
    unsafe {
        let st = box_state(arg);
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
    unsafe {
        let st = box_state(arg);
        rs_void(|eb| {
            crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_cow_write_pck2(st.cast(), out, eb)
        });
    }
}
unsafe extern "C" fn cow_pr_mat(arg: *mut c_void) -> *mut SiftScopePairMapC {
    unsafe {
        let st = box_state(arg);
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_cow_materialize(st.cast(), o, eb)
        })
    }
}
unsafe extern "C" fn cow_pr_close(arg: *mut c_void) {
    unsafe {
        let st = box_state(arg);
        crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_close(st.cast());
        crate::f2::cube::pfree(arg);
    }
}
unsafe extern "C" fn route_pr_mem(arg: *mut c_void, pos: u32) -> SiftScopeMemberSpanC {
    unsafe {
        let st = box_state(arg);
        rs_out(SiftScopeMemberSpanC::default(), |o, eb| {
            crate::f2::cube::route::ops::sift_rs_f2a_route_member(st.cast(), pos, &mut *o, eb)
        })
    }
}
unsafe extern "C" fn route_pr_ord(arg: *mut c_void, pos: u64) -> u32 {
    unsafe {
        let st = box_state(arg);
        rs_out(0u32, |o, eb| {
            crate::f2::cube::route::ops::sift_rs_f2a_route_ordinal(st.cast(), pos, o, eb)
        })
    }
}
unsafe extern "C" fn route_pr_key(arg: *mut c_void, pos: u32) -> i64 {
    unsafe {
        let st = box_state(arg);
        rs_out(0i64, |o, eb| {
            crate::f2::cube::route::ops::sift_rs_f2a_route_key(st.cast(), pos, o, eb)
        })
    }
}
unsafe extern "C" fn route_pr_close(arg: *mut c_void) {
    unsafe {
        sift_f2a_phase_visit(168);
        let st = box_state(arg);
        crate::f2::cube::pfree(st);
        crate::f2::cube::pfree(arg);
    }
}
struct IndexedProbeVtArgs {
    lower_bound: *const c_void,
    member_at: *const c_void,
    ordinal_at: *const c_void,
    key_at: *const c_void,
    close: *const c_void,
    nsingle: u32,
    repeat: bool,
    has_multi: bool,
    first_multi: i64,
}
fn indexed_probe_vt(
    IndexedProbeVtArgs {
        lower_bound,
        member_at,
        ordinal_at,
        key_at,
        close,
        nsingle,
        repeat,
        has_multi,
        first_multi,
    }: IndexedProbeVtArgs,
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
pub(crate) struct SiftF2aPck2InitProbeArgs<'a0> {
    pub(crate) state: *mut c_void,
    pub(crate) nmembers: u32,
    pub(crate) nkeys: u32,
    pub(crate) npairs: u64,
    pub(crate) nsingle: u32,
    pub(crate) repeat: bool,
    pub(crate) has_multi: bool,
    pub(crate) first_multi: i64,
    pub(crate) out: *mut *mut SiftScopePairMapC,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_f2a_pck2_init_probe(
    SiftF2aPck2InitProbeArgs {
        state,
        nmembers,
        nkeys,
        npairs,
        nsingle,
        repeat,
        has_multi,
        first_multi,
        out,
        err,
    }: SiftF2aPck2InitProbeArgs<'_>,
) -> SiftStatus {
    let vt = indexed_probe_vt(IndexedProbeVtArgs {
        lower_bound: pck2_pr_lb as *const c_void,
        member_at: pck2_pr_mem as *const c_void,
        ordinal_at: pck2_pr_ord as *const c_void,
        key_at: pck2_pr_key as *const c_void,
        close: pck2_pr_close as *const c_void,
        nsingle,
        repeat,
        has_multi,
        first_multi,
    });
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let vt = F2aProbeVtableC {
        lookup_member: (cow_pr_lookup as *const u8).cast(),
        ordinal_at: (cow_pr_ord as *const u8).cast(),
        key_at: (cow_pr_key as *const u8).cast(),
        range_hits: (cow_pr_range as *const u8).cast(),
        scan_range: (cow_pr_scan as *const u8).cast(),
        write_pck2: (cow_pr_write as *const u8).cast(),
        materialize: (cow_pr_mat as *const u8).cast(),
        close: (cow_pr_close as *const u8).cast(),
        repeat,
        lazy_keys: true,
        ..F2aProbeVtableC::default()
    };
    unsafe { sift_f2a_probe_box_new(&vt, state, nmembers, nkeys, npairs, out, err) }
}
pub(crate) struct SiftF2aRouteInitProbeArgs<'a0, 'a1> {
    pub(crate) v: &'a0 SiftRouteViewC,
    pub(crate) npairs: u64,
    pub(crate) nsingle: u32,
    pub(crate) repeat: bool,
    pub(crate) has_multi: bool,
    pub(crate) first_multi: i64,
    pub(crate) out: *mut *mut SiftScopePairMapC,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_f2a_route_init_probe(
    SiftF2aRouteInitProbeArgs {
        v,
        npairs,
        nsingle,
        repeat,
        has_multi,
        first_multi,
        out,
        err,
    }: SiftF2aRouteInitProbeArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let view = crate::f2::cube::palloc(core::mem::size_of::<SiftRouteViewC>(), false);
        if view.is_null() {
            return crate::f2::cube::set_err(err, SiftStatus::ErrOom, "palloc failed");
        }
        let (nmembers, nkeys) = {
            ptr::copy_nonoverlapping(v, view.cast::<SiftRouteViewC>(), 1);
            ((*v).h.nentities, (*v).h.nhome_keys)
        };
        let vt = indexed_probe_vt(IndexedProbeVtArgs {
            lower_bound: ptr::null(),
            member_at: route_pr_mem as *const c_void,
            ordinal_at: route_pr_ord as *const c_void,
            key_at: route_pr_key as *const c_void,
            close: route_pr_close as *const c_void,
            nsingle,
            repeat,
            has_multi,
            first_multi,
        });
        sift_f2a_probe_box_new(&vt, view.cast(), nmembers, nkeys, npairs, out, err)
    }
}
