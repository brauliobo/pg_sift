#![forbid(unsafe_code)]

//! LIKE/ILIKE pattern analysis, cross-type temporal bounds, fixed-scale numeric
//! conversion, and strategy/shape translation helpers (`src/col/am/preds.c`).

use sift_col_api::ColType;

/// Minimum literal substring run length eligible for `infix` LIKE optimization.
pub const SIFT_LIKE_INFIX_MIN: usize = 3;
/// Microseconds per day for cross-type `date` / `timestamp` bound conversion.
pub use sift_abi::pg::USECS_PER_DAY;

/// PostgreSQL `DATEVAL_NOBEGIN` / `DATEVAL_NOEND`.
pub const DATEVAL_NOBEGIN: i32 = i32::MIN;
pub const DATEVAL_NOEND: i32 = i32::MAX;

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
