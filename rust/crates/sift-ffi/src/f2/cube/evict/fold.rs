use super::unspill::{ensure_l1_excl, fold_months_leaves};
use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn merge_gran_tables(
    dst_all: *mut SiftScopeCubeAccC,
    dst_months: *mut SiftScopeMonthTableC,
    dst_days: *mut SiftScopeDayTableC,
    sh: SiftScopeShapeC,
    ht: bool,
    fold_months: bool,
    gcr: &SiftScopeGranCubeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: merges `gcr.all` into `dst_all`.
    crate::try_status!(unsafe { sift_rs_f2a_scube_merge(dst_all, gcr.all, gcr.map, err) });
    if ht && !gcr.days.is_null() {
        // SAFETY: merges `gcr.days` into `dst_days`.
        crate::try_status!(unsafe { sift_rs_f2a_sday_merge(dst_days, sh, gcr.days, gcr.map, err) });
    }
    if ht && fold_months && !gcr.months.is_null() {
        // SAFETY: merges `gcr.months` into `dst_months`.
        crate::try_status!(unsafe {
            sift_rs_f2a_smonth_merge(dst_months, sh, gcr.months, gcr.map, err)
        });
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_fold_gran_l1_meas`.
///
/// # Safety
/// `b`, `k`, and `gc` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_fold_gran_l1_meas(
    b: *const c_void,
    k: *mut KeyAccC,
    gc: *const SiftScopeGranCubeC,
    all_excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view, spec, `gc`, and `k`.
    let (v, sp, gcr) = unsafe {
        let v = bld_view(b.cast_mut());
        let sp = bld_spec(&v);
        (v, sp, &*gc)
    };
    let sh = sp.shape;
    let l1_sh = sbld_l1_shape(&sp);
    let ht = sp.time_leaf >= 0;
    let (l1_all, l1_mo, l1_dy, l2_all, l2_mo) = if all_excl {
        // SAFETY: ensures `k.excl` exists.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_ensure_excl(b, k, err) });
        // SAFETY: `k.l1_excl` and `k.excl` are non-null.
        unsafe {
            let l1e = (*k).l1_excl;
            let l2e = (*k).excl;
            (
                &mut (*l1e).all as *mut SiftScopeCubeAccC,
                &mut (*l1e).months as *mut SiftScopeMonthTableC,
                &mut (*l1e).days as *mut SiftScopeDayTableC,
                &mut (*l2e).all as *mut SiftScopeCubeAccC,
                &mut (*l2e).months as *mut SiftScopeMonthTableC,
            )
        }
    } else {
        // SAFETY: `k` is valid.
        unsafe {
            (
                &mut (*k).l1_all as *mut SiftScopeCubeAccC,
                &mut (*k).l1_months as *mut SiftScopeMonthTableC,
                &mut (*k).l1_days as *mut SiftScopeDayTableC,
                &mut (*k).l2_all as *mut SiftScopeCubeAccC,
                &mut (*k).l2_months as *mut SiftScopeMonthTableC,
            )
        }
    };
    // SAFETY: merges full cube into L2, leaves into L1, and optional days/months.
    let mut st = unsafe { sift_rs_f2a_scube_merge(l2_all, gcr.all, gcr.map, err) };
    if st.is_ok() {
        // SAFETY: merges leaves into L1.
        st = unsafe { sift_rs_f2a_scube_merge_leaves(l1_all, gcr.all, err) };
    }
    if st.is_ok() && ht && !gcr.days.is_null() {
        // SAFETY: merges L1 days.
        st = unsafe { sift_rs_f2a_sday_merge(l1_dy, l1_sh, gcr.days, gcr.map, err) };
    }
    crate::try_status!(st);
    if ht && !gcr.months.is_null() {
        // SAFETY: merges L2 months.
        crate::try_status!(unsafe {
            sift_rs_f2a_smonth_merge(l2_mo, sh, gcr.months, gcr.map, err)
        });
        if gcr.days.is_null() {
            // SAFETY: folds all month leaves into L1.
            crate::try_status!(unsafe { fold_months_leaves(l1_mo, l1_sh, gcr.months, false, err) });
        } else if !gcr.all.is_null() {
            // SAFETY: checks out-of-bounds timestamps.
            let allr = unsafe { &*gcr.all };
            if allr.has_time
                && (!sift_day_time_ok(allr.time_min) || !sift_day_time_ok(allr.time_max))
            {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                crate::try_status!(unsafe {
                    fold_months_leaves(l1_mo, l1_sh, gcr.months, true, err)
                });
            }
        }
    }
    let _ = v;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_fold_gran_cube`.
///
/// # Safety
/// `b`, `k`, and `gc` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_fold_gran_cube(
    b: *const c_void,
    k: *mut KeyAccC,
    gc: *const SiftScopeGranCubeC,
    all_excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view, spec, `gc`, and `k`.
    let (v, sp, gcr) = unsafe {
        let v = bld_view(b.cast_mut());
        let sp = bld_spec(&v);
        (v, sp, &*gc)
    };
    let sh = sp.shape;
    let ht = sp.time_leaf >= 0;
    let l1_meas = sbld_l1_meas_only(&sp);
    let rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));

    if l1_meas {
        if all_excl {
            // SAFETY: ensures `k.l1_excl`.
            crate::try_status!(unsafe { ensure_l1_excl(&v, &sp, k, err) });
        }
        // SAFETY: folds into L1-meas + L2.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_fold_gran_l1_meas(b, k, gc, all_excl, err) });
    } else if all_excl {
        // SAFETY: ensures `k.l1_excl` and merges excluded cube/months/days.
        crate::try_status!(unsafe { ensure_l1_excl(&v, &sp, k, err) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let l1e = unsafe { (*k).l1_excl };
        // SAFETY: merges excluded cube/days/months into `l1e`.
        crate::try_status!(unsafe {
            merge_gran_tables(
                &mut (*l1e).all,
                &mut (*l1e).months,
                &mut (*l1e).days,
                sh,
                ht,
                true,
                gcr,
                err,
            )
        });
    } else {
        // SAFETY: merges included cube/days/months into open L1 node.
        crate::try_status!(unsafe {
            merge_gran_tables(
                &mut (*k).l1_all,
                &mut (*k).l1_months,
                &mut (*k).l1_days,
                sh,
                ht,
                !rdm,
                gcr,
                err,
            )
        });
        if ht && !gcr.months.is_null() {
            if !rdm {
                // Already merged by `merge_gran_tables`.
            } else if !gcr.all.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let allr = unsafe { &*gcr.all };
                if allr.has_time
                    && (!sift_day_time_ok(allr.time_min) || !sift_day_time_ok(allr.time_max))
                {
                    let min_mo = sift_scope_month_of(i64::MIN);
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let ms_tab = unsafe { &*gcr.months };
                    for mi in 0..(ms_tab.n as usize) {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let entry = unsafe { &*ms_tab.e.add(mi) };
                        let mo = entry.month_id;
                        let ms = if mo <= min_mo {
                            i64::MIN
                        } else {
                            sift_scope_month_start(mo)
                        };
                        if !sift_day_time_ok(ms) {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            crate::try_status!(unsafe {
                                sift_rs_f2a_smonth_merge_cube(
                                    &mut (*k).l1_months,
                                    sh,
                                    mo,
                                    &entry.cube,
                                    gcr.map,
                                    err,
                                )
                            });
                        }
                    }
                }
            }
        }
    }

    if ht && !gcr.months.is_null() {
        // SAFETY: records month-map entries from `gc.months`.
        let ms_tab = unsafe { &*gcr.months };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let arr = unsafe { (*k).narrivals };
        for i in 0..(ms_tab.n as usize) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mo = unsafe { (*ms_tab.e.add(i)).month_id };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            crate::try_status!(unsafe { sift_rs_f2a_mmap_add(&mut (*k).mmap, mo, arr, err) });
        }
    } else if ht && !gcr.days.is_null() {
        // SAFETY: records month-map entries from `gc.days`.
        let ds_tab = unsafe { &*gcr.days };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let arr = unsafe { (*k).narrivals };
        for i in 0..(ds_tab.n as usize) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let day_id = unsafe { (*ds_tab.e.add(i)).day_id };
            let mo = sift_scope_month_of(sift_scope_day_start(day_id));
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            crate::try_status!(unsafe { sift_rs_f2a_mmap_add(&mut (*k).mmap, mo, arr, err) });
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_fold_members`.
///
/// # Safety
/// `b`, `rows`, `runs`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_fold_members(
    b: *mut c_void,
    rows: *const SiftScopeRowsC,
    map: *const SiftScopeDictMapC,
    runs: *const SiftMemberRunC,
    nruns: u32,
    nuniq: u32,
    out: *mut *mut SiftMemberFoldC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view, spec, and `rows`.
    let (v, sp, rr) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp, &*rows)
    };
    let sh = sp.shape;
    let ht = sp.time_leaf >= 0;
    let l1_meas = sbld_l1_meas_only(&sp);
    let rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));

    // SAFETY: creates or resets `b.fold_cx`.
    let mut fold_cx = unsafe { *v.fold_cx_ptr };
    if fold_cx.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            sift_f2a_allocset_create(v.mcxt, c"scope member folds".as_ptr(), &mut fold_cx, err)
        });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *v.fold_cx_ptr = fold_cx };
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_reset(fold_cx) };
    }

    // SAFETY: switches into `fold_cx` and allocates zeroed `SiftMemberFold` array.
    let old_cx = unsafe { sift_f2a_mcxt_switch(fold_cx) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let folds = unsafe {
        palloc_in(
            fold_cx,
            size_of::<SiftMemberFoldC>() * (nuniq as usize),
            true,
        )
    }
    .cast::<SiftMemberFoldC>();

    let mut status = SiftStatus::Ok;
    for ri in 0..(nruns as usize) {
        // SAFETY: `ri < nruns` and `rn.uid < nuniq`.
        let rn = unsafe { &*runs.add(ri) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mf = unsafe { &mut *folds.add(rn.uid as usize) };
        let is_excl = rn.excl != 0;
        let (all, mo, dy) = if is_excl {
            (
                &mut mf.excl_all as *mut SiftScopeCubeAccC,
                &mut mf.excl_months as *mut SiftScopeMonthTableC,
                &mut mf.excl_days as *mut SiftScopeDayTableC,
            )
        } else {
            (
                &mut mf.all as *mut SiftScopeCubeAccC,
                &mut mf.months as *mut SiftScopeMonthTableC,
                &mut mf.days as *mut SiftScopeDayTableC,
            )
        };
        // SAFETY: `rn.start < rows.n`.
        mf.member = unsafe { *rr.member.add(rn.start as usize) };
        let (has_flag, cnt_slot) = if is_excl {
            (&mut mf.has_excl, &mut mf.nexcl)
        } else {
            (&mut mf.has_inc, &mut mf.ninc)
        };
        if !*has_flag {
            // SAFETY: initializes member fold accumulators.
            status = unsafe { scube_init_inner(all, sh, err) };
            if !status.is_ok() {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_smonth_init(mo);
                sift_sday_init(dy);
            }
            *has_flag = true;
        }
        *cnt_slot += u32::from(rn.len);
        let start = u32::from(rn.start);
        let end = start + u32::from(rn.len);
        for r in start..end {
            // SAFETY: folds row `r` into `all`, optional `mo`, and `dy`.
            status = unsafe { scube_add_row_inner(all, rows, r, map, sp.bin_cut_ptr, err) };
            if !status.is_ok() {
                break;
            }
            if ht
                && !rr.time.is_null()
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && (rr.time_null.is_null() || unsafe { *rr.time_null.add(r as usize) == 0 })
            {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ts = unsafe { *rr.time.add(r as usize) };
                if is_excl || l1_meas || !rdm || !sift_day_time_ok(ts) {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_smonth_add_rows(mo, sh, rows, &r, 1, map, sp.bin_cut_ptr, err)
                    };
                    if !status.is_ok() {
                        break;
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    sift_rs_f2a_sday_add_rows(dy, sh, rows, &r, 1, map, sp.bin_cut_ptr, err)
                };
                if !status.is_ok() {
                    break;
                }
            }
        }
        if !status.is_ok() {
            break;
        }
    }

    if status.is_ok() {
        let mut add = 0u64;
        for u in 0..(nuniq as usize) {
            // SAFETY: `u < nuniq`.
            let mf = unsafe { &*folds.add(u) };
            add += u64::from(mf.has_inc) + u64::from(mf.has_excl);
        }
        // SAFETY: records optional SIFT_TESTING fanout folds counter.
        unsafe {
            sift_f2a_bld_testing_fanout_folds(add);
            *out = folds;
        }
    }
    // SAFETY: restores previous memory context.
    unsafe { sift_f2a_mcxt_switch(old_cx) };
    status
}

/// FFI entrypoint for `sift_sbld_free_member_folds`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_free_member_folds(b: *mut c_void) {
    // SAFETY: resets `b.fold_cx` if allocated.
    unsafe {
        let v = bld_view(b);
        let fold_cx = *v.fold_cx_ptr;
        if !fold_cx.is_null() {
            sift_f2a_mcxt_reset(fold_cx);
        }
    }
}

/// FFI entrypoint for `sift_sbld_cut_excl_rows`.
///
/// # Safety
/// `b`, `k`, and `rows` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_cut_excl_rows(
    b: *const c_void,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    map: *const SiftScopeDictMapC,
    start: u32,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp, rr) = unsafe {
        let v = bld_view(b.cast_mut());
        let sp = bld_spec(&v);
        (v, sp, &*rows)
    };
    let _ = v;
    let mut rids = [0u32; SIFT_GRANULE_ROWS];
    for (j, rid) in rids.iter_mut().enumerate().take(len as usize) {
        *rid = start + (j as u32);
    }
    if sbld_l1_meas_only(&sp) {
        // SAFETY: delegates to L1-meas excluded cut.
        crate::try_status!(unsafe {
            sift_rs_f2a_sbld_cut_excl_l1_meas(b, k, rows, rids.as_ptr(), len, map, err)
        });
    } else {
        // SAFETY: `k.l1_excl` is non-null.
        let l1e = unsafe { (*k).l1_excl };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            sift_rs_f2a_scube_add_rows(
                &mut (*l1e).all,
                rows,
                rids.as_ptr(),
                len,
                map,
                sp.bin_cut_ptr,
                err,
            )
        });
        if sp.time_leaf >= 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe {
                sift_rs_f2a_smonth_add_rows(
                    &mut (*l1e).months,
                    sp.shape,
                    rows,
                    rids.as_ptr(),
                    len,
                    map,
                    sp.bin_cut_ptr,
                    err,
                )
            });
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe {
                sift_rs_f2a_sday_add_rows(
                    &mut (*l1e).days,
                    sp.shape,
                    rows,
                    rids.as_ptr(),
                    len,
                    map,
                    sp.bin_cut_ptr,
                    err,
                )
            });
        }
    }
    if sp.time_leaf >= 0 && !rr.time.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let arr = unsafe { (*k).narrivals };
        for &rid in &rids[..(len as usize)] {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if rr.time_null.is_null() || unsafe { *rr.time_null.add(rid as usize) == 0 } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ts = unsafe { *rr.time.add(rid as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                crate::try_status!(unsafe {
                    sift_rs_f2a_mmap_add(&mut (*k).mmap, sift_scope_month_of(ts), arr, err)
                });
            }
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_cut_excl_l1_meas`.
///
/// # Safety
/// `b`, `k`, `rows`, and `sel` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_cut_excl_l1_meas(
    b: *const c_void,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads spec and ensures `k.excl`.
    let (sp, rr) = unsafe {
        let v = bld_view(b.cast_mut());
        (bld_spec(&v), &*rows)
    };
    let sh = sp.shape;
    let l1_sh = sbld_l1_shape(&sp);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_ensure_excl(b, k, err) });
    // SAFETY: `k.excl` and `k.l1_excl` are non-null.
    let (l2e, l1e) = unsafe { ((*k).excl, (*k).l1_excl) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        sift_rs_f2a_scube_add_rows(&mut (*l2e).all, rows, sel, nsel, map, sp.bin_cut_ptr, err)
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        sift_rs_f2a_scube_add_rows(
            &mut (*l1e).all,
            rows,
            sel,
            nsel,
            ptr::null(),
            sp.bin_cut_ptr,
            err,
        )
    });
    if sp.time_leaf >= 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            sift_rs_f2a_smonth_add_rows(
                &mut (*l2e).months,
                sh,
                rows,
                sel,
                nsel,
                map,
                sp.bin_cut_ptr,
                err,
            )
        });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            sift_rs_f2a_sday_add_rows(
                &mut (*l1e).days,
                l1_sh,
                rows,
                sel,
                nsel,
                ptr::null(),
                sp.bin_cut_ptr,
                err,
            )
        });
        if !rr.time.is_null() {
            for i in 0..(nsel as usize) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let er = unsafe { *sel.add(i) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if (rr.time_null.is_null() || unsafe { *rr.time_null.add(er as usize) == 0 })
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    && !sift_day_time_ok(unsafe { *rr.time.add(er as usize) })
                {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    crate::try_status!(unsafe {
                        sift_rs_f2a_smonth_add_rows(
                            &mut (*l1e).months,
                            l1_sh,
                            rows,
                            &er,
                            1,
                            ptr::null(),
                            sp.bin_cut_ptr,
                            err,
                        )
                    });
                }
            }
        }
    }
    SiftStatus::Ok
}

#[inline]
fn meas_mask_from_ne_bytes(b: [u8; size_of::<SiftMeasMaskC>()]) -> SiftMeasMaskC {
    let mut lo = [0u8; 8];
    let mut hi = [0u8; 8];
    lo.copy_from_slice(&b[0..8]);
    hi.copy_from_slice(&b[8..16]);
    SiftMeasMaskC {
        w: [u64::from_ne_bytes(lo), u64::from_ne_bytes(hi)],
    }
}

/// FFI entrypoint for `sift_sbld_l1_materialize`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_l1_materialize(
    b: *mut c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view, spec, and `k`.
    let (v, sp, kr) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp, &mut *k)
    };
    if kr.l1_rows.len == 0 {
        return SiftStatus::Ok;
    }
    let sh = sp.shape;
    let l1_sh = sbld_l1_shape(&sp);
    let l1_meas = sbld_l1_meas_only(&sp);
    let ht = sp.time_leaf >= 0;
    let rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));

    // SAFETY: `kr.l1_rows.data` spans `kr.l1_rows.len` bytes.
    let buf = unsafe {
        core::slice::from_raw_parts(kr.l1_rows.data.cast::<u8>(), kr.l1_rows.len as usize)
    };
    let mut c = WireSlice::new(buf);
    let mut ts = 0i64;
    let mut dim_v = [0i64; SIFT_SCOPE_DIMS_CAP];
    let mut meas_v = [0i64; SIFT_SCOPE_MEAS_CAP as usize];
    let mut dset_v = [0i64; SIFT_SCOPE_DSETS_CAP];
    let zero_v = 0i64;
    let one_null = 1u8;

    while c.pos < c.data.len() && !c.bad {
        let mut vm_bytes = [0u8; size_of::<SiftMeasMaskC>()];
        let mut sm_bytes = [0u8; size_of::<SiftMeasMaskC>()];
        let mut hw_bytes = [0u8; 4];
        c.get_bytes(&mut vm_bytes);
        c.get_bytes(&mut sm_bytes);
        c.get_bytes(&mut hw_bytes);
        let valid_mask = meas_mask_from_ne_bytes(vm_bytes);
        let skip_mask = meas_mask_from_ne_bytes(sm_bytes);
        let hdr_word = u32::from_ne_bytes(hw_bytes);
        let dim_mask = (hdr_word & 0xFFFF) as u16;
        let hdr_flags = (hdr_word >> 16) as u16;
        let has_t = (hdr_flags & 1) != 0;

        let mut sr = MaybeUninit::<SiftScopeRowsC>::zeroed();
        // SAFETY: zero-initialized `SiftScopeRowsC` is valid.
        let sr = unsafe { sr.assume_init_mut() };
        if has_t {
            let mut ts_bytes = [0u8; 8];
            c.get_bytes(&mut ts_bytes);
            ts = i64::from_ne_bytes(ts_bytes);
            sr.time = &ts;
        }
        for (d, dv) in dim_v.iter_mut().enumerate().take(usize::from(sh.ndims)) {
            if (dim_mask & (1u16 << d)) != 0 {
                *dv = wire_unzig(c.get_var());
                sr.dim[d] = dv;
            }
        }
        for (m, mv) in meas_v.iter_mut().enumerate().take(usize::from(sh.nmeas)) {
            if mm_test(skip_mask, m as u32) {
                continue;
            }
            if mm_test(valid_mask, m as u32) {
                let mut mv_bytes = [0u8; 8];
                c.get_bytes(&mut mv_bytes);
                *mv = i64::from_ne_bytes(mv_bytes);
                sr.meas[m] = mv;
            } else {
                sr.meas[m] = &zero_v;
                sr.meas_null[m] = &one_null;
            }
        }
        sr.dset_ovf_mask = 0;
        for (d, dv) in dset_v.iter_mut().enumerate().take(usize::from(sh.ndsets)) {
            if (hdr_flags & (1u16 << (1 + d))) != 0 {
                *dv = wire_unzig(c.get_var());
                sr.dset[d] = dv;
            } else if (hdr_flags & (1u16 << (5 + d))) != 0 {
                sr.dset_ovf_mask |= 1u8 << d;
            }
        }
        if c.bad {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: truncated L1 row buffer",
            );
        }
        sr.n = 1;
        // SAFETY: folds materialized single row into `k`.
        crate::try_status!(unsafe {
            scube_add_row_inner(&mut kr.l1_all, sr, 0, ptr::null(), sp.bin_cut_ptr, err)
        });
        if l1_meas {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe {
                scube_add_row_inner(&mut kr.l2_all, sr, 0, ptr::null(), sp.bin_cut_ptr, err)
            });
        }
        if ht && has_t {
            if l1_meas {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                crate::try_status!(unsafe {
                    sift_rs_f2a_smonth_add_rows(
                        &mut kr.l2_months,
                        sh,
                        sr,
                        ptr::null(),
                        1,
                        ptr::null(),
                        sp.bin_cut_ptr,
                        err,
                    )
                });
            }
            if !rdm || !sift_day_time_ok(ts) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                crate::try_status!(unsafe {
                    sift_rs_f2a_smonth_add_rows(
                        &mut kr.l1_months,
                        l1_sh,
                        sr,
                        ptr::null(),
                        1,
                        ptr::null(),
                        sp.bin_cut_ptr,
                        err,
                    )
                });
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe {
                sift_rs_f2a_sday_add_rows(
                    &mut kr.l1_days,
                    l1_sh,
                    sr,
                    ptr::null(),
                    1,
                    ptr::null(),
                    sp.bin_cut_ptr,
                    err,
                )
            });
        }
    }

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let budget = unsafe { *v.budget };
    let keep_cap = if budget < 2 * SIFT_L1_ROWBUF_FOLD_SMALL {
        BLCKSZ.max(budget / 16)
    } else {
        SIFT_L1_ROWBUF_KEEP
    };
    if (kr.l1_rows.maxlen as usize) > keep_cap {
        // SAFETY: releases oversized row buffer.
        unsafe {
            pfree(kr.l1_rows.data.cast::<c_void>());
            kr.l1_rows = StringInfoDataC::default();
        }
    } else {
        kr.l1_rows.len = 0;
    }
    SiftStatus::Ok
}
