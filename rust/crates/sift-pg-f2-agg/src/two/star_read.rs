pub(crate) use crate::leaf::ops::{sift_f2e_pg_two_star_in_values, sift_f2e_pg_two_star_read_view};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN,
    SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, calendar_date_timestamp,
    pag_date_month,
};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::soa::{sift_agg_preagg_apply_pred_bound, sift_agg_preagg_tighten_bound};
use crate::two::core::abi::{
    CTwoPreaggCtx, TWO_DIST_SRC_DIM, TWO_DIST_SRC_LIST, TWO_MAX_AGGS, TWO_MAX_KEYS,
    TWO_PDIM_DATE_DAY, TWO_STAR_MAX_DIMS, TWO_STAR_MAX_KEYS, TWO_XELEM_COLS,
};
use crate::two::shared::cache::TwoSharedScanState;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::col::SIFT_COL_CMP_IN;
use sift_f2_agg::two_preagg::comp_exec::STWO_AGG_BIN_COUNT;
use sift_pg_agg_plan::plan::star::push::sift_star_dim_range;
use sift_pg_base::c::sift_host_hash_bytes_ext;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
/// C-ABI mirror of `SiftPreaggDimBound` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggDimBound {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub require_nonnull: bool,
    pub require_null: bool,
    pub nspans: u16,
    pub span_lo: *const i64,
    pub span_hi: *const i64,
}
/// C-ABI mirror of `SiftPreaggReadSpec` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggReadSpec {
    pub dim_mask: u16,
    pub meas_mask: u16,
    pub dist_mask: u64,
    pub sketch_mask: u16,
    pub need_bins: bool,
    pub need_fact: bool,
    pub soa_only: bool,
    pub bound_mask: u16,
    pub dim_bound: [CSiftPreaggDimBound; SIFT_PREAGG_MAX_DIMS],
    pub max_stored_work: f64,
    pub cell_work: f64,
    pub budget_exceeded: *mut bool,
    pub slice_wlen: *mut u64,
    pub budget_work: *mut f64,
    pub budget_all_blocks: *mut bool,
}
sift_pg_base::from_zeros!(CSiftPreaggReadSpec);
#[derive(Copy, Clone, Debug)]
pub struct CTwoStarReadView {
    pub pred: *const SiftColPred,
    pub npred: c_int,
    pub pred_dim: *const c_int,
    pub dict: *const CSiftKeyDict,
}
#[derive(Default)]
pub(crate) struct StarReadScratch {
    range_lo: Vec<i64>,
    range_hi: Vec<i64>,
}
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ProjMasks {
    pub dim_mask: u16,
    pub meas_mask: u16,
    pub dist_mask: u64,
    pub sketch_mask: u16,
    pub need_bins: bool,
    pub need_fact: bool,
}
impl ProjMasks {
    #[inline]
    pub(crate) fn merge(&mut self, other: Self) {
        self.dim_mask |= other.dim_mask;
        self.meas_mask |= other.meas_mask;
        self.dist_mask |= other.dist_mask;
        self.sketch_mask |= other.sketch_mask;
        self.need_bins |= other.need_bins;
        self.need_fact |= other.need_fact;
    }
    #[inline]
    pub(crate) fn apply_to(self, spec: &mut CSiftPreaggReadSpec) {
        spec.dim_mask = self.dim_mask;
        spec.meas_mask = self.meas_mask;
        spec.dist_mask = self.dist_mask;
        spec.sketch_mask = self.sketch_mask;
        spec.need_bins = self.need_bins;
        spec.need_fact = self.need_fact;
    }
}
const _: () = {
    assert!(size_of::<CSiftPreaggDimBound>() == 48);
};
#[inline]
fn mark_dim(mask: &mut u16, d: c_int, ndims: usize) {
    if d >= 0 && (d as usize) < ndims {
        *mask |= 1u16 << (d as u32);
    }
}
pub(crate) unsafe fn compute_arm_proj_masks(
    ctx: &CTwoPreaggCtx,
    cd: &CSiftPreaggCubeDesc,
    rows_pass: bool,
) -> ProjMasks {
    unsafe {
        let ndims = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let nmeas = usize::from(cd.nmeasures).min(16);
        let mut m = ProjMasks::default();
        if !rows_pass && !ctx.u.is_null() {
            let npred = (*ctx.u).ps.npred.max(0) as usize;
            if !ctx.pb.eb.pred_dim.is_null() {
                for k in 0..npred {
                    mark_dim(&mut m.dim_mask, *ctx.pb.eb.pred_dim.add(k), ndims);
                }
            }
            if !ctx.pb.pbind.pred_nf_dim.is_null() {
                for k in 0..npred {
                    mark_dim(&mut m.dim_mask, *ctx.pb.pbind.pred_nf_dim.add(k), ndims);
                }
            }
        }
        mark_dim(&mut m.dim_mask, ctx.pb.key_dim, ndims);
        if ctx.mplan.partial {
            mark_dim(&mut m.dim_mask, ctx.mplan.month_dim, ndims);
        }
        if ctx.use_month_cells || ctx.range_dim >= 0 {
            mark_dim(&mut m.dim_mask, ctx.pb.eb.range_month_dim, ndims);
        }
        mark_dim(&mut m.dim_mask, ctx.pb.eb.month_key_dim, ndims);
        if !ctx.pb.eb.vq.is_null() {
            let vqr = &*ctx.pb.eb.vq;
            mark_dim(&mut m.dim_mask, ctx.pb.eb.vq_month_dim, ndims);
            let nexcl = vqr.nexcl.clamp(0, ctx.pb.eb.excl_dim.len() as c_int) as usize;
            for k in 0..nexcl {
                mark_dim(&mut m.dim_mask, ctx.pb.eb.excl_dim[k], ndims);
            }
            let ndpred = vqr.ndpred.clamp(0, ctx.pb.eb.dpred_dim.len() as c_int) as usize;
            for k in 0..ndpred {
                mark_dim(&mut m.dim_mask, ctx.pb.eb.dpred_dim[k], ndims);
            }
        }
        if !ctx.u.is_null() {
            let nel = (*ctx.u).nel.clamp(0, TWO_XELEM_COLS as c_int) as usize;
            for c in 0..nel {
                mark_dim(&mut m.dim_mask, ctx.pb.cdim[c], ndims);
            }
        }
        if !ctx.outer_spec.is_null() {
            let nkeys = (*ctx.outer_spec).nkeys.clamp(0, TWO_MAX_KEYS as c_int) as usize;
            for i in 0..nkeys {
                mark_dim(&mut m.dim_mask, ctx.pb.attr_dim[i], ndims);
            }
        }
        for i in 0..TWO_STAR_MAX_KEYS {
            mark_dim(&mut m.dim_mask, ctx.pb.spine_attr_dim[i], ndims);
        }
        let njattr = ctx.sp.njattr.clamp(0, (TWO_MAX_KEYS * 2) as c_int) as usize;
        for i in 0..njattr {
            mark_dim(&mut m.dim_mask, ctx.pb.jattr_dim[i], ndims);
        }
        for d in 0..TWO_STAR_MAX_DIMS {
            mark_dim(&mut m.dim_mask, ctx.pb.lookup[d].dim, ndims);
        }
        mark_dim(&mut m.dim_mask, ctx.pb.entity_key.dim, ndims);
        if ctx.pb.comp_cube >= 0 {
            for d in 0..ndims {
                if ctx.pb.comp_dim_map[d] >= 0 {
                    m.dim_mask |= 1u16 << (d as u32);
                }
            }
        }
        if !ctx.ext.is_null() && (*ctx.ext).pair_disjoint_ecol >= 0 && (*ctx.ext).pair_rollup_ok {
            m.dim_mask |= ((1u32 << ndims) - 1) as u16;
        }
        if ctx.pb.nn_meas >= 0 && (ctx.pb.nn_meas as usize) < nmeas {
            m.meas_mask |= 1u16 << (ctx.pb.nn_meas as u32);
        }
        if !ctx.plan.is_null() {
            let na = (*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize;
            for j in 0..na {
                let pm = ctx.pb.meas[j];
                if pm >= 0 && (pm as usize) < nmeas {
                    m.meas_mask |= 1u16 << (pm as u32);
                }
                let agg = &(*ctx.plan).agg[j];
                if (agg.src as u8) == STWO_AGG_BIN_COUNT || agg.has_bin {
                    m.need_bins = true;
                }
                let dm = ctx.pb.dist_mode[j];
                let d = ctx.pb.dist[j];
                if dm == TWO_DIST_SRC_DIM {
                    mark_dim(&mut m.dim_mask, d, ndims);
                } else if dm == TWO_DIST_SRC_LIST && d >= 0 {
                    if cd.bin_meas != 0 {
                        let bm = ctx.pb.bin_mask[j];
                        for b in 0..6usize {
                            if bm == 0 || ((bm >> b) & 1) != 0 {
                                let slot = (d as usize) * 6 + b;
                                if slot < 64 {
                                    m.dist_mask |= 1u64 << slot;
                                }
                            }
                        }
                    } else if (d as usize) < 64 {
                        m.dist_mask |= 1u64 << (d as u32);
                    }
                }
            }
        }
        m.need_fact = ctx.pb.is_list || ctx.pb.enum_used;
        m
    }
}
pub(crate) unsafe fn merge_shared_proj_masks(
    ctx: &CTwoPreaggCtx,
    target_pp: *const CPreaggPart,
    target_cube: c_int,
    cd: &CSiftPreaggCubeDesc,
    rows_pass: bool,
    masks: &mut ProjMasks,
) {
    if ctx.shared.is_null() || target_pp.is_null() || target_cube < 0 {
        return;
    }
    unsafe {
        let sh = &*ctx.shared.cast::<TwoSharedScanState>();
        let ctx_p = ptr::from_ref(ctx);
        for i in 0..sh.narms {
            if !sh.active[i] {
                continue;
            }
            let ci = &*sh.ctxs.add(i);
            if ptr::from_ref(ci) == ctx_p {
                continue;
            }
            if ci.pb.pp == target_pp && ci.pb.cube == target_cube {
                masks.merge(compute_arm_proj_masks(ci, cd, rows_pass));
            }
        }
    }
}
unsafe fn apply_range_dim_spans(
    ctx: &CTwoPreaggCtx,
    cd: &CSiftPreaggCubeDesc,
    spec: &mut CSiftPreaggReadSpec,
    scratch: &mut StarReadScratch,
) {
    if ctx.range_dim < 0 || ctx.pb.eb.range_month_dim < 0 || ctx.u.is_null() {
        return;
    }
    unsafe {
        if (*ctx.u).pipe.is_null() {
            return;
        }
        let rdim = (*(*ctx.u).pipe).dim[ctx.range_dim as usize];
        if rdim.is_null() {
            return;
        }
        let rd = ctx.pb.eb.range_month_dim;
        let rdu = rd as usize;
        if rdu >= usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS) {
            return;
        }
        let kind = cd.dim_kind[rdu];
        if kind != SIFT_PDIM_INT64 && kind != TWO_PDIM_DATE_DAY && kind != SIFT_PDIM_MONTH {
            return;
        }
        let nrng = crate::abi_readers::rdim_nrng(rdim);
        if nrng <= 0 {
            sift_agg_preagg_tighten_bound(spec, rd, false, true, true, 1, true, 0);
            return;
        }
        let mut spans: Vec<(i64, i64)> = Vec::with_capacity(nrng as usize);
        for r in 0..nrng {
            let (mut lo, mut hi) = (0i64, 0i64);
            if !sift_star_dim_range(rdim, r, &mut lo, &mut hi) {
                return;
            }
            let (klo, khi) = if kind == SIFT_PDIM_INT64 {
                (lo, hi)
            } else if kind == TWO_PDIM_DATE_DAY {
                let (Some(tlo), Some(thi)) =
                    (calendar_date_timestamp(lo), calendar_date_timestamp(hi))
                else {
                    return;
                };
                (tlo, thi)
            } else {
                if !(SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&lo)
                    || !(SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&hi)
                {
                    return;
                }
                (
                    i64::from(pag_date_month(lo as i32)),
                    i64::from(pag_date_month(hi as i32)),
                )
            };
            if klo <= khi {
                spans.push((klo, khi));
            }
        }
        if spans.is_empty() {
            sift_agg_preagg_tighten_bound(spec, rd, false, true, true, 1, true, 0);
            return;
        }
        spans.sort_unstable();
        let mut w = 0usize;
        for i in 1..spans.len() {
            if spans[i].0 <= spans[w].1.saturating_add(1) {
                spans[w].1 = spans[w].1.max(spans[i].1);
            } else {
                w += 1;
                spans[w] = spans[i];
            }
        }
        spans.truncate(w + 1);
        sift_agg_preagg_tighten_bound(
            spec,
            rd,
            false,
            true,
            true,
            spans[0].0,
            true,
            spans[spans.len() - 1].1,
        );
        let b = &mut spec.dim_bound[rdu];
        if spans.len() >= 2 && spans.len() <= usize::from(u16::MAX) && b.nspans == 0 {
            scratch.range_lo.clear();
            scratch.range_hi.clear();
            scratch.range_lo.reserve(spans.len());
            scratch.range_hi.reserve(spans.len());
            for &(lo, hi) in &spans {
                scratch.range_lo.push(lo);
                scratch.range_hi.push(hi);
            }
            b.nspans = spans.len() as u16;
            b.span_lo = scratch.range_lo.as_ptr();
            b.span_hi = scratch.range_hi.as_ptr();
        }
    }
}
pub(crate) fn spec_key(cd: &CSiftPreaggCubeDesc, spec: &CSiftPreaggReadSpec) -> u64 {
    unsafe {
        let proj: [u64; 7] = [
            u64::from(spec.dim_mask),
            u64::from(spec.meas_mask),
            spec.dist_mask,
            u64::from(spec.sketch_mask),
            u64::from(spec.need_bins),
            u64::from(spec.need_fact),
            u64::from(spec.bound_mask),
        ];
        let mut h = sift_host_hash_bytes_ext(proj.as_ptr().cast::<u8>(), size_of::<[u64; 7]>(), 0);
        for d in 0..usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS) {
            if (spec.bound_mask & (1u16 << d)) == 0 {
                continue;
            }
            let b = &spec.dim_bound[d];
            let head: [i64; 7] = [
                i64::from(b.has_lo),
                b.lo,
                i64::from(b.has_hi),
                b.hi,
                i64::from(b.require_nonnull),
                i64::from(b.require_null),
                i64::from(b.nspans),
            ];
            h = sift_host_hash_bytes_ext(head.as_ptr().cast::<u8>(), size_of::<[i64; 7]>(), h);
            if b.nspans > 0 && !b.span_lo.is_null() {
                let nbytes = usize::from(b.nspans) * size_of::<i64>();
                h = sift_host_hash_bytes_ext(b.span_lo.cast::<u8>(), nbytes, h);
                if !b.span_hi.is_null() && b.span_hi != b.span_lo {
                    h = sift_host_hash_bytes_ext(b.span_hi.cast::<u8>(), nbytes, h);
                }
            }
        }
        h | 1
    }
}
pub(crate) unsafe fn two_preagg_star_read_spec(
    ctx: *mut c_void,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    spec: *mut CSiftPreaggReadSpec,
    scratch: &mut StarReadScratch,
    key: &mut u64,
) -> *const CSiftPreaggReadSpec {
    unsafe {
        *key = 0;
        if ctx.is_null() || o.is_null() || cd.is_null() || spec.is_null() {
            return ptr::null();
        }
        let ctxr = &*ctx.cast::<CTwoPreaggCtx>();
        let rows_pass = (*o).rows_pass;
        sift_pg_base::guard::opt_slice_mut(spec.cast::<u8>(), size_of::<CSiftPreaggReadSpec>())
            .fill(0);
        let (cdr, spr) = (&*cd, &mut *spec);
        if !rows_pass {
            let mut sv = CTwoStarReadView {
                pred: ptr::null(),
                npred: 0,
                pred_dim: ptr::null(),
                dict: ptr::null(),
            };
            sift_f2e_pg_two_star_read_view(ctx, &mut sv);
            if sv.npred > 0 && !sv.pred.is_null() && !sv.pred_dim.is_null() {
                let preds = sift_pg_base::guard::opt_slice(sv.pred, sv.npred as usize);
                for (k, p) in preds.iter().enumerate() {
                    let d = *sv.pred_dim.add(k);
                    if d < 0 {
                        continue;
                    }
                    sift_agg_preagg_apply_pred_bound(cd, sv.dict, d, p, spec);
                    let du = d as usize;
                    let b = &mut spr.dim_bound[du];
                    if p.op == SIFT_COL_CMP_IN
                        && cdr.dim_kind[du] == SIFT_PDIM_INT64
                        && b.nspans == 0
                        && p.nvals > 1
                        && p.nvals <= c_int::from(u16::MAX)
                    {
                        let mut nsp = 0u16;
                        let vals = sift_f2e_pg_two_star_in_values(
                            ctx,
                            k as i32,
                            p.vals,
                            p.nvals,
                            &mut nsp,
                            SiftErrBuf::uninit_header().as_mut_ptr(),
                        );
                        if !vals.is_null() {
                            b.nspans = nsp;
                            b.span_lo = vals;
                            b.span_hi = vals;
                        }
                    }
                }
            }
        }
        apply_range_dim_spans(ctxr, cdr, spr, scratch);
        let mut masks = compute_arm_proj_masks(ctxr, cdr, rows_pass);
        masks.dim_mask |= spr.bound_mask;
        merge_shared_proj_masks(ctxr, ctxr.pb.pp, ctxr.pb.cube, cdr, rows_pass, &mut masks);
        masks.apply_to(spr);
        *key = spec_key(cdr, spr);
        spec
    }
}
