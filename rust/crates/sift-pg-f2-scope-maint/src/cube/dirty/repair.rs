use super::*;
use crate::cube::object::node_at;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
        sift_scube_set_time(dr, sr.time_min, sr.time_max, sr.time_nn, sr.time_min_cnt, sr.time_max_cnt);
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
        if let Some(rm) = unsafe { sift_smonth_find(src, de.month_id) } {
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
    let dn = usize::from(dr.shape.nmeas);
    let _ = l1_sh;
    for idx in 0..(dr.n as usize) {
        let (de, dst) = dr.entry_and_leaves_mut(idx);
        for se in sr.entries() {
            if se.day_id == de.day_id {
                let src = &sr.leaf_slice(se.slot)[..dn];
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
pub(crate) unsafe fn sift_rs_f2a_scope_repair_l2_from_l1(
    old: &SiftScopeMetaC,
    p: &SiftCubeKeyPlanC,
    patched: &[SiftKeyNodeRecC],
    l2: &mut SiftKeySubStateC,
    loss_all: &SiftScopeSubLossC,
    time_all: bool,
    loss_mo: &SiftScopeSubLossC,
    time_mo: bool,
    loss_day: &SiftScopeSubLossC,
    time_day: bool,
    loss_ex: &SiftScopeSubLossC,
    time_ex: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (pr, l2r, la, lm, ld, le) = (&*p, &mut *l2, &*loss_all, &*loss_mo, &*loss_day, &*loss_ex);
        let leaf_loss = SiftScopeSubLossC { leaves: la.leaves, float_leaves: la.float_leaves, ..Default::default() };
        let need_all = sub_loss_any_leaf(&leaf_loss) || time_all;
        let need_mo = sub_loss_any_leaf(lm) || time_mo;
        let need_day = sub_loss_any_leaf(ld) || time_day;
        let need_ex = !l2r.excl.is_null() && (sub_loss_any_leaf(le) || time_ex);
        if !need_all && !need_mo && !need_day && !need_ex {
            return Ok(true);
        }
        let mut repair = SubStateGuard(SiftKeySubStateC { shape: l2r.l1_sh, ..Default::default() });
        let r = &mut repair.0;
        scube_init_inner(&mut r.all, r.shape)?;
        let mut seen_all = mm_zero();
        let (l1_first, l1_count) = ((&*pr.old).l1_first, (&*pr.old).l1_count);
        for i in 0..l1_count {
            if !pr.dirty_node.is_null()
                && sift_pg_base::guard::opt_slice(pr.dirty_node, (l1_count) as usize)[i as usize]
            {
                continue;
            }
            let mut guard =
                SubStateGuard(SiftKeySubStateC { shape: l2r.l1_sh, dual_excl: l2r.dual_excl, ..Default::default() });
            let node = &mut guard.0;
            let patch = patched.get(i as usize).filter(|p| !p.block.is_null());
            let loaded = if let Some(patch) = patch {
                let bytes = sift_pg_base::guard::opt_slice(patch.block.cast(), patch.block_len as usize);
                read_node_block(&patch.node, bytes, 0, node)?
            } else {
                sift_rs_f2a_scope_load_l1_node_state(old, &node_at(old, l1_first + i)?, node)?
            };
            if !loaded {
                return Ok(false);
            }
            if need_all {
                sift_scope_fold_repair(&mut r.all, &node.all, &mut l2r.all, &leaf_loss, &mut seen_all)?;
                if time_all {
                    crate::f2::cube::cube::ops::scube_merge_time(&mut r.all, &node.all);
                }
            }
            if need_mo {
                sift_rs_f2a_smonth_merge(&mut r.months, l2r.l1_sh, &node.months)?;
            }
            if need_day {
                sift_rs_f2a_sday_merge(&mut r.days, l2r.l1_sh, &node.days)?;
            }
            if need_ex && let Some(nex) = node.excl.as_ref() {
                crate::cube::ensure_key_excl(&mut r.excl, r.shape)?;
                let rex = &mut *r.excl;
                scube_merge_inner(&mut rex.all, &nex.all)?;
                sift_rs_f2a_smonth_merge(&mut rex.months, l2r.l1_sh, &nex.months)?;
                sift_rs_f2a_sday_merge(&mut rex.days, l2r.l1_sh, &nex.days)?;
            }
        }
        if need_all {
            sift_scope_apply_repair(&mut l2r.all, &mut r.all, &leaf_loss, seen_all);
            if time_all {
                l2r.all.has_time = r.all.has_time;
                l2r.all.time_min = r.all.time_min;
                l2r.all.time_max = r.all.time_max;
                l2r.all.time_nn = r.all.time_nn;
                l2r.all.time_min_cnt = r.all.time_min_cnt;
                l2r.all.time_max_cnt = r.all.time_max_cnt;
            }
        }
        if need_mo {
            apply_month_table_repair(&mut l2r.months, &r.months, u32::from(l2r.shape.nmeas), lm, time_mo);
        }
        if need_day {
            apply_day_table_repair(&mut l2r.days, &r.days, l2r.l1_sh, ld, time_day);
        }
        if need_ex && !r.excl.is_null() {
            let (lex, rex) = (&mut *l2r.excl, &*r.excl);
            let nm = u32::from(l2r.shape.nmeas);
            apply_cube_meas_repair(&mut lex.all, &rex.all, nm, le, time_ex);
            apply_month_table_repair(&mut lex.months, &rex.months, nm, le, time_ex);
            apply_day_table_repair(&mut lex.days, &rex.days, l2r.l1_sh, le, time_ex);
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_fold_node_days_range(
    m: &SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    excl: bool,
    lo_day: i32,
    hi_day: i32,
    meas_mask: crate::f2::cube::abi::SiftMeasMaskC,
    days: *mut SiftScopeDayTableC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (_mr, ndr) = (m, &*nd);
        let len = if excl { ndr.excl_len } else { ndr.day_len };
        if len == 0 {
            *ok_out = true;
            return Ok(());
        }
        let off = if excl { ndr.excl_off } else { ndr.day_off };
        let base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 { 0 } else { ndr.ref_off };
        let bytes = crate::f2::cube::dirty::view_l1_node_span(m, &*nd, off - base, len)?;
        let res = if excl {
            crate::f2::cube::dayblock::l1_excl_fold_days_range_inner(
                bytes.as_ptr().cast(),
                len,
                lo_day,
                hi_day,
                meas_mask,
                ptr::null_mut(),
                ptr::null_mut(),
                days,
            )
            .map(|ok| *ok_out = ok)
        } else {
            crate::f2::cube::dayblock::sift_rs_f2a_l1_days_read_range(
                bytes.as_ptr().cast(),
                len,
                lo_day,
                hi_day,
                meas_mask,
                days,
                ok_out,
            )
        };
        res
    }
}
pub unsafe fn sift_rs_f2a_scope_fold_node_days(
    m: &SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    excl: bool,
    days: &mut SiftScopeDayTableC,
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
use crate::cube::part_contrib_codec::ColdTables;
pub(crate) struct ColdSource<'a> {
    pub(crate) old: *const SiftScopeMetaC,
    pub(crate) root: &'a SiftScopeL2RootC,
    pub(crate) dirty: &'a [u64],
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) dual: bool,
}
impl ColdSource<'_> {
    pub(crate) unsafe fn fold(&self, tables: &mut ColdTables, cubes: bool) -> Result<bool, sift_host::SiftError> {
        unsafe {
            let has_time = (&*self.old).hdr.time_leaf >= 0;
            for i in 0..self.root.l1_count {
                let node = node_at(&*self.old, self.root.l1_first + i)?;
                let mut pid = 0;
                sift_f2a_scope_node_part_id(&*self.old, Some(&node), &mut pid)?;
                if pid == 0 || self.dirty.binary_search(&pid).is_ok() {
                    continue;
                }
                tables.ensure(self.shape, has_time)?;
                if cubes {
                    if !self.merge_node(tables, &node)? {
                        return Ok(false);
                    }
                } else {
                    let mut ok = false;
                    if !tables.days.is_null() {
                        sift_rs_f2a_scope_fold_node_days(&*self.old, &node, false, &mut *tables.days, &mut ok)?;
                        if !ok {
                            return Ok(false);
                        }
                    }
                    if self.dual && node.excl_len > 0 {
                        crate::cube::ensure_key_excl(&mut tables.excl, self.shape)?;
                        ok = false;
                        sift_rs_f2a_scope_fold_node_days(
                            &*self.old,
                            &node,
                            true,
                            &mut (&mut *tables.excl).days,
                            &mut ok,
                        )?;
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
    ) -> Result<bool, sift_host::SiftError> {
        unsafe {
            let shape = self.shape;
            let mut guard = SubStateGuard(SiftKeySubStateC { shape, dual_excl: self.dual, ..Default::default() });
            let state = &mut guard.0;
            if !sift_rs_f2a_scope_load_l1_node_state(&*self.old, node, state)? {
                return Ok(false);
            }
            scube_merge_inner(&mut *tables.all, &state.all)?;
            if !tables.months.is_null() {
                sift_rs_f2a_smonth_merge(&mut *tables.months, shape, &state.months)?;
            }
            if !tables.days.is_null() {
                sift_rs_f2a_sday_merge(&mut *tables.days, shape, &state.days)?;
            }
            if self.dual
                && let Some(src) = state.excl.as_ref()
            {
                crate::cube::ensure_key_excl(&mut tables.excl, shape)?;
                let dst = &mut *tables.excl;
                scube_merge_inner(&mut dst.all, &src.all)?;
                sift_rs_f2a_smonth_merge(&mut dst.months, shape, &src.months)?;
                sift_rs_f2a_sday_merge(&mut dst.days, shape, &src.days)?;
            }
            Ok(true)
        }
    }
}
