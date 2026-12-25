#![forbid(unsafe_code)]

//! LIKE/ILIKE pattern analysis, cross-type temporal bounds, fixed-scale numeric
//! conversion, and strategy/shape translation helpers (`src/col/am/preds.c`).

use sift_col_api::{
    ColDef, ColOp, ColPred, ColType, ColValue, SIFT_COL_SHAPE_RANGE, SIFT_COLW_N_EQ,
    SIFT_COLW_N_SUB, SIFT_COLW_R_CONTAINS, SIFT_COLW_R_EQ,
};

use super::{
    BT_EQ_STRATEGY, BT_GE_STRATEGY, BT_GT_STRATEGY, BT_LE_STRATEGY, BT_LT_STRATEGY, COL_STRAT_NE,
    COL_STRAT_NET_FIRST, COL_STRAT_NET_LAST, COL_STRAT_RANGE_FIRST, COL_STRAT_RANGE_LAST,
    CompiledPreds, ScanArg, push_fallback_not_null,
};

/// Minimum literal substring run length eligible for `infix` LIKE optimization.
pub const SIFT_LIKE_INFIX_MIN: usize = 3;
/// Microseconds per day for cross-type `date` / `timestamp` bound conversion.
pub use sift_abi::pg::USECS_PER_DAY;

/// PostgreSQL `DATEVAL_NOBEGIN` / `DATEVAL_NOEND`.
pub const DATEVAL_NOBEGIN: i32 = i32::MIN;
pub const DATEVAL_NOEND: i32 = i32::MAX;

/// Classification of a SQL `LIKE` / `ILIKE` pattern.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LikeShape {
    Equal(Vec<u8>),
    Prefix(Vec<u8>),
    Suffix(Vec<u8>),
    Contains(Vec<u8>),
    PrefixGeneral(Vec<u8>),
    InfixGeneral(Vec<u8>),
    Unbounded,
    InvalidTrailingEscape,
}

/// Maps a range or network strategy number to its `SIFT_COLW_*` code (`sift_col_shape_op`).
pub const fn shape_op(def: &ColDef, strategy: u16) -> u8 {
    let sk = def.shape_kind();
    if sk == 0 {
        return 0;
    }
    if strategy == BT_EQ_STRATEGY {
        return if sk == SIFT_COL_SHAPE_RANGE {
            SIFT_COLW_R_EQ
        } else {
            SIFT_COLW_N_EQ
        };
    }
    if strategy >= COL_STRAT_RANGE_FIRST && strategy <= COL_STRAT_RANGE_LAST {
        return SIFT_COLW_R_CONTAINS + (strategy - COL_STRAT_RANGE_FIRST) as u8;
    }
    if strategy >= COL_STRAT_NET_FIRST && strategy <= COL_STRAT_NET_LAST {
        return SIFT_COLW_N_SUB + (strategy - COL_STRAT_NET_FIRST) as u8;
    }
    0
}

/// Maps basic strategy numbers `1..=6` to [`ColOp`].
pub const fn strategy_to_col_op(strategy: u16) -> Option<ColOp> {
    match strategy {
        BT_LT_STRATEGY => Some(ColOp::Lt),
        BT_LE_STRATEGY => Some(ColOp::Le),
        BT_EQ_STRATEGY => Some(ColOp::Eq),
        BT_GE_STRATEGY => Some(ColOp::Ge),
        BT_GT_STRATEGY => Some(ColOp::Gt),
        COL_STRAT_NE => Some(ColOp::Ne),
        _ => None,
    }
}

/// Returns true when both types are integer types stored as `i64` (`sift_int_pair`).
#[inline]
pub const fn is_int_pair(col_type: ColType, arg_type: ColType) -> bool {
    matches!(col_type, ColType::Int2 | ColType::Int4 | ColType::Int8)
        && matches!(arg_type, ColType::Int2 | ColType::Int4 | ColType::Int8)
}

/// Returns true when `col_type` and `arg_type` are distinct temporal types (`xtime_pair`).
#[inline]
pub const fn is_xtime_pair(col_type: ColType, arg_type: ColType) -> bool {
    (col_type as u8) != (arg_type as u8)
        && matches!(
            col_type,
            ColType::Date | ColType::Timestamp | ColType::Timestamptz
        )
        && matches!(
            arg_type,
            ColType::Date | ColType::Timestamp | ColType::Timestamptz
        )
}

/// Cross-type temporal bound translation outcome (`xtime_bound`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum XTimeOutcome {
    NotCrossTime,
    Exact { strategy: u16, value: i64 },
    Inexact,
    Unsatisfiable,
}

/// Translates cross-type `date` <-> `timestamp` comparisons into an exact column-domain bound.
pub fn translate_xtime_bound(
    col_type: ColType,
    arg_type: ColType,
    arg: &ScanArg,
    strategy: u16,
) -> XTimeOutcome {
    if !is_xtime_pair(col_type, arg_type) {
        return XTimeOutcome::NotCrossTime;
    }
    match (col_type, arg_type, arg) {
        (ColType::Date, ColType::Timestamp, ScanArg::Timestamp(ts)) => {
            if *ts == i64::MIN {
                return int_bound(i64::from(DATEVAL_NOBEGIN), true, strategy);
            }
            if *ts == i64::MAX {
                return int_bound(i64::from(DATEVAL_NOEND), true, strategy);
            }
            let day = ts.div_euclid(USECS_PER_DAY);
            let exact = ts.rem_euclid(USECS_PER_DAY) == 0;
            int_bound(day, exact, strategy)
        }
        (ColType::Timestamp, ColType::Date, ScanArg::Date(d)) => {
            if *d == DATEVAL_NOBEGIN {
                return int_bound(i64::MIN, true, strategy);
            }
            if *d == DATEVAL_NOEND {
                return int_bound(i64::MAX, true, strategy);
            }
            match i64::from(*d).checked_mul(USECS_PER_DAY) {
                Some(ts) => int_bound(ts, true, strategy),
                None => {
                    let floor = if *d > 0 { i64::MAX - 1 } else { i64::MIN };
                    int_bound(floor, false, strategy)
                }
            }
        }
        _ => XTimeOutcome::Inexact,
    }
}

fn int_bound(floor: i64, exact: bool, strategy: u16) -> XTimeOutcome {
    if !exact && strategy == BT_EQ_STRATEGY {
        return XTimeOutcome::Unsatisfiable;
    }
    let bump = i64::from(!exact && matches!(strategy, BT_LT_STRATEGY | BT_GE_STRATEGY));
    match floor.checked_add(bump) {
        Some(value) => XTimeOutcome::Exact { strategy, value },
        None => XTimeOutcome::Inexact,
    }
}

/// Extracts literal prefix of a LIKE pattern before the first `%` or `_` (`sift_like_prefix`).
pub fn like_prefix(pattern: &[u8], utf8_or_single_byte: bool) -> Option<(Vec<u8>, usize)> {
    if !utf8_or_single_byte {
        return None;
    }
    let mut out = Vec::with_capacity(pattern.len());
    let mut i = 0usize;
    while i < pattern.len() && pattern[i] != b'%' && pattern[i] != b'_' {
        if pattern[i] == b'\\' {
            if i + 1 >= pattern.len() {
                return None;
            }
            i += 1;
        }
        out.push(pattern[i]);
        i += 1;
    }
    Some((out, i))
}

/// Returns the longest literal run between wildcards in a LIKE pattern (`sift_like_longest_run`).
pub fn like_longest_run(pattern: &[u8]) -> Option<Vec<u8>> {
    let mut best = Vec::new();
    let mut cur = Vec::new();
    let mut i = 0usize;
    while i < pattern.len() {
        let b = pattern[i];
        if b == b'%' || b == b'_' {
            if cur.len() > best.len() {
                best = cur.clone();
            }
            cur.clear();
            i += 1;
        } else if b == b'\\' {
            if i + 1 >= pattern.len() {
                return None;
            }
            cur.push(pattern[i + 1]);
            i += 2;
        } else {
            cur.push(b);
            i += 1;
        }
    }
    if cur.len() > best.len() {
        best = cur;
    }
    Some(best)
}

/// Classifies a SQL `LIKE` / `ILIKE` pattern into an exact or prefix/infix shape.
pub fn classify_like(pattern: &[u8], utf8_or_single_byte: bool) -> LikeShape {
    let Some((prefix, rest)) = like_prefix(pattern, utf8_or_single_byte) else {
        return LikeShape::InvalidTrailingEscape;
    };
    if rest == pattern.len() {
        return LikeShape::Equal(prefix);
    }
    if !prefix.is_empty() {
        if rest == pattern.len() - 1 && pattern[rest] == b'%' {
            return LikeShape::Prefix(prefix);
        }
        return LikeShape::PrefixGeneral(prefix);
    }
    if pattern[0] == b'%' {
        let mut lit = Vec::new();
        let mut i = 1usize;
        let mut ok = true;
        let mut trailing_pct = false;
        while i < pattern.len() {
            if pattern[i] == b'%' {
                if i + 1 == pattern.len() {
                    trailing_pct = true;
                    break;
                }
                ok = false;
                break;
            } else if pattern[i] == b'_' {
                ok = false;
                break;
            } else if pattern[i] == b'\\' {
                if i + 1 >= pattern.len() {
                    return LikeShape::InvalidTrailingEscape;
                }
                lit.push(pattern[i + 1]);
                i += 2;
            } else {
                lit.push(pattern[i]);
                i += 1;
            }
        }
        if ok && !lit.is_empty() {
            return if trailing_pct {
                LikeShape::Contains(lit)
            } else {
                LikeShape::Suffix(lit)
            };
        }
    }
    match like_longest_run(pattern) {
        None => LikeShape::InvalidTrailingEscape,
        Some(run) if run.len() >= SIFT_LIKE_INFIX_MIN => LikeShape::InfixGeneral(run),
        Some(_) => LikeShape::Unbounded,
    }
}

/// Escapes `%`, `_`, and `\` inside a literal LIKE fragment (`like_escaped`).
pub fn like_escape(lit: &[u8], before: &str, after: &str) -> String {
    let mut out = String::with_capacity(before.len() + lit.len() + after.len());
    out.push_str(before);
    for &b in lit {
        if matches!(b, b'%' | b'_' | b'\\') {
            out.push('\\');
        }
        out.push(b as char);
    }
    out.push_str(after);
    out
}

pub(super) fn compile_like_pred(
    leaf: usize,
    pattern: &[u8],
    case_insensitive: bool,
    negated: bool,
    infix: bool,
    utf8_or_single_byte: bool,
    out: &mut CompiledPreds,
) {
    let shape = classify_like(pattern, utf8_or_single_byte);
    if negated {
        match shape {
            LikeShape::Equal(lit) if !case_insensitive => {
                out.preds
                    .push(ColPred::new(leaf, ColOp::Ne, vec![ColValue::bytes(lit)]));
            }
            LikeShape::Contains(lit) if !case_insensitive => {
                out.preds.push(ColPred::new(
                    leaf,
                    ColOp::NotContains,
                    vec![ColValue::bytes(lit)],
                ));
            }
            _ => push_fallback_not_null(leaf, out),
        }
        return;
    }
    match shape {
        LikeShape::Equal(lit) => {
            let op = if case_insensitive {
                ColOp::IEq
            } else {
                ColOp::Eq
            };
            out.preds
                .push(ColPred::new(leaf, op, vec![ColValue::bytes(lit)]));
        }
        LikeShape::Prefix(lit) => {
            let op = if case_insensitive {
                ColOp::IPrefix
            } else {
                ColOp::Prefix
            };
            out.preds
                .push(ColPred::new(leaf, op, vec![ColValue::bytes(lit)]));
        }
        LikeShape::Suffix(lit) if !case_insensitive => {
            out.preds.push(ColPred::new(
                leaf,
                ColOp::Suffix,
                vec![ColValue::bytes(lit)],
            ));
        }
        LikeShape::Contains(lit) => {
            let op = if case_insensitive {
                ColOp::IContains
            } else {
                ColOp::Contains
            };
            out.preds
                .push(ColPred::new(leaf, op, vec![ColValue::bytes(lit)]));
        }
        LikeShape::PrefixGeneral(lit) => {
            let op = if case_insensitive {
                ColOp::IPrefix
            } else {
                ColOp::Prefix
            };
            out.preds
                .push(ColPred::new(leaf, op, vec![ColValue::bytes(lit)]));
            out.recheck = true;
        }
        LikeShape::InfixGeneral(run) if infix => {
            let op = if case_insensitive {
                ColOp::IContains
            } else {
                ColOp::Contains
            };
            out.preds
                .push(ColPred::new(leaf, op, vec![ColValue::bytes(run)]));
            out.recheck = true;
        }
        _ => push_fallback_not_null(leaf, out),
    }
}

pub(super) fn scan_arg_to_col_value(arg: &ScanArg) -> Option<ColValue> {
    match arg {
        ScanArg::Int(v) => Some(ColValue::int(*v)),
        ScanArg::Bool(b) => Some(ColValue::int(i64::from(*b))),
        ScanArg::Date(d) => Some(ColValue::int(i64::from(*d))),
        ScanArg::Timestamp(t) | ScanArg::Timestamptz(t) => Some(ColValue::int(*t)),
        ScanArg::Float(f) => Some(ColValue::float(*f)),
        ScanArg::Bytes(b) => Some(ColValue::bytes(b.clone())),
        ScanArg::Text(s) => Some(ColValue::bytes(s.as_bytes())),
        ScanArg::BpChar { text, width } => {
            let trimmed = text.trim_end_matches(' ');
            let mut s = trimmed.to_owned();
            if *width > 0 {
                let char_len = s.chars().count();
                let target = *width as usize;
                if target > char_len {
                    s.extend(std::iter::repeat_n(' ', target - char_len));
                }
            }
            Some(ColValue::bytes(s.into_bytes()))
        }
        ScanArg::Uuid(u) => Some(ColValue::bytes(u.to_vec())),
        ScanArg::ShapePayload(p) => Some(ColValue::bytes(p.clone())),
        _ => None,
    }
}

/// Scales `unscaled * 10^(-arg_scale)` into leaf fixed-point `10^(-leaf_scale)`,
/// returning `(floor, ceil)` in `i64` or `None` on overflow.
pub(super) fn scale_numeric_to_i64(
    unscaled: i128,
    arg_scale: u8,
    leaf_scale: u8,
) -> Option<(i64, i64)> {
    if arg_scale <= leaf_scale {
        let pow = 10i128.checked_pow(u32::from(leaf_scale - arg_scale))?;
        let scaled = unscaled.checked_mul(pow)?;
        let exact = i64::try_from(scaled).ok()?;
        Some((exact, exact))
    } else {
        let div = 10i128.checked_pow(u32::from(arg_scale - leaf_scale))?;
        let q = unscaled / div;
        let r = unscaled % div;
        let (down, up) = if r == 0 {
            (q, q)
        } else if unscaled >= 0 {
            (q, q.checked_add(1)?)
        } else {
            (q.checked_sub(1)?, q)
        };
        Some((i64::try_from(down).ok()?, i64::try_from(up).ok()?))
    }
}
