//! C-ABI FFI for refusal arm rules, TID bounds, aggregate kind rules,
//! calendar step/run grouping, JSONB float-to-int cast rules, text qual ops,
//! 23-pass CTE rewrite scheduling, order cuts, hybrid parallel rules, fuse
//! span narrowing, grouping-set key bits, and scope memo ring selection.

use core::ffi::c_char;
use core::slice;

use sift_plan_ir::{
    agg_kind_from_catalog_name, agg_kind_takes, agg_kind_takes_col, arm_cost_within_fuzz,
    arm_restore_classify, arm_restore_should_replace, bin_step_gcd, calendar_values_count,
    json_float_to_int, plan_arm_from_name, refusal_cat_name, step_runs_group, step_unit_lookup,
    text_qual_op_classify, tid_column_first, tid_narrow,
};
use sift_planner::{
    const_key_all_sets_have, const_key_same_set_presence, cut_decode, cut_encode,
    fuse_finalize_spans, fuse_narrow_bound, hybrid_par_scale, hybrid_par_shape_ok, path_cost_at_k,
    rewrite_apply_role, rewrite_pass_at,
};
use sift_scope_plan::memo_ring_oldest_idx;

/// Returns a static NUL-terminated refusal category name (`sift_agg_refusal_cat_name`).
pub extern "C" fn sift_rs_f6_refusal_cat_name(cat: u32) -> *const c_char {
    match refusal_cat_name(cat) {
        "eval-order" => c"eval-order".as_ptr(),
        "budget" => c"budget".as_ptr(),
        "child-unavailable" => c"child-unavailable".as_ptr(),
        _ => c"shape".as_ptr(),
    }
}

/// Maps plan arm name to `SiftAggPlanArm` discriminant (`sift_agg_plan_arm_from_name`).
///
/// # Safety
/// `name_ptr` must be valid for `name_len` UTF-8 bytes or null.
pub unsafe extern "C" fn sift_rs_f6_plan_arm_from_name(
    name_ptr: *const u8,
    name_len: usize,
) -> u32 {
    if name_ptr.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `name_ptr` points to `name_len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(name_ptr, name_len) };
    let Ok(s) = core::str::from_utf8(bytes) else {
        return 0;
    };
    plan_arm_from_name(s)
}

/// Checks whether `scan` lost within PG's 1% fuzz factor (`arm_detail`).
pub extern "C" fn sift_rs_f6_arm_cost_within_fuzz(scan: f64, normal: f64) -> bool {
    arm_cost_within_fuzz(scan, normal)
}

/// Classifies trial arm propagation during `sift_agg_arms_restore`.
///
/// # Safety
/// `cost_out` and `shape_out` must be valid pointers or null.
pub unsafe fn sift_rs_f6_arm_restore_classify(
    is_scope: bool,
    is_single: bool,
    trial_scan_inf: bool,
    trial_why: u32,
    trial_of_shape: bool,
    has_cost_arm: bool,
    propagate_mask: u32,
    refuse_cost_code: u32,
    refuse_none_code: u32,
    cost_out: *mut bool,
    shape_out: *mut bool,
) {
    let (cost, shape) = arm_restore_classify(
        is_scope,
        is_single,
        trial_scan_inf,
        trial_why,
        trial_of_shape,
        has_cost_arm,
        propagate_mask,
        refuse_cost_code,
        refuse_none_code,
    );
    // SAFETY: output pointers are null-checked before writing.
    if let Some(c) = unsafe { cost_out.as_mut() } {
        *c = cost;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(s) = unsafe { shape_out.as_mut() } {
        *s = shape;
    }
}

/// Checks whether a trial arm should overwrite an existing saved arm.
pub fn sift_rs_f6_arm_restore_should_replace(
    saved_used: bool,
    saved_why: u32,
    saved_of_shape: bool,
    saved_scan_inf: bool,
    cost: bool,
    shape: bool,
    propagate_mask: u32,
    refuse_cost_code: u32,
) -> bool {
    arm_restore_should_replace(
        saved_used,
        saved_why,
        saved_of_shape,
        saved_scan_inf,
        cost,
        shape,
        propagate_mask,
        refuse_cost_code,
    )
}

/// Commutes a TID comparison operator code (`src/agg/plan/tid.c`).
pub extern "C" fn sift_rs_f6_tid_column_first(op_code: u8, col_on_left: bool) -> u8 {
    tid_column_first(op_code, col_on_left)
}

/// Narrows `[lo, hi)` by a TID comparison (`src/agg/plan/tid.c`).
///
/// # Safety
/// `lo` and `hi` must be valid writable pointers.
pub unsafe extern "C" fn sift_rs_f6_tid_narrow(op_code: u8, key: u64, lo: *mut u64, hi: *mut u64) {
    // SAFETY: caller passes valid mutable pointers (null-checked).
    let (Some(lo_ref), Some(hi_ref)) = (unsafe { lo.as_mut() }, unsafe { hi.as_mut() }) else {
        return;
    };
    tid_narrow(op_code, key, lo_ref, hi_ref);
}

/// Classifies a pg_catalog aggregate name into `SiftAggKind` (`src/agg/plan/kind.c`).
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes; `kind_out` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_agg_kind_from_name(
    name_ptr: *const u8,
    name_len: usize,
    is_star: bool,
    has_distinct: bool,
    kind_out: *mut u32,
) -> bool {
    if name_ptr.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `name_ptr` points to `name_len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = core::str::from_utf8(bytes) else {
        return false;
    };
    let Some(k) = agg_kind_from_catalog_name(name, is_star, has_distinct) else {
        return false;
    };
    // SAFETY: `kind_out` is null-checked before writing.
    if let Some(out) = unsafe { kind_out.as_mut() } {
        *out = k;
    }
    true
}

/// Checks `sift_agg_kind_takes` (`src/agg/plan/kind.c`).
pub extern "C" fn sift_rs_f6_agg_kind_takes(
    kind: u32,
    cls: u32,
    is_float4: bool,
    is_numeric: bool,
    is_text_oid: bool,
    is_dkey_datum: bool,
    is_arg_val: bool,
) -> bool {
    agg_kind_takes(
        kind,
        cls,
        is_float4,
        is_numeric,
        is_text_oid,
        is_dkey_datum,
        is_arg_val,
    )
}

/// Checks `sift_agg_kind_takes_col` (`src/agg/plan/kind.c`).
pub fn sift_rs_f6_agg_kind_takes_col(
    kind: u32,
    jleaf: i32,
    cls: u32,
    is_float4: bool,
    is_numeric: bool,
    is_text_oid: bool,
    is_dkey_datum: bool,
    is_arg_val: bool,
    exact_float: bool,
    check_path_avg: bool,
    path_avg_needs_check: bool,
) -> bool {
    agg_kind_takes_col(
        kind,
        jleaf,
        cls,
        is_float4,
        is_numeric,
        is_text_oid,
        is_dkey_datum,
        is_arg_val,
        exact_float,
        check_path_avg,
        path_avg_needs_check,
    )
}

/// Looks up a calendar step unit by name (`src/agg/qual/step.c`).
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes; output pointers must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_step_unit_lookup(
    is_field: bool,
    name_ptr: *const u8,
    name_len: usize,
    us_out: *mut i64,
    len_out: *mut f64,
    cycle_out: *mut i32,
) -> bool {
    if name_ptr.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `name_ptr` points to `name_len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = core::str::from_utf8(bytes) else {
        return false;
    };
    let Some(u) = step_unit_lookup(is_field, name) else {
        return false;
    };
    // SAFETY: output pointers are null-checked before writing.
    if let Some(o) = unsafe { us_out.as_mut() } {
        *o = u.us;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(o) = unsafe { len_out.as_mut() } {
        *o = u.len;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(o) = unsafe { cycle_out.as_mut() } {
        *o = u.cycle;
    }
    true
}

/// Computes `date_bin` step GCD in microseconds (`src/agg/qual/step.c`).
pub extern "C" fn sift_rs_f6_bin_step_gcd(
    iv_month: i32,
    iv_day: i32,
    iv_time: i64,
    origin: i64,
) -> i64 {
    bin_step_gcd(iv_month, iv_day, iv_time, origin)
}

/// Computes distinct calendar values over `span_us` (`src/agg/qual/step.c`).
pub extern "C" fn sift_rs_f6_calendar_values_count(
    span_us: f64,
    unit_len: f64,
    unit_cycle: i32,
    calls: i32,
) -> f64 {
    calendar_values_count(span_us, unit_len, unit_cycle, calls)
}

/// Groups active rows into consecutive calendar-step runs (`src/agg/qual/step.c`).
///
/// # Safety
/// Pointers must cover `n_raw` elements / `(n_raw + 63) / 64` words.
pub unsafe extern "C" fn sift_rs_f6_step_runs_group(
    n_raw: u16,
    us: i64,
    data: *const i64,
    valid: *const u64,
    in_mask: *const u64,
    offsets: *const i64,
    heads_mask: *mut u64,
    head_of: *mut u16,
) -> u16 {
    if n_raw == 0
        || data.is_null()
        || in_mask.is_null()
        || heads_mask.is_null()
        || head_of.is_null()
    {
        return 0;
    }
    let n = n_raw as usize;
    let words = n.div_ceil(64);
    // SAFETY: caller guarantees `data` has `n` elements.
    let data_s = unsafe { slice::from_raw_parts(data, n) };
    // SAFETY: caller guarantees `valid` has `words` elements when non-null.
    let valid_s = (!valid.is_null()).then(|| unsafe { slice::from_raw_parts(valid, words) });
    // SAFETY: caller guarantees `in_mask` has `words` elements.
    let mask_s = unsafe { slice::from_raw_parts(in_mask, words) };
    // SAFETY: caller guarantees `offsets` has `n` elements when non-null.
    let offsets_s = (!offsets.is_null()).then(|| unsafe { slice::from_raw_parts(offsets, n) });
    // SAFETY: caller guarantees `heads_mask` has `words` writable elements.
    // SAFETY: caller guarantees `head_of` has `n` writable elements.
    let (heads_s, head_of_s) = unsafe {
        (
            slice::from_raw_parts_mut(heads_mask, words),
            slice::from_raw_parts_mut(head_of, n),
        )
    };

    step_runs_group(
        n_raw, us, data_s, valid_s, mask_s, offsets_s, heads_s, head_of_s,
    )
}

/// JSONB float8 -> integer cast exactness & bounds check (`src/agg/qual/jsonb_read.c`).
///
/// # Safety
/// `val_out` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_json_float_to_int(
    int_bits: u8,
    f: f64,
    val_out: *mut i64,
) -> u8 {
    let (status, val) = json_float_to_int(int_bits, f);
    // SAFETY: `val_out` is null-checked before writing.
    if let Some(o) = unsafe { val_out.as_mut() } {
        *o = val;
    }
    status
}

/// Classifies a pg_catalog text comparison operator (`src/agg/text_qual.c`).
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes or null.
pub unsafe extern "C" fn sift_rs_f6_text_qual_op(name_ptr: *const u8, name_len: usize) -> u8 {
    if name_ptr.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `name_ptr` points to `name_len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = core::str::from_utf8(bytes) else {
        return 0;
    };
    text_qual_op_classify(name)
}

/// Queries the 23-pass CTE rewrite schedule (`src/agg/plan/cte_rewrite.c`).
///
/// # Safety
/// Output pointers must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_rewrite_pass_at(
    idx: u32,
    pass_id_out: *mut u8,
    role_out: *mut u8,
    required_out: *mut u8,
) -> bool {
    let Some(d) = rewrite_pass_at(idx as usize) else {
        return false;
    };
    // SAFETY: output pointers are null-checked before writing.
    if let Some(p) = unsafe { pass_id_out.as_mut() } {
        *p = d.pass_id;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(r) = unsafe { role_out.as_mut() } {
        *r = d.role;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(q) = unsafe { required_out.as_mut() } {
        *q = d.required_features;
    }
    true
}

/// Applies role flags for a successful CTE rewrite pass (`src/agg/plan/cte_rewrite.c`).
///
/// # Safety
/// Boolean pointers must be valid.
pub unsafe extern "C" fn sift_rs_f6_rewrite_apply_role(
    pass_id: u8,
    role: u8,
    scope_keys: i32,
    rows: *mut bool,
    priced: *mut bool,
    keyed: *mut bool,
    scoped: *mut bool,
    left_partials: *mut bool,
) {
    // SAFETY: caller passes valid mutable bool pointers (null-checked).
    let (Some(r), Some(p), Some(k), Some(s), Some(lp)) = (
        unsafe { rows.as_mut() },
        unsafe { priced.as_mut() },
        unsafe { keyed.as_mut() },
        unsafe { scoped.as_mut() },
        unsafe { left_partials.as_mut() },
    ) else {
        return;
    };
    rewrite_apply_role(pass_id, role, scope_keys, r, p, k, s, lp);
}

/// Decodes an Aggref location cut (`src/agg/order/cut.c`).
///
/// # Safety
/// `kind_out` and `n_out` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_cut_decode(location: i32, kind_out: *mut u32, n_out: *mut i32) {
    let (k, n) = cut_decode(location);
    // SAFETY: output pointers are null-checked before writing.
    if let Some(ko) = unsafe { kind_out.as_mut() } {
        *ko = k;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(no) = unsafe { n_out.as_mut() } {
        *no = n;
    }
}

/// Encodes an Aggref location cut (`src/agg/order/cut.c`).
pub extern "C" fn sift_rs_f6_cut_encode(kind: u32, n: i32) -> i32 {
    cut_encode(kind, n)
}

/// Checks parallel hybrid scan shape (`src/agg/hybrid/par_plan.c`).
pub extern "C" fn sift_rs_f6_hybrid_par_shape_ok(
    base_ok: bool,
    for_agg: bool,
    is_baserel: bool,
    is_other_member: bool,
    is_singleton: bool,
    f21: bool,
) -> bool {
    hybrid_par_shape_ok(
        base_ok,
        for_agg,
        is_baserel,
        is_other_member,
        is_singleton,
        f21,
    )
}

/// Scales parallel hybrid scan rows/startup/total cost (`src/agg/hybrid/par_plan.c`).
///
/// # Safety
/// Output pointers must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_hybrid_par_scale(
    nworkers: i32,
    leader_participation: bool,
    cost: f64,
    rows: f64,
    rows_out: *mut f64,
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    let (r, s, t) = hybrid_par_scale(nworkers, leader_participation, cost, rows);
    // SAFETY: output pointers are null-checked before writing.
    if let Some(o) = unsafe { rows_out.as_mut() } {
        *o = r;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(o) = unsafe { startup_out.as_mut() } {
        *o = s;
    }
    // SAFETY: output pointers are null-checked before writing.
    if let Some(o) = unsafe { total_out.as_mut() } {
        *o = t;
    }
}

/// Narrows `[lo, hi)` by a btree strategy (`src/agg/fuse/keys.c`).
///
/// # Safety
/// `lo` and `hi` must be valid mutable pointers.
pub unsafe extern "C" fn sift_rs_f6_fuse_narrow_bound(
    strategy: i32,
    v: i64,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    // SAFETY: caller passes valid mutable pointers (null-checked).
    let (Some(lo_r), Some(hi_r)) = (unsafe { lo.as_mut() }, unsafe { hi.as_mut() }) else {
        return false;
    };
    fuse_narrow_bound(strategy, v, lo_r, hi_r)
}

/// Filters and sorts fuse key spans (`src/agg/fuse/keys.c`).
///
/// # Safety
/// `spans_lo` and `spans_hi` must have at least `cap` writable elements (`cap >= n`).
pub unsafe extern "C" fn sift_rs_f6_fuse_finalize_spans(
    has_array: bool,
    lo: i64,
    hi: i64,
    spans_lo: *mut i64,
    spans_hi: *mut i64,
    n: u32,
    cap: u32,
) -> u32 {
    if spans_lo.is_null() || spans_hi.is_null() || cap == 0 {
        return 0;
    }
    let c = cap as usize;
    // SAFETY: caller guarantees `spans_lo` and `spans_hi` have `cap` writable elements.
    // SAFETY: caller guarantees `spans_hi` has `cap` writable elements.
    let (slo, shi) = unsafe {
        (
            slice::from_raw_parts_mut(spans_lo, c),
            slice::from_raw_parts_mut(spans_hi, c),
        )
    };
    fuse_finalize_spans(has_array, lo, hi, slo, shi, (n as usize).min(c)) as u32
}

/// Checks whether all grouping sets contain `bit` (`src/agg/plan/const_keys.c`).
///
/// # Safety
/// `set_masks` must have `nsets` valid elements when `nsets > 0`.
pub unsafe extern "C" fn sift_rs_f6_const_key_all_sets_have(
    set_masks: *const u32,
    nsets: u32,
    bit: i32,
) -> bool {
    if set_masks.is_null() || nsets == 0 {
        return false;
    }
    // SAFETY: caller guarantees `set_masks` has `nsets` readable elements.
    let s = unsafe { slice::from_raw_parts(set_masks, nsets as usize) };
    const_key_all_sets_have(s, bit)
}

/// Checks whether two grouping-set key bits have identical set presence (`src/agg/plan/const_keys.c`).
///
/// # Safety
/// `set_masks` must have `nsets` valid elements when `nsets > 0`.
pub unsafe extern "C" fn sift_rs_f6_const_key_same_set_presence(
    set_masks: *const u32,
    nsets: u32,
    bit_a: i32,
    bit_b: i32,
) -> bool {
    let s = if set_masks.is_null() || nsets == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `set_masks` has `nsets` readable elements.
        unsafe { slice::from_raw_parts(set_masks, nsets as usize) }
    };
    const_key_same_set_presence(s, bit_a, bit_b)
}

/// Computes path cost at `k` rows (`src/agg/plan/arm_note.c`).
pub extern "C" fn sift_rs_f6_path_cost_at_k(startup: f64, total: f64, rows: f64, k: f64) -> f64 {
    path_cost_at_k(startup, total, rows, k)
}

/// Selects the oldest evictable scope memo slot index, or `-1` (`src/col/scope/memo.c`).
///
/// # Safety
/// `populated`, `in_xact`, and `used_ticks` must have `n` readable elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f6_memo_ring_oldest_idx(
    populated: *const bool,
    in_xact: *const bool,
    used_ticks: *const u64,
    n: u32,
) -> i32 {
    if populated.is_null() || in_xact.is_null() || used_ticks.is_null() || n == 0 {
        return -1;
    }
    let len = n as usize;
    // SAFETY: caller guarantees all three slices have `n` readable elements.
    // SAFETY: caller guarantees `in_xact` has `n` readable elements.
    // SAFETY: caller guarantees `used_ticks` has `n` readable elements.
    let (pop, xact, ticks) = unsafe {
        (
            slice::from_raw_parts(populated, len),
            slice::from_raw_parts(in_xact, len),
            slice::from_raw_parts(used_ticks, len),
        )
    };
    memo_ring_oldest_idx(pop, xact, ticks).map_or(-1, |idx| idx as i32)
}
