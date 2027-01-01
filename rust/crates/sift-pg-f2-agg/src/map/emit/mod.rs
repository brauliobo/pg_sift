pub(crate) use crate::leaf::ops::{sift_pg_map_cell_count_get, sift_pg_map_eval_jexpr};
use crate::map::out_cols::set_batch_rows;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use sift_f2_agg::map_preagg::kmap::i64_zone_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggReadSpec;
pub(crate) mod budget;
pub(crate) mod part;
pub(crate) use crate::map::abi::cube_info;
use crate::map::abi::{CMapBind, CMapPreagg, SIFT_PREAGG_VQUAL_MAX_SPANS};
use crate::map::dim::exact_keys;
pub(crate) use crate::map::dim::sift_agg_map_apply_exact_spans;
use crate::preagg::elem_month::plan::sift_agg_preagg_date_span_to_dim;
use crate::preagg::soa::sift_agg_preagg_apply_pred_bound;
pub(crate) use crate::preagg::soa::sift_agg_preagg_tighten_bound;

use crate::leaf::ops::sift_pg_map_where_eq_str;
use crate::map::bind::payload::map_key_eq_dict_bound_for_dim;
pub use budget::*;
use core::ffi::c_int;
use core::ptr;
pub(crate) use part::*;
use sift_abi::col::SIFT_COL_CMP_IN;
use sift_f2_agg::map_preagg::contract_emit::{
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, elem_cube_per_cell_masked, elem_raw_budget,
};
use sift_f2_agg::map_preagg::emit_cost::{map_match_fraction, map_read_spec_agg_masks, map_time_fraction};
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_base::guard::opt_slice;
use sift_vec::VEC_WORDS;
const SIFT_PREAGG_FILTERED_CELL_SHARE: f64 = 0.28;
pub(crate) use crate::consts::SIFT_GVIS_PER_ROW;
use crate::consts::{MJ_SRC_ATTR, MJ_SRC_KDIM, MJ_SRC_LDIM, SAGG_SRC_DIM, SIFT_AGG_JOINED_DIM, SIFT_PSCOPE_NONE};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggGranCount {
    pub ncells: u32,
    pub min_block_cells: u16,
    pub prunable_dim_mask: u16,
}
use crate::map::cover::combine::zone_has_int_range;
pub(crate) unsafe fn sift_agg_map_dim_emit_prep(mr: &mut CMapPreagg<'_>, n: u32) -> Result<(), sift_host::SiftError> {
    let run = mr.run;
    let dc = &mut mr.dim_ctx;
    for i in 0..(dc.nattr.max(0) as usize) {
        run.out().set_rows(dc.attr[i].slot, n)?;
    }
    if dc.month_shifted {
        if dc.month_in_jexpr {
            unsafe { set_batch_rows(&mut dc.shift_vec, n)? };
        } else {
            run.out().set_rows(dc.month_date_slot, n)?;
        }
    }
    let mut mask = dc.ldim_pay_used;
    while mask != 0 {
        let p = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        unsafe { set_batch_rows(&mut dc.lvec[p], n)? };
    }
    let mut mask = dc.kdim_pay_used;
    while mask != 0 {
        let p = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        unsafe { set_batch_rows(&mut dc.kvec[p], n)? };
    }
    Ok(())
}
pub(crate) unsafe fn sift_agg_map_dim_build_keys(mr: &mut CMapPreagg<'_>, n: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let run = mr.run;
        let spec = run.spec();
        let nkeys = spec.keys.len();
        let keyvecs = sift_pg_base::guard::opt_slice_mut(mr.keyvec, nkeys);
        for (i, k) in run.keys().iter().enumerate() {
            let slot_vec = if mr.rpay[i] >= 0 {
                set_batch_rows(&mut mr.rvec[i], n)?;
                ptr::addr_of_mut!(mr.rvec[i])
            } else if mr.dim_ctx.month_shifted && mr.dim_ctx.month_in_jexpr && i as i32 == mr.month_key_idx {
                ptr::addr_of_mut!(mr.dim_ctx.shift_vec)
            } else if mr.dim_ctx.key_jexpr[i] >= 0 {
                ptr::addr_of_mut!(mr.dim_ctx.jexpr[mr.dim_ctx.key_jexpr[i] as usize].out_vec)
            } else if k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim == SIFT_AGG_JOINED_DIM
                && let Some(le) = mr.list_ext.as_ref()
            {
                let es = if k.slot >= 0 && k.slot < le.njexpr && !le.jexpr_elem_slot.is_null() {
                    c_int::from(opt_slice(le.jexpr_elem_slot, le.njexpr as usize)[k.slot as usize])
                } else {
                    -1
                };
                if es >= 0 { ptr::addr_of_mut!(mr.ev[es as usize]) } else { run.out().vec(run.key_slot(i as i32)) }
            } else if mr.dim_ctx.ldim >= 0 && k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == mr.dim_ctx.ldim {
                ptr::addr_of_mut!(mr.dim_ctx.lvec[k.slot as usize])
            } else if mr.dim_ctx.kdim >= 0 && k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == mr.dim_ctx.kdim {
                ptr::addr_of_mut!(mr.dim_ctx.kvec[k.slot as usize])
            } else {
                run.out().vec(run.key_slot(i as i32))
            };
            keyvecs[i] = slot_vec;
        }
    }
    Ok(())
}
pub unsafe fn sift_agg_map_dim_batch_reset(mr: &mut CMapPreagg<'_>) {
    unsafe {
        let run = mr.run;
        let dc = &mr.dim_ctx;
        for i in 0..(dc.nattr.max(0) as usize) {
            run.out().clear_valid(dc.attr[i].slot);
        }
        if dc.month_shifted {
            if dc.month_in_jexpr {
                sift_pg_base::guard::opt_slice_mut(dc.shift_valid, VEC_WORDS).fill(0);
            } else {
                run.out().clear_valid(dc.month_date_slot);
            }
        }
        let mut mask = dc.ldim_pay_used;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            sift_pg_base::guard::opt_slice_mut(dc.lvalid[p], VEC_WORDS).fill(0);
        }
        let mut mask = dc.kdim_pay_used;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            sift_pg_base::guard::opt_slice_mut(dc.kvalid[p], VEC_WORDS).fill(0);
        }
    }
}
pub(crate) unsafe fn map_dim_eval_jexpr_rs(
    mr: &mut CMapPreagg<'_>,
    bs: *const CSiftBatchSel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        {
            let run = mr.run;
            let dc = &mut mr.dim_ctx;
            for j in 0..(dc.njexpr.max(0) as usize) {
                let mj = &mut dc.jexpr[j];
                let mut ins: [*const CSiftVec; 256] = [ptr::null(); 256];
                for (c, islot) in ins.iter_mut().enumerate().take(mj.nin.clamp(0, 256) as usize) {
                    *islot = match mj.src_kind[c] {
                        MJ_SRC_ATTR => run.out().vec(mj.pay[c]),
                        MJ_SRC_LDIM => ptr::addr_of!(dc.lvec[mj.pay[c] as usize]),
                        MJ_SRC_KDIM => ptr::addr_of!(dc.kvec[mj.pay[c] as usize]),
                        _ => ptr::addr_of!(mr.ev[0]),
                    };
                }
                sift_pg_map_eval_jexpr(mj.pg, ins.as_ptr(), bs, ptr::addr_of_mut!(mj.out_vec).cast::<u8>())?;
                if !mj.is_jexpr {
                    run.out().replace_derived(mj.idx as usize, ptr::addr_of_mut!(mj.out_vec));
                }
            }
        }

        Ok(())
    }
}
fn apply_time_spans_impl(
    m: &mut CMapPreagg<'_>,
    cd: &CSiftPreaggCubeDesc,
    d: c_int,
    src_lo: &[i64],
    src_hi: &[i64],
    spec: &mut SiftPreaggReadSpec,
) {
    let ns = src_lo.len().min(src_hi.len());
    if d < 0 || ns == 0 || ns > SIFT_PREAGG_VQUAL_MAX_SPANS {
        return;
    }
    let kind = u32::from(cd.dim_kind[d as usize]);
    let mut all_lo = i64::MAX;
    let mut all_hi = i64::MIN;
    unsafe {
        for s in 0..ns {
            let (mut lo, mut hi) = (0i64, 0i64);
            if !sift_agg_preagg_date_span_to_dim(kind, src_lo[s], src_hi[s], &mut lo, &mut hi) {
                return;
            }
            m.span_lo[s] = lo;
            m.span_hi[s] = hi;
            all_lo = all_lo.min(lo);
            all_hi = all_hi.max(hi);
        }
        sift_agg_preagg_tighten_bound(spec, d, false, true, true, all_lo, true, all_hi);
        let db = &mut spec.dim_bound[d as usize];
        if ns > 1 && db.nspans == 0 {
            db.nspans = ns as u16;
            db.span_lo = m.span_lo.as_ptr();
            db.span_hi = m.span_hi.as_ptr();
        }
    }
}
pub(crate) unsafe fn map_time_frac_impl(
    mr: &mut CMapPreagg<'_>,
    pb: *const CMapBind,
    o: &GranuleOffer<'_>,
    use_gran_zone: bool,
) -> Result<(f64, bool), sift_host::SiftError> {
    unsafe {
        let pbr = pb.as_ref();
        let vq = pbr.map_or(ptr::null(), |b| b.eb.vq);
        let mut slo = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
        let mut shi = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
        let mut nspans = 0usize;
        if let Some(vqr) = vq.as_ref()
            && !vqr.always_true
            && vqr.nspans > 0
        {
            nspans = (vqr.nspans as usize).min(SIFT_PREAGG_VQUAL_MAX_SPANS);
            slo[..nspans].copy_from_slice(&vqr.lo[..nspans]);
            shi[..nspans].copy_from_slice(&vqr.hi[..nspans]);
        } else if mr.range_dim >= 0 {
            let rdim = mr.run.dim(mr.range_dim);
            if rdim.nperiods() == 0 {
                return Ok((1.0, false));
            }
            for r in 0..rdim.nperiods().min(SIFT_PREAGG_VQUAL_MAX_SPANS) {
                let Some(p) = rdim.period(r) else {
                    return Ok((1.0, false));
                };
                (slo[nspans], shi[nspans]) = (p.lo, p.hi);
                nspans += 1;
            }
        } else {
            return Ok((1.0, false));
        }
        let mut zone = None;
        if o.gd().is_some()
            && let Some(b) = pbr
            && !b.eb.vq_zones.is_null()
        {
            let vz = &*b.eb.vq_zones.add(o.g() as usize);
            if zone_has_int_range(vz) {
                zone = Some(*vz);
            }
        }
        if zone.is_none() && use_gran_zone && o.gd().is_some() && mr.range_leaf >= 0 {
            zone = mr.zones.zone(o, o.leaf(mr.range_leaf), o.g())?;
        }
        let z = zone.unwrap_or_default();
        Ok(map_time_fraction(
            &slo[..nspans],
            &shi[..nspans],
            zone.is_some(),
            z.min_bits as i64,
            z.max_bits as i64,
            z.nnull,
        ))
    }
}
pub(crate) unsafe fn map_match_frac_impl(
    mr: &mut CMapPreagg<'_>,
    pb: *const CMapBind,
    o: &GranuleOffer<'_>,
) -> Result<f64, sift_host::SiftError> {
    unsafe {
        let (tf, _) = map_time_frac_impl(mr, pb, o, true)?;
        let dc = &mr.dim_ctx;
        let zone = if dc.has_mem_filter && dc.mem_has_bounds && dc.mem_leaf >= 0 {
            mr.zones.zone(o, o.leaf(dc.mem_leaf), o.g())?
        } else {
            None
        };
        let z = zone.unwrap_or_default();
        let in_zone_keys = if zone.is_some() {
            exact_keys(&*mr.run.pipe(), dc).map(|keys| i64_zone_slice(keys, z.min_bits as i64, z.max_bits as i64).1)
        } else {
            None
        };
        Ok(map_match_fraction(
            tf,
            dc.has_mem_filter && dc.mem_has_bounds,
            dc.mem_min,
            dc.mem_max,
            u64::from(dc.mem_nkeys),
            zone.is_some(),
            z.min_bits as i64,
            z.max_bits as i64,
            in_zone_keys,
        ))
    }
}
pub(crate) unsafe fn map_build_read_spec_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    cdr: &CSiftPreaggCubeDesc,
    spec: *mut SiftPreaggReadSpec,
) -> Result<(), sift_host::SiftError> {
    {
        {
            if spec.is_null() {
                return Ok(());
            }
            unsafe {
                let sp = &mut *spec;
                *sp = FromZeros::new_zeroed();
                let u = mr.run;
                let nel = u.nel().max(0) as usize;
                for c in 0..nel {
                    if ((mr.dims >> c) & 1) != 0 && mr.pb.cdim[c] >= 0 {
                        sp.dim_mask |= 1u16 << (mr.pb.cdim[c] as u32);
                    }
                }
                let nf_dim = mr.pb.pbind.nf_dim;
                let fixed = [
                    mr.pb.key_dim,
                    mr.pb.nn_dim,
                    mr.pb.eb.vq_month_dim,
                    mr.pb.eb.range_month_dim,
                    mr.pb.eb.month_key_dim,
                    nf_dim,
                    if mr.pb.scope.mode != SIFT_PSCOPE_NONE { mr.pb.scope.scope_dim } else { -1 },
                ];
                for d in fixed {
                    if (0..16).contains(&d) {
                        sp.dim_mask |= 1u16 << (d as u32);
                    }
                }
                for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                    let d = mr.pb.db.req[i].dim;
                    if (0..16).contains(&d) {
                        sp.dim_mask |= 1u16 << (d as u32);
                    }
                }
                let npred = u.npred().max(0) as usize;
                for (k, &d) in opt_slice(mr.pb.eb.pred_dim, npred).iter().enumerate() {
                    if !(0..16).contains(&d) {
                        continue;
                    }
                    sp.dim_mask |= 1u16 << (d as u32);
                    if !or.rows_pass() {
                        let p = &*u.preds().as_ptr().add(k);
                        sift_agg_preagg_apply_pred_bound(cdr, mr.pb.dict.as_ptr(), d, p, sp);
                        if p.op == SIFT_COL_CMP_IN && cdr.dim_kind[d as usize] == SIFT_PDIM_INT64 {
                            let zone = mr.zones.zone(or, c_int::from(cdr.dim_leaf[d as usize]), or.g())?;
                            if k as i32 == mr.dim_ctx.mem_in_pred
                                && !mr.dim_ctx.mem_in_vals.is_null()
                                && mr.dim_ctx.mem_in_nvals > 0
                            {
                                let keys = opt_slice(mr.dim_ctx.mem_in_vals, mr.dim_ctx.mem_in_nvals as usize);
                                sift_agg_map_apply_exact_spans(sp, d, keys, zone.as_ref());
                            } else if d == 0
                                && let Some(z) = zone
                                && let Some((lo, hi)) = crate::map::dim::sift_agg_map_in_zone_bounds(p, &z)
                            {
                                sift_agg_preagg_tighten_bound(sp, d, false, true, true, lo, true, hi);
                            }
                        }
                    }
                }
                if let Some(vq) = mr.pb.eb.vq.as_ref() {
                    for k in 0..(vq.nexcl.clamp(0, 32) as usize) {
                        let d = mr.pb.eb.excl_dim[k];
                        if (0..16).contains(&d) {
                            sp.dim_mask |= 1u16 << (d as u32);
                        }
                    }
                    for k in 0..(vq.ndpred.clamp(0, 32) as usize) {
                        let d = mr.pb.eb.dpred_dim[k];
                        if (0..16).contains(&d) {
                            sp.dim_mask |= 1u16 << (d as u32);
                        }
                    }
                }
                if let Some(vq) = mr.pb.eb.vq.as_ref()
                    && !vq.always_true
                    && vq.nspans > 0
                    && mr.pb.eb.vq_month_dim >= 0
                {
                    let ns = (vq.nspans as usize).min(SIFT_PREAGG_VQUAL_MAX_SPANS);
                    apply_time_spans_impl(mr, cdr, mr.pb.eb.vq_month_dim, &vq.lo[..ns], &vq.hi[..ns], sp);
                } else if mr.range_dim >= 0 && mr.pb.eb.range_month_dim >= 0 {
                    let rdim = u.dim(mr.range_dim);
                    let spans: Option<(Vec<i64>, Vec<i64>)> = (rdim.nperiods() <= SIFT_PREAGG_VQUAL_MAX_SPANS)
                        .then(|| (0..rdim.nperiods()).map(|r| rdim.period(r).map(|p| (p.lo, p.hi))).collect())
                        .flatten();
                    if let Some((lo, hi)) = spans.filter(|(lo, _)| !lo.is_empty()) {
                        apply_time_spans_impl(mr, cdr, mr.pb.eb.range_month_dim, &lo, &hi, sp);
                    }
                }
                if mr.dim_ctx.ldim >= 0 && mr.dim_ctx.ldim_req >= 0 {
                    let ld = mr.pb.db.req[mr.dim_ctx.ldim_req as usize].dim;
                    if (0..16).contains(&ld) && cdr.dim_kind[ld as usize] == SIFT_PDIM_INT64 {
                        if let Some(keys) = exact_keys(&*u.pipe(), &mr.dim_ctx) {
                            let zone = mr.zones.zone(or, c_int::from(cdr.dim_leaf[ld as usize]), or.g())?;
                            sift_agg_map_apply_exact_spans(sp, ld, keys, zone.as_ref());
                        } else if mr.dim_ctx.ldim_has_bounds {
                            sift_agg_preagg_tighten_bound(
                                spec,
                                ld,
                                false,
                                true,
                                true,
                                mr.dim_ctx.ldim_min,
                                true,
                                mr.dim_ctx.ldim_max,
                            );
                        } else {
                            sift_agg_preagg_tighten_bound(spec, ld, false, true, true, 1, true, 0);
                        }
                    }
                }
                let kd = mr.pb.key_dim;
                if mr.pb.key_eq_exact && (0..16).contains(&kd) {
                    let (lo, hi) = if mr.pb.key_eq_code >= 0 {
                        let code = i64::from(mr.pb.key_eq_code);
                        (code, code)
                    } else {
                        (1, 0)
                    };
                    sift_agg_preagg_tighten_bound(spec, kd, true, true, true, lo, true, hi);
                } else if (0..16).contains(&kd) && cdr.dim_kind[kd as usize] == SIFT_PDIM_DICT32 && !mr.eev.is_null() {
                    let text = sift_pg_map_where_eq_str(mr.eev, 0)?;
                    let codes = text.and_then(|text| map_key_eq_dict_bound_for_dim(mr, &cdr.dim_kind, kd, text));
                    if let Some((lo, hi)) = codes {
                        sift_agg_preagg_tighten_bound(spec, kd, true, true, true, lo, true, hi);
                    }
                }
                let (dm, mm, dsm, nb, nf) = map_read_spec_agg_masks(
                    mr.pb.aggs.as_slice(),
                    mr.pb.bin_direct,
                    mr.pb.enum_direct,
                    cdr.bin_meas,
                    cdr.flags,
                    cdr.ndims,
                    mr.pb.nn_meas,
                    mr.pb.bcol,
                    mr.pb.is_per_fact,
                    mr.has_count_rows && mr.dim_ctx.kdim >= 0,
                    sp.dim_mask,
                );
                sp.dim_mask = dm;
                sp.meas_mask = mm;
                sp.dist_mask = dsm;
                sp.need_bins = nb;
                sp.need_fact = nf;
                if (sp.bound_mask & 1u16) != 0 && sp.dim_bound[0].nspans > 1 && !mr.pb.is_per_fact && mr.pb.key_dim >= 0
                {
                    sp.bound_mask |= 1u16 << (mr.pb.key_dim as u32);
                    sp.dim_bound[mr.pb.key_dim as usize].require_nonnull = true;
                }
                if !sift_pg_map_force_agg() && (mr.dim_ctx.has_mem_filter || sp.bound_mask != 0) {
                    let base_rows = or.nrows();
                    let mf = if mr.dim_ctx.has_mem_filter { map_match_frac_impl(mr, &mr.pb, or)? } else { 0.0 };
                    let row_elems = crate::map::contract::map_row_elems_rs(mr)?;
                    sp.max_stored_work = elem_raw_budget(base_rows, mf, row_elems);
                    sp.cell_work = elem_cube_per_cell_masked(
                        cdr.ndims as usize,
                        &cdr.dim_kind,
                        sp.dim_mask | sp.bound_mask,
                        sp.dist_mask != 0,
                    ) * if sp.bound_mask != 0 { SIFT_PREAGG_FILTERED_CELL_SHARE } else { 1.0 };
                }
            }
        }
    }
    Ok(())
}
pub(crate) use crate::leaf::ops::{sift_pg_map_force_agg, sift_pg_map_list_len, sift_pg_map_veto_has_cost_exceeds};
