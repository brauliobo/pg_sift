//! Pure-Rust star-join run budget, pass odometer, build ordering, guard evaluation,
//! and fact-skip / filter eligibility state machine (`src/agg/star/run.c`).

use crate::join::empty_reads::SAGG_EMPTY_ALL;
use crate::join::empty_reads::SAGG_EMPTY_NONE;
use crate::join::empty_reads::SAGG_EMPTY_NULLS;
use crate::join::shape_plan::SAGG_J_ANTI_EQUI;
use crate::join::shape_plan::SAGG_J_FULL_EQUI;
use crate::join::shape_plan::SAGG_J_INNER_EQUI;
use crate::join::shape_plan::SAGG_J_RANGE_ANTI;
use crate::join::shape_plan::SAGG_J_RANGE_RIGHT;
use crate::join::shape_plan::SAGG_J_RANGE_SEMI;
use crate::join::shape_plan::SAGG_J_RANGE_SMALL;
use crate::join::shape_plan::SAGG_J_RIGHT_ANTI;
use crate::join::shape_plan::SAGG_J_RIGHT_EQUI;
use crate::join::shape_plan::SAGG_J_SEMI_EQUI;
const SAGG_J_RANGE_LEFT: u32 = 12;

#[inline]
pub(crate) const fn star_preserves_dim(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI
    )
}

#[inline]
pub(crate) const fn star_emptied_by_dim(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_RANGE_SMALL | SAGG_J_RANGE_SEMI
    )
}

#[inline]
pub(crate) const fn star_is_period(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_RANGE_SMALL
            | SAGG_J_RANGE_SEMI
            | SAGG_J_RANGE_ANTI
            | SAGG_J_RANGE_RIGHT
            | SAGG_J_RANGE_LEFT
    )
}

/// Per-dimension baseline budget (`sift_agg_star_budget`).
#[inline]
pub fn star_budget(hash_mem_limit: u64, ndims: i32, max_alloc_size: u64) -> u64 {
    let div = u64::from(ndims.max(1) as u32);
    (hash_mem_limit / 2 / div).max(4096).min(max_alloc_size)
}

#[derive(Debug)]
pub struct StarDimBudgetArgs<'a0, 'a1, 'a2, 'a3> {
    pub lim: u64,
    pub ndims: usize,
    pub d: usize,
    pub have: &'a0 [bool],
    pub has_found: &'a1 [bool],
    pub dim_bytes: &'a2 [u64],
    pub min_hash_bytes: &'a3 [u64],
    pub target_is_dense: bool,
    pub max_alloc_size: u64,
}
/// Remaining budget for dimension `d` after resident dims, 2x 1-row reserve per unbuilt dim,
/// and dense fair-share clamp (`dim_budget`).
pub fn star_dim_budget(
    StarDimBudgetArgs {
        lim,
        ndims,
        d,
        have,
        has_found,
        dim_bytes,
        min_hash_bytes,
        target_is_dense,
        max_alloc_size,
    }: StarDimBudgetArgs<'_, '_, '_, '_>,
) -> u64 {
    let mut resident = 0u64;
    let mut used = 0u64;
    let mut unbuilt = 1u64;
    for e in 0..ndims {
        if e == d {
            continue;
        }
        if have[e] {
            resident = resident.saturating_add(dim_bytes[e]);
        } else if !has_found[e] {
            used = used.saturating_add(4096u64.max(min_hash_bytes[e].saturating_mul(2)));
            unbuilt += 1;
        }
    }
    used = used.saturating_add(resident);
    let mut avail = if lim > used {
        (lim - used).max(4096)
    } else {
        4096
    };
    if unbuilt > 1 && target_is_dense {
        let share = if lim > resident {
            ((lim - resident) / unbuilt).max(4096)
        } else {
            4096
        };
        avail = avail.min(share);
    }
    avail.min(max_alloc_size)
}

/// Budget for the distinct-keys pass of a chunked dimension (`in_keys_budget`).
pub fn star_in_keys_budget(
    work_mem_bytes: u64,
    ndims: usize,
    d: usize,
    have: &[bool],
    dim_bytes: &[u64],
    max_alloc_size: u64,
) -> u64 {
    let mut resident = 0u64;
    for e in 0..ndims {
        if e != d && have[e] {
            resident = resident.saturating_add(dim_bytes[e]);
        }
    }
    let avail = if work_mem_bytes > resident {
        (work_mem_bytes - resident).max(4096)
    } else {
        4096
    };
    avail.min(max_alloc_size)
}

/// Effective join mode of one chunk/keys pass (`pass_mode`).
#[inline]
pub const fn star_pass_mode(mode: u32, keyed: bool, in_keys: bool) -> u32 {
    if !keyed {
        return mode;
    }
    if in_keys {
        return if mode == SAGG_J_SEMI_EQUI {
            SAGG_J_SEMI_EQUI
        } else {
            SAGG_J_ANTI_EQUI
        };
    }
    if star_preserves_dim(mode) {
        SAGG_J_RIGHT_EQUI
    } else {
        SAGG_J_INNER_EQUI
    }
}

/// Evaluates whether all guard dimensions of dimension `d` are satisfied (`guards_ok`).
pub fn star_guards_ok(
    ndims: usize,
    guard_dims: u32,
    guard_any_row: u32,
    nrows: &[u32],
    any_row: &[bool],
) -> bool {
    for g in 0..ndims {
        if (guard_dims & (1u32 << g)) == 0 {
            continue;
        }
        if nrows[g] == 0 && ((guard_any_row & (1u32 << g)) == 0 || !any_row[g]) {
            return false;
        }
    }
    true
}

/// Per-dimension pass odometer state for `star_next_dim_pass` / `star_next_pass`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StarPassDim {
    pub part: u32,
    pub nparts: u32,
    pub chunk: u32,
    pub chunk_more: bool,
    pub keyed: bool,
    pub in_keys: bool,
    pub dirty: bool,
    pub any_row: bool,
}

impl StarPassDim {
    #[inline]
    pub fn reset(&mut self, part: u32, reread: bool) {
        self.dirty |= reread;
        if reread {
            self.any_row = false;
        }
        self.part = part;
        self.chunk = 0;
        self.chunk_more = false;
        self.keyed = false;
        self.in_keys = false;
    }

    #[inline]
    pub(crate) const fn is_split(&self) -> bool {
        self.nparts > 1 || self.chunk > 0 || self.chunk_more || (self.keyed && !self.in_keys)
    }

    #[inline]
    pub(crate) const fn is_last_pass(&self) -> bool {
        !self.chunk_more && (!self.keyed || self.in_keys) && self.part + 1 >= self.nparts
    }
}

/// Advances one dimension's pass odometer (`next_dim_pass`).
pub fn star_next_dim_pass(d: &mut StarPassDim) -> bool {
    if d.chunk_more || (d.keyed && !d.in_keys) {
        d.in_keys |= !d.chunk_more;
        d.chunk += 1;
        d.dirty = true;
        return true;
    }
    if d.part + 1 < d.nparts {
        d.reset(d.part + 1, true);
        return true;
    }
    let reread = d.part != 0 || d.chunk != 0 || d.in_keys;
    d.reset(0, reread);
    false
}

/// Advances the multi-dimension pass odometer (`next_pass`).
pub fn star_next_pass(dims: &mut [StarPassDim]) -> bool {
    for d in dims.iter_mut() {
        if star_next_dim_pass(d) {
            return true;
        }
    }
    false
}

/// Computes `held` bitmask for `sift_agg_star_scan_end` and returns whether this is the last pass.
pub fn star_scan_end_masks(dims: &[StarPassDim]) -> (bool, u32) {
    let last = dims.iter().all(StarPassDim::is_last_pass);
    let mut held = 0u32;
    if !last {
        for (i, d) in dims.iter().enumerate() {
            if !d.is_split() {
                held |= 1u32 << i;
            }
        }
    }
    (last, held)
}

#[derive(Debug)]
pub struct StarOrderBuildDimsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub ndims: usize,
    pub deferred: i32,
    pub any_raises: bool,
    pub nmain: usize,
    pub guard_dims: &'a0 [u32],
    pub dirty: &'a1 [bool],
    pub has_scope_summary: &'a2 [bool],
    pub modes: &'a3 [u32],
    pub plan_costs: &'a4 [f64],
    pub order_out: &'a5 mut [i32],
}
/// Orders unguarded dirty dimensions for build in `star_open`:
/// non-scope-summary before scope-summary, then strict fact-filtering dims cheapest-cost first
/// when `!any_raises`. Returns number of dims placed in `order_out`.
pub fn star_order_build_dims(
    StarOrderBuildDimsArgs {
        ndims,
        deferred,
        any_raises,
        nmain,
        guard_dims,
        dirty,
        has_scope_summary,
        modes,
        plan_costs,
        order_out,
    }: StarOrderBuildDimsArgs<'_, '_, '_, '_, '_, '_>,
) -> usize {
    let mut norder = 0usize;
    for d in 0..ndims {
        if (d as i32) == deferred || guard_dims[d] != 0 || !dirty[d] {
            continue;
        }
        let bnd_d = has_scope_summary[d];
        let sd = !any_raises && d < nmain && star_emptied_by_dim(modes[d]);
        let cd = if sd { plan_costs[d] } else { 0.0 };
        let mut pos = norder;
        while pos > 0 {
            let p = order_out[pos - 1] as usize;
            let bnd_p = has_scope_summary[p];
            let sp = !any_raises && p < nmain && star_emptied_by_dim(modes[p]);
            let cp = if sp { plan_costs[p] } else { 0.0 };
            if (!bnd_d && bnd_p) || (bnd_d == bnd_p && ((sd && !sp) || (sd && sp && cd < cp))) {
                order_out[pos] = order_out[pos - 1];
                pos -= 1;
            } else {
                break;
            }
        }
        order_out[pos] = d as i32;
        norder += 1;
    }
    norder
}

/// Per-dimension summary for `star_joins_none` and `star_filters_fact`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct StarDimRunInfo {
    pub mode: u32,
    pub nkeys: i32,
    pub has_on: bool,
    pub has_found: bool,
    pub nrows: u32,
    pub nnull: u32,
    pub nparts: u32,
    pub chunk: u32,
    pub streams_nulls: bool,
}

#[inline]
fn probe_reads_empty(probe_empty: u32, nnull: u32) -> bool {
    probe_empty == SAGG_EMPTY_ALL || (probe_empty == SAGG_EMPTY_NULLS && nnull > 0)
}

/// Evaluates whether a dimension's empty result allows skipping the fact scan (`dim_none_empty`).
pub fn star_dim_none_empty(
    dims: &[StarDimRunInfo],
    nmain: usize,
    probe_empty: u32,
    dim_empty_none: u32,
) -> bool {
    if dims.iter().any(|d| star_preserves_dim(d.mode)) {
        return false;
    }
    if probe_empty == SAGG_EMPTY_ALL {
        return false;
    }
    for (idx, d) in dims.iter().enumerate().take(nmain) {
        if ((dim_empty_none >> idx) & 1) != 0
            && !d.has_found
            && d.nrows == 0
            && d.nnull == 0
            && star_emptied_by_dim(d.mode)
        {
            return true;
        }
    }
    false
}

#[derive(Debug)]
pub struct StarJoinsNoneArgs<'a0> {
    pub dims: &'a0 [StarDimRunInfo],
    pub nmain: usize,
    pub elem_semi: bool,
    pub td_after: usize,
    pub empty_reads: u32,
    pub probe_empty: u32,
    pub pair_empty: bool,
    pub quals_first: bool,
    pub key_raises: bool,
    pub dim_empty_none: u32,
    pub dim_null_skips_fact: u32,
    pub td_empty_none: u32,
    pub td_empty_any_row: u32,
}
/// Evaluates `sift_agg_star_joins_none`.
pub fn star_joins_none(
    StarJoinsNoneArgs {
        dims,
        nmain,
        elem_semi,
        td_after,
        empty_reads,
        probe_empty,
        pair_empty,
        quals_first,
        key_raises,
        dim_empty_none,
        dim_null_skips_fact,
        td_empty_none,
        td_empty_any_row,
    }: StarJoinsNoneArgs<'_>,
) -> bool {
    let n = if elem_semi { nmain } else { td_after };
    if star_dim_none_empty(dims, nmain, probe_empty, dim_empty_none) {
        return true;
    }
    if empty_reads == SAGG_EMPTY_ALL || probe_empty == SAGG_EMPTY_ALL {
        return false;
    }
    if pair_empty
        && !quals_first
        && !key_raises
        && empty_reads == SAGG_EMPTY_NONE
        && probe_empty == SAGG_EMPTY_NONE
    {
        return true;
    }
    for (idx, d) in dims.iter().enumerate().take(n) {
        if ((dim_null_skips_fact >> idx) & 1) != 0
            && !probe_reads_empty(probe_empty, d.nnull)
            && d.nparts == 1
            && d.chunk == 0
            && d.nrows == 0
            && d.streams_nulls
        {
            return true;
        }
    }
    for (idx, d) in dims.iter().enumerate().take(nmain) {
        if star_preserves_dim(d.mode) {
            break;
        }
        let bit = 1u32 << idx;
        let any_row = if idx < n {
            dim_empty_none
        } else {
            td_empty_any_row
        };
        if (idx < n || (td_empty_none & bit) != 0)
            && !d.has_found
            && ((d.nrows == 0
                && ((any_row & bit) == 0 || d.nnull == 0)
                && star_emptied_by_dim(d.mode))
                || (d.mode == SAGG_J_ANTI_EQUI && d.nkeys == 0 && !d.has_on && d.nrows > 0))
        {
            return true;
        }
    }
    false
}

#[derive(Debug)]
pub struct StarFiltersFactArgs<'a0> {
    pub dims: &'a0 [StarDimRunInfo],
    pub d: usize,
    pub nmain: usize,
    pub elem_semi: bool,
    pub td_after: usize,
    pub unnest: bool,
    pub empty_reads: u32,
    pub quals_first: bool,
    pub key_raises: bool,
    pub cut_equi_only: bool,
}
/// Evaluates whether dimension `d` can push key filters into the fact scan (`filters_fact`).
pub fn star_filters_fact(
    StarFiltersFactArgs {
        dims,
        d,
        nmain,
        elem_semi,
        td_after,
        unnest,
        empty_reads,
        quals_first,
        key_raises,
        cut_equi_only,
    }: StarFiltersFactArgs<'_>,
) -> bool {
    let mode = dims[d].mode;
    let limit = if elem_semi { nmain } else { td_after };
    if d >= limit && !elem_semi {
        return false;
    }
    if dims[..d].iter().any(|e| star_preserves_dim(e.mode)) {
        return false;
    }
    if star_preserves_dim(mode)
        && !(mode == SAGG_J_RIGHT_EQUI
            && !unnest
            && empty_reads != SAGG_EMPTY_ALL
            && !dims[d].has_on)
    {
        return false;
    }
    !dims[d].has_found
        && !quals_first
        && !key_raises
        && (star_emptied_by_dim(mode) || mode == SAGG_J_RIGHT_EQUI)
        && (!cut_equi_only || !star_is_period(mode))
}
