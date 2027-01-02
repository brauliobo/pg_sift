use crate::cube::abi::Section;
use crate::f2::cube::abi::{
    KeyAccC, SIFT_HOMES_LACK, SIFT_SCOPE_BUILD_MEM_DEF, SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP,
    SIFT_SCOPE_MIN_SLICE_ROWS, SIFT_SCOPE_POOL_INLINE, SIFT_SCOPE_PURE_GRANULE, SIFT_SCOPE_TOPK_CAP,
    SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SCOPE_UNASSIGNED_KEY, SIFT_SMETA_CLUSTERED, SIFT_SMETA_CLUSTERED_11,
    SIFT_SMETA_CLUSTERED_PP, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_MULTI_TOPK, SIFT_SMETA_MULTISET,
    SIFT_SMETA_NULL_FILTERED, SiftBuildSpecSnapC, SiftMemberFoldC, SiftMemberRunC, SiftMembershipsC, SiftScopeCubeAccC,
    SiftScopeGranCubeC, SiftScopeGranHeadC, SiftScopeGranMaskC, SiftScopeGranRefC, SiftScopeL0SliceEntryC,
    SiftScopeMetaC, SiftScopeOwnersC, SiftScopePairMapC, SiftScopePartMapEntryC, SiftScopeRowsC, SiftScopeRowsFullC,
    SiftScopeTailC, SiftScopeZoneC, sift_f2a_bld_alloc_build, sift_f2a_bld_phase_visit, sift_f2a_bld_progress_phase,
    sift_f2a_bld_progress_rows, sift_f2a_bld_source_active, sift_f2a_bld_spec_snap, sift_f2a_bld_testing_member_spill,
    sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_reset,
};
use crate::f2::cube::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2::cube::build_member::{
    sift_rs_f2a_sbld_member_next, sift_rs_f2a_sbld_member_put, sift_rs_f2a_sbld_member_sort, sift_sbld_run_put,
    sift_sbld_run_uid,
};
use crate::f2::cube::build_preagg::sift_rs_f2a_scope_build_try_preagg_part;
use crate::f2::cube::build_run::{
    KeyId, sift_rs_f2a_sbld_cut_if_full, sift_rs_f2a_sbld_state_begin, sift_rs_f2a_scope_ring_depth,
};
use crate::f2::cube::cube::{scube_init_inner, sift_rs_f2a_scube_add_rows};
use crate::f2::cube::cubewire::sift_rs_f2a_scube_write_opt;
use crate::f2::cube::emit::scope_l0_entry_bytes;
use crate::f2::cube::ent_month::{sift_em_set_part, sift_rs_f2a_em_add_row_map, sift_rs_f2a_em_fold_granule};
use crate::f2::cube::ent_month_part::{sift_em_live, sift_rs_f2a_em_fold_rows};
use crate::f2::cube::evict::unspill::ensure_l1_excl;
use crate::f2::cube::evict::{
    CUBE_GRANULES, ST_CUBE_READS, ST_IMPURE, ST_PURE, ST_ROW_DECODES, ST_SKIPPED, ST_TAIL_READS, bld_spec,
    sbld_l1_shape, sift_rs_f2a_sbld_account, sift_rs_f2a_sbld_cut_excl_rows, sift_rs_f2a_sbld_enforce_budget,
    sift_rs_f2a_sbld_fold_gran_cube, sift_rs_f2a_sbld_fold_members, sift_rs_f2a_sbld_free_member_folds,
};
use crate::f2::cube::evict_l1::sift_rs_f2a_sbld_l1_push_rows;
use crate::f2::cube::heap::{sift_topk_offer_excl, sift_topk_wants};
use crate::f2::cube::mpost::{sift_rs_f2a_mpost_note_granule, sift_rs_f2a_mpost_note_rows};
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_range_hits, spm_key_ordinal_res, spm_next_res, spm_owners_res};
use crate::f2::cube::part_contrib::sift_rs_f2a_sbld_part_switch;
use crate::f2::cube::route::{sift_rs_f2a_homes_fit, sift_rs_f2a_homes_keep_part, sift_rs_f2a_homes_runs};
use crate::f2::cube::sdict::{sift_rs_f2a_scope_dict_get, sift_sdict_init, sift_sdict_intern};
use crate::f2::cube::{palloc_in, pfree};
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
const L1_MEMBERS_CAP: u32 = 4096;
use sift_abi::format::SIFT_GRANULE_ROWS;
#[inline]
const fn scope_min_slice_rows(nrows: u32) -> u32 {
    if nrows <= 512 {
        SIFT_SCOPE_MIN_SLICE_ROWS
    } else if nrows / 4 > SIFT_SCOPE_MIN_SLICE_ROWS {
        nrows / 4
    } else {
        SIFT_SCOPE_MIN_SLICE_ROWS
    }
}
#[inline]
pub(crate) const fn scope_independent_slices(flags: u32, time_leaf: i16) -> bool {
    (flags & (SIFT_SMETA_L1_MEAS_ONLY | SIFT_SMETA_DUAL_EXCL)) == SIFT_SMETA_L1_MEAS_ONLY && time_leaf < 0
}
#[inline]
const fn sbld_key_in_shard(sp: &SiftBuildSpecSnapC, ord: u32) -> bool {
    sp.key_shard_n <= 1 || (ord % sp.key_shard_n) == sp.key_shard_id
}
#[inline]
const fn sbld_em_in_shard(sp: &SiftBuildSpecSnapC, member: i64) -> bool {
    sp.key_shard_n <= 1 || ((member as u64) % (sp.key_shard_n as u64)) == (sp.key_shard_id as u64)
}
#[inline]
fn sbld_mpost_want(v: &mut crate::cube::abi::RustScopeBuild, gidx: u32) -> bool {
    unsafe {
        if !v.mpost.active {
            return false;
        }
        let m = v.mask;
        m.is_null() || (gidx >= (&*m).all_lo && gidx < (&*m).all_hi)
    }
}
#[inline]
fn em_want(v: &mut crate::cube::abi::RustScopeBuild, gidx: u32) -> bool {
    unsafe {
        if !sift_em_live(v.em.as_ref()) {
            return false;
        }
        let m = v.mask;
        m.is_null() || (gidx >= (&*m).all_lo && gidx < (&*m).all_hi)
    }
}
pub fn sift_rs_f2a_scope_build_begin(
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    out: &mut *mut crate::cube::abi::RustScopeBuild,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut sp: SiftBuildSpecSnapC = FromZeros::new_zeroed();
        let sp = {
            sift_f2a_bld_spec_snap(spec, &mut sp);
            sp
        };
        if u32::from(sp.ntopk_rings) > SIFT_SCOPE_TOPK_RINGS_CAP as u32 || (sp.ntopk_rings > 1 && sp.time_leaf < 0) {
            let msg = format!("scope build: {} rings with time leaf {}", sp.ntopk_rings, sp.time_leaf);
            return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
        }
        let nrings = u32::from(sp.ntopk_rings).max(1);
        for r in 1..(nrings as usize) {
            if sp.extra_leaf[r - 1] < 0 {
                let msg = format!("scope build: ring {} has no order leaf", r);
                return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
            }
        }
        let output_nonempty = sp.output.get().is_some_and(|out| out.len() != 0);
        for (bad, msg) in [
            (output_nonempty, "scope build: the output is not empty"),
            (
                (sp.flags & SIFT_SMETA_CLUSTERED_11) != 0 && (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0,
                "scope build: both clusterings",
            ),
            (
                (sp.flags & SIFT_SMETA_MULTISET) != 0 && (sp.flags & SIFT_SMETA_CLUSTERED) != 0,
                "scope build: a multiset scope is not clustered",
            ),
        ] {
            if bad {
                return Err(crate::err_of(SiftStatus::ErrInvariant, msg));
            }
        }
        if (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 && sp.null_filter_leaf < 0 {
            let msg = format!("scope build: a null filter on leaf {}", sp.null_filter_leaf);
            return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
        }
        let budget = if sp.mem_budget > 0 { sp.mem_budget } else { SIFT_SCOPE_BUILD_MEM_DEF as u64 };
        let b = sift_f2a_bld_alloc_build(spec, pm, budget)?.as_mut();
        b.multi_part_ids = sp.multi_part_ids;
        if !sp.source.is_null() {
            b.total_granules = sp.source_granules;
            b.has_part_ids = sp.source_has_write_owners;
            b.multi_part_ids |= sp.source_multi_part_ids;
        }
        b.nrings = nrings;
        let pm_nkeys = pm.nkeys;
        let depth_s = &mut b.depth[..nrings as usize];
        for r in 0..nrings {
            depth_s[r as usize] = sift_rs_f2a_scope_ring_depth(&*spec, pm_nkeys, r);
        }
        b.spec.flags = if nrings > 1 { sp.flags | SIFT_SMETA_MULTI_TOPK } else { sp.flags & !SIFT_SMETA_MULTI_TOPK };
        sift_sdict_init(Some(&mut b.dict), sift_pg_base::pg::context(b.mcxt));
        b.env_cap = budget as usize;
        b.acc_limit = (budget as usize) / 2;
        b.acc_room = (budget as usize) / 2;
        let st = sift_rs_f2a_sbld_state_begin(&mut *b);
        if st.is_ok() {
            *out = b;
        }
        st
    }
}
unsafe fn grow_part_column<T>(
    cx: &sift_abi::HostMemCtx,
    column: &mut *mut T,
    cap: usize,
    zero: bool,
) -> Result<(), sift_host::SiftError> {
    *column = if column.is_null() {
        sift_pg_base::pg::alloc_typed_in(cx.as_ptr(), cap, zero)?
    } else {
        unsafe { sift_pg_base::pg::grow_typed(*column, cap)? }
    };
    Ok(())
}
pub fn sift_rs_f2a_scope_build_add_part_owned(
    b: &mut crate::cube::abi::RustScopeBuild,
    part_gen: u64,
    ngranules: u32,
    part_id: u64,
    base_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let base = b.total_granules;
        b.caller = sift_pg_base::pg::mcxt_current();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.acc_cx);
        sift_f2a_bld_phase_visit(5);
        if b.nparts == b.cap_parts {
            let old = b.cap_parts as usize;
            let cap = sift_pg_base::pg::checked_grow_cap(old, (old + 1).max(16), u32::MAX as usize)?;
            grow_part_column(sift_pg_base::pg::context(b.mcxt), &mut b.parts, cap, false)?;
            grow_part_column(sift_pg_base::pg::context(b.mcxt), &mut b.part_ids, cap, true)?;
            grow_part_column(sift_pg_base::pg::context(b.mcxt), &mut b.part_phys_first, cap, true)?;
            b.cap_parts = cap as u32;
        }
        let idx = b.nparts as usize;
        let cap_u = b.cap_parts as usize;
        sift_pg_base::guard::opt_slice_mut(b.parts, cap_u)[idx] =
            SiftScopePartMapEntryC { part_gen, base_granule_idx: base, ngranules };
        sift_pg_base::guard::opt_slice_mut(b.part_phys_first, cap_u)[idx] = 0;
        sift_pg_base::guard::opt_slice_mut(b.part_ids, cap_u)[idx] = part_id;
        b.nparts += 1;
        if part_id != 0 {
            b.has_part_ids = true;
            if b.first_part_id == 0 {
                b.first_part_id = part_id;
            } else if b.first_part_id != part_id {
                b.multi_part_ids = true;
            }
        }
        b.total_granules += ngranules;
        drop(_mcxt);
        *base_out = base;
    }
    Ok(())
}
pub fn sift_rs_f2a_scope_build_set_last_phys_first(b: &mut crate::cube::abi::RustScopeBuild, phys_first: u32) {
    if b.nparts > 0 && !b.part_phys_first.is_null() {
        unsafe {
            sift_pg_base::guard::opt_slice_mut(b.part_phys_first, b.nparts as usize)[(b.nparts - 1) as usize] =
                phys_first;
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_build_set_list_cube(
    mut b: Option<&mut crate::cube::abi::RustScopeBuild>,
    data: *const c_char,
    len: u64,
    mdata: *const c_char,
    mlen: u64,
) {
    if let Some(b) = b.as_deref_mut() {
        unsafe {
            for (field, p, n) in [(&mut b.list_cube, data, len), (&mut b.member_list_cube, mdata, mlen)] {
                if !p.is_null() && n > 0 {
                    field.set(opt_slice(p.cast::<u8>(), n as usize).into());
                }
            }
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_build_ring_order(b: &mut crate::cube::abi::RustScopeBuild, order: *const c_void) {
    b.ring_order = order;
}
pub fn sift_rs_f2a_scope_build_seed_strs(
    b: &mut crate::cube::abi::RustScopeBuild,
    strs: &[*const c_char],
    lens: Option<&[u32]>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for (i, &s) in strs.iter().enumerate() {
            let len = match lens {
                Some(lens) => lens[i],
                None => CStr::from_ptr(s).to_bytes().len() as u32,
            };
            let _ = sift_sdict_intern(&mut b.dict, sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize));
        }
    }
    Ok(())
}
pub(in crate::cube) fn sift_rs_f2a_scope_build_seed_dict(
    b: &mut crate::cube::abi::RustScopeBuild,
    old: &SiftScopeMetaC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sp, oldr) = (bld_spec(b), old);
        let flat = oldr.alias();
        let dict = oldr.dict.get();
        let bytes = (dict.len() <= SIFT_SCOPE_POOL_INLINE).then(|| dict.view(0, dict.len())).transpose()?;
        if let Some(bytes) = &bytes {
            flat.dict.set(Section::from(&**bytes));
        }
        let mut code = 0u32;
        while let Some(text) = sift_rs_f2a_scope_dict_get(&flat, code)? {
            if sift_sdict_intern(&mut b.dict, &text) != code {
                return Err(crate::err_of(SiftStatus::ErrInvariant, "scope summary: a damaged dictionary"));
            }
            code += 1;
        }
        drop(bytes);
        if sp.append_dict_n == 0 {
            return Ok(());
        }
        sift_rs_f2a_scope_build_seed_strs(
            b,
            opt_slice(sp.append_dict, sp.append_dict_n as usize),
            (!sp.append_dict_len.is_null()).then(|| opt_slice(sp.append_dict_len, sp.append_dict_n as usize)),
        )
    }
}
pub fn sift_rs_f2a_scope_build_set_mask(b: &mut crate::cube::abi::RustScopeBuild, mask: &SiftScopeGranMaskC) {
    b.mask = mask;
}
fn key_takes(v: &crate::cube::abi::RustScopeBuild, sp: &SiftBuildSpecSnapC, ord: u32, gidx: u32) -> bool {
    unsafe {
        if !sbld_key_in_shard(sp, ord) {
            return false;
        }
        let m = v.mask;
        if m.is_null() {
            return true;
        }
        let mr = &*m;
        if gidx >= mr.all_lo && gidx < mr.all_hi {
            return true;
        }
        let ord_u = ord as usize;
        let offsets = &sift_pg_base::guard::opt_slice(mr.off, ord_u + 2)[ord_u..ord_u + 2];
        let (lo, hi) = (offsets[0] as usize, offsets[1] as usize);
        sift_pg_base::guard::opt_slice(mr.gidx, hi)[lo..hi].binary_search(&gidx).is_ok()
    }
}
pub fn sift_rs_f2a_sbld_member_note(k: &mut KeyAccC, member: i64, coded: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        if k.nrefs == 0 && k.mcount == 0 {
            k.mlo = member;
            k.mhi = member;
        }
        k.mlo = k.mlo.min(member);
        k.mhi = k.mhi.max(member);
        if k.mcount == 0 || member != k.last_member {
            k.mcount += 1;
        }
        k.last_member = member;
        if coded {
            if k.nmembers > 0
                && sift_pg_base::guard::opt_slice(k.members, (k.nmembers) as usize)[(k.nmembers - 1) as usize] == member
            {
                return Ok(());
            }
            if k.nmembers == k.capmembers {
                if k.capmembers >= L1_MEMBERS_CAP {
                    let ms = sift_pg_base::guard::opt_slice_mut(k.members, k.nmembers as usize);
                    ms.sort_unstable();
                    let mut w = 1usize;
                    for r in 1..ms.len() {
                        if ms[r] != ms[w - 1] {
                            ms[w] = ms[r];
                            w += 1;
                        }
                    }
                    k.nmembers = w as u32;
                    if k.nmembers > (L1_MEMBERS_CAP * 3) / 4 {
                        pfree(k.members);
                        k.members = ptr::null_mut();
                        k.nmembers = 0;
                        k.capmembers = 0;
                        k.members_unknown = true;
                        return Ok(());
                    }
                } else {
                    k.capmembers = if k.capmembers == 0 { 64 } else { (k.capmembers * 2).min(L1_MEMBERS_CAP) };
                    let bytes = (k.capmembers as usize) * size_of::<i64>();
                    k.members =
                        crate::cube::common::regrow_in(core::ptr::null_mut(), k.members.cast(), bytes).cast::<i64>();
                }
            }
            sift_pg_base::guard::opt_slice_mut(k.members, k.capmembers as usize)[k.nmembers as usize] = member;
            k.nmembers += 1;
        }
        Ok(())
    }
}
pub fn sift_rs_f2a_sbld_ref_append(k: &mut KeyAccC, gidx: u32, slice_id: u32) {
    let kr = &mut *k;
    if kr.nrefs == 0 {
        kr.first_arrival = kr.narrivals;
    }
    kr.refs[usize::from(kr.nrefs)] = SiftScopeGranRefC { global_granule_idx: gidx, slice_id };
    kr.nrefs += 1;
    if slice_id != SIFT_SCOPE_PURE_GRANULE {
        kr.impure = true;
    }
    kr.narrivals += 1;
}
pub(super) fn sbld_prepare_key(
    b: &mut crate::cube::abi::RustScopeBuild,
    ord: u32,
) -> Result<KeyId, sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_sbld_cut_if_full(b)?;
        let id = b.key_id(ord)?;
        let mut key = b.key_ptr(id);
        sift_rs_f2a_sbld_part_switch(b, key.as_mut())?;
        Ok(id)
    }
}
pub(crate) mod cut;
pub(crate) mod pass;
pub(crate) mod whole;
use cut::granule_cut;
use whole::{close_ref, em_fold_granule, em_fold_rows, first_owner, granule_whole, store_slice};
