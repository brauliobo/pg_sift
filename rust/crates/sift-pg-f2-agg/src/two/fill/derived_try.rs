use super::derived::*;
use super::derived_bind::bind_cubes;
use crate::common::{call_eb, sift_host_pg_mcxt_reset};
use crate::preagg::dist::{sift_agg_preagg_elem_cal_ok, sift_agg_preagg_pred_bind_alloc};
use crate::preagg::elem::{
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
    sift_f2pg_two_preagg_record_open, sift_f2pg_two_rel_has_emb_preagg,
    sift_f2pg_two_stored_elem_record, sift_part_open_desc, sift_preagg_bind_same_layout,
    sift_preagg_bind_save_layout, sift_preagg_part_open, sift_preagg_record_section,
};
use crate::two::fold::par::two_preagg_batch_flush_rs;
use crate::two::fold::try_gran_exec::two_preagg_validate_bound;
use crate::two::shared::cache::{
    two_preagg_bind_part, two_preagg_has_viable_stored, two_preagg_shared_flush_all,
    two_preagg_shared_open_part,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_LE};
use sift_f2_agg::two_preagg::derived_bind::{
    MonthDaySubSpan, build_month_day_spans, cal_grain_unusable, check_derived_schema_incompat,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::soa_pack::SiftPreaggGranNulls;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue};
use sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_release;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
unsafe fn bind_payload(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    stored: *mut CSiftPreaggStored,
    mut record: *const SiftDerivedRecord,
    mut schema_incompat: Option<&mut bool>,
) -> Result<bool, SiftError> {
    if let Some(si) = schema_incompat.as_deref_mut() {
        *si = false;
    }
    unsafe {
        let rec_r = record.as_ref();
        let der_gen = rec_r.map_or(0, |r| r.link.derived_gen);
        let dict_gen = if rec_r.is_some_and(|r| (r.link.flags & TWO_DERIVED_BASE_DICT_REF) == 0) {
            der_gen
        } else {
            0
        };
        let want_tag = sift_preagg_record_section(stored, record, o);
        let cur_gen = ctx.pb.record.as_ref().map_or(0, |r| r.link.derived_gen);
        if ctx.bound
            && cur_gen == der_gen
            && ctx.pb.stored == stored
            && (!ctx.derived_cubes.is_null()
                || ctx.pb.pp.as_ref().is_some_and(|p| p.sec_tag == want_tag))
        {
            if let Some(r) = rec_r {
                ctx.bound_record = *r;
            }
            return Ok(ctx.pb.usable);
        }
        if !ctx.shared.is_null() {
            two_preagg_shared_flush_all(ctx.shared.cast())?;
        } else {
            two_preagg_batch_flush_rs(ctx)?;
        }
        let _ = detach_derived_cubes(ctx, false);
        pg_try(|eb| sift_host_pg_mcxt_reset(ctx.payload_cx, eb))?;
        let offer = &*o;
        let rel = stored.as_ref().map_or(offer.rel, |s| s.index);
        let (part, mut derived, mut pp) = {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.payload_cx);
            if let Some(r) = rec_r {
                ctx.bound_record = *r;
                record = &raw const ctx.bound_record;
            }
            let (mut part, mut derived, mut pp) = (ptr::null(), ptr::null_mut(), ptr::null());
            if !ctx.shared.is_null()
                && !record.is_null()
                && two_preagg_shared_open_part(
                    ctx.shared.cast(),
                    rel,
                    o,
                    stored,
                    record,
                    &mut part,
                    &mut derived,
                    &mut pp,
                )?
            {
                if !derived.is_null()
                    && !derived_list_matches_lctx(
                        &mut *ctx.list_bind,
                        offer,
                        rel.cast(),
                        &*derived,
                    )?
                {
                    derived = ptr::null_mut();
                }
                if !derived.is_null() {
                    pp = dlp_preagg(derived);
                    ctx.derived_shared = true;
                } else if !record_covers_offer(stored, record, offer) {
                    pp = ptr::null();
                }
            } else {
                let opened = if let Some(r) = record.as_ref() {
                    sift_part_open_desc(rel, &raw const r.part, TWO_DERIVED_PART_ID)
                } else {
                    ptr::null_mut()
                };
                if let Some(p) = opened.as_mut() {
                    let rp = call_eb(|eb| {
                        sift_f2pg_two_mcxt_alloc(
                            ptr::null_mut(),
                            SIFT_PART_READ_PAGE_SZ,
                            0,
                            true,
                            eb,
                        )
                    })?;
                    p.read_page = rp.cast();
                    p.read_page_mask = 0;
                }
                part = if !opened.is_null() {
                    opened.cast::<c_void>()
                } else {
                    offer.part.cast()
                };
                derived = derived_list_bind_part_rs(
                    &mut *ctx.list_bind,
                    offer,
                    rel.cast(),
                    part.cast(),
                    stored,
                    record,
                )?;
                if !derived.is_null() {
                    pp = dlp_preagg(derived);
                } else if record.is_null() || record_covers_offer(stored, record, offer) {
                    pp = sift_f2pg_two_preagg_record_open(stored, rel, part.cast(), record, o)?;
                }
            }
            (part, derived, pp)
        };
        let mut dict = *offer;
        if dict_gen != 0
            && let Some(r) = record.as_ref()
        {
            dict.rel = rel;
            dict.part = part.cast();
            dict.desc = (&raw const r.part).cast();
        }
        let same_layout = ctx.bound
            && ctx.pb.stored == stored
            && ctx.dict_gen == dict_gen
            && ctx.layout_mapped == !derived.is_null()
            && derived
                .as_ref()
                .is_none_or(|d| ctx.layout_outputs == dlh_out_attnum(&d.hdr))
            && sift_preagg_bind_same_layout(&ctx.layout, pp);
        if same_layout {
            let ppr = &*pp;
            let mut cand = ctx.derived_cubes;
            while let Some(c) = cand.as_mut() {
                c.pp = pp;
                c.record = record;
                c.derived = derived;
                let cd = &ppr.cube[c.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
                sift_agg_preagg_rebind_list_dicts(cd, c.dict.as_mut_ptr(), derived.cast::<c_void>());
                cand = c.next;
            }
        } else {
            pg_try(|eb| sift_host_pg_mcxt_reset(ctx.pcx, eb))?;
            ctx.match_rows = ptr::null_mut();
            ctx.match_cap = 0;
            ctx.derived_cubes = ptr::null_mut();
            let _old2_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.pcx);
            ctx.pb = FromZeros::new_zeroed();
            ctx.pb.cov_miss = i32::MAX;
            ctx.pb.score = f64::MAX;
            ctx.pb.key_dim = -1;
            ctx.pb.nn_check_cube = -1;
            ctx.pb.stored = stored;
            ctx.pb.pbind.exc = ctx.exceptions;
            ctx.pb.pbind.nexc = ctx.nexceptions;
            let u_npred = (&*ctx.u).ps.npred;
            sift_agg_preagg_pred_bind_alloc(&mut ctx.pb.pbind, u_npred, true);
            let mut schema_ok = bind_cubes(ctx, o, &dict, pp, derived, stored, record)?;
            if record.is_null() && !derived.is_null() && ctx.derived_cubes.is_null() {
                pg_try(|eb| derived_list_release((&raw mut derived).cast(), eb))?;
                {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.payload_cx);
                    pp = sift_preagg_part_open(rel, part.cast()).cast::<CPreaggPart>();
                }
                schema_ok = bind_cubes(ctx, o, &dict, pp, ptr::null_mut(), ptr::null_mut(), ptr::null())?;
            }
            if let Some(si) = schema_incompat.as_deref_mut()
                && pp.as_ref().is_some_and(|p| p.hdr.ncubes > 0)
                && !ctx.pb.usable
                && ctx.derived_cubes.is_null()
                && !schema_ok
                && !offer.gd.is_null()
                && offer.phys.is_null()
            {
                let (u, ux) = (&*ctx.u, &*(&*ctx.u).x);
                let nel = u.nel.clamp(0, TWO_XELEM_COLS as i32) as usize;
                let (mut rl, mut pl) = ([0i32; TWO_XELEM_COLS], [0i32; TWO_XELEM_COLS]);
                for c in 0..nel {
                    rl[c] = ux.elem.col_leaf[c];
                    pl[c] = if rl[c] >= 0 { offer_leaf(offer, rl[c]) } else { -1 };
                }
                *si = check_derived_schema_incompat((&*ctx.plan).outer_dims, &rl[..nel], &pl[..nel]);
            }
            let keep_layout = ctx.pb.usable
                || !ctx.derived_cubes.is_null()
                || matches!(schema_incompat, Some(&mut true));
            if keep_layout {
                sift_preagg_bind_save_layout(&mut ctx.layout, pp);
            } else {
                ctx.layout.ncubes = 0;
            }
            ctx.dict_gen = dict_gen;
            ctx.layout_mapped = !derived.is_null();
            if let Some(d) = derived.as_ref() {
                ctx.layout_outputs = dlh_out_attnum(&d.hdr);
            }
        }
        if !ctx.derived_cubes.is_null() {
            ctx.pb = *ctx.derived_cubes;
        } else if !derived.is_null() {
            if !ctx.derived_shared {
                let _ = pg_try(|eb| derived_list_release((&raw mut derived).cast(), eb));
            }
            ctx.derived_shared = false;
            pp = ptr::null();
        }
        ctx.pb.pp = pp;
        ctx.pb.record = record;
        ctx.bound = true;
        Ok(ctx.pb.usable)
    }
}
type TryGranFn = unsafe fn(&mut CTwoPreaggCtx, *const CSiftF2GranOffer) -> Result<bool, SiftError>;
unsafe fn bind_payload_cb(
    ctx: &mut CTwoPreaggCtx,
    try_fn: Option<TryGranFn>,
    o: *const CSiftF2GranOffer,
    stored: *mut CSiftPreaggStored,
    rec: *const SiftDerivedRecord,
    incompat: Option<&mut bool>,
) -> Result<bool, SiftError> {
    if ctx.gran_no_months {
        return Ok(false);
    }
    let has_incompat = incompat.is_some();
    let mut local_incompat = false;
    unsafe {
        if !bind_payload(
            ctx,
            o,
            stored,
            rec,
            has_incompat.then_some(&mut local_incompat),
        )? {
            if let Some(inc) = incompat {
                *inc = local_incompat;
            }
            return Ok(false);
        }
        let (offer, mut all_unusable) = (&*o, has_incompat);
        let (u_pred, u_npred) = {
            let u = &*ctx.u;
            (u.ps.pred, u.ps.npred)
        };
        let has_dc = !ctx.derived_cubes.is_null();
        let mut cand_p = if has_dc {
            ctx.derived_cubes
        } else {
            &raw mut ctx.pb
        };
        while let Some(cand) = cand_p.as_mut() {
            let allow_partial = ctx.allow_partial_month
                && !(!cand.derived.is_null() && dlp_lookup_stale(cand.derived));
            let ppr = &*cand.pp;
            let cd = &ppr.cube[cand.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
            let ppass = sift_agg_preagg_preds_pass_or_partial(
                o,
                ctx.pcx,
                u_pred,
                u_npred,
                ctx.psets.cast(),
                cand.eb.pred_dim,
                cd,
                &mut cand.pbind,
                allow_partial,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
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
                    )?
                {
                    if try_fn.is_some() {
                        ctx.gran_data_rejected = true;
                    }
                    return Ok(false);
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
                    )?;
                    if !got
                        || !gran_nulls_none_have_mask(&gn, ppr.hdr.flags, cand.nn_check_dim_mask)
                    {
                        if try_fn.is_some() {
                            ctx.gran_data_rejected = true;
                        }
                        return Ok(false);
                    }
                }
                return match try_fn {
                    None => Ok(true),
                    Some(f) => f(ctx, o),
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
            let pred_un = sift_agg_preagg_preds_unusable_in_part_ex(
                o,
                ctx.pcx,
                u_pred,
                u_npred,
                ctx.psets.cast(),
                cand.eb.pred_dim,
                cd,
                &mut cand.pbind,
                allow_partial,
            )?;
            all_unusable &= cal_un || pred_un;
            cand_p = if has_dc { cand.next } else { ptr::null_mut() };
        }
        if all_unusable && let Some(inc) = incompat {
            *inc = true;
        }
        Ok(false)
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
        let offer = &*o;
        if offer.gd.is_null()
            || !offer.patch.is_null()
            || offer.preds != preds
            || lo_idx < 0
            || lo_idx >= offer.npreds
            || offer.zones.is_null()
        {
            return nspans;
        }
        let np = offer.npreds.max(0) as usize;
        if opt_slice(offer.exceptions, np)
            .get(lo_idx as usize)
            .copied()
            .unwrap_or(false)
        {
            return nspans;
        }
        let Some(&zp_p) = opt_slice(offer.zones, np).get(lo_idx as usize) else {
            return nspans;
        };
        let Some(zp) = zp_p.as_ref() else {
            return nspans;
        };
        if (zp.flags & 0x31) != 0 {
            return nspans;
        }
        let zmin = zp.min_bits as i64;
        let zmax = zp.max_bits as i64;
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
    try_fn: Option<TryGranFn>,
) -> Result<bool, SiftError> {
    if try_fn.is_none() || ctx.range_dim >= 0 {
        return Ok(false);
    }
    unsafe {
        let mut st_buf = [ptr::null_mut::<c_void>(); 64];
        let n_st =
            sift_f2pg_two_list_copy(ctx.stored, false, st_buf.as_mut_ptr().cast::<c_void>(), 64);
        if n_st < 2 {
            return Ok(false);
        }
        let (u_pred, u_npred) = {
            let u = &*ctx.u;
            (u.ps.pred, u.ps.npred)
        };
        let offer = &*o;
        let mut lo_idx = 0;
        let mut hi_idx = 0;
        let mut date_leaf = 0;
        let mut split = CSiftPreaggMonthDaySplit::default();
        if !sift_agg_preagg_find_date_span(
            u_pred,
            u_npred,
            offer.schema,
            &mut lo_idx,
            &mut hi_idx,
            &mut date_leaf,
            &mut split,
        ) {
            return Ok(false);
        }
        let mut month_stored: *mut CSiftPreaggStored = ptr::null_mut();
        let mut day_stored: *mut CSiftPreaggStored = ptr::null_mut();
        for &sp in &st_buf[..n_st.min(64) as usize] {
            let st = sp.cast::<CSiftPreaggStored>();
            let sr = &*st;
            if sr.rejected || sr.plan_layout.ncubes <= 0 {
                continue;
            }
            let cd0 = &sr.plan_layout.cube[0];
            if month_stored.is_null() && sift_agg_preagg_cube_is_month_for_leaf(cd0, date_leaf) {
                month_stored = st;
            } else if day_stored.is_null() && sift_agg_preagg_cube_is_day_for_leaf(cd0, date_leaf) {
                day_stored = st;
            }
        }
        if month_stored.is_null() || day_stored.is_null() {
            return Ok(false);
        }
        let month_rec = sift_f2pg_two_stored_elem_record(month_stored, o)?;
        let day_rec = sift_f2pg_two_stored_elem_record(day_stored, o)?;
        if month_rec.is_null() || day_rec.is_null() {
            return Ok(false);
        }
        let nb = split.nboundary.clamp(0, 2) as usize;
        let blo = [split.boundary[0].lo, split.boundary[1].lo];
        let bhi = [split.boundary[0].hi, split.boundary[1].hi];
        let (mut spans, raw_nspans) =
            build_month_day_spans(split.interior_lo, split.interior_hi, &blo[..nb], &bhi[..nb]);
        let preds = u_pred as *mut SiftColPred;
        let np = u_npred.max(0) as usize;
        let nspans = filter_month_day_spans_by_zone(o, preds, lo_idx, &mut spans, raw_nspans);
        if nspans == 0 {
            return Ok(false);
        }
        let mut tmp_lo: SiftColValue = FromZeros::new_zeroed();
        let mut tmp_hi: SiftColValue = FromZeros::new_zeroed();
        let lo_p = &raw mut tmp_lo;
        let hi_p = &raw mut tmp_hi;
        let (orig_lo, orig_hi) = {
            let psl = opt_slice_mut(preds, np);
            let (Some(lo_s), Some(hi_s)) = (
                psl.get(lo_idx as usize).copied(),
                psl.get(hi_idx as usize).copied(),
            ) else {
                return Ok(false);
            };
            if let Some(p) = psl.get_mut(lo_idx as usize) {
                p.op = SIFT_COL_CMP_GE;
                p.vals = lo_p;
            }
            if let Some(p) = psl.get_mut(hi_idx as usize) {
                p.op = SIFT_COL_CMP_LE;
                p.vals = hi_p;
            }
            (lo_s, hi_s)
        };
        let res = (|| -> Result<bool, SiftError> {
            // Validate every overlapping span before folding any so a later failure cannot double-count.
            let start_pass = usize::from(nspans <= 1);
            for pass in start_pass..2 {
                let cb_fn = if pass == 0 {
                    Some(two_preagg_validate_bound as TryGranFn)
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
                    (&mut *lo_p).v.i = i64::from(sp.lo);
                    (&mut *hi_p).v.i = i64::from(sp.hi);
                    if !bind_payload_cb(ctx, cb_fn, o, st, rec, None)? {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })();
        let psl = opt_slice_mut(preds, np);
        if let Some(p) = psl.get_mut(lo_idx as usize) {
            *p = orig_lo;
        }
        if let Some(p) = psl.get_mut(hi_idx as usize) {
            *p = orig_hi;
        }
        res
    }
}
unsafe fn try_stored_elem(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    try_fn: Option<TryGranFn>,
) -> Result<bool, SiftError> {
    let cached_stored = ctx.pb.stored;
    let fast_tried = ctx.bound && ctx.pb.usable && !cached_stored.is_null();
    unsafe {
        if fast_tried {
            let rec = sift_f2pg_two_stored_elem_record(cached_stored, o)?;
            if !rec.is_null() && bind_payload_cb(ctx, try_fn, o, cached_stored, rec, None)? {
                return Ok(true);
            }
        }
        for (idx, &sp) in pg_list_ptrs(ctx.stored).iter().enumerate() {
            let stored = sp.cast::<CSiftPreaggStored>();
            let arm_rej = idx < 64 && ((ctx.stored_rejected_mask >> idx) & 1) != 0;
            if arm_rej || (fast_tried && stored == cached_stored) {
                continue;
            }
            let rec = sift_f2pg_two_stored_elem_record(stored, o)?;
            if rec.is_null() {
                continue;
            }
            let mut incompat = false;
            if bind_payload_cb(ctx, try_fn, o, stored, rec, Some(&mut incompat))? {
                return Ok(true);
            }
            if incompat && idx < 64 {
                ctx.stored_rejected_mask |= 1u64 << idx;
            }
        }
        Ok(false)
    }
}
pub(crate) unsafe fn two_preagg_bind_or_try_granule(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    try_fn: Option<TryGranFn>,
) -> Result<bool, SiftError> {
    unsafe {
        let offer = &*o;
        let desc = &*offer.desc.cast::<CSiftPartDesc>();
        let whole_part = offer.gd.is_null();
        let no_emb = desc.level > 0 || !sift_f2pg_two_rel_has_emb_preagg(offer.rel);
        ctx.gran_no_months = false;
        if !ctx.bound || ctx.part_gen != desc.part_gen {
            two_preagg_bind_part(ctx, o)?;
        }
        if offer.phys.is_null() && two_try_combine_month_day(ctx, o, try_fn)? {
            return Ok(true);
        }
        if offer.phys.is_null() && try_stored_elem(ctx, o, try_fn)? {
            return Ok(true);
        }
        if whole_part {
            ctx.pb.usable = false;
            return Ok(false);
        }
        if no_emb && ctx.gran_no_months {
            return Ok(false);
        }
        let mut emb_incompat = false;
        let _ = bind_payload(
            ctx,
            o,
            ptr::null_mut(),
            ptr::null(),
            Some(&mut emb_incompat),
        )?;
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
            Some(f) => f(ctx, o),
            None => Ok(ctx.pb.usable || !ctx.derived_cubes.is_null()),
        }
    }
}
pub(crate) unsafe fn two_preagg_bind_granule(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> Result<(), SiftError> {
    let _ = unsafe { two_preagg_bind_or_try_granule(ctx, o, None)? };
    Ok(())
}
