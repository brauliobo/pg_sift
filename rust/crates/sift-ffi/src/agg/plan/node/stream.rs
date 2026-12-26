//! Thin C-ABI shim and host adapter for `src/agg/stream.c`, backed by
//! `#![forbid(unsafe_code)]` `sift_agg_vexpr::stream_ops`.

use core::ffi::{CStr, c_char, c_int, c_void};
pub use sift_pg_agg_exec::shared::plan_node_stream::{
    CStreamAggSpec, CStreamArgs, CStreamBinSpec, CStreamValSpec,
};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::stream_ops::{
    RawAggInfo, RawKeyInfo, StreamAggSpec, StreamDatumPlan, StreamHost, StreamKeyWidth,
    StreamSpecState, StreamValSpec, build_stream_spec, classify_stream_agg, compute_stream_costs,
    date_trunc_fixed_bin, fill_stream_batch_sel, plan_stream_datum, run_stream_upper_paths,
    stream_is_parallel_safe, stream_key_width,
};
use sift_host::SiftError;
use sift_vec::VEC_WORDS;

use crate::agg::plan::common::write_opt;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

const SOP_PLAN_ELIGIBLE: u32 = 1;
const SOP_PLAN_NSOURCES: u32 = 2;
const SOP_PLAN_SRC_USABLE: u32 = 3;
const SOP_PLAN_TRY_SRC: u32 = 4;
const SOP_SPEC_COUNTS: u32 = 5;
const SOP_SPEC_ALLOC: u32 = 6;
const SOP_SPEC_READ_KEY: u32 = 7;
const SOP_SPEC_READ_AGG: u32 = 8;
const SOP_SPEC_INTERN_FILTER: u32 = 9;
const SOP_SPEC_COMMIT: u32 = 10;

#[inline]
fn stream_op(ctx: *mut c_void, op: u32, a: &mut CStreamArgs) -> Result<(), SiftError> {
    a.ctx = ctx;
    // SAFETY: `stream_host_rs` wraps all PG operations in `SIFT_HOST_TRY`.
    unsafe { crate::agg_core_b_ffi::stream_plan::stream_host_rs(op, a) }
}

struct StreamBridge {
    ctx: *mut c_void,
}

impl StreamHost for StreamBridge {
    type Err = SiftError;

    fn plan_eligible(&mut self) -> Result<bool, Self::Err> {
        let mut a = CStreamArgs::default();
        stream_op(self.ctx, SOP_PLAN_ELIGIBLE, &mut a)?;
        Ok(a.flag_a)
    }

    fn plan_nsources(&mut self) -> Result<usize, Self::Err> {
        let mut a = CStreamArgs::default();
        stream_op(self.ctx, SOP_PLAN_NSOURCES, &mut a)?;
        Ok(a.i32_a.max(0) as usize)
    }

    fn plan_source_usable_ordered(&mut self, idx: usize) -> Result<bool, Self::Err> {
        let mut a = CStreamArgs {
            i32_a: idx as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, SOP_PLAN_SRC_USABLE, &mut a)?;
        Ok(a.flag_a)
    }

    fn plan_try_source(&mut self, idx: usize) -> Result<(), Self::Err> {
        let mut a = CStreamArgs {
            i32_a: idx as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, SOP_PLAN_TRY_SRC, &mut a)
    }

    fn spec_counts(&mut self) -> Result<(usize, usize), Self::Err> {
        let mut a = CStreamArgs::default();
        stream_op(self.ctx, SOP_SPEC_COUNTS, &mut a)?;
        Ok((a.i32_a.max(0) as usize, a.i32_b.max(0) as usize))
    }

    fn spec_alloc(&mut self, nkeys: usize, naggs: usize) -> Result<(), Self::Err> {
        let mut a = CStreamArgs {
            i32_a: nkeys as i32,
            i32_b: naggs as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, SOP_SPEC_ALLOC, &mut a)
    }

    fn spec_read_key(&mut self, i: usize) -> Result<Option<RawKeyInfo>, Self::Err> {
        let mut a = CStreamArgs {
            i32_a: i as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, SOP_SPEC_READ_KEY, &mut a)?;
        if !a.flag_a {
            return Ok(None);
        }
        let bin = if a.flag_b {
            Some((a.i64_a, a.i64_b))
        } else {
            None
        };
        Ok(Some(RawKeyInfo {
            slot: a.i32_b,
            vec_type: a.u32_a,
            typid: a.u32_b,
            bin,
        }))
    }

    fn spec_read_agg(&mut self, j: usize) -> Result<Option<RawAggInfo>, Self::Err> {
        let mut a = CStreamArgs {
            i32_a: j as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, SOP_SPEC_READ_AGG, &mut a)?;
        if !a.flag_a {
            return Ok(None);
        }
        Ok(Some(RawAggInfo {
            kind: a.i32_b,
            restype: a.u32_a,
            nargs: a.i32_c,
            filter_ptr: a.ptr_a as usize,
            arg_slot: a.i32_d,
            arg_vec_type: a.u32_b,
            arg_typid: a.u32_c,
            arg_scale: a.i64_a as i32,
        }))
    }

    fn spec_intern_filter(&mut self, filter_ptr: usize) -> Result<i32, Self::Err> {
        let mut a = CStreamArgs {
            ptr_a: filter_ptr as *mut c_void,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, SOP_SPEC_INTERN_FILTER, &mut a)?;
        Ok(a.i32_a)
    }

    fn spec_commit(&mut self, st: &StreamSpecState) -> Result<(), Self::Err> {
        let bins: Vec<CStreamBinSpec> = st.bins.iter().map(CStreamBinSpec::from).collect();
        let vals: Vec<CStreamValSpec> = st.vals.iter().map(CStreamValSpec::from).collect();
        let aggs: Vec<CStreamAggSpec> = st.aggs.iter().map(CStreamAggSpec::from).collect();
        let mut commit_ptrs: [*const c_void; 5] = [
            st.key_slots.as_ptr().cast::<c_void>(),
            st.key_typids.as_ptr().cast::<c_void>(),
            bins.as_ptr().cast::<c_void>(),
            vals.as_ptr().cast::<c_void>(),
            aggs.as_ptr().cast::<c_void>(),
        ];
        let mut a = CStreamArgs {
            ptr_a: commit_ptrs.as_mut_ptr().cast::<c_void>(),
            i32_a: st.key_slots.len() as i32,
            i32_b: bins.len() as i32,
            i32_c: vals.len() as i32,
            i32_d: aggs.len() as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, SOP_SPEC_COMMIT, &mut a)
    }
}

/// Classifies a built-in aggregate name for streaming aggregation (`-1` if unsupported).
///
/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_stream_agg_kind(name: *const c_char, aggstar: bool) -> c_int {
    if name.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees `name` is a valid NUL-terminated string.
    let Ok(s) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return -1;
    };
    classify_stream_agg(s, aggstar).unwrap_or(-1)
}

/// Maps `date_trunc` fixed unit string to `(stride_us, origin_us)`.
///
/// # Safety
/// `unit` must be null or a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_stream_date_trunc_bin(
    unit: *const c_char,
    stride_out: *mut i64,
    origin_out: *mut i64,
) -> bool {
    if unit.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `unit` is a valid NUL-terminated string.
    let Ok(s) = unsafe { CStr::from_ptr(unit) }.to_str() else {
        return false;
    };
    let Some((stride, origin)) = date_trunc_fixed_bin(s) else {
        return false;
    };
    // SAFETY: output pointers are valid when non-null.
    unsafe {
        write_opt(stride_out, stride);
        write_opt(origin_out, origin);
    }
    true
}

/// Returns key datum width code: `0` = int16, `1` = int32, `2` = int64.
pub extern "C" fn sift_rs_stream_key_width(typid: u32) -> c_int {
    match stream_key_width(typid) {
        StreamKeyWidth::I16 => 0,
        StreamKeyWidth::I32 => 1,
        StreamKeyWidth::I64 => 2,
    }
}

/// Classifies how to materialize a streaming aggregate slot into a PG `Datum`.
///
/// Return tags:
/// `0` Null, `1` Count(i64_out), `2` NanNumeric, `3` OverflowFloat8, `4` OverflowBigint,
/// `5` Float8(f64_out), `6` Int64(i64_out), `7` NumericSum, `8` NumericAvg,
/// `9` NumericMinMax(i64_out), `10` IntKeyMinMax(i64_out).
///
/// # Safety
/// `i64_out` and `f64_out` must be valid writable pointers when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_stream_plan_datum(
    kind: c_int,
    restype: u32,
    is_f64: bool,
    has_val: bool,
    group_rows: u64,
    v_n: u64,
    v_n_nan: u64,
    v_sum_lo: u64,
    v_sum_hi: i64,
    v_min: i64,
    v_max: i64,
    v_fsum: f64,
    v_fsum_overflow: bool,
    v_fmin: f64,
    v_fmax: f64,
    i64_out: *mut i64,
    f64_out: *mut f64,
) -> c_int {
    match plan_stream_datum(
        kind,
        restype,
        is_f64,
        has_val,
        group_rows,
        v_n,
        v_n_nan,
        v_sum_lo,
        v_sum_hi,
        v_min,
        v_max,
        v_fsum,
        v_fsum_overflow,
        v_fmin,
        v_fmax,
    ) {
        StreamDatumPlan::Null => 0,
        StreamDatumPlan::Count(v) => {
            // SAFETY: `i64_out` is valid when non-null.
            unsafe { write_opt(i64_out, v) };
            1
        }
        StreamDatumPlan::NanNumeric => 2,
        StreamDatumPlan::OverflowFloat8 => 3,
        StreamDatumPlan::OverflowBigint => 4,
        StreamDatumPlan::Float8(v) => {
            // SAFETY: `f64_out` is valid when non-null.
            unsafe { write_opt(f64_out, v) };
            5
        }
        StreamDatumPlan::Int64(v) => {
            // SAFETY: `i64_out` is valid when non-null.
            unsafe { write_opt(i64_out, v) };
            6
        }
        StreamDatumPlan::NumericSum => 7,
        StreamDatumPlan::NumericAvg => 8,
        StreamDatumPlan::NumericMinMax(v) => {
            // SAFETY: `i64_out` is valid when non-null.
            unsafe { write_opt(i64_out, v) };
            9
        }
        StreamDatumPlan::IntKeyMinMax(v) => {
            // SAFETY: `i64_out` is valid when non-null.
            unsafe { write_opt(i64_out, v) };
            10
        }
    }
}

/// Fills `dst_mask` (`VEC_WORDS`) from optional `src_mask` for `n` rows (`batch_sel`).
///
/// # Safety
/// `dst_mask` covers `VEC_WORDS`; `src_mask`, if non-null, covers `(n + 63) / 64` words.
pub unsafe extern "C" fn sift_rs_stream_batch_sel(
    dst_mask: *mut u64,
    src_mask: *const u64,
    n: u16,
    all_active_out: *mut bool,
) -> u16 {
    let words = (n as usize).div_ceil(64);
    // SAFETY: caller guarantees valid slice lengths.
    let (dst, src) = unsafe {
        (
            opt_slice_mut(dst_mask, VEC_WORDS),
            (!src_mask.is_null()).then(|| opt_slice(src_mask, words)),
        )
    };
    let (active, all) = fill_stream_batch_sel(dst, src, n);
    // SAFETY: `all_active_out` is valid when non-null.
    unsafe { write_opt(all_active_out, all) };
    active
}

/// Computes streaming aggregate path costs (`stream_try`).
///
/// # Safety
/// `startup_out` and `total_out` must be valid writable pointers when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_stream_path_costs(
    open: f64,
    scan: f64,
    cached: f64,
    groups: f64,
    cpu_operator_cost: f64,
    cpu_tuple_cost: f64,
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    let (startup, total) = compute_stream_costs(
        open,
        scan,
        cached,
        groups,
        cpu_operator_cost,
        cpu_tuple_cost,
    );
    // SAFETY: output pointers are valid when non-null.
    unsafe {
        write_opt(startup_out, startup);
        write_opt(total_out, total);
    }
}

/// Computes `stream_parallel_safe`.
///
/// # Safety
/// `aggs` covers `naggs` entries; `vals` covers `nvals` entries.
pub unsafe extern "C" fn sift_rs_stream_parallel_safe(
    base_safe: bool,
    exact_float: bool,
    aggs: *const CStreamAggSpec,
    naggs: c_int,
    vals: *const CStreamValSpec,
    nvals: c_int,
) -> bool {
    let na = naggs.max(0) as usize;
    let nv = nvals.max(0) as usize;
    // SAFETY: caller guarantees valid slices of `na` and `nv`.
    let (raw_aggs, raw_vals) = unsafe { (opt_slice(aggs, na), opt_slice(vals, nv)) };
    let safe_aggs: Vec<StreamAggSpec> = raw_aggs.iter().map(StreamAggSpec::from).collect();
    let safe_vals: Vec<StreamValSpec> = raw_vals.iter().map(StreamValSpec::from).collect();
    stream_is_parallel_safe(base_safe, exact_float, &safe_aggs, &safe_vals)
}

/// Drives `sift_agg_stream_spec` via safe Rust `build_stream_spec`.
///
/// # Safety
/// `ctx`, `ok_out`, and `err` satisfy C-ABI contracts.
pub unsafe extern "C" fn sift_rs_stream_build_spec(
    ctx: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut host = StreamBridge { ctx };
        let ok = build_stream_spec(&mut host)?;
        // SAFETY: `ok_out` is valid when non-null.
        unsafe { write_opt(ok_out, ok) };
        Ok(())
    })
}

/// Drives `sift_agg_stream_upper_paths` via safe Rust `run_stream_upper_paths`.
///
/// # Safety
/// `ctx` and `err` satisfy C-ABI contracts.
pub unsafe extern "C" fn sift_rs_stream_upper_paths(
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut host = StreamBridge { ctx };
        run_stream_upper_paths(&mut host)
    })
}
