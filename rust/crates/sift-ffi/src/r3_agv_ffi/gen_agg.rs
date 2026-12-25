//! Generic PostgreSQL aggregate helpers, parallel eligibility, and raw float8
//! percentile sorting comparator (`r3_agv_ffi::gen_agg`).

use core::cmp::Ordering;
use core::ffi::{CStr, c_char, c_int, c_void};

const AGGGEN_INIT: i64 = 1;
const AGGGEN_NULL: i64 = 2;
const AGGGEN_GROUP_BYTES: f64 = 128.0;
const GEN_TMP_ROW_BYTES: usize = 1 << 20;

/// C-ABI mirror of `PctF8Rec` (`src/agg/gen/sort.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPctF8Rec {
    pub sid: u32,
    pub pad: u32,
    pub val: f64,
}

/// C-ABI mirror of `TdBandGroup`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTdBandGroup {
    pub active: bool,
    pub overflow: bool,
    pub v_lo: f64,
    pub v_hi: f64,
    pub t_lo: i64,
    pub t_hi: i64,
    pub below: i64,
    pub nvals: u32,
}

const _: () = {
    assert!(core::mem::size_of::<CPctF8Rec>() == 16);
    assert!(core::mem::size_of::<CTdBandGroup>() == 56);
};

#[inline]
fn f8_cmp_ord(a: f64, b: f64) -> Ordering {
    if a.is_nan() {
        if b.is_nan() {
            Ordering::Equal
        } else {
            Ordering::Greater
        }
    } else if b.is_nan() {
        Ordering::Less
    } else if a > b {
        Ordering::Greater
    } else if a < b {
        Ordering::Less
    } else {
        Ordering::Equal
    }
}

/// Pure NaN-last float8 comparator matching `f8_cmp_pure`.
pub(crate) fn gen_f8_cmp(a: f64, b: f64) -> c_int {
    match f8_cmp_ord(a, b) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// Raw block-sort comparator for `PctF8Rec` (`cmp_pct_f8`), passed by pointer to `sift_bsort_begin_raw`.
///
/// # Safety
/// `pa`, `pb` must point to 16-byte `CPctF8Rec` records; `arg` must point to a `bool` (`desc`).
pub(crate) unsafe extern "C" fn gen_cmp_pct_f8(
    pa: *const u8,
    _la: u32,
    ak0: u64,
    pb: *const u8,
    _lb: u32,
    bk0: u64,
    arg: *mut c_void,
) -> c_int {
    if ak0 != bk0 {
        return if ak0 < bk0 { -1 } else { 1 };
    }
    // SAFETY: caller passes pointers to `CPctF8Rec` and `bool desc`.
    let (desc, va, vb) = unsafe {
        let d = *arg.cast::<bool>();
        let mut a = 0.0f64;
        let mut b = 0.0f64;
        core::ptr::copy_nonoverlapping(pa.add(8), (&raw mut a).cast::<u8>(), 8);
        core::ptr::copy_nonoverlapping(pb.add(8), (&raw mut b).cast::<u8>(), 8);
        (d, a, b)
    };
    let c = gen_f8_cmp(va, vb);
    if desc { -c } else { c }
}

/// Checks whether a `pg_catalog` aggregate's transition state grows unboundedly with group size.
///
/// # Safety
/// `name` must be a valid NUL-terminated C string.
pub(crate) unsafe fn gen_unbounded_builtin(name: *const c_char) -> bool {
    const GROWING: [&str; 16] = [
        "array_agg",
        "string_agg",
        "json_agg",
        "jsonb_agg",
        "json_agg_strict",
        "jsonb_agg_strict",
        "json_object_agg",
        "jsonb_object_agg",
        "json_object_agg_strict",
        "jsonb_object_agg_strict",
        "json_object_agg_unique",
        "jsonb_object_agg_unique",
        "json_object_agg_unique_strict",
        "jsonb_object_agg_unique_strict",
        "xmlagg",
        "range_agg",
    ];
    if name.is_null() {
        return false;
    }
    // SAFETY: caller passes valid NUL-terminated string.
    let s = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    GROWING.contains(&s)
}

/// Checks whether non-spillable generic aggregate groups fit `hash_mem_limit`.
pub(crate) fn gen_fits(
    has_gen: bool,
    groups: f64,
    naggs: c_int,
    slot_sz: usize,
    acc_sz: usize,
    hash_mem_limit: usize,
) -> bool {
    if !has_gen {
        return true;
    }
    groups > 0.0
        && groups
            * ((slot_sz + 1) as f64 + f64::from(naggs) * (acc_sz as f64) + AGGGEN_GROUP_BYTES)
            <= hash_mem_limit as f64
}

/// Checks whether an `AggAcc.n` flags word carries an initialized non-null state.
pub(crate) fn gen_carries_value(acc_n: i64) -> bool {
    (acc_n & AGGGEN_INIT) != 0 && (acc_n & AGGGEN_NULL) == 0
}

/// Computes temporary per-row memory reset threshold for `agg_gen_fold`.
pub(crate) fn gen_tmp_reset_thresh(limit: u64) -> usize {
    if limit != u64::MAX {
        GEN_TMP_ROW_BYTES.min(((limit / 8) as usize).max(32 * 1024))
    } else {
        GEN_TMP_ROW_BYTES
    }
}

/// Computes per-sort `work_mem` share in KiB.
pub(crate) fn gen_sort_share_kb(work_mem_kb: c_int, n_sorted: c_int) -> c_int {
    (work_mem_kb / n_sorted.max(1)).max(64)
}
