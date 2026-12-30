//! Pure safe Rust delta-overlay folding engine for `SLC1` v2 list-cube execution.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero PG host coupling. Combines a
//! base `ListCubeReader` with optional additive (`add_reader`) and subtractive
//! (`sub_reader`) delta overlays, remapping dictionary string IDs into a unified
//! dictionary and tracking exact per-fact distinct-member sets under concurrent
//! deletes and edits.

use std::collections::{HashMap, HashSet};

use sift_abi::agg::{SAGG_MAX, SAGG_MIN};
use sift_f2_cube::list_cube::{ListCubeReader, SiftScopeListCubeCell};
use sift_f2_cube::list_cube_pf::{SIFT_SLC_PF_BINS, SiftScopeListCubePfCell};
use sift_host::{Host, SiftError};

use super::exec::{
    LC_ATT_ELEM_VAL_NN_BASE, LC_ATT_PF_BIN_BASE, LC_ATT_PF_DISTINCT_MEMBER, LC_ATT_PF_FACT_COUNT,
    LC_ATT_PF_VAL_BASE, LcAggAccC, LcAggDescC, LcFilterDescC, LcGroupKeyC, SIFT_SLC_MAX_STR,
    SIFT_SLC_MAX_VAL, lc_bucket_of_ex, lc_eval_filter, lc_kahan_add, lc_passes_where,
};

#[inline]
fn remap_str_ids(src: &[i32; SIFT_SLC_MAX_STR], remap: Option<&[i32]>) -> [i32; SIFT_SLC_MAX_STR] {
    let Some(rm) = remap else {
        return *src;
    };
    let mut out = [-1i32; SIFT_SLC_MAX_STR];
    for (slot, &s) in out.iter_mut().zip(src.iter()) {
        if let Ok(idx) = usize::try_from(s)
            && let Some(&mapped) = rm.get(idx)
        {
            *slot = mapped;
        }
    }
    out
}

#[inline]
fn apply_count(dst: &mut u64, delta: u64, subtract: bool) -> bool {
    if subtract {
        let Some(rem) = dst.checked_sub(delta) else {
            return false;
        };
        *dst = rem;
    } else {
        *dst = dst.wrapping_add(delta);
    }
    true
}

#[inline]
fn apply_val_agg(
    acc: &mut LcAggAccC,
    cnt: u64,
    sum: f64,
    mn: f64,
    mx: f64,
    subtract: bool,
) -> bool {
    if cnt == 0 {
        return true;
    }
    if subtract {
        if !apply_count(&mut acc.cnt, cnt, true) {
            return false;
        }
        if acc.cnt == 0 {
            acc.sum = 0.0;
            acc.comp = 0.0;
        } else {
            lc_kahan_add(&mut acc.sum, &mut acc.comp, -sum);
        }
        return true;
    }
    if acc.cnt == 0 {
        acc.mn = mn;
        acc.mx = mx;
    } else {
        acc.mn = acc.mn.min(mn);
        acc.mx = acc.mx.max(mx);
    }
    acc.cnt = acc.cnt.wrapping_add(cnt);
    lc_kahan_add(&mut acc.sum, &mut acc.comp, sum);
    true
}

/// Borrowed member-validity sets produced by the delta overlay scanner.
#[derive(Copy, Clone, Debug)]
pub struct OverlayMemberMask<'a> {
    pub removed_members: &'a HashMap<i64, Vec<i64>>,
    pub dead_member_days: &'a HashSet<(i64, i64, i32)>,
    pub dirty_member_days: &'a HashSet<(i64, i64, i32)>,
}

/// Grouped aggregate results from folding a list-cube with its delta overlays.
#[derive(Clone, Debug)]
pub struct OverlayLcResult {
    pub keys: Vec<LcGroupKeyC>,
    pub aggs: Vec<LcAggAccC>,
    pub live_rows: Vec<u64>,
    pub distinct_members: Vec<u64>,
}

/// Query-level parameters shared across base/add/sub list-cube overlay folding.
#[derive(Copy, Clone, Debug)]
pub struct OverlayFoldParams<'a> {
    pub lc_group_idx: u8,
    pub need_elem: bool,
    pub need_pf: bool,
    pub pf_str_mask: u8,
    pub ranged: bool,
    pub t_lo: i32,
    pub t_hi: i32,
    pub by_key: bool,
    pub by_month: bool,
    pub grain: u32,
    pub is_day: bool,
    pub group_strs: &'a [u8],
    pub filters: &'a [LcFilterDescC],
    pub aggs: &'a [LcAggDescC],
}

/// Grouping hash table for list-cube overlay folding (supports both additive
/// and subtractive cell passes plus exact distinct-member tracking).
#[derive(Clone, Debug)]
pub struct OverlayLcTable {
    naggs: usize,
    keys: Vec<LcGroupKeyC>,
    aggs: Vec<LcAggAccC>,
    live_rows: Vec<u64>,
    confirmed_members: Vec<HashSet<i64>>,
    uncertain_members: Vec<HashSet<i64>>,
    index: HashMap<LcGroupKeyC, usize>,
}

impl OverlayLcTable {
    pub fn new(naggs: usize) -> Self {
        Self {
            naggs: naggs.max(1),
            keys: Vec::with_capacity(64),
            aggs: Vec::with_capacity(64 * naggs.max(1)),
            live_rows: Vec::with_capacity(64),
            confirmed_members: Vec::new(),
            uncertain_members: Vec::new(),
            index: HashMap::with_capacity(64),
        }
    }

    fn slot_for(
        &mut self,
        scope_key: i64,
        time_b: i32,
        str_id: &[i32; SIFT_SLC_MAX_STR],
        params: &OverlayFoldParams<'_>,
        is_day: bool,
    ) -> usize {
        let mut sids = [-1i32; SIFT_SLC_MAX_STR];
        for (slot, &gs) in sids.iter_mut().zip(params.group_strs.iter()) {
            if let Some(&v) = str_id.get(usize::from(gs)) {
                *slot = v;
            }
        }
        let gk = LcGroupKeyC {
            scope_key: if params.by_key { scope_key } else { 0 },
            bucket: if params.by_month {
                lc_bucket_of_ex(time_b, params.grain, is_day)
            } else {
                0
            },
            str_id: sids,
        };
        let next_idx = self.keys.len();
        *self.index.entry(gk).or_insert_with(|| {
            self.keys.push(gk);
            self.aggs
                .resize(self.aggs.len() + self.naggs, LcAggAccC::default());
            self.live_rows.push(0);
            next_idx
        })
    }

    fn prepare_cell_row(
        &mut self,
        sk: i64,
        time_b: i32,
        str_id: &[i32; SIFT_SLC_MAX_STR],
        remap: Option<&[i32]>,
        params: &OverlayFoldParams<'_>,
        is_day: bool,
        subtract: bool,
        need_minmax: bool,
        live_delta: Option<u64>,
    ) -> Result<Option<(usize, [i32; SIFT_SLC_MAX_STR])>, ()> {
        let sid = remap_str_ids(str_id, remap);
        if !lc_passes_where(params.filters, &sid) {
            return Ok(None);
        }
        if subtract && need_minmax {
            return Err(());
        }
        let row_idx = self.slot_for(sk, time_b, &sid, params, is_day);
        if let Some(d) = live_delta
            && !apply_count(&mut self.live_rows[row_idx], d, subtract)
        {
            return Err(());
        }
        Ok(Some((row_idx, sid)))
    }

    /// Folds element-level cells for one scope key into the overlay table.
    /// Returns `false` if subtraction underflows or requires exact min/max.
    #[allow(clippy::too_many_arguments)]
    pub fn fold_elem_cells(
        &mut self,
        sk: i64,
        cells: &[SiftScopeListCubeCell],
        lc_group_idx: u8,
        params: &OverlayFoldParams<'_>,
        remap: Option<&[i32]>,
        subtract: bool,
        need_minmax: bool,
        track_live: bool,
    ) -> bool {
        for c in cells {
            if c.group_idx != lc_group_idx
                || (params.ranged && (c.month < params.t_lo || c.month > params.t_hi))
            {
                continue;
            }
            let live_d = track_live.then_some(c.elem_count);
            let Ok(opt) = self.prepare_cell_row(
                sk,
                c.month,
                &c.str_id,
                remap,
                params,
                params.is_day,
                subtract,
                need_minmax,
                live_d,
            ) else {
                return false;
            };
            let Some((row_idx, sid)) = opt else {
                continue;
            };
            let base = row_idx * self.naggs;
            for (j, a) in params.aggs.iter().enumerate() {
                if (LC_ATT_PF_VAL_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.attno) {
                    continue;
                }
                if a.fclause > 0 {
                    let fidx = (a.fclause - 1) as usize;
                    if fidx >= params.filters.len() || !lc_eval_filter(params.filters[fidx], &sid) {
                        continue;
                    }
                }
                let acc = &mut self.aggs[base + j];
                if a.attno >= LC_ATT_ELEM_VAL_NN_BASE
                    && (a.attno - LC_ATT_ELEM_VAL_NN_BASE) < (SIFT_SLC_MAX_VAL as i32)
                {
                    let vidx = (a.attno - LC_ATT_ELEM_VAL_NN_BASE) as usize;
                    if !apply_count(&mut acc.cnt, c.val_count[vidx], subtract) {
                        return false;
                    }
                } else if a.kind == 0 {
                    if !apply_count(&mut acc.cnt, c.elem_count, subtract) {
                        return false;
                    }
                } else if a.kind == 1 && a.attno >= 100 && a.attno < 100 + (SIFT_SLC_MAX_STR as i32)
                {
                    let sidx = (a.attno - 100) as usize;
                    if sid[sidx] >= 0 && !apply_count(&mut acc.cnt, c.elem_count, subtract) {
                        return false;
                    }
                } else if a.attno >= 0 && (a.attno as usize) < SIFT_SLC_MAX_VAL {
                    let vidx = a.attno as usize;
                    if !apply_val_agg(
                        acc,
                        c.val_count[vidx],
                        c.val_sum[vidx],
                        c.val_min[vidx],
                        c.val_max[vidx],
                        subtract,
                    ) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Folds per-fact cells for one scope key into the overlay table.
    /// Returns `false` if subtraction underflows or requires exact min/max.
    #[allow(clippy::too_many_arguments)]
    pub fn fold_pf_cells(
        &mut self,
        sk: i64,
        members: &[i64],
        cells: &[SiftScopeListCubePfCell],
        lc_group_idx: u8,
        params: &OverlayFoldParams<'_>,
        remap: Option<&[i32]>,
        subtract: bool,
        is_base: bool,
        need_minmax: bool,
        overlay: &OverlayMemberMask<'_>,
    ) -> bool {
        let want_dist_mem = params
            .aggs
            .iter()
            .any(|a| a.attno == LC_ATT_PF_DISTINCT_MEMBER);
        let rem_for_key = overlay.removed_members.get(&sk);
        for c in cells {
            if c.group_idx != lc_group_idx
                || c.str_mask != params.pf_str_mask
                || (params.ranged && (c.day < params.t_lo || c.day > params.t_hi))
            {
                continue;
            }
            let pf_row = self.prepare_cell_row(
                sk,
                c.day,
                &c.str_id,
                remap,
                params,
                true,
                subtract,
                need_minmax,
                Some(c.fact_count),
            );
            let row_idx = match pf_row {
                Ok(Some((idx, _))) => idx,
                Ok(None) => continue,
                Err(()) => return false,
            };
            if want_dist_mem && !subtract {
                if self.confirmed_members.len() <= row_idx {
                    self.confirmed_members
                        .resize_with(row_idx + 1, HashSet::new);
                    self.uncertain_members
                        .resize_with(row_idx + 1, HashSet::new);
                }
                for &ord in &c.member_ords {
                    let Some(&mid) = members.get(ord as usize) else {
                        continue;
                    };
                    if is_base {
                        if rem_for_key.is_some_and(|v| v.binary_search(&mid).is_ok())
                            || overlay.dead_member_days.contains(&(sk, mid, c.day))
                        {
                            continue;
                        }
                        if overlay.dirty_member_days.contains(&(sk, mid, c.day)) {
                            self.uncertain_members[row_idx].insert(mid);
                        } else {
                            self.confirmed_members[row_idx].insert(mid);
                        }
                    } else {
                        self.confirmed_members[row_idx].insert(mid);
                    }
                }
            }
            let base = row_idx * self.naggs;
            for (j, a) in params.aggs.iter().enumerate() {
                let acc = &mut self.aggs[base + j];
                if a.attno == LC_ATT_PF_FACT_COUNT {
                    if !apply_count(&mut acc.cnt, c.fact_count, subtract) {
                        return false;
                    }
                } else if a.attno >= LC_ATT_PF_VAL_BASE
                    && a.attno < LC_ATT_PF_VAL_BASE + (SIFT_SLC_MAX_VAL as i32)
                {
                    let vidx = (a.attno - LC_ATT_PF_VAL_BASE) as usize;
                    if !apply_val_agg(
                        acc,
                        c.val_fact_count[vidx],
                        c.val_fact_sum[vidx],
                        c.val_fact_min[vidx],
                        c.val_fact_max[vidx],
                        subtract,
                    ) {
                        return false;
                    }
                } else if a.attno >= LC_ATT_PF_BIN_BASE && a.attno < LC_ATT_ELEM_VAL_NN_BASE {
                    let enc = (a.attno - LC_ATT_PF_BIN_BASE) as usize;
                    let vidx = enc >> 5;
                    let bmask = enc & 31;
                    if vidx < SIFT_SLC_MAX_VAL {
                        for b in 0..SIFT_SLC_PF_BINS {
                            if (bmask & (1usize << b)) != 0
                                && !apply_count(&mut acc.cnt, c.val_fact_bins[vidx][b], subtract)
                            {
                                return false;
                            }
                        }
                    }
                }
            }
        }
        true
    }

    /// Finalizes distinct-member counts, returning `None` if any live group
    /// has an unconfirmed dirty member.
    pub fn finish(self, want_dist_mem: bool) -> Option<OverlayLcResult> {
        let mut distinct_members = vec![0u64; self.keys.len()];
        if want_dist_mem {
            for i in 0..self.keys.len() {
                if self.live_rows[i] == 0 {
                    continue;
                }
                let confirmed = self.confirmed_members.get(i);
                if let Some(unc) = self.uncertain_members.get(i) {
                    for mid in unc {
                        if !confirmed.is_some_and(|c| c.contains(mid)) {
                            return None;
                        }
                    }
                }
                distinct_members[i] = confirmed.map_or(0, |c| c.len() as u64);
            }
        }
        Some(OverlayLcResult {
            keys: self.keys,
            aggs: self.aggs,
            live_rows: self.live_rows,
            distinct_members,
        })
    }
}

/// Appends unseen entries from `extra` into `unified`, returning a remap vector
/// from each `extra` index to its index in `unified`.
pub fn extend_dict<'a>(unified: &mut Vec<&'a [u8]>, extra: &[&'a [u8]]) -> Vec<i32> {
    let mut index: HashMap<&[u8], i32> = HashMap::with_capacity(unified.len() + extra.len());
    for (i, &s) in unified.iter().enumerate() {
        index.insert(s, i as i32);
    }
    let mut remap = Vec::with_capacity(extra.len());
    for &s in extra {
        if let Some(&id) = index.get(s) {
            remap.push(id);
        } else {
            let id = unified.len() as i32;
            unified.push(s);
            index.insert(s, id);
            remap.push(id);
        }
    }
    remap
}

/// Folds `base_reader` plus optional `add_reader` / `sub_reader` delta overlays
/// over `keys`. Returns `Ok(None)` when the overlay cannot produce an exact
/// result (caller falls back to raw scan).
#[allow(clippy::too_many_arguments)]
pub fn fold_list_cube_with_overlay<'a>(
    base_reader: &ListCubeReader<'a>,
    add_reader: Option<&ListCubeReader<'a>>,
    sub_reader: Option<&ListCubeReader<'a>>,
    add_remap: Option<&[i32]>,
    sub_remap: Option<&[i32]>,
    overlay: &OverlayMemberMask<'_>,
    keys: &[i64],
    params: &OverlayFoldParams<'_>,
    host: Option<&dyn Host>,
    keys_read: &mut u64,
    mut check_interrupts: impl FnMut() -> Result<(), SiftError>,
) -> Result<Option<OverlayLcResult>, SiftError> {
    let need_minmax = params
        .aggs
        .iter()
        .any(|a| a.kind == SAGG_MIN || a.kind == SAGG_MAX);
    let want_dist_mem = params.need_pf
        && params
            .aggs
            .iter()
            .any(|a| a.attno == LC_ATT_PF_DISTINCT_MEMBER);
    let mut tab = OverlayLcTable::new(params.aggs.len());
    let sources: [(Option<&ListCubeReader<'a>>, u8, Option<&[i32]>, bool, bool); 3] = [
        (Some(base_reader), params.lc_group_idx, None, false, true),
        (add_reader, 0, add_remap, false, false),
        (sub_reader, 0, sub_remap, true, false),
    ];

    for &sk in keys {
        check_interrupts()?;
        *keys_read += 1;

        if params.need_elem {
            for &(rdr_opt, gi, remap, subtract, _) in &sources {
                let Some(rdr) = rdr_opt else {
                    continue;
                };
                let Ok(cells) = rdr.read_key(sk, host) else {
                    return Ok(None);
                };
                if !tab.fold_elem_cells(
                    sk,
                    &cells,
                    gi,
                    params,
                    remap,
                    subtract,
                    need_minmax,
                    !params.need_pf,
                ) {
                    return Ok(None);
                }
            }
        }

        if params.need_pf {
            for &(rdr_opt, gi, remap, subtract, is_base) in &sources {
                let Some(rdr) = rdr_opt else {
                    continue;
                };
                let Ok(pf_opt) = rdr.read_pf_key(sk, host) else {
                    return Ok(None);
                };
                if let Some(pk) = pf_opt
                    && !tab.fold_pf_cells(
                        sk,
                        &pk.members,
                        &pk.cells,
                        gi,
                        params,
                        remap,
                        subtract,
                        is_base,
                        need_minmax,
                        overlay,
                    )
                {
                    return Ok(None);
                }
            }
        }
    }

    Ok(tab.finish(want_dist_mem))
}
