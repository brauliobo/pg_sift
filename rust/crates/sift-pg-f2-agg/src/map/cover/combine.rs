use crate::common::{err_failed, host_alloc_in};
pub(crate) use crate::leaf::ops::{sift_pg_map_pull_only_granule, sift_pg_map_stored_elem_record};
use crate::map::abi::{
    CMapCombineSpan, CMapLazyStored, CMapPreagg, CMapPreaggPart, CMapPreaggStored,
};
use crate::map::bind::{map_bind_payload_rs, sift_pg_map_list_append, sift_pg_map_stored_open};
use crate::map::bound::{map_apply_bound_rs, map_try_bound_rs, sift_pg_map_note_elem_hit};
use crate::map::dim::{map_dim_gran_ok_rs, sift_pg_map_list_nth};
use crate::map::emit::{
    map_budget_rec_rejects_rs, map_part_cache_at_rs, map_preopen_budget_rejects_rs,
    sift_pg_map_list_len, sift_pg_map_mcxt_reset,
};
use crate::map::month_day::{
    CMapRangeMonthDaySplit, CMapRangeSubSpan, MAP_RANGE_MD_BOUNDARY, MAP_RANGE_MD_PERIODS,
    SiftAggMapBuildSubRdimArgs, SiftAggMapNarrowRangePredsArgs, sift_agg_map_build_sub_rdim,
    sift_agg_map_classify_range_zone, sift_agg_map_month_day_split_ok,
    sift_agg_map_narrow_range_preds, sift_agg_map_split_range_dim,
};
use crate::map_helpers::{map_date_day_dim, map_ensure_part_exc, map_month_dim};
use crate::preagg::dist::bind::sift_agg_preagg_elem_cal_ok;
use crate::preagg::dist::sift_agg_preagg_zone_const_part_ok;
use crate::preagg::elem::preds::{
    SiftAggPreaggPredsPassDimsArgs, SiftAggPreaggPredsUnusableInPartArgs,
    sift_agg_preagg_preds_pass_dims, sift_agg_preagg_preds_unusable_in_part,
};
use crate::preagg::elem::range::{
    SiftAggPreaggRangeMatchMonthArgs, sift_agg_preagg_load_range_zone,
    sift_agg_preagg_range_match_month,
};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggMonthDaySplit, sift_agg_preagg_cube_is_day_for_leaf,
    sift_agg_preagg_cube_is_month_for_leaf, sift_agg_preagg_find_date_span,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColPred, SiftColValUnion, SiftColValue, SiftZone,
};
const MAP_RANGE_MD_TREE: usize = MAP_RANGE_MD_BOUNDARY * 2;
use sift_pg_f2_storage::consts::SLUG_COST_EXCEEDS;
#[inline]
pub(super) unsafe fn sift_preagg_stored_scan(stored: *mut sift_abi::handles::SiftPreaggStored) {
    unsafe { crate::preagg::core::source_live::sift_preagg_stored_scan(stored.cast()) };
}
#[inline]
pub(crate) const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (sift_f2_part::SIFT_ZONE_NONE | sift_f2_part::SIFT_ZONE_FLOAT)) == 0
}
pub(super) unsafe fn stored_is_month_for_leaf_rs(
    stored: *const CMapPreaggStored,
    date_leaf: c_int,
) -> bool {
    if stored.is_null() {
        return false;
    }
    unsafe {
        let st = &*stored.cast::<CMapPreaggStored>();
        st.plan_layout.ncubes > 0
            && sift_agg_preagg_cube_is_month_for_leaf(&st.plan_layout.cube[0], date_leaf)
    }
}
pub(super) unsafe fn stored_is_day_for_leaf_rs(
    stored: *const CMapPreaggStored,
    date_leaf: c_int,
) -> bool {
    if stored.is_null() {
        return false;
    }
    unsafe {
        let st = &*stored.cast::<CMapPreaggStored>();
        st.plan_layout.ncubes > 0
            && sift_agg_preagg_cube_is_day_for_leaf(&st.plan_layout.cube[0], date_leaf)
    }
}
unsafe fn mark_stored_part_rejected(m: &mut CMapPreagg, stored: *const c_void) {
    unsafe {
        let n = sift_pg_map_list_len(m.stored.cast());
        for idx in 0..n {
            if sift_pg_map_list_nth(m.stored.cast(), idx).cast_const() == stored {
                if idx < 64 {
                    m.part_rejected_mask |= 1u64 << (idx as u32);
                }
                return;
            }
        }
    }
}
pub(super) unsafe fn bind_payload_cb_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    stored: *mut c_void,
    stored_idx: c_int,
    rec: *const SiftDerivedRecord,
    incompat: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if !map_bind_payload_rs(m, o, stored, stored_idx, rec, incompat, err) || err_failed(err) {
            return false;
        }
        let mr = &mut *m;
        let pp = &*mr.pb.pp.cast::<CMapPreaggPart>();
        let cd = ptr::addr_of!(pp.cube[mr.pb.cube as usize]);
        let (preds, npred) = ((*mr.u).ps.pred, (*mr.u).ps.npred);
        if !sift_agg_preagg_preds_pass_dims(SiftAggPreaggPredsPassDimsArgs {
            o,
            pcx: mr.bcx,
            preds,
            npred,
            psets: mr.psets.cast(),
            pred_dim: mr.pb.eb.pred_dim,
            cd,
            pb: ptr::addr_of_mut!(mr.pb.pbind).cast(),
        }) {
            if sift_agg_preagg_preds_unusable_in_part(SiftAggPreaggPredsUnusableInPartArgs {
                o,
                pcx: mr.bcx,
                preds,
                npred,
                psets: mr.psets.cast(),
                pred_dim: mr.pb.eb.pred_dim,
                cd,
                pb: ptr::addr_of_mut!(mr.pb.pbind).cast(),
            }) {
                mark_stored_part_rejected(&mut *(m), stored);
            }
            return false;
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
            return false;
        }
        let (mut pruned, mut dim_ok) = (false, false);
        let _ = map_dim_gran_ok_rs(m, o, &mut pruned, &mut dim_ok, err);
        return_on_error!(err, false);
        if !dim_ok {
            for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                if mr.pb.db.req[i].dim < 0
                    && !sift_agg_preagg_zone_const_part_ok(
                        o,
                        mr.dim_ctx.req[i].raw_leaf,
                        mr.pb.db.req[i].phys_leaf,
                    )
                {
                    mark_stored_part_rejected(&mut *(m), stored);
                    break;
                }
            }
            return false;
        }
        if !pruned
            && mr.range_dim >= 0
            && !(*o).gd.is_null()
            && (mr.pb.eb.range_month_dim < 0
                || !map_date_day_dim((*cd).dim_kind[mr.pb.eb.range_month_dim as usize]))
        {
            let mut nmatch = 0u32;
            let rpay = if mr.has_count_rows {
                mr.dist_rpay.as_ptr()
            } else {
                mr.rpay.as_ptr()
            };
            if !sift_agg_preagg_range_match_month(SiftAggPreaggRangeMatchMonthArgs {
                o,
                pcx: mr.bcx,
                dim: (*(*mr.u).pipe).dim[mr.range_dim as usize].cast(),
                range_leaf: mr.range_leaf,
                cd,
                month_dim: mr.pb.eb.range_month_dim,
                pb: ptr::addr_of_mut!(mr.pb.pbind).cast(),
                distinct_pay: mr.has_count_rows,
                rpay,
                nkeys: (*mr.spec).nkeys,
                use_month_cells: ptr::null_mut(),
                match_rows: &mut mr.match_rows,
                match_cap: &mut mr.match_cap,
                nmatch: &mut nmatch,
            }) {
                return false;
            }
        }
        mr.preds_checked = true;
        true
    }
}
unsafe fn lazy_open_stored_rs(
    m: &mut CMapPreagg,
    cand: &mut CMapLazyStored,
    idx_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cand.opened = true;
        let st = host_alloc_in(
            ptr::null_mut::<HostMemCtx>(),
            size_of::<CMapPreaggStored>(),
            8,
            true,
        );
        if st.is_null() {
            return ptr::null_mut();
        }
        let u = &*m.u;
        let opened = sift_pg_map_stored_open(
            st.cast(),
            u.vet_heap.cast(),
            u.host.cast(),
            cand.oid,
            (*m.spec).fact_quals,
            (*u.x).elem.group_leaf,
            err,
        );
        if err_failed(err) || !opened {
            crate::common::host_free_ptr(st);
            return ptr::null_mut();
        }
        *idx_out = sift_pg_map_list_len(m.stored.cast());
        m.stored = sift_pg_map_list_append(m.stored.cast(), st.cast(), err).cast();
        return_on_error!(err, ptr::null_mut());
        st.cast()
    }
}
pub(super) unsafe fn fold_raw_span_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    lo_idx: c_int,
    hi_idx: c_int,
    lo: i32,
    hi: i32,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let u = (*m).u;
        let npred = (*u).ps.npred.max(0) as usize;
        let mut sub_preds: Vec<SiftColPred> =
            sift_pg_base::guard::opt_slice((*u).ps.pred, npred).to_vec();
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        tmp_lo.v = SiftColValUnion { i: i64::from(lo) };
        tmp_hi.v = SiftColValUnion { i: i64::from(hi) };
        sub_preds[lo_idx as usize].op = sift_f2_agg::preagg_pred::SIFT_COL_CMP_GE;
        sub_preds[lo_idx as usize].vals = ptr::addr_of!(tmp_lo);
        sub_preds[hi_idx as usize].op = sift_f2_agg::preagg_pred::SIFT_COL_CMP_LE;
        sub_preds[hi_idx as usize].vals = ptr::addr_of!(tmp_hi);
        sift_pg_map_pull_only_granule(u, o, sub_preds.as_ptr(), err);
    }
}
unsafe fn load_range_zone_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    z_out: &mut SiftZone,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let phys = if mr.range_leaf >= 0 {
            (*o).offer_leaf(mr.range_leaf)
        } else {
            -1
        };
        if phys < 0 || (*o).gd.is_null() {
            return false;
        }
        map_ensure_part_exc(&mut *m, o, err);
        return_on_error!(err, false);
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
            return false;
        }
        *z_out = *z;
        true
    }
}
pub(super) struct OpenMonthDayRecsRsArgs<'a3, 'a4, 'a5> {
    pub(super) day_stored: &'a3 mut *mut c_void,
    pub(super) day_idx: &'a4 mut c_int,
    pub(super) day_rec: &'a5 mut *const SiftDerivedRecord,
    pub(super) miss_reason: *mut *const c_char,
    pub(super) miss_fixable: *mut bool,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn open_month_day_recs_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    date_leaf: c_int,
    month_stored: &mut *mut c_void,
    month_idx: &mut c_int,
    month_rec: &mut *const SiftDerivedRecord,
    OpenMonthDayRecsRsArgs {
        day_stored,
        day_idx,
        day_rec,
        miss_reason,
        miss_fixable,
        err,
    }: OpenMonthDayRecsRsArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let mut ms: *mut c_void = ptr::null_mut();
        let mut ds: *mut c_void = ptr::null_mut();
        let (mut mi, mut di) = (-1, -1);
        let nstored = sift_pg_map_list_len((*m).stored.cast());
        for cur in 0..nstored {
            let st = sift_pg_map_list_nth((*m).stored.cast(), cur);
            if (*st.cast::<CMapPreaggStored>()).rejected {
                continue;
            }
            if ms.is_null() && stored_is_month_for_leaf_rs(st.cast(), date_leaf) {
                ms = st;
                mi = cur;
            } else if ds.is_null() && stored_is_day_for_leaf_rs(st.cast(), date_leaf) {
                ds = st;
                di = cur;
            }
        }
        if (ms.is_null() || ds.is_null()) && !(*m).lazy_stored.is_null() {
            let nlazy = sift_pg_map_list_len((*m).lazy_stored.cast());
            for li in 0..nlazy {
                let cand =
                    sift_pg_map_list_nth((*m).lazy_stored.cast(), li).cast::<CMapLazyStored>();
                if (*cand).opened || (*cand).plan_layout.ncubes <= 0 {
                    continue;
                }
                let cd = &(*cand).plan_layout.cube[0];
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
                    ms = lazy_open_stored_rs(&mut *(m), &mut *(cand), &mut mi, err);
                } else if ds.is_null() && has_day && !has_month {
                    ds = lazy_open_stored_rs(&mut *(m), &mut *(cand), &mut di, err);
                }
                return_on_error!(err, false);
                if !ms.is_null() && !ds.is_null() {
                    break;
                }
            }
        }
        if ms.is_null() || ds.is_null() {
            return false;
        }
        *month_stored = ms;
        *month_idx = mi;
        *day_stored = ds;
        *day_idx = di;
        let mr_rec = sift_pg_map_stored_elem_record(ms, o, err);
        return_on_error!(err, false);
        let dr_rec = sift_pg_map_stored_elem_record(ds, o, err);
        return_on_error!(err, false);
        *month_rec = mr_rec;
        *day_rec = dr_rec;
        if mr_rec.is_null() || dr_rec.is_null() {
            return false;
        }
        let month_ce = map_part_cache_at_rs(m, ms, mi, err);
        return_on_error!(err, false);
        let mut rej1 = false;
        let _ = map_budget_rec_rejects_rs(m, month_ce, o, mr_rec, &mut rej1, err);
        return_on_error!(err, false);
        let mut rej2 = false;
        if !rej1 {
            let _ = map_preopen_budget_rejects_rs(m, o, ms, month_ce, mr_rec, &mut rej2, err);
            return_on_error!(err, false);
        }
        if rej1 || rej2 {
            if !miss_reason.is_null() {
                *miss_reason = SLUG_COST_EXCEEDS.as_ptr().cast::<c_char>();
            }
            sift_pg_base::guard::write_opt(miss_fixable, false);
            return false;
        }
        true
    }
}
unsafe fn try_combine_range_month_day_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    rsplit: &CMapRangeMonthDaySplit,
    rz: Option<&SiftZone>,
    miss_reason: *mut *const c_char,
    miss_fixable: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let (mut month_st, mut day_st, mut month_idx) = (ptr::null_mut(), ptr::null_mut(), -1);
        let (mut day_idx, mut month_rec, mut day_rec) = (-1, ptr::null(), ptr::null());
        if !open_month_day_recs_rs(
            m,
            o,
            mr.range_leaf,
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
        let mut int_spans = [CMapRangeSubSpan::default(); MAP_RANGE_MD_PERIODS];
        let mut bnd_spans = [CMapRangeSubSpan::default(); MAP_RANGE_MD_BOUNDARY];
        let (mut nint, mut nbnd) = (0usize, 0usize);
        for i in 0..(rsplit.ninterior.clamp(0, MAP_RANGE_MD_PERIODS as i32) as usize) {
            let sp = rsplit.interior[i];
            if rz.is_none_or(|z| {
                (z.max_bits as i64) >= i64::from(sp.lo) && (z.min_bits as i64) <= i64::from(sp.hi)
            }) {
                int_spans[nint] = sp;
                nint += 1;
            }
        }
        for i in 0..(rsplit.nboundary.clamp(0, MAP_RANGE_MD_BOUNDARY as i32) as usize) {
            let sp = rsplit.boundary[i];
            if rz.is_none_or(|z| {
                (z.max_bits as i64) >= i64::from(sp.lo) && (z.min_bits as i64) <= i64::from(sp.hi)
            }) {
                bnd_spans[nbnd] = sp;
                nbnd += 1;
            }
        }
        if nint == 0 || nbnd == 0 {
            return false;
        }
        let orig_rdim = (*(*mr.u).pipe).dim[mr.range_dim as usize];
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
            sift_agg_map_build_sub_rdim(SiftAggMapBuildSubRdimArgs {
                orig: orig_rdim,
                spans: spans.as_ptr(),
                nspans: spans.len() as i32,
                sub_out: ptr::addr_of_mut!(*sub).cast(),
                ord_buf: ord.as_mut_ptr(),
                lo_buf: lo.as_mut_ptr(),
                hi_buf: hi.as_mut_ptr(),
                max_buf: mx.as_mut_ptr(),
            });
        };
        build_sub(
            &int_spans[..nint],
            &mut sub_month,
            &mut m_ord,
            &mut m_lo,
            &mut m_hi,
            &mut m_max,
        );
        build_sub(
            &bnd_spans[..nbnd],
            &mut sub_day,
            &mut d_ord,
            &mut d_lo,
            &mut d_hi,
            &mut d_max,
        );
        sift_pg_map_mcxt_reset(mr.gcx.cast(), false);
        let (orig_vq, orig_mc) = (mr.use_vq_cells, mr.use_month_cells);
        let (orig_hcm, orig_cm) = (mr.has_const_month, mr.const_month);
        let mut saved: [CMapCombineSpan; 2] = FromZeros::new_zeroed();
        let mut sub_o = *o;
        let preds = (*mr.u).ps.pred.cast_mut();
        let npred = (*mr.u).ps.npred;
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        let mut orig_preds = ptr::null_mut();
        let rewrote = sift_agg_map_narrow_range_preds(SiftAggMapNarrowRangePredsArgs {
            cx: mr.gcx.cast(),
            o,
            preds,
            npred,
            range_leaf: mr.range_leaf,
            hull_lo: sub_month.hull_min,
            hull_hi: sub_month.hull_max,
            tmp_lo: &mut tmp_lo,
            tmp_hi: &mut tmp_hi,
            sub_o: &mut sub_o,
            orig_preds_out: &mut orig_preds,
        });
        (*(*mr.u).pipe).dim[mr.range_dim as usize] = ptr::addr_of!(sub_month).cast();
        mr.preds_checked = false;
        let mut ok = bind_payload_cb_rs(
            m,
            &sub_o,
            month_st,
            month_idx,
            month_rec,
            ptr::null_mut(),
            err,
        );
        if ok && !err_failed(err) {
            let mut pb_ok = false;
            let _ = map_try_bound_rs(
                m,
                &sub_o,
                &mut saved[0],
                miss_reason,
                miss_fixable,
                &mut pb_ok,
                err,
            );
            ok = pb_ok;
        }
        if rewrote {
            ptr::copy_nonoverlapping(orig_preds, preds, npred as usize);
        }
        if err_failed(err) || !ok {
            (*(*mr.u).pipe).dim[mr.range_dim as usize] = orig_rdim;
            mr.preds_checked = false;
            mr.use_vq_cells = orig_vq;
            mr.use_month_cells = orig_mc;
            mr.has_const_month = orig_hcm;
            mr.const_month = orig_cm;
            return false;
        }
        (*(*mr.u).pipe).dim[mr.range_dim as usize] = ptr::addr_of!(sub_day).cast();
        mr.preds_checked = false;
        let mut raw_day = false;
        let b_day = bind_payload_cb_rs(m, o, day_st, day_idx, day_rec, ptr::null_mut(), err);
        let p_day = if b_day && !err_failed(err) {
            let mut pb_ok = false;
            let _ = map_try_bound_rs(
                m,
                o,
                &mut saved[1],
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
            (*(*mr.u).pipe).dim[mr.range_dim as usize] = orig_rdim;
            mr.preds_checked = false;
            return false;
        }
        if !b_day || !p_day {
            raw_day = true;
        }
        (*(*mr.u).pipe).dim[mr.range_dim as usize] = orig_rdim;
        mr.preds_checked = false;
        let _ = map_apply_bound_rs(m, o, &mut saved[0], err);
        return_on_error!(err, false);
        if !saved[0].pb.stored.is_null() {
            sift_preagg_stored_scan(saved[0].pb.stored.cast());
        }
        if raw_day {
            (*(*mr.u).pipe).dim[mr.range_dim as usize] = ptr::addr_of!(sub_day).cast();
            sift_pg_map_pull_only_granule(mr.u, o, ptr::null(), err);
            (*(*mr.u).pipe).dim[mr.range_dim as usize] = orig_rdim;
            return_on_error!(err, false);
        } else {
            let _ = map_apply_bound_rs(m, o, &mut saved[1], err);
            return_on_error!(err, false);
            if !saved[1].pb.stored.is_null() {
                sift_preagg_stored_scan(saved[1].pb.stored.cast());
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
pub(super) struct DateClassifyRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(super) m: *mut CMapPreagg,
    pub(super) o: *const CSiftF2GranOffer,
    pub(super) span_leaf_out: &'a0 mut c_int,
    pub(super) skip_month_out: &'a1 mut bool,
    pub(super) prefer_month_out: &'a2 mut bool,
    pub(super) combined_out: &'a3 mut bool,
    pub(super) miss_reason: *mut *const c_char,
    pub(super) miss_fixable: *mut bool,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn date_classify_rs(
    DateClassifyRsArgs {
        m,
        o,
        span_leaf_out,
        skip_month_out,
        prefer_month_out,
        combined_out,
        miss_reason,
        miss_fixable,
        err,
    }: DateClassifyRsArgs<'_, '_, '_, '_>,
) {
    unsafe {
        let mr = &mut *m;
        let or = &*o;
        let (mut span_lo, mut span_hi, mut span_leaf) = (-1, -1, -1);
        let mut span_split = CSiftPreaggMonthDaySplit::default();
        let total_stored =
            sift_pg_map_list_len(mr.stored.cast()) + sift_pg_map_list_len(mr.lazy_stored.cast());
        let unaligned = if mr.range_dim < 0 && total_stored >= 2 {
            sift_agg_preagg_find_date_span(
                (*mr.u).ps.pred,
                (*mr.u).ps.npred,
                or.schema,
                &mut span_lo,
                &mut span_hi,
                &mut span_leaf,
                &mut span_split,
            )
        } else {
            false
        };
        let (mut skip_month, mut prefer_month, mut try_combine) = (unaligned, false, unaligned);
        let (mut range_md, mut has_range_zone) = (false, false);
        let (mut rsplit, mut rz) = (CMapRangeMonthDaySplit::default(), SiftZone::default());
        if mr.range_dim >= 0
            && total_stored >= 2
            && mr.range_leaf >= 0
            && mr.range_leaf < (*or.schema).ncols
            && (*(*or.schema).cols.add(mr.range_leaf as usize)).col_type == SIFT_COLT_DATE
            && sift_agg_map_split_range_dim(
                (*(*mr.u).pipe).dim[mr.range_dim as usize].cast(),
                &mut rsplit,
            )
        {
            range_md = true;
            span_leaf = mr.range_leaf;
            has_range_zone = load_range_zone_rs(m, o, &mut rz, err);
            return_on_error!(err);
            sift_agg_map_classify_range_zone(
                (*(*mr.u).pipe).dim[mr.range_dim as usize].cast(),
                &rsplit,
                if has_range_zone { &rz } else { ptr::null() },
                &mut skip_month,
                &mut prefer_month,
                &mut try_combine,
            );
        } else {
            super::classify_date_span_rs(super::ClassifyDateSpanRsArgs {
                unaligned_date_span: unaligned,
                o,
                npred_u: (*mr.u).ps.npred,
                span_lo,
                span_hi,
                split: &span_split,
                skip_month_out: &mut skip_month,
                prefer_month_out: &mut prefer_month,
                try_combine_out: &mut try_combine,
            });
        }
        *span_leaf_out = span_leaf;
        *skip_month_out = skip_month;
        *prefer_month_out = prefer_month;
        *combined_out = false;
        if try_combine {
            if range_md {
                *combined_out = try_combine_range_month_day_rs(
                    m,
                    o,
                    &rsplit,
                    if has_range_zone { Some(&rz) } else { None },
                    miss_reason,
                    miss_fixable,
                    err,
                );
            } else if sift_agg_map_month_day_split_ok(&span_split) {
                *combined_out = super::try_combine_month_day_rs(super::TryCombineMonthDayRsArgs {
                    m,
                    o,
                    lo_idx: span_lo,
                    hi_idx: span_hi,
                    date_leaf: span_leaf,
                    split: &span_split,
                    miss_reason,
                    miss_fixable,
                    err,
                });
            }
        }
    }
}
