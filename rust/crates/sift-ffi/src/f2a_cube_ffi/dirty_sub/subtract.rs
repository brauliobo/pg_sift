use super::*;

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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sok = false;
    // SAFETY: subtracts `src` from `l2`.
    let st = unsafe {
        sift_rs_f2a_scope_sub_gran_into(
            l2,
            src,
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
            err,
        )
    };
    if st.is_ok() && !sok {
        *exact = false;
    }
    st
}

unsafe fn repair_l2_from_slices(
    old: *const SiftScopeMetaC,
    p: &SiftKeyPlanC,
    l2: *mut SiftKeySubStateC,
    loss_all: &SiftScopeSubLossC,
    loss_mo: &SiftScopeSubLossC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let need_all = sub_loss_any_group(loss_all);
    let need_mo = sub_loss_any_group(loss_mo);
    if !need_all && !need_mo {
        return Ok(true);
    }
    // SAFETY: `l2` is valid.
    let l2r = unsafe { &mut *l2 };
    if l2r.has_time || l2r.dual_excl {
        return Ok(false);
    }
    let mut repair = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: initializes `repair`.
    let st = unsafe { scube_init_inner(repair.as_mut_ptr(), l2r.shape, err) };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: `repair` is initialized.
    let repair = unsafe { repair.assume_init_mut() };
    let mut seen = mm_zero();
    let mut exact = true;
    // SAFETY: `p.old` is non-null.
    let (l1_first, l1_count) = unsafe { ((*p.old).l1_first, (*p.old).l1_count) };
    for i in 0..l1_count {
        if !exact {
            break;
        }
        // SAFETY: `i < l1_count`.
        if unsafe { *p.dirty_node.add(i as usize) } {
            continue;
        }
        let mask = if !p.dirty_refs.is_null() {
            // SAFETY: `i < l1_count`.
            unsafe { *p.dirty_refs.add(i as usize) }
        } else {
            0
        };
        let mut node = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        let st =
            unsafe { sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut node, err) };
        if !st.is_ok() {
            // SAFETY: frees `repair`.
            unsafe { sift_scube_free(repair) };
            return Err(st);
        }
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut nr = 0u32;
        // SAFETY: decodes node refs.
        let st =
            unsafe { sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr, err) };
        if !st.is_ok() {
            // SAFETY: frees `repair`.
            unsafe { sift_scube_free(repair) };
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
            let mut cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut ok = false;
            // SAFETY: reads L0 slice cube.
            let st = unsafe {
                sift_f2a_scope_slice_cube_needs(
                    old,
                    gref.slice_id,
                    true,
                    true,
                    cube.as_mut_ptr(),
                    &mut ok,
                    err,
                )
            };
            if !st.is_ok() {
                // SAFETY: frees `repair`.
                unsafe { sift_scube_free(repair) };
                return Err(st);
            }
            exact = ok;
            if exact {
                // SAFETY: folds slice cube into `repair` and frees `cube`.
                unsafe {
                    sift_scope_fold_repair(
                        repair,
                        cube.as_mut_ptr(),
                        &mut l2r.all,
                        loss_all,
                        &mut seen,
                    );
                    sift_scube_free(cube.as_mut_ptr());
                }
            }
        }
    }
    if exact {
        // SAFETY: applies repair to `l2r.all`.
        unsafe { sift_scope_apply_repair(&mut l2r.all, repair, loss_all, seen) };
    }
    // SAFETY: frees `repair`.
    unsafe { sift_scube_free(repair) };
    Ok(exact)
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

/// FFI entrypoint for `sift_scope_subtract_key`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_subtract_key(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *const SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const c_void,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftKeyPlanC,
    sub_granules: *mut u64,
    exact_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` and `exact_out` are valid.
    let pr = unsafe {
        *exact_out = false;
        &mut *p
    };
    // SAFETY: resolves ordinal of `pr.old`.
    let ord = match unsafe { crate::f2a_cube_ffi::resolve_root_ord(old, pr.old, pr.old_ord, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if ord == u32::MAX {
        return SiftStatus::Ok;
    }
    let mut l2 = MaybeUninit::<SiftKeySubStateC>::zeroed();
    let mut lok = false;
    // SAFETY: loads L2 state.
    let st = unsafe {
        sift_rs_f2a_scope_load_l2_state(old, pr.old, ord, l2.as_mut_ptr(), &mut lok, err)
    };
    if !st.is_ok() || !lok {
        return st;
    }
    // SAFETY: `l2` is initialized.
    let l2 = unsafe { l2.assume_init_mut() };

    let mut spec_shape = SiftScopeShapeC::default();
    let mut old_src: *const c_void = ptr::null();
    let mut bin_cut: *const [f64; 2] = ptr::null();
    let mut retired_lossless = false;
    if !spec.is_null() {
        // SAFETY: reads spec fields.
        unsafe {
            sift_f2a_spec_sub_info(
                spec,
                &mut spec_shape,
                &mut old_src,
                &mut bin_cut,
                &mut retired_lossless,
            );
        }
    }
    let lossless_ret = nretired > 0 && !spec.is_null() && retired_lossless && dirty.is_null();
    // SAFETY: creates `SiftDsetGoneC` for `dirty`.
    let by_dirty = unsafe { sift_dset_gone_dirty(dirty) };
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
        // SAFETY: `retired` has `nretired` entries.
        unsafe { core::slice::from_raw_parts(retired, nretired as usize) }
    } else {
        &[]
    };

    let mut psub: *mut c_void = ptr::null_mut();
    // SAFETY: initializes partition subtract context.
    let st = unsafe { sift_rs_f2a_psub_begin(old, p, ord, l2, &mut psub, err) };
    if !st.is_ok() {
        // SAFETY: frees `l2`.
        unsafe { sift_scope_sub_state_free(l2) };
        return st;
    }

    // SAFETY: `pr.old` is non-null.
    let (l1_first, l1_count) = unsafe { ((*pr.old).l1_first, (*pr.old).l1_count) };
    let mut patched: *mut SiftKeyNodeRecC = ptr::null_mut();
    let mut widened: Vec<bool> = Vec::new();
    if !pr.dirty_refs.is_null() {
        // SAFETY: allocates zeroed `patched` array in PG context.
        patched = unsafe {
            palloc(
                (l1_count as usize).max(1) * size_of::<SiftKeyNodeRecC>(),
                true,
            )
        }
        .cast::<SiftKeyNodeRecC>();
        widened = vec![false; l1_count as usize];
    }

    let mut losses = SubLosses::default();
    let mut exact = true;
    let mut any_patched = false;
    let mut status = SiftStatus::Ok;

    for i in 0..l1_count {
        if !exact || !status.is_ok() {
            break;
        }
        // SAFETY: `i < l1_count`.
        let all_dirty = unsafe { *pr.dirty_node.add(i as usize) };
        let mask = if !pr.dirty_refs.is_null() {
            // SAFETY: `i < l1_count`.
            unsafe { *pr.dirty_refs.add(i as usize) }
        } else {
            0
        };
        if !all_dirty && mask == 0 {
            continue;
        }
        let mut node = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        status =
            unsafe { sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut node, err) };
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
            let mut node_st = MaybeUninit::<SiftKeySubStateC>::zeroed();
            // SAFETY: initializes `node_st`.
            status = unsafe {
                sift_rs_f2a_scope_sub_state_init(
                    node_st.as_mut_ptr(),
                    nsh,
                    l2.has_time,
                    l2.dual_excl,
                    l2.null_filt,
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            // SAFETY: `node_st` is initialized.
            let node_st = unsafe { node_st.assume_init_mut() };
            // SAFETY: frees empty `all` before loading.
            unsafe { sift_scube_free(&mut node_st.all) };
            let mut lok2 = false;
            // SAFETY: loads L1 node state.
            status = unsafe {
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
                    err,
                )
            };
            if status.is_ok() && !lok2 {
                exact = false;
            }
            if status.is_ok() && exact && !psub.is_null() {
                let mut pid = 0u64;
                // SAFETY: gets node partition id.
                status = unsafe {
                    sift_f2a_scope_node_part_id(old.cast::<c_void>(), &node, &mut pid, err)
                };
                if status.is_ok() {
                    let mut pok = false;
                    // SAFETY: subtracts node from partition state.
                    status = unsafe { sift_rs_f2a_psub_sub(psub, pid, node_st, &mut pok, err) };
                    if status.is_ok() && !pok {
                        exact = false;
                    }
                }
            }
            if status.is_ok() && exact {
                // SAFETY: subtracts `node_st` from `l2`.
                status = unsafe { sub_gran_checked(l2, node_st, &mut losses, &mut exact, err) };
            }
            // SAFETY: frees `node_st`.
            unsafe { sift_scope_sub_state_free(node_st) };
            continue;
        }

        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut nr = 0u32;
        // SAFETY: reads node refs.
        status =
            unsafe { sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr, err) };
        if !status.is_ok() {
            break;
        }
        let collect_one =
            |gref: SiftScopeGranRefC| -> Result<Option<SiftKeySubStateC>, SiftStatus> {
                let mut g = MaybeUninit::<SiftKeySubStateC>::zeroed();
                // SAFETY: sets `shape` before `collect_granule_contrib`.
                unsafe { (*g.as_mut_ptr()).shape = l2.shape };
                // SAFETY: collects granule contribution.
                match unsafe {
                    collect_granule_contrib(
                        old,
                        spec,
                        &node,
                        dirty,
                        pm,
                        src,
                        ret_slice,
                        gref,
                        pr.key,
                        g.as_mut_ptr(),
                        sub_granules,
                        err,
                    )
                } {
                    // SAFETY: `g` is initialized on `Ok(true)`.
                    Ok(true) => Ok(Some(unsafe { g.assume_init() })),
                    Ok(false) => {
                        // SAFETY: frees failed `g`.
                        unsafe { sift_scope_sub_state_free(g.as_mut_ptr()) };
                        Ok(None)
                    }
                    Err(st) => {
                        // SAFETY: frees `g`.
                        unsafe { sift_scope_sub_state_free(g.as_mut_ptr()) };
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
            // SAFETY: attempts partial L1 node patch.
            status = unsafe {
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
                    err,
                )
            };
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
                        // SAFETY: marks whole node dirty.
                        unsafe {
                            *pr.dirty_node.add(i as usize) = true;
                            *pr.dirty_refs.add(i as usize) = 0;
                        }
                    }
                }
            }
        }

        if status.is_ok() && exact && !psub.is_null() && !grans.is_empty() {
            let mut pid = 0u64;
            // SAFETY: reads node partition id.
            status =
                unsafe { sift_f2a_scope_node_part_id(old.cast::<c_void>(), &node, &mut pid, err) };
            if status.is_ok() {
                let mut pok = false;
                // SAFETY: subtracts `grans` from partition state.
                status = unsafe {
                    sift_rs_f2a_psub_sub_many(
                        psub,
                        pid,
                        grans.as_ptr(),
                        grans.len() as u32,
                        &mut pok,
                        err,
                    )
                };
                if status.is_ok() && !pok {
                    exact = false;
                }
            }
        }

        for g in &mut grans {
            if status.is_ok() && exact {
                // SAFETY: subtracts `g` from `l2`.
                status = unsafe { sub_gran_checked(l2, g, &mut losses, &mut exact, err) };
            }
            // SAFETY: frees `g`.
            unsafe { sift_scope_sub_state_free(g) };
        }
    }

    if status.is_ok() && exact && losses.time_all && !widened.is_empty() {
        for i in 0..l1_count {
            if !exact || !status.is_ok() {
                break;
            }
            let has_blk = widened[i as usize] && {
                // SAFETY: `i < l1_count`.
                unsafe { !(*patched.add(i as usize)).block.is_null() }
            };
            if !has_blk {
                continue;
            }
            let mut node = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node.
            status = unsafe {
                sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut node, err)
            };
            if !status.is_ok() {
                break;
            }
            // SAFETY: frees patched block and clears slot `i`.
            let mask = unsafe {
                let pi = &mut *patched.add(i as usize);
                pfree(pi.block.cast_mut().cast::<c_void>());
                ptr::write_bytes(pi, 0, 1);
                *pr.dirty_refs.add(i as usize)
            };
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut nr = 0u32;
            // SAFETY: reads node refs.
            status =
                unsafe { sift_rs_f2a_scope_node_refs(old, &node, refs.as_mut_ptr(), &mut nr, err) };
            if !status.is_ok() {
                break;
            }
            let mut node_pid = 0u64;
            if !psub.is_null() {
                // SAFETY: reads node partition id.
                status = unsafe {
                    sift_f2a_scope_node_part_id(old.cast::<c_void>(), &node, &mut node_pid, err)
                };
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
                let mut g = MaybeUninit::<SiftKeySubStateC>::zeroed();
                // SAFETY: sets `shape`.
                unsafe { (*g.as_mut_ptr()).shape = l2.shape };
                // SAFETY: collects kept granule contribution.
                let cg_res = unsafe {
                    collect_granule_contrib(
                        old,
                        spec,
                        &node,
                        dirty,
                        pm,
                        src,
                        ret_slice,
                        gref,
                        pr.key,
                        g.as_mut_ptr(),
                        sub_granules,
                        err,
                    )
                };
                match cg_res {
                    Ok(true) => {
                        // SAFETY: subtracts `g` from `l2`.
                        status = unsafe {
                            sub_gran_checked(l2, g.as_ptr(), &mut losses, &mut exact, err)
                        };
                        if status.is_ok() && exact {
                            let mut pok = false;
                            // SAFETY: subtracts `g` from partition state.
                            status = unsafe {
                                sift_rs_f2a_psub_sub(psub, node_pid, g.as_ptr(), &mut pok, err)
                            };
                            if status.is_ok() && !pok {
                                exact = false;
                            }
                        }
                    }
                    Ok(false) => exact = false,
                    Err(st) => status = st,
                }
                // SAFETY: frees `g`.
                unsafe { sift_scope_sub_state_free(g.as_mut_ptr()) };
            }
            if status.is_ok() && exact {
                // SAFETY: marks whole node dirty.
                unsafe {
                    *pr.dirty_node.add(i as usize) = true;
                    *pr.dirty_refs.add(i as usize) = 0;
                }
            }
        }
    }

    if status.is_ok() && exact && !gone.is_null() {
        // SAFETY: removes gone ids from distinct sets.
        status = unsafe {
            sift_rs_f2a_scope_sub_dsets_exact(
                l2,
                gone,
                0,
                &mut losses.all,
                &mut losses.mo,
                &mut losses.ex,
                err,
            )
        };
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
        // SAFETY: repairs L2 from slices if needed.
        match unsafe { repair_l2_from_slices(old, pr, l2, &losses.all, &losses.mo, err) } {
            Ok(v) => exact = v,
            Err(st) => status = st,
        }
    }
    if status.is_ok() && exact {
        // SAFETY: repairs L2 from L1 nodes if needed.
        status = unsafe {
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
                err,
            )
        };
    }
    if status.is_ok() && exact {
        // SAFETY: finishes partition contributions.
        status = unsafe { sift_rs_f2a_psub_finish(psub, gone, l2, p, &mut exact, err) };
    }
    // SAFETY: frees partition subtract context.
    unsafe { sift_psub_free(psub) };

    if status.is_ok() && exact {
        // SAFETY: moves `l2` into `p->kept_*`.
        unsafe { sift_scope_keep_l2(p, l2) };
        if any_patched {
            pr.patched_nodes = patched;
        } else if !patched.is_null() {
            // SAFETY: frees unused `patched` array.
            unsafe { pfree(patched.cast::<c_void>()) };
        }
    } else {
        // SAFETY: frees `l2` and any patched node blocks.
        unsafe { sift_scope_sub_state_free(l2) };
        if !patched.is_null() {
            for i in 0..(l1_count as usize) {
                // SAFETY: `i < l1_count`.
                let blk = unsafe { (*patched.add(i)).block };
                if !blk.is_null() {
                    // SAFETY: frees patched block.
                    unsafe { pfree(blk.cast_mut().cast::<c_void>()) };
                }
            }
            // SAFETY: frees `patched` array.
            unsafe { pfree(patched.cast::<c_void>()) };
        }
    }
    crate::try_status!(status);
    // SAFETY: `exact_out` is valid.
    unsafe { *exact_out = exact };
    SiftStatus::Ok
}
