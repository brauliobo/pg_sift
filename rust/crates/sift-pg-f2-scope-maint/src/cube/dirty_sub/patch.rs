use super::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
fn merge_leaf_bounds(
    shape: &SiftScopeShapeC,
    dst: &mut [SiftScopeLeafAggC],
    src: &[SiftScopeLeafAggC],
    src_rows: u64,
    loss: &SiftScopeSubLossC,
    seen: &mut SiftMeasMaskC,
) {
    for (m, (dl, sl)) in dst.iter_mut().zip(src).enumerate() {
        let m = m as u32;
        if mm_test(loss.float_leaves, m) {
            scube_leaf_add_f(dl, sl.sum_f);
        }
        if mm_test(loss.leaves, m) && src_rows > sl.nnull {
            crate::f2::cube::extrema::ext_merge_leaf(shape, m, mm_test(*seen, m), dl, sl);
            mm_set(seen, m);
        }
    }
}
#[inline]
fn merge_day_time(dst: &mut SiftScopeCubeAccC, de: &crate::f2::cube::abi::SiftScopeDayEntryC) {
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
fn recompute_time_bounds(
    ar: &mut SiftScopeCubeAccC,
    dr: &SiftScopeDayTableC,
    mr: &SiftScopeMonthTableC,
) {
    ar.has_time = false;
    ar.time_min = 0;
    ar.time_max = 0;
    ar.time_nn = 0;
    ar.time_min_cnt = 0;
    ar.time_max_cnt = 0;
    if dr.n > 0 {
        for de in unsafe { opt_slice(dr.e, dr.n as usize) } {
            merge_day_time(ar, de);
        }
    } else {
        for month in unsafe { opt_slice(mr.e, mr.n as usize) } {
            crate::f2::cube::cube::ops::scube_merge_time(ar, &month.cube);
        }
    }
}
unsafe fn repair_node_from_days(
    ar: &mut SiftScopeCubeAccC,
    mr: &mut SiftScopeMonthTableC,
    dr: &SiftScopeDayTableC,
    loss_all: &mut SiftScopeSubLossC,
    loss_mo: &mut SiftScopeSubLossC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dnm = usize::from(dr.shape.nmeas);
        let days = opt_slice(dr.e, dr.n as usize);
        let months = opt_slice_mut(mr.e, mr.n as usize);
        let day_leaves = |slot: usize| opt_slice(dr.meas.add(slot * dnm), dnm);
        if sub_loss_any_leaf(loss_mo) {
            let mut unrepaired_mo = false;
            for me in months.iter_mut() {
                let mc = &mut me.cube;
                let mut matched_rows = 0u64;
                let mut rep: SiftScopeCubeAccC = FromZeros::new_zeroed();
                scube_init_inner(&raw mut rep, mc.shape)?;
                let rep = &mut rep;
                let mut seen = mm_zero();
                let n = usize::from(mc.shape.nmeas);
                let leaves = opt_slice_mut(rep.leaf, n);
                for de in days {
                    if scope_month_of(sift_scope_day_start(de.day_id)) != me.month_id {
                        continue;
                    }
                    matched_rows += de.row_count;
                    merge_leaf_bounds(
                        &rep.shape,
                        leaves,
                        day_leaves(de.slot as usize),
                        de.row_count,
                        loss_mo,
                        &mut seen,
                    );
                    merge_day_time(rep, de);
                }
                if matched_rows == mc.row_count {
                    let current = opt_slice_mut(mc.leaf, n);
                    for (m, (ml, rl)) in current.iter_mut().zip(leaves).enumerate() {
                        let m = m as u32;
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
                sift_scube_free(rep);
            }
            if !unrepaired_mo {
                loss_mo.leaves = mm_zero();
                loss_mo.float_leaves = mm_zero();
            }
        }
        if sub_loss_any_leaf(loss_all) {
            let mut seen = mm_zero();
            let n = usize::from(ar.shape.nmeas);
            let leaves = opt_slice_mut(ar.leaf, n);
            for (m, leaf) in leaves.iter_mut().enumerate() {
                if mm_test(loss_all.float_leaves, m as u32) {
                    leaf.sum_f = 0.0;
                }
            }
            if months.is_empty() {
                for de in days {
                    merge_leaf_bounds(
                        &ar.shape,
                        leaves,
                        day_leaves(de.slot as usize),
                        de.row_count,
                        loss_all,
                        &mut seen,
                    );
                }
            } else {
                for month in months {
                    let mc = &month.cube;
                    let src = opt_slice(mc.leaf, n);
                    merge_leaf_bounds(&ar.shape, leaves, src, mc.row_count, loss_all, &mut seen);
                }
            }
            loss_all.leaves = mm_andnot(loss_all.leaves, seen);
            loss_all.float_leaves = mm_zero();
        }
        Ok(())
    }
}
type TimeTablePair<'a, T> = (&'a mut T, &'a T, &'a mut SiftScopeSubLossC);
unsafe fn sub_time_tables(
    months: TimeTablePair<'_, SiftScopeMonthTableC>,
    days: TimeTablePair<'_, SiftScopeDayTableC>,
    day_widened: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let months_fit = sub_month_table(months.0, months.1, months.2, Some(&mut false), true)?;
        Ok(sub_day_table(days.0, days.1, days.2, Some(day_widened), true) && months_fit)
    }
}
struct PatchNodeGuard {
    owned: *mut c_char,
    nd_all: SiftScopeCubeAccC,
    nd_mo: SiftScopeMonthTableC,
    nd_day: SiftScopeDayTableC,
    nd_ex: SiftKeySubStateC,
    loaded: bool,
}
impl Drop for PatchNodeGuard {
    fn drop(&mut self) {
        unsafe {
            pfree(self.owned);
            if self.loaded {
                sift_scube_free(&mut self.nd_all);
                sift_smonth_free(&mut self.nd_mo);
                sift_sday_free(&mut self.nd_day);
            }
            sift_scope_sub_state_free(&mut self.nd_ex);
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_patch_node(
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
    time_widened: &mut bool,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let out = &mut *out;
        *time_widened = false;
        *ok_out = false;
        let ndr = &*nd;
        if (ndr.flags & SIFT_L1_FULL_SHAPE) != 0 {
            return Ok(());
        }
        let old_base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            ndr.ref_off
        };
        let blen = (block_end(ndr) - u64::from(old_base)) as u32;
        let (owned, blk) = crate::f2::cube::dirty::view_l1_node_span(old, nd, 0, blen)?;
        let mut g = PatchNodeGuard {
            owned,
            nd_all: FromZeros::new_zeroed(),
            nd_mo: FromZeros::new_zeroed(),
            nd_day: FromZeros::new_zeroed(),
            nd_ex: FromZeros::new_zeroed(),
            loaded: false,
        };
        sift_rs_f2a_scope_sub_state_init(&raw mut g.nd_ex, l1_sh, has_time, dual_excl, false)?;
        let mut lok = false;
        sift_rs_f2a_scope_load_l1_node_state(
            old,
            nd,
            l1_sh,
            dual_excl,
            &raw mut g.nd_all,
            &raw mut g.nd_mo,
            &raw mut g.nd_day,
            &raw mut g.nd_ex,
            &mut lok,
        )?;
        if !lok {
            return Ok(());
        }
        g.loaded = true;
        let mut old_refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut clean_refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let nrefs = ndr.nrefs as usize;
        if !ref_overrides.is_null() {
            sift_pg_base::guard::copy_opt(ref_overrides, old_refs.as_mut_ptr(), nrefs);
        } else {
            let mut nr_got = 0u32;
            sift_rs_f2a_scope_node_refs(old, nd, old_refs.as_mut_ptr(), &mut nr_got)?;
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
            add_leaves(
                &mut g.nd_all,
                if has_time {
                    &mut g.nd_mo
                } else {
                    ptr::null_mut()
                },
                if has_time {
                    &mut g.nd_day
                } else {
                    ptr::null_mut()
                },
                l1_sh,
                adds,
                ngrans,
            )?;
        }
        let mut loss_all = SiftScopeSubLossC::default();
        let mut loss_mo = SiftScopeSubLossC::default();
        let mut loss_day = SiftScopeSubLossC::default();
        let mut loss_ex = SiftScopeSubLossC::default();
        let mut loss_ex_mo = SiftScopeSubLossC::default();
        let mut loss_ex_day = SiftScopeSubLossC::default();
        let mut day_widened = false;
        let sub_pair = |dst: (
            &mut SiftScopeCubeAccC,
            &mut SiftScopeMonthTableC,
            &mut SiftScopeDayTableC,
        ),
                        src: (
            &SiftScopeCubeAccC,
            &SiftScopeMonthTableC,
            &SiftScopeDayTableC,
        ),
                        loss: (
            &mut SiftScopeSubLossC,
            &mut SiftScopeSubLossC,
            &mut SiftScopeSubLossC,
        ),
                        widened: &mut bool|
         -> Result<bool, SiftError> {
            if dst.0.row_count < src.0.row_count {
                return Ok(false);
            }
            sub_cube_proj(dst.0, src.0, loss.0, true)?;
            Ok(!has_time
                || sub_time_tables((dst.1, src.1, loss.1), (dst.2, src.2, loss.2), widened)?)
        };
        for gg in opt_slice(grans, ngrans as usize) {
            let live_ok = sub_pair(
                (&mut g.nd_all, &mut g.nd_mo, &mut g.nd_day),
                (&gg.all, &gg.months, &gg.days),
                (&mut loss_all, &mut loss_mo, &mut loss_day),
                &mut day_widened,
            )?;
            if !live_ok {
                nclean = 0;
                break;
            }
            if dual_excl && !gg.excl.is_null() {
                let gex = &*gg.excl;
                if gex.all.row_count > 0 {
                    if g.nd_ex.excl.is_null() {
                        nclean = 0;
                        break;
                    }
                    let nex = &mut *g.nd_ex.excl;
                    let excl_ok = sub_pair(
                        (&mut nex.all, &mut nex.months, &mut nex.days),
                        (&gex.all, &gex.months, &gex.days),
                        (&mut loss_ex, &mut loss_ex_mo, &mut loss_ex_day),
                        &mut day_widened,
                    )?;
                    if !excl_ok {
                        nclean = 0;
                        break;
                    }
                }
            }
        }
        if nclean > 0 && has_time && !sub_loss_any_leaf(&loss_day) {
            repair_node_from_days(
                &mut g.nd_all,
                &mut g.nd_mo,
                &g.nd_day,
                &mut loss_all,
                &mut loss_mo,
            )?;
        }
        if nclean > 0 && has_time && !g.nd_ex.excl.is_null() && !sub_loss_any_leaf(&loss_ex_day) {
            let nex = &mut *g.nd_ex.excl;
            repair_node_from_days(
                &mut nex.all,
                &mut nex.months,
                &nex.days,
                &mut loss_ex,
                &mut loss_ex_mo,
            )?;
        }
        if nclean == 0
            || sub_loss_any_leaf(&loss_all)
            || sub_loss_any_leaf(&loss_mo)
            || sub_loss_any_leaf(&loss_day)
            || sub_loss_any_leaf(&loss_ex)
            || sub_loss_any_leaf(&loss_ex_mo)
            || sub_loss_any_leaf(&loss_ex_day)
        {
            return Ok(());
        }
        if has_time {
            recompute_time_bounds(&mut g.nd_all, &g.nd_day, &g.nd_mo);
            if dual_excl && !g.nd_ex.excl.is_null() {
                let nex = &mut *g.nd_ex.excl;
                recompute_time_bounds(&mut nex.all, &nex.days, &nex.months);
            }
        }
        let mut members: *const i64 = ptr::null();
        let mut nmembers = 0u32;
        let mut raw_bloom: *const c_char = ptr::null();
        let mut raw_bloom_len = 0u32;
        if ndr.bloom_len > 0 {
            let bptr = blk.add((ndr.bloom_off - old_base) as usize);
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
        let mut new_blk = crate::f2::cube::stringinfo_new(1024);
        let (ex_all, ex_mo, ex_day) = if !g.nd_ex.excl.is_null() {
            let nex = &*g.nd_ex.excl;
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
        if let Err(e) = sift_f2a_l1_encode_full(
            &mut new_blk,
            &mut d,
            clean_refs.as_ptr(),
            nclean as u32,
            members,
            nmembers,
            raw_bloom,
            raw_bloom_len,
            &g.nd_all,
            &g.nd_mo,
            &g.nd_day,
            ex_all,
            ex_mo,
            ex_day,
        ) {
            pfree(new_blk.data);
            return Err(e);
        }
        if members.is_null() {
            d.member_count = ndr.member_count;
        }
        out.node = d;
        out.block = new_blk.data.cast_const();
        out.block_len = new_blk.len as u32;
        *time_widened = day_widened;
        *ok_out = true;
        Ok(())
    }
}
