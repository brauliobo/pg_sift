//! Live Rust replacement for `src/col/f2/cube/build.c`.
//!
//! One-pass scope summary builder: lifecycle (`sift_scope_build_begin`),
//! part registration, dictionary seeding, per-granule whole/cut ingestion
//! (`sift_scope_build_on_granule`), and pass2 / pass_list drivers.

use core::ffi::{CStr, c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_buffile_close, sift_host_check_interrupts};
use crate::f2a_cube_ffi::abi::{
    KeyAccC, SIFT_HOMES_LACK, SIFT_SCOPE_BUILD_MEM_DEF, SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP,
    SIFT_SCOPE_MIN_SLICE_ROWS, SIFT_SCOPE_POOL_INLINE, SIFT_SCOPE_PURE_GRANULE,
    SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SCOPE_UNASSIGNED_KEY,
    SIFT_SMETA_CLUSTERED, SIFT_SMETA_CLUSTERED_11, SIFT_SMETA_CLUSTERED_PP, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_MULTI_TOPK, SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED,
    SiftBuildSpecSnapC, SiftBuildViewC, SiftMemberFoldC, SiftMemberRunC, SiftMembershipsC,
    SiftScopeCubeAccC, SiftScopeDictMapC, SiftScopeGranCubeC, SiftScopeGranHeadC,
    SiftScopeGranMaskC, SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeMetaC,
    SiftScopeOwnersC, SiftScopePairMapC, SiftScopePartMapEntryC, SiftScopeRowsC,
    SiftScopeRowsFullC, SiftScopeSectionC, SiftScopeTailC, SiftScopeZoneC, StringInfoDataC,
    sift_f2a_bld_alloc_build, sift_f2a_bld_phase_visit, sift_f2a_bld_progress_phase,
    sift_f2a_bld_progress_rows, sift_f2a_bld_source_active, sift_f2a_bld_spec_snap,
    sift_f2a_bld_src_has_preagg, sift_f2a_bld_src_tail_ring, sift_f2a_bld_testing_dir_hash,
    sift_f2a_bld_testing_memberships, sift_f2a_bytes_view, sift_f2a_gran_source_cube,
    sift_f2a_gran_source_head, sift_f2a_gran_source_rows, sift_f2a_mcxt_mem_allocated,
    sift_f2a_mcxt_reset, sift_f2a_mcxt_switch, sift_f2a_scope_write,
};
use crate::f2a_cube_ffi::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2a_cube_ffi::build_member::{
    sift_rs_f2a_sbld_member_next, sift_rs_f2a_sbld_member_put, sift_rs_f2a_sbld_member_sort,
    sift_sbld_run_put, sift_sbld_run_uid,
};
use crate::f2a_cube_ffi::build_preagg::sift_rs_f2a_scope_build_try_preagg_part;
use crate::f2a_cube_ffi::build_run::{
    sift_rs_f2a_sbld_cut_if_full, sift_rs_f2a_sbld_key_acc, sift_rs_f2a_sbld_state_begin,
    sift_rs_f2a_scope_ring_depth,
};
use crate::f2a_cube_ffi::cube::{
    scube_init_group_inner, scube_init_inner, sift_rs_f2a_scube_add_rows, sift_rs_f2a_scube_merge,
    sift_scube_free, sift_smonth_init,
};
use crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_write_opt;
use crate::f2a_cube_ffi::dayblock::sift_sday_init;
use crate::f2a_cube_ffi::emit::scope_l0_entry_bytes;
use crate::f2a_cube_ffi::ent_month::{
    sift_em_set_part, sift_rs_f2a_em_add_row_map, sift_rs_f2a_em_fold_granule,
};
use crate::f2a_cube_ffi::ent_month_part::{sift_em_live, sift_rs_f2a_em_fold_rows};
use crate::f2a_cube_ffi::evict::{
    ST_CUBE_READS, ST_GRANULES, ST_IMPURE, ST_PURE, ST_ROW_DECODES, ST_SKIPPED, ST_TAIL_READS,
    bld_spec, bld_view, sbld_l1_shape, sift_rs_f2a_sbld_account, sift_rs_f2a_sbld_cut_excl_rows,
    sift_rs_f2a_sbld_enforce_budget, sift_rs_f2a_sbld_fold_gran_cube,
    sift_rs_f2a_sbld_fold_members, sift_rs_f2a_sbld_free_member_folds, strinfo_init,
};
use crate::f2a_cube_ffi::evict_l1::sift_rs_f2a_sbld_l1_push_rows;
use crate::f2a_cube_ffi::heap::{sift_topk_offer_excl, sift_topk_wants};
use crate::f2a_cube_ffi::mpost::{sift_rs_f2a_mpost_note_granule, sift_rs_f2a_mpost_note_rows};
use crate::f2a_cube_ffi::pairmap::{
    sift_rs_f2a_spm_range_hits, spm_key_ordinal_res, spm_next_res, spm_owners_res,
};
use crate::f2a_cube_ffi::part_contrib::{sift_rs_f2a_sbld_part_switch, sift_scope_part_id_in};
use crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_append;
use crate::f2a_cube_ffi::route::{
    sift_rs_f2a_homes_fit, sift_rs_f2a_homes_keep_part, sift_rs_f2a_homes_runs,
};
use crate::f2a_cube_ffi::sdict::{sift_rs_f2a_scope_dict_get, sift_sdict_init, sift_sdict_intern};
use crate::f2a_cube_ffi::{palloc_in, pfree, repalloc_or_alloc, set_err, set_err_hint};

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
const fn scope_independent_slices(flags: u32, time_leaf: i16) -> bool {
    (flags & (SIFT_SMETA_L1_MEAS_ONLY | SIFT_SMETA_DUAL_EXCL)) == SIFT_SMETA_L1_MEAS_ONLY
        && time_leaf < 0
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
unsafe fn sbld_mpost_want(v: &SiftBuildViewC, gidx: u32) -> bool {
    // SAFETY: reads `mpost.active` and `mask`.
    unsafe {
        if !(*v.mpost).active {
            return false;
        }
        let m = *v.mask_ptr;
        m.is_null() || (gidx >= (*m).all_lo && gidx < (*m).all_hi)
    }
}

#[inline]
unsafe fn em_want(v: &SiftBuildViewC, gidx: u32) -> bool {
    // SAFETY: checks `em` liveness and optional granule mask.
    unsafe {
        if !sift_em_live(*v.em_ptr) {
            return false;
        }
        let m = *v.mask_ptr;
        m.is_null() || (gidx >= (*m).all_lo && gidx < (*m).all_hi)
    }
}

/// FFI entrypoint for `sift_scope_build_begin`.
///
/// # Safety
/// `spec`, `pm`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_begin(
    spec: *const c_void,
    pm: *mut SiftScopePairMapC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sp = MaybeUninit::<SiftBuildSpecSnapC>::zeroed();
    // SAFETY: snapshots `spec`.
    let sp = unsafe {
        sift_f2a_bld_spec_snap(spec, sp.as_mut_ptr());
        sp.assume_init()
    };
    if u32::from(sp.ntopk_rings) > SIFT_SCOPE_TOPK_RINGS_CAP
        || (sp.ntopk_rings > 1 && sp.time_leaf < 0)
    {
        let msg = format!(
            "scope build: {} rings with time leaf {}",
            sp.ntopk_rings, sp.time_leaf
        );
        return set_err(err, SiftStatus::ErrInvariant, &msg);
    }
    let nrings = u32::from(sp.ntopk_rings).max(1);
    for r in 1..(nrings as usize) {
        if sp.extra_leaf[r - 1] < 0 {
            let msg = format!("scope build: ring {} has no order leaf", r);
            return set_err(err, SiftStatus::ErrInvariant, &msg);
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let output_nonempty = !sp.output.is_null() && unsafe { (*sp.output).len != 0 };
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
            return set_err(err, SiftStatus::ErrInvariant, msg);
        }
    }
    if (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0
        && sp.null_filter_leaf < 0
    {
        let msg = format!("scope build: a null filter on leaf {}", sp.null_filter_leaf);
        return set_err(err, SiftStatus::ErrInvariant, &msg);
    }

    let budget = if sp.mem_budget > 0 {
        sp.mem_budget
    } else {
        SIFT_SCOPE_BUILD_MEM_DEF as u64
    };
    let mut b: *mut c_void = ptr::null_mut();
    // SAFETY: allocates `SiftScopeBuild` and its PG contexts/tracker.
    crate::try_status!(unsafe { sift_f2a_bld_alloc_build(spec, pm, budget, &mut b, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let v = unsafe { bld_view(b) };
    // SAFETY: initializes remaining build fields and dictionary.
    unsafe {
        *v.multi_part_ids = sp.multi_part_ids;
        if !sp.source.is_null() {
            *v.total_granules = sp.source_granules;
            *v.has_part_ids = sp.source_has_write_owners;
            *v.multi_part_ids |= sp.source_multi_part_ids;
        }
        *v.nrings = nrings;
        let pm_nkeys = (*pm).nkeys;
        for r in 0..nrings {
            *v.depth.add(r as usize) = sift_rs_f2a_scope_ring_depth(spec, pm_nkeys, r);
        }
        *v.spec_flags = if nrings > 1 {
            sp.flags | SIFT_SMETA_MULTI_TOPK
        } else {
            sp.flags & !SIFT_SMETA_MULTI_TOPK
        };
        sift_sdict_init(v.dict, v.mcxt);
        *v.env_cap = budget as usize;
        *v.acc_limit = (budget as usize) / 2;
        *v.acc_room = (budget as usize) / 2;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_rs_f2a_sbld_state_begin(b, err) };
    if st.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = b };
    }
    st
}

/// FFI entrypoint for `sift_scope_build_add_part_owned`.
///
/// # Safety
/// `b` and `base_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_add_part_owned(
    b: *mut c_void,
    part_gen: u64,
    ngranules: u32,
    part_id: u64,
    base_out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `acc_cx`, grows part arrays in `mcxt`, records part.
    unsafe {
        let v = bld_view(b);
        let base = *v.total_granules;
        let old_cx = sift_f2a_mcxt_switch(v.acc_cx);
        *v.caller_ptr = old_cx;
        sift_f2a_bld_phase_visit(5);
        if *v.nparts == *v.cap_parts {
            *v.cap_parts = if *v.cap_parts == 0 {
                16
            } else {
                *v.cap_parts * 2
            };
            let cap = *v.cap_parts as usize;
            *v.parts_ptr = if (*v.parts_ptr).is_null() {
                palloc_in(v.mcxt, size_of::<SiftScopePartMapEntryC>() * cap, false)
            } else {
                repalloc_or_alloc(
                    (*v.parts_ptr).cast::<c_void>(),
                    size_of::<SiftScopePartMapEntryC>() * cap,
                )
            }
            .cast::<SiftScopePartMapEntryC>();
            *v.part_ids_ptr = if (*v.part_ids_ptr).is_null() {
                palloc_in(v.mcxt, size_of::<u64>() * cap, true)
            } else {
                repalloc_or_alloc((*v.part_ids_ptr).cast::<c_void>(), size_of::<u64>() * cap)
            }
            .cast::<u64>();
            *v.part_phys_first_ptr = if (*v.part_phys_first_ptr).is_null() {
                palloc_in(v.mcxt, size_of::<u32>() * cap, true)
            } else {
                repalloc_or_alloc(
                    (*v.part_phys_first_ptr).cast::<c_void>(),
                    size_of::<u32>() * cap,
                )
            }
            .cast::<u32>();
        }
        let idx = *v.nparts as usize;
        *(*v.parts_ptr).add(idx) = SiftScopePartMapEntryC {
            part_gen,
            base_granule_idx: base,
            ngranules,
        };
        *(*v.part_phys_first_ptr).add(idx) = 0;
        *(*v.part_ids_ptr).add(idx) = part_id;
        *v.nparts += 1;
        if part_id != 0 {
            *v.has_part_ids = true;
            if *v.first_part_id == 0 {
                *v.first_part_id = part_id;
            } else if *v.first_part_id != part_id {
                *v.multi_part_ids = true;
            }
        }
        *v.total_granules += ngranules;
        sift_f2a_mcxt_switch(old_cx);
        *base_out = base;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_build_add_part`.
///
/// # Safety
/// `b` and `base_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_add_part(
    b: *mut c_void,
    part_gen: u64,
    ngranules: u32,
    base_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_rs_f2a_scope_build_add_part_owned(b, part_gen, ngranules, 0, base_out, err) }
}

/// FFI entrypoint for `sift_scope_build_set_last_phys_first`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_set_last_phys_first(
    b: *mut c_void,
    phys_first: u32,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let v = bld_view(b);
        if *v.nparts > 0 && !(*v.part_phys_first_ptr).is_null() {
            *(*v.part_phys_first_ptr).add((*v.nparts - 1) as usize) = phys_first;
        }
    }
}

/// FFI entrypoint for `sift_scope_build_set_list_cube`.
///
/// # Safety
/// `b` may be null; `data` must span `len` bytes if non-null.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_set_list_cube(
    b: *mut c_void,
    data: *const c_char,
    len: u64,
) {
    if !b.is_null() && !data.is_null() && len > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            let v = bld_view(b);
            *v.list_cube = SiftScopeSectionC {
                p: data,
                len,
                off: 0,
                read: ptr::null(),
                arg: ptr::null_mut(),
            };
        }
    }
}

/// FFI entrypoint for `sift_scope_build_ring_order`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_ring_order(b: *mut c_void, order: *const c_void) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let v = bld_view(b);
        *v.ring_order_ptr = order;
    }
}

/// FFI entrypoint for `sift_scope_dict_map`.
///
/// # Safety
/// `b`, `strs`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_dict_map(
    b: *mut c_void,
    n: u32,
    strs: *const *const c_char,
    out: *mut *const u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let v = bld_view(b);
        let map = palloc_in(v.mcxt, size_of::<u32>() * (n as usize).max(1), false).cast::<u32>();
        for i in 0..(n as usize) {
            let s = *strs.add(i);
            let len = CStr::from_ptr(s).to_bytes().len() as u32;
            *map.add(i) = sift_sdict_intern(v.dict, s, len);
        }
        *out = map.cast_const();
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_build_seed_strs`.
///
/// # Safety
/// `b` must be valid; `strs` must span `n` pointers when `n > 0`.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_seed_strs(
    b: *mut c_void,
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let v = bld_view(b);
        for i in 0..(n as usize) {
            let s = *strs.add(i);
            let len = if !lens.is_null() {
                *lens.add(i)
            } else {
                CStr::from_ptr(s).to_bytes().len() as u32
            };
            let _ = sift_sdict_intern(v.dict, s, len);
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_build_seed_dict`.
///
/// # Safety
/// `b` and `old` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_seed_dict(
    b: *mut c_void,
    old: *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let (v, sp, oldr) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp, &*old)
    };
    let mut flat = *oldr;
    let mut owned: *mut c_char = ptr::null_mut();
    let mut src: *const SiftScopeMetaC = old;
    if oldr.dict.p.is_null() && oldr.dict.len <= SIFT_SCOPE_POOL_INLINE {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            sift_f2a_bytes_view(
                ptr::from_ref(&oldr.dict).cast::<c_void>(),
                0,
                oldr.dict.len,
                &mut owned,
                &mut flat.dict.p,
                err,
            )
        });
        src = &flat;
    }
    let mut status;
    let mut code = 0u32;
    loop {
        let mut str_owned: *mut c_char = ptr::null_mut();
        let mut len = 0u32;
        let mut sptr: *const c_char = ptr::null();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            sift_rs_f2a_scope_dict_get(
                src.cast::<c_void>(),
                code,
                &mut len,
                &mut str_owned,
                &mut sptr,
                err,
            )
        };
        if !status.is_ok() {
            break;
        }
        if sptr.is_null() {
            break;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let got = unsafe { sift_sdict_intern(v.dict, sptr, len) };
        if !str_owned.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { pfree(str_owned.cast::<c_void>()) };
        }
        if got != code {
            status = set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope summary: a damaged dictionary",
            );
            break;
        }
        code += 1;
    }
    if !owned.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { pfree(owned.cast::<c_void>()) };
    }
    if status.is_ok() && sp.append_dict_n > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            sift_rs_f2a_scope_build_seed_strs(
                b,
                sp.append_dict,
                sp.append_dict_len,
                sp.append_dict_n,
                err,
            )
        };
    }
    status
}

/// FFI entrypoint for `sift_scope_build_set_mask`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_set_mask(
    b: *mut c_void,
    mask: *const SiftScopeGranMaskC,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let v = bld_view(b);
        *v.mask_ptr = mask;
    }
}

unsafe fn key_takes(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC, ord: u32, gidx: u32) -> bool {
    if !sbld_key_in_shard(sp, ord) {
        return false;
    }
    // SAFETY: checks optional granule mask.
    let m = unsafe { *v.mask_ptr };
    if m.is_null() {
        return true;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mr = unsafe { &*m };
    if gidx >= mr.all_lo && gidx < mr.all_hi {
        return true;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut lo = unsafe { *mr.off.add(ord as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut hi = unsafe { *mr.off.add((ord as usize) + 1) };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { *mr.gidx.add(mid as usize) };
        if g == gidx {
            return true;
        }
        if g < gidx {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    false
}

/// FFI entrypoint for `sift_sbld_member_note`.
///
/// # Safety
/// `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_member_note(
    k: *mut KeyAccC,
    member: i64,
    coded: bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    if kr.nrefs == 0 && kr.mcount == 0 {
        kr.mlo = member;
        kr.mhi = member;
    }
    kr.mlo = kr.mlo.min(member);
    kr.mhi = kr.mhi.max(member);
    if kr.mcount == 0 || member != kr.last_member {
        kr.mcount += 1;
    }
    kr.last_member = member;
    if coded {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if kr.nmembers > 0 && unsafe { *kr.members.add((kr.nmembers - 1) as usize) } == member {
            return SiftStatus::Ok;
        }
        if kr.nmembers == kr.capmembers {
            if kr.capmembers >= L1_MEMBERS_CAP {
                // SAFETY: deduplicates `kr.members`.
                let ms =
                    unsafe { core::slice::from_raw_parts_mut(kr.members, kr.nmembers as usize) };
                ms.sort_unstable();
                let mut w = 1usize;
                for r in 1..ms.len() {
                    if ms[r] != ms[w - 1] {
                        ms[w] = ms[r];
                        w += 1;
                    }
                }
                kr.nmembers = w as u32;
                if kr.nmembers > (L1_MEMBERS_CAP * 3) / 4 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { pfree(kr.members.cast::<c_void>()) };
                    kr.members = ptr::null_mut();
                    kr.nmembers = 0;
                    kr.capmembers = 0;
                    kr.members_unknown = true;
                    return SiftStatus::Ok;
                }
            } else {
                kr.capmembers = if kr.capmembers == 0 {
                    64
                } else {
                    (kr.capmembers * 2).min(L1_MEMBERS_CAP)
                };
                let bytes = (kr.capmembers as usize) * size_of::<i64>();
                kr.members =
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { repalloc_or_alloc(kr.members.cast::<c_void>(), bytes) }.cast::<i64>();
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *kr.members.add(kr.nmembers as usize) = member };
        kr.nmembers += 1;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_ref_append`.
///
/// # Safety
/// `k` must be valid and `k.nrefs < SIFT_SCOPE_L1_CAP`.
pub unsafe extern "C" fn sift_rs_f2a_sbld_ref_append(k: *mut KeyAccC, gidx: u32, slice_id: u32) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let kr = unsafe { &mut *k };
    if kr.nrefs == 0 {
        kr.first_arrival = kr.narrivals;
    }
    kr.refs[usize::from(kr.nrefs)] = SiftScopeGranRefC {
        global_granule_idx: gidx,
        slice_id,
    };
    kr.nrefs += 1;
    if slice_id != SIFT_SCOPE_PURE_GRANULE {
        kr.impure = true;
    }
    kr.narrivals += 1;
}

pub(super) unsafe fn sbld_prepare_key(
    b: *mut c_void,
    ord: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut KeyAccC, SiftStatus> {
    // SAFETY: cuts if full, ensures key acc, and switches partition if needed.
    let st = unsafe { sift_rs_f2a_sbld_cut_if_full(b, err) };
    if !st.is_ok() {
        return Err(st);
    }
    let mut k: *mut KeyAccC = ptr::null_mut();
    // SAFETY: resolves or creates `KeyAccC` for `ord`.
    let st = unsafe { sift_rs_f2a_sbld_key_acc(b, ord, &mut k, err) };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: switches partition on `k` if needed.
    let st = unsafe { sift_rs_f2a_sbld_part_switch(b, k, err) };
    if st.is_ok() { Ok(k) } else { Err(st) }
}

pub(crate) mod cut;
pub(crate) mod pass;
pub(crate) mod whole;

pub use pass::*;

use cut::granule_cut;
use whole::{
    close_ref, em_fold_granule, em_fold_rows, first_owner, granule_whole, key_ensure_l1_excl,
    store_slice,
};
