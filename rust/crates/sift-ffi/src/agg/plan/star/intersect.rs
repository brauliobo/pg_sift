//! Live C-ABI exports for `src/agg/star/intersect.h`, replacing `src/agg/star/intersect.c` (604 LOC).

use crate::agg1_exec_ffi::par_wordsink::SAGG_SRC_ATTR;
use core::ffi::c_int;
use core::slice;

use crate::agg::plan::abi::star::{
    CSiftStarDim, CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSC_F64, SSC_STR,
    SSP_EXACT, SSP_NONE, star_anti, star_dense_row, star_hash_bytes64, star_keeps_fact, star_mix64,
    star_period,
};
use crate::agg::plan::star::push::{push_hash_col_with, sift_star_push};

const SIFT_INTERSECT_MAX_HT_CAP: u32 = 262_144;
const SIFT_INTERSECT_MAX_BYTES: u64 = 4 * 1024 * 1024;
const SIFT_INTERSECT_MAX_KEEP: u64 = 256 * 1024;

pub(crate) use crate::agg::plan::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM};

/// Compact per-dimension metadata extracted from `SiftAggXDim` by `plan_agg2_shells.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarXDimMeta {
    pub mode: u32,
    pub nkeys: c_int,
    pub kx: [c_int; SIFT_STAR_MAX_KEYS],
    pub fsrc: [u32; SIFT_STAR_MAX_KEYS],
    pub fatt: [c_int; SIFT_STAR_MAX_KEYS],
    pub fdim: [c_int; SIFT_STAR_MAX_KEYS],
    pub fslot: [c_int; SIFT_STAR_MAX_KEYS],
    pub ftype: [u32; SIFT_STAR_MAX_KEYS],
    pub ktype: [u32; SIFT_STAR_MAX_KEYS],
}

/// Output entry produced by `sift_rs_star_intersect_pushes`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarIntersectOut {
    pub dim_idx: c_int,
    pub key_idx: c_int,
    pub used: bool,
    pub push: CSiftStarPush,
}

#[derive(Copy, Clone)]
struct SubsetFilter {
    dim_idx: usize,
    map: [usize; SIFT_STAR_MAX_KEYS],
}

struct IntersectCtx<'a> {
    xdim: &'a [CSiftStarXDimMeta],
    dim: &'a [CSiftStarDim],
    pushes: [bool; SIFT_STAR_MAX_DIMS],
    eligible: [bool; SIFT_STAR_MAX_DIMS],
    budget: u64,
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
        }
        Self {
            xdim,
            dim,
            pushes,
            eligible,
            budget,
        }
    }

    fn keys_match(&self, da: usize, ka: usize, db: usize, kb: usize) -> bool {
        let xa = &self.xdim[da];
        let xb = &self.xdim[db];
        let a = &self.dim[da];
        let b = &self.dim[db];
        let ma = a.shape.date_to_ts_mask | a.shape.dim_date_to_ts_mask;
        let mb = b.shape.date_to_ts_mask | b.shape.dim_date_to_ts_mask;

        if xa.kx[ka] != 0 || xb.kx[kb] != 0 || xa.fsrc[ka] != xb.fsrc[kb] {
            return false;
        }
        match xa.fsrc[ka] {
            SAGG_SRC_ATTR => {
                if xa.fatt[ka] != xb.fatt[kb] {
                    return false;
                }
            }
            SAGG_SRC_ELEM => {
                if xa.fslot[ka] != xb.fslot[kb] {
                    return false;
                }
            }
            SAGG_SRC_DIM => {
                if xa.fdim[ka] != xb.fdim[kb] || xa.fslot[ka] != xb.fslot[kb] {
                    return false;
                }
            }
            _ => return false,
        }
        if a.shape.kcls[ka] != b.shape.kcls[kb] {
            return false;
        }
        if ((a.shape.null_safe >> ka) & 1) != 0 || ((b.shape.null_safe >> kb) & 1) != 0 {
            return false;
        }
        if ((ma >> ka) & 1) != ((mb >> kb) & 1) {
            return false;
        }
        if a.shape.kcls[ka] == SSC_STR
            && (xa.ftype[ka] != xb.ftype[kb] || xa.ktype[ka] != xb.ktype[kb])
        {
            return false;
        }
        true
    }

    fn map_subset(&self, da: usize, db: usize, map: &mut [usize; SIFT_STAR_MAX_KEYS]) -> bool {
        let na = self.dim[da].shape.nkeys as usize;
        let nb = self.dim[db].shape.nkeys as usize;
        for (kb, slot) in map.iter_mut().enumerate().take(nb) {
            let mut found = None;
            for ka in 0..na {
                if self.keys_match(da, ka, db, kb) {
                    found = Some(ka);
                    break;
                }
            }
            let Some(ka) = found else {
                return false;
            };
            *slot = ka;
        }
        true
    }

    fn same_key_set(&self, da: usize, db: usize) -> bool {
        let mut m1 = [0usize; SIFT_STAR_MAX_KEYS];
        let mut m2 = [0usize; SIFT_STAR_MAX_KEYS];
        self.map_subset(da, db, &mut m1) && self.map_subset(db, da, &mut m2)
    }

    fn map_overlap(
        &self,
        da: usize,
        db: usize,
        ka_out: &mut [usize; SIFT_STAR_MAX_KEYS],
        kb_out: &mut [usize; SIFT_STAR_MAX_KEYS],
    ) -> usize {
        let na = self.dim[da].shape.nkeys as usize;
        let nb = self.dim[db].shape.nkeys as usize;
        let mut nc = 0usize;
        for ka in 0..na {
            for kb in 0..nb {
                if self.keys_match(da, ka, db, kb) {
                    ka_out[nc] = ka;
                    kb_out[nc] = kb;
                    nc += 1;
                    break;
                }
            }
        }
        nc
    }

    fn find_dominated(&self) -> [bool; SIFT_STAR_MAX_DIMS] {
        let mut dominated = [false; SIFT_STAR_MAX_DIMS];
        let nd = self.xdim.len();
        for d in 0..nd {
            if !self.eligible[d] || dominated[d] || self.dim[d].shape.nkeys < 2 {
                continue;
            }
            for e in (d + 1)..nd {
                if !self.eligible[e]
                    || dominated[e]
                    || self.dim[e].shape.nkeys < 2
                    || !self.same_key_set(d, e)
                {
                    continue;
                }
                if self.dim[e].ndistinct < self.dim[d].ndistinct {
                    dominated[d] = true;
                    break;
                }
                dominated[e] = true;
            }
        }
        dominated
    }

    fn collect_subsets(&self, d: usize, subs: &mut [SubsetFilter; SIFT_STAR_MAX_DIMS]) -> usize {
        let mut nsubs = 0usize;
        for e in 0..self.xdim.len() {
            if e == d || !self.eligible[e] {
                continue;
            }
            let mut map = [0usize; SIFT_STAR_MAX_KEYS];
            if self.map_subset(d, e, &mut map) {
                subs[nsubs] = SubsetFilter { dim_idx: e, map };
                nsubs += 1;
            }
        }
        nsubs
    }
}

#[inline]
unsafe fn dim_key_val(d: &CSiftStarDim, k: usize, row: u32) -> u64 {
    if d.dense {
        d.dbase.wrapping_add(i64::from(row)) as u64
    } else {
        // SAFETY: `col[k]` covers `row < nrows`.
        unsafe { *d.col[k].add(row as usize) }
    }
}

unsafe fn tuple_hash(d: &CSiftStarDim, row: u32, cols: &[usize]) -> u64 {
    let mut h = 0u64;
    for &k in cols {
        let kh = if d.shape.kcls[k] == SSC_STR {
            // SAFETY: `col[k]`, `len[k]`, and `arena` are valid for `row`.
            let bytes = unsafe {
                let off = *d.col[k].add(row as usize) as usize;
                let len = *d.len[k].add(row as usize) as usize;
                if len == 0 {
                    &[]
                } else {
                    slice::from_raw_parts(d.arena.cast::<u8>().add(off), len)
                }
            };
            star_hash_bytes64(bytes)
        } else {
            // SAFETY: `d` is valid for `row`.
            star_mix64(unsafe { dim_key_val(d, k, row) })
        };
        h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
    }
    h
}

unsafe fn tuples_equal(
    a: &CSiftStarDim,
    ra: u32,
    ca: &[usize],
    b: &CSiftStarDim,
    rb: u32,
    cb: &[usize],
) -> bool {
    for (&ka, &kb) in ca.iter().zip(cb.iter()) {
        // SAFETY: `null[kb]` covers `rb` when `!b.dense`.
        if !b.dense && unsafe { *b.null[kb].add(rb as usize) != 0 } {
            return false;
        }
        if b.shape.kcls[kb] == SSC_STR {
            // SAFETY: `len` and `col` cover `ra` and `rb`.
            let la = unsafe { *a.len[ka].add(ra as usize) } as usize;
            // SAFETY: `len` covers `rb`.
            let lb = unsafe { *b.len[kb].add(rb as usize) } as usize;
            if la != lb {
                return false;
            }
            if la > 0 {
                // SAFETY: `arena` holds both strings.
                unsafe {
                    let sa = slice::from_raw_parts(
                        a.arena
                            .cast::<u8>()
                            .add(*a.col[ka].add(ra as usize) as usize),
                        la,
                    );
                    let sb = slice::from_raw_parts(
                        b.arena
                            .cast::<u8>()
                            .add(*b.col[kb].add(rb as usize) as usize),
                        la,
                    );
                    if sa != sb {
                        return false;
                    }
                }
            }
        } else {
            // SAFETY: `a` and `b` cover `ra` and `rb`.
            if unsafe { dim_key_val(a, ka, ra) != dim_key_val(b, kb, rb) } {
                return false;
            }
        }
    }
    true
}

unsafe fn probe_subset(
    a: &CSiftStarDim,
    ra: u32,
    b: &CSiftStarDim,
    map: &[usize; SIFT_STAR_MAX_KEYS],
) -> bool {
    if b.dense {
        // SAFETY: `a` covers `ra` and `b` is valid dense dim.
        let kv = unsafe { dim_key_val(a, map[0], ra) } as i64;
        // SAFETY: `b` is valid.
        return unsafe { star_dense_row(b, kv) } != 0;
    }
    let nb = b.shape.nkeys as usize;
    let bcols: [usize; SIFT_STAR_MAX_KEYS] = [0, 1, 2, 3, 4, 5, 6, 7];
    // SAFETY: `a` covers `ra`.
    let h = unsafe { tuple_hash(a, ra, &map[..nb]) };
    let mask = b.ht_cap - 1;
    let mut slot = (h as u32) & mask;
    loop {
        // SAFETY: `slot < b.ht_cap`.
        let head = unsafe { *b.head.add(slot as usize) };
        if head == 0 {
            return false;
        }
        // SAFETY: `head - 1 < b.nrows`.
        if unsafe { tuples_equal(a, ra, &map[..nb], b, head - 1, &bcols[..nb]) } {
            return true;
        }
        slot = (slot + 1) & mask;
    }
}

unsafe fn probe_all_subsets(
    ctx: &IntersectCtx<'_>,
    a: &CSiftStarDim,
    ra: u32,
    subs: &[SubsetFilter],
) -> bool {
    for sub in subs {
        // SAFETY: `sub.dim_idx < ctx.dim.len()`.
        if !unsafe { probe_subset(a, ra, &ctx.dim[sub.dim_idx], &sub.map) } {
            return false;
        }
    }
    true
}

unsafe fn build_overlap_ht(b: &CSiftStarDim, bcols: &[usize], budget: u64) -> Option<Vec<u32>> {
    let lim = (budget / 4).min(SIFT_INTERSECT_MAX_BYTES);
    if b.dense || b.ndistinct == 0 {
        return None;
    }
    let mut cap = 16u32;
    while u64::from(cap) < u64::from(b.ndistinct) * 2 && cap < SIFT_INTERSECT_MAX_HT_CAP {
        cap *= 2;
    }
    if u64::from(cap) < u64::from(b.ndistinct) * 2 || u64::from(cap) * 4 > lim {
        return None;
    }
    let mut ht = vec![0u32; cap as usize];
    let mask = cap - 1;
    for s in 0..(b.ht_cap as usize) {
        // SAFETY: `s < b.ht_cap`.
        let head = unsafe { *b.head.add(s) };
        if head == 0 {
            continue;
        }
        let rb = head - 1;
        // SAFETY: `rb < b.nrows`.
        let mut at = (unsafe { tuple_hash(b, rb, bcols) } as u32) & mask;
        while ht[at as usize] != 0 {
            // SAFETY: `ht[at] - 1` and `rb` are valid rows in `b`.
            if unsafe { tuples_equal(b, ht[at as usize] - 1, bcols, b, rb, bcols) } {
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

unsafe fn probe_overlap_ht(
    a: &CSiftStarDim,
    ra: u32,
    acols: &[usize],
    b: &CSiftStarDim,
    bcols: &[usize],
    ht: &[u32],
) -> bool {
    let mask = (ht.len() - 1) as u32;
    // SAFETY: `ra < a.nrows`.
    let mut at = (unsafe { tuple_hash(a, ra, acols) } as u32) & mask;
    while ht[at as usize] != 0 {
        // SAFETY: `ht[at] - 1 < b.nrows`.
        if unsafe { tuples_equal(a, ra, acols, b, ht[at as usize] - 1, bcols) } {
            return true;
        }
        at = (at + 1) & mask;
    }
    false
}

unsafe fn dim_has_subset_survivor(
    ctx: &IntersectCtx<'_>,
    a: &CSiftStarDim,
    subs: &[SubsetFilter],
) -> bool {
    for s in 0..(a.ht_cap as usize) {
        // SAFETY: `s < a.ht_cap`.
        let head = unsafe { *a.head.add(s) };
        if head != 0 {
            // SAFETY: `head - 1 < a.nrows`.
            if unsafe { probe_all_subsets(ctx, a, head - 1, subs) } {
                return true;
            }
        }
    }
    false
}

unsafe fn check_partial_overlap(
    ctx: &IntersectCtx<'_>,
    d: usize,
    e: usize,
    keep_opt: Option<&mut [u64]>,
    used_io: Option<&mut bool>,
) -> bool {
    let mut acols = [0usize; SIFT_STAR_MAX_KEYS];
    let mut bcols = [0usize; SIFT_STAR_MAX_KEYS];
    let nc = ctx.map_overlap(d, e, &mut acols, &mut bcols);
    if nc < 2
        || nc == ctx.dim[e].shape.nkeys as usize
        || (keep_opt.is_none() && nc == ctx.dim[d].shape.nkeys as usize)
    {
        return true;
    }
    let (small, big, scols, bicols) =
        if keep_opt.is_some() || ctx.dim[e].ndistinct <= ctx.dim[d].ndistinct {
            (&ctx.dim[e], &ctx.dim[d], &bcols[..nc], &acols[..nc])
        } else {
            (&ctx.dim[d], &ctx.dim[e], &acols[..nc], &bcols[..nc])
        };
    // SAFETY: `small` is valid hash-form dim.
    let Some(ht) = (unsafe { build_overlap_ht(small, scols, ctx.budget) }) else {
        return true;
    };
    if let Some(u) = used_io {
        *u = true;
    }
    let mut any = false;
    if let Some(keep) = keep_opt {
        for s in 0..big.ht_cap {
            let w = (s >> 6) as usize;
            let bit = 1u64 << (s & 63);
            if (keep[w] & bit) == 0 {
                continue;
            }
            // SAFETY: `s < big.ht_cap` and occupied since bit is set.
            let row = unsafe { *big.head.add(s as usize) } - 1;
            // SAFETY: `row < big.nrows`.
            if unsafe { probe_overlap_ht(big, row, bicols, small, scols, &ht) } {
                any = true;
            } else {
                keep[w] &= !bit;
            }
        }
    } else {
        for s in 0..(big.ht_cap as usize) {
            // SAFETY: `s < big.ht_cap`.
            let head = unsafe { *big.head.add(s) };
            if head != 0 {
                // SAFETY: `head - 1 < big.nrows`.
                if unsafe { probe_overlap_ht(big, head - 1, bicols, small, scols, &ht) } {
                    return true;
                }
            }
        }
    }
    any
}

unsafe fn build_keep_bits(
    ctx: &IntersectCtx<'_>,
    d: usize,
    subs: &[SubsetFilter],
) -> (Option<Vec<u64>>, bool, bool) {
    let a = &ctx.dim[d];
    if a.dense {
        return (None, true, !subs.is_empty());
    }
    let nwords = u64::from(a.ht_cap).div_ceil(64);
    let keep_lim = (ctx.budget / 16).min(SIFT_INTERSECT_MAX_KEEP);
    let mut used = !subs.is_empty();
    let mut any = false;

    if nwords * 8 <= keep_lim {
        let mut keep = vec![0u64; (nwords as usize).max(1)];
        for s in 0..a.ht_cap {
            // SAFETY: `s < a.ht_cap`.
            let head = unsafe { *a.head.add(s as usize) };
            if head == 0 {
                continue;
            }
            // SAFETY: `head - 1 < a.nrows`.
            let keep_row = subs.is_empty() || unsafe { probe_all_subsets(ctx, a, head - 1, subs) };
            if keep_row {
                keep[(s >> 6) as usize] |= 1u64 << (s & 63);
                any = true;
            }
        }
        if any {
            for e in 0..ctx.xdim.len() {
                if !any {
                    break;
                }
                if e == d || !ctx.eligible[e] || ctx.dim[e].dense {
                    continue;
                }
                // SAFETY: `d` and `e` are valid hash dims.
                any = unsafe { check_partial_overlap(ctx, d, e, Some(&mut keep), Some(&mut used)) };
            }
        }
        if !used {
            return (None, true, false);
        }
        (Some(keep), any, true)
    } else if !subs.is_empty() {
        // SAFETY: `a` is valid.
        let surv = unsafe { dim_has_subset_survivor(ctx, a, subs) };
        (None, surv, true)
    } else {
        (None, true, false)
    }
}

unsafe fn project_hash_col(
    ctx: &IntersectCtx<'_>,
    d: &CSiftStarDim,
    k: usize,
    keep: Option<&[u64]>,
    subs: &[SubsetFilter],
    is_empty: bool,
) -> CSiftStarPush {
    if is_empty {
        return CSiftStarPush {
            kind: SSP_EXACT,
            empty: true,
            ..CSiftStarPush::default()
        };
    }
    let sh = &d.shape;
    if (((sh.null_safe | sh.date_to_ts_mask | sh.dim_date_to_ts_mask) >> k) & 1) != 0
        || sh.kcls[k] == SSC_F64
    {
        return CSiftStarPush {
            kind: SSP_NONE,
            ..CSiftStarPush::default()
        };
    }
    // SAFETY: `d` is valid finalized hash-form dim.
    unsafe {
        push_hash_col_with(
            d,
            k,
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
}

/// Checks if two or more eligible strict dimensions have an empty key-tuple intersection.
///
/// # Safety
/// All slice pointers must be valid for `ndims` entries.
pub(crate) unsafe fn sift_rs_star_intersect_empty(
    ndims: c_int,
    xdim_ptr: *const CSiftStarXDimMeta,
    dim_ptr: *const CSiftStarDim,
    have_ptr: *const bool,
    pushes_ptr: *const bool,
    has_found_ptr: *const bool,
    budget: u64,
) -> bool {
    let nd = ndims.max(0) as usize;
    if nd < 2 {
        return false;
    }
    // SAFETY: caller guarantees `nd` valid elements in each array.
    let (ctx, dominated, mut subs) = unsafe {
        build_intersect_ctx(
            nd,
            xdim_ptr,
            dim_ptr,
            have_ptr,
            pushes_ptr,
            has_found_ptr,
            budget,
        )
    };
    let nelig = ctx.eligible[..nd].iter().filter(|&&b| b).count();
    if nelig < 2 {
        return false;
    }

    for d in 0..nd {
        if !ctx.eligible[d] || dominated[d] || ctx.dim[d].shape.nkeys < 2 || ctx.dim[d].dense {
            continue;
        }
        let nsubs = ctx.collect_subsets(d, &mut subs);
        // SAFETY: `ctx.dim[d]` is valid.
        if nsubs > 0 && !unsafe { dim_has_subset_survivor(&ctx, &ctx.dim[d], &subs[..nsubs]) } {
            return true;
        }
        for (e, &e_dom) in dominated.iter().enumerate().take(nd).skip(d + 1) {
            if !ctx.eligible[e] || e_dom || ctx.dim[e].dense {
                continue;
            }
            // SAFETY: `d` and `e` are valid.
            if !unsafe { check_partial_overlap(&ctx, d, e, None, None) } {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_intersect_ctx<'a>(
    nd: usize,
    xdim_ptr: *const CSiftStarXDimMeta,
    dim_ptr: *const CSiftStarDim,
    have_ptr: *const bool,
    pushes_ptr: *const bool,
    has_found_ptr: *const bool,
    budget: u64,
) -> (
    IntersectCtx<'a>,
    [bool; SIFT_STAR_MAX_DIMS],
    [SubsetFilter; SIFT_STAR_MAX_DIMS],
) {
    // SAFETY: caller guarantees `nd` valid elements in each array.
    let (xdim, dim, have, pushes, has_found) = unsafe {
        (
            slice::from_raw_parts(xdim_ptr, nd),
            slice::from_raw_parts(dim_ptr, nd),
            slice::from_raw_parts(have_ptr, nd),
            slice::from_raw_parts(pushes_ptr, nd),
            slice::from_raw_parts(has_found_ptr, nd),
        )
    };
    let ctx = IntersectCtx::new(xdim, dim, have, pushes, has_found, budget);
    let dominated = ctx.find_dominated();
    let subs = [SubsetFilter {
        dim_idx: 0,
        map: [0; SIFT_STAR_MAX_KEYS],
    }; SIFT_STAR_MAX_DIMS];
    (ctx, dominated, subs)
}

/// Computes raw intersected pushes for `src` across all non-dominated pushing dimensions.
///
/// # Safety
/// All input slices must hold `ndims` elements; `out` must hold at least `ndims * SIFT_STAR_MAX_KEYS`.
pub(crate) unsafe fn sift_rs_star_intersect_pushes(
    ndims: c_int,
    xdim_ptr: *const CSiftStarXDimMeta,
    dim_ptr: *const CSiftStarDim,
    have_ptr: *const bool,
    pushes_ptr: *const bool,
    has_found_ptr: *const bool,
    budget: u64,
    src: u32,
    fit: bool,
    out: *mut CSiftStarIntersectOut,
) -> c_int {
    let nd = ndims.max(0) as usize;
    if nd == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `nd` valid elements in each array.
    let (ctx, dominated, mut subs) = unsafe {
        build_intersect_ctx(
            nd,
            xdim_ptr,
            dim_ptr,
            have_ptr,
            pushes_ptr,
            has_found_ptr,
            budget,
        )
    };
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
            // SAFETY: `dm` is valid hash-form dim.
            unsafe { build_keep_bits(&ctx, d, &subs[..nsubs]) }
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
                // SAFETY: `dm` is valid.
                unsafe { sift_star_push(dm, k as c_int) }
            } else {
                // SAFETY: `dm` is valid hash-form dim.
                unsafe { project_hash_col(&ctx, dm, k, keep.as_deref(), &subs[..nsubs], !any) }
            };
            // SAFETY: `n < nd * SIFT_STAR_MAX_KEYS`.
            unsafe {
                *out.add(n) = CSiftStarIntersectOut {
                    dim_idx: d as c_int,
                    key_idx: k as c_int,
                    used,
                    push: raw,
                };
            }
            n += 1;
        }
    }
    n as c_int
}
