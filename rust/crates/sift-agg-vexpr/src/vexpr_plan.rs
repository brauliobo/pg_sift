//! Safe expression-lowering planner, input column/mask resolution, operator &
//! function classification, constant decoding, and active-mask filter prep
//! moved out of `src/agg/vexpr.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use sift_vec::VEC_WORDS;

use crate::agg_root::agg_vec_type_decode;
use crate::arith::pow10_i64;
use crate::ext::lookup_extract_field;
use crate::ext::lookup_trunc_unit;

const PG_BOOLOID: u32 = 16;
const PG_INT8OID: u32 = 20;
const PG_INT2OID: u32 = 21;
const PG_INT4OID: u32 = 23;
const PG_TEXTOID: u32 = 25;
const PG_FLOAT4OID: u32 = 700;
const PG_FLOAT8OID: u32 = 701;
const PG_BPCHAROID: u32 = 1042;
const PG_VARCHAROID: u32 = 1043;
const PG_DATEOID: u32 = 1082;
const PG_TIMESTAMPOID: u32 = 1114;
const PG_TIMESTAMPTZOID: u32 = 1184;
const PG_NUMERICOID: u32 = 1700;

pub use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
    SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};

pub const SIFT_AGG_SCALE_DATUM: i16 = -1;

pub const SVX_CAST: u32 = 3;
pub const SVX_ADD: u32 = 4;
pub(crate) const SVX_SUB: u32 = 5;
pub(crate) const SVX_MUL: u32 = 6;
pub(crate) const SVX_DIV: u32 = 7;
pub const SVX_MOD: u32 = 8;
pub const SVX_NEG: u32 = 9;
pub const SVX_ABS: u32 = 10;
pub const SVX_CMP: u32 = 11;
pub const SVX_DATE_TRUNC: u32 = 22;
pub const SVX_EXTRACT: u32 = 23;

pub const VEXPR_FLAG_INT2: u16 = 8;
pub const VEXPR_FLAG_FLOAT4: u16 = 16;
pub const VEXPR_FLAG_EXPLICIT_TZ: u16 = 512;

pub const SPK_INT: u32 = 0;
pub const SPK_F64: u32 = 1;
pub const SPK_NUM: u32 = 3;
pub const SPK_WIDE: u32 = 4;

/// Expression type domain matching `Domain` in `src/agg/vexpr.c`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VexprDomain {
    None = 0,
    Int = 1,
    F64 = 2,
    Num = 3,
    Date = 4,
    Ts = 5,
    Tstz = 6,
    Text = 7,
}

#[inline]
pub const fn domain_of(base_oid: u32) -> VexprDomain {
    match base_oid {
        PG_INT2OID | PG_INT4OID | PG_INT8OID => VexprDomain::Int,
        PG_FLOAT4OID | PG_FLOAT8OID => VexprDomain::F64,
        PG_NUMERICOID => VexprDomain::Num,
        PG_DATEOID => VexprDomain::Date,
        PG_TIMESTAMPOID => VexprDomain::Ts,
        PG_TIMESTAMPTZOID => VexprDomain::Tstz,
        PG_TEXTOID | PG_VARCHAROID => VexprDomain::Text,
        _ => VexprDomain::None,
    }
}

#[inline]
pub(crate) const fn domain_is_arith(d: VexprDomain) -> bool {
    matches!(d, VexprDomain::Int | VexprDomain::F64 | VexprDomain::Num)
}

#[inline]
pub const fn agg_class_of(base_oid: u32) -> u32 {
    match base_oid {
        PG_INT2OID | PG_INT4OID | PG_DATEOID => SAGG_C_I32,
        PG_INT8OID | PG_TIMESTAMPOID | PG_TIMESTAMPTZOID | PG_NUMERICOID => SAGG_C_I64,
        PG_FLOAT4OID | PG_FLOAT8OID => SAGG_C_F64,
        PG_BOOLOID => SAGG_C_BOOL,
        PG_TEXTOID | PG_VARCHAROID | PG_BPCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}

/// Parses `=`/`<>`/`<`/`<=`/`>`/`>=` into `SiftCmpOp` (`0..=5`).
#[inline]
pub fn cmp_op_of(name: &str) -> Option<i32> {
    match name {
        "=" => Some(0),
        "<>" => Some(1),
        "<" => Some(2),
        "<=" => Some(3),
        ">" => Some(4),
        ">=" => Some(5),
        _ => None,
    }
}

/// Maps a table `attno` to the 0-based input column index (or `-1`).
#[inline]
pub fn input_col(is_table: bool, nkeys: i32, keys: &[i16], attno: i16) -> i32 {
    if attno <= 0 {
        return -1;
    }
    if is_table {
        return if i32::from(attno) <= nkeys {
            i32::from(attno) - 1
        } else {
            -1
        };
    }
    let nk = (nkeys.max(0) as usize).min(keys.len());
    for (i, &k) in keys.iter().enumerate().take(nk) {
        if k == attno {
            return i as i32;
        }
    }
    -1
}

/// Maps a 1-based input column number back to table `attno` (`sift_agg_input_attno`).
#[inline]
pub fn input_attno(is_table: bool, keys: &[i16], col: i32) -> i32 {
    if is_table {
        col
    } else if col >= 1 && ((col - 1) as usize) < keys.len() {
        i32::from(keys[(col - 1) as usize])
    } else {
        0
    }
}

/// Plans `value_vec` for `sift_agg_input_add_value`: returns `Some((vtype, prec, scale, cls))`
/// when a native vector holds the type, or `None` when callers must fall back to `SVEC_DATUM`.
#[inline]
pub fn plan_value_vec(base_oid: u32, typmod: i32) -> Option<(u32, i32, i16, u32)> {
    let cls = agg_class_of(base_oid);
    if let Some((vtype, prec, scale)) = agg_vec_type_decode(base_oid, typmod) {
        if vtype != SVEC_NUM128 {
            return Some((vtype, prec, scale, cls));
        }
        return None;
    }
    match cls {
        SAGG_C_TEXT => Some((SVEC_STRVIEW, 0, 0, cls)),
        SAGG_C_BOOL => Some((SVEC_BOOL, 0, 0, cls)),
        SAGG_C_F64 => Some((SVEC_F64, 0, 0, cls)),
        _ => None,
    }
}

/// Widens a 32-bit IEEE float preserving NaN sign and payload (`sift_f4_wide`).
#[inline]
pub fn f4_bits_to_f64(bits: u32) -> f64 {
    let f = f32::from_bits(bits);
    if !f.is_nan() {
        return f64::from(f);
    }
    let w = (u64::from(bits >> 31) << 63)
        | 0x7FF0_0000_0000_0000u64
        | (u64::from(bits & 0x7F_FFFF) << 29);
    f64::from_bits(w)
}

/// Decodes a PostgreSQL `Datum` constant for `sift_vexpr_const_set`.
/// Returns `(is_f64, i64_val, f64_val)`.
#[inline]
pub fn decode_const_datum(typid: u32, datum: u64) -> (bool, i64, f64) {
    match typid {
        PG_INT2OID => (false, i64::from(datum as i16), 0.0),
        PG_INT4OID | PG_DATEOID => (false, i64::from(datum as i32), 0.0),
        PG_FLOAT4OID => (true, 0, f4_bits_to_f64(datum as u32)),
        PG_FLOAT8OID => (true, 0, f64::from_bits(datum)),
        _ => (false, datum as i64, 0.0),
    }
}

/// Returns `10^scale` for `0 <= scale <= 18` (`numeric_const`), else `None`.
#[inline]
pub fn pow10_for_scale(scale: i32) -> Option<i64> {
    if !(0..=18).contains(&scale) {
        return None;
    }
    pow10_i64(scale as u32)
}

/// Lowering plan for `binary_node`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BinaryPlan {
    Reject,
    Cmp {
        cmp: i32,
        collid: u32,
        distinct: bool,
        is_num: bool,
    },
    Arith {
        kind: u32,
        flags: u16,
        is_num: bool,
    },
}

/// Plans a binary operator (`binary_node` in `src/agg/vexpr.c`).
pub fn plan_binary(
    name: &str,
    lt_base: u32,
    rt_base: u32,
    res_base: u32,
    input_collid: u32,
    distinct: bool,
) -> BinaryPlan {
    let dl = domain_of(lt_base);
    let dr = domain_of(rt_base);
    if lt_base != PG_BOOLOID && (dl == VexprDomain::None || dl != dr) {
        return BinaryPlan::Reject;
    }
    if let Some(cmp) = cmp_op_of(name) {
        let is_bool_l = lt_base == PG_BOOLOID;
        let is_bool_r = rt_base == PG_BOOLOID;
        if is_bool_l != is_bool_r || (is_bool_l && cmp != 0 && cmp != 1) {
            return BinaryPlan::Reject;
        }
        return BinaryPlan::Cmp {
            cmp,
            collid: if dl == VexprDomain::Text {
                input_collid
            } else {
                0
            },
            distinct,
            is_num: dl == VexprDomain::Num,
        };
    }
    if !(domain_is_arith(dl) && domain_is_arith(dr)) {
        return BinaryPlan::Reject;
    }
    let kind = match name {
        "+" => SVX_ADD,
        "-" => SVX_SUB,
        "*" => SVX_MUL,
        "/" => SVX_DIV,
        "%" if dl == VexprDomain::Int => SVX_MOD,
        _ => return BinaryPlan::Reject,
    };
    let flags = if res_base == PG_INT2OID {
        VEXPR_FLAG_INT2
    } else if res_base == PG_FLOAT4OID {
        VEXPR_FLAG_FLOAT4
    } else {
        0
    };
    BinaryPlan::Arith {
        kind,
        flags,
        is_num: dl == VexprDomain::Num,
    }
}

/// Plans unary negation (`op_node` 1-arg branch): returns `Some(flags)` if valid.
#[inline]
pub fn plan_unary_neg(name: &str, arg_base: u32, res_base: u32) -> Option<u16> {
    if name != "-" || !domain_is_arith(domain_of(arg_base)) {
        return None;
    }
    Some(if res_base == PG_INT2OID {
        VEXPR_FLAG_INT2
    } else {
        0
    })
}

/// Lowering plan for 1-arg scalar `func_node` (`abs` and casts).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FuncPlan {
    Reject,
    Abs { flags: u16 },
    Identity,
    Cast { to_vtype: u32 },
}

/// Plans 1-arg builtin function lowering (`func_node` in `src/agg/vexpr.c`).
pub fn plan_func(
    name: &str,
    arg_oid: u32,
    arg_base: u32,
    res_base: u32,
    arg_vtype: u32,
) -> FuncPlan {
    let d = domain_of(arg_base);
    if name == "abs" && domain_is_arith(d) {
        return FuncPlan::Abs {
            flags: if res_base == PG_INT2OID {
                VEXPR_FLAG_INT2
            } else {
                0
            },
        };
    }
    if d != VexprDomain::Int
        && !(d == VexprDomain::Num && name == "float8")
        && !(d == VexprDomain::F64 && name == "float8")
    {
        return FuncPlan::Reject;
    }
    match name {
        "int4" if arg_vtype == SVEC_I32 => FuncPlan::Identity,
        "int8" if arg_vtype == SVEC_I32 => FuncPlan::Cast { to_vtype: SVEC_I64 },
        "float8" => {
            if arg_vtype == SVEC_F64 {
                FuncPlan::Identity
            } else {
                FuncPlan::Cast { to_vtype: SVEC_F64 }
            }
        }
        "numeric" if arg_oid != PG_INT2OID => FuncPlan::Cast {
            to_vtype: if arg_vtype == SVEC_I32 {
                SVEC_NUM64
            } else {
                SVEC_NUM128
            },
        },
        _ => FuncPlan::Reject,
    }
}

/// Lowering plan for `date_trunc` / `extract` (`calendar_node`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CalendarPlan {
    pub kind: u32,
    pub out_vtype: u32,
    pub which: i32,
    pub use_session_zone: bool,
    pub explicit_tz_flag: bool,
}

/// Plans `date_trunc(unit, ts [, tz])` and `extract(field, ts)`.
pub fn plan_calendar(
    word: &str,
    trunc: bool,
    arg_base: u32,
    has_exp_zone: bool,
    is_utc: bool,
) -> Option<CalendarPlan> {
    let which = if trunc {
        lookup_trunc_unit(word)?
    } else {
        lookup_extract_field(word)?
    };
    let d = domain_of(arg_base);
    if !(d == VexprDomain::Ts || d == VexprDomain::Tstz || (!trunc && d == VexprDomain::Date)) {
        return None;
    }
    Some(CalendarPlan {
        kind: if trunc { SVX_DATE_TRUNC } else { SVX_EXTRACT },
        out_vtype: if trunc { SVEC_I64 } else { SVEC_NUM64 },
        which,
        use_session_zone: !has_exp_zone && d == VexprDomain::Tstz && !is_utc,
        explicit_tz_flag: has_exp_zone,
    })
}

/// Lowering plan for `ScalarArrayOpExpr` (`any_node`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AnySetPlan {
    pub set_kind: u32,
    pub is_num: bool,
    pub is_f64: bool,
}

/// Plans `x = ANY(const_array)` / `x <> ALL(const_array)` (`any_node`).
pub fn plan_any_set(op_name: &str, left_base: u32, elt_base: u32, xt: u32) -> Option<AnySetPlan> {
    if op_name != "=" {
        return None;
    }
    let d = domain_of(left_base);
    if d == VexprDomain::None || d == VexprDomain::Text || d != domain_of(elt_base) {
        return None;
    }
    if d == VexprDomain::Num && xt != SVEC_NUM64 && xt != SVEC_NUM128 && xt != SVEC_DATUM {
        return None;
    }
    let set_kind = if d == VexprDomain::F64 {
        SPK_F64
    } else if d != VexprDomain::Num || xt == SVEC_NUM64 {
        SPK_INT
    } else if xt == SVEC_NUM128 {
        SPK_WIDE
    } else {
        SPK_NUM
    };
    Some(AnySetPlan {
        set_kind,
        is_num: d == VexprDomain::Num,
        is_f64: d == VexprDomain::F64,
    })
}

/// Initializes/copies the active filter bitmap for `sift_agg_vexpr_filter`.
/// Returns popcount when `need_count` is `true`, else `0`.
pub fn prep_filter_mask(
    src_mask: Option<&[u64]>,
    same_buf: bool,
    n: u16,
    out: &mut [u64; VEC_WORDS],
    need_count: bool,
) -> u16 {
    let words = (n as usize).div_ceil(64).min(VEC_WORDS);
    let zero_from = if same_buf { words } else { 0 };
    for w in out.iter_mut().take(VEC_WORDS).skip(zero_from) {
        *w = 0;
    }
    if let Some(src) = src_mask {
        if !same_buf {
            let cp = words.min(src.len());
            out[..cp].copy_from_slice(&src[..cp]);
        }
    } else {
        let full = (n as usize) / 64;
        for w in out.iter_mut().take(full.min(VEC_WORDS)) {
            *w = u64::MAX;
        }
        let rem = (n as usize) & 63;
        if rem != 0 && full < VEC_WORDS {
            out[full] = (1u64 << rem) - 1;
        }
    }
    if !need_count {
        return 0;
    }
    let mut left = 0u32;
    for &w in out.iter().take(words) {
        left += w.count_ones();
    }
    left as u16
}
