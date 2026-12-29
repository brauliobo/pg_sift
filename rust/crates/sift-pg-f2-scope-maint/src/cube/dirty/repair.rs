use super::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub(crate) fn sift_scube_set_time(
    d: &mut SiftScopeCubeAccC,
    time_min: i64,
    time_max: i64,
    time_nn: u64,
    time_min_cnt: u64,
    time_max_cnt: u64,
) {
    d.has_time = true;
    d.time_min = time_min;
    d.time_max = time_max;
    d.time_nn = time_nn;
    d.time_min_cnt = time_min_cnt;
    d.time_max_cnt = time_max_cnt;
}
fn apply_cube_meas_repair(
    dr: &mut SiftScopeCubeAccC,
    sr: &SiftScopeCubeAccC,
    nmeas: u32,
    loss: &SiftScopeSubLossC,
    fix_time: bool,
) {
    let n = nmeas as usize;
    let (dst, src) = unsafe { (opt_slice_mut(dr.leaf, n), opt_slice(sr.leaf, n)) };
    repair_leaf_array(dst, src, sr.row_count, loss);
    if fix_time && sr.has_time {
        sift_scube_set_time(
            dr,
            sr.time_min,
            sr.time_max,
            sr.time_nn,
            sr.time_min_cnt,
            sr.time_max_cnt,
        );
    }
}
fn repair_leaf_array(
    dst: &mut [SiftScopeLeafAggC],
    src: &[SiftScopeLeafAggC],
    src_rows: u64,
    loss: &SiftScopeSubLossC,
) {
    for (m, (dl, sl)) in dst.iter_mut().zip(src).enumerate() {
        let m = m as u32;
        if mm_test(loss.float_leaves, m) {
            dl.sum_f = sl.sum_f;
        }
        if mm_test(loss.leaves, m) && src_rows > sl.nnull {
            dl.min = sl.min;
            dl.max = sl.max;
            dl.min_cnt = sl.min_cnt;
            dl.max_cnt = sl.max_cnt;
        }
    }
}
fn apply_month_table_repair(
    dr: &mut SiftScopeMonthTableC,
    src: &SiftScopeMonthTableC,
    nmeas: u32,
    loss: &SiftScopeSubLossC,
    fix_time: bool,
) {
    for de in unsafe { opt_slice_mut(dr.e, dr.n as usize) } {
        let rm = unsafe { sift_smonth_find(src, de.month_id) };
        if let Some(rm) = unsafe { rm.as_ref() } {
            apply_cube_meas_repair(&mut de.cube, rm, nmeas, loss, fix_time);
        }
    }
}
fn apply_day_table_repair(
    dr: &mut SiftScopeDayTableC,
    sr: &SiftScopeDayTableC,
    l1_sh: SiftScopeShapeC,
    loss: &SiftScopeSubLossC,
    fix_time: bool,
) {
    unsafe {
        let dn = usize::from(dr.shape.nmeas);
        let sn = usize::from(l1_sh.nmeas);
        for de in opt_slice_mut(dr.e, dr.n as usize) {
            for se in sift_pg_base::guard::opt_slice(sr.e, sr.n as usize) {
                if se.day_id == de.day_id {
                    let (dst, src) = (
                        opt_slice_mut(dr.meas.add(de.slot as usize * dn), dn),
                        opt_slice(sr.meas.add(se.slot as usize * sn), dn),
                    );
                    repair_leaf_array(dst, src, se.row_count, loss);
                    if fix_time && se.has_time {
                        de.has_time = true;
                        de.time_min = se.time_min;
                        de.time_max = se.time_max;
                        de.time_nn = se.time_nn;
                        de.time_min_cnt = se.time_min_cnt;
                        de.time_max_cnt = se.time_max_cnt;
                    }
                    break;
                }
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_repair_l2_from_l1(
    old: *const SiftScopeMetaC,
    p: *const SiftCubeKeyPlanC,
    patched: *const SiftKeyNodeRecC,
    l2: *mut SiftKeySubStateC,
    loss_all: &SiftScopeSubLossC,
    time_all: bool,
    loss_mo: &SiftScopeSubLossC,
    time_mo: bool,
    loss_day: &SiftScopeSubLossC,
    time_day: bool,
    loss_ex: &SiftScopeSubLossC,
    time_ex: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (pr, l2r, la, lm, ld, le) =
            (&*p, &mut *l2, &*loss_all, &*loss_mo, &*loss_day, &*loss_ex);
        let leaf_loss = SiftScopeSubLossC {
            leaves: la.leaves,
            float_leaves: la.float_leaves,
            ..Default::default()
        };
        let need_all = sub_loss_any_leaf(&leaf_loss) || time_all;
        let need_mo = sub_loss_any_leaf(lm) || time_mo;
        let need_day = sub_loss_any_leaf(ld) || time_day;
        let need_ex = !l2r.excl.is_null() && (sub_loss_any_leaf(le) || time_ex);
        if !need_all && !need_mo && !need_day && !need_ex {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let mut r_all: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let mut r_mo: SiftScopeMonthTableC = FromZeros::new_zeroed();
        let mut r_day: SiftScopeDayTableC = FromZeros::new_zeroed();
        let mut r_ex: SiftKeySubStateC = FromZeros::new_zeroed();
        crate::try_status!(crate::status_of(
            err,
            scube_init_inner(&raw mut r_all, l2r.l1_sh)
        ));
        sift_smonth_init(&raw mut r_mo);
        sift_sday_init(&raw mut r_day);
        let st = crate::status_of(
            err,
            sift_rs_f2a_scope_sub_state_init(
                &raw mut r_ex,
                l2r.l1_sh,
                l2r.has_time,
                l2r.dual_excl,
                l2r.null_filt,
            ),
        );
        if !st.is_ok() {
            sift_scube_free(&raw mut r_all);
            sift_smonth_free(&raw mut r_mo);
            sift_sday_free(&raw mut r_day);
            return st;
        }
        let (r_all, r_mo, r_day, r_ex) = (&mut r_all, &mut r_mo, &mut r_day, &mut r_ex);
        let mut seen_all = mm_zero();
        let mut ok = true;
        let mut status = SiftStatus::Ok;
        let (l1_first, l1_count) = ((*pr.old).l1_first, (*pr.old).l1_count);
        for i in 0..l1_count {
            if !ok || !status.is_ok() {
                break;
            }
            if !pr.dirty_node.is_null() && *pr.dirty_node.add(i as usize) {
                continue;
            }
            let mut n_all = SiftScopeCubeAccC::default();
            let mut n_mo = SiftScopeMonthTableC::default();
            let mut n_day = SiftScopeDayTableC::default();
            let mut n_ex = SiftKeySubStateC::default();
            sift_smonth_init(&raw mut n_mo);
            sift_sday_init(&raw mut n_day);
            status = crate::status_of(
                err,
                sift_rs_f2a_scope_sub_state_init(
                    &raw mut n_ex,
                    l2r.l1_sh,
                    l2r.has_time,
                    l2r.dual_excl,
                    l2r.null_filt,
                ),
            );
            if !status.is_ok() {
                break;
            }
            let has_patched = !patched.is_null() && { !(*patched.add(i as usize)).block.is_null() };
            if has_patched {
                let pr_rec = &*patched.add(i as usize);
                let nd = &pr_rec.node;
                let blk = pr_rec.block;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_scube_read_bytes(
                        blk.add(nd.all_cube_off as usize),
                        nd.all_cube_len,
                        &raw mut n_all,
                        true,
                        true,
                        &mut ok,
                    ),
                );
                if status.is_ok() && ok {
                    status =
                        crate::status_of(err, project_cube_to_shape(&raw mut n_all, l2r.l1_sh));
                }
                if status.is_ok() && ok && nd.nmonths > 0 {
                    match load_node_months(
                        blk,
                        0,
                        nd.month_dir_off,
                        u32::from(nd.nmonths),
                        l2r.l1_sh,
                        &raw mut n_mo,
                        err,
                    ) {
                        Ok(v) => ok = v,
                        Err(st) => status = st,
                    }
                }
                if status.is_ok() && ok && nd.day_len > 0 {
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_l1_days_read(
                            blk.add(nd.day_off as usize),
                            nd.day_len,
                            &raw mut n_day,
                            &mut ok,
                        ),
                    );
                }
                if status.is_ok() && ok && (nd.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0 {
                    if n_day.n > 0 {
                        status = crate::status_of(
                            err,
                            sift_rs_f2a_smonth_from_days(
                                &raw mut n_mo,
                                l2r.l1_sh,
                                &raw const n_day,
                            ),
                        );
                    }
                }
                if status.is_ok() && ok && l2r.dual_excl && nd.excl_len > 0 {
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_scope_sub_state_ensure_excl(&raw mut n_ex),
                    );
                    if status.is_ok() {
                        let ex = &mut *n_ex.excl;
                        status = crate::status_of(
                            err,
                            sift_rs_f2a_l1_excl_read(
                                blk.add(nd.excl_off as usize),
                                nd.excl_len,
                                &mut ex.all,
                                &mut ex.months,
                                &mut ex.days,
                                &mut ok,
                            ),
                        );
                        if status.is_ok() && ok && !shape_equal_ref(&ex.all.shape, &l2r.l1_sh) {
                            status = crate::status_of(
                                err,
                                project_cube_to_shape(&mut ex.all, l2r.l1_sh),
                            );
                            for j in 0..(ex.months.n as usize) {
                                if !status.is_ok() {
                                    break;
                                }
                                status = crate::status_of(
                                    err,
                                    project_cube_to_shape(
                                        &mut (*ex.months.e.add(j)).cube,
                                        l2r.l1_sh,
                                    ),
                                );
                            }
                        }
                    }
                }
            } else {
                let mut nd = SiftScopeL1NodeC::default();
                status = crate::status_of(err, sift_f2a_scope_node_at(old, l1_first + i, &mut nd));
                if status.is_ok() {
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_scope_load_l1_node_state(
                            old,
                            &nd,
                            l2r.l1_sh,
                            l2r.dual_excl,
                            &raw mut n_all,
                            &raw mut n_mo,
                            &raw mut n_day,
                            &raw mut n_ex,
                            &mut ok,
                        ),
                    );
                }
            }
            if status.is_ok() && ok {
                let na = &mut n_all;
                if need_all {
                    sift_scope_fold_repair(
                        &mut *r_all,
                        na,
                        &mut l2r.all,
                        &leaf_loss,
                        &mut seen_all,
                    );
                    if time_all {
                        crate::f2::cube::cube::ops::scube_merge_time(r_all, na);
                    }
                }
                if need_mo {
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_smonth_merge(r_mo, l2r.l1_sh, &raw const n_mo, ptr::null()),
                    );
                }
                if status.is_ok() && need_day {
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_sday_merge(r_day, l2r.l1_sh, &raw const n_day, ptr::null()),
                    );
                }
                if status.is_ok() && need_ex {
                    let nex_ptr = n_ex.excl;
                    if !nex_ptr.is_null() {
                        status =
                            crate::status_of(err, sift_rs_f2a_scope_sub_state_ensure_excl(r_ex));
                        if status.is_ok() {
                            let (rex, nex) = (&mut *r_ex.excl, &*nex_ptr);
                            status = crate::status_of(
                                err,
                                scube_merge_inner(&mut rex.all, &nex.all, ptr::null()),
                            );
                            if status.is_ok() {
                                status = crate::status_of(
                                    err,
                                    sift_rs_f2a_smonth_merge(
                                        &mut rex.months,
                                        l2r.l1_sh,
                                        &nex.months,
                                        ptr::null(),
                                    ),
                                );
                            }
                            if status.is_ok() {
                                status = crate::status_of(
                                    err,
                                    sift_rs_f2a_sday_merge(
                                        &mut rex.days,
                                        l2r.l1_sh,
                                        &nex.days,
                                        ptr::null(),
                                    ),
                                );
                            }
                        }
                    }
                }
                sift_scube_free(na);
            }
            sift_smonth_free(&raw mut n_mo);
            sift_sday_free(&raw mut n_day);
            sift_scope_sub_state_free(&raw mut n_ex);
        }
        if status.is_ok() && ok {
            if need_all {
                sift_scope_apply_repair(&mut l2r.all, &mut *r_all, &leaf_loss, seen_all);
                if time_all {
                    l2r.all.has_time = r_all.has_time;
                    l2r.all.time_min = r_all.time_min;
                    l2r.all.time_max = r_all.time_max;
                    l2r.all.time_nn = r_all.time_nn;
                    l2r.all.time_min_cnt = r_all.time_min_cnt;
                    l2r.all.time_max_cnt = r_all.time_max_cnt;
                }
            }
            if need_mo {
                apply_month_table_repair(
                    &mut l2r.months,
                    r_mo,
                    u32::from(l2r.shape.nmeas),
                    lm,
                    time_mo,
                );
            }
            if need_day {
                apply_day_table_repair(&mut l2r.days, r_day, l2r.l1_sh, ld, time_day);
            }
            if need_ex && !r_ex.excl.is_null() {
                let (lex, rex) = (&mut *l2r.excl, &*r_ex.excl);
                let nm = u32::from(l2r.shape.nmeas);
                apply_cube_meas_repair(&mut lex.all, &rex.all, nm, le, time_ex);
                apply_month_table_repair(&mut lex.months, &rex.months, nm, le, time_ex);
                apply_day_table_repair(&mut lex.days, &rex.days, l2r.l1_sh, le, time_ex);
            }
        }
        sift_scube_free(r_all);
        sift_smonth_free(r_mo);
        sift_sday_free(r_day);
        sift_scope_sub_state_free(r_ex);
        crate::try_status!(status);
        *ok_out = ok;
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_rs_f2a_scope_fold_node_days_range(
    m: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    excl: bool,
    lo_day: i32,
    hi_day: i32,
    meas_mask: crate::f2::cube::abi::SiftMeasMaskC,
    days: *mut SiftScopeDayTableC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (_mr, ndr) = (&*m, &*nd);
        let len = if excl { ndr.excl_len } else { ndr.day_len };
        if len == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let off = if excl { ndr.excl_off } else { ndr.day_off };
        let base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            ndr.ref_off
        };
        let (owned, bytes) =
            match crate::f2::cube::dirty::view_l1_node_span(m, nd, off - base, len, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        let st = if excl {
            match crate::f2::cube::dayblock::l1_excl_fold_days_range_inner(
                bytes,
                len,
                lo_day,
                hi_day,
                meas_mask,
                ptr::null_mut(),
                ptr::null_mut(),
                days,
                err,
            ) {
                Ok(ok) => {
                    *ok_out = ok;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        } else {
            crate::status_of(
                err,
                crate::f2::cube::dayblock::sift_rs_f2a_l1_days_read_range(
                    bytes, len, lo_day, hi_day, meas_mask, days, ok_out,
                ),
            )
        };
        pfree(owned);
        st
    })
}
pub unsafe fn sift_rs_f2a_scope_fold_node_days(
    m: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    excl: bool,
    days: *mut SiftScopeDayTableC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_scope_fold_node_days_range(
            m,
            nd,
            excl,
            i32::MIN,
            i32::MAX,
            crate::f2::cube::extrema::mm_all(),
            days,
            ok_out,
        )
    }
}
use crate::check_status;
use crate::cube::part_contrib_codec::ColdTables;
pub(crate) struct ColdSource<'a> {
    pub(crate) old: *const SiftScopeMetaC,
    pub(crate) root: &'a SiftScopeL2RootC,
    pub(crate) dirty: &'a [u64],
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) dual: bool,
}
impl ColdSource<'_> {
    pub(crate) unsafe fn fold(
        &self,
        tables: &mut ColdTables,
        cubes: bool,
        err: *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        unsafe {
            let has_time = (*self.old).hdr.time_leaf >= 0;
            for i in 0..self.root.l1_count {
                let mut node = SiftScopeL1NodeC::default();
                check_status(crate::status_of(
                    err,
                    sift_f2a_scope_node_at(self.old, self.root.l1_first + i, &mut node),
                ))?;
                let mut pid = 0;
                check_status(crate::status_of(
                    err,
                    sift_f2a_scope_node_part_id(self.old, &node, &mut pid),
                ))?;
                if pid == 0 || self.dirty.binary_search(&pid).is_ok() {
                    continue;
                }
                check_status(tables.ensure(self.shape, has_time, err))?;
                if cubes {
                    if !self.merge_node(tables, &node, err)? {
                        return Ok(false);
                    }
                } else {
                    let mut ok = false;
                    if !tables.days.is_null() {
                        check_status(crate::status_of(
                            err,
                            sift_rs_f2a_scope_fold_node_days(
                                self.old,
                                &node,
                                false,
                                tables.days,
                                &mut ok,
                            ),
                        ))?;
                        if !ok {
                            return Ok(false);
                        }
                    }
                    if self.dual && node.excl_len > 0 {
                        check_status(crate::status_of(
                            err,
                            crate::cube::ensure_key_excl(&mut tables.excl, self.shape),
                        ))?;
                        ok = false;
                        check_status(crate::status_of(
                            err,
                            sift_rs_f2a_scope_fold_node_days(
                                self.old,
                                &node,
                                true,
                                &mut (*tables.excl).days,
                                &mut ok,
                            ),
                        ))?;
                        if !ok {
                            return Ok(false);
                        }
                    }
                }
            }
            Ok(true)
        }
    }
    unsafe fn merge_node(
        &self,
        tables: &mut ColdTables,
        node: &SiftScopeL1NodeC,
        err: *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        unsafe {
            let shape = self.shape;
            let mut all = SiftScopeCubeAccC::default();
            let mut months = SiftScopeMonthTableC::default();
            let mut days = SiftScopeDayTableC::default();
            let mut state = SiftKeySubStateC {
                shape,
                ..Default::default()
            };
            let mut ok = false;
            check_status(crate::status_of(
                err,
                sift_rs_f2a_scope_load_l1_node_state(
                    self.old,
                    node,
                    shape,
                    self.dual,
                    &mut all,
                    &mut months,
                    &mut days,
                    &mut state,
                    &mut ok,
                ),
            ))?;
            if !ok {
                return Ok(false);
            }
            let result = (|| {
                check_status(crate::status_of(
                    err,
                    scube_merge_inner(tables.all, &all, ptr::null()),
                ))?;
                if !tables.months.is_null() {
                    check_status(crate::status_of(
                        err,
                        sift_rs_f2a_smonth_merge(tables.months, shape, &months, ptr::null()),
                    ))?;
                }
                if !tables.days.is_null() {
                    check_status(crate::status_of(
                        err,
                        sift_rs_f2a_sday_merge(tables.days, shape, &days, ptr::null()),
                    ))?;
                }
                if self.dual
                    && let Some(src) = state.excl.as_ref()
                {
                    check_status(crate::status_of(
                        err,
                        crate::cube::ensure_key_excl(&mut tables.excl, shape),
                    ))?;
                    let dst = &mut *tables.excl;
                    check_status(crate::status_of(
                        err,
                        scube_merge_inner(&mut dst.all, &src.all, ptr::null()),
                    ))?;
                    check_status(crate::status_of(
                        err,
                        sift_rs_f2a_smonth_merge(&mut dst.months, shape, &src.months, ptr::null()),
                    ))?;
                    check_status(crate::status_of(
                        err,
                        sift_rs_f2a_sday_merge(&mut dst.days, shape, &src.days, ptr::null()),
                    ))?;
                }
                Ok(true)
            })();
            sift_scube_free(&mut all);
            sift_smonth_free(&mut months);
            sift_sday_free(&mut days);
            sift_scope_sub_state_free(&mut state);
            result
        }
    }
}
