use super::*;

unsafe fn merge_leaf_bounds(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeLeafAggC,
    src_rows: u64,
    loss: &SiftScopeSubLossC,
    seen: &mut SiftMeasMaskC,
) {
    // SAFETY: `dst` is valid.
    let dr = unsafe { &mut *dst };
    for m in 0..u32::from(dr.shape.nmeas) {
        let mi = m as usize;
        // SAFETY: `mi < nmeas`.
        let (dl, sl) = unsafe { (&mut *dr.leaf.add(mi), &*src.add(mi)) };
        if mm_test(loss.float_leaves, m) {
            scube_leaf_add_f(dl, sl.sum_f);
        }
        if mm_test(loss.leaves, m) && src_rows > sl.nnull {
            crate::f2a_cube_ffi::extrema::ext_merge_leaf(&dr.shape, m, mm_test(*seen, m), dl, sl);
            mm_set(seen, m);
        }
    }
}

#[inline]
fn merge_day_time(dst: &mut SiftScopeCubeAccC, de: &crate::f2a_cube_ffi::abi::SiftScopeDayEntryC) {
    time_merge(
        &mut dst.has_time,
        &mut dst.time_min,
        &mut dst.time_max,
        &mut dst.time_nn,
        &mut dst.time_min_cnt,
        &mut dst.time_max_cnt,
        de.has_time,
        de.time_min,
        de.time_max,
        u64::from(de.time_nn),
        u64::from(de.time_min_cnt),
        u64::from(de.time_max_cnt),
    );
}

unsafe fn recompute_time_bounds(
    all: *mut SiftScopeCubeAccC,
    days: *const SiftScopeDayTableC,
    months: *const SiftScopeMonthTableC,
) {
    // SAFETY: all pointers are valid.
    let (ar, dr, mr) = unsafe { (&mut *all, &*days, &*months) };
    ar.has_time = false;
    ar.time_min = 0;
    ar.time_max = 0;
    ar.time_nn = 0;
    ar.time_min_cnt = 0;
    ar.time_max_cnt = 0;
    if dr.n > 0 {
        for j in 0..(dr.n as usize) {
            // SAFETY: `j < dr.n`.
            let de = unsafe { &*dr.e.add(j) };
            merge_day_time(ar, de);
        }
    } else {
        for j in 0..(mr.n as usize) {
            // SAFETY: `j < mr.n`.
            let mc = unsafe { &(*mr.e.add(j)).cube };
            crate::f2a_cube_ffi::cube::ops::scube_merge_time(ar, mc);
        }
    }
}

unsafe fn repair_node_from_days(
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    loss_all: &mut SiftScopeSubLossC,
    loss_mo: &mut SiftScopeSubLossC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    let (ar, mr, dr) = unsafe { (&mut *all, &mut *months, &*days) };
    let dnm = usize::from(dr.shape.nmeas);
    if sub_loss_any_leaf(loss_mo) {
        let mut unrepaired_mo = false;
        for i in 0..(mr.n as usize) {
            // SAFETY: `i < mr.n`.
            let me = unsafe { &mut *mr.e.add(i) };
            let mc = &mut me.cube;
            let mut matched_rows = 0u64;
            let mut rep = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            // SAFETY: initializes repair cube.
            crate::try_status!(unsafe { scube_init_inner(rep.as_mut_ptr(), mc.shape, err) });
            // SAFETY: `rep` is initialized.
            let rep = unsafe { rep.assume_init_mut() };
            let mut seen = mm_zero();
            for j in 0..(dr.n as usize) {
                // SAFETY: `j < dr.n`.
                let de = unsafe { &*dr.e.add(j) };
                if scope_month_of(sift_scope_day_start(de.day_id)) != me.month_id {
                    continue;
                }
                matched_rows += de.row_count;
                // SAFETY: folds day leaves into `rep`.
                unsafe {
                    merge_leaf_bounds(
                        rep,
                        dr.meas.add((de.slot as usize) * dnm),
                        de.row_count,
                        loss_mo,
                        &mut seen,
                    );
                }
                merge_day_time(rep, de);
            }
            if matched_rows == mc.row_count {
                for m in 0..u32::from(mc.shape.nmeas) {
                    let mi = m as usize;
                    // SAFETY: `mi < nmeas`.
                    let (ml, rl) = unsafe { (&mut *mc.leaf.add(mi), &*rep.leaf.add(mi)) };
                    if mm_test(loss_mo.float_leaves, m) {
                        ml.sum_f = rl.sum_f;
                        ml.zflags |= rl.zflags & SIFT_SLA_SKIP;
                    }
                    if mm_test(seen, m) {
                        ml.min = rl.min;
                        ml.max = rl.max;
                        ml.min_cnt = rl.min_cnt;
                        ml.max_cnt = rl.max_cnt;
                    }
                }
                mc.has_time = rep.has_time;
                mc.time_min = rep.time_min;
                mc.time_max = rep.time_max;
                mc.time_nn = rep.time_nn;
                mc.time_min_cnt = rep.time_min_cnt;
                mc.time_max_cnt = rep.time_max_cnt;
            } else {
                unrepaired_mo = true;
            }
            // SAFETY: frees `rep`.
            unsafe { sift_scube_free(rep) };
        }
        if !unrepaired_mo {
            loss_mo.leaves = mm_zero();
            loss_mo.float_leaves = mm_zero();
        }
    }
    if sub_loss_any_leaf(loss_all) {
        let mut seen = mm_zero();
        for m in 0..u32::from(ar.shape.nmeas) {
            if mm_test(loss_all.float_leaves, m) {
                // SAFETY: `m < nmeas`.
                unsafe { (*ar.leaf.add(m as usize)).sum_f = 0.0 };
            }
        }
        if mr.n > 0 {
            for j in 0..(mr.n as usize) {
                // SAFETY: `j < mr.n`.
                let mc = unsafe { &(*mr.e.add(j)).cube };
                // SAFETY: folds month leaf bounds.
                unsafe { merge_leaf_bounds(all, mc.leaf, mc.row_count, loss_all, &mut seen) };
            }
        } else {
            for j in 0..(dr.n as usize) {
                // SAFETY: `j < dr.n`.
                let de = unsafe { &*dr.e.add(j) };
                // SAFETY: folds day leaf bounds.
                unsafe {
                    merge_leaf_bounds(
                        all,
                        dr.meas.add((de.slot as usize) * dnm),
                        de.row_count,
                        loss_all,
                        &mut seen,
                    );
                }
            }
        }
        loss_all.leaves = mm_andnot(loss_all.leaves, seen);
        loss_all.float_leaves = mm_zero();
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_patch_node`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_patch_node(
    old: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    dirty_mask: u64,
    grans: *const SiftKeySubStateC,
    ngrans: u32,
    adds: *const SiftKeySubStateC,
    ref_overrides: *const SiftScopeGranRefC,
    l1_sh: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    out: *mut SiftKeyNodeRecC,
    time_widened: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `old`, `nd`, `time_widened`, `ok_out` are valid.
    let (_oldr, ndr) = unsafe {
        *time_widened = false;
        *ok_out = false;
        (&*old, &*nd)
    };
    if (ndr.flags & SIFT_L1_FULL_SHAPE) != 0 {
        return SiftStatus::Ok;
    }
    let old_base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 {
        0
    } else {
        ndr.ref_off
    };
    let blen = (block_end(ndr) - u64::from(old_base)) as u32;
    // SAFETY: resolves L1 base and views full L1 node block.
    let (owned, blk) =
        match unsafe { crate::f2a_cube_ffi::dirty::view_l1_node_span(old, nd, 0, blen, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };

    let mut nd_all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut nd_mo = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut nd_day = MaybeUninit::<SiftScopeDayTableC>::zeroed();
    let mut nd_ex = MaybeUninit::<SiftKeySubStateC>::zeroed();
    // SAFETY: initializes `nd_ex`.
    let st = unsafe {
        sift_rs_f2a_scope_sub_state_init(nd_ex.as_mut_ptr(), l1_sh, has_time, dual_excl, false, err)
    };
    if !st.is_ok() {
        // SAFETY: frees view copy.
        unsafe { pfree(owned.cast::<c_void>()) };
        return st;
    }
    let mut lok = false;
    // SAFETY: loads L1 node state.
    let st = unsafe {
        sift_rs_f2a_scope_load_l1_node_state(
            old,
            nd,
            l1_sh,
            dual_excl,
            nd_all.as_mut_ptr(),
            nd_mo.as_mut_ptr(),
            nd_day.as_mut_ptr(),
            nd_ex.as_mut_ptr(),
            &mut lok,
            err,
        )
    };
    if !st.is_ok() || !lok {
        // SAFETY: frees view copy and `nd_ex`.
        unsafe {
            pfree(owned.cast::<c_void>());
            sift_scope_sub_state_free(nd_ex.as_mut_ptr());
        }
        return st;
    }
    // SAFETY: all four accumulators are initialized.
    let nd_all = unsafe { nd_all.assume_init_mut() };
    // SAFETY: initialized above.
    let nd_mo = unsafe { nd_mo.assume_init_mut() };
    // SAFETY: initialized above.
    let nd_day = unsafe { nd_day.assume_init_mut() };
    // SAFETY: initialized above.
    let nd_ex = unsafe { nd_ex.assume_init_mut() };

    let cleanup = |owned: *mut c_char,
                   nd_all: *mut SiftScopeCubeAccC,
                   nd_mo: *mut SiftScopeMonthTableC,
                   nd_day: *mut SiftScopeDayTableC,
                   nd_ex: *mut SiftKeySubStateC| {
        // SAFETY: frees all local resources.
        unsafe {
            pfree(owned.cast::<c_void>());
            sift_scube_free(nd_all);
            sift_smonth_free(nd_mo);
            sift_sday_free(nd_day);
            sift_scope_sub_state_free(nd_ex);
        }
    };

    let mut old_refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let mut clean_refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let nrefs = ndr.nrefs as usize;
    if !ref_overrides.is_null() {
        // SAFETY: copies `nrefs` override entries.
        unsafe { ptr::copy_nonoverlapping(ref_overrides, old_refs.as_mut_ptr(), nrefs) };
    } else {
        let mut nr_got = 0u32;
        // SAFETY: reads node refs.
        let st = unsafe {
            sift_rs_f2a_scope_node_refs(old, nd, old_refs.as_mut_ptr(), &mut nr_got, err)
        };
        if !st.is_ok() {
            cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
            return st;
        }
    }
    let mut nclean = 0usize;
    let mut all_pure = true;
    for (q, &oref) in old_refs.iter().take(nrefs).enumerate() {
        if (dirty_mask & (1u64 << q)) == 0 {
            clean_refs[nclean] = oref;
            nclean += 1;
            if oref.slice_id != SIFT_SCOPE_PURE_GRANULE {
                all_pure = false;
            }
        }
    }
    if !adds.is_null() {
        // SAFETY: adds leaf measures from `adds`.
        let st = unsafe {
            add_leaves(
                nd_all,
                if has_time { nd_mo } else { ptr::null_mut() },
                if has_time { nd_day } else { ptr::null_mut() },
                l1_sh,
                adds,
                ngrans,
                err,
            )
        };
        if !st.is_ok() {
            cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
            return st;
        }
    }

    let mut loss_all = SiftScopeSubLossC::default();
    let mut loss_mo = SiftScopeSubLossC::default();
    let mut loss_day = SiftScopeSubLossC::default();
    let mut loss_ex = SiftScopeSubLossC::default();
    let mut loss_ex_mo = SiftScopeSubLossC::default();
    let mut loss_ex_day = SiftScopeSubLossC::default();
    let mut day_widened = false;

    for g in 0..(ngrans as usize) {
        // SAFETY: `g < ngrans`.
        let gg = unsafe { &*grans.add(g) };
        if nd_all.row_count < gg.all.row_count {
            nclean = 0;
            break;
        }
        // SAFETY: subtracts `gg.all`.
        if let Err(st) = unsafe { sub_cube_proj(nd_all, &gg.all, &mut loss_all, true, err) } {
            cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
            return st;
        }
        if has_time {
            let mut dummy = false;
            // SAFETY: subtracts months.
            let mok = match unsafe {
                sub_month_table(nd_mo, &gg.months, &mut loss_mo, Some(&mut dummy), true, err)
            } {
                Ok(v) => v,
                Err(st) => {
                    cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
                    return st;
                }
            };
            // SAFETY: subtracts days.
            let dok = unsafe {
                sub_day_table(
                    nd_day,
                    &gg.days,
                    &mut loss_day,
                    Some(&mut day_widened),
                    true,
                )
            };
            if !mok || !dok {
                nclean = 0;
                break;
            }
        }
        if dual_excl && !gg.excl.is_null() {
            // SAFETY: `gg.excl` is non-null.
            let gex = unsafe { &*gg.excl };
            if gex.all.row_count > 0 {
                if nd_ex.excl.is_null() {
                    nclean = 0;
                    break;
                }
                // SAFETY: `nd_ex.excl` is non-null.
                let nex = unsafe { &mut *nd_ex.excl };
                if nex.all.row_count < gex.all.row_count {
                    nclean = 0;
                    break;
                }
                // SAFETY: subtracts excl all cube.
                if let Err(st) =
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { sub_cube_proj(&mut nex.all, &gex.all, &mut loss_ex, true, err) }
                {
                    cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
                    return st;
                }
                if has_time {
                    let mut dummy = false;
                    // SAFETY: subtracts excl months.
                    let mok = match unsafe {
                        sub_month_table(
                            &mut nex.months,
                            &gex.months,
                            &mut loss_ex_mo,
                            Some(&mut dummy),
                            true,
                            err,
                        )
                    } {
                        Ok(v) => v,
                        Err(st) => {
                            cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
                            return st;
                        }
                    };
                    // SAFETY: subtracts excl days.
                    let dok = unsafe {
                        sub_day_table(
                            &mut nex.days,
                            &gex.days,
                            &mut loss_ex_day,
                            Some(&mut day_widened),
                            true,
                        )
                    };
                    if !mok || !dok {
                        nclean = 0;
                        break;
                    }
                }
            }
        }
    }

    if nclean > 0 && has_time && !sub_loss_any_leaf(&loss_day) {
        // SAFETY: repairs node from remaining days.
        let st = unsafe {
            repair_node_from_days(nd_all, nd_mo, nd_day, &mut loss_all, &mut loss_mo, err)
        };
        if !st.is_ok() {
            cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
            return st;
        }
    }
    if nclean > 0 && has_time && !nd_ex.excl.is_null() && !sub_loss_any_leaf(&loss_ex_day) {
        // SAFETY: `nd_ex.excl` is non-null; repairs excl node from days.
        let st = unsafe {
            let nex = &mut *nd_ex.excl;
            repair_node_from_days(
                &mut nex.all,
                &mut nex.months,
                &nex.days,
                &mut loss_ex,
                &mut loss_ex_mo,
                err,
            )
        };
        if !st.is_ok() {
            cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
            return st;
        }
    }
    if nclean == 0
        || sub_loss_any_leaf(&loss_all)
        || sub_loss_any_leaf(&loss_mo)
        || sub_loss_any_leaf(&loss_day)
        || sub_loss_any_leaf(&loss_ex)
        || sub_loss_any_leaf(&loss_ex_mo)
        || sub_loss_any_leaf(&loss_ex_day)
    {
        cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
        return SiftStatus::Ok;
    }

    if has_time {
        // SAFETY: recomputes time bounds from remaining days/months.
        unsafe { recompute_time_bounds(nd_all, nd_day, nd_mo) };
        if dual_excl && !nd_ex.excl.is_null() {
            // SAFETY: `nd_ex.excl` is non-null.
            unsafe {
                let nex = &mut *nd_ex.excl;
                recompute_time_bounds(&mut nex.all, &nex.days, &nex.months);
            }
        }
    }

    let mut members: *const i64 = ptr::null();
    let mut nmembers = 0u32;
    let mut raw_bloom: *const c_char = ptr::null();
    let mut raw_bloom_len = 0u32;
    if ndr.bloom_len > 0 {
        // SAFETY: `bloom_off - old_base` is within `blk`.
        let bptr = unsafe { blk.add((ndr.bloom_off - old_base) as usize) };
        if (ndr.flags & SIFT_L1_HAS_BLOOM) != 0 {
            raw_bloom = bptr;
            raw_bloom_len = ndr.bloom_len;
        } else {
            members = bptr.cast::<i64>();
            nmembers = ndr.bloom_len / 8;
        }
    }
    let mut d = SiftScopeL1NodeC {
        flags: if all_pure {
            SIFT_L1_ALL_PURE
        } else {
            SIFT_L1_HAS_IMPURE
        },
        member_lo: ndr.member_lo,
        member_hi: ndr.member_hi,
        ..Default::default()
    };
    // SAFETY: allocates StringInfo buffer.
    let mut new_blk = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    let (ex_all, ex_mo, ex_day) = if !nd_ex.excl.is_null() {
        // SAFETY: `nd_ex.excl` is non-null.
        let nex = unsafe { &*nd_ex.excl };
        (
            if nex.all.row_count > 0 {
                ptr::from_ref(&nex.all)
            } else {
                ptr::null()
            },
            ptr::from_ref(&nex.months),
            ptr::from_ref(&nex.days),
        )
    } else {
        (ptr::null(), ptr::null(), ptr::null())
    };
    // SAFETY: encodes patched L1 node block.
    let st = unsafe {
        sift_f2a_l1_encode_full(
            &mut new_blk,
            &mut d,
            clean_refs.as_ptr(),
            nclean as u32,
            members,
            nmembers,
            raw_bloom,
            raw_bloom_len,
            nd_all,
            nd_mo,
            nd_day,
            ex_all,
            ex_mo,
            ex_day,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees `new_blk.data`.
        unsafe { pfree(new_blk.data.cast::<c_void>()) };
        cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
        return st;
    }
    if members.is_null() {
        d.member_count = ndr.member_count;
    }
    // SAFETY: writes output node record and flags.
    unsafe {
        (*out).node = d;
        (*out).block = new_blk.data.cast_const();
        (*out).block_len = new_blk.len as u32;
        *time_widened = day_widened;
        *ok_out = true;
    }
    cleanup(owned, nd_all, nd_mo, nd_day, nd_ex);
    SiftStatus::Ok
}
