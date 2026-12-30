use super::*;
use sift_pg_base::zero::FromZeros;

#[derive(Default)]
struct SubLosses {
    all: SiftScopeSubLossC,
    mo: SiftScopeSubLossC,
    day: SiftScopeSubLossC,
    ex: SiftScopeSubLossC,
    time_all: bool,
    time_mo: bool,
    time_day: bool,
    time_ex: bool,
}

struct RepairCubeGuard(SiftScopeCubeAccC);
impl Drop for RepairCubeGuard {
    fn drop(&mut self) {
        unsafe { sift_scube_free(&mut self.0) };
    }
}

struct SubStateGuard(SiftKeySubStateC);
impl Drop for SubStateGuard {
    fn drop(&mut self) {
        unsafe { sift_scope_sub_state_free(&mut self.0) };
    }
}

unsafe fn sub_gran_checked(
    l2: *mut SiftKeySubStateC,
    src: *const SiftKeySubStateC,
    losses: &mut SubLosses,
    exact: &mut bool,
) -> Result<(), SiftError> {
    let mut sok = false;
    unsafe {
        sift_rs_f2a_scope_sub_gran_into(
            l2,
            &*src,
            &mut losses.all,
            &mut losses.time_all,
            &mut losses.mo,
            &mut losses.time_mo,
            &mut losses.day,
            &mut losses.time_day,
            &mut losses.ex,
            &mut losses.time_ex,
            true,
            &mut sok,
        )
    }?;
    if !sok {
        *exact = false;
    }
    Ok(())
}

unsafe fn repair_l2_from_slices(
    old: *const SiftScopeMetaC,
    p: &SiftCubeKeyPlanC,
    l2: *mut SiftKeySubStateC,
    loss_all: &SiftScopeSubLossC,
    loss_mo: &SiftScopeSubLossC,
) -> Result<bool, SiftError> {
    unsafe {
        let need_all = sub_loss_any_group(loss_all);
        let need_mo = sub_loss_any_group(loss_mo);
        if !need_all && !need_mo {
            return Ok(true);
        }
        let l2r = &mut *l2;
        if l2r.has_time || l2r.dual_excl {
            return Ok(false);
        }
        let mut repair = RepairCubeGuard(FromZeros::new_zeroed());
        scube_init_inner(&raw mut repair.0, l2r.shape)?;
        let mut seen = mm_zero();
        let mut exact = true;
        let (l1_first, l1_count) = ((*p.old).l1_first, (*p.old).l1_count);
        let dirty_nodes = sift_pg_base::guard::opt_slice(p.dirty_node, l1_count as usize);
        let dirty_refs = sift_pg_base::guard::opt_slice(p.dirty_refs, l1_count as usize);
        for i in 0..l1_count {
            if !exact {
                break;
            }
            if dirty_nodes.get(i as usize).copied().unwrap_or(false) {
                continue;
            }
            let mask = dirty_refs.get(i as usize).copied().unwrap_or(0);
            let mut node = SiftScopeL1NodeC::default();
            sift_f2a_scope_node_at(old, l1_first + i, &mut node)?;
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut nr = 0u32;
            sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr)?;
            for (j, &gref) in refs.iter().take(node.nrefs as usize).enumerate() {
                if !exact {
                    break;
                }
                if (mask & (1u64 << j)) != 0 {
                    continue;
                }
                if gref.slice_id >= SIFT_SCOPE_INLINE_SCAN {
                    exact = false;
                    break;
                }
                let mut cube = SiftScopeCubeAccC::default();
                let mut ok = false;
                sift_f2a_scope_slice_cube_needs(
                    old,
                    gref.slice_id,
                    true,
                    true,
                    &raw mut cube,
                    &mut ok,
                )?;
                exact = ok;
                if exact {
                    sift_scope_fold_repair(
                        &mut repair.0,
                        &raw mut cube,
                        &mut l2r.all,
                        loss_all,
                        &mut seen,
                    );
                    sift_scube_free(&raw mut cube);
                }
            }
        }
        if exact {
            sift_scope_apply_repair(&mut l2r.all, &mut repair.0, loss_all, seen);
        }
        Ok(exact)
    }
}

unsafe extern "C" fn never_gone_cb(
    _arg: *const c_void,
    _d: u32,
    _id: i64,
    _month: i32,
    _part_id: u64,
) -> bool {
    false
}

pub(crate) unsafe fn sift_rs_f2a_scope_subtract_key(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftCubeKeyPlanC,
    sub_granules: *mut u64,
    exact_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *exact_out = false;
        let pr = &mut *p;
        let ord = crate::f2::cube::resolve_root_ord(old, pr.old, pr.old_ord)?;
        if ord == u32::MAX {
            return Ok(());
        }
        let mut l2: SiftKeySubStateC = FromZeros::new_zeroed();
        let lok = sift_rs_f2a_scope_load_l2_state(old, pr.old, ord, &raw mut l2)?;
        if !lok {
            return Ok(());
        }
        let l2 = &mut l2;
        let (mut spec_shape, mut old_src) = (SiftScopeShapeC::default(), ptr::null());
        let mut bin_cut: *const [f64; 2] = ptr::null();
        let mut retired_lossless = false;
        if !spec.is_null() {
            sift_f2a_spec_sub_info(
                spec,
                &mut spec_shape,
                &mut old_src,
                &mut bin_cut,
                &mut retired_lossless,
            );
        }
        let lossless_ret = nretired > 0 && !spec.is_null() && retired_lossless && dirty.is_null();
        let by_dirty = sift_dset_gone_dirty(dirty);
        let never_gone = SiftDsetGoneC {
            fn_ptr: never_gone_cb,
            arg: ptr::null(),
        };
        let gone: *const SiftDsetGoneC = if nretired == 0 && !dirty.is_null() {
            &by_dirty
        } else if lossless_ret {
            &never_gone
        } else {
            ptr::null()
        };
        let ret_slice = if nretired > 0 && !retired.is_null() {
            sift_pg_base::guard::opt_slice(retired, nretired as usize)
        } else {
            &[]
        };
        let mut psub = ptr::null_mut();
        if let Err(e) = sift_rs_f2a_psub_begin(old, &*p, ord, &*l2, &mut psub) {
            sift_scope_sub_state_free(l2);
            return Err(e);
        }
        let (l1_first, l1_count) = ((*pr.old).l1_first, (*pr.old).l1_count);
        let mut patched: *mut SiftKeyNodeRecC = ptr::null_mut();
        let mut widened: Vec<bool> = Vec::new();
        if !pr.dirty_refs.is_null() {
            patched = palloc(
                (l1_count as usize).max(1) * size_of::<SiftKeyNodeRecC>(),
                true,
            )
            .cast::<SiftKeyNodeRecC>();
            widened = vec![false; l1_count as usize];
        }
        let mut losses = SubLosses::default();
        let (mut exact, mut any_patched) = (true, false);
        let l2_shape = l2.shape;
        let collect_one = |node: &SiftScopeL1NodeC,
                           gref: SiftScopeGranRefC|
         -> Result<Option<SubStateGuard>, SiftError> {
            let mut g = SubStateGuard(SiftKeySubStateC {
                shape: l2_shape,
                ..SiftKeySubStateC::default()
            });
            if collect_granule_contrib(
                old,
                spec,
                node,
                dirty,
                pm,
                src,
                ret_slice,
                gref,
                pr.key,
                &raw mut g.0,
                sub_granules,
            )? {
                Ok(Some(g))
            } else {
                Ok(None)
            }
        };
        let run_res = (|| -> Result<(), SiftError> {
            let dirty_node_s =
                sift_pg_base::guard::opt_slice_mut(pr.dirty_node, (l1_count) as usize);
            for i in 0..l1_count {
                if !exact {
                    break;
                }
                let (all_dirty, mask) = pr.node_dirt(i);
                if !all_dirty && mask == 0 {
                    continue;
                }
                let mut node = SiftScopeL1NodeC::default();
                sift_f2a_scope_node_at(old, l1_first + i, &mut node)?;
                if all_dirty
                    && (shape_equal_ref(&l2.shape, &l2.l1_sh)
                        || (node.flags & SIFT_L1_FULL_SHAPE) != 0)
                {
                    let nsh = if (node.flags & SIFT_L1_FULL_SHAPE) != 0 {
                        l2.shape
                    } else {
                        l2.l1_sh
                    };
                    let mut node_st = SubStateGuard(FromZeros::new_zeroed());
                    sift_rs_f2a_scope_sub_state_init(
                        &raw mut node_st.0,
                        nsh,
                        l2.has_time,
                        l2.dual_excl,
                        l2.null_filt,
                    )?;
                    sift_scube_free(&mut node_st.0.all);
                    let mut lok2 = false;
                    sift_rs_f2a_scope_load_l1_node_state(
                        old,
                        &node,
                        nsh,
                        l2.dual_excl,
                        &mut node_st.0.all,
                        &mut node_st.0.months,
                        &mut node_st.0.days,
                        &mut node_st.0,
                        &mut lok2,
                    )?;
                    if !lok2 {
                        exact = false;
                    }
                    if exact && !psub.is_null() {
                        let mut pid = 0u64;
                        sift_f2a_scope_node_part_id(old, &node, &mut pid)?;
                        let mut pok = false;
                        sift_rs_f2a_psub_sub(psub, pid, &node_st.0, &mut pok)?;
                        if !pok {
                            exact = false;
                        }
                    }
                    if exact {
                        sub_gran_checked(l2, &node_st.0, &mut losses, &mut exact)?;
                    }
                    continue;
                }
                let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                let mut nr = 0u32;
                sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr)?;
                let mut grans: Vec<SubStateGuard> = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
                for (q, &gref) in refs.iter().take(node.nrefs as usize).enumerate() {
                    if !exact {
                        break;
                    }
                    if !all_dirty && (mask & (1u64 << q)) == 0 {
                        continue;
                    }
                    match collect_one(&node, gref)? {
                        Some(g) => grans.push(g),
                        None => exact = false,
                    }
                }
                if exact && !all_dirty {
                    let raw_grans: Vec<SiftKeySubStateC> = grans.iter().map(|g| g.0).collect();
                    let mut pok = false;
                    sift_rs_f2a_scope_patch_node(
                        old,
                        &node,
                        mask,
                        raw_grans.as_ptr(),
                        raw_grans.len() as u32,
                        ptr::null(),
                        ptr::null(),
                        l2.l1_sh,
                        l2.has_time,
                        l2.dual_excl,
                        patched.add(i as usize),
                        &mut widened[i as usize],
                        &mut pok,
                    )?;
                    if pok {
                        any_patched = true;
                    } else if l1_count == 1 {
                        exact = false;
                    } else {
                        for (q, &gref) in refs.iter().take(node.nrefs as usize).enumerate() {
                            if !exact {
                                break;
                            }
                            if (mask & (1u64 << q)) != 0 {
                                continue;
                            }
                            match collect_one(&node, gref)? {
                                Some(g) => grans.push(g),
                                None => exact = false,
                            }
                        }
                        if exact {
                            dirty_node_s[i as usize] = true;
                            *pr.dirty_refs.add(i as usize) = 0;
                        }
                    }
                }
                if exact && !psub.is_null() && !grans.is_empty() {
                    let raw_grans: Vec<SiftKeySubStateC> = grans.iter().map(|g| g.0).collect();
                    let mut pid = 0u64;
                    sift_f2a_scope_node_part_id(old, &node, &mut pid)?;
                    let mut pok = false;
                    sift_rs_f2a_psub_sub_many(
                        psub,
                        pid,
                        raw_grans.as_ptr(),
                        raw_grans.len() as u32,
                        &mut pok,
                    )?;
                    if !pok {
                        exact = false;
                    }
                }
                for g in &grans {
                    if exact {
                        sub_gran_checked(l2, &g.0, &mut losses, &mut exact)?;
                    }
                }
            }
            if exact && losses.time_all && !widened.is_empty() {
                let patched_s = sift_pg_base::guard::opt_slice_mut(patched, (l1_count) as usize);
                let dirty_refs_s =
                    sift_pg_base::guard::opt_slice_mut(pr.dirty_refs, (l1_count) as usize);
                let dirty_node_s =
                    sift_pg_base::guard::opt_slice_mut(pr.dirty_node, (l1_count) as usize);
                for i in 0..l1_count {
                    if !exact {
                        break;
                    }
                    let has_blk = widened[i as usize] && !patched_s[i as usize].block.is_null();
                    if !has_blk {
                        continue;
                    }
                    let mut node = SiftScopeL1NodeC::default();
                    sift_f2a_scope_node_at(old, l1_first + i, &mut node)?;
                    let mask = {
                        let pi = &mut patched_s[i as usize];
                        pfree(pi.block.cast_mut());
                        *pi = sift_pg_base::zero::FromZeros::new_zeroed();
                        dirty_refs_s[i as usize]
                    };
                    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                    let mut nr = 0u32;
                    sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr)?;
                    let mut node_pid = 0u64;
                    if !psub.is_null() {
                        sift_f2a_scope_node_part_id(old, &node, &mut node_pid)?;
                    }
                    for (q, &gref) in refs.iter().take(node.nrefs as usize).enumerate() {
                        if !exact {
                            break;
                        }
                        if (mask & (1u64 << q)) != 0 {
                            continue;
                        }
                        if let Some(g) = collect_one(&node, gref)? {
                            sub_gran_checked(l2, &g.0, &mut losses, &mut exact)?;
                            if exact {
                                let mut pok = false;
                                sift_rs_f2a_psub_sub(psub, node_pid, &g.0, &mut pok)?;
                                if !pok {
                                    exact = false;
                                }
                            }
                        } else {
                            exact = false;
                        }
                    }
                    if exact {
                        dirty_node_s[i as usize] = true;
                        dirty_refs_s[i as usize] = 0;
                    }
                }
            }
            if exact && !gone.is_null() {
                sift_rs_f2a_scope_sub_dsets_exact(
                    l2,
                    gone,
                    0,
                    &mut losses.all,
                    &mut losses.mo,
                    &mut losses.ex,
                )?;
            }
            if exact && lossless_ret {
                losses.all.dsets = 0;
                losses.all.groups = mm_zero();
                losses.mo.dsets = 0;
                losses.mo.groups = mm_zero();
                losses.ex.dsets = 0;
                losses.ex.groups = mm_zero();
            }
            if exact {
                exact = repair_l2_from_slices(old, pr, l2, &losses.all, &losses.mo)?;
            }
            if exact {
                sift_rs_f2a_scope_repair_l2_from_l1(
                    old,
                    p,
                    if any_patched { patched } else { ptr::null() },
                    l2,
                    &losses.all,
                    losses.time_all,
                    &losses.mo,
                    losses.time_mo,
                    &losses.day,
                    losses.time_day,
                    &losses.ex,
                    losses.time_ex,
                    &mut exact,
                )?;
            }
            if exact {
                sift_rs_f2a_psub_finish(psub.cast(), gone, l2, p, &mut exact)?;
            }
            Ok(())
        })();
        sift_psub_free(psub.cast());
        if run_res.is_ok() && exact {
            sift_scope_keep_l2(&mut *p, &mut *l2);
            if any_patched {
                pr.patched_nodes = patched;
            } else if !patched.is_null() {
                pfree(patched);
            }
        } else {
            sift_scope_sub_state_free(l2);
            if !patched.is_null() {
                let patched_s = sift_pg_base::guard::opt_slice(patched, l1_count as usize);
                for i in 0..(l1_count as usize) {
                    let blk = patched_s[i].block;
                    if !blk.is_null() {
                        pfree(blk.cast_mut());
                    }
                }
                pfree(patched);
            }
        }
        run_res?;
        *exact_out = exact;
        Ok(())
    }
}
