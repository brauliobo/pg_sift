//! Pure-Rust deferred unique lookup join key matching, unique-index coverage,
//! lookup compilation/finalization, and costing (`src/agg/scope/lookup.c`).

use crate::dim::LayoutDimDesc;
use crate::dim::SLDIM_DICT;
use crate::dim::SLDIM_INT;
use crate::dim::find_layout_dim;
use crate::plan_core::FCLAUSE_DIST_DIM;
use crate::union_probe::{OID_INT2, OID_INT4, OID_INT8};
use crate::window::GRAIN_MONTH;

/// `ScopeLookupKeyKind` ordinals (`sift-abi`).
pub const LKEY_DIM_INT: u8 = 0;
pub const LKEY_DIM_DICT: u8 = 1;
pub const LKEY_MAP_KEY: u8 = 2;
pub const LKEY_MEMBER: u8 = 3;

/// `SCOPE_LOOKUP_MAX_KEYS` (`sift-abi`).
pub(crate) const LOOKUP_MAX_KEYS: usize = 8;

/// PG type OIDs (`catalog/pg_type_d.h`).
const OID_BOOL: u32 = 16;
const OID_TEXT: u32 = 25;
const OID_VARCHAR: u32 = 1043;

use sift_abi::agg::SAGG_COUNT_DISTINCT;

#[inline]
pub(crate) const fn is_int_or_bool(t: u32) -> bool {
    matches!(t, OID_BOOL | OID_INT2 | OID_INT4 | OID_INT8)
}

#[inline]
pub(crate) const fn is_text_oid(t: u32) -> bool {
    matches!(t, OID_TEXT | OID_VARCHAR)
}

/// Checks whether a join key operator matches integer/bool or text/varchar key types (`lookup.c::op_matches_key_types`).
///
/// Returns `Some(is_text)` when valid.
#[inline]
pub const fn op_matches_key_types(
    op_is_strict: bool,
    coll_det: bool,
    ltype: u32,
    rtype: u32,
    eq_int_fam: bool,
    eq_bool_fam: bool,
    eq_text_fam: bool,
) -> Option<bool> {
    if !op_is_strict || !coll_det {
        return None;
    }
    if is_int_or_bool(ltype) && is_int_or_bool(rtype) {
        let ok = if ltype == OID_BOOL && rtype == OID_BOOL {
            eq_bool_fam
        } else {
            eq_int_fam
        };
        if ok { Some(false) } else { None }
    } else if is_text_oid(ltype) && is_text_oid(rtype) {
        if eq_text_fam { Some(true) } else { None }
    } else {
        None
    }
}

/// Validates and classifies adding one lookup key (`lookup.c::add_lookup_key`).
///
/// Returns `Some(kind)` if valid (`LKEY_MAP_KEY`, `LKEY_DIM_DICT`, or `LKEY_DIM_INT`).
pub fn classify_new_lookup_key(
    existing_pk_atts: &[i16],
    dv_att: i16,
    rhs_att: i16,
    rhs_is_map: bool,
    is_text: bool,
) -> Option<u8> {
    if existing_pk_atts.len() >= LOOKUP_MAX_KEYS || dv_att <= 0 || rhs_att <= 0 {
        return None;
    }
    if existing_pk_atts.contains(&dv_att) {
        return None;
    }
    if rhs_is_map {
        if rhs_att != 1 || !is_text {
            return None;
        }
        Some(LKEY_MAP_KEY)
    } else if is_text {
        Some(LKEY_DIM_DICT)
    } else {
        Some(LKEY_DIM_INT)
    }
}

/// Flat descriptor of one candidate lookup key during `compile_lookups`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct LookupKeyCompileIn {
    pub kind: u8,
    pub fact_idx_col: i32,
}

/// Resolved `(kind, dim)` for one lookup key after `compile_lookups`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct LookupKeyCompileOut {
    pub kind: u8,
    pub dim: i32,
}

#[derive(Debug)]
pub struct CompileLookupKeysArgs<'a0, 'a1, 'a2, 'a3> {
    pub map_each: bool,
    pub member_col: i32,
    pub has_entity_month: bool,
    pub has_dsets: bool,
    pub dims: &'a0 [LayoutDimDesc],
    pub in_keys: &'a1 [LookupKeyCompileIn],
    pub dim_mask: &'a2 mut u32,
    pub out_keys: &'a3 mut [LookupKeyCompileOut],
}
/// Compiles all lookup join keys against the scope layout (`lookup.c::sift_agg_scope_compile_lookups`).
///
/// Updates `dim_mask` and fills `out_keys` (same length as `in_keys`).
pub fn compile_lookup_keys(
    CompileLookupKeysArgs {
        map_each,
        member_col,
        has_entity_month,
        has_dsets,
        dims,
        in_keys,
        dim_mask,
        out_keys,
    }: CompileLookupKeysArgs<'_, '_, '_, '_>,
) -> bool {
    if out_keys.len() < in_keys.len() {
        return false;
    }
    for (i, k) in in_keys.iter().enumerate() {
        if k.kind == LKEY_MAP_KEY {
            if !map_each {
                return false;
            }
            out_keys[i] = LookupKeyCompileOut {
                kind: LKEY_MAP_KEY,
                dim: -1,
            };
        } else if k.fact_idx_col > 0 && k.fact_idx_col == member_col && k.kind == LKEY_DIM_INT {
            if !has_entity_month || !has_dsets {
                return false;
            }
            out_keys[i] = LookupKeyCompileOut {
                kind: LKEY_MEMBER,
                dim: -1,
            };
        } else {
            let dk = if k.kind == LKEY_DIM_DICT {
                SLDIM_DICT
            } else {
                SLDIM_INT
            };
            let d = if k.fact_idx_col > 0 {
                find_layout_dim(dims, k.fact_idx_col, 0, dk)
            } else {
                -1
            };
            if d < 0 {
                return false;
            }
            out_keys[i] = LookupKeyCompileOut {
                kind: k.kind,
                dim: d,
            };
            *dim_mask |= 1u32 << (d as u32);
        }
    }
    true
}

#[derive(Debug)]
pub struct FinalizeLookupsArgs<'a0, 'a1> {
    pub nlookups: i32,
    pub has_leaf: bool,
    pub has_member: bool,
    pub by_member: bool,
    pub has_entity_month: bool,
    pub has_dsets: bool,
    pub key_given: bool,
    pub key_array: bool,
    pub by_key: bool,
    pub nkey_rel_groups: i32,
    pub by_month: bool,
    pub month_grain: u8,
    pub windows_whole_units: bool,
    pub agg_kinds: &'a0 [u32],
    pub agg_fclauses: &'a1 [i32],
    pub has_keys_col: bool,
}
/// Validates finalized lookup joins (`lookup.c::sift_agg_scope_finalize_lookups`).
pub fn finalize_lookups(
    FinalizeLookupsArgs {
        nlookups,
        has_leaf,
        has_member,
        by_member,
        has_entity_month,
        has_dsets,
        key_given,
        key_array,
        by_key,
        nkey_rel_groups,
        by_month,
        month_grain,
        windows_whole_units,
        agg_kinds,
        agg_fclauses,
        has_keys_col,
    }: FinalizeLookupsArgs<'_, '_>,
) -> bool {
    if nlookups == 0 {
        return true;
    }
    if has_leaf || has_keys_col {
        return false;
    }
    if has_member || by_member {
        if !has_entity_month
            || !has_dsets
            || !key_given
            || key_array
            || by_key
            || nkey_rel_groups > 0
        {
            return false;
        }
        if by_month && month_grain != GRAIN_MONTH {
            return false;
        }
    }
    let naggs = agg_kinds.len().min(agg_fclauses.len());
    for j in 0..naggs {
        if agg_kinds[j] == SAGG_COUNT_DISTINCT {
            if agg_fclauses[j] == FCLAUSE_DIST_DIM || !has_entity_month || !has_dsets {
                return false;
            }
            if !has_member && !by_member && !windows_whole_units {
                return false;
            }
        }
    }
    true
}

/// Computes total deferred lookup join cost (`lookup.c::sift_agg_scope_lookup_cost`).
pub fn lookup_total_cost(
    dim_costs: &[f64],
    rel_rows: &[f64],
    nkeys: &[i32],
    out_rows: f64,
    cpu_op_cost: f64,
) -> f64 {
    let n = dim_costs.len().min(rel_rows.len()).min(nkeys.len());
    let mut total = 0.0f64;
    for k in 0..n {
        total += dim_costs[k];
        total += (rel_rows[k] + out_rows) * cpu_op_cost * f64::from(nkeys[k].max(1));
    }
    total
}

/// Updates estimated group count for a deferred lookup group key (`lookup.c::sift_agg_scope_lookup_group_rows`).
#[inline]
pub fn lookup_group_rows_clamp(cur_dim: f64, est_groups: f64) -> f64 {
    (cur_dim * est_groups).min(4096.0)
}
