use super::derived::*;
use super::derived_bind::{BindCubesArgs, bind_cubes};
use crate::common::{err_failed, sift_host_pg_mcxt_reset};
use crate::preagg::dist::{sift_agg_preagg_elem_cal_ok, sift_agg_preagg_pred_bind_alloc};
use crate::preagg::elem::{
    SiftAggPreaggPredsPassOrPartialArgs, SiftAggPreaggPredsUnusableInPartExArgs,
    sift_agg_preagg_preds_pass_or_partial, sift_agg_preagg_preds_unusable_in_part_ex,
    sift_agg_preagg_rebind_list_dicts,
};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, CSiftPreaggMonthDaySplit, SIFT_PREAGG_MAX_DIMS,
    sift_agg_preagg_cube_is_day_for_leaf, sift_agg_preagg_cube_is_month_for_leaf,
    sift_agg_preagg_find_date_span,
};
use crate::two::core::abi::{
    CSiftPreaggStored, CTwoPreaggCtx, TWO_DERIVED_BASE_DICT_REF, TWO_DERIVED_PART_ID,
    TWO_PPASS_NONE, TWO_XELEM_COLS, dlh_out_attnum, dlp_lookup_stale, dlp_preagg,
    gran_nulls_none_have_mask, offer_leaf, pg_list_ptrs, record_covers_offer, stored_slot,
};
use crate::two::core::pg::{
    sift_f2pg_two_gran_nulls_read, sift_f2pg_two_list_copy, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_mcxt_switch, sift_f2pg_two_misc_op, sift_f2pg_two_preagg_record_open,
    sift_f2pg_two_rel_has_emb_preagg, sift_f2pg_two_stored_elem_record, sift_part_open_desc,
    sift_preagg_bind_same_layout, sift_preagg_bind_save_layout, sift_preagg_part_open,
    sift_preagg_record_section,
};
use crate::two::fold::par::two_preagg_batch_flush_rs;
use crate::two::fold::try_gran_exec::two_preagg_validate_bound;
use crate::two::shared::cache::{
    TwoPreaggSharedOpenPartArgs, two_preagg_bind_part, two_preagg_has_viable_stored,
    two_preagg_shared_flush_all, two_preagg_shared_open_part,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_LE};
use sift_f2_agg::two_preagg::derived_bind::{
    MonthDaySubSpan, build_month_day_spans, cal_grain_unusable, check_derived_schema_incompat,
};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::soa_pack::SiftPreaggGranNulls;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue};
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
unsafe fn bind_payload(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    stored: *mut CSiftPreaggStored,
    mut record: *const SiftDerivedRecord,
    mut schema_incompat: Option<&mut bool>,
    err: *mut SiftErrBuf,
) -> bool {
    if let Some(si) = schema_incompat.as_deref_mut() {
        *si = false;
    }
    unsafe {
        let der_gen = if record.is_null() {
            0
        } else {
            (*record).link.derived_gen
        };
        let dict_gen =
            if !record.is_null() && ((*record).link.flags & TWO_DERIVED_BASE_DICT_REF) == 0 {
                der_gen
            } else {
                0
            };
        let want_tag = sift_preagg_record_section(stored, record, o);
        let cur_gen = if ctx.pb.record.is_null() {
            0
        } else {
            (*ctx.pb.record).link.derived_gen
        };
        if ctx.bound
            && cur_gen == der_gen
            && ctx.pb.stored == stored
            && (!ctx.derived_cubes.is_null()
                || (!ctx.pb.pp.is_null() && (*ctx.pb.pp).sec_tag == want_tag))
        {
            if !record.is_null() {
                ctx.bound_record = *record;
            }
            return ctx.pb.usable;
        }
        if !ctx.shared.is_null() {
            two_preagg_shared_flush_all(ctx.shared.cast(), err);
        } else {
            two_preagg_batch_flush_rs(ctx, err);
        }
        return_on_error!(err, false);
        detach_derived_cubes(ctx, false, &mut *err);
        let _ = sift_host_pg_mcxt_reset(ctx.payload_cx, err);
        return_on_error!(err, false);
        let offer = &*o;
        let rel = if !stored.is_null() {
            (*stored).index
        } else {
            offer.rel
        };
        let old = sift_f2pg_two_mcxt_switch(ctx.payload_cx);
        if !record.is_null() {
            ctx.bound_record = *record;
            record = &raw const ctx.bound_record;
        }
        let (mut part, mut derived, mut pp) = (ptr::null(), ptr::null_mut(), ptr::null());
        if !ctx.shared.is_null()
            && !record.is_null()
            && two_preagg_shared_open_part(TwoPreaggSharedOpenPartArgs {
                shared_p: ctx.shared.cast(),
                rel,
                o,
                stored,
                record,
                part_out: &mut part,
                derived_out: &mut derived,
                pp_out: &mut pp,
                err,
            })
        {
            if !err_failed(err)
                && !derived.is_null()
                && !derived_list_matches_lctx(
                    &mut *ctx.list_bind,
                    offer,
                    rel.cast(),
                    &*derived,
                    &mut *err,
                )
            {
                derived = ptr::null_mut();
            }
            if !err_failed(err) {
                if !derived.is_null() {
                    pp = dlp_preagg(derived);
                    ctx.derived_shared = true;
                } else if !record_covers_offer(stored, record, offer) {
                    pp = ptr::null();
                }
            }
        } else if !err_failed(err) {
            let opened = if !record.is_null() {
                sift_part_open_desc(rel, (&raw const (*record).part), TWO_DERIVED_PART_ID)
            } else {
                ptr::null_mut()
            };
            if !opened.is_null() {
                let rp =
                    sift_f2pg_two_mcxt_alloc(ptr::null_mut(), SIFT_PART_READ_PAGE_SZ, 0, true, err);
                if !err_failed(err) {
                    let p = &mut *opened;
                    p.read_page = rp.cast();
                    p.read_page_mask = 0;
                }
            }
            part = if !opened.is_null() {
                opened.cast::<c_void>()
            } else {
                offer.part.cast()
            };
            if !err_failed(err) {
                derived = derived_list_bind_part_rs(
                    &mut *ctx.list_bind,
                    offer,
                    rel.cast(),
                    part.cast(),
                    stored,
                    record,
                    &mut *err,
                );
            }
            if !err_failed(err) {
                if !derived.is_null() {
                    pp = dlp_preagg(derived);
                } else if record.is_null() || record_covers_offer(stored, record, offer) {
                    pp = sift_f2pg_two_preagg_record_open(stored, rel, part.cast(), record, o, err);
                }
            }
        }
        sift_f2pg_two_mcxt_switch(old);
        return_on_error!(err, false);
        let mut dict = *offer;
        if dict_gen != 0 {
            dict.rel = rel;
            dict.part = part.cast();
            dict.desc = (&raw const (*record).part).cast();
        }
        let same_layout = ctx.bound
            && ctx.pb.stored == stored
            && ctx.dict_gen == dict_gen
            && ctx.layout_mapped == !derived.is_null()
            && (derived.is_null() || ctx.layout_outputs == dlh_out_attnum(&(*derived).hdr))
            && sift_preagg_bind_same_layout(&ctx.layout, pp);
        if same_layout {
            let mut cand = ctx.derived_cubes;
            while !cand.is_null() {
                (*cand).pp = pp;
                (*cand).record = record;
                (*cand).derived = derived;
                let cd =
                    &(*pp).cube[(*cand).cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
                sift_agg_preagg_rebind_list_dicts(
                    cd,
                    (*cand).dict.as_mut_ptr(),
                    derived.cast::<c_void>(),
                );
                cand = (*cand).next;
            }
        } else {
            let _ = sift_host_pg_mcxt_reset(ctx.pcx, err);
            return_on_error!(err, false);
            ctx.match_rows = ptr::null_mut();
            ctx.match_cap = 0;
            ctx.derived_cubes = ptr::null_mut();
            let old2 = sift_f2pg_two_mcxt_switch(ctx.pcx);
            ctx.pb = FromZeros::new_zeroed();
            ctx.pb.cov_miss = i32::MAX;
            ctx.pb.score = f64::MAX;
            ctx.pb.key_dim = -1;
            ctx.pb.nn_check_cube = -1;
            ctx.pb.stored = stored;
            ctx.pb.pbind.exc = ctx.exceptions;
            ctx.pb.pbind.nexc = ctx.nexceptions;
            sift_agg_preagg_pred_bind_alloc(&mut ctx.pb.pbind, (*ctx.u).ps.npred, true);
            let mut schema_ok = bind_cubes(BindCubesArgs {
                ctx,
                o,
                dict: &dict,
                pp,
                derived,
                stored,
                record,
                err,
            });
            if !err_failed(err)
                && record.is_null()
                && !derived.is_null()
                && ctx.derived_cubes.is_null()
            {
                let _ = sift_f2pg_two_misc_op(
                    4,
                    (&raw mut derived).cast::<c_void>(),
                    ptr::null_mut(),
                    err,
                );
                sift_f2pg_two_mcxt_switch(ctx.payload_cx);
                pp = sift_preagg_part_open(rel, part.cast()).cast::<CPreaggPart>();
                sift_f2pg_two_mcxt_switch(ctx.pcx);
                schema_ok = bind_cubes(BindCubesArgs {
                    ctx,
                    o,
                    dict: &dict,
                    pp,
                    derived: ptr::null_mut(),
                    stored: ptr::null_mut(),
                    record: ptr::null(),
                    err,
                });
            }
            if !err_failed(err)
                && let Some(si) = schema_incompat.as_deref_mut()
                && !pp.is_null()
                && (*pp).hdr.ncubes > 0
                && !ctx.pb.usable
                && ctx.derived_cubes.is_null()
                && !schema_ok
                && !offer.gd.is_null()
                && offer.phys.is_null()
            {
                let nel = (*ctx.u).nel.clamp(0, TWO_XELEM_COLS as i32) as usize;
                let mut rl = [0i32; TWO_XELEM_COLS];
                let mut pl = [0i32; TWO_XELEM_COLS];
                for c in 0..nel {
                    rl[c] = (*(*ctx.u).x).elem.col_leaf[c];
                    pl[c] = if rl[c] >= 0 {
                        offer_leaf(offer, rl[c])
                    } else {
                        -1
                    };
                }
                *si = check_derived_schema_incompat((*ctx.plan).outer_dims, &rl[..nel], &pl[..nel]);
            }
            let keep_layout = ctx.pb.usable
                || !ctx.derived_cubes.is_null()
                || matches!(schema_incompat, Some(&mut true));
            if !err_failed(err) && keep_layout {
                sift_preagg_bind_save_layout(&mut ctx.layout, pp);
            } else {
                ctx.layout.ncubes = 0;
            }
            ctx.dict_gen = dict_gen;
            ctx.layout_mapped = !derived.is_null();
            if !derived.is_null() {
                ctx.layout_outputs = dlh_out_attnum(&(*derived).hdr);
            }
            sift_f2pg_two_mcxt_switch(old2);
            return_on_error!(err, false);
        }
        if !ctx.derived_cubes.is_null() {
            ctx.pb = *ctx.derived_cubes;
        } else if !derived.is_null() {
            if !ctx.derived_shared {
                let _ = sift_f2pg_two_misc_op(
                    4,
                    (&raw mut derived).cast::<c_void>(),
                    ptr::null_mut(),
                    err,
                );
            }
            ctx.derived_shared = false;
            pp = ptr::null();
        }
        ctx.pb.pp = pp;
        ctx.pb.record = record;
        ctx.bound = true;
        ctx.pb.usable
    }
}
unsafe fn bind_payload_cb(
    ctx: &mut CTwoPreaggCtx,
    try_fn: Option<unsafe fn(&mut CTwoPreaggCtx, *const CSiftF2GranOffer, *mut SiftErrBuf) -> bool>,
    o: *const CSiftF2GranOffer,
    stored: *mut CSiftPreaggStored,
    rec: *const SiftDerivedRecord,
    incompat: Option<&mut bool>,
    err: &mut SiftErrBuf,
) -> bool {
    if ctx.gran_no_months {
        return false;
    }
    let has_incompat = incompat.is_some();
    let mut local_incompat = false;
    unsafe {
        if !bind_payload(
            ctx,
            o,
            stored,
            rec,
            if has_incompat {
                Some(&mut local_incompat)
            } else {
                None
            },
            err,
        ) || err_failed(err)
        {
            if let Some(inc) = incompat {
                *inc = local_incompat;
            }
            return false;
        }
        let (offer, mut all_unusable) = (&*o, has_incompat);
        let has_dc = !ctx.derived_cubes.is_null();
        let mut cand_p = if has_dc {
            ctx.derived_cubes
        } else {
            &raw mut ctx.pb
        };
        while !cand_p.is_null() {
            let cand = &mut *cand_p;
            let allow_partial = ctx.allow_partial_month
                && !(!cand.derived.is_null() && dlp_lookup_stale(cand.derived));
            let cd = &(*cand.pp).cube[cand.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
            let ppass = sift_agg_preagg_preds_pass_or_partial(
                o,
                ctx.pcx,
                (*ctx.u).ps.pred,
                (*ctx.u).ps.npred,
                ctx.psets.cast(),
                cand.eb.pred_dim,
                SiftAggPreaggPredsPassOrPartialArgs {
                    cd,
                    pb: &mut cand.pbind,
                    allow_partial,
                    month_dim_out: ptr::null_mut(),
                    date_leaf_out: ptr::null_mut(),
                },
            );
            if ppass != TWO_PPASS_NONE
                && sift_agg_preagg_elem_cal_ok(
                    o,
                    ctx.pcx,
                    ctx.month_leaf,
                    &mut cand.pbind,
                    &mut cand.eb,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            {
                if cand.reads_lookup
                    && !derived_list_granule_current_rs(
                        &mut *ctx.list_bind,
                        ctx.pb.derived,
                        o,
                        rec,
                        err,
                    )
                {
                    if try_fn.is_some() {
                        ctx.gran_data_rejected = true;
                    }
                    return false;
                }
                if cand.nn_check_cube >= 0 {
                    let read_rel = two_preagg_read_rel(cand, offer);
                    let read_slot = stored_slot(rec, offer.g);
                    let mut gn = SiftPreaggGranNulls::default();
                    let got = sift_f2pg_two_gran_nulls_read(
                        read_rel,
                        cand.pp,
                        cand.nn_check_cube,
                        read_slot,
                        &mut gn,
                        err,
                    );
                    if err_failed(err)
                        || !got
                        || !gran_nulls_none_have_mask(
                            &gn,
                            (*cand.pp).hdr.flags,
                            cand.nn_check_dim_mask,
                        )
                    {
                        if try_fn.is_some() {
                            ctx.gran_data_rejected = true;
                        }
                        return false;
                    }
                }
                return match try_fn {
                    None => true,
                    Some(f) => f(ctx, o, err),
                };
            }
            let cdr = &*cd;
            let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
            let month_phys = if ctx.month_leaf >= 0 {
                offer_leaf(offer, ctx.month_leaf)
            } else {
                -1
            };
            let cal_un = (offer.gd.is_null() || ppass != TWO_PPASS_NONE)
                && cal_grain_unusable(
                    ctx.month_leaf,
                    month_phys,
                    cand.eb.month_key_dim,
                    !offer.gd.is_null(),
                    &cdr.dim_leaf[..nd],
                    &cdr.dim_kind[..nd],
                );
            let pred_un =
                sift_agg_preagg_preds_unusable_in_part_ex(SiftAggPreaggPredsUnusableInPartExArgs {
                    o,
                    pcx: ctx.pcx,
                    preds: (*ctx.u).ps.pred,
                    npred: (*ctx.u).ps.npred,
                    psets: ctx.psets.cast(),
                    pred_dim: cand.eb.pred_dim,
                    cd,
                    pb: &mut cand.pbind,
                    allow_partial,
                });
            all_unusable &= cal_un || pred_un;
            cand_p = if has_dc { cand.next } else { ptr::null_mut() };
        }
        if all_unusable && let Some(inc) = incompat {
            *inc = true;
        }
        false
    }
}
unsafe fn filter_month_day_spans_by_zone(
    o: *const CSiftF2GranOffer,
    preds: *const SiftColPred,
    lo_idx: i32,
    spans: &mut [MonthDaySubSpan; 3],
    nspans: usize,
) -> usize {
    unsafe {
        if (*o).gd.is_null()
            || !(*o).patch.is_null()
            || (*o).preds != preds
            || lo_idx < 0
            || lo_idx >= (*o).npreds
            || (*o).zones.is_null()
        {
            return nspans;
        }
        if !(*o).exceptions.is_null() && *(*o).exceptions.add(lo_idx as usize) {
            return nspans;
        }
        let zp = *(*o).zones.add(lo_idx as usize);
        if zp.is_null() || ((*zp).flags & 0x31) != 0 {
            return nspans;
        }
        let zmin = (*zp).min_bits as i64;
        let zmax = (*zp).max_bits as i64;
        let mut kept = 0usize;
        for i in 0..nspans {
            let sp = spans[i];
            if zmax >= i64::from(sp.lo) && zmin <= i64::from(sp.hi) {
                spans[kept] = sp;
                kept += 1;
            }
        }
        kept
    }
}
unsafe fn two_try_combine_month_day(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    try_fn: Option<unsafe fn(&mut CTwoPreaggCtx, *const CSiftF2GranOffer, *mut SiftErrBuf) -> bool>,
    err: &mut SiftErrBuf,
) -> bool {
    if try_fn.is_none() || ctx.range_dim >= 0 {
        return false;
    }
    unsafe {
        let mut st_buf = [ptr::null_mut::<c_void>(); 64];
        let n_st =
            sift_f2pg_two_list_copy(ctx.stored, false, st_buf.as_mut_ptr().cast::<c_void>(), 64);
        if n_st < 2 {
            return false;
        }
        let mut lo_idx = 0;
        let mut hi_idx = 0;
        let mut date_leaf = 0;
        let mut split = CSiftPreaggMonthDaySplit::default();
        if !sift_agg_preagg_find_date_span(
            (*ctx.u).ps.pred,
            (*ctx.u).ps.npred,
            (*o).schema,
            &mut lo_idx,
            &mut hi_idx,
            &mut date_leaf,
            &mut split,
        ) {
            return false;
        }
        let mut month_stored: *mut CSiftPreaggStored = ptr::null_mut();
        let mut day_stored: *mut CSiftPreaggStored = ptr::null_mut();
        for &sp in &st_buf[..n_st.min(64) as usize] {
            let st = sp.cast::<CSiftPreaggStored>();
            if (*st).rejected || (*st).plan_layout.ncubes <= 0 {
                continue;
            }
            let cd0 = &(*st).plan_layout.cube[0];
            if month_stored.is_null() && sift_agg_preagg_cube_is_month_for_leaf(cd0, date_leaf) {
                month_stored = st;
            } else if day_stored.is_null() && sift_agg_preagg_cube_is_day_for_leaf(cd0, date_leaf) {
                day_stored = st;
            }
        }
        if month_stored.is_null() || day_stored.is_null() {
            return false;
        }
        let month_rec = sift_f2pg_two_stored_elem_record(month_stored, o, err);
        let day_rec = if !err_failed(err) {
            sift_f2pg_two_stored_elem_record(day_stored, o, err)
        } else {
            ptr::null()
        };
        if err_failed(err) || month_rec.is_null() || day_rec.is_null() {
            return false;
        }
        let nb = split.nboundary.clamp(0, 2) as usize;
        let blo = [split.boundary[0].lo, split.boundary[1].lo];
        let bhi = [split.boundary[0].hi, split.boundary[1].hi];
        let (mut spans, raw_nspans) =
            build_month_day_spans(split.interior_lo, split.interior_hi, &blo[..nb], &bhi[..nb]);
        let preds = (*ctx.u).ps.pred as *mut SiftColPred;
        let nspans = filter_month_day_spans_by_zone(o, preds, lo_idx, &mut spans, raw_nspans);
        if nspans == 0 {
            return false;
        }
        let orig_lo = *preds.add(lo_idx as usize);
        let orig_hi = *preds.add(hi_idx as usize);
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        let lo_p = &raw mut tmp_lo;
        let hi_p = &raw mut tmp_hi;
        (*preds.add(lo_idx as usize)).op = SIFT_COL_CMP_GE;
        (*preds.add(lo_idx as usize)).vals = lo_p;
        (*preds.add(hi_idx as usize)).op = SIFT_COL_CMP_LE;
        (*preds.add(hi_idx as usize)).vals = hi_p;
        let mut ok = true;
        // Validate every overlapping span before folding any so a later failure cannot double-count.
        let start_pass = usize::from(nspans <= 1);
        for pass in start_pass..2 {
            if !ok {
                break;
            }
            let cb_fn = if pass == 0 {
                Some(two_preagg_validate_bound as _)
            } else {
                try_fn
            };
            for sp in &spans[..nspans] {
                let st = if sp.want_month {
                    month_stored
                } else {
                    day_stored
                };
                let rec = if sp.want_month { month_rec } else { day_rec };
                (*lo_p).v.i = i64::from(sp.lo);
                (*hi_p).v.i = i64::from(sp.hi);
                if !bind_payload_cb(ctx, cb_fn, o, st, rec, None, err) || err_failed(err) {
                    ok = false;
                    break;
                }
            }
        }
        *preds.add(lo_idx as usize) = orig_lo;
        *preds.add(hi_idx as usize) = orig_hi;
        ok
    }
}
unsafe fn try_stored_elem(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    try_fn: Option<unsafe fn(&mut CTwoPreaggCtx, *const CSiftF2GranOffer, *mut SiftErrBuf) -> bool>,
    err: *mut SiftErrBuf,
) -> bool {
    let cached_stored = ctx.pb.stored;
    let fast_tried = ctx.bound && ctx.pb.usable && !cached_stored.is_null();
    unsafe {
        if fast_tried {
            let rec = sift_f2pg_two_stored_elem_record(cached_stored, o, &mut *err);
            return_on_error!(err, false);
            if !rec.is_null()
                && bind_payload_cb(ctx, try_fn, o, cached_stored, rec, None, &mut *err)
            {
                return true;
            }
            return_on_error!(err, false);
        }
        let list = pg_list_ptrs(ctx.stored);
        for (idx, &sp) in list.iter().enumerate() {
            let stored = sp.cast::<CSiftPreaggStored>();
            let arm_rej = idx < 64 && ((ctx.stored_rejected_mask >> idx) & 1) != 0;
            if arm_rej || (fast_tried && stored == cached_stored) {
                continue;
            }
            let rec = sift_f2pg_two_stored_elem_record(stored, o, &mut *err);
            return_on_error!(err, false);
            if rec.is_null() {
                continue;
            }
            let mut incompat = false;
            if bind_payload_cb(ctx, try_fn, o, stored, rec, Some(&mut incompat), &mut *err) {
                return true;
            }
            return_on_error!(err, false);
            if incompat && idx < 64 {
                ctx.stored_rejected_mask |= 1u64 << idx;
            }
        }
        false
    }
}
pub(crate) unsafe fn two_preagg_bind_or_try_granule(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    try_fn: Option<unsafe fn(&mut CTwoPreaggCtx, *const CSiftF2GranOffer, *mut SiftErrBuf) -> bool>,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let offer = &*o;
        let desc = &*offer.desc.cast::<CSiftPartDesc>();
        let whole_part = offer.gd.is_null();
        let no_emb = desc.level > 0 || !sift_f2pg_two_rel_has_emb_preagg(offer.rel);
        ctx.gran_no_months = false;
        if !ctx.bound || ctx.part_gen != desc.part_gen {
            two_preagg_bind_part(ctx, o, err);
            return_on_error!(err, false);
        }
        if offer.phys.is_null() && two_try_combine_month_day(ctx, o, try_fn, &mut *err) {
            return true;
        }
        return_on_error!(err, false);
        if offer.phys.is_null() && try_stored_elem(ctx, o, try_fn, err) {
            return true;
        }
        return_on_error!(err, false);
        if whole_part {
            ctx.pb.usable = false;
            return false;
        }
        if no_emb && ctx.gran_no_months {
            return false;
        }
        let mut emb_incompat = false;
        let _ = bind_payload(
            ctx,
            o,
            ptr::null_mut(),
            ptr::null(),
            Some(&mut emb_incompat),
            err,
        );
        return_on_error!(err, false);
        if !offer.gd.is_null()
            && offer.phys.is_null()
            && !ctx.pb.usable
            && ctx.derived_cubes.is_null()
            && !two_preagg_has_viable_stored(ctx)
            && (emb_incompat || (ctx.pb.pp.is_null() && no_emb))
        {
            ctx.permanent_no_cube = true;
        }
        match try_fn {
            Some(f) => f(ctx, o, err),
            None => ctx.pb.usable || !ctx.derived_cubes.is_null(),
        }
    }
}
pub(crate) unsafe fn two_preagg_bind_granule(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    err: &mut SiftErrBuf,
) {
    let _ = unsafe { two_preagg_bind_or_try_granule(ctx, o, None, err) };
}
