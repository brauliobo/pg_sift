//! scope memo ring selection, bin-band histogram validation, marker
//! refusal reasons, and shape refusal explanations (`src/col/scope/memo.c`,
//! `src/agg/scope/{bin_band,shape,candidate,marker}.c`).

/// Selects the index of the oldest evictable memo slot in a ring (`oldest_slot` in `src/col/scope/memo.c`).
pub fn memo_ring_oldest_idx(
    populated: &[bool],
    in_xact: &[bool],
    used_ticks: &[u64],
) -> Option<usize> {
    let n = populated.len().min(in_xact.len()).min(used_ticks.len());
    let mut best: Option<(usize, u64)> = None;
    for i in 0..n {
        if populated[i] && !in_xact[i] {
            match best {
                None => best = Some((i, used_ticks[i])),
                Some((_, best_tick)) if used_ticks[i] < best_tick => {
                    best = Some((i, used_ticks[i]));
                }
                _ => {}
            }
        }
    }
    best.map(|(i, _)| i)
}

/// Computes effective new-band bitmask for a `CASE WHEN` arm (`src/agg/scope/bin_band.c`).
#[inline]
pub fn bin_band_arm_eff(pm: u8, map_mode: bool, seen: &mut u8) -> u8 {
    let full_mask: u8 = if map_mode { 31 } else { 63 };
    let eff = (pm & full_mask) & !*seen;
    *seen |= eff;
    eff
}

/// Returns the uncovered remainder mask after all `CASE WHEN` arms (`src/agg/scope/bin_band.c`).
#[inline]
pub fn bin_band_remainder(map_mode: bool, seen: u8) -> u8 {
    let full_mask: u8 = if map_mode { 31 } else { 63 };
    full_mask & !seen
}

#[derive(Debug)]
pub struct BinBandFinalizeArgs<'a0, 'a1, 'a2, 'a3> {
    pub nbin_bands: usize,
    pub bin_qual_meas: i32,
    pub bin_band_meas: i32,
    pub bin_qual_mask: u8,
    pub map_each: bool,
    pub has_dim_usage: bool,
    pub nlookups: i32,
    pub has_distinct_agg: bool,
    pub has_keys_col: bool,
    pub map_agg_mask: u32,
    pub agg_kinds: &'a0 [u32],
    pub agg_fclauses: &'a1 [i32],
    pub agg_attnos: &'a2 [i32],
    pub band_masks: &'a3 mut [u8],
}
/// Validates and applies bin-qual masking across compiled bin bands (`sift_agg_scope_finalize_bin_bands`).
pub fn bin_band_finalize(
    BinBandFinalizeArgs {
        nbin_bands,
        bin_qual_meas,
        bin_band_meas,
        bin_qual_mask,
        map_each,
        has_dim_usage,
        nlookups,
        has_distinct_agg,
        has_keys_col,
        map_agg_mask,
        agg_kinds,
        agg_fclauses,
        agg_attnos,
        band_masks,
    }: BinBandFinalizeArgs<'_, '_, '_, '_>,
) -> bool {
    if nbin_bands == 0 {
        return bin_qual_meas < 0;
    }
    if has_dim_usage || nlookups > 0 || has_distinct_agg || has_keys_col {
        return false;
    }
    if bin_qual_meas >= 0 {
        if map_each || bin_qual_meas != bin_band_meas {
            return false;
        }
        for m in band_masks.iter_mut().take(nbin_bands) {
            *m &= bin_qual_mask;
        }
    }
    let naggs = agg_kinds
        .len()
        .min(agg_fclauses.len())
        .min(agg_attnos.len());
    for j in 0..naggs {
        // SAGG_COUNT_STAR = 0, SAGG_COUNT = 1
        if (agg_kinds[j] != 0 && agg_kinds[j] != 1) || agg_fclauses[j] > 64 {
            return false;
        }
        if map_each {
            if j >= 32 || ((map_agg_mask >> (j as u32)) & 1) == 0 {
                return false;
            }
        } else if agg_kinds[j] == 1 && agg_attnos[j] != bin_band_meas {
            return false;
        }
    }
    true
}

/// Marker join fallback explanation (`sift_agg_marker_joins` in `src/agg/scope/marker.c`).
pub fn marker_join_reason(scope_enabled: bool, is_pushed_down: bool) -> &'static str {
    if !scope_enabled {
        "disabled"
    } else if is_pushed_down {
        "scope qual under an outer join that can null it"
    } else {
        "scope qual in the ON clause of a join that keeps the scanned rows"
    }
}

/// Static shape refusal message lookup (`src/agg/scope/shape.c`).
pub fn scope_shape_reason(code: u8) -> &'static str {
    match code {
        0 => {
            "a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units"
        }
        1 => "the table of keys is a sub-select, a function or a CTE",
        2 => "the table of keys is a materialized view or a foreign table",
        3 => {
            "the table of keys is sampled, or an inheritance parent whose rows depend on its children"
        }
        4 => "the table of keys is read through a view",
        5 => {
            "a condition of the table of keys is volatile, reads a sub-select or an executor parameter, or may raise an error"
        }
        6 => "the table of keys is joined to another table",
        7 => {
            "the scope relation is a table inside a join in the sub-select of a semi join: only a semi join to the scope relation itself is read from the units"
        }
        8 => "a scan reads one scope relation: another join to a scope relation stays a join",
        _ => {
            "the table of keys may hold a key more than once, and the join counts a row for each of them"
        }
    }
}
