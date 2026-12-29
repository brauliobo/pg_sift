use core::ffi::c_char;
use sift_plan_ir::{
    StepRunsGroupArgs, agg_kind_from_catalog_name, agg_kind_takes, arm_cost_within_fuzz,
    bin_step_gcd, calendar_values_count, json_float_to_int, plan_arm_from_name, refusal_cat_name,
    step_runs_group, step_unit_lookup, text_qual_op_classify, tid_column_first, tid_narrow,
};
use sift_planner::{
    RewriteApplyRoleArgs, const_key_all_sets_have, const_key_same_set_presence, cut_decode,
    cut_encode, fuse_finalize_spans, fuse_narrow_bound, hybrid_par_scale, hybrid_par_shape_ok,
    path_cost_at_k, rewrite_apply_role, rewrite_pass_at,
};
use sift_scope_plan::memo_ring_oldest_idx;
pub fn sift_rs_f6_refusal_cat_name(cat: u32) -> *const c_char {
    match refusal_cat_name(cat) {
        "eval-order" => c"eval-order".as_ptr(),
        "budget" => c"budget".as_ptr(),
        "child-unavailable" => c"child-unavailable".as_ptr(),
        _ => c"shape".as_ptr(),
    }
}
pub unsafe fn sift_rs_f6_plan_arm_from_name(name_ptr: *const u8, name_len: usize) -> u32 {
    if name_ptr.is_null() {
        return 0;
    }
    let bytes = unsafe { crate::guard::opt_slice(name_ptr, name_len) };
    let Ok(s) = core::str::from_utf8(bytes) else {
        return 0;
    };
    plan_arm_from_name(s)
}
pub unsafe fn sift_rs_f6_tid_narrow(op_code: u8, key: u64, lo: *mut u64, hi: *mut u64) {
    unsafe {
        let (Some(lo_ref), Some(hi_ref)) = (lo.as_mut(), hi.as_mut()) else {
            return;
        };
        tid_narrow(op_code, key, lo_ref, hi_ref);
    }
}
pub unsafe fn sift_rs_f6_agg_kind_from_name(
    name_ptr: *const u8,
    name_len: usize,
    is_star: bool,
    has_distinct: bool,
    kind_out: *mut u32,
) -> bool {
    unsafe {
        if name_ptr.is_null() {
            return false;
        }
        let bytes = crate::guard::opt_slice(name_ptr, name_len);
        let Ok(name) = core::str::from_utf8(bytes) else {
            return false;
        };
        let Some(k) = agg_kind_from_catalog_name(name, is_star, has_distinct) else {
            return false;
        };
        if let Some(out) = kind_out.as_mut() {
            *out = k;
        }
        true
    }
}
pub unsafe fn sift_rs_f6_step_unit_lookup(
    is_field: bool,
    name_ptr: *const u8,
    name_len: usize,
    us_out: *mut i64,
    len_out: *mut f64,
    cycle_out: *mut i32,
) -> bool {
    unsafe {
        if name_ptr.is_null() {
            return false;
        }
        let bytes = crate::guard::opt_slice(name_ptr, name_len);
        let Ok(name) = core::str::from_utf8(bytes) else {
            return false;
        };
        let Some(u) = step_unit_lookup(is_field, name) else {
            return false;
        };
        if let Some(o) = us_out.as_mut() {
            *o = u.us;
        }
        if let Some(o) = len_out.as_mut() {
            *o = u.len;
        }
        if let Some(o) = cycle_out.as_mut() {
            *o = u.cycle;
        }
        true
    }
}
#[derive(Debug)]
pub struct SiftRsF6StepRunsGroupArgs {
    pub n_raw: u16,
    pub us: i64,
    pub data: *const i64,
    pub valid: *const u64,
    pub in_mask: *const u64,
    pub offsets: *const i64,
    pub heads_mask: *mut u64,
    pub head_of: *mut u16,
}
pub unsafe fn sift_rs_f6_step_runs_group(
    SiftRsF6StepRunsGroupArgs {
        n_raw,
        us,
        data,
        valid,
        in_mask,
        offsets,
        heads_mask,
        head_of,
    }: SiftRsF6StepRunsGroupArgs,
) -> u16 {
    unsafe {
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
        let data_s = crate::guard::opt_slice(data, n);
        let valid_s = (!valid.is_null()).then(|| crate::guard::opt_slice(valid, words));
        let mask_s = crate::guard::opt_slice(in_mask, words);
        let offsets_s = (!offsets.is_null()).then(|| crate::guard::opt_slice(offsets, n));
        let (heads_s, head_of_s) = (
            crate::guard::opt_slice_mut(heads_mask, words),
            crate::guard::opt_slice_mut(head_of, n),
        );
        step_runs_group(StepRunsGroupArgs {
            n_raw,
            us,
            data: data_s,
            valid: valid_s,
            in_mask: mask_s,
            offsets: offsets_s,
            heads_mask: heads_s,
            head_of: head_of_s,
        })
    }
}
pub unsafe fn sift_rs_f6_json_float_to_int(int_bits: u8, f: f64, val_out: *mut i64) -> u8 {
    let (status, val) = json_float_to_int(int_bits, f);
    if let Some(o) = unsafe { val_out.as_mut() } {
        *o = val;
    }
    status
}
pub unsafe fn sift_rs_f6_text_qual_op(name_ptr: *const u8, name_len: usize) -> u8 {
    if name_ptr.is_null() {
        return 0;
    }
    let bytes = unsafe { crate::guard::opt_slice(name_ptr, name_len) };
    let Ok(name) = core::str::from_utf8(bytes) else {
        return 0;
    };
    text_qual_op_classify(name)
}
pub unsafe fn sift_rs_f6_rewrite_pass_at(
    idx: u32,
    pass_id_out: *mut u8,
    role_out: *mut u8,
    required_out: *mut u8,
) -> bool {
    unsafe {
        let Some(d) = rewrite_pass_at(idx as usize) else {
            return false;
        };
        if let Some(p) = pass_id_out.as_mut() {
            *p = d.pass_id;
        }
        if let Some(r) = role_out.as_mut() {
            *r = d.role;
        }
        if let Some(q) = required_out.as_mut() {
            *q = d.required_features;
        }
        true
    }
}
#[derive(Debug)]
pub struct SiftRsF6RewriteApplyRoleArgs {
    pub pass_id: u8,
    pub role: u8,
    pub scope_keys: i32,
    pub rows: *mut bool,
    pub priced: *mut bool,
    pub keyed: *mut bool,
    pub scoped: *mut bool,
    pub left_partials: *mut bool,
}
pub unsafe fn sift_rs_f6_rewrite_apply_role(
    SiftRsF6RewriteApplyRoleArgs {
        pass_id,
        role,
        scope_keys,
        rows,
        priced,
        keyed,
        scoped,
        left_partials,
    }: SiftRsF6RewriteApplyRoleArgs,
) {
    unsafe {
        let (Some(r), Some(p), Some(k), Some(s), Some(lp)) = (
            rows.as_mut(),
            priced.as_mut(),
            keyed.as_mut(),
            scoped.as_mut(),
            left_partials.as_mut(),
        ) else {
            return;
        };
        rewrite_apply_role(RewriteApplyRoleArgs {
            pass_id,
            role,
            scope_keys,
            rows: r,
            priced: p,
            keyed: k,
            scoped: s,
            left_partials: lp,
        });
    }
}
pub unsafe fn sift_rs_f6_cut_decode(location: i32, kind_out: *mut u32, n_out: *mut i32) {
    unsafe {
        let (k, n) = cut_decode(location);
        if let Some(ko) = kind_out.as_mut() {
            *ko = k;
        }
        if let Some(no) = n_out.as_mut() {
            *no = n;
        }
    }
}
pub unsafe fn sift_rs_f6_hybrid_par_scale(
    nworkers: i32,
    leader_participation: bool,
    cost: f64,
    rows: f64,
    rows_out: *mut f64,
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    unsafe {
        let (r, s, t) = hybrid_par_scale(nworkers, leader_participation, cost, rows);
        if let Some(o) = rows_out.as_mut() {
            *o = r;
        }
        if let Some(o) = startup_out.as_mut() {
            *o = s;
        }
        if let Some(o) = total_out.as_mut() {
            *o = t;
        }
    }
}
pub unsafe fn sift_rs_f6_fuse_narrow_bound(
    strategy: i32,
    v: i64,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    unsafe {
        let (Some(lo_r), Some(hi_r)) = (lo.as_mut(), hi.as_mut()) else {
            return false;
        };
        fuse_narrow_bound(strategy, v, lo_r, hi_r)
    }
}
pub unsafe fn sift_rs_f6_fuse_finalize_spans(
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
    let (slo, shi) = unsafe {
        (
            crate::guard::opt_slice_mut(spans_lo, c),
            crate::guard::opt_slice_mut(spans_hi, c),
        )
    };
    fuse_finalize_spans(has_array, lo, hi, slo, shi, (n as usize).min(c)) as u32
}
pub fn sift_rs_f6_const_key_all_sets_have(set_masks: &[u32], nsets: u32, bit: i32) -> bool {
    if set_masks.is_empty() || nsets == 0 {
        return false;
    }
    let s = set_masks;
    const_key_all_sets_have(s, bit)
}
pub fn sift_rs_f6_const_key_same_set_presence(
    set_masks: &[u32],
    _nsets: u32,
    bit_a: i32,
    bit_b: i32,
) -> bool {
    let s = set_masks;
    const_key_same_set_presence(s, bit_a, bit_b)
}
pub unsafe fn sift_rs_f6_memo_ring_oldest_idx(
    populated: *const bool,
    in_xact: *const bool,
    used_ticks: *const u64,
    n: u32,
) -> i32 {
    if populated.is_null() || in_xact.is_null() || used_ticks.is_null() || n == 0 {
        return -1;
    }
    let len = n as usize;
    let (pop, xact, ticks) = unsafe {
        (
            crate::guard::opt_slice(populated, len),
            crate::guard::opt_slice(in_xact, len),
            crate::guard::opt_slice(used_ticks, len),
        )
    };
    memo_ring_oldest_idx(pop, xact, ticks).map_or(-1, |idx| idx as i32)
}
pub fn sift_rs_f6_arm_cost_within_fuzz(scan: f64, normal: f64) -> bool {
    arm_cost_within_fuzz(scan, normal)
}
pub fn sift_rs_f6_tid_column_first(op_code: u8, col_on_left: bool) -> u8 {
    tid_column_first(op_code, col_on_left)
}
pub fn sift_rs_f6_agg_kind_takes(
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
pub fn sift_rs_f6_bin_step_gcd(iv_month: i32, iv_day: i32, iv_time: i64, origin: i64) -> i64 {
    bin_step_gcd(iv_month, iv_day, iv_time, origin)
}
pub fn sift_rs_f6_calendar_values_count(
    span_us: f64,
    unit_len: f64,
    unit_cycle: i32,
    calls: i32,
) -> f64 {
    calendar_values_count(span_us, unit_len, unit_cycle, calls)
}
pub fn sift_rs_f6_cut_encode(kind: u32, n: i32) -> i32 {
    cut_encode(kind, n)
}
pub fn sift_rs_f6_hybrid_par_shape_ok(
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
pub fn sift_rs_f6_path_cost_at_k(startup: f64, total: f64, rows: f64, k: f64) -> f64 {
    path_cost_at_k(startup, total, rows, k)
}
