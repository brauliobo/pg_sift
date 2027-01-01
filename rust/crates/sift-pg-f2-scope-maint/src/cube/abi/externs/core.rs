#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::Section;
use crate::cube::abi::*;
use core::ptr;
use sift_pg_base::pg::mcxt::{pg_mcxt_delete, pg_mcxt_reset};
#[inline]
pub unsafe fn sift_f2a_call_keep_part(
    keep: SiftKeepPartFnC,
    arg: *mut c_void,
    part_gen: u64,
) -> Result<bool, sift_host::SiftError> {
    unsafe { Ok(sift_pg_base::pg::pg_try_call(|| keep(arg, part_gen))?) }
}
#[inline]
pub unsafe fn sift_f2a_probe_meta(
    probe: *const c_void,
    nsingle: &mut u32,
    repeat: &mut bool,
    has_multi: &mut bool,
    lazy_keys: &mut bool,
    first_multi: &mut i64,
    has_lower_bound: &mut bool,
    has_lookup_member: &mut bool,
    has_range_hits: &mut bool,
) {
    let pr = unsafe { &*probe.cast::<SiftScopePairProbeC>() };
    *nsingle = pr.nsingle;
    *repeat = pr.repeat;
    *has_multi = pr.has_multi;
    *lazy_keys = pr.lazy_keys;
    *first_multi = pr.first_multi;
    *has_lower_bound = pr.lower_bound.is_some();
    *has_lookup_member = pr.lookup_member.is_some();
    *has_range_hits = pr.range_hits.is_some();
}
#[inline]
pub unsafe fn sift_f2a_probe_bump_lookups(probe: *mut c_void) {
    {
        #[cfg(feature = "testing")]
        unsafe {
            let pr = probe.cast::<SiftScopePairProbeC>();
            if !pr.is_null() && !(&*pr).quiet {
                (&mut *pr).lookups += 1;
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = probe;
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_member_at(
    probe: *const c_void,
    pos: u32,
    out: *mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = &*probe.cast::<SiftScopePairProbeC>();
        if let Some(f) = pr.member_at {
            let v = sift_pg_base::pg::pg_try_call(|| f(pr.arg, pos))?;
            *out = v;
        }
        Ok(())
    }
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
    probe: *const c_void,
    pos: u64,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    use super::super::probe_trampolines::try_call_infallible_ordinal_at as fast;
    unsafe {
        let pr = &*probe.cast::<SiftScopePairProbeC>();
        if let Some(value) = probe_dispatch_at(pr, |p| p.ordinal_at, fast, |f, a, p| f(a, p), pos)? {
            *out = value;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_key_at(probe: *const c_void, pos: u32, out: *mut i64) -> Result<(), sift_host::SiftError> {
    use super::super::probe_trampolines::try_call_infallible_key_at as fast;
    unsafe {
        let pr = &*probe.cast::<SiftScopePairProbeC>();
        if let Some(value) = probe_dispatch_at(pr, |p| p.key_at, fast, |f, a, p| f(a, p), pos)? {
            *out = value;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_lower_bound(
    probe: *const c_void,
    member: i64,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = &*probe.cast::<SiftScopePairProbeC>();
        let lb = sift_pg_base::guard::require_cb(pr.lower_bound, "lower_bound")?;
        let v = sift_pg_base::pg::pg_try_call(|| lb(pr.arg, member))?;
        *out = v;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_lookup_member(
    probe: *const c_void,
    member: i64,
    first: *mut u64,
    end: *mut u64,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let pr = unsafe { &*probe.cast::<SiftScopePairProbeC>() };
    let (mut start, mut limit) = (0u64, 0u64);
    let found = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if let Some(f) = pr.lookup_member { f(pr.arg, member, &raw mut start, &raw mut limit) } else { false }
        })
    }?;
    unsafe { (*first, *end, *found_out) = (start, limit, found) };
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_probe_range_hits(
    probe: *const c_void,
    lo: i64,
    hi: i64,
    hit_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = &*probe.cast::<SiftScopePairProbeC>();
        let hit =
            sift_pg_base::pg::pg_try_call(|| if let Some(f) = pr.range_hits { f(pr.arg, lo, hi) } else { false })?;
        *hit_out = hit;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_close(probe: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = &*probe.cast::<SiftScopePairProbeC>();
        if let Some(f) = pr.close { sift_pg_base::pg::pg_try_call(|| f(pr.arg)) } else { Ok(()) }
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_scope_excl_cube_mask(meta: &crate::cube::abi::SiftScopeMetaC, key_ord: u32, month: i32, need: SiftScopeNeedMaskC, out: *mut SiftScopeCubeAccC, ok_out: *mut bool) -> Result<(), sift_host::SiftError> => f2a_fit_cube_if_ok(meta, out, ok_out, crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_cube_mask_stored(meta, key_ord, month, need, out, ok_out,),);
    pub sift_f2a_scope_excl_year_cube_mask(meta: &crate::cube::abi::SiftScopeMetaC, key_ord: u32, year: i32, need: SiftScopeNeedMaskC, out: *mut SiftScopeCubeAccC, ok_out: *mut bool) -> Result<(), sift_host::SiftError> => f2a_fit_cube_if_ok(meta, out, ok_out, crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_year_cube_mask_stored(meta, key_ord, year, need, out, ok_out,),);
}
pub unsafe fn sift_f2a_emit_v3_part_dir_inputs(
    em_v: *const SiftEmitC,
    hdr_v: *const SiftScopeMetaHeaderC,
    parts_out: *mut *const SiftScopePartMapEntryC,
    owners_out: *mut *const u64,
    phys_first_out: *mut *const u32,
    nparts_out: *mut u32,
    max_part_gen_out: *mut u64,
    meta_epoch_out: *mut u64,
    pcontrib_sec_out: &mut Section<'_>,
    owned_parts_out: *mut *mut SiftScopePartMapEntryC,
    owned_owners_out: *mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let em = &*em_v;
        let hdr = &*hdr_v;
        *owned_parts_out = ptr::null_mut();
        *owned_owners_out = ptr::null_mut();
        *nparts_out = hdr.nparts;
        *max_part_gen_out = hdr.max_part_gen;
        *meta_epoch_out = hdr.meta_epoch;
        *pcontrib_sec_out = em.part_contrib.get().unbound();
        if !em.source.is_null() {
            let (parts, owners) = super::build::collect_parts(&*em.source.cast::<SiftScopePartSourceC>())?;
            *parts_out = parts.cast_const();
            *owners_out = owners.cast_const();
            *phys_first_out = ptr::null();
            *owned_parts_out = parts;
            *owned_owners_out = owners;
            return Ok(());
        }
        *parts_out = em.parts;
        *owners_out = em.part_owners;
        *phys_first_out = em.part_phys_first;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_index_check(i: u32, n: u32) -> Result<(), sift_host::SiftError> {
    if i >= n {
        return Err(crate::err_of(SiftStatus::ErrCorruptIndex, "corrupt scope object: entry index out of range"));
    }
    Ok(())
}
sift_pg_base::pg_plain_fns! {}
#[inline]
pub unsafe fn sift_f2a_allocset_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f2_storage::storage::compact::runner::adopt_api::sift_mem_allocset_create(parent, name)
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
pub unsafe fn sift_f2a_ent_added_cube(
    e: *const sift_abi::HostScopeEntity,
    key: i64,
    span: SiftScopeSpanC,
    out: *mut SiftScopeCubeAccC,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *has_out = false;
        let ent = e.cast::<SiftScopeEntityC>();
        if !ent.is_null()
            && let Some(f) = (&*ent).added_cube
        {
            *has_out = sift_pg_base::pg::pg_try_call(|| f((&*ent).arg, key, span, out))?;
        }
        Ok(())
    }
}
#[inline]
pub(super) unsafe fn ent_call_opt_u32<F: Copy>(
    e: *const sift_abi::HostScopeEntity,
    get: impl FnOnce(&SiftScopeEntityC) -> Option<F>,
    call: impl FnOnce(F, *mut u8) -> u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    *out = 0;
    let ent = e.cast::<SiftScopeEntityC>();
    if !ent.is_null()
        && let Some(f) = get(unsafe { &*ent })
    {
        let arg = unsafe { (&*ent).arg };
        *out = unsafe { sift_pg_base::pg::pg_try_call(|| call(f, arg)) }?;
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_ent_dead_count(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    nrows: *mut u32,
    dead_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { ent_call_opt_u32(e, |ent| ent.dead_count, |f, a| f(a, gidx, nrows), dead_out) }
}
#[inline]
pub unsafe fn sift_f2a_ent_granule_rows(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    dead_out: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = &*e.cast::<SiftScopeEntityC>();

        sift_pg_base::pg::pg_try_call(|| {
            if let Some(f) = ent.granule_rows {
                f(ent.arg, gidx, rows, dead_out);
            }
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_member_cubes(
    e: *const sift_abi::HostScopeEntity,
    members: *const i64,
    nmembers: u32,
    span: SiftScopeSpanC,
    out: *mut SiftScopeCubeAccC,
    has: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let ent = unsafe { &*e.cast::<SiftScopeEntityC>() };
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if let Some(f) = ent.members_cubes {
                f(ent.arg, members, nmembers, span, out, has);
            } else {
                if let Some(f) = ent.member_cube {
                    let has_s = sift_pg_base::guard::opt_slice_mut(has, nmembers as usize);
                    let members_s = sift_pg_base::guard::opt_slice(members, nmembers as usize);
                    for i in 0..nmembers as usize {
                        has_s[i] = f(ent.arg, members_s[i], span, out.add(i));
                    }
                }
            }
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_old_owns(
    e: *const sift_abi::HostScopeEntity,
    member: i64,
    key: i64,
    answered: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    let mut owns_result = false;
    *answered = false;
    let ent = e.cast::<SiftScopeEntityC>();
    if !ent.is_null()
        && let Some(f) = unsafe { (&*ent).old_owns }
    {
        let mut owns = false;
        let ans = unsafe { sift_pg_base::pg::pg_try_call(|| f((&*ent).arg, member, key, &raw mut owns)) }?;
        *answered = ans;
        owns_result = owns;
    }
    Ok(owns_result)
}
#[inline]
pub unsafe fn sift_f2a_ent_owns(
    e: *const sift_abi::HostScopeEntity,
    member: i64,
    key: i64,
    owns_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = &*e.cast::<SiftScopeEntityC>();
        *owns_out =
            sift_pg_base::pg::pg_try_call(|| if let Some(f) = ent.owns { f(ent.arg, member, key) } else { false })?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_part_dirty(
    e: *const sift_abi::HostScopeEntity,
    part_gen: u64,
    dirty_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *dirty_out = false;
        let ent = e.cast::<SiftScopeEntityC>();
        if !ent.is_null()
            && let Some(f) = (&*ent).part_dirty
        {
            *dirty_out = sift_pg_base::pg::pg_try_call(|| f((&*ent).arg, part_gen))?;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_strides(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    st_out: *mut *const SiftTimeStrideC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *st_out = ptr::null();
        ent_call_opt_u32(e, |ent| ent.strides, |f, a| f(a, gidx, st_out), n_out)
    }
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
