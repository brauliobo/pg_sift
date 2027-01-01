#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::*;
use sift_pg_base::pg::mcxt::{pg_mcxt_delete, pg_mcxt_reset};
#[inline]
pub unsafe fn sift_f2a_call_keep_part(
    keep: SiftKeepPartFnC,
    arg: *mut c_void,
    part_gen: u64,
) -> Result<bool, sift_host::SiftError> {
    unsafe { Ok(sift_pg_base::pg::pg_try_call(|| keep(arg, part_gen))?) }
}
/// The probe of a map that reads its pairs through callbacks; None for a map held in memory.
pub(crate) fn probe_of(pm: &SiftScopePairMapC) -> Option<&SiftScopePairProbeC> {
    // SAFETY: a set probe is the probe record the map was made with, and it lives as long as the map.
    unsafe { pm.probe.cast::<SiftScopePairProbeC>().as_ref() }
}
#[inline]
pub unsafe fn sift_f2a_probe_member_at(
    pr: &SiftScopePairProbeC,
    pos: u32,
    out: &mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    if let Some(f) = pr.member_at {
        *out = unsafe { sift_pg_base::pg::pg_try_call(|| f(pr.arg, pos)) }?;
    }
    Ok(())
}
#[inline]
unsafe fn probe_dispatch_at<F: Copy, P: Copy, R>(
    pr: &SiftScopePairProbeC,
    getter: impl FnOnce(&SiftScopePairProbeC) -> Option<F>,
    try_fast: unsafe fn(F, *mut u8, P) -> Option<R>,
    call_slow: impl FnOnce(F, *mut u8, P) -> R,
    pos: P,
) -> Result<Option<R>, sift_host::SiftError> {
    if let Some(f) = getter(pr) {
        let v = if let Some(v) = unsafe { try_fast(f, pr.arg, pos) } {
            v
        } else {
            unsafe { sift_pg_base::pg::pg_try_call(|| call_slow(f, pr.arg, pos)) }?
        };
        return Ok(Some(v));
    }
    Ok(None)
}
#[inline]
pub unsafe fn sift_f2a_probe_ordinal_at(
    pr: &SiftScopePairProbeC,
    pos: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    use super::super::probe_trampolines::try_call_infallible_ordinal_at as fast;
    if let Some(value) = unsafe { probe_dispatch_at(pr, |p| p.ordinal_at, fast, |f, a, p| f(a, p), pos) }? {
        *out = value;
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_probe_key_at(
    pr: &SiftScopePairProbeC,
    pos: u32,
    out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    use super::super::probe_trampolines::try_call_infallible_key_at as fast;
    if let Some(value) = unsafe { probe_dispatch_at(pr, |p| p.key_at, fast, |f, a, p| f(a, p), pos) }? {
        *out = value;
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_probe_lower_bound(
    pr: &SiftScopePairProbeC,
    member: i64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let lb = sift_pg_base::guard::require_cb(pr.lower_bound, "lower_bound")?;
    *out = unsafe { sift_pg_base::pg::pg_try_call(|| lb(pr.arg, member)) }?;
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_probe_lookup_member(
    pr: &SiftScopePairProbeC,
    member: i64,
    first: &mut u64,
    end: &mut u64,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (mut start, mut limit) = (0u64, 0u64);
    let found = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if let Some(f) = pr.lookup_member { f(pr.arg, member, &raw mut start, &raw mut limit) } else { false }
        })
    }?;
    (*first, *end, *found_out) = (start, limit, found);
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_probe_range_hits(
    pr: &SiftScopePairProbeC,
    lo: i64,
    hi: i64,
    hit_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *hit_out = unsafe {
        sift_pg_base::pg::pg_try_call(|| if let Some(f) = pr.range_hits { f(pr.arg, lo, hi) } else { false })
    }?;
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_probe_close(pr: &SiftScopePairProbeC) -> Result<(), sift_host::SiftError> {
    if let Some(f) = pr.close { unsafe { sift_pg_base::pg::pg_try_call(|| f(pr.arg)) } } else { Ok(()) }
}
pub unsafe fn sift_f2a_scope_excl_cube_mask(
    meta: &crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: &mut SiftScopeCubeAccC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_cube_mask_stored(
            meta, key_ord, month, need, out, ok_out,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st)
    }
}
pub unsafe fn sift_f2a_scope_excl_year_cube_mask(
    meta: &crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: &mut SiftScopeCubeAccC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_year_cube_mask_stored(
            meta, key_ord, year, need, out, ok_out,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st)
    }
}
pub unsafe fn sift_f2a_scope_index_check(i: u32, n: u32) -> Result<(), sift_host::SiftError> {
    if i >= n {
        return Err(crate::err_of(SiftStatus::ErrCorruptIndex, "corrupt scope object: entry index out of range"));
    }
    Ok(())
}
sift_pg_base::pg_plain_fns! {}
#[inline]
pub unsafe fn sift_f2a_allocset_create(
    parent: &HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f2_storage::storage::compact::runner::adopt_api::sift_mem_allocset_create(parent.as_ptr(), name)
        })?;
        Ok(())
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_temp_file_limit() -> u64 => i64::from(temp_file_limit) as u64;
}
#[inline]
pub fn sift_f2a_derived_classify_leaf(l1_ok: bool, has_delta: bool, has_dv: bool, has_rel: bool) -> u32 {
    let inp = crate::f2::preagg::common::CSiftDerivedLeafInput {
        pruned: false,
        has_derived: l1_ok,
        live_enabled: false,
        has_prior_cd: false,
        cd_matches: false,
        prior_cd_ready: false,
        has_col_delta: has_delta,
        has_dv_delta: has_dv,
        has_rel_edit: has_rel,
        baseline_valid: false,
        delta_bounded: false,
    };
    crate::f2::preagg::common::sift_derived_classify_leaf(&inp)
}
#[inline]
pub unsafe fn sift_f2a_mcxt_delete(cx: *mut HostMemCtx) {
    unsafe {
        if !cx.is_null() {
            pg_mcxt_delete(cx);
        }
    }
}
#[inline]
pub unsafe fn sift_f2a_mcxt_reset(cx: *mut HostMemCtx) {
    unsafe {
        if !cx.is_null() {
            pg_mcxt_reset(cx);
        }
    }
}
