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
unsafe fn sub_gran_checked(
    l2: *mut SiftKeySubStateC,
    src: *const SiftKeySubStateC,
    losses: &mut SubLosses,
    exact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut sok = false;
        let st = unsafe {
            crate::status_of(
                err,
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
                ),
            )
        };
        if st.is_ok() && !sok {
            *exact = false;
        }
        st
    })
}
unsafe fn repair_l2_from_slices(
    old: *const SiftScopeMetaC,
    p: &SiftCubeKeyPlanC,
    l2: *mut SiftKeySubStateC,
    loss_all: &SiftScopeSubLossC,
    loss_mo: &SiftScopeSubLossC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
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
        let mut repair: SiftScopeCubeAccC = FromZeros::new_zeroed();
        crate::check_status(crate::status_of(
            err,
            scube_init_inner(&raw mut repair, l2r.shape),
        ))?;
        let repair = &mut repair;
        let mut seen = mm_zero();
        let mut exact = true;
        let (l1_first, l1_count) = ((*p.old).l1_first, (*p.old).l1_count);
        for i in 0..l1_count {
            if !exact {
                break;
            }
            if *p.dirty_node.add(i as usize) {
                continue;
            }
            let mask = if !p.dirty_refs.is_null() {
                *p.dirty_refs.add(i as usize)
            } else {
                0
            };
            let mut node = SiftScopeL1NodeC::default();
            let st = crate::status_of(err, sift_f2a_scope_node_at(old, l1_first + i, &mut node));
            if !st.is_ok() {
                sift_scube_free(repair);
                return Err(st);
            }
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut nr = 0u32;
            let st = crate::status_of(
                err,
                sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr),
            );
            if !st.is_ok() {
                sift_scube_free(repair);
                return Err(st);
            }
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
                let st = crate::status_of(
                    err,
                    sift_f2a_scope_slice_cube_needs(
                        old,
                        gref.slice_id,
                        true,
                        true,
                        &raw mut cube,
                        &mut ok,
                    ),
                );
                if !st.is_ok() {
                    sift_scube_free(repair);
                    return Err(st);
                }
                exact = ok;
                if exact {
                    sift_scope_fold_repair(
                        &mut *repair,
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
            sift_scope_apply_repair(&mut l2r.all, &mut *repair, loss_all, seen);
        }
        sift_scube_free(repair);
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
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let pr = {
            *exact_out = false;
            &mut *p
        };
        let ord = sift_pg_base::try_status!(
            value,
            crate::f2::cube::resolve_root_ord(old, pr.old, pr.old_ord, err)
        );
        if ord == u32::MAX {
            return SiftStatus::Ok;
        }
        let mut l2: SiftKeySubStateC = FromZeros::new_zeroed();
        let mut lok = false;
        let st = crate::status_of(
            &mut *err,
            sift_rs_f2a_scope_load_l2_state(old, pr.old, ord, &raw mut l2, &mut lok),
        );
        if !st.is_ok() || !lok {
            return st;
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
            core::slice::from_raw_parts(retired, nretired as usize)
        } else {
            &[]
        };
        let mut psub = ptr::null_mut();
        let st = crate::status_of(
            &mut *err,
            sift_rs_f2a_psub_begin(old, &*p, ord, &*l2, &mut psub),
        );
        if !st.is_ok() {
            sift_scope_sub_state_free(l2);
            return st;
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
        let mut status = SiftStatus::Ok;
        for i in 0..l1_count {
            if !exact || !status.is_ok() {
                break;
            }
            let all_dirty = *pr.dirty_node.add(i as usize);
            let mask = if !pr.dirty_refs.is_null() {
                *pr.dirty_refs.add(i as usize)
            } else {
                0
            };
            if !all_dirty && mask == 0 {
                continue;
            }
            let mut node = SiftScopeL1NodeC::default();
            status = crate::status_of(err, sift_f2a_scope_node_at(old, l1_first + i, &mut node));
            if !status.is_ok() {
                break;
            }
            if all_dirty
                && (shape_equal_ref(&l2.shape, &l2.l1_sh) || (node.flags & SIFT_L1_FULL_SHAPE) != 0)
            {
                let nsh = if (node.flags & SIFT_L1_FULL_SHAPE) != 0 {
                    l2.shape
                } else {
                    l2.l1_sh
                };
                let mut node_st: SiftKeySubStateC = FromZeros::new_zeroed();
                status = crate::status_of(
                    &mut *err,
                    sift_rs_f2a_scope_sub_state_init(
                        &raw mut node_st,
                        nsh,
                        l2.has_time,
                        l2.dual_excl,
                        l2.null_filt,
                    ),
                );
                if !status.is_ok() {
                    break;
                }
                let node_st = &mut node_st;
                sift_scube_free(&mut node_st.all);
                let mut lok2 = false;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_scope_load_l1_node_state(
                        old,
                        &node,
                        nsh,
                        l2.dual_excl,
                        &mut node_st.all,
                        &mut node_st.months,
                        &mut node_st.days,
                        node_st,
                        &mut lok2,
                    ),
                );
                if status.is_ok() && !lok2 {
                    exact = false;
                }
                if status.is_ok() && exact && !psub.is_null() {
                    let mut pid = 0u64;
                    status =
                        crate::status_of(err, sift_f2a_scope_node_part_id(old, &node, &mut pid));
                    if status.is_ok() {
                        let mut pok = false;
                        status = crate::status_of(
                            &mut *err,
                            sift_rs_f2a_psub_sub(psub, pid, node_st, &mut pok),
                        );
                        if status.is_ok() && !pok {
                            exact = false;
                        }
                    }
                }
                if status.is_ok() && exact {
                    status = crate::status_of(
                        &mut *err,
                        sub_gran_checked(l2, node_st, &mut losses, &mut exact),
                    );
                }
                sift_scope_sub_state_free(node_st);
                continue;
            }
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut nr = 0u32;
            status = crate::status_of(
                err,
                sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr),
            );
            if !status.is_ok() {
                break;
            }
            let collect_one =
                |gref: SiftScopeGranRefC| -> Result<Option<SiftKeySubStateC>, SiftStatus> {
                    let mut g = SiftKeySubStateC::default();
                    g.shape = l2.shape;
                    match collect_granule_contrib(
                        old,
                        spec,
                        &node,
                        dirty,
                        pm,
                        src,
                        ret_slice,
                        gref,
                        pr.key,
                        &raw mut g,
                        sub_granules,
                        &mut *err,
                    ) {
                        Ok(true) => Ok(Some(g)),
                        Ok(false) => {
                            sift_scope_sub_state_free(&raw mut g);
                            Ok(None)
                        }
                        Err(st) => {
                            sift_scope_sub_state_free(&raw mut g);
                            Err(st)
                        }
                    }
                };
            let mut grans: Vec<SiftKeySubStateC> = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
            for (q, &gref) in refs.iter().take(node.nrefs as usize).enumerate() {
                if !exact || !status.is_ok() {
                    break;
                }
                if !all_dirty && (mask & (1u64 << q)) == 0 {
                    continue;
                }
                match collect_one(gref) {
                    Ok(Some(g)) => grans.push(g),
                    Ok(None) => exact = false,
                    Err(st) => status = st,
                }
            }
            if status.is_ok() && exact && !all_dirty {
                let mut pok = false;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_scope_patch_node(
                        old,
                        &node,
                        mask,
                        grans.as_ptr(),
                        grans.len() as u32,
                        ptr::null(),
                        ptr::null(),
                        l2.l1_sh,
                        l2.has_time,
                        l2.dual_excl,
                        patched.add(i as usize),
                        &mut widened[i as usize],
                        &mut pok,
                    ),
                );
                if status.is_ok() {
                    if pok {
                        any_patched = true;
                    } else if l1_count == 1 {
                        exact = false;
                    } else {
                        for (q, &gref) in refs.iter().take(node.nrefs as usize).enumerate() {
                            if !exact || !status.is_ok() {
                                break;
                            }
                            if (mask & (1u64 << q)) != 0 {
                                continue;
                            }
                            match collect_one(gref) {
                                Ok(Some(g)) => grans.push(g),
                                Ok(None) => exact = false,
                                Err(st) => status = st,
                            }
                        }
                        if status.is_ok() && exact {
                            *pr.dirty_node.add(i as usize) = true;
                            *pr.dirty_refs.add(i as usize) = 0;
                        }
                    }
                }
            }
            if status.is_ok() && exact && !psub.is_null() && !grans.is_empty() {
                let mut pid = 0u64;
                status = crate::status_of(err, sift_f2a_scope_node_part_id(old, &node, &mut pid));
                if status.is_ok() {
                    let mut pok = false;
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_psub_sub_many(
                            psub,
                            pid,
                            grans.as_ptr(),
                            grans.len() as u32,
                            &mut pok,
                        ),
                    );
                    if status.is_ok() && !pok {
                        exact = false;
                    }
                }
            }
            for g in &mut grans {
                if status.is_ok() && exact {
                    status = crate::status_of(
                        &mut *err,
                        sub_gran_checked(l2, g, &mut losses, &mut exact),
                    );
                }
                sift_scope_sub_state_free(g);
            }
        }
        if status.is_ok() && exact && losses.time_all && !widened.is_empty() {
            for i in 0..l1_count {
                if !exact || !status.is_ok() {
                    break;
                }
                let has_blk =
                    widened[i as usize] && { !(*patched.add(i as usize)).block.is_null() };
                if !has_blk {
                    continue;
                }
                let mut node = SiftScopeL1NodeC::default();
                status =
                    crate::status_of(err, sift_f2a_scope_node_at(old, l1_first + i, &mut node));
                if !status.is_ok() {
                    break;
                }
                let mask = {
                    let pi = &mut *patched.add(i as usize);
                    pfree(pi.block.cast_mut());
                    ptr::write_bytes(pi, 0, 1);
                    *pr.dirty_refs.add(i as usize)
                };
                let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                let mut nr = 0u32;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr),
                );
                if !status.is_ok() {
                    break;
                }
                let mut node_pid = 0u64;
                if !psub.is_null() {
                    status = crate::status_of(
                        err,
                        sift_f2a_scope_node_part_id(old, &node, &mut node_pid),
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
                for (q, &gref) in refs.iter().take(node.nrefs as usize).enumerate() {
                    if !exact || !status.is_ok() {
                        break;
                    }
                    if (mask & (1u64 << q)) != 0 {
                        continue;
                    }
                    let mut g = SiftKeySubStateC::default();
                    g.shape = l2.shape;
                    let cg_res = collect_granule_contrib(
                        old,
                        spec,
                        &node,
                        dirty,
                        pm,
                        src,
                        ret_slice,
                        gref,
                        pr.key,
                        &raw mut g,
                        sub_granules,
                        &mut *err,
                    );
                    match cg_res {
                        Ok(true) => {
                            status = crate::status_of(
                                &mut *err,
                                sub_gran_checked(l2, &raw const g, &mut losses, &mut exact),
                            );
                            if status.is_ok() && exact {
                                let mut pok = false;
                                status = crate::status_of(
                                    &mut *err,
                                    sift_rs_f2a_psub_sub(psub, node_pid, &raw const g, &mut pok),
                                );
                                if status.is_ok() && !pok {
                                    exact = false;
                                }
                            }
                        }
                        Ok(false) => exact = false,
                        Err(st) => status = st,
                    }
                    sift_scope_sub_state_free(&raw mut g);
                }
                if status.is_ok() && exact {
                    *pr.dirty_node.add(i as usize) = true;
                    *pr.dirty_refs.add(i as usize) = 0;
                }
            }
        }
        if status.is_ok() && exact && !gone.is_null() {
            status = crate::status_of(
                &mut *err,
                sift_rs_f2a_scope_sub_dsets_exact(
                    l2,
                    gone,
                    0,
                    &mut losses.all,
                    &mut losses.mo,
                    &mut losses.ex,
                ),
            );
        }
        if status.is_ok() && exact && lossless_ret {
            losses.all.dsets = 0;
            losses.all.groups = mm_zero();
            losses.mo.dsets = 0;
            losses.mo.groups = mm_zero();
            losses.ex.dsets = 0;
            losses.ex.groups = mm_zero();
        }
        if status.is_ok() && exact {
            match repair_l2_from_slices(old, pr, l2, &losses.all, &losses.mo, &mut *err) {
                Ok(v) => exact = v,
                Err(st) => status = st,
            }
        }
        if status.is_ok() && exact {
            status = crate::status_of(
                &mut *err,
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
                ),
            );
        }
        if status.is_ok() && exact {
            status = crate::status_of(
                &mut *err,
                sift_rs_f2a_psub_finish(psub.cast(), gone, l2, p, &mut exact),
            );
        }
        sift_psub_free(psub.cast());
        if status.is_ok() && exact {
            sift_scope_keep_l2(&mut *p, &mut *l2);
            if any_patched {
                pr.patched_nodes = patched;
            } else if !patched.is_null() {
                pfree(patched);
            }
        } else {
            sift_scope_sub_state_free(l2);
            if !patched.is_null() {
                for i in 0..(l1_count as usize) {
                    let blk = (*patched.add(i)).block;
                    if !blk.is_null() {
                        pfree(blk.cast_mut());
                    }
                }
                pfree(patched);
            }
        }
        crate::try_status!(status);
        *exact_out = exact;
        SiftStatus::Ok
    })
}
