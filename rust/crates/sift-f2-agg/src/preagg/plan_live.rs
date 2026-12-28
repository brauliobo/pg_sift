//! Safe Rust state machines for:
//! - `src/col/f2/agg/preagg_plan.c`: per-`PlannerGlobal` lookup relid/covered cache (`LookupPlanCache`)
//!   and `lookup_elem_leaf_covered`
//! - `src/col/f2/agg/preagg_live.c`: dead/changed/prior mask diff & row collection, patch value
//!   comparison, and dict-code lookup
//! - `src/col/f2/agg/two_preagg_comp.c`: companion cube dimension matching and hash computation.

use std::collections::{HashMap, HashSet};

use sift_shred::sift_fmix64;

/// Cached per-`PlannerInfo` level entry (`preagg_plan.c:LookupLevelEntry`).
#[derive(Debug, Default)]
struct LookupLevel {
    parse: usize,
    rtable_len: i32,
    relids: HashSet<u32>,
}

/// Safe Rust replacement for `LookupPlanCache` + 3 PostgreSQL `HTAB`s in `preagg_plan.c`.
#[derive(Debug, Default)]
pub struct LookupPlanState {
    levels: HashMap<usize, LookupLevel>,
    covered: HashMap<usize, i32>,
}

impl LookupPlanState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if `level` is already cached with matching `(parse, rtable_len)`.
    #[inline]
    pub fn level_is_fresh(&self, level: usize, parse: usize, rtable_len: i32) -> bool {
        self.levels
            .get(&level)
            .is_some_and(|e| e.parse == parse && e.rtable_len == rtable_len)
    }

    /// Resets (or creates) `level` for `(parse, rtable_len)` prior to populating its relids.
    pub fn level_reset(&mut self, level: usize, parse: usize, rtable_len: i32) {
        let ent = self.levels.entry(level).or_default();
        ent.parse = parse;
        ent.rtable_len = rtable_len;
        ent.relids.clear();
    }

    /// Records `relid` under `level`.
    #[inline]
    pub fn level_add_relid(&mut self, level: usize, relid: u32) {
        if let Some(ent) = self.levels.get_mut(&level) {
            ent.relids.insert(relid);
        }
    }

    /// Returns `true` if `level` contains `relid`.
    #[inline]
    pub fn level_has_relid(&self, level: usize, relid: u32) -> bool {
        self.levels
            .get(&level)
            .is_some_and(|e| e.relids.contains(&relid))
    }

    /// Records `query -> rtable_len` in the covered query map.
    #[inline]
    pub fn mark_covered(&mut self, query: usize, rtable_len: i32) {
        self.covered.insert(query, rtable_len);
    }

    /// Returns `true` if `query` was already covered with the same `rtable_len`.
    #[inline]
    pub fn is_covered(&self, query: usize, rtable_len: i32) -> bool {
        self.covered.get(&query) == Some(&rtable_len)
    }
}

/// Checks whether `leaf` is covered by a lookup candidate's raw output leaves or lookup cube
/// (`preagg_plan.c:lookup_elem_leaf_covered`).
#[inline]
pub fn lookup_elem_leaf_covered(
    leaf: i32,
    raw_leaves: [i32; 2],
    out_mask: u8,
    has_cube: bool,
    enum_leaf: u16,
    dim_leaves: &[u16],
) -> bool {
    if leaf < 0 {
        return false;
    }
    for (out, &rl) in raw_leaves.iter().enumerate() {
        if rl == leaf {
            return ((out_mask >> out) & 1) != 0;
        }
    }
    if !has_cube {
        return false;
    }
    if i32::from(enum_leaf) == leaf {
        return true;
    }
    dim_leaves.iter().any(|&dl| i32::from(dl) == leaf)
}

/// Collects live delta rows from `(prior, dead, changed)` masks across `nrows`
/// (`preagg_live.c:sift_agg_preagg_elem_live_subtract` & `sift_agg_preagg_live`).
///
/// Returns `Ok((n_rows, n_append, ignored_cnt))`, or `Err(code)` where `code = 1` means
/// `prior & !dead != 0` (baseline DV unavailable) and `code = 2` means `max_rows` exceeded.
pub fn collect_live_delta_masks(
    prior: &[u64],
    dead: &[u64],
    changed: &[u64],
    ignored: Option<&[u64]>,
    nrows: usize,
    rows_out: &mut [u16],
    mut append_out: Option<&mut [u16]>,
) -> Result<(usize, usize, u64), u32> {
    let words = nrows
        .div_ceil(64)
        .min(prior.len())
        .min(dead.len())
        .min(changed.len());
    let mut n = 0usize;
    let mut nappend = 0usize;
    let mut ign = 0u64;
    for w in 0..words {
        if (prior[w] & !dead[w]) != 0 {
            return Err(1);
        }
        if let Some(ig) = ignored
            && w < ig.len()
        {
            ign += u64::from((ig[w] & !changed[w]).count_ones());
        }
        let mut mask = (dead[w] | changed[w]) & !prior[w];
        while mask != 0 {
            let b = mask.trailing_zeros() as usize;
            let r = (w * 64 + b) as u16;
            mask &= mask - 1;
            if n >= rows_out.len() {
                return Err(2);
            }
            rows_out[n] = r;
            n += 1;
            if (((changed[w] & !dead[w]) >> b) & 1) != 0 {
                if let Some(ref mut aout) = append_out {
                    if nappend >= aout.len() {
                        return Err(2);
                    }
                    aout[nappend] = r;
                }
                nappend += 1;
            }
        }
    }
    Ok((n, nappend, ign))
}

/// Finds exact string match `needle` inside dictionary `(offs, bytes)`, returning its code or `-2`
/// (`two_preagg_comp.c:find_dict_code`, `preagg_live.c:live_dict_code`).
pub fn find_dict_str_code(offs: &[u32], bytes: &[u8], needle: &[u8]) -> i32 {
    if offs.len() < 2 {
        return -2;
    }
    let n = offs.len() - 1;
    for c in 0..n {
        let start = offs[c] as usize;
        let end = offs[c + 1] as usize;
        if end - start == needle.len() && bytes.get(start..end) == Some(needle) {
            return c as i32;
        }
    }
    -2
}

/// Finds an unused dimension matching `(leaf, kind)` in `cand` (`two_preagg_comp.c:two_preagg_find_unused_dim`).
#[inline]
pub fn find_unused_dim(leaves: &[u16], kinds: &[u8], used: u32, leaf: i32, kind: u8) -> i32 {
    for (m, (&l, &k)) in leaves.iter().zip(kinds.iter()).enumerate() {
        if ((used >> m) & 1) == 0 && i32::from(l) == leaf && k == kind {
            return m as i32;
        }
    }
    -1
}

#[derive(Debug)]
pub struct MatchCompanionDimsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub base_flags: u8,
    pub base_leaves: &'a0 [u16],
    pub base_kinds: &'a1 [u8],
    pub cand_flags: u8,
    pub cand_leaves: &'a2 [u16],
    pub cand_kinds: &'a3 [u8],
    pub pcube_kind_mask: u8,
    pub filter_phys: i32,
    pub filter_kind: u8,
    pub dim_map_out: &'a4 mut [i32],
}
/// Matches a companion cube `(cand_leaves, cand_kinds)` against base cube `(base_leaves, base_kinds)`
/// plus `(filter_phys, filter_kind)`. Writes `dim_map_out[0..base.len()]` and returns `Some(filter_dim)`.
pub fn match_companion_dims(
    MatchCompanionDimsArgs {
        base_flags,
        base_leaves,
        base_kinds,
        cand_flags,
        cand_leaves,
        cand_kinds,
        pcube_kind_mask,
        filter_phys,
        filter_kind,
        dim_map_out,
    }: MatchCompanionDimsArgs<'_, '_, '_, '_, '_>,
) -> Option<i32> {
    if (cand_flags & pcube_kind_mask) != (base_flags & pcube_kind_mask)
        || cand_leaves.len() != base_leaves.len() + 1
    {
        return None;
    }
    let mut used = 0u32;
    for d in 0..base_leaves.len() {
        let hit = find_unused_dim(
            cand_leaves,
            cand_kinds,
            used,
            i32::from(base_leaves[d]),
            base_kinds[d],
        );
        if hit < 0 {
            return None;
        }
        if d < dim_map_out.len() {
            dim_map_out[d] = hit;
        }
        used |= 1u32 << (hit as u32);
    }
    let mut fdim = -1i32;
    for m in 0..cand_leaves.len() {
        if ((used >> m) & 1) == 0 {
            if i32::from(cand_leaves[m]) != filter_phys || cand_kinds[m] != filter_kind {
                return None;
            }
            fdim = m as i32;
        }
    }
    (fdim >= 0).then_some(fdim)
}

/// Computes companion index hash for `(nullmask, keys, fval)` (`two_preagg_comp.c:comp_hash`).
#[inline]
pub fn comp_index_hash(nullmask: u16, keys: &[i64], fval: i64) -> u64 {
    let mut h = sift_fmix64(u64::from(nullmask) ^ (fval as u64));
    for (d, &k) in keys.iter().enumerate() {
        if ((nullmask >> d) & 1) == 0 {
            h = sift_fmix64(h ^ (k as u64)).wrapping_add(d as u64);
        }
    }
    h
}
