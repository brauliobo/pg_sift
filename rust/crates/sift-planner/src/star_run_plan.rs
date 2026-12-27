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

/// Remaining budget for dimension `d` after resident dims, 2x 1-row reserve per unbuilt dim,
/// and dense fair-share clamp (`dim_budget`).
#[allow(clippy::too_many_arguments)]
pub fn star_dim_budget(
    lim: u64,
    ndims: usize,
    d: usize,
    have: &[bool],
    has_found: &[bool],
    dim_bytes: &[u64],
    min_hash_bytes: &[u64],
    target_is_dense: bool,
    max_alloc_size: u64,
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

/// Orders unguarded dirty dimensions for build in `star_open`:
/// non-scope-summary before scope-summary, then strict fact-filtering dims cheapest-cost first
/// when `!any_raises`. Returns number of dims placed in `order_out`.
#[allow(clippy::too_many_arguments)]
pub fn star_order_build_dims(
    ndims: usize,
    deferred: i32,
    any_raises: bool,
    nmain: usize,
    guard_dims: &[u32],
    dirty: &[bool],
    has_scope_summary: &[bool],
    modes: &[u32],
    plan_costs: &[f64],
    order_out: &mut [i32],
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

/// Evaluates `sift_agg_star_joins_none`.
#[allow(clippy::too_many_arguments)]
pub fn star_joins_none(
    dims: &[StarDimRunInfo],
    nmain: usize,
    elem_semi: bool,
    td_after: usize,
    empty_reads: u32,
    probe_empty: u32,
    pair_empty: bool,
    quals_first: bool,
    key_raises: bool,
    dim_empty_none: u32,
    dim_null_skips_fact: u32,
    td_empty_none: u32,
    td_empty_any_row: u32,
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

/// Evaluates whether dimension `d` can push key filters into the fact scan (`filters_fact`).
#[allow(clippy::too_many_arguments)]
pub fn star_filters_fact(
    dims: &[StarDimRunInfo],
    d: usize,
    nmain: usize,
    elem_semi: bool,
    td_after: usize,
    unnest: bool,
    empty_reads: u32,
    quals_first: bool,
    key_raises: bool,
    cut_equi_only: bool,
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
