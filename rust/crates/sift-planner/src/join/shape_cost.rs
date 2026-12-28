//! Pure-Rust join-shape cost modeling, probe-attribute hop chasing, dimension chaining,
//! element-key demotion, and shape eligibility predicates (`src/agg/join/shape.c`).

use crate::join::shape_plan::SAGG_J_ANTI_EQUI;
use crate::join::shape_plan::SAGG_J_INNER_EQUI;
use crate::join::shape_plan::SAGG_J_LEFT_EQUI;
use crate::join::shape_plan::SAGG_J_RANGE_ANTI;
use crate::join::shape_plan::SAGG_J_RANGE_SEMI;
use crate::join::shape_plan::SAGG_J_RANGE_SMALL;
use crate::join::shape_plan::SAGG_J_SEMI_EQUI;

/// Compact per-dimension key descriptor for hop-chasing `fact_probe_att`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ProbeAttDim {
    pub mode: u32,
    pub nkeys: i32,
    pub has_kexpr0: bool,
    pub has_rel: bool,
    pub key0_varno: u32,
    pub key0_attno: i16,
    pub probe0_varno: u32,
    pub probe0_attno: i16,
    pub probe0_role: i32,
}

/// Resolves fact-table attribute numbers probed by each dimension (`guessed_keys` / `skew_keys`).
pub(crate) fn resolve_fact_probe_atts(
    fact_relid: u32,
    dims: &[ProbeAttDim],
    allow_range: bool,
    atts_out: &mut [i16],
) {
    let nd = dims.len().min(atts_out.len());
    for (d, slot) in atts_out.iter_mut().enumerate().take(nd) {
        let jd = &dims[d];
        let mode_ok = jd.mode == SAGG_J_INNER_EQUI
            || jd.mode == SAGG_J_SEMI_EQUI
            || (allow_range && (jd.mode == SAGG_J_RANGE_SMALL || jd.mode == SAGG_J_RANGE_SEMI));
        if !mode_ok
            || (allow_range && !jd.has_rel)
            || jd.nkeys != 1
            || jd.has_kexpr0
            || jd.probe0_varno == 0
        {
            *slot = 0;
            continue;
        }
        let mut varno = jd.probe0_varno;
        let mut attno = jd.probe0_attno;
        let mut role = jd.probe0_role;
        let mut found = 0i16;
        for _ in 0..=nd {
            if varno == fact_relid {
                found = attno;
                break;
            }
            if role < 0 || (role as usize) >= nd {
                break;
            }
            let r = &dims[role as usize];
            if r.nkeys != 1
                || r.has_kexpr0
                || (r.mode != SAGG_J_INNER_EQUI && r.mode != SAGG_J_SEMI_EQUI)
                || r.key0_varno != varno
                || r.key0_attno != attno
                || r.probe0_varno == 0
            {
                break;
            }
            varno = r.probe0_varno;
            attno = r.probe0_attno;
            role = r.probe0_role;
        }
        *slot = found;
    }
}

#[derive(Debug)]
pub struct ResolveFactProbeAttsFlatArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub fact_relid: u32,
    pub modes: &'a0 [u32],
    pub nkeys: &'a1 [i32],
    pub flags: &'a2 [u8],
    pub key0_varno: &'a3 [u32],
    pub key0_attno: &'a4 [i16],
    pub probe0_varno: &'a5 [u32],
    pub probe0_attno: &'a6 [i16],
    pub probe0_role: &'a7 [i32],
    pub allow_range: bool,
    pub atts_out: &'a8 mut [i16],
}
/// Decodes flat arrays and calls [`resolve_fact_probe_atts`].
pub fn resolve_fact_probe_atts_flat(
    ResolveFactProbeAttsFlatArgs {
        fact_relid,
        modes,
        nkeys,
        flags,
        key0_varno,
        key0_attno,
        probe0_varno,
        probe0_attno,
        probe0_role,
        allow_range,
        atts_out,
    }: ResolveFactProbeAttsFlatArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) {
    let nd = modes
        .len()
        .min(nkeys.len())
        .min(flags.len())
        .min(key0_varno.len())
        .min(key0_attno.len())
        .min(probe0_varno.len())
        .min(probe0_attno.len())
        .min(probe0_role.len());
    let dims: Vec<ProbeAttDim> = (0..nd)
        .map(|i| ProbeAttDim {
            mode: modes[i],
            nkeys: nkeys[i],
            has_kexpr0: (flags[i] & 1) != 0,
            has_rel: (flags[i] & 2) != 0,
            key0_varno: key0_varno[i],
            key0_attno: key0_attno[i],
            probe0_varno: probe0_varno[i],
            probe0_attno: probe0_attno[i],
            probe0_role: probe0_role[i],
        })
        .collect();
    resolve_fact_probe_atts(fact_relid, &dims, allow_range, atts_out);
}

/// Pure predicate matching `existence_dim` in `shape.c`.
#[inline]
pub(crate) const fn is_existence_dim(mode: u32, nkeys: i32, has_on: bool) -> bool {
    nkeys == 0 && !has_on && (mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI)
}

/// Pure cost calculation matching `load_at` in `shape.c`.
#[inline]
pub fn dim_load_cost(
    mode: u32,
    nkeys: i32,
    has_on: bool,
    fact_rows: f64,
    path_rows: f64,
    read_cost: f64,
    cpu_operator_cost: f64,
) -> f64 {
    let exist = is_existence_dim(mode, nkeys, has_on);
    let cross = if nkeys == 0 && !exist {
        fact_rows * path_rows * cpu_operator_cost * 2.0
    } else {
        0.0
    };
    let load_rows = if exist { path_rows.min(1.0) } else { path_rows };
    read_cost + load_rows * cpu_operator_cost * 2.0 + cross
}

#[derive(Debug)]
pub struct DimLookupCostArgs {
    pub mode: u32,
    pub nkeys: i32,
    pub has_on: bool,
    pub has_resid_or_splits: bool,
    pub only_marks: bool,
    pub has_elem: bool,
    pub semi: bool,
    pub elem_tuples: f64,
    pub input_rows: f64,
    pub fact_rows: f64,
    pub path_rows: f64,
    pub most_pairs: f64,
    pub cond_selectivity: f64,
    pub dim_read_cost: f64,
    pub on_per_tuple: f64,
    pub resid_per_tuple: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
}
/// Pure cost calculation matching `sift_agg_join_dim_lookup_cost` + `sift_agg_join_key_pairs`.
pub fn dim_lookup_cost(
    DimLookupCostArgs {
        mode,
        nkeys,
        has_on,
        has_resid_or_splits,
        only_marks,
        has_elem,
        semi,
        elem_tuples,
        input_rows,
        fact_rows,
        path_rows,
        most_pairs,
        cond_selectivity,
        dim_read_cost,
        on_per_tuple,
        resid_per_tuple,
        cpu_tuple_cost,
        cpu_operator_cost,
    }: DimLookupCostArgs,
) -> f64 {
    let kept = if has_elem && !semi {
        input_rows / elem_tuples.max(1.0)
    } else {
        input_rows
    };
    let exist = is_existence_dim(mode, nkeys, has_on);
    let probes = if only_marks { fact_rows } else { kept };
    let pairs = if nkeys == 0 {
        if exist { probes } else { fact_rows * path_rows }
    } else {
        let denom = cond_selectivity.max(probes / most_pairs);
        (probes / denom).max(probes)
    };
    let mut total = dim_load_cost(
        mode,
        nkeys,
        has_on,
        fact_rows,
        path_rows,
        dim_read_cost,
        cpu_operator_cost,
    ) + if exist {
        0.0
    } else {
        probes * cpu_operator_cost
    };
    if has_on || has_resid_or_splits {
        total += pairs * (cpu_tuple_cost + on_per_tuple + resid_per_tuple);
    }
    total
}

/// Chain-eligibility flags matching `chainable_dim` / `scoping_dim` / `chain_one` in `shape.c`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ChainDimInfo {
    pub mode: u32,
    pub lateral: bool,
    pub has_on: bool,
    pub has_kexpr: bool,
    pub nkeys: i32,
    pub unplaced_fact_join: bool,
}

#[inline]
pub(crate) const fn is_chainable_dim(d: &ChainDimInfo) -> bool {
    d.mode == SAGG_J_INNER_EQUI && !d.lateral && !d.has_on && !d.has_kexpr
}

#[inline]
pub(crate) const fn is_scoping_dim(d: &ChainDimInfo) -> bool {
    d.mode == SAGG_J_SEMI_EQUI && !d.lateral && !d.has_on && d.nkeys > 0
}

/// Checks if dimension pair `(e, d)` is eligible for chaining before path costing.
#[inline]
pub(crate) const fn chain_pair_eligible(
    e: &ChainDimInfo,
    d: &ChainDimInfo,
    has_raising: bool,
    split_semi: bool,
) -> bool {
    if (has_raising || split_semi) && e.mode == SAGG_J_SEMI_EQUI {
        return false;
    }
    if e.unplaced_fact_join || !(is_chainable_dim(e) || is_scoping_dim(e)) {
        return false;
    }
    if !(is_chainable_dim(d) || (is_scoping_dim(e) && is_scoping_dim(d))) {
        return false;
    }
    d.nkeys > 0
}

#[derive(Debug)]
pub struct ChainPairEligiblePackedArgs {
    pub e_mode: u32,
    pub e_nkeys: i32,
    pub e_flags: u8,
    pub d_mode: u32,
    pub d_nkeys: i32,
    pub d_flags: u8,
    pub has_raising: bool,
    pub split_semi: bool,
}
/// Checks `chain_pair_eligible` from packed `(mode, nkeys, flags)` scalars.
#[inline]
pub const fn chain_pair_eligible_packed(
    ChainPairEligiblePackedArgs {
        e_mode,
        e_nkeys,
        e_flags,
        d_mode,
        d_nkeys,
        d_flags,
        has_raising,
        split_semi,
    }: ChainPairEligiblePackedArgs,
) -> bool {
    let e = ChainDimInfo {
        mode: e_mode,
        lateral: (e_flags & 1) != 0,
        has_on: (e_flags & 2) != 0,
        has_kexpr: (e_flags & 4) != 0,
        nkeys: e_nkeys,
        unplaced_fact_join: (e_flags & 8) != 0,
    };
    let d = ChainDimInfo {
        mode: d_mode,
        lateral: (d_flags & 1) != 0,
        has_on: (d_flags & 2) != 0,
        has_kexpr: (d_flags & 4) != 0,
        nkeys: d_nkeys,
        unplaced_fact_join: (d_flags & 8) != 0,
    };
    chain_pair_eligible(&e, &d, has_raising, split_semi)
}

/// Selects the winning join path index in `cheaper_join` (`-1` if none).
pub fn pick_cheaper_join_path(
    pg_prices: &[f64],
    cand_prices: &[f64],
    cand_is_ext_nest: &[bool],
    base_cost: f64,
    fit: bool,
) -> i32 {
    let mut pg_best: Option<f64> = None;
    for &p in pg_prices {
        pg_best = Some(match pg_best {
            None => p,
            Some(cur) => cur.min(p),
        });
    }
    let mut best: Option<usize> = None;
    let mut cost = base_cost;
    let n = cand_prices.len().min(cand_is_ext_nest.len());
    for i in 0..n {
        let price = cand_prices[i];
        if let Some(pgb) = pg_best
            && cand_is_ext_nest[i]
            && price > pgb
        {
            continue;
        }
        if price < cost || (!fit && best.is_none()) {
            best = Some(i);
            cost = price;
        }
    }
    best.map_or(-1, |i| i as i32)
}

/// Computes the bitmask of element keys to demote in `sift_agg_join_elem_keys_late`.
#[inline]
pub fn elem_keys_late_demote_mask(
    mode: u32,
    lateral: bool,
    elem_raises: bool,
    has_non_elem_qual: bool,
    nkeys: i32,
    elem_key_mask: u32,
) -> u32 {
    if mode != SAGG_J_INNER_EQUI || lateral || !elem_raises || !has_non_elem_qual || nkeys <= 0 {
        return 0;
    }
    let all_mask = if nkeys >= 32 {
        u32::MAX
    } else {
        (1u32 << (nkeys as u32)) - 1
    };
    let masked = elem_key_mask & all_mask;
    if masked == 0 || masked == all_mask {
        0
    } else {
        masked
    }
}

/// Checks `rows_dim_ok` / `sift_agg_join_rows_shape_ok` across all dimensions.
pub fn rows_shape_ok(
    has_resid: bool,
    modes: &[u32],
    has_key_relid: &[bool],
    has_on: &[bool],
    unique_on_keys: &[bool],
) -> bool {
    if has_resid {
        return false;
    }
    let n = modes
        .len()
        .min(has_key_relid.len())
        .min(has_on.len())
        .min(unique_on_keys.len());
    for i in 0..n {
        let mode = modes[i];
        let filters = matches!(
            mode,
            SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI | SAGG_J_RANGE_SEMI | SAGG_J_RANGE_ANTI
        );
        let ok = filters
            || ((mode == SAGG_J_INNER_EQUI || mode == SAGG_J_LEFT_EQUI)
                && has_key_relid[i]
                && !has_on[i]
                && unique_on_keys[i]);
        if !ok {
            return false;
        }
    }
    true
}

/// Checks `sift_agg_join_outer_covered_ok`.
#[inline]
pub fn outer_covered_ok(
    shape_outer_covered: bool,
    has_splits: bool,
    has_test_dims: bool,
    any_td_outer_covered: bool,
) -> bool {
    if shape_outer_covered && (has_splits || has_test_dims) {
        return false;
    }
    !(any_td_outer_covered && has_splits)
}
