use crate::leaf::ops::{sift_pg_map_cover_parts, sift_pg_map_inline_ok, sift_pg_map_rel_has_embedded_preagg};
pub(crate) use crate::preagg::core::misses::Miss;
use sift_abi::HostRel;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
pub(crate) mod combine;
pub mod lifecycle;
use crate::common::DateBounds;
use crate::common::finish_out;
use crate::guard::run_ffi;
use crate::map::abi::{CMapCombineSpan, CMapLazyStored, CMapPreagg, CMapStoredPartCache, CSiftPreaggStored};
use crate::map::bind::{map_bind_payload_rs, map_materialize_lazy_stored_rs};
use crate::map::bound::{map_apply_bound_rs, map_try_bound_rs, sift_agg_map_release_bound};
use crate::map::dim::sift_pg_map_list_nth;
use crate::map::emit::budget::sift_agg_map_budget_dominated;
use crate::map::emit::{
    map_bind_part_rs, map_budget_rec_rejects_rs, map_note_miss_rs, map_part_cache_at_rs, map_preopen_budget_rejects_rs,
    map_stored_plan_preds_ok_rs, sift_pg_map_list_len, sift_pg_map_mcxt_reset, sift_pg_map_veto_has_cost_exceeds,
};
use crate::preagg::elem_month::CSiftPreaggMonthDaySplit;
use combine::{
    bind_payload_cb_rs, date_classify_rs, fold_raw_span_rs, open_month_day_recs_rs, sift_pg_map_stored_elem_record,
    sift_preagg_stored_scan, stored_is_month_for_leaf_rs,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_PREAGG;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::fold_cover::{
    classify_map_date_zone, map_can_try_fast_stored, map_should_skip_stored_cand, select_combine_date_spans,
};
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::consts::{SLUG_COST_EXCEEDS, SLUG_L0_PART, SLUG_NO_MATCHING_CUBE, SLUG_NO_PREAGG};
use sift_pg_f2_storage::storage::abi::consts::SIFT_GDESC_HAS_PREAGG;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColValue;
pub(super) const COST_MISS: Miss = Miss::lasting(SLUG_COST_EXCEEDS);
fn has_viable_stored(m: &CMapPreagg<'_>, rej_mask: u64) -> bool {
    unsafe {
        for (idx, st_ptr) in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(m.stored.cast()).enumerate() {
            let st = &*st_ptr;
            if !st.rejected && (idx >= 64 || ((rej_mask >> (idx as u32)) & 1) == 0) {
                return true;
            }
        }
        false
    }
}
#[inline]
fn update_no_cube_flags(mr: &mut CMapPreagg<'_>) {
    if !has_viable_stored(mr, mr.stored_rejected_mask) {
        mr.permanent_no_cube = true;
    } else if !has_viable_stored(mr, mr.stored_rejected_mask | mr.part_rejected_mask) {
        mr.part_no_cube = true;
    }
}
unsafe fn stored_rec_and_budget_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    st: *mut CSiftPreaggStored,
    stored_idx: c_int,
    rec_out: &mut *const SiftDerivedRecord,
    ce_out: &mut *mut CMapStoredPartCache,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let rec = sift_pg_map_stored_elem_record(st, o)?;
        *rec_out = rec;
        if rec.is_null() {
            return Ok(0);
        }
        let ce = map_part_cache_at_rs(mr, st, stored_idx)?;
        *ce_out = ce;
        let rej1 = map_budget_rec_rejects_rs(mr, ce, o, rec)?;
        if rej1 {
            return Ok(2);
        }
        let rej2 = map_preopen_budget_rejects_rs(mr, o, st, ce, rec)?;
        Ok(if rej2 { 2 } else { 1 })
    }
}
pub(crate) fn classify_date_span_rs(
    unaligned_date_span: bool,
    o: &GranuleOffer<'_>,
    npred_u: c_int,
    span_lo: c_int,
    span_hi: c_int,
    split: &CSiftPreaggMonthDaySplit,
    skip_month_out: &mut bool,
    prefer_month_out: &mut bool,
    try_combine_out: &mut bool,
) {
    let (or, sp) = (o, &*split);
    let (lo, hi) = (span_lo as usize, span_hi as usize);
    let np = or.preds().len();
    let same_preds =
        unaligned_date_span && np as c_int == npred_u && span_lo >= 0 && lo < np && span_hi >= 0 && hi < np;
    let (mut has_date_zone, mut z_nnull, mut gmin, mut gmax) = (false, 0u32, 0i64, 0i64);
    if same_preds && let Some(z) = or.exact_zone(lo) {
        has_date_zone = true;
        z_nnull = z.nnull;
        gmin = z.min_bits as i64;
        gmax = z.max_bits as i64;
    }
    let zall = same_preds && or.is_decided(lo) && or.is_decided(hi);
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
    *skip_month_out = dec.skip_month;
    *prefer_month_out = dec.prefer_month;
    *try_combine_out = dec.try_combine;
}
pub(crate) unsafe fn try_combine_month_day_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    lo_idx: c_int,
    hi_idx: c_int,
    date_leaf: c_int,
    split: &CSiftPreaggMonthDaySplit,
    miss: &mut Option<Miss>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let spr = &*split;
        let mut month_st = ptr::null_mut();
        let mut day_st = ptr::null_mut();
        let mut month_idx: c_int = -1;
        let mut day_idx: c_int = -1;
        let mut month_rec = ptr::null();
        let mut day_rec = ptr::null();
        if !open_month_day_recs_rs(
            mr,
            or,
            date_leaf,
            &mut month_st,
            &mut month_idx,
            &mut month_rec,
            &mut day_st,
            &mut day_idx,
            &mut day_rec,
            miss,
        )? {
            return Ok(false);
        }
        let same_preds = (or.preds().len() as c_int) == mr.run.npred()
            && lo_idx >= 0
            && lo_idx < (or.preds().len() as c_int)
            && hi_idx >= 0
            && hi_idx < (or.preds().len() as c_int);
        let mut has_date_zone = false;
        let mut gmin = 0i64;
        let mut gmax = 0i64;
        if same_preds && let Some(z) = or.exact_zone(lo_idx as usize) {
            has_date_zone = true;
            gmin = z.min_bits as i64;
            gmax = z.max_bits as i64;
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
            return Ok(false);
        }
        let orig_vq = mr.use_vq_cells;
        let orig_mc = mr.use_month_cells;
        let orig_hcm = mr.has_const_month;
        let orig_cm = mr.const_month;
        let mut saved: [CMapCombineSpan; 3] = FromZeros::new_zeroed();
        let mut raw_span = [false; 3];
        let mut nprepared = 0usize;
        let mut last_cube: c_int = -1;
        let decided = if same_preds { or.undecided([lo_idx, hi_idx]) } else { Vec::new() };
        let sub_o = or.with_decided(&decided);
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        let preds = mr.run.preds().as_ptr().cast_mut();
        let mut bounds = DateBounds::install(preds, [lo_idx, hi_idx], [&raw mut tmp_lo, &raw mut tmp_hi]);
        sift_pg_map_mcxt_reset(mr.gcx.cast(), false);
        let mut prepared = Ok(true);
        for s in 0..nspans {
            let (st, st_idx, rec) =
                if want_m[s] { (month_st, month_idx, month_rec) } else { (day_st, day_idx, day_rec) };
            bounds.set(slo[s], shi[s]);
            mr.preds_checked = false;
            match combine::try_bound_with(mr, &sub_o, st, st_idx, rec, &mut saved[s], miss) {
                Ok(true) => {
                    nprepared += 1;
                    last_cube = s as i32;
                }
                Ok(false) if !want_m[s] => raw_span[s] = true,
                missed => {
                    prepared = missed;
                    break;
                }
            }
        }
        drop(bounds);
        mr.preds_checked = false;
        if !matches!(prepared, Ok(true)) || last_cube < 0 {
            let mut left = nprepared;
            for s in 0..nspans {
                if !raw_span[s] && left > 0 {
                    left -= 1;
                    sift_agg_map_release_bound(mr, &mut saved[s]);
                }
            }
            mr.use_vq_cells = orig_vq;
            mr.use_month_cells = orig_mc;
            mr.has_const_month = orig_hcm;
            mr.const_month = orig_cm;
            return prepared.map(|_| false);
        }
        for s in 0..nspans {
            let folded = if raw_span[s] {
                fold_raw_span_rs(mr, or, lo_idx, hi_idx, slo[s], shi[s])
            } else {
                map_apply_bound_rs(mr, or, &mut saved[s])
            };
            if folded.is_err() {
                for rem in saved.iter_mut().take(nspans).skip(s + 1) {
                    sift_agg_map_release_bound(mr, rem);
                }
            }
            folded?;
            if !raw_span[s] && !saved[s].pb.stored.is_null() {
                sift_preagg_stored_scan(saved[s].pb.stored.cast());
            }
        }
        crate::leaf::ops::sift_pg_map_note_elem_hit(
            saved[0].pb.stored,
            or,
            saved[0].pb.cube,
            (*mr.run.raw()).stats.cast(),
        );
        Ok(true)
    }
}
unsafe fn bind_granule_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    miss: &mut Option<Miss>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let whole_part = or.gd().is_none();
        let inline_ok = !whole_part && sift_pg_map_inline_ok(or);
        mr.preds_checked = false;
        if !mr.part_bound || mr.part_gen != or.read_gen() {
            map_bind_part_rs(mr, or)?;
        }
        if !or.is_remapped() && !whole_part && !mr.lazy_stored.is_null() {
            map_materialize_lazy_stored_rs(mr, or)?;
        }
        if mr.stored.is_null() && !inline_ok {
            mr.pb.usable = false;
            return Ok(false);
        }

        if !or.is_remapped() && !mr.stored.is_null() {
            let mut span_leaf: c_int = -1;
            let (mut skip_month, mut prefer_month, mut combined) = (false, false, false);
            date_classify_rs(mr, or, &mut span_leaf, &mut skip_month, &mut prefer_month, &mut combined, miss)?;
            if combined {
                return Ok(true);
            }
            let prev_mask = mr.stored_rejected_mask | mr.part_rejected_mask;
            let mut fast_tried = false;
            if !mr.pb.stored.is_null() {
                let fast_rej = if mr.pb.stored_idx >= 0
                    && mr.pb.stored_idx < sift_pg_map_list_len(mr.stored.cast::<sift_abi::PgList>().as_ref())
                {
                    (*sift_pg_map_list_nth(mr.stored.cast::<sift_abi::PgList>().as_ref(), mr.pb.stored_idx)
                        .cast::<CSiftPreaggStored>())
                    .rejected
                } else {
                    false
                };
                let fast_is_month = stored_is_month_for_leaf_rs(mr.pb.stored.cast_const().cast(), span_leaf);
                if map_can_try_fast_stored(
                    mr.bound,
                    mr.pb.usable,
                    true,
                    fast_rej,
                    skip_month,
                    prefer_month,
                    fast_is_month,
                ) && map_stored_plan_preds_ok_rs(mr, or, mr.pb.stored)?
                {
                    fast_tried = true;
                }
            }
            let fast_stored = if fast_tried { mr.pb.stored } else { ptr::null_mut() };
            let fast_idx = if fast_tried { mr.pb.stored_idx } else { -1 };
            if fast_tried {
                let (mut rec, mut ce) = (ptr::null(), ptr::null_mut());
                let brc = stored_rec_and_budget_rs(mr, or, fast_stored, fast_idx, &mut rec, &mut ce)?;
                if brc == 2 {
                    *miss = Some(COST_MISS);
                } else if brc == 1
                    && bind_payload_cb_rs(mr, or, fast_stored, fast_idx, rec, ptr::null_mut())?
                    && map_try_bound_rs(mr, or, ptr::null_mut(), miss)?
                {
                    return Ok(true);
                }
            }
            let pass_start = if prefer_month { 0 } else { 1 };
            for pass in pass_start..2 {
                for (cur_idx, st) in
                    sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(mr.stored.cast()).enumerate()
                {
                    if st.is_null() {
                        continue;
                    }
                    let rej = (*st).rejected;
                    let is_month = (prefer_month || skip_month) && stored_is_month_for_leaf_rs(st, span_leaf);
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
                    if !map_stored_plan_preds_ok_rs(mr, or, st)? {
                        continue;
                    }
                    if sift_agg_map_budget_dominated(mr, &*st) {
                        *miss = Some(COST_MISS);
                        continue;
                    }
                    let (mut rec, mut ce) = (ptr::null(), ptr::null_mut());
                    let brc = stored_rec_and_budget_rs(mr, or, st, cur_idx as i32, &mut rec, &mut ce)?;
                    if brc == 0 {
                        continue;
                    }
                    if brc == 2 {
                        *miss = Some(COST_MISS);
                        continue;
                    }
                    let mut incompat = false;
                    let bound_ok = bind_payload_cb_rs(mr, or, st, cur_idx as i32, rec, &mut incompat)?;
                    if bound_ok {
                        if map_try_bound_rs(mr, or, ptr::null_mut(), miss)? {
                            return Ok(true);
                        }
                        continue;
                    }
                    if incompat {
                        (*st).rejected = true;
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
            if !whole_part && !or.is_remapped() && mr.lazy_stored.is_null() {
                update_no_cube_flags(mr);
            }
            return Ok(false);
        }
        if !mr.emb_checked {
            let mut emb_incompat = false;
            let no_emb = or.desc().is_some_and(|d| d.level > 0) || !sift_pg_map_rel_has_embedded_preagg(or.rel());
            if map_bind_payload_rs(mr, or, ptr::null_mut(), -1, ptr::null(), &mut emb_incompat)? {
                return map_try_bound_rs(mr, or, ptr::null_mut(), miss);
            }
            if emb_incompat || (mr.pb.pp.is_null() && no_emb) {
                mr.emb_checked = true;
                mr.emb_unusable = true;
                if or.gd().is_some() && !or.is_remapped() && mr.lazy_stored.is_null() {
                    update_no_cube_flags(mr);
                }
            }
            return Ok(false);
        }
        if mr.emb_unusable {
            return Ok(false);
        }
        if map_bind_payload_rs(mr, or, ptr::null_mut(), -1, ptr::null(), ptr::null_mut())? {
            return map_try_bound_rs(mr, or, ptr::null_mut(), miss);
        }
        Ok(false)
    }
}
pub unsafe extern "C" fn sift_rs_map_preagg_try_granule(
    map: *mut sift_abi::handles::SiftAggMapPreagg,
    o: &GranuleOffer<'_>,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m = map.cast::<CMapPreagg<'_>>();
    unsafe {
        let mut ok = false;
        let _f = || {
            if m.is_null() {
                return Ok(());
            }
            {
                let mr = &mut *m;
                let or = o;
                let grp = mr.run.group();
                if grp.is_null() || !sift_agg_group_takes_cells(grp.cast()) {
                    return Ok(());
                }
                let Some(desc) = o.desc() else {
                    return Ok(());
                };
                let part_gen = desc.part_gen;
                if mr.permanent_no_cube || (mr.bound && mr.part_gen == part_gen && mr.part_no_cube && o.gd().is_some())
                {
                    mr.misses.note(or.rel().cast::<HostRel>().as_ref(), Miss::fixable(SLUG_NO_MATCHING_CUBE));
                    return Ok(());
                }
                let has_lazy =
                    sift_pg_base::pg::ast::list_iter_ptr::<CMapLazyStored>(mr.lazy_stored.cast()).any(|cand_ptr| {
                        let cand = &*cand_ptr;
                        !cand.opened && cand.rej_part_gen != part_gen
                    });
                let ext_flags = desc.ext_flags;
                let gflags = o.gd().map_or(0, |gd| gd.flags);
                if mr.stored.is_null()
                    && !has_lazy
                    && ((ext_flags & SIFT_PART_EXT_PREAGG) == 0
                        || o.gd().is_none()
                        || (gflags & SIFT_GDESC_HAS_PREAGG) == 0)
                {
                    if !mr.run.spec().derived_list_veto.is_null()
                        && sift_pg_map_veto_has_cost_exceeds(mr.run.spec().derived_list_veto)
                    {
                        mr.run.note_reason(SLUG_COST_EXCEEDS);
                    }
                    let slug = if desc.level == 0 { SLUG_L0_PART } else { SLUG_NO_PREAGG };
                    mr.misses.note(or.rel().cast::<HostRel>().as_ref(), Miss::fixable(slug));
                    return Ok(());
                }
                let mut miss = None;
                if !mr.bound || mr.part_gen != part_gen || !mr.stored.is_null() || has_lazy || or.gd().is_none() {
                    ok = bind_granule_rs(mr, or, &mut miss)?;
                } else {
                    mr.preds_checked = false;
                    ok = map_try_bound_rs(mr, or, ptr::null_mut(), &mut miss)?;
                }
                if !ok {
                    map_note_miss_rs(mr, or, miss);
                }
            }
            Ok(())
        };
        let _ = run_ffi(err, _f);
        finish_out(out, err, ok)
    }
}
pub unsafe fn sift_rs_map_preagg_cover(
    map: *mut sift_abi::handles::SiftAggMapPreagg,
    snap: *mut sift_abi::HostSnap,
    skip: *mut *const u64,
    nskip: *mut c_int,
    ret_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m = map.cast::<CMapPreagg<'_>>();
    unsafe {
        let mut out = ptr::null();
        let _ = {
            let _f = || {
                if m.is_null() {
                    return Ok(());
                }
                {
                    let mr = &*m;
                    if mr.stored.is_null() || !sift_agg_group_takes_cells(mr.run.group().cast()) {
                        return Ok(());
                    }
                    let u = mr.run;
                    out = sift_pg_map_cover_parts(
                        u.heap().cast(),
                        u.host().cast(),
                        snap,
                        (*u.raw()).ps.router,
                        mr.stored,
                        skip,
                        nskip,
                        m,
                    )?;
                }
                Ok(())
            };
            run_ffi(err, _f)
        };
        finish_out(ret_out, err, out)
    }
}
pub use sift_rs_map_preagg_try_granule as sift_rs_mc_try_granule;
