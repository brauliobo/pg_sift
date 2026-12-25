//! Settings globals, pricing helpers, jsonpath operator mapping, node hash mixing,
//! and store/live helper logic replacing `src/agg/{settings,jsonpath,node_hash,session,live,store}.c`.

use core::ffi::c_int;
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, Ordering};

const FORCE_SCALE: f64 = 1e-6;

/// Global GUC `sift.enable_agg`.
#[unsafe(no_mangle)]
pub static sift_enable_agg: AtomicBool = AtomicBool::new(true);

/// Global GUC `sift.enable_dim_cache`.
#[unsafe(no_mangle)]
pub static sift_enable_dim_cache: AtomicBool = AtomicBool::new(true);

/// Global GUC `sift.agg_exact_float`.
#[unsafe(no_mangle)]
pub static sift_agg_exact_float: AtomicBool = AtomicBool::new(false);

/// Global GUC `sift.agg_force`.
#[unsafe(no_mangle)]
pub static sift_agg_force: AtomicBool = AtomicBool::new(false);

/// Testing counter of foreign relation probes (`sift_foreign_probes`).
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_foreign_probes: AtomicU64 = AtomicU64::new(0);

/// Scales cost by `FORCE_SCALE` when `sift.agg_force` is enabled (`sift_agg_forced`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_forced(c: f64) -> f64 {
    if sift_agg_force.load(Ordering::Relaxed) {
        c * FORCE_SCALE
    } else {
        c
    }
}

/// Restores unforced cost when `sift.agg_force` is enabled (`sift_agg_unforced`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_unforced(c: f64) -> f64 {
    if sift_agg_force.load(Ordering::Relaxed) {
        c / FORCE_SCALE
    } else {
        c
    }
}

/// Maps PostgreSQL `JsonPathItemType` to `SiftCmpOp` (`jsonpath_cmp_op`).
/// Mirrors `jpiEqual=8, jpiNotEqual=9, jpiLess=10, jpiGreater=11, jpiLessOrEqual=12, jpiGreaterOrEqual=13`.
#[unsafe(no_mangle)]
pub extern "C" fn jsonpath_cmp_op(t: c_int) -> c_int {
    use sift_abi::agg::SCMP_EQ;
    use sift_abi::agg::SCMP_GE;
    use sift_abi::agg::SCMP_GT;
    use sift_abi::agg::SCMP_LE;
    use sift_abi::agg::SCMP_LT;
    use sift_abi::agg::SCMP_NE;
    match t {
        8 => SCMP_EQ,
        10 => SCMP_LT,
        12 => SCMP_LE,
        11 => SCMP_GT,
        13 => SCMP_GE,
        9 => SCMP_NE,
        _ => -1,
    }
}

/// PostgreSQL-compatible `hash_combine64(a, b)` used by `sift_node_hash` / `sift_list_hash`.
pub extern "C" fn sift_rs_hash_combine64(a: u64, b: u64) -> u64 {
    a ^ b
        .wrapping_add(0x49a0_f4dd_15e5_a8e3)
        .wrapping_add(a << 54)
        .wrapping_add(a >> 2)
}

/// Resolves mapped partition attribute number for `sift_agg_input_holds`.
///
/// # Safety
/// If `part_att` is non-null and `1 <= att <= nkeys`, `part_att[att - 1]` must be readable.
pub unsafe extern "C" fn sift_rs_store_attno(
    part_att: *const i16,
    nkeys: c_int,
    att: c_int,
) -> c_int {
    if !part_att.is_null() && att > 0 && att <= nkeys {
        // SAFETY: `0 <= att - 1 < nkeys`.
        c_int::from(unsafe { *part_att.add((att - 1) as usize) })
    } else {
        att
    }
}

/// Returns bitmask of outer-path planner hooks to run (`sift_agg_live_outer_paths`).
pub extern "C" fn sift_rs_live_outer_flags(
    has_ops: bool,
    has_ext: bool,
    is_group_agg: bool,
) -> u32 {
    if !has_ops || !has_ext {
        return 0;
    }
    1 | if is_group_agg { 2 } else { 0 }
}
