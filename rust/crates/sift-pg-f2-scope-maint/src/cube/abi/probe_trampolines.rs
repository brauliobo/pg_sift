use super::{SiftRouteViewC, SiftScopeMemberSpanC, SiftScopePairMapC, sift_f2a_phase_visit};
use crate::cube::out::ScopeOut;
use crate::cube::route_api::rs_ret;
use crate::f2::cube::abi::pg::SiftScopePairProbeC;
use crate::f2::cube::route_api::rs_out;
use core::ptr::{self, NonNull};
use sift_abi::SiftStatus;

#[repr(C)]
struct F2aProbeBox {
    rs_state: *mut u8,
    probe: SiftScopePairProbeC,
}

fn empty_probe() -> SiftScopePairProbeC {
    SiftScopePairProbeC {
        arg: ptr::null_mut(),
        #[cfg(feature = "testing")]
        lookups: core::cell::Cell::new(0),
        #[cfg(feature = "testing")]
        quiet: false,
        lower_bound: None,
        member_at: None,
        key_at: None,
        ordinal_at: None,
        close: None,
        lookup_member: None,
        range_hits: None,
        write_pck2: None,
        materialize: None,
        scan_range: None,
        nsingle: 0,
        repeat: false,
        has_multi: false,
        lazy_keys: false,
        first_multi: 0,
    }
}

#[inline]
fn sift_f2a_probe_box_new<T>(
    mut probe: SiftScopePairProbeC,
    rs_state: NonNull<T>,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
) -> Result<NonNull<SiftScopePairMapC>, sift_host::SiftError> {
    // SAFETY: `palloc0` allocates zeroed memory in the current PG memory context under `guard`.
    let pm = sift_pg_base::pg::guard(|| unsafe {
        let b = sift_pg_sys::pg::palloc0(size_of::<F2aProbeBox>()).cast::<F2aProbeBox>();
        let pm = sift_pg_sys::pg::palloc0(size_of::<SiftScopePairMapC>()).cast::<SiftScopePairMapC>();
        probe.arg = b.cast();
        (*b).rs_state = rs_state.as_ptr().cast();
        (*b).probe = probe;
        (*pm).nmembers = nmembers;
        (*pm).nkeys = nkeys;
        (*pm).npairs = npairs;
        (*pm).probe = (&raw mut (*b).probe).cast();
        pm
    })?;
    NonNull::new(pm).ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, "scope probe missing pair map"))
}
#[inline]
unsafe fn box_state(arg: *mut u8) -> *mut u8 {
    // SAFETY: `arg` points to `F2aProbeBox` whose first field is `rs_state`.
    unsafe { *arg.cast::<*mut u8>() }
}
fn pck2_out<T: Default + Copy>(f: impl FnOnce(&mut T) -> Result<(), sift_host::SiftError>) -> T {
    rs_out(T::default(), f)
}
unsafe extern "C" fn pck2_pr_lb(arg: *mut u8, member: i64) -> u32 {
    unsafe {
        let st = box_state(arg).cast();
        pck2_out(|o| crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_lower_bound(&mut *st, member, &mut *o))
    }
}
unsafe extern "C" fn pck2_pr_mem(arg: *mut u8, pos: u32) -> SiftScopeMemberSpanC {
    unsafe {
        let st = box_state(arg).cast();
        pck2_out(|o| crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_member_at(&mut *st, pos, &mut *o))
    }
}
unsafe extern "C" fn pck2_pr_ord(arg: *mut u8, pos: u64) -> u32 {
    unsafe {
        let st = box_state(arg).cast();
        pck2_out(|o| crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_ordinal_at(&mut *st, pos, &mut *o))
    }
}
unsafe extern "C" fn pck2_pr_key(arg: *mut u8, pos: u32) -> i64 {
    unsafe { crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_key_at(&mut *box_state(arg).cast(), pos) }
}
unsafe extern "C" fn pck2_pr_close(arg: *mut u8) {
    unsafe {
        let st = box_state(arg);
        crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_probe_close(NonNull::from(&mut *st.cast()));
        crate::f2::cube::pfree(arg);
    }
}
unsafe extern "C" fn cow_pr_lookup(arg: *mut u8, member: i64, first: *mut u64, end: *mut u64) -> bool {
    unsafe {
        let st = box_state(arg);
        rs_out(false, |f| {
            crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_lookup_member(
                &mut *st.cast(),
                member,
                &mut *first,
                &mut *end,
                &mut *f,
            )
        })
    }
}
unsafe extern "C" fn cow_pr_ord(_: *mut u8, pos: u64) -> u32 {
    pos as u32
}
unsafe extern "C" fn cow_pr_key(arg: *mut u8, pos: u32) -> i64 {
    unsafe { crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_key_at(&mut *box_state(arg).cast(), pos) }
}
#[inline]
pub(crate) fn infallible_ordinal(addr: usize) -> bool {
    addr == cow_pr_ord as *const () as usize
}
pub(crate) fn infallible_key(addr: usize) -> bool {
    addr == cow_pr_key as *const () as usize || addr == pck2_pr_key as *const () as usize
}
unsafe extern "C" fn cow_pr_range(arg: *mut u8, lo: i64, hi: i64) -> bool {
    unsafe {
        let st = box_state(arg);
        rs_out(false, |h| crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_range_hits(&mut *st.cast(), lo, hi, &mut *h))
    }
}
unsafe fn cow_pr_scan(
    arg: *mut u8,
    lo: i64,
    hi: i64,
    on_pair: super::PairVisitor<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_scan_range(&mut *box_state(arg).cast(), lo, hi, on_pair) }
}
unsafe fn cow_pr_write(arg: *mut u8, out: &mut dyn ScopeOut) -> Result<(), sift_host::SiftError> {
    unsafe { crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_cow_write_pck2(&mut *box_state(arg).cast(), out) }
}
unsafe extern "C" fn cow_pr_mat(arg: *mut u8) -> *mut SiftScopePairMapC {
    unsafe {
        rs_ret(|| crate::cube::pair_ckpt_cow::write::sift_rs_f2a_cow_materialize(&mut *box_state(arg).cast()))
            .map_or(ptr::null_mut(), NonNull::as_ptr)
    }
}
unsafe extern "C" fn cow_pr_close(arg: *mut u8) {
    unsafe {
        crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_cow_close(NonNull::from(&mut *box_state(arg).cast()));
        crate::f2::cube::pfree(arg);
    }
}
unsafe extern "C" fn route_pr_mem(arg: *mut u8, pos: u32) -> SiftScopeMemberSpanC {
    unsafe {
        let st = box_state(arg);
        rs_out(SiftScopeMemberSpanC::default(), |o| {
            crate::f2::cube::route::route_member_inner(&*st.cast(), pos, &mut *o)
        })
    }
}
unsafe extern "C" fn route_pr_ord(arg: *mut u8, pos: u64) -> u32 {
    unsafe {
        let st = box_state(arg);
        rs_out(0u32, |o| {
            *o = crate::cube::route::ops::route_ordinal(&*st.cast(), pos)?;
            Ok(())
        })
    }
}
unsafe extern "C" fn route_pr_key(arg: *mut u8, pos: u32) -> i64 {
    unsafe {
        let st = box_state(arg);
        rs_out(0i64, |o| {
            *o = crate::cube::route::ops::route_key(&*st.cast(), pos)?;
            Ok(())
        })
    }
}
unsafe extern "C" fn route_pr_close(arg: *mut u8) {
    unsafe {
        sift_f2a_phase_visit(168);
        crate::f2::cube::pfree(box_state(arg));
        crate::f2::cube::pfree(arg);
    }
}
#[inline]
pub(crate) fn sift_f2a_pck2_init_probe(
    state: NonNull<crate::cube::pair_ckpt::view::Pck2ProbeState<'_>>,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
    nsingle: u32,
    repeat: bool,
    has_multi: bool,
    first_multi: i64,
) -> Result<NonNull<SiftScopePairMapC>, sift_host::SiftError> {
    let probe = SiftScopePairProbeC {
        lower_bound: Some(pck2_pr_lb),
        member_at: Some(pck2_pr_mem),
        ordinal_at: Some(pck2_pr_ord),
        key_at: Some(pck2_pr_key),
        close: Some(pck2_pr_close),
        nsingle,
        repeat,
        has_multi,
        first_multi,
        ..empty_probe()
    };
    sift_f2a_probe_box_new(probe, state, nmembers, nkeys, npairs)
}
#[inline]
pub(crate) fn sift_f2a_cow_init_probe(
    state: NonNull<crate::cube::pair_ckpt_cow::CowOverlayState>,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
    repeat: bool,
) -> Result<NonNull<SiftScopePairMapC>, sift_host::SiftError> {
    let probe = SiftScopePairProbeC {
        lookup_member: Some(cow_pr_lookup),
        ordinal_at: Some(cow_pr_ord),
        key_at: Some(cow_pr_key),
        range_hits: Some(cow_pr_range),
        scan_range: Some(cow_pr_scan),
        write_pck2: Some(cow_pr_write),
        materialize: Some(cow_pr_mat),
        close: Some(cow_pr_close),
        repeat,
        lazy_keys: true,
        ..empty_probe()
    };
    sift_f2a_probe_box_new(probe, state, nmembers, nkeys, npairs)
}
#[inline]
pub(crate) fn sift_f2a_route_init_probe(
    v: &SiftRouteViewC<'_>,
    npairs: u64,
    nsingle: u32,
    repeat: bool,
    has_multi: bool,
    first_multi: i64,
) -> Result<NonNull<SiftScopePairMapC>, sift_host::SiftError> {
    unsafe {
        let view = crate::f2::cube::palloc(size_of::<SiftRouteViewC<'_>>(), false);
        if view.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "palloc failed"));
        }
        sift_pg_base::guard::copy_opt(v, view.cast::<SiftRouteViewC<'_>>(), 1);
        let probe = SiftScopePairProbeC {
            member_at: Some(route_pr_mem),
            ordinal_at: Some(route_pr_ord),
            key_at: Some(route_pr_key),
            close: Some(route_pr_close),
            nsingle,
            repeat,
            has_multi,
            first_multi,
            ..empty_probe()
        };
        sift_f2a_probe_box_new(
            probe,
            NonNull::from(&mut *view.cast::<SiftRouteViewC<'_>>()),
            v.h.nentities,
            v.h.nhome_keys,
            npairs,
        )
    }
}
