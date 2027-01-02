use super::keys::Keys;
use super::run::CSiftStarIntersectIn;
use crate::guard::opt_slice;
use crate::plan::abi::star::{
    CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSC_F64, SSP_EXACT, SSP_NONE, star_anti, star_keeps_fact,
    star_mix64, star_period,
};
pub use crate::plan::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM};
use crate::plan::star::push::{push_hash_col_with, star_push};
use core::ffi::c_int;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub use sift_planner::star_intersect::CSiftStarXDimMeta;
use sift_planner::star_intersect::{
    INTERSECT_MAX_KEEP as SIFT_INTERSECT_MAX_KEEP, StarDimSummary, StarIntersectPlan, SubsetFilter, overlap_ht_capacity,
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarIntersectOut {
    pub dim_idx: c_int,
    pub key_idx: c_int,
    pub used: bool,
    pub push: CSiftStarPush,
}
sift_pg_base::from_zeros!(CSiftStarIntersectOut);
struct IntersectCtx<'a> {
    xdim: &'a [CSiftStarXDimMeta],
    dim: &'a [CSiftStarDim],
    keys: [Keys<'a>; SIFT_STAR_MAX_DIMS],
    pushes: [bool; SIFT_STAR_MAX_DIMS],
    eligible: [bool; SIFT_STAR_MAX_DIMS],
    budget: u64,
    plan: StarIntersectPlan<'a>,
}
impl<'a> IntersectCtx<'a> {
    fn new(
        xdim: &'a [CSiftStarXDimMeta],
        dim: &'a [CSiftStarDim],
        have: &[bool],
        pushes_in: &[bool],
        has_found: &[bool],
        budget: u64,
    ) -> Self {
        let mut pushes = [false; SIFT_STAR_MAX_DIMS];
        let mut eligible = [false; SIFT_STAR_MAX_DIMS];
        let mut summaries = [StarDimSummary::default(); SIFT_STAR_MAX_DIMS];
        for d in 0..xdim.len() {
            let dm = &dim[d];
            pushes[d] = pushes_in[d];
            eligible[d] = pushes[d]
                && have[d]
                && !has_found[d]
                && dm.lazy.is_null()
                && !star_period(xdim[d].mode)
                && !star_keeps_fact(dm.shape.mode)
                && !star_anti(dm.shape.mode)
                && dm.shape.nkeys > 0
                && dm.ndistinct > 0;
            summaries[d] = StarDimSummary {
                nkeys: dm.shape.nkeys,
                ndistinct: dm.ndistinct,
                kcls: dm.shape.kcls,
                null_safe: dm.shape.null_safe,
                date_to_ts_mask: dm.shape.date_to_ts_mask,
                dim_date_to_ts_mask: dm.shape.dim_date_to_ts_mask,
                eligible: eligible[d],
            };
        }
        Self {
            xdim,
            dim,
            keys: [Keys::default(); SIFT_STAR_MAX_DIMS],
            pushes,
            eligible,
            budget,
            plan: StarIntersectPlan::new(xdim, summaries),
        }
    }
    fn map_overlap(
        &self,
        da: usize,
        db: usize,
        ka_out: &mut [usize; SIFT_STAR_MAX_KEYS],
        kb_out: &mut [usize; SIFT_STAR_MAX_KEYS],
    ) -> usize {
        self.plan.map_overlap(da, db, ka_out, kb_out)
    }
    fn find_dominated(&self) -> [bool; SIFT_STAR_MAX_DIMS] {
        self.plan.find_dominated()
    }
    fn collect_subsets(&self, d: usize, subs: &mut [SubsetFilter; SIFT_STAR_MAX_DIMS]) -> usize {
        self.plan.collect_subsets(d, subs)
    }
}
fn tuple_hash(d: &Keys<'_>, row: u32, cols: &[usize]) -> u64 {
    cols.iter().fold(0u64, |h, &k| star_mix64(h.wrapping_mul(31).wrapping_add(d.columns[k].key(row).hash())))
}
fn tuples_equal(a: &Keys<'_>, ra: u32, ca: &[usize], b: &Keys<'_>, rb: u32, cb: &[usize]) -> bool {
    ca.iter().zip(cb).all(|(&ka, &kb)| !b.columns[kb].is_null(rb) && a.columns[ka].key(ra) == b.columns[kb].key(rb))
}
fn probe_subset(a: &Keys<'_>, ra: u32, b: &Keys<'_>, map: &[usize; SIFT_STAR_MAX_KEYS]) -> bool {
    if b.dense {
        return b.contains_dense(a.columns[map[0]].value(ra));
    }
    let bcols: [usize; SIFT_STAR_MAX_KEYS] = [0, 1, 2, 3, 4, 5, 6, 7];
    probe_overlap_ht(a, ra, &map[..b.nkeys], b, &bcols[..b.nkeys], b.heads)
}
fn probe_all_subsets(ctx: &IntersectCtx<'_>, a: &Keys<'_>, ra: u32, subs: &[SubsetFilter]) -> bool {
    for sub in subs {
        if !probe_subset(a, ra, &ctx.keys[sub.dim_idx], &sub.map) {
            return false;
        }
    }
    true
}
fn build_overlap_ht(b: &Keys<'_>, bcols: &[usize], budget: u64) -> Option<Vec<u32>> {
    if b.dense {
        return None;
    }
    let cap = overlap_ht_capacity(b.ndistinct, budget)?;
    let mut ht = vec![0u32; cap as usize];
    let mask = cap - 1;
    for &head in b.heads {
        if head == 0 {
            continue;
        }
        let rb = head - 1;
        let mut at = (tuple_hash(b, rb, bcols) as u32) & mask;
        while ht[at as usize] != 0 {
            if tuples_equal(b, ht[at as usize] - 1, bcols, b, rb, bcols) {
                break;
            }
            at = (at + 1) & mask;
        }
        if ht[at as usize] == 0 {
            ht[at as usize] = rb + 1;
        }
    }
    Some(ht)
}
fn probe_overlap_ht(a: &Keys<'_>, ra: u32, acols: &[usize], b: &Keys<'_>, bcols: &[usize], ht: &[u32]) -> bool {
    let mask = (ht.len() - 1) as u32;
    let mut at = (tuple_hash(a, ra, acols) as u32) & mask;
    while ht[at as usize] != 0 {
        if tuples_equal(a, ra, acols, b, ht[at as usize] - 1, bcols) {
            return true;
        }
        at = (at + 1) & mask;
    }
    false
}
fn dim_has_subset_survivor(ctx: &IntersectCtx<'_>, a: &Keys<'_>, subs: &[SubsetFilter]) -> bool {
    for &head in a.heads {
        if head != 0 {
            if probe_all_subsets(ctx, a, head - 1, subs) {
                return true;
            }
        }
    }
    false
}
fn check_partial_overlap(
    ctx: &IntersectCtx<'_>,
    d: usize,
    e: usize,
    keep_opt: Option<&mut [u64]>,
    used_io: Option<&mut bool>,
) -> bool {
    let mut acols = [0usize; SIFT_STAR_MAX_KEYS];
    let mut bcols = [0usize; SIFT_STAR_MAX_KEYS];
    let nc = ctx.map_overlap(d, e, &mut acols, &mut bcols);
    if nc < 2 || nc == ctx.keys[e].nkeys || (keep_opt.is_none() && nc == ctx.keys[d].nkeys) {
        return true;
    }
    let (small, big, scols, bicols) = if keep_opt.is_some() || ctx.keys[e].ndistinct <= ctx.keys[d].ndistinct {
        (&ctx.keys[e], &ctx.keys[d], &bcols[..nc], &acols[..nc])
    } else {
        (&ctx.keys[d], &ctx.keys[e], &acols[..nc], &bcols[..nc])
    };
    let Some(ht) = build_overlap_ht(small, scols, ctx.budget) else {
        return true;
    };
    if let Some(u) = used_io {
        *u = true;
    }
    let mut any = false;
    if let Some(keep) = keep_opt {
        for (s, &head) in big.heads.iter().enumerate() {
            let w = s >> 6;
            let bit = 1u64 << (s & 63);
            if (keep[w] & bit) == 0 {
                continue;
            }
            let row = head - 1;
            if probe_overlap_ht(big, row, bicols, small, scols, &ht) {
                any = true;
            } else {
                keep[w] &= !bit;
            }
        }
    } else {
        for &head in big.heads {
            if head != 0 {
                if probe_overlap_ht(big, head - 1, bicols, small, scols, &ht) {
                    return true;
                }
            }
        }
    }
    any
}
fn build_keep_bits(ctx: &IntersectCtx<'_>, d: usize, subs: &[SubsetFilter]) -> (Option<Vec<u64>>, bool, bool) {
    let a = &ctx.keys[d];
    if a.dense {
        return (None, true, !subs.is_empty());
    }
    let nwords = (a.heads.len() as u64).div_ceil(64);
    let keep_lim = (ctx.budget / 16).min(SIFT_INTERSECT_MAX_KEEP);
    let mut used = !subs.is_empty();
    let mut any = false;
    if nwords * 8 <= keep_lim {
        let mut keep = vec![0u64; (nwords as usize).max(1)];
        for (s, &head) in a.heads.iter().enumerate() {
            if head == 0 {
                continue;
            }
            let keep_row = subs.is_empty() || probe_all_subsets(ctx, a, head - 1, subs);
            if keep_row {
                keep[s >> 6] |= 1u64 << (s & 63);
                any = true;
            }
        }
        if any {
            for e in 0..ctx.xdim.len() {
                if !any {
                    break;
                }
                if e == d || !ctx.eligible[e] || ctx.keys[e].dense {
                    continue;
                }
                any = check_partial_overlap(ctx, d, e, Some(&mut keep), Some(&mut used));
            }
        }
        if !used {
            return (None, true, false);
        }
        (Some(keep), any, true)
    } else if !subs.is_empty() {
        let surv = dim_has_subset_survivor(ctx, a, subs);
        (None, surv, true)
    } else {
        (None, true, false)
    }
}
fn project_hash_col(
    cx: McxtRef<'_>,
    ctx: &IntersectCtx<'_>,
    index: usize,
    k: usize,
    keep: Option<&[u64]>,
    subs: &[SubsetFilter],
    is_empty: bool,
) -> Result<CSiftStarPush, sift_host::SiftError> {
    if is_empty {
        return Ok(CSiftStarPush { kind: SSP_EXACT, empty: true, ..CSiftStarPush::default() });
    }
    let sh = &ctx.dim[index].shape;
    let d = &ctx.keys[index];
    if (((sh.null_safe | sh.date_to_ts_mask | sh.dim_date_to_ts_mask) >> k) & 1) != 0 || sh.kcls[k] == SSC_F64 {
        return Ok(CSiftStarPush { kind: SSP_NONE, ..CSiftStarPush::default() });
    }
    push_hash_col_with(
        cx,
        &d.columns[k],
        d.heads,
        sh.kcls[k] == crate::plan::consts::SSC_INT,
        sh.budget,
        |slot, row| {
            if let Some(bits) = keep {
                ((bits[(slot >> 6) as usize] >> (slot & 63)) & 1) != 0
            } else {
                probe_all_subsets(ctx, d, row, subs)
            }
        },
        true,
    )
}
/// # Safety
/// `input` holds one dimension, flag and lookup pointer for each dimension of `input.x`, each with live columns and keys.
pub(in crate::plan) unsafe fn with_intersect<T>(
    input: &CSiftStarIntersectIn,
    f: impl FnOnce(StarIntersect<'_>) -> T,
) -> T {
    unsafe {
        let x = &*input.x;
        let nd = (x.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
        let mut meta = [CSiftStarXDimMeta::default(); SIFT_STAR_MAX_DIMS];
        for (meta, xd) in meta.iter_mut().zip(&x.dim[..nd]) {
            let nk = (xd.nkeys as usize).min(SIFT_STAR_MAX_KEYS);
            (meta.mode, meta.nkeys) = (xd.mode, xd.nkeys);
            meta.kx[..nk].copy_from_slice(&xd.kx[..nk]);
            meta.fsrc[..nk].copy_from_slice(&xd.fsrc[..nk]);
            meta.fatt[..nk].copy_from_slice(&xd.fatt[..nk]);
            meta.fdim[..nk].copy_from_slice(&xd.fdim[..nk]);
            meta.fslot[..nk].copy_from_slice(&xd.fslot[..nk]);
            meta.ftype[..nk].copy_from_slice(&xd.ftype[..nk]);
            meta.ktype[..nk].copy_from_slice(&xd.ktype[..nk]);
        }
        let mut has_found = [false; SIFT_STAR_MAX_DIMS];
        for (has, found) in has_found.iter_mut().zip(opt_slice(input.found, nd)) {
            *has = !found.is_null();
        }
        f(StarIntersect {
            xdim: &meta[..nd],
            dim: opt_slice(input.dim, nd),
            have: opt_slice(input.have, nd),
            pushes: opt_slice(input.pushes, nd),
            has_found: &has_found[..nd],
            budget: input.budget,
        })
    }
}
/// The dimensions of a star join as the intersection reads them, one entry of every slice per dimension.
#[derive(Clone, Copy, Debug)]
pub(in crate::plan) struct StarIntersect<'a> {
    xdim: &'a [CSiftStarXDimMeta],
    dim: &'a [CSiftStarDim],
    have: &'a [bool],
    pushes: &'a [bool],
    has_found: &'a [bool],
    budget: u64,
}
pub(in crate::plan) fn sift_rs_star_intersect_empty(inp: StarIntersect<'_>) -> bool {
    let nd = inp.dim.len();
    if nd < 2 {
        return false;
    }
    let (ctx, dominated, mut subs) = build_intersect_ctx(inp);
    let nelig = ctx.eligible[..nd].iter().filter(|&&b| b).count();
    if nelig < 2 {
        return false;
    }
    for d in 0..nd {
        if !ctx.eligible[d] || dominated[d] || ctx.dim[d].shape.nkeys < 2 || ctx.dim[d].dense {
            continue;
        }
        let nsubs = ctx.collect_subsets(d, &mut subs);
        if nsubs > 0 && !dim_has_subset_survivor(&ctx, &ctx.keys[d], &subs[..nsubs]) {
            return true;
        }
        for (e, &e_dom) in dominated.iter().enumerate().take(nd).skip(d + 1) {
            if !ctx.eligible[e] || e_dom || ctx.dim[e].dense {
                continue;
            }
            if !check_partial_overlap(&ctx, d, e, None, None) {
                return true;
            }
        }
    }
    false
}
fn build_intersect_ctx(
    inp: StarIntersect<'_>,
) -> (IntersectCtx<'_>, [bool; SIFT_STAR_MAX_DIMS], [SubsetFilter; SIFT_STAR_MAX_DIMS]) {
    let mut ctx = IntersectCtx::new(inp.xdim, inp.dim, inp.have, inp.pushes, inp.has_found, inp.budget);
    for (i, d) in inp.dim.iter().enumerate() {
        if ctx.eligible[i] {
            ctx.keys[i] = unsafe { Keys::borrow(d) };
        }
    }
    let dominated = ctx.find_dominated();
    let subs = [SubsetFilter { dim_idx: 0, map: [0; SIFT_STAR_MAX_KEYS] }; SIFT_STAR_MAX_DIMS];
    (ctx, dominated, subs)
}
pub(in crate::plan) unsafe fn sift_rs_star_intersect_pushes(
    inp: StarIntersect<'_>,
    src: u32,
    fit: bool,
    out: &mut [CSiftStarIntersectOut],
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(0, |count| {
            let nd = inp.dim.len();
            if nd == 0 {
                return Ok(());
            }
            let (ctx, dominated, mut subs) = build_intersect_ctx(inp);
            let mut n = 0usize;
            for (d, &d_dom) in dominated.iter().enumerate().take(nd) {
                if !ctx.pushes[d] || d_dom {
                    continue;
                }
                let xd = &ctx.xdim[d];
                let dm = &ctx.dim[d];
                let mut nsubs = 0usize;
                let (keep, any, used) = if ctx.eligible[d] && dm.shape.nkeys >= 2 && !dm.dense {
                    nsubs = ctx.collect_subsets(d, &mut subs);
                    build_keep_bits(&ctx, d, &subs[..nsubs])
                } else {
                    (None, true, false)
                };
                for k in 0..(xd.nkeys as usize) {
                    if xd.fsrc[k] != src || xd.kx[k] != 0 {
                        continue;
                    }
                    let raw = if !used && fit {
                        CSiftStarPush::default()
                    } else if !used {
                        star_push(dm, k as i32)?
                    } else {
                        project_hash_col(
                            McxtRef::from_raw(core::ptr::null_mut()),
                            &ctx,
                            d,
                            k,
                            keep.as_deref(),
                            &subs[..nsubs],
                            !any,
                        )?
                    };
                    out[n] = CSiftStarIntersectOut { dim_idx: d as i32, key_idx: k as i32, used, push: raw };
                    n += 1;
                }
            }
            *count = n as i32;
            Ok(())
        })
    }
}
