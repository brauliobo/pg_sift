pub(crate) use crate::leaf::ops::{
    sift_pg_map_cover_parts, sift_pg_map_inline_ok, sift_pg_map_rel_has_embedded_preagg,
};
use sift_pg_base::zero::FromZeros;
pub(crate) mod combine;
pub mod lifecycle;
use crate::common::{err_failed, finish_out, host_alloc_in};
use crate::guard::run_ffi;
use crate::map::abi::{
    CMapCombineSpan, CMapLazyStored, CMapPreagg, CMapPreaggStored, CMapStoredPartCache,
};
use crate::map::bind::{map_bind_payload_rs, map_materialize_lazy_stored_rs};
use crate::map::bound::{
    map_apply_bound_rs, map_try_bound_rs, sift_agg_map_release_bound, sift_pg_map_note_elem_hit,
};
use crate::map::dim::sift_pg_map_list_nth;
use crate::map::emit::budget::sift_agg_map_budget_dominated;
use crate::map::emit::{
    map_bind_part_rs, map_budget_rec_rejects_rs, map_note_miss_rs, map_part_cache_at_rs,
    map_preopen_budget_rejects_rs, map_stored_plan_preds_ok_rs, sift_pg_map_list_len,
    sift_pg_map_mcxt_reset, sift_pg_map_veto_has_cost_exceeds,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggMonthDaySplit};
use combine::{
    DateClassifyRsArgs, OpenMonthDayRecsRsArgs, bind_payload_cb_rs, date_classify_rs,
    fold_raw_span_rs, open_month_day_recs_rs, sift_pg_map_stored_elem_record,
    sift_preagg_stored_scan, stored_is_month_for_leaf_rs,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_PART_EXT_PREAGG, SIFT_ZONE_NONE};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::fold_cover::{
    ClassifyMapDateZoneArgs, classify_map_date_zone, map_can_try_fast_stored,
    map_should_skip_stored_cand, select_combine_date_spans,
};
use sift_f2_agg::preagg_pred::{SIFT_COL_CMP_GE, SIFT_COL_CMP_LE};
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::consts::{
    SLUG_COST_EXCEEDS, SLUG_L0_PART, SLUG_NO_MATCHING_CUBE, SLUG_NO_PREAGG,
};
use sift_pg_f2_storage::storage::abi::consts::SIFT_GDESC_HAS_PREAGG;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue};
#[inline]
unsafe fn set_cost_miss(miss_reason: *mut *const c_char, miss_fixable: *mut bool) {
    unsafe {
        if !miss_reason.is_null() {
            *miss_reason = SLUG_COST_EXCEEDS.as_ptr().cast::<c_char>();
        }
        sift_pg_base::guard::write_opt(miss_fixable, false);
    }
}
fn has_viable_stored(m: &CMapPreagg, rej_mask: u64) -> bool {
    unsafe {
        let n = sift_pg_map_list_len(m.stored.cast());
        for idx in 0..n {
            let st = &*sift_pg_map_list_nth(m.stored.cast(), idx).cast::<CMapPreaggStored>();
            if !st.rejected && (idx >= 64 || ((rej_mask >> (idx as u32)) & 1) == 0) {
                return true;
            }
        }
        false
    }
}
#[inline]
fn update_no_cube_flags(mr: &mut CMapPreagg, m: &CMapPreagg) {
    if !has_viable_stored(m, mr.stored_rejected_mask) {
        mr.permanent_no_cube = true;
    } else if !has_viable_stored(m, mr.stored_rejected_mask | mr.part_rejected_mask) {
        mr.part_no_cube = true;
    }
}
unsafe fn stored_rec_and_budget_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    st: *mut c_void,
    stored_idx: c_int,
    rec_out: &mut *const SiftDerivedRecord,
    ce_out: &mut *mut CMapStoredPartCache,
    err: *mut SiftErrBuf,
) -> c_int {
    unsafe {
        let rec = sift_pg_map_stored_elem_record(st, o, err);
        *rec_out = rec;
        if err_failed(err) || rec.is_null() {
            return 0;
        }
        let ce = map_part_cache_at_rs(m, st, stored_idx, err);
        *ce_out = ce;
        return_on_error!(err, 0);
        let mut rej1 = false;
        let _ = map_budget_rec_rejects_rs(m, ce, o, rec, &mut rej1, err);
        return_on_error!(err, 0);
        if rej1 {
            return 2;
        }
        let mut rej2 = false;
        let _ = map_preopen_budget_rejects_rs(m, o, st, ce, rec, &mut rej2, err);
        return_on_error!(err, 0);
        if rej2 { 2 } else { 1 }
    }
}
pub(crate) struct ClassifyDateSpanRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) unaligned_date_span: bool,
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) npred_u: c_int,
    pub(crate) span_lo: c_int,
    pub(crate) span_hi: c_int,
    pub(crate) split: &'a0 CSiftPreaggMonthDaySplit,
    pub(crate) skip_month_out: &'a1 mut bool,
    pub(crate) prefer_month_out: &'a2 mut bool,
    pub(crate) try_combine_out: &'a3 mut bool,
}
pub(crate) unsafe fn classify_date_span_rs(
    ClassifyDateSpanRsArgs {
        unaligned_date_span,
        o,
        npred_u,
        span_lo,
        span_hi,
        split,
        skip_month_out,
        prefer_month_out,
        try_combine_out,
    }: ClassifyDateSpanRsArgs<'_, '_, '_, '_>,
) {
    if o.is_null() {
        return;
    }
    unsafe {
        let (or, sp) = (&*o, &*split);
        let same_preds = unaligned_date_span
            && or.npreds == npred_u
            && span_lo >= 0
            && span_lo < or.npreds
            && span_hi >= 0
            && span_hi < or.npreds;
        let (mut has_date_zone, mut z_nnull, mut gmin, mut gmax) = (false, 0u32, 0i64, 0i64);
        if same_preds && !or.zones.is_null() {
            let zp = *or.zones.add(span_lo as usize);
            let exc = !or.exceptions.is_null() && *or.exceptions.add(span_lo as usize);
            if !zp.is_null() && ((*zp).flags & SIFT_ZONE_NONE) == 0 && !exc {
                has_date_zone = true;
                z_nnull = (*zp).nnull;
                gmin = (*zp).min_bits as i64;
                gmax = (*zp).max_bits as i64;
            }
        }
        let zall = same_preds
            && !or.decided.is_null()
            && *or.decided.add(span_lo as usize)
            && *or.decided.add(span_hi as usize);
        let nb = sp.nboundary.clamp(0, 2) as usize;
        let mut blo = [0i32; 2];
        let mut bhi = [0i32; 2];
        for i in 0..nb {
            blo[i] = sp.boundary[i].lo;
            bhi[i] = sp.boundary[i].hi;
        }
        let dec = classify_map_date_zone(ClassifyMapDateZoneArgs {
            unaligned_date_span,
            date_preds_zall: zall,
            has_date_zone,
            z_nnull,
            gmin,
            gmax,
            interior_lo: sp.interior_lo,
            interior_hi: sp.interior_hi,
            boundary_lo: &blo[..nb],
            boundary_hi: &bhi[..nb],
        });
        *skip_month_out = dec.skip_month;
        *prefer_month_out = dec.prefer_month;
        *try_combine_out = dec.try_combine;
    }
}
pub(crate) struct TryCombineMonthDayRsArgs<'a0> {
    pub(crate) m: *mut CMapPreagg,
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) lo_idx: c_int,
    pub(crate) hi_idx: c_int,
    pub(crate) date_leaf: c_int,
    pub(crate) split: &'a0 CSiftPreaggMonthDaySplit,
    pub(crate) miss_reason: *mut *const c_char,
    pub(crate) miss_fixable: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn try_combine_month_day_rs(
    TryCombineMonthDayRsArgs {
        m,
        o,
        lo_idx,
        hi_idx,
        date_leaf,
        split,
        miss_reason,
        miss_fixable,
        err,
    }: TryCombineMonthDayRsArgs<'_>,
) -> bool {
    if m.is_null() || o.is_null() {
        return false;
    }
    unsafe {
        let mr = &mut *m;
        let or = &*o;
        let spr = &*split;
        let mut month_st = ptr::null_mut();
        let mut day_st = ptr::null_mut();
        let mut month_idx: c_int = -1;
        let mut day_idx: c_int = -1;
        let mut month_rec = ptr::null();
        let mut day_rec = ptr::null();
        if !open_month_day_recs_rs(
            m,
            o,
            date_leaf,
            &mut month_st,
            &mut month_idx,
            &mut month_rec,
            OpenMonthDayRecsRsArgs {
                day_stored: &mut day_st,
                day_idx: &mut day_idx,
                day_rec: &mut day_rec,
                miss_reason,
                miss_fixable,
                err,
            },
        ) || err_failed(err)
        {
            return false;
        }
        let same_preds = or.npreds == (*mr.u).ps.npred
            && lo_idx >= 0
            && lo_idx < or.npreds
            && hi_idx >= 0
            && hi_idx < or.npreds;
        let mut has_date_zone = false;
        let mut gmin = 0i64;
        let mut gmax = 0i64;
        if same_preds && !or.zones.is_null() {
            let zp = *or.zones.add(lo_idx as usize);
            let exc = !or.exceptions.is_null() && *or.exceptions.add(lo_idx as usize);
            if !zp.is_null() && ((*zp).flags & SIFT_ZONE_NONE) == 0 && !exc {
                has_date_zone = true;
                gmin = (*zp).min_bits as i64;
                gmax = (*zp).max_bits as i64;
            }
        }
        let nb = spr.nboundary.clamp(0, 2) as usize;
        let mut blo = [0i32; 2];
        let mut bhi = [0i32; 2];
        for i in 0..nb {
            blo[i] = spr.boundary[i].lo;
            bhi[i] = spr.boundary[i].hi;
        }
        let (slo, shi, want_m, nspans) = select_combine_date_spans(
            has_date_zone,
            gmin,
            gmax,
            spr.interior_lo,
            spr.interior_hi,
            &blo[..nb],
            &bhi[..nb],
        );
        if nspans < 2 || !want_m[0] {
            return false;
        }
        let orig_vq = mr.use_vq_cells;
        let orig_mc = mr.use_month_cells;
        let orig_hcm = mr.has_const_month;
        let orig_cm = mr.const_month;
        let mut saved: [CMapCombineSpan; 3] = FromZeros::new_zeroed();
        let mut raw_span = [false; 3];
        let mut nprepared = 0usize;
        let mut last_cube: c_int = -1;
        let mut sub_o = *or;
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        let preds = (*mr.u).ps.pred.cast_mut();
        let orig_lo: SiftColPred = *preds.add(lo_idx as usize);
        let orig_hi: SiftColPred = *preds.add(hi_idx as usize);
        (*preds.add(lo_idx as usize)).op = SIFT_COL_CMP_GE;
        (*preds.add(lo_idx as usize)).vals = ptr::addr_of!(tmp_lo);
        (*preds.add(hi_idx as usize)).op = SIFT_COL_CMP_LE;
        (*preds.add(hi_idx as usize)).vals = ptr::addr_of!(tmp_hi);
        sift_pg_map_mcxt_reset(mr.gcx.cast(), false);
        sub_o.rows_pass = false;
        if same_preds && !or.decided.is_null() {
            let sub_decided =
                host_alloc_in(mr.gcx.cast::<HostMemCtx>(), or.npreds as usize, 1, false)
                    .cast::<bool>();
            if sub_decided.is_null() {
                *preds.add(lo_idx as usize) = orig_lo;
                *preds.add(hi_idx as usize) = orig_hi;
                return false;
            }
            ptr::copy_nonoverlapping(or.decided, sub_decided, or.npreds as usize);
            *sub_decided.add(lo_idx as usize) = false;
            *sub_decided.add(hi_idx as usize) = false;
            sub_o.decided = sub_decided;
        }
        let mut ok = true;
        for s in 0..nspans {
            let (st, st_idx, rec) = if want_m[s] {
                (month_st, month_idx, month_rec)
            } else {
                (day_st, day_idx, day_rec)
            };
            let tmp_lo_p = ptr::addr_of_mut!(tmp_lo);
            let tmp_hi_p = ptr::addr_of_mut!(tmp_hi);
            (*tmp_lo_p).v = SiftColValUnion {
                i: i64::from(slo[s]),
            };
            (*tmp_hi_p).v = SiftColValUnion {
                i: i64::from(shi[s]),
            };
            mr.preds_checked = false;
            let b_ok = bind_payload_cb_rs(m, &sub_o, st, st_idx, rec, ptr::null_mut(), err);
            let p_ok = if b_ok && !err_failed(err) {
                let mut pb_ok = false;
                let _ = map_try_bound_rs(
                    m,
                    &sub_o,
                    &mut saved[s],
                    miss_reason,
                    miss_fixable,
                    &mut pb_ok,
                    err,
                );
                pb_ok
            } else {
                false
            };
            if err_failed(err) {
                ok = false;
                break;
            }
            if !b_ok || !p_ok {
                if want_m[s] {
                    ok = false;
                    break;
                }
                raw_span[s] = true;
                continue;
            }
            nprepared += 1;
            last_cube = s as i32;
        }
        *preds.add(lo_idx as usize) = orig_lo;
        *preds.add(hi_idx as usize) = orig_hi;
        mr.preds_checked = false;
        if err_failed(err) || !ok || last_cube < 0 {
            let mut left = nprepared;
            for s in 0..nspans {
                if !raw_span[s] && left > 0 {
                    left -= 1;
                    sift_agg_map_release_bound(m, &mut saved[s]);
                }
            }
            mr.use_vq_cells = orig_vq;
            mr.use_month_cells = orig_mc;
            mr.has_const_month = orig_hcm;
            mr.const_month = orig_cm;
            return false;
        }
        for s in 0..nspans {
            if raw_span[s] {
                fold_raw_span_rs(m, o, lo_idx, hi_idx, slo[s], shi[s], err);
            } else {
                let _ = map_apply_bound_rs(m, o, &mut saved[s], err);
                if !err_failed(err) && !saved[s].pb.stored.is_null() {
                    sift_preagg_stored_scan(saved[s].pb.stored.cast());
                }
            }
            return_on_error!(err, false);
        }
        sift_pg_map_note_elem_hit(
            saved[0].pb.stored,
            o,
            saved[0].pb.cube,
            (*mr.u).stats.cast(),
        );
        true
    }
}
unsafe fn bind_granule_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    miss_reason: *mut *const c_char,
    miss_fixable: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    if m.is_null() || o.is_null() {
        return false;
    }
    unsafe {
        let mr = &mut *m;
        let or = &*o;
        let whole_part = or.gd.is_null();
        let inline_ok = !whole_part && sift_pg_map_inline_ok(o);
        mr.preds_checked = false;
        if !mr.part_bound || mr.part_gen != (*or.desc).part_gen {
            map_bind_part_rs(&mut *m, o, err);
            return_on_error!(err, false);
        }
        if or.phys.is_null() && !whole_part && !mr.lazy_stored.is_null() {
            map_materialize_lazy_stored_rs(m, o, err);
            return_on_error!(err, false);
        }
        if mr.stored.is_null() && !inline_ok {
            mr.pb.usable = false;
            return false;
        }
        let try_bound = |mp: *mut CMapPreagg| -> bool {
            let mut tb_ok = false;
            let _ = map_try_bound_rs(
                mp,
                o,
                ptr::null_mut(),
                miss_reason,
                miss_fixable,
                &mut tb_ok,
                err,
            );
            tb_ok && !err_failed(err)
        };
        if or.phys.is_null() && !mr.stored.is_null() {
            let mut span_leaf: c_int = -1;
            let (mut skip_month, mut prefer_month, mut combined) = (false, false, false);
            date_classify_rs(DateClassifyRsArgs {
                m,
                o,
                span_leaf_out: &mut span_leaf,
                skip_month_out: &mut skip_month,
                prefer_month_out: &mut prefer_month,
                combined_out: &mut combined,
                miss_reason,
                miss_fixable,
                err,
            });
            return_on_error!(err, false);
            if combined {
                return true;
            }
            let prev_mask = mr.stored_rejected_mask | mr.part_rejected_mask;
            let mut fast_tried = false;
            if !mr.pb.stored.is_null() {
                let fast_rej = if mr.pb.stored_idx >= 0
                    && mr.pb.stored_idx < sift_pg_map_list_len(mr.stored.cast())
                {
                    (*sift_pg_map_list_nth(mr.stored.cast(), mr.pb.stored_idx)
                        .cast::<CMapPreaggStored>())
                    .rejected
                } else {
                    false
                };
                let fast_is_month =
                    stored_is_month_for_leaf_rs(mr.pb.stored.cast_const().cast(), span_leaf);
                if map_can_try_fast_stored(
                    mr.bound,
                    mr.pb.usable,
                    true,
                    fast_rej,
                    skip_month,
                    prefer_month,
                    fast_is_month,
                ) && map_stored_plan_preds_ok_rs(m, o, mr.pb.stored, err)
                    && !err_failed(err)
                {
                    fast_tried = true;
                }
                return_on_error!(err, false);
            }
            let fast_stored = if fast_tried {
                mr.pb.stored
            } else {
                ptr::null_mut()
            };
            let fast_idx = if fast_tried { mr.pb.stored_idx } else { -1 };
            if fast_tried {
                let (mut rec, mut ce) = (ptr::null(), ptr::null_mut());
                let brc =
                    stored_rec_and_budget_rs(m, o, fast_stored, fast_idx, &mut rec, &mut ce, err);
                return_on_error!(err, false);
                if brc == 2 {
                    set_cost_miss(miss_reason, miss_fixable);
                } else if brc == 1
                    && bind_payload_cb_rs(m, o, fast_stored, fast_idx, rec, ptr::null_mut(), err)
                    && !err_failed(err)
                    && try_bound(m)
                {
                    return true;
                }
                return_on_error!(err, false);
            }
            let nstored = sift_pg_map_list_len(mr.stored.cast()).max(0) as usize;
            let pass_start = if prefer_month { 0 } else { 1 };
            for pass in pass_start..2 {
                for cur_idx in 0..nstored {
                    let st = sift_pg_map_list_nth(mr.stored.cast(), cur_idx as i32);
                    if st.is_null() {
                        continue;
                    }
                    let rej = (*st.cast::<CMapPreaggStored>()).rejected;
                    let is_month = (prefer_month || skip_month)
                        && stored_is_month_for_leaf_rs(st.cast_const().cast(), span_leaf);
                    if prefer_month && ((pass == 0) != is_month) {
                        continue;
                    }
                    if map_should_skip_stored_cand(
                        rej,
                        cur_idx,
                        prev_mask,
                        skip_month,
                        is_month,
                        fast_tried,
                        st == fast_stored,
                    ) {
                        continue;
                    }
                    if !map_stored_plan_preds_ok_rs(m, o, st, err) || err_failed(err) {
                        return_on_error!(err, false);
                        continue;
                    }
                    if sift_agg_map_budget_dominated(m, st.cast_const().cast()) {
                        set_cost_miss(miss_reason, miss_fixable);
                        continue;
                    }
                    let (mut rec, mut ce) = (ptr::null(), ptr::null_mut());
                    let brc =
                        stored_rec_and_budget_rs(m, o, st, cur_idx as i32, &mut rec, &mut ce, err);
                    return_on_error!(err, false);
                    if brc == 0 {
                        continue;
                    }
                    if brc == 2 {
                        set_cost_miss(miss_reason, miss_fixable);
                        continue;
                    }
                    let mut incompat = false;
                    let bound_ok =
                        bind_payload_cb_rs(m, o, st, cur_idx as i32, rec, &mut incompat, err);
                    return_on_error!(err, false);
                    if bound_ok {
                        if try_bound(m) {
                            return true;
                        }
                        return_on_error!(err, false);
                        continue;
                    }
                    if incompat {
                        (*st.cast::<CMapPreaggStored>()).rejected = true;
                        if cur_idx < 64 {
                            mr.stored_rejected_mask |= 1u64 << cur_idx;
                        }
                    }
                }
            }
        }
        if !inline_ok {
            if mr.pb.stored.is_null() {
                mr.pb.usable = false;
            }
            if !whole_part && or.phys.is_null() && mr.lazy_stored.is_null() {
                update_no_cube_flags(mr, &*m);
            }
            return false;
        }
        if !mr.emb_checked {
            let mut emb_incompat = false;
            let no_emb = (*or.desc).level > 0 || !sift_pg_map_rel_has_embedded_preagg(or.rel);
            if map_bind_payload_rs(
                m,
                o,
                ptr::null_mut(),
                -1,
                ptr::null(),
                &mut emb_incompat,
                err,
            ) && !err_failed(err)
            {
                return try_bound(m);
            }
            return_on_error!(err, false);
            if emb_incompat || (mr.pb.pp.is_null() && no_emb) {
                mr.emb_checked = true;
                mr.emb_unusable = true;
                if !or.gd.is_null() && or.phys.is_null() && mr.lazy_stored.is_null() {
                    update_no_cube_flags(mr, &*m);
                }
            }
            return false;
        }
        if mr.emb_unusable {
            return false;
        }
        if map_bind_payload_rs(m, o, ptr::null_mut(), -1, ptr::null(), ptr::null_mut(), err)
            && !err_failed(err)
        {
            return try_bound(m);
        }
        false
    }
}
pub unsafe extern "C" fn sift_rs_map_preagg_try_granule(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ok = false;
        let _f = || {
            if m.is_null() || o.is_null() {
                return Ok(());
            }
            {
                let mr = &mut *m;
                let or = &*o;
                let grp = (*(*mr.u).pipe).group;
                if grp.is_null() || !sift_agg_group_takes_cells(grp.cast()) {
                    return Ok(());
                }
                let part_gen = (*or.desc).part_gen;
                if mr.permanent_no_cube
                    || (mr.bound && mr.part_gen == part_gen && mr.part_no_cube && !or.gd.is_null())
                {
                    crate::preagg::core::sift_preagg_note_miss(
                        mr.misses.as_mut_ptr().cast(),
                        or.rel.cast(),
                        SLUG_NO_MATCHING_CUBE.as_ptr().cast::<c_char>(),
                        true,
                    );
                    return Ok(());
                }
                let nlazy = sift_pg_map_list_len(mr.lazy_stored.cast());
                let mut has_lazy = false;
                for i in 0..nlazy {
                    let cand =
                        &*sift_pg_map_list_nth(mr.lazy_stored.cast(), i).cast::<CMapLazyStored>();
                    if !cand.opened && cand.rej_part_gen != part_gen {
                        has_lazy = true;
                        break;
                    }
                }
                let ext_flags = (*or.desc).ext_flags;
                let gflags = if !or.gd.is_null() { (*or.gd).flags } else { 0 };
                if mr.stored.is_null()
                    && !has_lazy
                    && ((ext_flags & SIFT_PART_EXT_PREAGG) == 0
                        || or.gd.is_null()
                        || (gflags & SIFT_GDESC_HAS_PREAGG) == 0)
                {
                    if !(*mr.spec).derived_list_veto.is_null()
                        && sift_pg_map_veto_has_cost_exceeds((*mr.spec).derived_list_veto)
                    {
                        let cov = &mut (*(*mr.u).stats).coverage;
                        if cov.reason[0] == 0 {
                            let src = b"cube_cost_exceeds_raw";
                            let n = src.len().min(cov.reason.len() - 1);
                            for (i, &b) in src[..n].iter().enumerate() {
                                cov.reason[i] = b as c_char;
                            }
                            cov.reason[n] = 0;
                        }
                    }
                    let slug = if (*or.desc).level == 0 {
                        SLUG_L0_PART
                    } else {
                        SLUG_NO_PREAGG
                    };
                    crate::preagg::core::sift_preagg_note_miss(
                        mr.misses.as_mut_ptr().cast(),
                        or.rel.cast(),
                        slug.as_ptr().cast::<c_char>(),
                        true,
                    );
                    return Ok(());
                }
                let (mut miss_reason, mut miss_fixable) = (ptr::null(), true);
                if !mr.bound
                    || mr.part_gen != part_gen
                    || !mr.stored.is_null()
                    || has_lazy
                    || or.gd.is_null()
                {
                    ok = bind_granule_rs(m, o, &mut miss_reason, &mut miss_fixable, err);
                } else {
                    mr.preds_checked = false;
                    let _ = map_try_bound_rs(
                        m,
                        o,
                        ptr::null_mut(),
                        &mut miss_reason,
                        &mut miss_fixable,
                        &mut ok,
                        err,
                    );
                }
                if !err_failed(err) && !ok {
                    map_note_miss_rs(&mut *m, &*o, miss_reason, miss_fixable);
                }
            }
            Ok(())
        };
        let _ = run_ffi(err, _f);
        finish_out(out, err, ok)
    }
}
pub unsafe fn sift_rs_map_preagg_cover(
    m: *mut CMapPreagg,
    snap: *mut sift_abi::HostSnap,
    skip: *mut *const u64,
    nskip: *mut c_int,
    ret_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut out = ptr::null();
        let _ = {
            let _f = || {
                if m.is_null() {
                    return Ok(());
                }
                {
                    let mr = &*m;
                    if mr.stored.is_null()
                        || !sift_agg_group_takes_cells((*(*mr.u).pipe).group.cast())
                    {
                        return Ok(());
                    }
                    let u = &*mr.u;
                    out = sift_pg_map_cover_parts(
                        u.vet_heap.cast(),
                        u.host,
                        snap,
                        u.ps.router,
                        mr.stored,
                        skip,
                        nskip,
                        m,
                        err,
                    );
                }
                Ok(())
            };
            run_ffi(err, _f)
        };
        finish_out(ret_out, err, out)
    }
}
pub use sift_rs_map_preagg_try_granule as sift_rs_mc_try_granule;
