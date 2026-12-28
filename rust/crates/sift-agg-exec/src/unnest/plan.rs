//! Safe Rust helpers for unnest month shifting, Top-N winner batch ordering, and
//! parallel distinct direct-table eligibility (`#![forbid(unsafe_code)]`).
//!
//! Replaces stateful/algorithmic C logic in:
//! - `src/agg/unnest/month_shift.c`
//! - `src/agg/topn/win_batch.c`
//! - `src/agg/par/threads_pg_ext.c`

use sift_abi::agg::SAGG_AVG;
use sift_abi::agg::SAGG_C_BOOL;
use sift_abi::agg::SAGG_C_F64;
use sift_abi::agg::SAGG_C_I32;
use sift_abi::agg::SAGG_C_I64;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::agg::SAGG_COUNT;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_abi::agg::SAGG_COUNT_ROWS;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_abi::agg::SAGG_GROUPING;
use sift_abi::agg::SAGG_MAX;
use sift_abi::agg::SAGG_MIN;
use sift_abi::agg::SAGG_SUM;
use sift_abi::calendar::floor_div;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::VARCHAROID;
pub const MUNIT_QUARTER: u32 = 1;
pub const MUNIT_YEAR: u32 = 2;
pub const MUNIT_DAY: u32 = 3;
pub const MUNIT_WEEK: u32 = 4;

/// Stride constants matching `src/core/runtime.h`.
pub const DATEBIN_DAY: i64 = 86_400_000_000;
pub const DATEBIN_MONTH: i64 = -1;
pub const DATEBIN_WEEK: i64 = -2;
pub const DATEBIN_QUARTER: i64 = -3;
pub const DATEBIN_YEAR: i64 = -4;

/// Date bounds matching `agg/win/datebin.h`.
pub(crate) const DATEBIN_MONTH_DAY_MIN: i32 = -2_451_000;
pub(crate) const DATEBIN_MONTH_DAY_MAX: i32 = 106_751_000;

/// Maps `SiftMonthUnit` to its calendar stride constant (`sift_agg_month_unit_stride`).
#[inline]
#[must_use]
pub const fn month_unit_stride(unit: u32) -> i64 {
    match unit {
        MUNIT_DAY => DATEBIN_DAY,
        MUNIT_WEEK => DATEBIN_WEEK,
        MUNIT_QUARTER => DATEBIN_QUARTER,
        MUNIT_YEAR => DATEBIN_YEAR,
        _ => DATEBIN_MONTH,
    }
}

/// Validates an interval for shifted-date preagg evaluation (`sift_agg_shift_interval_ok`).
#[inline]
#[must_use]
pub const fn shift_interval_ok(is_finite: bool, time: i64, day: i32, month: i32) -> bool {
    is_finite
        && time == 0
        && month >= -12_000
        && month <= 12_000
        && day >= -365_000
        && day <= 365_000
}

/// Converts a PostgreSQL `DateADT` (days since 2000-01-01) to proleptic Gregorian `(year, month, day)`.
#[inline]
#[must_use]
pub const fn pg_day_to_ymd(day: i32) -> (i64, i32, i32) {
    let z = (day as i64) + 10_957 + 719_468;
    let era = floor_div(z, 146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dom = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m as i32, dom as i32)
}

/// Converts proleptic Gregorian `(year, month, day)` to PostgreSQL `DateADT` (days since 2000-01-01).
#[inline]
#[must_use]
pub const fn ymd_to_pg_day(mut y: i64, m: i32, d: i32) -> i64 {
    if m <= 2 {
        y -= 1;
    }
    let era = floor_div(y, 400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + (d as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468 - 10_957
}

/// Applies PostgreSQL's `date + interval` month+day shift with end-of-month clamping
/// (`sift_agg_shift_date`).
#[must_use]
pub const fn shift_date(d0: i32, is_finite: bool, time: i64, day: i32, month: i32) -> Option<i32> {
    const MDAYS: [[i32; 12]; 2] = [
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31],
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31],
    ];
    if d0 < DATEBIN_MONTH_DAY_MIN
        || d0 > DATEBIN_MONTH_DAY_MAX
        || !shift_interval_ok(is_finite, time, day, month)
    {
        return None;
    }
    let res = if month == 0 {
        (d0 as i64) + (day as i64)
    } else {
        let (y, m, mut dom) = pg_day_to_ymd(d0);
        let total_m = (y - 2000) * 12 + ((m - 1) as i64) + (month as i64);
        let y2 = 2000 + floor_div(total_m, 12);
        let m2 = (total_m - (y2 - 2000) * 12) as i32 + 1;
        if y2 < -4712 || y2 > 294_275 {
            return None;
        }
        let leap = if y2 % 4 == 0 && (y2 % 100 != 0 || y2 % 400 == 0) {
            1usize
        } else {
            0usize
        };
        let maxd = MDAYS[leap][(m2 - 1) as usize];
        if dom > maxd {
            dom = maxd;
        }
        ymd_to_pg_day(y2, m2, dom) + (day as i64)
    };
    if res < (DATEBIN_MONTH_DAY_MIN as i64) || res > (DATEBIN_MONTH_DAY_MAX as i64) {
        return None;
    }
    Some(res as i32)
}

/// Block-ordered heap fetch entry matching `WinOrd` (`src/agg/topn/win_batch.c`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WinOrdItem {
    pub src: u32,
    pub tid: u64,
    pub pos: i32,
}
const _: () = assert!(size_of::<WinOrdItem>() == 24);

/// Sorts Top-N winner fetch descriptors by `(src, tid, pos)` for sequential heap I/O.
pub fn sort_win_ord(items: &mut [WinOrdItem]) {
    sift_host::sort::sort_unstable_by(&mut items[..], &mut |a, b| {
        a.src
            .cmp(&b.src)
            .then_with(|| a.tid.cmp(&b.tid))
            .then_with(|| a.pos.cmp(&b.pos))
    });
}

/// Computes the direct-indexed slot count for single-int-key parallel `COUNT(DISTINCT)`
/// when the column zone range is non-null and fits the worker state budget
/// (`src/agg/par/threads_pg_ext.c`).
#[must_use]
pub const fn par_distinct_direct_slots(
    lo: i64,
    hi: i64,
    has_null: bool,
    state_cap: u64,
    key_head_words: u64,
    nsum: u32,
    nmm: u32,
) -> Option<u32> {
    if has_null || hi < lo {
        return None;
    }
    let rec_bytes = (key_head_words + 3 + (nsum as u64) + 3 * (nmm as u64)) * 8;
    if rec_bytes == 0 {
        return None;
    }
    let cap_limit = (state_cap / 4) / rec_bytes;
    let max_span = if (1u64 << 16) < cap_limit {
        1u64 << 16
    } else {
        cap_limit
    };
    let span = (hi as u64).wrapping_sub(lo as u64);
    if span < max_span {
        Some((span + 1) as u32)
    } else {
        None
    }
}

pub const COLK_SCALAR: u32 = 1;
pub const COLD_LOSSY: u32 = 0x0001;
pub const COLD_ASTEXT: u32 = 0x0002;
pub const COLS_INT: u32 = 1;
pub(crate) const COLS_F4: u32 = 2;
pub const COLS_F8: u32 = 3;
pub const COLS_STR: u32 = 4;
pub const COLT_BOOL: u32 = 1;
pub(crate) const COLT_INT2: u32 = 2;
pub const COLT_INT4: u32 = 3;
pub(crate) const COLT_INT8: u32 = 4;
pub(crate) const COLT_FLOAT4: u32 = 5;
pub const COLT_FLOAT8: u32 = 6;
pub const COLT_TEXT: u32 = 8;

pub const SAGG_SRC_ATTR: u32 = 0;
pub const SAGG_SRC_ELEM: u32 = 2;

pub const SAGG_E_EACH: u32 = 7;
pub(crate) const SAGG_E_EACH_TEXT: u32 = 8;

pub const SAGG_J_INNER_EQUI: u32 = 1;
pub const SAGG_J_LEFT_EQUI: u32 = 2;
pub(crate) const SAGG_J_SEMI_EQUI: u32 = 3;
pub const SAGG_J_RANGE_SMALL: u32 = 5;

pub(crate) const SIFT_AGG_XFLAG_VATT: i32 = 3 << 12;
pub(crate) const SIFT_AGG_XTESTS: i32 = sift_abi::agg::MAX_UNNEST_TESTS as i32;

/// Checks whether a scalar column leaf holds values of `(typid, typmod)` (`sift_agg_leaf_holds`).
#[inline]
#[must_use]
pub const fn leaf_holds_type(
    typid: u32,
    typmod: i32,
    kind: u32,
    lane: i32,
    flags: u32,
    store: u32,
    col_type: u32,
) -> bool {
    if typmod != -1
        || kind != COLK_SCALAR
        || lane != 0
        || (flags & COLD_LOSSY) != 0
        || ((flags & COLD_ASTEXT) != 0 && typid != TEXTOID && typid != VARCHAROID)
    {
        return false;
    }
    match typid {
        TEXTOID | VARCHAROID => store == COLS_STR && col_type == COLT_TEXT,
        BOOLOID => store == COLS_INT && col_type == COLT_BOOL,
        INT2OID => store == COLS_INT && col_type == COLT_INT2,
        INT4OID => store == COLS_INT && col_type == COLT_INT4,
        INT8OID => store == COLS_INT && col_type == COLT_INT8,
        FLOAT4OID => store == COLS_F4 && col_type == COLT_FLOAT4,
        FLOAT8OID => store == COLS_F8 && col_type == COLT_FLOAT8,
        _ => false,
    }
}

/// Returns the scalar SQL type OID that holds the values of a leaf as stored (`leaf_type`), or `0`.
#[inline]
#[must_use]
pub const fn leaf_stored_type(kind: u32, lane: i32, flags: u32, store: u32, col_type: u32) -> u32 {
    const CANDIDATES: [u32; 6] = [TEXTOID, INT2OID, INT4OID, INT8OID, BOOLOID, FLOAT8OID];
    let mut i = 0usize;
    while i < CANDIDATES.len() {
        let oid = CANDIDATES[i];
        if leaf_holds_type(oid, -1, kind, lane, flags, store, col_type) {
            return oid;
        }
        i += 1;
    }
    0
}

/// Returns whether a column is an unnest test flag (`sift_agg_col_is_flag`).
#[inline]
#[must_use]
pub(crate) const fn cells_col_is_flag(src: u32, derive: i32, jleaf: i32, attno: i32) -> bool {
    src == SAGG_SRC_ATTR
        && derive == 0
        && jleaf == 0
        && attno >= SIFT_AGG_XFLAG_VATT
        && attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS
}

#[derive(Debug)]
pub struct CellsAggOkArgs {
    pub kind: u32,
    pub nxcols: i32,
    pub arg_src: u32,
    pub arg_derive: i32,
    pub arg_scale: i32,
    pub arg_jleaf: i32,
    pub arg_jtype: bool,
    pub arg_jsonb_cast: bool,
    pub arg_jmember: i32,
    pub arg_jint: bool,
    pub cls: u32,
    pub has_ext: bool,
    pub elem_fn: u32,
    pub allow_f2: bool,
    pub exact_float: bool,
}
/// Checks whether an aggregate call is supported by element-cube cells (`sift_agg_cells_agg_ok`).
#[must_use]
pub const fn cells_agg_ok(
    CellsAggOkArgs {
        kind,
        nxcols,
        arg_src,
        arg_derive,
        arg_scale,
        arg_jleaf,
        arg_jtype,
        arg_jsonb_cast,
        arg_jmember,
        arg_jint,
        cls,
        has_ext,
        elem_fn,
        allow_f2,
        exact_float,
    }: CellsAggOkArgs,
) -> bool {
    if nxcols != 0 || arg_derive > 0 {
        return false;
    }
    if kind == SAGG_COUNT_STAR {
        return true;
    }
    if allow_f2 && kind == SAGG_GROUPING {
        return true;
    }
    if kind == SAGG_COUNT_ROWS {
        return has_ext && (elem_fn == SAGG_E_EACH || elem_fn == SAGG_E_EACH_TEXT);
    }
    if kind == SAGG_COUNT_DISTINCT {
        let ok_cls = cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT;
        if arg_src == SAGG_SRC_ELEM {
            return ok_cls;
        }
        return arg_src == SAGG_SRC_ATTR
            && arg_scale == 0
            && (arg_jleaf == 0 || cls == SAGG_C_TEXT)
            && !arg_jtype
            && !arg_jsonb_cast
            && arg_jmember == 0
            && !arg_jint
            && ok_cls;
    }
    if arg_src != SAGG_SRC_ELEM {
        return false;
    }
    if kind == SAGG_COUNT {
        return true;
    }
    if exact_float && cls == SAGG_C_F64 && (kind == SAGG_SUM || kind == SAGG_AVG) {
        return false;
    }
    matches!(kind, SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX)
        && matches!(cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_F64)
}

#[derive(Debug)]
pub struct CellsAttrColOkArgs {
    pub src: u32,
    pub derive: i32,
    pub attno: i32,
    pub scale: i32,
    pub jleaf: i32,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jmember: i32,
    pub jint: bool,
    pub typid: u32,
    pub cls: u32,
    pub is_native: bool,
    pub allow_bool: bool,
}
/// Checks `attr_key_ok` / `sift_agg_cells_attr_input_ok` in `src/agg/unnest/cells.c`.
#[inline]
#[must_use]
pub const fn cells_attr_col_ok(
    CellsAttrColOkArgs {
        src,
        derive,
        attno,
        scale,
        jleaf,
        jtype,
        jsonb_cast,
        jmember,
        jint,
        typid,
        cls,
        is_native,
        allow_bool,
    }: CellsAttrColOkArgs,
) -> bool {
    if derive != 0
        || src != SAGG_SRC_ATTR
        || attno <= 0
        || scale != 0
        || jtype
        || jsonb_cast
        || jmember != 0
        || jint
        || cells_col_is_flag(src, derive, jleaf, attno)
    {
        return false;
    }
    if allow_bool {
        if jleaf > 0 {
            return typid == TEXTOID;
        }
        is_native
            && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT)
    } else {
        (jleaf == 0 || cls == SAGG_C_TEXT)
            && is_native
            && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT)
    }
}

/// Summary of one `SiftAggXDim` for `sift_agg_cells_filter_dims` / `filter_dims_f2`.
#[derive(Copy, Clone, Debug)]
pub struct CellsDimMeta {
    pub mode: u32,
    pub first_row: bool,
    pub probed: bool,
    pub has_on: bool,
    pub nkeys: usize,
    pub npay: i32,
    pub null_safe: u32,
    pub fsrc: [u32; 8],
    pub fatt: [i32; 8],
    pub fslot: [i32; 8],
    pub kx: [i32; 8],
    pub ftype_base: [u32; 8],
    pub ktype_base: [u32; 8],
}

#[inline]
const fn lookup_key_type_ok(base_oid: u32) -> bool {
    matches!(base_oid, INT2OID | INT4OID | INT8OID)
}

#[inline]
const fn kdim_attr_type_ok(base_oid: u32) -> bool {
    lookup_key_type_ok(base_oid) || base_oid == TEXTOID || base_oid == VARCHAROID
}

#[inline]
const fn kdim_elem0_key_ok(d: &CellsDimMeta, k: usize) -> bool {
    d.kx[k] == 0
        && d.fsrc[k] == SAGG_SRC_ELEM
        && d.fslot[k] == 0
        && d.ftype_base[k] == TEXTOID
        && (d.ktype_base[k] == TEXTOID || d.ktype_base[k] == VARCHAROID)
}

#[inline]
const fn kdim_attr_key_ok(d: &CellsDimMeta, k: usize) -> bool {
    d.kx[k] == 0
        && d.fsrc[k] == SAGG_SRC_ATTR
        && d.fatt[k] > 0
        && kdim_attr_type_ok(d.ftype_base[k])
        && kdim_attr_type_ok(d.ktype_base[k])
}

/// Validates `sift_agg_cells_filter_dims` over `dims`.
#[must_use]
pub fn cells_filter_dims_ok(dims: &[CellsDimMeta]) -> bool {
    let mut has_range = false;
    for d in dims {
        if d.first_row
            || d.probed
            || d.nkeys != 1
            || d.fsrc[0] != SAGG_SRC_ATTR
            || d.kx[0] != 0
            || d.has_on
        {
            return false;
        }
        if d.mode == SAGG_J_RANGE_SMALL {
            if has_range || d.fatt[0] <= 0 {
                return false;
            }
            has_range = true;
        } else if (d.mode != SAGG_J_INNER_EQUI && d.mode != SAGG_J_SEMI_EQUI) || d.npay != 0 {
            return false;
        }
    }
    true
}

/// Validates `filter_dims_f2` over `dims`, returning `Some((ldim, kdim))` when eligible.
#[must_use]
pub fn cells_filter_dims_f2_ok(dims: &[CellsDimMeta]) -> Option<(i32, i32)> {
    let mut has_range = false;
    let mut ldim = -1i32;
    let mut kdim = -1i32;
    for (idx, d) in dims.iter().enumerate() {
        if d.first_row || d.probed || d.has_on {
            return None;
        }
        if d.mode == SAGG_J_LEFT_EQUI && d.npay > 0 && d.null_safe == 0 {
            if kdim >= 0 {
                return None;
            }
            let ok = match d.nkeys {
                1 => kdim_elem0_key_ok(d, 0),
                2 => {
                    (kdim_elem0_key_ok(d, 0) && kdim_attr_key_ok(d, 1))
                        || (kdim_elem0_key_ok(d, 1) && kdim_attr_key_ok(d, 0))
                }
                _ => false,
            };
            if !ok {
                return None;
            }
            kdim = idx as i32;
            continue;
        }
        if d.nkeys < 1 || d.fsrc[0] != SAGG_SRC_ATTR || d.kx[0] != 0 {
            return None;
        }
        if d.nkeys > 1 {
            if (d.mode != SAGG_J_INNER_EQUI && d.mode != SAGG_J_SEMI_EQUI)
                || d.fatt[0] <= 0
                || !lookup_key_type_ok(d.ftype_base[0])
            {
                return None;
            }
            for k in 1..d.nkeys {
                if d.fsrc[k] != SAGG_SRC_ATTR
                    || d.kx[k] != 0
                    || d.fatt[k] != d.fatt[0]
                    || d.ftype_base[k] != d.ftype_base[0]
                    || d.ktype_base[k] != d.ktype_base[0]
                {
                    return None;
                }
            }
        }
        if d.mode == SAGG_J_RANGE_SMALL {
            if has_range || d.fatt[0] <= 0 {
                return None;
            }
            has_range = true;
        } else if d.mode == SAGG_J_INNER_EQUI && d.npay > 0 {
            if ldim >= 0 || d.fatt[0] <= 0 || !lookup_key_type_ok(d.ftype_base[0]) {
                return None;
            }
            ldim = idx as i32;
        } else if (d.mode != SAGG_J_INNER_EQUI && d.mode != SAGG_J_SEMI_EQUI) || d.npay != 0 {
            return None;
        }
    }
    Some((ldim, kdim))
}

/// Validates `sift_agg_two_fact_probe` (`src/agg/unnest/cells_two_dead.c`).
#[must_use]
pub fn two_fact_probe_ok(
    nkeys: usize,
    fsrc: &[u32],
    kx: &[i32],
    fatt: &[i32],
    ftype: &[u32],
    repeated: bool,
) -> bool {
    if nkeys == 0 || (!repeated && nkeys != 1) {
        return false;
    }
    for k in 0..nkeys {
        if fsrc[k] != SAGG_SRC_ATTR || kx[k] != 0 || fatt[k] != fatt[0] || ftype[k] != ftype[0] {
            return false;
        }
    }
    true
}
