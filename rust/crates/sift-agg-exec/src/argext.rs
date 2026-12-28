//! Safe Rust decision, wire-header codec, and function-name resolution logic for
//! `sift.arg_max` / `sift.arg_min` (`src/agg/argext/sql.h`), `#![forbid(unsafe_code)]`.

pub const SIFT_ARG_MAX: i32 = 0;
pub const SIFT_ARG_MIN: i32 = 1;

/// Returns whether `cmp` improves upon the current winning value under `dir`.
#[inline]
#[must_use]
pub const fn argext_is_better(dir: i32, cmp_res: i32) -> bool {
    if dir == SIFT_ARG_MAX {
        cmp_res > 0
    } else {
        cmp_res < 0
    }
}

/// Classifies an `Aggref` function name in schema `sift` into `SIFT_ARG_MAX`,
/// `SIFT_ARG_MIN`, or `-1`.
#[must_use]
pub fn argext_aggref_dir(
    name: &[u8],
    in_sift_ns: bool,
    has_distinct: bool,
    has_order: bool,
    is_normal_kind: bool,
    is_variadic: bool,
) -> i32 {
    if !in_sift_ns || has_distinct || has_order || !is_normal_kind || is_variadic {
        return -1;
    }
    match name {
        b"arg_max" => SIFT_ARG_MAX,
        b"arg_min" => SIFT_ARG_MIN,
        _ => -1,
    }
}
