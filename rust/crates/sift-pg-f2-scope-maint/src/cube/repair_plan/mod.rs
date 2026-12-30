use crate::f2::cube::abi::{
    SIFT_SCOPE_L1_CAP, SIFT_SCOPE_META_VER_V3, SIFT_SCOPE_NO_MONTH, SIFT_SMETA_L1_MEAS_ONLY,
    SIFT_SMETA_NATIVE_V3, SIFT_SMETA_PART_ALIGNED, SiftCubeKeyPlanC, SiftDsetGoneC,
    SiftKeySubStateC, SiftPatchedPartContribC, SiftScopeCubeAccC, SiftScopeDirtyC,
    SiftScopeGranRangeC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeMetaC, SiftScopePairMapC,
    SiftScopePartContribBlobHdrC, SiftScopeSectionC, SiftScopeShapeC, SiftScopeSubLossC,
    sift_f2a_bytes_view, sift_f2a_call_dset_gone, sift_f2a_phase_visit_repair_plan,
    sift_f2a_plan_drops_part_local, sift_f2a_scope_node_at, sift_f2a_scope_node_part_id,
};
use crate::f2::cube::cube::{scube_merge_inner, sift_rs_f2a_smonth_merge, sift_smonth_sort};
use crate::f2::cube::dayblock::{sift_rs_f2a_sday_merge, sift_sday_sort};
use crate::f2::cube::dirty::{
    sift_rs_f2a_scope_sub_state_init, sift_scope_sub_state_free, sub_loss_any,
};
use crate::f2::cube::dirty_sub::{sift_rs_f2a_scope_sub_gran_into, sift_rs_f2a_scope_subtract_key};
use crate::f2::cube::native_v3_read::sift_rs_f2a_v3_contrib_entry_at;
use crate::f2::cube::object::sift_rs_f2a_scope_node_refs;
use crate::f2::cube::part_contrib_codec::{
    sift_rs_f2a_pcontrib_encode, sift_rs_f2a_pcontrib_fold_blob,
};
use crate::f2::cube::{palloc, pfree};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
pub mod plan;
pub(crate) use plan::{sift_psub_free, sift_rs_f2a_psub_finish};
pub use plan::{
    sift_rs_f2a_psub_add_many, sift_rs_f2a_psub_begin, sift_rs_f2a_psub_sub,
    sift_rs_f2a_psub_sub_many, sift_rs_f2a_scope_add_gran_into, sift_rs_f2a_scope_sub_dsets_exact,
};
#[inline]
fn is_part_aligned(m: *const SiftScopeMetaC) -> bool {
    if m.is_null() {
        return false;
    }
    let mr = unsafe { &*m };
    if mr.hdr.version == SIFT_SCOPE_META_VER_V3
        && (mr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0
        && mr.part_dir.len >= size_of::<crate::f2::cube::abi::ScopeRootV3C>() as u64
    {
        return true;
    }
    (mr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0
        && mr.part_owner.len == u64::from(mr.hdr.nparts) * 8
}
use crate::f2::cube::dirty_sub::gran_in_ranges;
use crate::f2::cube::part_contrib::shape_needs_pcontrib;
unsafe fn count_dirty_granules(
    old: *const SiftScopeMetaC,
    p: &SiftCubeKeyPlanC,
) -> Result<u64, sift_host::SiftError> {
    if p.old.is_null() || p.dirty_node.is_null() {
        return Ok(0);
    }
    let (l1_first, l1_count) = unsafe { ((&*p.old).l1_first, (&*p.old).l1_count) };
    let mut total = 0u64;
    for i in 0..l1_count {
        let (dn, mask) = unsafe { p.node_dirt(i, l1_count) };
        if !dn && mask == 0 {
            continue;
        }
        let nd = unsafe { crate::f2::cube::scope_node_at_val(old, l1_first + i)? };
        total += if dn {
            u64::from(nd.nrefs)
        } else {
            u64::from(mask.count_ones())
        };
    }
    Ok(total)
}
fn restore_dirty_masks(p: &mut SiftCubeKeyPlanC, saved_node: &[bool], saved_refs: Option<&[u64]>) {
    unsafe { sift_pg_base::guard::write_slice(p.dirty_node, saved_node.as_ref()) };
    if !p.dirty_refs.is_null()
        && let Some(sr) = saved_refs
    {
        unsafe { sift_pg_base::guard::write_slice(p.dirty_refs, sr.as_ref()) };
    }
}
pub(super) unsafe fn dirty_parts(
    old: *const SiftScopeMetaC,
    p: &SiftCubeKeyPlanC,
) -> Result<Option<(Vec<u64>, Vec<u64>)>, sift_host::SiftError> {
    unsafe {
        let root = &*p.old;
        let mut node_pids = Vec::with_capacity(root.l1_count as usize);
        let mut dparts = Vec::new();
        for i in 0..root.l1_count {
            let nd = crate::f2::cube::scope_node_at_val(old, root.l1_first + i)?;
            let mut pid = 0;
            sift_f2a_scope_node_part_id(old, &nd, &mut pid)?;
            if pid == 0 {
                return Ok(None);
            }
            node_pids.push(pid);
            let (dirty, mask) = p.node_dirt(i, root.l1_count);
            if dirty || mask != 0 {
                dparts.push(pid);
            }
        }
        dparts.sort_unstable();
        dparts.dedup();
        Ok((!dparts.is_empty()).then_some((node_pids, dparts)))
    }
}
unsafe fn estimate_part_local(
    old: *const SiftScopeMetaC,
    p: &SiftCubeKeyPlanC,
    retired: &[SiftScopeGranRangeC],
    part_live_out: &mut u64,
    ncold_out: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (l1_first, n) = ((&*p.old).l1_first, (&*p.old).l1_count);
        if !is_part_aligned(old) || n == 0 {
            return Ok(false);
        }
        let Some((node_pids, dparts)) = dirty_parts(old, p)? else {
            return Ok(false);
        };
        let mut ncold = 0u32;
        let mut part_live = 0u64;
        for i in 0..n {
            if dparts.binary_search(&node_pids[i as usize]).is_err() {
                ncold += 1;
                continue;
            }
            let nd = crate::f2::cube::scope_node_at_val(old, l1_first + i)?;
            if retired.is_empty() {
                part_live += u64::from(nd.nrefs);
            } else {
                let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                let mut nr = 0u32;
                sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut nr)?;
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
}
unsafe fn plan_meas_only_repair(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftCubeKeyPlanC,
    sub_granules: *mut u64,
    exact_grans: u64,
    exact_live: u64,
    after_part_grans: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = &mut *p;
        let n = (&*pr.old).l1_count as usize;
        let saved_node = sift_pg_base::guard::opt_slice(pr.dirty_node, n).to_vec();
        let saved_refs = if !pr.dirty_refs.is_null() {
            Some(sift_pg_base::guard::opt_slice(pr.dirty_refs, n).to_vec())
        } else {
            None
        };
        let ret_slice = if nretired > 0 && !retired.is_null() {
            sift_pg_base::guard::opt_slice(retired, nretired as usize)
        } else {
            &[]
        };
        let mut part_live = 0u64;
        let mut ncold = 0u32;
        let part_ok = estimate_part_local(old, pr, ret_slice, &mut part_live, &mut ncold)?;
        let part_feasible = part_ok && (ncold > 0 || nretired > 0);
        let part_cost = if part_feasible { part_live } else { u64::MAX };
        let sub_cost = exact_grans + exact_live;
        let mut try_repair = |force_part: Option<bool>| -> Result<bool, sift_host::SiftError> {
            let mut ok = false;
            match force_part {
                Some(force) => sift_f2a_plan_drops_part_local(old, spec, &mut *p, force, &mut ok)?,
                None => sift_rs_f2a_scope_subtract_key(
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
                )?,
            }
            if !ok {
                restore_dirty_masks(pr, &saved_node, saved_refs.as_deref());
            } else {
                *after_part_grans = count_dirty_granules(old, pr)?;
            }
            Ok(ok)
        };
        let mut solved;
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
        if !solved {
            let dirty_node_s = sift_pg_base::guard::opt_slice_mut(pr.dirty_node, n);
            for i in 0..n {
                dirty_node_s[i] = true;
                if !pr.dirty_refs.is_null() {
                    pr.dirty_refs.add(i).write(0);
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_plan_key_repair(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftCubeKeyPlanC,
    sub_granules: *mut u64,
    exact_grans_out: &mut u64,
    after_part_grans_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (oldr, pr) = (&*old, &mut *p);
        if pr.old.is_null() || pr.dirty_node.is_null() {
            return Ok(());
        }
        let (l1_first, l1_count) = ((&*pr.old).l1_first, (&*pr.old).l1_count);
        let ret_slice = if nretired > 0 && !retired.is_null() {
            sift_pg_base::guard::opt_slice(retired, nretired as usize)
        } else {
            &[]
        };
        let mut ndirty_nodes = 0u32;
        let mut any_partial = false;
        let mut exact_grans = 0u64;
        let mut exact_live = 0u64;
        for i in 0..l1_count {
            let (dn, mask) = pr.node_dirt(i, l1_count);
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
            sift_f2a_scope_node_at(old, l1_first + i, &mut nd)?;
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
                sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut nr)?;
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
                )?;
            } else if ndirty_nodes == l1_count && ndirty_nodes > 0 {
                let mut dummy = false;
                sift_f2a_plan_drops_part_local(old, spec, &mut *p, true, &mut dummy)?;
            }
        }
        *exact_grans_out = exact_grans;
        *after_part_grans_out = after_part_grans;
        Ok(())
    }
}
unsafe extern "C" fn dirty_has_cb(
    arg: *const c_void,
    _d: u32,
    id: i64,
    _month: i32,
    _part_id: u64,
) -> bool {
    let dr = unsafe { &*arg.cast::<SiftScopeDirtyC>() };
    if dr.nmembers == 0 || dr.members.is_null() {
        return false;
    }
    let s = unsafe { sift_pg_base::guard::opt_slice(dr.members, dr.nmembers as usize) };
    s.binary_search(&id).is_ok()
}
pub unsafe fn sift_dset_gone_dirty(dirty: *const SiftScopeDirtyC) -> SiftDsetGoneC {
    SiftDsetGoneC {
        fn_ptr: dirty_has_cb,
        arg: dirty.cast(),
    }
}
unsafe fn sub_cube_dsets_exact(
    dr: &mut SiftScopeCubeAccC,
    gone: *const SiftDsetGoneC,
    month: i32,
    part_id: u64,
    loss: &mut SiftScopeSubLossC,
) -> Result<(), sift_host::SiftError> {
    if loss.dsets == 0 {
        return Ok(());
    }
    for d in 0..u32::from(dr.shape.ndsets) {
        if ((loss.dsets >> d) & 1) == 0 {
            continue;
        }
        let ds = dr.dset[d as usize];
        if ds.is_null() {
            loss.dsets &= !(1u32 << d);
            continue;
        }
        let dsr = unsafe { &mut *ds };
        if dsr.overflow {
            continue;
        }
        let mut w = 0u32;
        for i in 0..dsr.n {
            let id =
                unsafe { sift_pg_base::guard::opt_slice(dsr.ids, (dsr.n) as usize)[i as usize] };
            let mut is_gone = false;
            unsafe { sift_f2a_call_dset_gone(gone, d, id, month, part_id, &mut is_gone) }?;
            if !is_gone {
                unsafe {
                    sift_pg_base::guard::opt_slice_mut(dsr.ids, (dsr.n) as usize)[w as usize] = id
                };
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
    Ok(())
}
