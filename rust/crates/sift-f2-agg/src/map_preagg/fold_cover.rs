//! Safe Rust algorithms for `map_preagg.c`, `map_preagg_dim.c`, `map_preagg_bound.c`, and `map_preagg_cover.c`
//! (`#![forbid(unsafe_code)]`).

/// 16-entry ring cache for `cached_map_preagg_spec` (`map_preagg_bind.c`).
#[derive(Clone, Debug)]
pub struct MapSpecRingEntry<L: Clone> {
    pub oid: u32,
    pub base_oid: u32,
    pub inval: u64,
    pub cid: u32,
    pub ok: bool,
    pub group_leaf: i32,
    pub gran: u32,
    pub layout: L,
}

#[derive(Clone, Debug)]
pub struct MapSpecRingCache<L: Clone> {
    entries: Vec<MapSpecRingEntry<L>>,
    next_slot: usize,
    cap: usize,
}

impl<L: Clone> MapSpecRingCache<L> {
    pub fn new(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
            next_slot: 0,
            cap: cap.max(1),
        }
    }

    pub fn lookup(
        &self,
        oid: u32,
        base_oid: u32,
        inval: u64,
        cid: u32,
    ) -> Option<&MapSpecRingEntry<L>> {
        self.entries
            .iter()
            .find(|e| e.oid == oid && e.base_oid == base_oid && e.inval == inval && e.cid == cid)
    }

    pub fn insert(&mut self, entry: MapSpecRingEntry<L>) {
        if let Some(slot) = self
            .entries
            .iter_mut()
            .find(|e| e.oid == entry.oid && e.base_oid == entry.base_oid)
        {
            *slot = entry;
            return;
        }
        if self.entries.len() < self.cap {
            self.entries.push(entry);
        } else {
            self.entries[self.next_slot] = entry;
            self.next_slot = (self.next_slot + 1) % self.cap;
        }
    }
}

/// Exact SplitMix64 mixer matching `sift_star_mix64`.
#[inline]
pub const fn star_mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Probes a hash-based `SiftStarDim` for an `i64` key (`map_preagg_dim.c:ldim_lookup`).
#[inline]
pub fn ldim_hash_probe(
    nkeys: usize,
    ht_cap: usize,
    head: &[u32],
    key: i64,
    mut row_matches_key: impl FnMut(u32, usize, i64) -> bool,
) -> u32 {
    if ht_cap == 0 || !ht_cap.is_power_of_two() || head.len() < ht_cap {
        return 0;
    }
    let kh = star_mix64(key as u64);
    let mut h = 0u64;
    for _ in 0..nkeys {
        h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
    }
    let mask = ht_cap - 1;
    let mut slot = (h as usize) & mask;
    loop {
        let row = head[slot];
        if row == 0 || (0..nkeys).all(|k| row_matches_key(row - 1, k, key)) {
            return row;
        }
        slot = (slot + 1) & mask;
    }
}

/// Inserts or deduplicates a required leaf in `MapDimCtx.req[]` (`add_req_leaf_ex`).
pub fn dim_add_req_leaf(
    raw_leaves: &mut [i32],
    is_strs: &mut [bool],
    month_invs: &mut [bool],
    nreq: &mut usize,
    raw_leaf: i32,
    is_str: bool,
    month_inv: bool,
) -> i32 {
    let cur = *nreq;
    for i in 0..cur
        .min(raw_leaves.len())
        .min(is_strs.len())
        .min(month_invs.len())
    {
        if raw_leaves[i] == raw_leaf && is_strs[i] == is_str {
            if !month_inv {
                month_invs[i] = false;
            }
            return i as i32;
        }
    }
    let cap = raw_leaves.len().min(is_strs.len()).min(month_invs.len());
    if cur >= cap {
        return -1;
    }
    raw_leaves[cur] = raw_leaf;
    is_strs[cur] = is_str;
    month_invs[cur] = month_inv;
    *nreq = cur + 1;
    cur as i32
}

/// Selects the most selective integer `IN` predicate for map membership pricing (`sift_agg_map_dim_init`).
#[derive(Copy, Clone, Debug, Default)]
pub struct BestInPred {
    pub pred_idx: i32,
    pub leaf: i32,
    pub min_val: i64,
    pub max_val: i64,
    pub nkeys: u32,
}

pub fn select_best_int_in_pred(
    eligible: &[bool],
    leaves: &[i32],
    nvals: &[i32],
    mins: &[i64],
    maxs: &[i64],
) -> Option<BestInPred> {
    let n = eligible
        .len()
        .min(leaves.len())
        .min(nvals.len())
        .min(mins.len())
        .min(maxs.len());
    let mut best: Option<(f64, BestInPred)> = None;
    for k in 0..n {
        if !eligible[k] || nvals[k] < 2 {
            continue;
        }
        let lo = mins[k];
        let hi = maxs[k];
        if hi <= lo {
            continue;
        }
        let span_minus_one = hi.wrapping_sub(lo) as u64;
        if span_minus_one < nvals[k] as u64 {
            continue;
        }
        let frac = f64::from(nvals[k]) / ((hi as f64 - lo as f64) + 1.0);
        let better = match best {
            None => true,
            Some((bf, _)) => frac < bf,
        };
        if better {
            best = Some((
                frac,
                BestInPred {
                    pred_idx: k as i32,
                    leaf: leaves[k],
                    min_val: lo,
                    max_val: hi,
                    nkeys: nvals[k] as u32,
                },
            ));
        }
    }
    best.map(|(_, b)| b)
}

/// Classifies date-zone overlap against an interior+boundary month/day split
/// (`map_preagg_cover.c:sift_agg_map_bind_granule`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MapDateSpanDecision {
    pub skip_month: bool,
    pub prefer_month: bool,
    pub try_combine: bool,
}

#[derive(Debug)]
pub struct ClassifyMapDateZoneArgs<'a0, 'a1> {
    pub unaligned_date_span: bool,
    pub date_preds_zall: bool,
    pub has_date_zone: bool,
    pub z_nnull: u32,
    pub gmin: i64,
    pub gmax: i64,
    pub interior_lo: i32,
    pub interior_hi: i32,
    pub boundary_lo: &'a0 [i32],
    pub boundary_hi: &'a1 [i32],
}
pub fn classify_map_date_zone(
    ClassifyMapDateZoneArgs {
        unaligned_date_span,
        mut date_preds_zall,
        has_date_zone,
        z_nnull,
        gmin,
        gmax,
        interior_lo,
        interior_hi,
        boundary_lo,
        boundary_hi,
    }: ClassifyMapDateZoneArgs<'_, '_>,
) -> MapDateSpanDecision {
    let mut skip_month = unaligned_date_span;
    let mut prefer_month = false;
    let mut try_combine = unaligned_date_span;

    let nb = boundary_lo.len().min(boundary_hi.len());
    if !date_preds_zall && has_date_zone && z_nnull == 0 {
        let mut win_lo = interior_lo;
        let mut win_hi = interior_hi;
        for i in 0..nb {
            if boundary_lo[i] < win_lo {
                win_lo = boundary_lo[i];
            }
            if boundary_hi[i] > win_hi {
                win_hi = boundary_hi[i];
            }
        }
        date_preds_zall = gmin >= i64::from(win_lo) && gmax <= i64::from(win_hi);
    }

    if date_preds_zall {
        skip_month = false;
        prefer_month = true;
        try_combine = false;
    } else if has_date_zone {
        let ov_interior = gmax >= i64::from(interior_lo) && gmin <= i64::from(interior_hi);
        let mut ov_boundary = false;
        for i in 0..nb {
            if gmax >= i64::from(boundary_lo[i]) && gmin <= i64::from(boundary_hi[i]) {
                ov_boundary = true;
                break;
            }
        }
        skip_month = ov_boundary;
        prefer_month = ov_interior && !ov_boundary;
        try_combine = ov_interior && ov_boundary;
    }

    MapDateSpanDecision {
        skip_month,
        prefer_month,
        try_combine,
    }
}

#[derive(Debug)]
pub struct MapGroupDistAggsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub start: usize,
    pub dist_mode: &'a0 [u8],
    pub dist_idx: &'a1 [i32],
    pub dist_str: &'a2 [bool],
    pub dist_nn_meas: &'a3 [i32],
    pub vtypes: &'a4 [u32],
    pub seen: &'a5 mut [bool],
    pub out_aggs: &'a6 mut [i32],
}
/// Groups matching `COUNT(DISTINCT)` aggregates for `sift_agg_map_fold_dist_cells`.
pub fn map_group_dist_aggs(
    MapGroupDistAggsArgs {
        start,
        dist_mode,
        dist_idx,
        dist_str,
        dist_nn_meas,
        vtypes,
        seen,
        out_aggs,
    }: MapGroupDistAggsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> usize {
    let naggs = [
        dist_mode.len(),
        dist_idx.len(),
        dist_str.len(),
        dist_nn_meas.len(),
        vtypes.len(),
        seen.len(),
    ]
    .into_iter()
    .min()
    .unwrap_or(0);
    if start >= naggs {
        return 0;
    }
    let key = (
        dist_mode[start],
        dist_idx[start],
        dist_str[start],
        dist_nn_meas[start],
        vtypes[start],
    );
    let mut n = 0usize;
    for (k, slot) in seen.iter_mut().enumerate().take(naggs).skip(start) {
        if (
            dist_mode[k],
            dist_idx[k],
            dist_str[k],
            dist_nn_meas[k],
            vtypes[k],
        ) == key
        {
            *slot = true;
            if let Some(dst) = out_aggs.get_mut(n) {
                *dst = k as i32;
                n += 1;
            }
        }
    }
    n
}

/// Computes per-bin counts (bins 0..5 + NULL bin 5) and checks `where_bin_mask` (`fold_cell_one`).
pub fn map_bin_direct_counts(
    bins: &[u32; 5],
    row_count: u64,
    where_bin_mask: u8,
) -> Option<([u64; 6], u64)> {
    let mut bcnt = [0u64; 6];
    let mut left = row_count;
    for b in 0..5 {
        bcnt[b] = u64::from(bins[b]);
        left = left.wrapping_sub(bcnt[b]);
    }
    bcnt[5] = left;
    let mut wcnt = row_count;
    if where_bin_mask != 0x3F {
        wcnt = 0;
        for (b, &cnt) in bcnt.iter().enumerate() {
            if ((where_bin_mask >> b) & 1) != 0 {
                wcnt = wcnt.wrapping_add(cnt);
            }
        }
        if wcnt == 0 {
            return None;
        }
    }
    Some((bcnt, wcnt))
}

/// Sums bin counts matching `mask` from precomputed 6-bin counts.
#[inline]
pub fn map_bin_mask_sum(bcnt: &[u64; 6], mask: u8) -> u64 {
    let mut cnt = 0u64;
    for (b, &c) in bcnt.iter().enumerate() {
        if ((mask >> b) & 1) != 0 {
            cnt = cnt.wrapping_add(c);
        }
    }
    cnt
}

/// Generates the deterministic unique `(v0, v1)` tag pair for `SAGG_COUNT_ROWS` (`map_preagg.c:cell_acc`).
#[inline]
pub fn map_rows_count_tag(pid: u32, rows_tag_next: u64) -> (u64, i64) {
    let tag = ((0xD6E8_FEB8_6659_FD93u64
        ^ ((u64::from(pid) << 32) ^ rows_tag_next.wrapping_mul(0x9E37_79B9_7F4A_7C15u64)))
        | 0xC000_0000_0000_0000u64)
        & !1u64;
    (tag, (tag | 1u64) as i64)
}

/// Selects overlapping month+day sub-spans for `map_try_combine_month_day` (`map_preagg_cover.c`).
/// Returns `(lo, hi, want_month, nspans)`.
pub fn select_combine_date_spans(
    has_date_zone: bool,
    gmin: i64,
    gmax: i64,
    interior_lo: i32,
    interior_hi: i32,
    blo: &[i32],
    bhi: &[i32],
) -> ([i32; 3], [i32; 3], [bool; 3], usize) {
    let mut lo = [0i32; 3];
    let mut hi = [0i32; 3];
    let mut want_month = [false; 3];
    let mut n = 0usize;
    if !has_date_zone || (gmax >= i64::from(interior_lo) && gmin <= i64::from(interior_hi)) {
        lo[0] = interior_lo;
        hi[0] = interior_hi;
        want_month[0] = true;
        n = 1;
    }
    for (&l, &h) in blo.iter().zip(bhi.iter()) {
        if n >= 3 {
            break;
        }
        if !has_date_zone || (gmax >= i64::from(l) && gmin <= i64::from(h)) {
            lo[n] = l;
            hi[n] = h;
            want_month[n] = false;
            n += 1;
        }
    }
    (lo, hi, want_month, n)
}

/// Decides whether a stored preagg candidate can be tried on the fast-path (`map_preagg_cover.c`).
#[inline]
pub const fn map_can_try_fast_stored(
    bound: bool,
    usable: bool,
    has_stored: bool,
    stored_rejected: bool,
    skip_month: bool,
    prefer_month: bool,
    is_month: bool,
) -> bool {
    bound
        && usable
        && has_stored
        && !stored_rejected
        && !(skip_month && is_month)
        && !(prefer_month && !is_month)
}

/// Decides whether a stored preagg candidate should be skipped during the pass walk (`map_preagg_cover.c`).
#[inline]
pub const fn map_should_skip_stored_cand(
    rejected: bool,
    cur_idx: usize,
    prev_mask: u64,
    skip_month: bool,
    is_month: bool,
    fast_tried: bool,
    same_as_fast: bool,
) -> bool {
    rejected
        || (cur_idx < 64 && ((prev_mask >> cur_idx) & 1) != 0)
        || (skip_month && is_month)
        || (fast_tried && same_as_fast)
}
