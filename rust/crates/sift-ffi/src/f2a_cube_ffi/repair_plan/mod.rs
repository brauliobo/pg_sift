//! Live Rust replacement for `src/col/f2/cube/repair_plan.c`.
//!
//! Cost-based repair plan selection, exact distinct-set pruning, and
//! partition-contribution subtraction context (`SiftPartSubCtx`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_SCOPE_L1_CAP, SIFT_SCOPE_META_VER_V3, SIFT_SCOPE_NO_MONTH, SIFT_SMETA_L1_MEAS_ONLY,
    SIFT_SMETA_NATIVE_V3, SIFT_SMETA_PART_ALIGNED, SiftDsetGoneC, SiftKeyPlanC, SiftKeySubStateC,
    SiftPatchedPartContribC, SiftScopeCubeAccC, SiftScopeDirtyC, SiftScopeGranRangeC,
    SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeMetaC, SiftScopePairMapC,
    SiftScopePartContribBlobHdrC, SiftScopeSectionC, SiftScopeShapeC, SiftScopeSubLossC,
    sift_f2a_bytes_view, sift_f2a_call_dset_gone, sift_f2a_phase_visit_repair_plan,
    sift_f2a_plan_drops_part_local, sift_f2a_scope_node_at, sift_f2a_scope_node_part_id,
};
use crate::f2a_cube_ffi::cube::{scube_merge_inner, sift_rs_f2a_smonth_merge, sift_smonth_sort};
use crate::f2a_cube_ffi::dayblock::{sift_rs_f2a_sday_merge, sift_sday_sort};
use crate::f2a_cube_ffi::dirty::{
    sift_rs_f2a_scope_sub_state_init, sift_scope_sub_state_free, sub_loss_any,
};
use crate::f2a_cube_ffi::dirty_sub::{
    sift_rs_f2a_scope_sub_gran_into, sift_rs_f2a_scope_subtract_key,
};
use crate::f2a_cube_ffi::native_v3_read::sift_rs_f2a_v3_contrib_entry_at;
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_node_refs;
use crate::f2a_cube_ffi::part_contrib_codec::{
    sift_rs_f2a_pcontrib_encode, sift_rs_f2a_pcontrib_fold_blob,
};
use crate::f2a_cube_ffi::{palloc, pfree};

pub(crate) mod plan;

pub use plan::{
    sift_psub_free, sift_rs_f2a_psub_add_many, sift_rs_f2a_psub_begin, sift_rs_f2a_psub_finish,
    sift_rs_f2a_psub_sub, sift_rs_f2a_psub_sub_many, sift_rs_f2a_scope_add_gran_into,
    sift_rs_f2a_scope_sub_dsets_exact,
};

#[inline]
fn is_part_aligned(m: *const SiftScopeMetaC) -> bool {
    if m.is_null() {
        return false;
    }
    // SAFETY: `m` is non-null.
    let mr = unsafe { &*m };
    if mr.hdr.version == SIFT_SCOPE_META_VER_V3
        && (mr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0
        && mr.part_dir.len >= size_of::<crate::f2a_cube_ffi::abi::ScopeRootV3C>() as u64
    {
        return true;
    }
    (mr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0
        && mr.part_owner.len == u64::from(mr.hdr.nparts) * 8
}

#[inline]
const fn shape_needs_pcontrib(shape: SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}

#[inline]
fn gran_in_ranges(retired: &[SiftScopeGranRangeC], gidx: u32) -> bool {
    for r in retired {
        if gidx >= r.lo && gidx < r.hi {
            return true;
        }
    }
    false
}

unsafe fn count_dirty_granules(
    old: *const SiftScopeMetaC,
    p: &SiftKeyPlanC,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    if p.old.is_null() || p.dirty_node.is_null() {
        return Ok(0);
    }
    // SAFETY: `p.old` is non-null.
    let (l1_first, l1_count) = unsafe { ((*p.old).l1_first, (*p.old).l1_count) };
    let mut total = 0u64;
    for i in 0..l1_count {
        // SAFETY: `i < l1_count`.
        let dn = unsafe { *p.dirty_node.add(i as usize) };
        let mask = if !p.dirty_refs.is_null() {
            // SAFETY: `i < l1_count`.
            unsafe { *p.dirty_refs.add(i as usize) }
        } else {
            0
        };
        if !dn && mask == 0 {
            continue;
        }
        // SAFETY: reads L1 node.
        let nd = unsafe {
            crate::f2a_cube_ffi::scope_node_at_val(old.cast::<c_void>(), l1_first + i, err)?
        };
        total += if dn {
            u64::from(nd.nrefs)
        } else {
            u64::from(mask.count_ones())
        };
    }
    Ok(total)
}

unsafe fn restore_dirty_masks(
    p: &mut SiftKeyPlanC,
    saved_node: &[bool],
    saved_refs: Option<&[u64]>,
) {
    // SAFETY: copies saved dirty node flags back.
    unsafe { ptr::copy_nonoverlapping(saved_node.as_ptr(), p.dirty_node, saved_node.len()) };
    if !p.dirty_refs.is_null()
        && let Some(sr) = saved_refs
    {
        // SAFETY: copies saved dirty ref bitmasks back.
        unsafe { ptr::copy_nonoverlapping(sr.as_ptr(), p.dirty_refs, sr.len()) };
    }
}

unsafe fn estimate_part_local(
    old: *const SiftScopeMetaC,
    p: &SiftKeyPlanC,
    retired: &[SiftScopeGranRangeC],
    part_live_out: &mut u64,
    ncold_out: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `p.old` is non-null.
    let (l1_first, n) = unsafe { ((*p.old).l1_first, (*p.old).l1_count) };
    if !is_part_aligned(old) || n == 0 {
        return Ok(false);
    }
    let mut node_pids = vec![0u64; n as usize];
    let mut dparts: Vec<u64> = Vec::new();
    for i in 0..n {
        // SAFETY: reads L1 node.
        let nd = unsafe {
            crate::f2a_cube_ffi::scope_node_at_val(old.cast::<c_void>(), l1_first + i, err)?
        };
        let mut pid = 0u64;
        // SAFETY: gets partition id.
        let st = unsafe { sift_f2a_scope_node_part_id(old.cast::<c_void>(), &nd, &mut pid, err) };
        if !st.is_ok() {
            return Err(st);
        }
        if pid == 0 {
            return Ok(false);
        }
        node_pids[i as usize] = pid;
        // SAFETY: `i < n`.
        let dn = unsafe { *p.dirty_node.add(i as usize) };
        let dr = !p.dirty_refs.is_null() && {
            // SAFETY: `i < n`.
            unsafe { *p.dirty_refs.add(i as usize) != 0 }
        };
        if dn || dr {
            dparts.push(pid);
        }
    }
    if dparts.is_empty() {
        return Ok(false);
    }
    dparts.sort_unstable();
    dparts.dedup();
    let mut ncold = 0u32;
    let mut part_live = 0u64;
    for i in 0..n {
        if dparts.binary_search(&node_pids[i as usize]).is_err() {
            ncold += 1;
            continue;
        }
        // SAFETY: reads L1 node.
        let nd = unsafe {
            crate::f2a_cube_ffi::scope_node_at_val(old.cast::<c_void>(), l1_first + i, err)?
        };
        if retired.is_empty() {
            part_live += u64::from(nd.nrefs);
        } else {
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut nr = 0u32;
            // SAFETY: reads node refs.
            let st =
                unsafe { sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut nr, err) };
            if !st.is_ok() {
                return Err(st);
            }
            for &gref in refs.iter().take(nd.nrefs as usize) {
                if !gran_in_ranges(retired, gref.global_granule_idx) {
                    part_live += 1;
                }
            }
        }
    }
    *part_live_out = part_live;
    *ncold_out = ncold;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
unsafe fn plan_meas_only_repair(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *const SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const c_void,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftKeyPlanC,
    sub_granules: *mut u64,
    exact_grans: u64,
    exact_live: u64,
    after_part_grans: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` and `p->old` are valid.
    let pr = unsafe { &mut *p };
    // SAFETY: `pr.old` is non-null.
    let n = unsafe { (*pr.old).l1_count } as usize;
    // SAFETY: snapshots dirty masks.
    let saved_node = unsafe { core::slice::from_raw_parts(pr.dirty_node, n) }.to_vec();
    let saved_refs = if !pr.dirty_refs.is_null() {
        // SAFETY: `dirty_refs` has `n` elements.
        Some(unsafe { core::slice::from_raw_parts(pr.dirty_refs, n) }.to_vec())
    } else {
        None
    };
    let ret_slice = if nretired > 0 && !retired.is_null() {
        // SAFETY: `retired` has `nretired` elements.
        unsafe { core::slice::from_raw_parts(retired, nretired as usize) }
    } else {
        &[]
    };
    let mut part_live = 0u64;
    let mut ncold = 0u32;
    // SAFETY: estimates partition-local rebuild cost.
    let part_ok =
        match unsafe { estimate_part_local(old, pr, ret_slice, &mut part_live, &mut ncold, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let part_feasible = part_ok && (ncold > 0 || nretired > 0);
    let part_cost = if part_feasible { part_live } else { u64::MAX };
    let sub_cost = exact_grans + exact_live;
    let mut try_repair = |force_part: Option<bool>| -> Result<bool, SiftStatus> {
        let mut ok = false;
        let st = match force_part {
            // SAFETY: tries part-local repair.
            Some(force) => unsafe {
                sift_f2a_plan_drops_part_local(old, spec, p, force, &mut ok, err)
            },
            // SAFETY: tries exact subtraction.
            None => unsafe {
                sift_rs_f2a_scope_subtract_key(
                    old,
                    spec,
                    pm,
                    dirty,
                    src,
                    retired,
                    nretired,
                    p,
                    sub_granules,
                    &mut ok,
                    err,
                )
            },
        };
        if !st.is_ok() {
            return Err(st);
        }
        if !ok {
            // SAFETY: restores masks.
            unsafe { restore_dirty_masks(pr, &saved_node, saved_refs.as_deref()) };
        } else {
            // SAFETY: counts remaining dirty granules.
            *after_part_grans = unsafe { count_dirty_granules(old, pr, err)? };
        }
        Ok(ok)
    };

    let mut solved = false;
    let res: Result<(), SiftStatus> = (|| {
        if part_cost <= sub_cost {
            solved = try_repair(Some(nretired > 0))?;
            if !solved {
                solved = try_repair(None)?;
            }
            if !solved && nretired == 0 {
                solved = try_repair(Some(true))?;
            }
        } else {
            solved = try_repair(None)?;
            if !solved {
                solved = try_repair(Some(true))?;
            }
        }
        Ok(())
    })();
    if let Err(st) = res {
        return st;
    }
    if !solved {
        for i in 0..n {
            // SAFETY: marks every node dirty (key-wide fallback).
            unsafe {
                *pr.dirty_node.add(i) = true;
                if !pr.dirty_refs.is_null() {
                    *pr.dirty_refs.add(i) = 0;
                }
            }
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_plan_key_repair`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_plan_key_repair(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *const SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const c_void,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftKeyPlanC,
    sub_granules: *mut u64,
    exact_grans_out: *mut u64,
    after_part_grans_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `old` and `p` are valid.
    let (oldr, pr) = unsafe { (&*old, &mut *p) };
    if pr.old.is_null() || pr.dirty_node.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `pr.old` is non-null.
    let (l1_first, l1_count) = unsafe { ((*pr.old).l1_first, (*pr.old).l1_count) };
    let ret_slice = if nretired > 0 && !retired.is_null() {
        // SAFETY: `retired` has `nretired` entries.
        unsafe { core::slice::from_raw_parts(retired, nretired as usize) }
    } else {
        &[]
    };
    let mut ndirty_nodes = 0u32;
    let mut any_partial = false;
    let mut exact_grans = 0u64;
    let mut exact_live = 0u64;
    for i in 0..l1_count {
        // SAFETY: `i < l1_count`.
        let dn = unsafe { *pr.dirty_node.add(i as usize) };
        let mask = if !pr.dirty_refs.is_null() {
            // SAFETY: `i < l1_count`.
            unsafe { *pr.dirty_refs.add(i as usize) }
        } else {
            0
        };
        if dn {
            ndirty_nodes += 1;
        }
        if !dn && mask != 0 {
            any_partial = true;
        }
        if !dn && mask == 0 {
            continue;
        }
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        crate::try_status!(unsafe {
            sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut nd, err)
        });
        let g = if dn {
            u64::from(nd.nrefs)
        } else {
            u64::from(mask.count_ones())
        };
        exact_grans += g;
        if ret_slice.is_empty() {
            exact_live += g;
        } else {
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut nr = 0u32;
            // SAFETY: reads node refs.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut nr, err)
            });
            for (q, &gref) in refs.iter().take(nd.nrefs as usize).enumerate() {
                if (dn || (mask & (1u64 << q)) != 0)
                    && !gran_in_ranges(ret_slice, gref.global_granule_idx)
                {
                    exact_live += 1;
                }
            }
        }
    }
    let mut after_part_grans = exact_grans;
    if (oldr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 {
        if (ndirty_nodes > 0 || any_partial) && ndirty_nodes < l1_count {
            // SAFETY: runs cost-based meas-only repair planner.
            crate::try_status!(unsafe {
                plan_meas_only_repair(
                    old,
                    spec,
                    pm,
                    dirty,
                    src,
                    retired,
                    nretired,
                    p,
                    sub_granules,
                    exact_grans,
                    exact_live,
                    &mut after_part_grans,
                    err,
                )
            });
        } else if ndirty_nodes == l1_count && ndirty_nodes > 0 {
            let mut dummy = false;
            // SAFETY: tries part-local drops when all nodes are dirty.
            crate::try_status!(unsafe {
                sift_f2a_plan_drops_part_local(old, spec, p, true, &mut dummy, err)
            });
        }
    }
    // SAFETY: writes output metrics.
    unsafe {
        *exact_grans_out = exact_grans;
        *after_part_grans_out = after_part_grans;
    }
    SiftStatus::Ok
}

unsafe extern "C" fn dirty_has_cb(
    arg: *const c_void,
    _d: u32,
    id: i64,
    _month: i32,
    _part_id: u64,
) -> bool {
    // SAFETY: `arg` points to a valid `SiftScopeDirtyC`.
    let dr = unsafe { &*arg.cast::<SiftScopeDirtyC>() };
    if dr.nmembers == 0 || dr.members.is_null() {
        return false;
    }
    // SAFETY: `dr.members` has `dr.nmembers` sorted entries.
    let s = unsafe { core::slice::from_raw_parts(dr.members, dr.nmembers as usize) };
    s.binary_search(&id).is_ok()
}

/// C-ABI export for `sift_dset_gone_dirty`.
///
/// # Safety
/// `dirty` must remain valid for the lifetime of the returned `SiftDsetGoneC`.
pub unsafe extern "C" fn sift_dset_gone_dirty(dirty: *const SiftScopeDirtyC) -> SiftDsetGoneC {
    SiftDsetGoneC {
        fn_ptr: dirty_has_cb,
        arg: dirty.cast::<c_void>(),
    }
}

unsafe fn sub_cube_dsets_exact(
    dst: *mut SiftScopeCubeAccC,
    gone: *const SiftDsetGoneC,
    month: i32,
    part_id: u64,
    loss: &mut SiftScopeSubLossC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if loss.dsets == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `dst` is valid.
    let dr = unsafe { &mut *dst };
    for d in 0..u32::from(dr.shape.ndsets) {
        if ((loss.dsets >> d) & 1) == 0 {
            continue;
        }
        let ds = dr.dset[d as usize];
        if ds.is_null() {
            loss.dsets &= !(1u32 << d);
            continue;
        }
        // SAFETY: `ds` is non-null.
        let dsr = unsafe { &mut *ds };
        if dsr.overflow {
            continue;
        }
        let mut w = 0u32;
        for i in 0..dsr.n {
            // SAFETY: `i < dsr.n`.
            let id = unsafe { *dsr.ids.add(i as usize) };
            let mut is_gone = false;
            // SAFETY: calls `gone->fn` inside `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                sift_f2a_call_dset_gone(gone, d, id, month, part_id, &mut is_gone, err)
            });
            if !is_gone {
                // SAFETY: `w <= i < dsr.n`.
                unsafe { *dsr.ids.add(w as usize) = id };
                w += 1;
            }
        }
        dsr.sorted = if dsr.sorted == dsr.n {
            w
        } else {
            dsr.sorted.min(w)
        };
        dsr.n = w;
        loss.dsets &= !(1u32 << d);
    }
    SiftStatus::Ok
}
