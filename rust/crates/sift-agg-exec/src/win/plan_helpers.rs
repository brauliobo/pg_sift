//! Safe Rust window function, Winx, and frame-option planning helpers
//! (`src/agg/win/{func,x_glue,frame_plan,runner}.c`).

use crate::win::frame_math::FrameDesc;
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};
use sift_abi::pg::{
    DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

// SiftVecType codes (`src/agg/vec.h`)

// SiftWinFuncKind codes (`src/agg/window.h`)
const SWIN_ROW_NUMBER: u32 = 0;
const SWIN_RANK: u32 = 1;
const SWIN_DENSE_RANK: u32 = 2;
const SWIN_LAG: u32 = 3;
const SWIN_LEAD: u32 = 4;
const SWIN_FIRST_VALUE: u32 = 5;
const SWIN_LAST_VALUE: u32 = 6;
const SWIN_NTH_VALUE: u32 = 7;
const SWIN_NTILE: u32 = 8;
const SWIN_PERCENT_RANK: u32 = 9;
const SWIN_CUME_DIST: u32 = 10;
const SWIN_COUNT_STAR: u32 = 11;
const SWIN_COUNT: u32 = 12;
const SWIN_SUM: u32 = 13;
const SWIN_AVG: u32 = 14;

// SiftWinxKind codes (`src/agg/win/datebin.h`)
const SWX_ROW_NUMBER: u32 = 0;
const SWX_RANK: u32 = 1;
const SWX_DENSE_RANK: u32 = 2;
const SWX_COUNT_STAR: u32 = 3;
const SWX_COUNT: u32 = 4;
const SWX_SUM: u32 = 5;
const SWX_AVG: u32 = 6;
const SWX_MIN: u32 = 7;
const SWX_MAX: u32 = 8;
const SWX_LAG: u32 = 9;
const SWX_LEAD: u32 = 10;
const SWX_FIRST_VALUE: u32 = 11;
const SWX_VAR_POP: u32 = 12;
const SWX_VAR_SAMP: u32 = 13;
const SWX_STDDEV_POP: u32 = 14;
const SWX_STDDEV_SAMP: u32 = 15;

// PG 18 FRAMEOPTION_* flags (`nodes/parsenodes.h`)
const FRAMEOPTION_RANGE: i32 = 0x00002;
const FRAMEOPTION_ROWS: i32 = 0x00004;
const FRAMEOPTION_GROUPS: i32 = 0x00008;
const FRAMEOPTION_START_UNBOUNDED_PRECEDING: i32 = 0x00020;
const FRAMEOPTION_END_UNBOUNDED_PRECEDING: i32 = 0x00040;
const FRAMEOPTION_START_UNBOUNDED_FOLLOWING: i32 = 0x00080;
const FRAMEOPTION_END_UNBOUNDED_FOLLOWING: i32 = 0x00100;
const FRAMEOPTION_START_CURRENT_ROW: i32 = 0x00200;
const FRAMEOPTION_END_CURRENT_ROW: i32 = 0x00400;
const FRAMEOPTION_START_OFFSET_PRECEDING: i32 = 0x00800;
const FRAMEOPTION_END_OFFSET_PRECEDING: i32 = 0x01000;
const FRAMEOPTION_START_OFFSET_FOLLOWING: i32 = 0x02000;
const FRAMEOPTION_END_OFFSET_FOLLOWING: i32 = 0x04000;
const FRAMEOPTION_EXCLUDE_CURRENT_ROW: i32 = 0x08000;
const FRAMEOPTION_EXCLUDE_GROUP: i32 = 0x10000;
const FRAMEOPTION_EXCLUDE_TIES: i32 = 0x20000;

// SiftWinBoundKind / FrameMode / ExclMode codes (`src/agg/window.h`)
const SWIN_BND_UNBOUNDED_PRECEDING: u32 = 0;
const SWIN_BND_OFFSET_PRECEDING: u32 = 1;
const SWIN_BND_CURRENT_ROW: u32 = 2;
const SWIN_BND_OFFSET_FOLLOWING: u32 = 3;
const SWIN_BND_UNBOUNDED_FOLLOWING: u32 = 4;

const SWIN_FRAME_RANGE: u32 = 0;
const SWIN_FRAME_ROWS: u32 = 1;
const SWIN_FRAME_GROUPS: u32 = 2;

const SWIN_EXCL_NONE: u32 = 0;
const SWIN_EXCL_CURRENT_ROW: u32 = 1;
const SWIN_EXCL_GROUP: u32 = 2;
const SWIN_EXCL_TIES: u32 = 3;

/// Returns whether a `SiftWinFuncKind` accepts value/text/datum/numeric arguments.
#[inline]
pub const fn win_func_is_value_kind(kind: u32) -> bool {
    matches!(
        kind,
        SWIN_FIRST_VALUE | SWIN_LAST_VALUE | SWIN_NTH_VALUE | SWIN_LAG | SWIN_LEAD | SWIN_COUNT
    )
}

/// Returns whether `vec_type` is accepted as argument for `kind`.
#[inline]
pub const fn win_func_arg_vec_ok(kind: u32, vec_type: u32) -> bool {
    if matches!(vec_type, SVEC_I32 | SVEC_I64 | SVEC_F64) {
        return true;
    }
    win_func_is_value_kind(kind)
        && matches!(
            vec_type,
            SVEC_BOOL | SVEC_STRVIEW | SVEC_DATUM | SVEC_NUM64 | SVEC_NUM128
        )
}

/// Returns the output `SiftVecType` for a `SiftWinFuncSpec` (`sift_win_result_type`).
#[inline]
pub const fn win_result_vec_type(kind: u32, arg_type: u32) -> u32 {
    match kind {
        SWIN_ROW_NUMBER | SWIN_RANK | SWIN_DENSE_RANK | SWIN_NTILE | SWIN_COUNT_STAR
        | SWIN_COUNT => SVEC_I64,
        SWIN_PERCENT_RANK | SWIN_CUME_DIST => SVEC_F64,
        SWIN_SUM | SWIN_AVG => {
            if arg_type == SVEC_F64 {
                SVEC_F64
            } else {
                SVEC_NUM128
            }
        }
        _ => arg_type,
    }
}

/// Zone entry for `sift_win_tail_tie_first`.
#[derive(Clone, Copy, Debug)]
pub struct WinZoneEntry {
    pub max: i64,
    pub has_null: bool,
}

/// Binary searches the first granule that can hold a row of the tail tie run (`sift_win_tail_tie_first`).
pub fn win_tail_tie_first(zones: &[WinZoneEntry]) -> u32 {
    let n = zones.len();
    if n <= 1 {
        return 0;
    }
    let mut lo = 0usize;
    let mut hi = n - 1;
    let last = zones[n - 1];
    if last.has_null {
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if zones[mid].has_null {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        return lo as u32;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if zones[mid].max >= last.max {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo as u32
}

/// Maps a `pg_catalog` window function name to `SiftWinxKind` (`x_glue.c`).
pub fn winx_kind_by_name(name: &[u8]) -> Option<u32> {
    match name {
        b"row_number" => Some(SWX_ROW_NUMBER),
        b"rank" => Some(SWX_RANK),
        b"dense_rank" => Some(SWX_DENSE_RANK),
        b"count" => Some(SWX_COUNT),
        b"sum" => Some(SWX_SUM),
        b"avg" => Some(SWX_AVG),
        b"min" => Some(SWX_MIN),
        b"max" => Some(SWX_MAX),
        b"lag" => Some(SWX_LAG),
        b"lead" => Some(SWX_LEAD),
        b"first_value" => Some(SWX_FIRST_VALUE),
        b"var_pop" => Some(SWX_VAR_POP),
        b"var_samp" | b"variance" => Some(SWX_VAR_SAMP),
        b"stddev_pop" => Some(SWX_STDDEV_POP),
        b"stddev_samp" | b"stddev" => Some(SWX_STDDEV_SAMP),
        _ => None,
    }
}

/// Returns PostgreSQL result OID for a `SiftWinxKind` over `arg_oid`.
#[inline]
pub const fn winx_result_oid(kind: u32, arg_oid: u32) -> u32 {
    match kind {
        SWX_ROW_NUMBER | SWX_RANK | SWX_DENSE_RANK | SWX_COUNT_STAR | SWX_COUNT => INT8OID,
        SWX_SUM => {
            if arg_oid == INT4OID {
                INT8OID
            } else if arg_oid == FLOAT8OID {
                FLOAT8OID
            } else {
                NUMERICOID
            }
        }
        SWX_AVG | SWX_VAR_POP | SWX_VAR_SAMP | SWX_STDDEV_POP | SWX_STDDEV_SAMP => {
            if arg_oid == FLOAT8OID {
                FLOAT8OID
            } else {
                NUMERICOID
            }
        }
        _ => arg_oid,
    }
}

/// Returns whether `oid` is valid for Winx numeric aggregates (`arg_oid_ok`).
#[inline]
pub const fn winx_arg_oid_ok(oid: u32) -> bool {
    matches!(oid, INT4OID | INT8OID | FLOAT8OID | NUMERICOID)
}

/// Returns whether `oid` is valid for Winx cell functions (`value_oid_ok`).
#[inline]
pub const fn winx_value_oid_ok(oid: u32) -> bool {
    winx_arg_oid_ok(oid) || matches!(oid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}

/// Computes `10^e` as `i64` (`int64_pow10`).
#[inline]
pub const fn winx_pow10(mut e: i32) -> i64 {
    let mut p = 1i64;
    while e > 0 {
        p = p.wrapping_mul(10);
        e -= 1;
    }
    p
}

/// Returns whether `SiftWinxSpec` results are order-free (`sift_agg_winx_order_free`).
pub fn winx_order_free(range_frame: bool, func_kinds: &[u32]) -> bool {
    for &k in func_kinds {
        let range_agg = range_frame
            && k >= SWX_COUNT_STAR
            && !matches!(k, SWX_LAG | SWX_LEAD | SWX_FIRST_VALUE);
        if !range_agg && k != SWX_RANK && k != SWX_DENSE_RANK {
            return false;
        }
    }
    true
}

/// Parses PG `WindowClause.frameOptions` into `(range, has_frame, FrameDesc)` (`sift_agg_win_frame`).
pub fn win_parse_frame_options(
    opts: i32,
    has_start_node: bool,
    start_const_ok: bool,
    start_const_val: i64,
    has_end_node: bool,
    end_const_ok: bool,
    end_const_val: i64,
) -> Option<(i32, bool, FrameDesc)> {
    let excl =
        FRAMEOPTION_EXCLUDE_CURRENT_ROW | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES;
    let offs = FRAMEOPTION_START_OFFSET_PRECEDING
        | FRAMEOPTION_START_OFFSET_FOLLOWING
        | FRAMEOPTION_END_OFFSET_PRECEDING
        | FRAMEOPTION_END_OFFSET_FOLLOWING;
    let range = i32::from((opts & FRAMEOPTION_RANGE) != 0);

    if (opts & (FRAMEOPTION_RANGE | FRAMEOPTION_ROWS)) != 0
        && (opts & FRAMEOPTION_START_UNBOUNDED_PRECEDING) != 0
        && (opts & FRAMEOPTION_END_CURRENT_ROW) != 0
        && (opts & excl) == 0
        && !has_start_node
        && !has_end_node
    {
        return Some((range, false, FrameDesc::default()));
    }
    if (opts & (FRAMEOPTION_RANGE | FRAMEOPTION_ROWS | FRAMEOPTION_GROUPS)) == 0
        || (range != 0 && ((opts & offs) != 0 || has_start_node || has_end_node))
    {
        return None;
    }
    let mode = if (opts & FRAMEOPTION_ROWS) != 0 {
        SWIN_FRAME_ROWS
    } else if (opts & FRAMEOPTION_GROUPS) != 0 {
        SWIN_FRAME_GROUPS
    } else {
        SWIN_FRAME_RANGE
    };
    let exclude = if (opts & FRAMEOPTION_EXCLUDE_CURRENT_ROW) != 0 {
        SWIN_EXCL_CURRENT_ROW
    } else if (opts & FRAMEOPTION_EXCLUDE_GROUP) != 0 {
        SWIN_EXCL_GROUP
    } else if (opts & FRAMEOPTION_EXCLUDE_TIES) != 0 {
        SWIN_EXCL_TIES
    } else {
        SWIN_EXCL_NONE
    };
    let (start_kind, start_off) = parse_bound(
        opts,
        FRAMEOPTION_START_UNBOUNDED_PRECEDING,
        FRAMEOPTION_START_CURRENT_ROW,
        FRAMEOPTION_START_UNBOUNDED_FOLLOWING,
        FRAMEOPTION_START_OFFSET_PRECEDING,
        FRAMEOPTION_START_OFFSET_FOLLOWING,
        start_const_ok,
        start_const_val,
    )?;
    let (end_kind, end_off) = parse_bound(
        opts,
        FRAMEOPTION_END_UNBOUNDED_PRECEDING,
        FRAMEOPTION_END_CURRENT_ROW,
        FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
        FRAMEOPTION_END_OFFSET_PRECEDING,
        FRAMEOPTION_END_OFFSET_FOLLOWING,
        end_const_ok,
        end_const_val,
    )?;
    Some((
        range,
        true,
        FrameDesc {
            mode,
            start_kind,
            end_kind,
            start_off,
            end_off,
            exclude,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn parse_bound(
    o: i32,
    unb_p: i32,
    cur: i32,
    unb_f: i32,
    off_p: i32,
    off_f: i32,
    const_ok: bool,
    const_val: i64,
) -> Option<(u32, i64)> {
    if (o & unb_p) != 0 {
        Some((SWIN_BND_UNBOUNDED_PRECEDING, 0))
    } else if (o & cur) != 0 {
        Some((SWIN_BND_CURRENT_ROW, 0))
    } else if (o & unb_f) != 0 {
        Some((SWIN_BND_UNBOUNDED_FOLLOWING, 0))
    } else if (o & (off_p | off_f)) != 0 {
        if !const_ok || const_val < 0 {
            return None;
        }
        let kind = if (o & off_p) != 0 {
            SWIN_BND_OFFSET_PRECEDING
        } else {
            SWIN_BND_OFFSET_FOLLOWING
        };
        Some((kind, const_val))
    } else {
        None
    }
}

/// Checks whether a window function name is compatible with a prefix ORDER BY (`wc_prefix_funcs_ok`).
pub fn win_prefix_func_ok(name: &[u8], rows_frame: bool) -> bool {
    if matches!(
        name,
        b"rank" | b"dense_rank" | b"percent_rank" | b"cume_dist"
    ) {
        return false;
    }
    rows_frame || matches!(name, b"row_number" | b"lag" | b"lead")
}

/// Checks `int_order_type` (`src/agg/topn/topn.c`).
#[inline]
pub const fn topn_int_order_type(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | FLOAT8OID
    )
}

/// Checks `table_key_type_ok` (`src/agg/topn/topn.c`).
#[inline]
pub const fn topn_table_key_type_ok(typid: u32) -> bool {
    use sift_abi::pg::{BPCHAROID, BYTEAOID, NAMEOID, TEXTOID, UUIDOID, VARCHAROID};

    matches!(
        typid,
        UUIDOID | BYTEAOID | TEXTOID | VARCHAROID | BPCHAROID | NAMEOID | NUMERICOID
    ) || topn_int_order_type(typid)
}

/// Checks `index_key_type_ok` (`src/agg/topn/topn.c`).
#[inline]
pub const fn topn_index_key_type_ok(typid: u32, vec_type: u32) -> bool {
    if typid == NUMERICOID {
        vec_type == SVEC_NUM64
    } else {
        vec_type == SVEC_STRVIEW || topn_int_order_type(typid)
    }
}
