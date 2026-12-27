use core::ffi::c_int;
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, Ordering};
const FORCE_SCALE: f64 = 1e-6;
#[unsafe(no_mangle)]
pub static sift_enable_agg: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_enable_dim_cache: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_agg_exact_float: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_agg_force: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_foreign_probes: AtomicU64 = AtomicU64::new(0);
pub extern "C" fn sift_agg_forced(c: f64) -> f64 {
    if sift_agg_force.load(Ordering::Relaxed) {
        c * FORCE_SCALE
    } else {
        c
    }
}
pub extern "C" fn sift_agg_unforced(c: f64) -> f64 {
    if sift_agg_force.load(Ordering::Relaxed) {
        c / FORCE_SCALE
    } else {
        c
    }
}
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
pub extern "C" fn sift_rs_hash_combine64(a: u64, b: u64) -> u64 {
    a ^ b
        .wrapping_add(0x49a0_f4dd_15e5_a8e3)
        .wrapping_add(a << 54)
        .wrapping_add(a >> 2)
}
pub unsafe extern "C" fn sift_rs_store_attno(
    part_att: *const i16,
    nkeys: c_int,
    att: c_int,
) -> c_int {
    if !part_att.is_null() && att > 0 && att <= nkeys {
        c_int::from(unsafe { *part_att.add((att - 1) as usize) })
    } else {
        att
    }
}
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
