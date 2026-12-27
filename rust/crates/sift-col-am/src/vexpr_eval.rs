//! Safe Rust classification and bitmask helpers for extended vectorized expressions
//! (`src/agg/vexpr/ext_pg.c`).

pub use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};

/// Evaluates whether a signed comparison result `c` satisfies `SiftCmpOp`.
#[inline]
pub const fn cmp_op_holds(cmp: u32, c: i32) -> bool {
    match cmp as i32 {
        SCMP_EQ => c == 0,
        SCMP_NE => c != 0,
        SCMP_LT => c < 0,
        SCMP_LE => c <= 0,
        SCMP_GT => c > 0,
        _ => c >= 0,
    }
}

/// Decoded extended operator kind for `vx_ext_op_node`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ExtOpKind {
    None,
    Concat,
    JsonbText,
    Match { rx: bool, ic: bool, neg: bool },
}

/// Classifies a PostgreSQL binary operator name for `vx_ext_op_node`.
pub fn classify_ext_op(name: &str) -> ExtOpKind {
    match name {
        "||" => ExtOpKind::Concat,
        "->>" => ExtOpKind::JsonbText,
        "~~" => ExtOpKind::Match {
            rx: false,
            ic: false,
            neg: false,
        },
        "!~~" => ExtOpKind::Match {
            rx: false,
            ic: false,
            neg: true,
        },
        "~~*" => ExtOpKind::Match {
            rx: false,
            ic: true,
            neg: false,
        },
        "!~~*" => ExtOpKind::Match {
            rx: false,
            ic: true,
            neg: true,
        },
        "~" => ExtOpKind::Match {
            rx: true,
            ic: false,
            neg: false,
        },
        "!~" => ExtOpKind::Match {
            rx: true,
            ic: false,
            neg: true,
        },
        "~*" => ExtOpKind::Match {
            rx: true,
            ic: true,
            neg: false,
        },
        "!~*" => ExtOpKind::Match {
            rx: true,
            ic: true,
            neg: true,
        },
        _ => ExtOpKind::None,
    }
}

/// Decoded extended function kind for `vx_ext_func_node`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum ExtFuncKind {
    None = 0,
    Lower = 1,
    Upper = 2,
    Substr = 3,
    Concat = 4,
    TextCat = 5,
}

/// Classifies a PostgreSQL function call `(name, nargs, variadic)` for `vx_ext_func_node`.
pub fn classify_ext_func(name: &str, nargs: i32, variadic: bool) -> ExtFuncKind {
    match name {
        "lower" if nargs == 1 => ExtFuncKind::Lower,
        "upper" if nargs == 1 => ExtFuncKind::Upper,
        "substr" | "substring" if nargs == 2 || nargs == 3 => ExtFuncKind::Substr,
        "concat" if !variadic => ExtFuncKind::Concat,
        "textcat" if nargs == 2 => ExtFuncKind::TextCat,
        _ => ExtFuncKind::None,
    }
}

/// ASCII case-folding in safe Rust (matches `sift_like_fold_ascii` / `sift_vx_fold_ascii_upper`).
#[inline]
pub fn fold_ascii_case(src: &[u8], dst: &mut [u8], upper: bool) {
    for (&b, d) in src.iter().zip(dst.iter_mut()) {
        *d = if upper {
            b.to_ascii_uppercase()
        } else {
            b.to_ascii_lowercase()
        };
    }
}

/// Returns whether any byte in `s` has the high bit (`>= 0x80`) set.
#[inline]
pub fn has_high_byte(s: &[u8]) -> bool {
    s.iter().any(|&b| b >= 0x80)
}
