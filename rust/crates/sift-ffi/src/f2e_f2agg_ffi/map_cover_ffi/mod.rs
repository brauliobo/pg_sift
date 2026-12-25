//! Direct Rust cutover for `src/col/f2/agg/map_preagg_cover.c`
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::map_preagg::fold_cover`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_map_cover_parts, sift_pg_map_inline_ok, sift_pg_map_rel_has_embedded_preagg,
};
pub(crate) mod combine;
pub(crate) mod lifecycle;
pub(crate) use lifecycle::{sift_rs_map_preagg_begin, sift_rs_map_preagg_end};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::{SIFT_PART_EXT_PREAGG, SIFT_ZONE_NONE};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::fold_cover::{
    classify_map_date_zone, map_can_try_fast_stored, map_should_skip_stored_cand,
    select_combine_date_spans,
};
use sift_f2_agg::preagg_pred::{SIFT_COLOP_GE, SIFT_COLOP_LE};

use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue};
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::map_abi::{
    CMapCombineSpan, CMapLazyStored, CMapPreagg, CMapPreaggStored, CMapStoredPartCache,
};
use crate::f2e_f2agg_ffi::map_bind_ffi::{map_bind_payload_rs, map_materialize_lazy_stored_rs};
use crate::f2e_f2agg_ffi::map_bound_ffi::{
    map_apply_bound_rs, map_try_bound_rs, sift_agg_map_release_bound, sift_pg_map_note_elem_hit,
};
use crate::f2e_f2agg_ffi::map_dim_ffi::sift_pg_map_list_nth;
use crate::f2e_f2agg_ffi::map_emit_ffi::budget::sift_agg_map_budget_dominated;
use crate::f2e_f2agg_ffi::map_emit_ffi::{
    map_bind_part_rs, map_budget_rec_rejects_rs, map_note_miss_rs, map_part_cache_at_rs,
    map_preopen_budget_rejects_rs, map_stored_plan_preds_ok_rs, sift_pg_map_list_len,
    sift_pg_map_mcxt_reset, sift_pg_map_veto_has_cost_exceeds,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggMonthDaySplit};
use crate::r3_aex_ffi::group_cells::sift_agg_group_takes_cells;
use crate::r3_f2as_ffi::{err_failed, finish_out};
use combine::{
    bind_payload_cb_rs, date_classify_rs, fold_raw_span_rs, open_month_day_recs_rs,
    sift_pg_map_stored_elem_record, sift_preagg_stored_scan, stored_is_month_for_leaf_rs,
};

const SIFT_GDESC_HAS_PREAGG: u16 = 2;

const SLUG_NO_MATCHING_CUBE: &[u8] = b"no_matching_cube\0";
const SLUG_L0_PART: &[u8] = b"l0_part\0";
const SLUG_NO_PREAGG: &[u8] = b"no_preagg\0";
const SLUG_COST_EXCEEDS: &[u8] = b"cube_cost_exceeds_raw\0";

#[inline]
unsafe fn set_cost_miss(miss_reason: *mut *const c_char, miss_fixable: *mut bool) {
    // SAFETY: caller provides valid writable out pointers.
    unsafe {
        if !miss_reason.is_null() {
            *miss_reason = SLUG_COST_EXCEEDS.as_ptr().cast::<c_char>();
        }
        if !miss_fixable.is_null() {
            *miss_fixable = false;
        }
    }
}

unsafe fn has_viable_stored(m: *const CMapPreagg, rej_mask: u64) -> bool {
    // SAFETY: `m` valid.
    unsafe {
        let n = sift_pg_map_list_len((*m).stored);
        for idx in 0..n {
            let st = &*sift_pg_map_list_nth((*m).stored, idx).cast::<CMapPreaggStored>();
            if !st.rejected && (idx >= 64 || ((rej_mask >> (idx as u32)) & 1) == 0) {
                return true;
            }
        }
        false
    }
}

#[inline]
unsafe fn update_no_cube_flags(mr: &mut CMapPreagg, m: *const CMapPreagg) {
    // SAFETY: `m` valid.
    unsafe {
        if !has_viable_stored(m, mr.stored_rejected_mask) {
            mr.permanent_no_cube = true;
        } else if !has_viable_stored(m, mr.stored_rejected_mask | mr.part_rejected_mask) {
            mr.part_no_cube = true;
        }
    }
}

unsafe fn stored_rec_and_budget_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    st: *mut c_void,
    stored_idx: c_int,
    rec_out: *mut *const SiftDerivedRecord,
    ce_out: *mut *mut CMapStoredPartCache,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: pointers validated by caller.
    unsafe {
        let rec = sift_pg_map_stored_elem_record(st, o, err);
        *rec_out = rec;
        if err_failed(err) || rec.is_null() {
            return 0;
        }
        let ce = map_part_cache_at_rs(m, st, stored_idx, err);
        *ce_out = ce;
        if err_failed(err) {
            return 0;
        }
        let mut rej1 = false;
        let _ = map_budget_rec_rejects_rs(m, ce, o, rec, &mut rej1, err);
        if err_failed(err) {
            return 0;
        }
        if rej1 {
            return 2;
        }
        let mut rej2 = false;
        let _ = map_preopen_budget_rejects_rs(m, o, st, ce, rec, &mut rej2, err);
        if err_failed(err) {
            return 0;
        }
        if rej2 { 2 } else { 1 }
    }
}

/// Classifies non-range date-zone overlap against a month/day split.
///
/// # Safety
/// `o`, `split`, and out pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn classify_date_span_rs(
    unaligned_date_span: bool,
    o: *const CSiftF2GranOffer,
    npred_u: c_int,
    span_lo: c_int,
    span_hi: c_int,
    split: *const CSiftPreaggMonthDaySplit,
    skip_month_out: *mut bool,
    prefer_month_out: *mut bool,
    try_combine_out: *mut bool,
) {
    if o.is_null() || split.is_null() {
        return;
    }
    // SAFETY: `o` and `split` checked non-null.
    unsafe {
        let or = &*o;
        let sp = &*split;
        let same_preds = unaligned_date_span
            && or.npreds == npred_u
            && span_lo >= 0
            && span_lo < or.npreds
            && span_hi >= 0
            && span_hi < or.npreds;
        let mut has_date_zone = false;
        let mut z_nnull = 0u32;
        let mut gmin = 0i64;
        let mut gmax = 0i64;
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
        let dec = classify_map_date_zone(
            unaligned_date_span,
            zall,
            has_date_zone,
            z_nnull,
            gmin,
            gmax,
            sp.interior_lo,
            sp.interior_hi,
            &blo[..nb],
            &bhi[..nb],
        );
        if !skip_month_out.is_null() {
            *skip_month_out = dec.skip_month;
        }
        if !prefer_month_out.is_null() {
            *prefer_month_out = dec.prefer_month;
        }
        if !try_combine_out.is_null() {
            *try_combine_out = dec.try_combine;
        }
    }
}

/// Rust implementation of `map_try_combine_month_day`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_combine_month_day_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    lo_idx: c_int,
    hi_idx: c_int,
    date_leaf: c_int,
    split: *const CSiftPreaggMonthDaySplit,
    miss_reason: *mut *const c_char,
    miss_fixable: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    if m.is_null() || o.is_null() || split.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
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
            &mut day_st,
            &mut day_idx,
            &mut day_rec,
            miss_reason,
            miss_fixable,
            err,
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
        let mut saved: [CMapCombineSpan; 3] = core::mem::zeroed();
        let mut raw_span = [false; 3];
        let mut nprepared = 0usize;
        let mut last_cube: c_int = -1;
        let mut sub_o = *or;
        let mut tmp_lo: SiftColValue = core::mem::zeroed();
        let mut tmp_hi: SiftColValue = core::mem::zeroed();
        let preds = (*mr.u).ps.pred.cast_mut();
        let orig_lo: SiftColPred = *preds.add(lo_idx as usize);
        let orig_hi: SiftColPred = *preds.add(hi_idx as usize);
        (*preds.add(lo_idx as usize)).op = SIFT_COLOP_GE;
        (*preds.add(lo_idx as usize)).vals = ptr::addr_of!(tmp_lo);
        (*preds.add(hi_idx as usize)).op = SIFT_COLOP_LE;
        (*preds.add(hi_idx as usize)).vals = ptr::addr_of!(tmp_hi);

        sift_pg_map_mcxt_reset(mr.gcx, false);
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
            last_cube = s as c_int;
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
                    sift_preagg_stored_scan(saved[s].pb.stored);
                }
            }
            if err_failed(err) {
                return false;
            }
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
    // SAFETY: `m` and `o` checked non-null.
    unsafe {
        let mr = &mut *m;
        let or = &*o;
        let whole_part = or.gd.is_null();
        let inline_ok = !whole_part && sift_pg_map_inline_ok(o);
        mr.preds_checked = false;
        if !mr.part_bound || mr.part_gen != (*or.desc).part_gen {
            map_bind_part_rs(m, o, err);
            if err_failed(err) {
                return false;
            }
        }
        if or.phys.is_null() && !whole_part && !mr.lazy_stored.is_null() {
            map_materialize_lazy_stored_rs(m, o, err);
            if err_failed(err) {
                return false;
            }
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
            let mut skip_month = false;
            let mut prefer_month = false;
            let mut combined = false;
            date_classify_rs(
                m,
                o,
                &mut span_leaf,
                &mut skip_month,
                &mut prefer_month,
                &mut combined,
                miss_reason,
                miss_fixable,
                err,
            );
            if err_failed(err) {
                return false;
            }
            if combined {
                return true;
            }
            let prev_mask = mr.stored_rejected_mask | mr.part_rejected_mask;
            let mut fast_tried = false;
            if !mr.pb.stored.is_null() {
                let fast_rej = if mr.pb.stored_idx >= 0
                    && mr.pb.stored_idx < sift_pg_map_list_len(mr.stored)
                {
                    (*sift_pg_map_list_nth(mr.stored, mr.pb.stored_idx).cast::<CMapPreaggStored>())
                        .rejected
                } else {
                    false
                };
                let fast_is_month = stored_is_month_for_leaf_rs(mr.pb.stored, span_leaf);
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
                if err_failed(err) {
                    return false;
                }
            }
            let fast_stored = if fast_tried {
                mr.pb.stored
            } else {
                ptr::null_mut()
            };
            let fast_idx = if fast_tried { mr.pb.stored_idx } else { -1 };
            if fast_tried {
                let mut rec = ptr::null();
                let mut ce = ptr::null_mut();
                let brc =
                    stored_rec_and_budget_rs(m, o, fast_stored, fast_idx, &mut rec, &mut ce, err);
                if err_failed(err) {
                    return false;
                }
                if brc == 2 {
                    set_cost_miss(miss_reason, miss_fixable);
                } else if brc == 1
                    && bind_payload_cb_rs(m, o, fast_stored, fast_idx, rec, ptr::null_mut(), err)
                    && !err_failed(err)
                    && try_bound(m)
                {
                    return true;
                }
                if err_failed(err) {
                    return false;
                }
            }
            let nstored = sift_pg_map_list_len(mr.stored).max(0) as usize;
            let pass_start = if prefer_month { 0 } else { 1 };
            for pass in pass_start..2 {
                for cur_idx in 0..nstored {
                    let st = sift_pg_map_list_nth(mr.stored, cur_idx as c_int);
                    if st.is_null() {
                        continue;
                    }
                    let rej = (*st.cast::<CMapPreaggStored>()).rejected;
                    let is_month =
                        (prefer_month || skip_month) && stored_is_month_for_leaf_rs(st, span_leaf);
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
                        if err_failed(err) {
                            return false;
                        }
                        continue;
                    }
                    if sift_agg_map_budget_dominated(m, st) {
                        set_cost_miss(miss_reason, miss_fixable);
                        continue;
                    }
                    let mut rec = ptr::null();
                    let mut ce = ptr::null_mut();
                    let brc = stored_rec_and_budget_rs(
                        m,
                        o,
                        st,
                        cur_idx as c_int,
                        &mut rec,
                        &mut ce,
                        err,
                    );
                    if err_failed(err) {
                        return false;
                    }
                    if brc == 0 {
                        continue;
                    }
                    if brc == 2 {
                        set_cost_miss(miss_reason, miss_fixable);
                        continue;
                    }
                    let mut incompat = false;
                    let bound_ok =
                        bind_payload_cb_rs(m, o, st, cur_idx as c_int, rec, &mut incompat, err);
                    if err_failed(err) {
                        return false;
                    }
                    if bound_ok {
                        if try_bound(m) {
                            return true;
                        }
                        if err_failed(err) {
                            return false;
                        }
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
                update_no_cube_flags(mr, m);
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
            if err_failed(err) {
                return false;
            }
            if emb_incompat || (mr.pb.pp.is_null() && no_emb) {
                mr.emb_checked = true;
                mr.emb_unusable = true;
                if !or.gd.is_null() && or.phys.is_null() && mr.lazy_stored.is_null() {
                    update_no_cube_flags(mr, m);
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

/// Rust entrypoint for `sift_agg_map_preagg_try_granule`.
///
/// # Safety
/// `m`, `o`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_map_preagg_try_granule(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let _ = crate::ffi_guard!(err, {
        if m.is_null() || o.is_null() {
            return Ok(());
        }
        // SAFETY: `m` and `o` checked non-null.
        unsafe {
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
                crate::f2e_f2agg_ffi::preagg_core_ffi::sift_preagg_note_miss(
                    mr.misses.as_mut_ptr().cast(),
                    or.rel,
                    SLUG_NO_MATCHING_CUBE.as_ptr().cast::<c_char>(),
                    true,
                );
                return Ok(());
            }
            let nlazy = sift_pg_map_list_len(mr.lazy_stored);
            let mut has_lazy = false;
            for i in 0..nlazy {
                let cand = &*sift_pg_map_list_nth(mr.lazy_stored, i).cast::<CMapLazyStored>();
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
                crate::f2e_f2agg_ffi::preagg_core_ffi::sift_preagg_note_miss(
                    mr.misses.as_mut_ptr().cast(),
                    or.rel,
                    slug.as_ptr().cast::<c_char>(),
                    true,
                );
                return Ok(());
            }
            let mut miss_reason: *const c_char = ptr::null();
            let mut miss_fixable = true;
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
                map_note_miss_rs(m, o, miss_reason, miss_fixable);
            }
        }
        Ok(())
    });
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, ok) }
}

/// Rust entrypoint for `sift_agg_map_preagg_cover`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_map_preagg_cover(
    m: *mut CMapPreagg,
    snap: *mut c_void,
    skip: *mut *const u64,
    nskip: *mut c_int,
    ret_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut out = ptr::null();
    let _ = crate::ffi_guard!(err, {
        if m.is_null() {
            return Ok(());
        }
        // SAFETY: `m` checked non-null.
        unsafe {
            let mr = &*m;
            if mr.stored.is_null() || !sift_agg_group_takes_cells((*(*mr.u).pipe).group.cast()) {
                return Ok(());
            }
            let u = &*mr.u;
            out = sift_pg_map_cover_parts(
                u.vet_heap,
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
    });
    // SAFETY: caller provides a valid writable `ret_out` pointer (or null).
    unsafe { finish_out(ret_out, err, out) }
}

pub(crate) use sift_rs_map_preagg_cover as sift_rs_mc_cover;
pub use sift_rs_map_preagg_try_granule as sift_rs_mc_try_granule;
