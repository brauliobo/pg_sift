pub(crate) use crate::leaf::ops::{sift_pg_map_pull_only_granule, sift_pg_map_stored_elem_record};
use crate::map::abi::{CMapCombineSpan, CMapLazyStored, CMapPreagg, CSiftPreaggStored};
use crate::map::bind::{map_bind_payload_rs, sift_pg_map_list_append, sift_pg_map_stored_open};
use crate::map::bound::{map_apply_bound_rs, map_try_bound_rs, sift_agg_map_release_bound};
use crate::map::dim::map_dim_gran_ok_rs;
use crate::map::emit::{
    map_budget_rec_rejects_rs, map_part_cache_at_rs, map_preopen_budget_rejects_rs, sift_pg_map_list_len,
    sift_pg_map_mcxt_reset,
};
use crate::map::month_day::{
    CMapRangeMonthDaySplit, CMapRangeSubSpan, MAP_RANGE_MD_BOUNDARY, MAP_RANGE_MD_PERIODS, sift_agg_map_build_sub_rdim,
    sift_agg_map_classify_range_zone, sift_agg_map_month_day_split_ok, sift_agg_map_narrow_range_preds,
    sift_agg_map_split_range_dim,
};
use crate::map_helpers::{map_date_day_dim, map_ensure_part_exc, map_month_dim};
use crate::preagg::dist::bind::sift_agg_preagg_elem_cal_ok;
use crate::preagg::dist::sift_agg_preagg_zone_const_part_ok;
use crate::preagg::elem::preds::{sift_agg_preagg_preds_pass_dims, sift_agg_preagg_preds_unusable_in_part};
use crate::preagg::elem::range::{match_periods, sift_agg_preagg_load_range_zone};
use crate::preagg::elem_month::{
    CSiftPreaggMonthDaySplit, sift_agg_preagg_cube_is_day_for_leaf, sift_agg_preagg_cube_is_month_for_leaf,
    sift_agg_preagg_find_date_span,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::SIFT_COLT_DATE;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColValUnion, SiftColValue, SiftZone};
const MAP_RANGE_MD_TREE: usize = MAP_RANGE_MD_BOUNDARY * 2;
use crate::preagg::core::misses::Miss;
#[inline]
pub(super) unsafe fn sift_preagg_stored_scan(stored: *mut sift_abi::handles::SiftPreaggStored) {
    unsafe { crate::preagg::core::source_live::sift_preagg_stored_scan(stored.cast()) };
}
#[inline]
pub(crate) const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (sift_f2_part::SIFT_ZONE_NONE | sift_f2_part::SIFT_ZONE_FLOAT)) == 0
}
pub(super) unsafe fn stored_is_month_for_leaf_rs(stored: *const CSiftPreaggStored, date_leaf: c_int) -> bool {
    if stored.is_null() {
        return false;
    }
    unsafe {
        let st = &*stored;
        st.plan_layout.ncubes > 0 && sift_agg_preagg_cube_is_month_for_leaf(&st.plan_layout.cube[0], date_leaf)
    }
}
pub(super) unsafe fn stored_is_day_for_leaf_rs(stored: *const CSiftPreaggStored, date_leaf: c_int) -> bool {
    if stored.is_null() {
        return false;
    }
    unsafe {
        let st = &*stored;
        st.plan_layout.ncubes > 0 && sift_agg_preagg_cube_is_day_for_leaf(&st.plan_layout.cube[0], date_leaf)
    }
}
unsafe fn mark_stored_part_rejected(m: &mut CMapPreagg<'_>, stored: *const CSiftPreaggStored) {
    unsafe {
        for (idx, st) in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(m.stored.cast()).enumerate() {
            if st.cast_const() == stored {
                if idx < 64 {
                    m.part_rejected_mask |= 1u64 << (idx as u32);
                }
                return;
            }
        }
    }
}
pub(super) unsafe fn bind_payload_cb_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    stored: *mut CSiftPreaggStored,
    stored_idx: c_int,
    rec: *const SiftDerivedRecord,
    incompat: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !map_bind_payload_rs(mr, o, stored, stored_idx, rec, incompat)? {
            return Ok(false);
        }
        let mr_u = mr.run;
        let pp = &*mr.pb.pp;
        let cd = ptr::addr_of!(pp.cube[mr.pb.cube as usize]);
        let (preds, npred) = (mr_u.preds().as_ptr(), mr_u.npred());
        let (psets, pred_dim) = (mr.psets.cast(), mr.pb.eb.pred_dim);
        let (bcx, pbind) = (mr.bcx, ptr::addr_of_mut!(mr.pb.pbind).cast());
        let verdict =
            sift_agg_preagg_preds_pass_dims(o, bcx, preds, npred, psets, pred_dim, cd, pbind).and_then(|pass| {
                let unusable =
                    !pass && sift_agg_preagg_preds_unusable_in_part(o, bcx, preds, npred, psets, pred_dim, cd, pbind)?;
                Ok((pass, unusable))
            });
        let (pass, unusable) = verdict?;
        if !pass {
            if unusable {
                mark_stored_part_rejected(mr, stored);
            }
            return Ok(false);
        }
        if !sift_agg_preagg_elem_cal_ok(
            o,
            mr.bcx,
            mr.month_leaf,
            ptr::addr_of_mut!(mr.pb.pbind).cast(),
            ptr::addr_of_mut!(mr.pb.eb).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) {
            return Ok(false);
        }
        let mut pruned = false;
        let dim_ok = map_dim_gran_ok_rs(mr, o, &mut pruned)?;
        if !dim_ok {
            for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                if mr.pb.db.req[i].dim < 0
                    && !sift_agg_preagg_zone_const_part_ok(o, mr.dim_ctx.req[i].raw_leaf, mr.pb.db.req[i].phys_leaf)
                {
                    mark_stored_part_rejected(mr, stored);
                    break;
                }
            }
            return Ok(false);
        }
        if !pruned
            && mr.range_dim >= 0
            && o.gd().is_some()
            && (mr.pb.eb.range_month_dim < 0 || !map_date_day_dim((*cd).dim_kind[mr.pb.eb.range_month_dim as usize]))
        {
            let distinct = mr.has_count_rows.then(|| &mr.dist_rpay[..mr.run.nkeys()]);
            let (dim, date) = (mr_u.dim(mr.range_dim), mr.pb.eb.range_month_dim);
            let (pb, rows) = (&mut mr.pb.pbind, &mut mr.match_rows);
            if match_periods(o, mr.bcx, dim, mr.range_leaf, &*cd, date, pb, distinct, rows)?.is_none() {
                return Ok(false);
            }
        }
        mr.preds_checked = true;
        Ok(true)
    }
}
unsafe fn lazy_open_stored_rs(
    m: &mut CMapPreagg<'_>,
    cand: &mut CMapLazyStored,
    idx_out: &mut c_int,
) -> Result<*mut CSiftPreaggStored, sift_host::SiftError> {
    unsafe {
        cand.opened = true;
        let st = alloc_typed::<CSiftPreaggStored>(1, true)?;

        let u = m.run;
        let opened = sift_pg_map_stored_open(
            st,
            u.heap().cast(),
            u.host().cast(),
            cand.oid,
            m.run.spec().fact_quals,
            u.ext().elem.group_leaf,
        )?;
        if !opened {
            crate::common::host_free_ptr(st);
            return Ok(ptr::null_mut());
        }
        *idx_out = sift_pg_map_list_len(m.stored.cast::<sift_abi::PgList>().as_ref());
        m.stored = sift_pg_map_list_append(m.stored.cast(), st.cast())?.cast();
        Ok(st)
    }
}
pub(super) unsafe fn fold_raw_span_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    lo_idx: c_int,
    hi_idx: c_int,
    lo: i32,
    hi: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut sub_preds = mr.run.preds().to_vec();
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        tmp_lo.v = SiftColValUnion { i: i64::from(lo) };
        tmp_hi.v = SiftColValUnion { i: i64::from(hi) };
        sub_preds[lo_idx as usize].op = sift_f2_agg::preagg_pred::SIFT_COL_CMP_GE;
        sub_preds[lo_idx as usize].vals = ptr::addr_of!(tmp_lo);
        sub_preds[hi_idx as usize].op = sift_f2_agg::preagg_pred::SIFT_COL_CMP_LE;
        sub_preds[hi_idx as usize].vals = ptr::addr_of!(tmp_hi);
        sift_pg_map_pull_only_granule(mr.run.raw(), o, sub_preds.as_ptr())?;
        Ok(())
    }
}
unsafe fn load_range_zone_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    z_out: &mut SiftZone,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let phys = if mr.range_leaf >= 0 { o.leaf(mr.range_leaf) } else { -1 };
        if phys < 0 || !o.gd().is_some() {
            return Ok(false);
        }
        map_ensure_part_exc(mr, o)?;
        let mut part_z = SiftZone::default();
        let (mut z, mut empty) = (ptr::null(), false);
        if !sift_agg_preagg_load_range_zone(
            o,
            mr.pcx.cast(),
            phys,
            ptr::addr_of_mut!(mr.part_preds).cast(),
            &mut part_z,
            &mut z,
            &mut empty,
        ) || empty
            || z.is_null()
            || !zone_has_int_range(&*z)
        {
            return Ok(false);
        }
        *z_out = *z;
        Ok(true)
    }
}
pub(super) unsafe fn open_month_day_recs_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    date_leaf: c_int,
    month_stored: &mut *mut CSiftPreaggStored,
    month_idx: &mut c_int,
    month_rec: &mut *const SiftDerivedRecord,
    day_stored: &mut *mut CSiftPreaggStored,
    day_idx: &mut c_int,
    day_rec: &mut *const SiftDerivedRecord,
    miss: &mut Option<Miss>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut ms: *mut CSiftPreaggStored = ptr::null_mut();
        let mut ds: *mut CSiftPreaggStored = ptr::null_mut();
        let (mut mi, mut di) = (-1, -1);
        for (cur, st) in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(mr.stored.cast()).enumerate() {
            if (*st).rejected {
                continue;
            }
            if ms.is_null() && stored_is_month_for_leaf_rs(st, date_leaf) {
                ms = st;
                mi = cur as c_int;
            } else if ds.is_null() && stored_is_day_for_leaf_rs(st, date_leaf) {
                ds = st;
                di = cur as c_int;
            }
        }
        if (ms.is_null() || ds.is_null()) && !mr.lazy_stored.is_null() {
            for cand in sift_pg_base::pg::ast::list_iter_ptr::<CMapLazyStored>(mr.lazy_stored.cast()) {
                let cand = &mut *cand;
                if cand.opened || cand.plan_layout.ncubes <= 0 {
                    continue;
                }
                let cd = &cand.plan_layout.cube[0];
                let (mut has_month, mut has_day) = (false, false);
                for d in 0..(cd.ndims as usize) {
                    if c_int::from(cd.dim_leaf[d]) != date_leaf {
                        continue;
                    }
                    let dk = cd.dim_kind[d];
                    has_day |= map_date_day_dim(dk);
                    has_month |= !map_date_day_dim(dk) && map_month_dim(dk);
                }
                if ms.is_null() && has_month && !has_day {
                    ms = lazy_open_stored_rs(mr, cand, &mut mi)?;
                } else if ds.is_null() && has_day && !has_month {
                    ds = lazy_open_stored_rs(mr, cand, &mut di)?;
                }
                if !ms.is_null() && !ds.is_null() {
                    break;
                }
            }
        }
        if ms.is_null() || ds.is_null() {
            return Ok(false);
        }
        *month_stored = ms;
        *month_idx = mi;
        *day_stored = ds;
        *day_idx = di;
        let mr_rec = sift_pg_map_stored_elem_record(ms, o)?;
        let dr_rec = sift_pg_map_stored_elem_record(ds, o)?;
        *month_rec = mr_rec;
        *day_rec = dr_rec;
        if mr_rec.is_null() || dr_rec.is_null() {
            return Ok(false);
        }
        let month_ce = map_part_cache_at_rs(mr, ms, mi)?;
        let rej1 = map_budget_rec_rejects_rs(mr, month_ce, o, mr_rec)?;
        let mut rej2 = false;
        if !rej1 {
            rej2 = map_preopen_budget_rejects_rs(mr, o, ms, month_ce, mr_rec)?;
        }
        if rej1 || rej2 {
            *miss = Some(super::COST_MISS);
            return Ok(false);
        }
        Ok(true)
    }
}
/// Binds the payload of `rec`, then tries to answer the offer from it into `span`.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_bound_with(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    stored: *mut CSiftPreaggStored,
    stored_idx: c_int,
    rec: *const SiftDerivedRecord,
    span: *mut CMapCombineSpan,
    miss: &mut Option<Miss>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        Ok(bind_payload_cb_rs(mr, o, stored, stored_idx, rec, ptr::null_mut())? && map_try_bound_rs(mr, o, span, miss)?)
    }
}
unsafe fn try_combine_range_month_day_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    rsplit: &CMapRangeMonthDaySplit,
    rz: Option<&SiftZone>,
    miss: &mut Option<Miss>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (mut month_st, mut day_st, mut month_idx) = (ptr::null_mut(), ptr::null_mut(), -1);
        let (mut day_idx, mut month_rec, mut day_rec) = (-1, ptr::null(), ptr::null());
        if !open_month_day_recs_rs(
            mr,
            o,
            mr.range_leaf,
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
        let mut int_spans = [CMapRangeSubSpan::default(); MAP_RANGE_MD_PERIODS];
        let mut bnd_spans = [CMapRangeSubSpan::default(); MAP_RANGE_MD_BOUNDARY];
        let (mut nint, mut nbnd) = (0usize, 0usize);
        for i in 0..(rsplit.ninterior.clamp(0, MAP_RANGE_MD_PERIODS as i32) as usize) {
            let sp = rsplit.interior[i];
            if rz.is_none_or(|z| (z.max_bits as i64) >= i64::from(sp.lo) && (z.min_bits as i64) <= i64::from(sp.hi)) {
                int_spans[nint] = sp;
                nint += 1;
            }
        }
        for i in 0..(rsplit.nboundary.clamp(0, MAP_RANGE_MD_BOUNDARY as i32) as usize) {
            let sp = rsplit.boundary[i];
            if rz.is_none_or(|z| (z.max_bits as i64) >= i64::from(sp.lo) && (z.min_bits as i64) <= i64::from(sp.hi)) {
                bnd_spans[nbnd] = sp;
                nbnd += 1;
            }
        }
        if nint == 0 || nbnd == 0 {
            return Ok(false);
        }
        let rdim_slot = &mut (*mr.run.pipe()).dim[mr.range_dim as usize];
        let orig_rdim = *rdim_slot;
        let mut sub_month: CSiftStarDim = FromZeros::new_zeroed();
        let mut sub_day: CSiftStarDim = FromZeros::new_zeroed();
        let mut m_ord = [0u32; MAP_RANGE_MD_PERIODS];
        let mut m_lo = [0i64; MAP_RANGE_MD_PERIODS];
        let mut m_hi = [0i64; MAP_RANGE_MD_PERIODS];
        let mut m_max = [0i64; MAP_RANGE_MD_PERIODS * 2];
        let mut d_ord = [0u32; MAP_RANGE_MD_BOUNDARY];
        let mut d_lo = [0i64; MAP_RANGE_MD_BOUNDARY];
        let mut d_hi = [0i64; MAP_RANGE_MD_BOUNDARY];
        let mut d_max = [0i64; MAP_RANGE_MD_TREE];
        let build_sub = |spans: &[CMapRangeSubSpan],
                         sub: &mut CSiftStarDim,
                         ord: &mut [u32],
                         lo: &mut [i64],
                         hi: &mut [i64],
                         mx: &mut [i64]| {
            sift_agg_map_build_sub_rdim(
                orig_rdim,
                spans.as_ptr(),
                spans.len() as i32,
                ptr::addr_of_mut!(*sub).cast(),
                ord.as_mut_ptr(),
                lo.as_mut_ptr(),
                hi.as_mut_ptr(),
                mx.as_mut_ptr(),
            );
        };
        build_sub(&int_spans[..nint], &mut sub_month, &mut m_ord, &mut m_lo, &mut m_hi, &mut m_max);
        build_sub(&bnd_spans[..nbnd], &mut sub_day, &mut d_ord, &mut d_lo, &mut d_hi, &mut d_max);
        sift_pg_map_mcxt_reset(mr.gcx.cast(), false);
        let (orig_vq, orig_mc) = (mr.use_vq_cells, mr.use_month_cells);
        let (orig_hcm, orig_cm) = (mr.has_const_month, mr.const_month);
        let mut saved: [CMapCombineSpan; 2] = FromZeros::new_zeroed();
        let mut decided = Vec::new();
        let mr_u = mr.run;
        let preds = mr_u.preds().as_ptr().cast_mut();
        let npred = mr_u.npred();
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        let mut orig_preds = ptr::null_mut();
        let rewrote = sift_agg_map_narrow_range_preds(
            mr.gcx.cast(),
            o,
            preds,
            npred,
            mr.range_leaf,
            sub_month.hull_min,
            sub_month.hull_max,
            &mut tmp_lo,
            &mut tmp_hi,
            &mut decided,
            &mut orig_preds,
        )?;
        let sub_o = if rewrote { o.with_decided(&decided) } else { *o };
        *rdim_slot = ptr::addr_of!(sub_month).cast();
        mr.preds_checked = false;
        let month_ok = try_bound_with(mr, &sub_o, month_st, month_idx, month_rec, &mut saved[0], miss);
        if rewrote {
            sift_pg_base::guard::copy_opt(orig_preds, preds, npred as usize);
        }
        if !matches!(month_ok, Ok(true)) {
            *rdim_slot = orig_rdim;
            mr.preds_checked = false;
            mr.use_vq_cells = orig_vq;
            mr.use_month_cells = orig_mc;
            mr.has_const_month = orig_hcm;
            mr.const_month = orig_cm;
            return month_ok;
        }
        *rdim_slot = ptr::addr_of!(sub_day).cast();
        mr.preds_checked = false;
        let day_ok = try_bound_with(mr, o, day_st, day_idx, day_rec, &mut saved[1], miss);
        *rdim_slot = orig_rdim;
        mr.preds_checked = false;
        if day_ok.is_err() {
            sift_agg_map_release_bound(mr, &mut saved[0]);
            sift_agg_map_release_bound(mr, &mut saved[1]);
        }
        let raw_day = !day_ok?;
        let applied = map_apply_bound_rs(mr, o, &mut saved[0]);
        if applied.is_err() && !raw_day {
            sift_agg_map_release_bound(mr, &mut saved[1]);
        }
        applied?;
        if !saved[0].pb.stored.is_null() {
            sift_preagg_stored_scan(saved[0].pb.stored.cast());
        }
        if raw_day {
            *rdim_slot = ptr::addr_of!(sub_day).cast();
            let pulled = sift_pg_map_pull_only_granule(mr.run.raw(), o, ptr::null());
            *rdim_slot = orig_rdim;
            pulled?;
        } else {
            map_apply_bound_rs(mr, o, &mut saved[1])?;
            if !saved[1].pb.stored.is_null() {
                sift_preagg_stored_scan(saved[1].pb.stored.cast());
            }
        }
        crate::leaf::ops::sift_pg_map_note_elem_hit(
            saved[0].pb.stored,
            o,
            saved[0].pb.cube,
            (*mr_u.raw()).stats.cast(),
        );
        Ok(true)
    }
}
pub(super) unsafe fn date_classify_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    span_leaf_out: &mut c_int,
    skip_month_out: &mut bool,
    prefer_month_out: &mut bool,
    combined_out: &mut bool,
    miss: &mut Option<Miss>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mr_u = mr.run;
        let (mut span_lo, mut span_hi, mut span_leaf) = (-1, -1, -1);
        let mut span_split = CSiftPreaggMonthDaySplit::default();
        let total_stored = sift_pg_map_list_len(mr.stored.cast::<sift_abi::PgList>().as_ref())
            + sift_pg_map_list_len(mr.lazy_stored.cast::<sift_abi::PgList>().as_ref());
        let unaligned = if mr.range_dim < 0 && total_stored >= 2 {
            sift_agg_preagg_find_date_span(
                mr_u.preds().as_ptr(),
                mr_u.npred(),
                or.schema_ptr(),
                &mut span_lo,
                &mut span_hi,
                &mut span_leaf,
                &mut span_split,
            )
        } else {
            false
        };
        let (mut skip_month, mut prefer_month, mut try_combine) = (unaligned, false, unaligned);
        let (mut has_range_zone, mut rz) = (false, SiftZone::default());
        let by_day = total_stored >= 2
            && or.columns().get(mr.range_leaf as usize).is_some_and(|col| col.col_type == SIFT_COLT_DATE);
        let ranges = (mr.range_dim >= 0 && by_day).then(|| mr_u.dim(mr.range_dim));
        let rsplit = ranges.and_then(sift_agg_map_split_range_dim);
        if let Some(rsplit) = &rsplit {
            span_leaf = mr.range_leaf;
            has_range_zone = load_range_zone_rs(mr, or, &mut rz)?;
            sift_agg_map_classify_range_zone(
                mr_u.dim(mr.range_dim),
                rsplit,
                if has_range_zone { &rz } else { ptr::null() },
                &mut skip_month,
                &mut prefer_month,
                &mut try_combine,
            );
        } else {
            super::classify_date_span_rs(
                unaligned,
                or,
                mr_u.npred(),
                span_lo,
                span_hi,
                &span_split,
                &mut skip_month,
                &mut prefer_month,
                &mut try_combine,
            );
        }
        *span_leaf_out = span_leaf;
        *skip_month_out = skip_month;
        *prefer_month_out = prefer_month;
        *combined_out = false;
        if try_combine {
            if let Some(rsplit) = &rsplit {
                *combined_out = try_combine_range_month_day_rs(
                    mr,
                    or,
                    rsplit,
                    if has_range_zone { Some(&rz) } else { None },
                    miss,
                )?;
            } else if sift_agg_map_month_day_split_ok(&span_split) {
                *combined_out =
                    super::try_combine_month_day_rs(mr, or, span_lo, span_hi, span_leaf, &span_split, miss)?;
            }
        }
        Ok(())
    }
}
