//! Safe Rust helpers for unnest schema leaf matching, calendar month-unit parsing,
//! element qual operators, and window frame bit packing (`src/agg/unnest/{jsonb,array_elem,
//! late,month_shift,elem_quals,cells_two_dead}.c`, `src/agg/win/{runner,window}.c`).

use crate::agg_tail::F_FLOAT8_JSONB;
use crate::agg_tail::F_INT2_JSONB;
use crate::agg_tail::F_INT4_JSONB;
use crate::agg_tail::F_INT8_JSONB;
use crate::agg_tail::SAGG_V_INT2;
use crate::agg_tail::SAGG_V_INT4;
use crate::agg_tail::SAGG_V_INT8;
use crate::unnest::plan::SAGG_E_EACH;
use crate::unnest::plan::SAGG_E_EACH_TEXT;
use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID};
// PG fmgroids (`utils/fmgroids.h`)
const F_NUMERIC_EQ: u32 = 1718;
const F_NUMERIC_NE: u32 = 1719;
const F_NUMERIC_GT: u32 = 1720;
const F_NUMERIC_GE: u32 = 1721;
const F_NUMERIC_LT: u32 = 1722;
const F_NUMERIC_LE: u32 = 1723;
const F_JSONB_EACH: u32 = 3208;
const F_JSONB_ARRAY_ELEMENTS_TEXT: u32 = 3465;
const F_JSONB_TO_RECORDSET: u32 = 3491;
const F_JSONB_OBJECT_KEYS: u32 = 3931;
const F_JSONB_EACH_TEXT: u32 = 3932;

// SiftAggElemFn (`src/agg/ext.h`)
const SAGG_E_ELEMS_TEXT: u32 = 3;
const SAGG_E_OBJECT_KEYS: u32 = 4;

// SiftAggValueRead (`src/agg/ext.h`)
const SAGG_V_NONE: u32 = 0;
const SAGG_V_CAST: u32 = 3;

// SiftCmpOp (`src/agg/vec.h`)
use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};

// SiftArrKind (`src/col/api/source.h`)
const SIFT_ARR_TEXT: u32 = 1;
const SIFT_ARR_INT4: u32 = 2;
const SIFT_ARR_INT8: u32 = 3;

// SiftMonthUnit (`src/agg/expr/pg.h`)
const SIFT_MUNIT_MONTH: u32 = 0;
const SIFT_MUNIT_QUARTER: u32 = 1;
const SIFT_MUNIT_YEAR: u32 = 2;
const SIFT_MUNIT_DAY: u32 = 3;
const SIFT_MUNIT_WEEK: u32 = 4;

const PG_DATE_MIN_FINITE: i32 = i32::MIN;
const PG_DATE_MAX_FINITE: i32 = i32::MAX;

/// Maps `SiftAggElemFn` to its PostgreSQL function OID (`sift_agg_elem_fn_oid`).
#[inline]
pub const fn elem_fn_oid(elem_fn: u32) -> u32 {
    match elem_fn {
        SAGG_E_EACH => F_JSONB_EACH,
        SAGG_E_EACH_TEXT => F_JSONB_EACH_TEXT,
        SAGG_E_ELEMS_TEXT => F_JSONB_ARRAY_ELEMENTS_TEXT,
        SAGG_E_OBJECT_KEYS => F_JSONB_OBJECT_KEYS,
        _ => F_JSONB_TO_RECORDSET,
    }
}

/// Maps element OID to `SiftArrKind` for image array unnest (`sift_agg_image_elems_seed`).
#[inline]
pub const fn image_arr_kind(elem_oid: u32) -> u32 {
    match elem_oid {
        INT4OID => SIFT_ARR_INT4,
        INT8OID => SIFT_ARR_INT8,
        TEXTOID => SIFT_ARR_TEXT,
        _ => 0,
    }
}

/// Maps `funcid` to `SiftAggValueRead` for jsonb number casts (`number_cast_read`).
#[inline]
pub const fn number_cast_read(funcid: u32) -> u32 {
    match funcid {
        F_INT2_JSONB => SAGG_V_INT2,
        F_INT4_JSONB => SAGG_V_INT4,
        F_INT8_JSONB => SAGG_V_INT8,
        F_FLOAT8_JSONB => SAGG_V_CAST,
        _ => SAGG_V_NONE,
    }
}

/// Maps `numeric_*` comparison funcid to `SiftCmpOp` with optional flip (`numeric_cmp_op`).
#[inline]
pub const fn numeric_cmp_op(funcid: u32, swapped: bool) -> Option<u32> {
    let op = match funcid {
        F_NUMERIC_EQ => SCMP_EQ,
        F_NUMERIC_NE => SCMP_NE,
        F_NUMERIC_LT => {
            if swapped {
                SCMP_GT
            } else {
                SCMP_LT
            }
        }
        F_NUMERIC_LE => {
            if swapped {
                SCMP_GE
            } else {
                SCMP_LE
            }
        }
        F_NUMERIC_GT => {
            if swapped {
                SCMP_LT
            } else {
                SCMP_GT
            }
        }
        F_NUMERIC_GE => {
            if swapped {
                SCMP_LE
            } else {
                SCMP_GE
            }
        }
        _ => return None,
    };
    Some(op as u32)
}

/// Checks whether a leaf path matches an unnest group leaf (`sift_agg_unnest_group_of`).
pub fn path_matches_unnest_group(path: Option<&[u8]>, key: Option<&[u8]>) -> bool {
    let dot = path.and_then(|p| p.iter().position(|&b| b == b'.').map(|i| &p[i + 1..]));
    match key {
        None => dot.is_none(),
        Some(k) => match dot {
            Some(rest) => {
                rest.len() == k.len() + 2 && &rest[..k.len()] == k && &rest[k.len()..] == b"[]"
            }
            None => false,
        },
    }
}

/// Checks whether a leaf path matches a map group leaf (`map_group_of`).
pub fn path_matches_map_group(path: Option<&[u8]>, key: Option<&[u8]>) -> bool {
    let Some(p) = path else {
        return false;
    };
    let Some(dot_idx) = p.iter().position(|&b| b == b'.') else {
        return false;
    };
    let rest = &p[dot_idx + 1..];
    match key {
        None => rest == b"*",
        Some(k) => rest.len() == k.len() + 2 && &rest[..k.len()] == k && &rest[k.len()..] == b".*",
    }
}

/// Checks whether a leaf path matches a recordset member name (`sift_agg_unnest_member_leaf`).
pub fn path_matches_member_leaf(path: Option<&[u8]>, name: &[u8]) -> bool {
    if name.contains(&b'#') {
        return false;
    }
    let Some(p) = path else {
        return false;
    };
    let tail = match p.iter().rposition(|&b| b == b'.') {
        Some(i) => &p[i + 1..],
        None => p,
    };
    tail == name
}

/// Checks whether `path` contains `"#key"`.
#[inline]
pub fn path_has_hash_key(path: Option<&[u8]>) -> bool {
    let Some(p) = path else {
        return false;
    };
    p.windows(4).any(|w| w == b"#key")
}

/// Checks whether `path` ends with `"#present"` and has length > 8 (`sift_col_def_is_present`).
#[inline]
pub fn path_is_present(path: Option<&[u8]>) -> bool {
    let Some(p) = path else {
        return false;
    };
    p.len() > 8 && &p[p.len() - 8..] == b"#present"
}

/// Maps `date_trunc` unit name (ASCII case-insensitive) to `SiftMonthUnit`.
pub fn month_unit_by_name(name: &[u8]) -> Option<u32> {
    if name.eq_ignore_ascii_case(b"day") {
        Some(SIFT_MUNIT_DAY)
    } else if name.eq_ignore_ascii_case(b"week") {
        Some(SIFT_MUNIT_WEEK)
    } else if name.eq_ignore_ascii_case(b"month") {
        Some(SIFT_MUNIT_MONTH)
    } else if name.eq_ignore_ascii_case(b"quarter") {
        Some(SIFT_MUNIT_QUARTER)
    } else if name.eq_ignore_ascii_case(b"year") {
        Some(SIFT_MUNIT_YEAR)
    } else {
        None
    }
}

/// Checks whether an `EXTRACT`/`date_part`/`date_trunc` unit is month-invariant (`extract_unit_month_inv`).
pub fn extract_unit_month_inv(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"month")
        || name.eq_ignore_ascii_case(b"quarter")
        || name.eq_ignore_ascii_case(b"year")
        || name.eq_ignore_ascii_case(b"decade")
        || name.eq_ignore_ascii_case(b"century")
        || name.eq_ignore_ascii_case(b"millennium")
}

/// Returns whether PostgreSQL `DateADT` `d` (days since 2000-01-01) is the 1st of a month.
pub const fn date_is_month_start(d: i32) -> bool {
    if d == PG_DATE_MIN_FINITE || d == PG_DATE_MAX_FINITE {
        return false;
    }
    // Convert PG DateADT (2000-01-01 = 0) to Howard Hinnant civil date (1970-01-01 = 0, +10957 days).
    let z = (d as i64) + 10957 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    day == 1
}

/// Checks `input_of_joins`: true when every dimension preserves the dim side.
pub fn unnest_input_of_joins(dim_modes: &[u32]) -> bool {
    dim_modes.iter().all(|&m| matches!(m, 6 | 7 | 10 | 11))
}

/// Encodes `SiftWinFrame` flags into the `fbits` integer stored in `PRIV_INTS[7]` (`window.c`).
#[inline]
pub const fn win_encode_frame_bits(
    has_frame: bool,
    mode: u32,
    start_kind: u32,
    end_kind: u32,
    exclude: u32,
) -> i32 {
    (if has_frame { 1 } else { 0 })
        | ((mode as i32) << 1)
        | ((start_kind as i32) << 3)
        | ((end_kind as i32) << 6)
        | ((exclude as i32) << 9)
}

/// Decodes `fbits` into `(has_frame, mode, start_kind, end_kind, exclude)` (`window.c`).
#[inline]
pub const fn win_decode_frame_bits(fbits: i32) -> (bool, u32, u32, u32, u32) {
    (
        (fbits & 1) != 0,
        ((fbits >> 1) & 3) as u32,
        ((fbits >> 3) & 7) as u32,
        ((fbits >> 6) & 7) as u32,
        ((fbits >> 9) & 3) as u32,
    )
}

#[derive(Debug)]
pub struct WinFinishTotalCostArgs {
    pub base_total: f64,
    pub out_rows: f64,
    pub rel_rows: f64,
    pub n_funcs: i32,
    pub n_quals: i32,
    pub part_mode: i32,
    pub n_ord: i32,
    pub whole_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
}
/// Computes `window_finish` total cost (`src/agg/win/window.c`).
#[inline]
pub fn win_finish_total_cost(
    WinFinishTotalCostArgs {
        base_total,
        out_rows,
        rel_rows,
        n_funcs,
        n_quals,
        part_mode,
        n_ord,
        whole_cost,
        cpu_tuple_cost,
        cpu_operator_cost,
    }: WinFinishTotalCostArgs,
) -> f64 {
    let mut total = base_total
        + cpu_tuple_cost * out_rows
        + cpu_operator_cost * rel_rows * ((n_funcs + n_quals) as f64);
    if part_mode != 0 {
        total += cpu_operator_cost * rel_rows * 2.0 * ((1 + n_ord) as f64);
    }
    if part_mode == 2 {
        total += cpu_operator_cost * rel_rows * 4.0;
    }
    total + whole_cost
}

/// Candidate scalar OIDs probed by `sift_agg_leaf_oid`.
pub const LEAF_HELD_OIDS: [u32; 5] = [TEXTOID, INT2OID, INT4OID, INT8OID, FLOAT8OID];
