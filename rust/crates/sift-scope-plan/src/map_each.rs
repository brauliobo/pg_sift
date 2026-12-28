//! Pure-Rust `CROSS JOIN LATERAL jsonb_each(map)` measure preparation, cast &
//! type compatibility, score-bin mask algebra, aggregate compilation, and
//! injectivity/distinct finalization (`src/agg/scope/map_each.c`).

pub(crate) const OID_FLOAT4: u32 = 700;
pub(crate) const OID_FLOAT8: u32 = 701;
pub(crate) const OID_NUMERIC: u32 = 1700;

/// `SiftColType` ordinals (`src/col/ffi.h`).
const COLT_INT2: u32 = 2;
const COLT_INT4: u32 = 3;
const COLT_INT8: u32 = 4;
const COLT_FLOAT4: u32 = 5;
const COLT_FLOAT8: u32 = 6;

use crate::union_probe::{OID_INT2, OID_INT4, OID_INT8};
use crate::window::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS_EQUAL};
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_SUM};

/// Strategy numbers (`access/stratnum.h`, `src/agg/engine.h`).
pub(crate) const BT_LESS: i32 = 1;
const AGG_CMP_NE: i32 = 6;

#[inline]
const fn is_int_oid(t: u32) -> bool {
    matches!(t, OID_INT2 | OID_INT4 | OID_INT8)
}

/// Checks whether casting a stored map leaf of `SiftColType` to `typid` is exact (`map_each.c::map_leaf_cast_ok`).
#[inline]
pub const fn map_leaf_cast_ok(col_type: u32, typid: u32, int_casts: bool) -> bool {
    match col_type {
        COLT_FLOAT4 => typid == OID_FLOAT4,
        COLT_FLOAT8 => typid == OID_FLOAT8,
        COLT_INT8 => int_casts && matches!(typid, OID_INT8 | OID_NUMERIC | OID_FLOAT8),
        COLT_INT4 => int_casts && matches!(typid, OID_INT4 | OID_INT8 | OID_NUMERIC | OID_FLOAT8),
        COLT_INT2 => int_casts && (is_int_oid(typid) || matches!(typid, OID_NUMERIC | OID_FLOAT8)),
        _ => false,
    }
}

/// Checks whether a map aggregate value type is compatible with `kind` (`map_each.c::map_val_type_ok`).
#[inline]
pub const fn map_val_type_ok(is_f8: bool, typid: u32, kind: u32, exact_float: bool) -> bool {
    if kind == SAGG_COUNT {
        return true;
    }
    if is_f8 {
        return !exact_float || (kind != SAGG_SUM && kind != SAGG_AVG);
    }
    is_int_oid(typid) || typid == OID_NUMERIC || (typid == OID_FLOAT8 && !exact_float)
}

/// Converts a PG constant (`float4`, `float8`, `int2`, `int4`, `int8`) to an exact `f64`
/// (`map_each.c::sift_agg_scope_const_double`).
#[inline]
pub fn const_to_double_exact(typid: u32, is_null: bool, raw_i64: i64, raw_f64: f64) -> Option<f64> {
    if is_null {
        return None;
    }
    match typid {
        OID_FLOAT8 | OID_FLOAT4 => Some(raw_f64),
        OID_INT2 | OID_INT4 => Some(raw_i64 as f64),
        OID_INT8 => {
            const LIM: i64 = 1i64 << 53;
            if (-LIM..=LIM).contains(&raw_i64) {
                Some(raw_i64 as f64)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Computes the 5-bit score-bin mask for a comparison against `cuts = [cut0, cut1]`
/// (`map_each.c::sift_agg_scope_map_bin_filter`).
pub fn map_bin_cmp_mask(
    v: f64,
    cut0: f64,
    cut1: f64,
    mut strat: i32,
    swapped: bool,
) -> Option<i32> {
    let ci = if v == cut0 {
        0
    } else if v == cut1 {
        1
    } else {
        return None;
    };
    if strat == 0 {
        return None;
    }
    if swapped && strat != BT_EQUAL && strat != AGG_CMP_NE {
        strat = BT_GREATER + BT_LESS - strat;
    }
    let mask = match strat {
        BT_EQUAL => {
            if ci == 0 {
                0x02
            } else {
                0x08
            }
        }
        AGG_CMP_NE => {
            if ci == 0 {
                0x1D
            } else {
                0x17
            }
        }
        BT_LESS => {
            if ci == 0 {
                0x01
            } else {
                0x07
            }
        }
        BT_LESS_EQUAL => {
            if ci == 0 {
                0x03
            } else {
                0x0F
            }
        }
        BT_GREATER => {
            if ci == 0 {
                0x1C
            } else {
                0x10
            }
        }
        BT_GREATER_EQUAL => {
            if ci == 0 {
                0x1E
            } else {
                0x18
            }
        }
        _ => return None,
    };
    Some(mask)
}

/// Flat descriptor of one candidate measure slot for `prepare_map_slots`.
#[derive(Copy, Clone, Debug, Default)]
pub struct MapMeasCand {
    pub meas_idx: u8,
    pub path: i32,
    pub scale: u8,
    pub is_float: bool,
    pub has_bin: bool,
    pub cut0: f64,
    pub cut1: f64,
    pub matches_group: bool,
}

/// Result of validating and selecting homogeneous map measure candidates (`map_each.c::sift_agg_scope_map_each_prepare`).
#[derive(Clone, Debug, Default)]
pub struct MapPrepareOut {
    pub slots: Vec<u8>,
    pub has_cuts: bool,
    pub cut0: f64,
    pub cut1: f64,
}

/// Filters and validates homogeneous complete map measure slots and bin cuts.
pub fn prepare_map_slots(cands: &[MapMeasCand]) -> Option<MapPrepareOut> {
    let mut slots = Vec::new();
    let mut path0 = -1i32;
    let mut scale0 = 0u8;
    let mut flt0 = false;
    let mut all_bins = true;
    let mut cut0 = 0.0f64;
    let mut cut1 = 0.0f64;

    for c in cands {
        if !c.matches_group {
            continue;
        }
        if slots.is_empty() {
            path0 = c.path;
            scale0 = c.scale;
            flt0 = c.is_float;
            if c.has_bin {
                cut0 = c.cut0;
                cut1 = c.cut1;
            } else {
                all_bins = false;
            }
        } else {
            if c.path != path0 || c.scale != scale0 || c.is_float != flt0 {
                return None;
            }
            if !c.has_bin || c.cut0 != cut0 || c.cut1 != cut1 {
                all_bins = false;
            }
        }
        slots.push(c.meas_idx);
    }
    if slots.is_empty() {
        return None;
    }
    Some(MapPrepareOut {
        slots,
        has_cuts: all_bins,
        cut0,
        cut1,
    })
}

#[derive(Debug)]
pub struct FinalizeMapEachArgs {
    pub naggs: i32,
    pub has_map_distinct_ent: bool,
    pub has_entity_month: bool,
    pub by_member: bool,
    pub has_dim_usage: bool,
    pub has_em_day_masks: bool,
    pub nmap_active: i32,
    pub slot0: u8,
    pub d1m: i32,
    pub windows_whole_units: bool,
    pub has_map_distinct_id: bool,
    pub static_inj: bool,
    pub has_map_lookup: bool,
}
/// Finalizes `map_each` constraints (`map_each.c::sift_agg_scope_map_each_finalize`).
///
/// Returns `Some(map_distinct_id)` if valid, or `None` to reject.
pub const fn finalize_map_each(
    FinalizeMapEachArgs {
        naggs,
        has_map_distinct_ent,
        has_entity_month,
        by_member,
        has_dim_usage,
        has_em_day_masks,
        nmap_active,
        slot0,
        d1m,
        windows_whole_units,
        has_map_distinct_id,
        static_inj,
        has_map_lookup,
    }: FinalizeMapEachArgs,
) -> Option<bool> {
    if naggs > 32 || (has_map_distinct_ent && !has_entity_month) {
        return None;
    }
    if has_map_distinct_ent
        && !by_member
        && (has_dim_usage
            || (!has_em_day_masks && (nmap_active > 1 || d1m < 0 || (slot0 as i32) != d1m)))
        && !windows_whole_units
    {
        return None;
    }
    if has_map_distinct_id && nmap_active > 1 && !static_inj {
        if !has_map_lookup {
            return None;
        }
        return Some(true);
    }
    Some(false)
}
