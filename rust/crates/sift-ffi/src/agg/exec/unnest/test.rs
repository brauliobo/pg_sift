//! Thin FFI bridges for `src/agg/unnest/test.c` and `src/agg/unnest/test_dim_exec.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_agg_exec::unnest_test`.

use crate::agg::exec::scan::gather::sift_gather_width;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::agg::SVEC_F64;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest_test::{
    RowTestsScratch, advance_lookup_on_retry, apply_res_pred_to_keep, bitset_and_range,
    bitset_fill_range, bitset_or_range, build_matched_mask, dim_pay_vec_type_code,
    find_first_pass_or_late_err, init_chunk_mask, rebase_offsets,
};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::spec::{CSiftAggExt, CSiftAggXCmp, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS};
use crate::agg::exec::abi::vec::CSiftVec;
use crate::agg::exec::common::aggk;
use crate::agg::exec::scan::gather::sift_vec_gather;
use crate::agg2_planner_ffi::CSiftArrayLayout;
use crate::agg2_planner_ffi::unnest_core::sift_unnest_any;

/// C-ABI mirror of `SiftAggStreamIn` (`src/agg/unnest/test.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStreamIn {
    pub lay: *const CSiftArrayLayout,
    pub doc_valid: *const u64,
    pub ev: *const CSiftVec,
}

type EvalStepCb = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    *const CSiftVec,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;

type EvalPartCb = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    c_int,
    *const CSiftVec,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;

type EvalOrArmCb = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    c_int,
    *const CSiftVec,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;

type EvalDimCb = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    *const CSiftVec,
    *const CSiftVec,
    *const u32,
    u32,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;

type DimOnPredCb = unsafe extern "C" fn(
    *mut c_void,
    *const u64,
    *mut *const bool,
    *mut *const usize,
    *mut SiftErrBuf,
) -> SiftStatus;

/// Allocates a Rust-owned `RowTestsScratch` buffer handle.
pub(crate) fn sift_rs_un_row_tests_buf_new() -> *mut c_void {
    Box::into_raw(Box::new(RowTestsScratch::new())).cast()
}

/// Drops a Rust-owned `RowTestsScratch` buffer handle.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_un_row_tests_buf_new`.
pub(crate) unsafe extern "C" fn sift_rs_un_row_tests_buf_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created by `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RowTestsScratch>()) });
    }
}

/// Runs the chunked element-evaluation loop (`sift_agg_elem_eval`).
///
/// # Safety
/// `ev`, `keep`, `step_cb`, and `err` must be valid; `active` is null or covers `ceil(hi/64)`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_elem_eval_chunks(
    nsteps: c_int,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    active: *const u64,
    keep: *mut u64,
    cb_ctx: *mut c_void,
    step_cb: EvalStepCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if lo >= hi || keep.is_null() {
        return SiftStatus::Ok;
    }
    let total_words = (hi as usize).div_ceil(64);
    // SAFETY: `active` (when non-null) and `keep` cover `total_words` u64s.
    let (act_opt, keep_s) = unsafe {
        (
            if active.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(active, total_words))
            },
            slice::from_raw_parts_mut(keep, total_words),
        )
    };

    let mut at = lo - (lo % 64);
    while at < hi {
        let mut chunk = [0u64; VEC_WORDS];
        let (cnt, words) = init_chunk_mask(lo, hi, at, act_opt, &mut chunk);
        for k in 0..nsteps {
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C step evaluator.
            let st = unsafe { step_cb(cb_ctx, k, ev, at, cnt, chunk.as_mut_ptr(), err) };
            if !st.is_ok() {
                return st;
            }
        }
        let base_w = (at / 64) as usize;
        keep_s[base_w..base_w + (words as usize)].copy_from_slice(&chunk[..words as usize]);
        at = at.saturating_add(VEC_LEN as u32);
    }
    SiftStatus::Ok
}

/// Evaluates comparison `cmp` over `[lo, hi)` between element vec `e` and gathered `outer` vec.
///
/// # Safety
/// `buf`, `cmp`, `e`, `outer`, and `out` must be valid; `idx` is null or covers `hi` entries.
unsafe fn eval_cmp_rows(
    buf: &mut RowTestsScratch,
    cmp: &CSiftAggXCmp,
    e: *const CSiftVec,
    outer: *const CSiftVec,
    idx: *const u32,
    lo: u32,
    hi: u32,
    out: &mut [u64],
) {
    // SAFETY: `e` and `outer` are valid `SiftVec`s; `aggk()` is the static kernel table.
    unsafe {
        let ev = &*e;
        let kern = aggk();
        let mut at = lo - (lo % 64);
        while at < hi {
            let cnt = (VEC_LEN as u32).min(hi - at);
            let a = ev.data.cast::<u8>().add((at as usize) * 8);
            let mut g = core::mem::MaybeUninit::<CSiftVec>::zeroed().assume_init();
            let idx_ptr = if idx.is_null() {
                buf.zero.as_ptr()
            } else {
                idx.add(at as usize)
            };
            sift_vec_gather(
                &mut g,
                buf.gvalid.as_mut_ptr(),
                buf.gdata.as_mut_ptr().cast::<c_void>(),
                outer,
                idx_ptr,
                cnt,
            );
            let mut bits = [0u64; VEC_WORDS];
            if ev.r#type == SVEC_F64 {
                (kern.cmp2_f64)(
                    bits.as_mut_ptr(),
                    a.cast::<f64>(),
                    g.data.cast::<f64>(),
                    cnt as u16,
                    cmp.op as u32,
                );
            } else {
                (kern.cmp2_i64)(
                    bits.as_mut_ptr(),
                    a.cast::<i64>(),
                    g.data.cast::<i64>(),
                    cnt as u16,
                    cmp.op as u32,
                );
            }
            let words = (cnt as usize).div_ceil(64);
            let base_w = (at / 64) as usize;
            if ev.valid.is_null() {
                for w in 0..words {
                    out[base_w + w] = bits[w] & buf.gvalid[w];
                }
            } else {
                let e_valid = slice::from_raw_parts(ev.valid.add(base_w), words);
                for w in 0..words {
                    out[base_w + w] = bits[w] & buf.gvalid[w] & e_valid[w];
                }
            }
            at = at.saturating_add(VEC_LEN as u32);
        }
    }
}

/// Evaluates comparisons and OR-groups for test `k` over `[lo, hi)` updating `buf.keep`.
#[allow(clippy::too_many_arguments)]
unsafe fn eval_keep_cmps(
    buf: &mut RowTestsScratch,
    x: &CSiftAggExt,
    k: c_int,
    n_ors: c_int,
    ev: *const CSiftVec,
    outer_cols: &[*const CSiftVec; SIFT_AGG_XCMPS],
    use_par: bool,
    lo: u32,
    hi: u32,
    cb_ctx: *mut c_void,
    or_cb: EvalOrArmCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let xt = &x.test[k as usize];
    let ncmps = xt.ncmps.max(0) as usize;
    let par_ptr = if use_par {
        buf.par.as_ptr()
    } else {
        ptr::null()
    };

    let apply_cmp_group = |buf: &mut RowTestsScratch, target_group: c_int, into_any: bool| {
        for (c, &outer_c) in outer_cols.iter().enumerate().take(ncmps) {
            let cmp = xt.cmp[c];
            if cmp.group != target_group {
                continue;
            }
            let mut arm = core::mem::take(&mut buf.arm);
            // SAFETY: `ev` covers `cmp.elem`, `outer_c` is valid, `par_ptr` covers `hi`.
            unsafe {
                eval_cmp_rows(
                    buf,
                    &cmp,
                    ev.add(cmp.elem as usize),
                    outer_c,
                    par_ptr,
                    lo,
                    hi,
                    &mut arm,
                );
            }
            if into_any {
                bitset_or_range(&mut buf.any, &arm, lo, hi);
            } else {
                bitset_and_range(&mut buf.keep, &arm, lo, hi);
            }
            buf.arm = arm;
        }
    };
    apply_cmp_group(buf, 0, false);
    for g_idx in 0..n_ors {
        bitset_fill_range(&mut buf.any, lo, hi, 0);
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C evaluator for OR-arm `g_idx`.
        let st = unsafe { or_cb(cb_ctx, k, g_idx, ev, lo, hi, buf.any.as_mut_ptr(), err) };
        if !st.is_ok() {
            return st;
        }
        apply_cmp_group(buf, g_idx + 1, true);
        bitset_and_range(&mut buf.keep, &buf.any, lo, hi);
    }
    SiftStatus::Ok
}

/// Full Rust driver for `sift_agg_row_tests_eval_mask` (`src/agg/unnest/test.c`).
///
/// # Safety
/// All pointers must be valid for the declared `x.ntests` / `SIFT_VEC_WORDS` bounds.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_row_tests_eval_mask(
    buf_ptr: *mut c_void,
    x_ptr: *const CSiftAggExt,
    nparts: *const c_int,
    n_ors: *const c_int,
    streams_in: *const CSiftAggStreamIn,
    col: *const CSiftVec,
    outer: *const c_int,
    rows: *const u64,
    test_mask: u32,
    yes: *mut [u64; VEC_WORDS],
    known: *mut [u64; VEC_WORDS],
    cb_ctx: *mut c_void,
    part_cb: EvalPartCb,
    or_cb: EvalOrArmCb,
    dim_cb: EvalDimCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if buf_ptr.is_null() || x_ptr.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: caller guarantees valid `RowTestsScratch`, `SiftAggExt`, and arrays.
    let (buf, x) = unsafe { (&mut *buf_ptr.cast::<RowTestsScratch>(), &*x_ptr) };
    let ntests = x.ntests.max(0) as usize;
    let mut par_of: c_int = -1;

    for k in 0..ntests {
        if ((test_mask >> k) & 1) == 0 {
            continue;
        }
        let xt = &x.test[k];
        // SAFETY: `streams_in` covers `xt.stream` and `st_in.lay` is valid.
        let (st_in, src_lay) = unsafe {
            let si = &*streams_in.add(xt.stream as usize);
            (si, &*si.lay)
        };
        let np_plus1 = (src_lay.n_parents as usize) + 1;
        let mut offsets = [0u32; VEC_LEN + 1];
        // SAFETY: `src_lay.offsets` covers `n_parents + 1`.
        let src_offs = unsafe { slice::from_raw_parts(src_lay.offsets, np_plus1) };
        let (base, lo, hi) = rebase_offsets(src_offs, &mut offsets[..np_plus1]);

        let lay = CSiftArrayLayout {
            n_parents: src_lay.n_parents,
            n_elems: src_lay.n_elems,
            block_elem_off: src_lay.block_elem_off,
            lengths: src_lay.lengths,
            offsets: offsets.as_ptr(),
        };
        // SAFETY: `yes` and `known` cover `ntests` entries of `[u64; VEC_WORDS]`.
        let (yes_k, known_k) =
            unsafe { ((*yes.add(k)).as_mut_ptr(), (*known.add(k)).as_mut_ptr()) };

        if lo == hi {
            // SAFETY: `lay`, `rows`, `st_in.doc_valid`, `yes_k`, `known_k` are valid.
            unsafe {
                sift_unnest_any(&lay, ptr::null(), rows, st_in.doc_valid, yes_k, known_k);
            }
            continue;
        }
        buf.reserve(hi as usize);
        let stream_elem = if xt.stream == 0 {
            &x.elem
        } else {
            &x.streams[(xt.stream - 1) as usize]
        };
        let stream_ncols = stream_elem.ncols.max(0) as usize;
        // SAFETY: zero-initialized `CSiftVec` array; all active entries are overwritten below.
        let mut ev = unsafe {
            [core::mem::MaybeUninit::<CSiftVec>::zeroed().assume_init(); SIFT_AGG_XELEM_COLS]
        };
        for (e, dst) in ev.iter_mut().enumerate().take(stream_ncols) {
            // SAFETY: `st_in.ev` covers `stream_ncols`; `base` is within `v.data` and 64-aligned.
            let v = unsafe {
                let mut v = *st_in.ev.add(e);
                if !v.data.is_null() {
                    let w = sift_gather_width(v.r#type);
                    v.data = v.data.cast::<u8>().add((base as usize) * w).cast();
                }
                if !v.valid.is_null() {
                    v.valid = v.valid.add((base / 64) as usize);
                }
                v
            };
            *dst = v;
        }
        if (xt.ncmps > 0 || xt.dim >= 0) && par_of != xt.stream {
            buf.fill_parents(&offsets[..np_plus1]);
        }
        if xt.ncmps > 0 || xt.dim >= 0 {
            par_of = xt.stream;
        }
        let mut outer_cols = [ptr::null::<CSiftVec>(); SIFT_AGG_XCMPS];
        for (c, dst) in outer_cols
            .iter_mut()
            .enumerate()
            .take(xt.ncmps.max(0) as usize)
        {
            // SAFETY: `outer` covers `ntests * SIFT_AGG_XCMPS` and `col` covers `idx`.
            *dst = unsafe {
                let idx = *outer.add(k * SIFT_AGG_XCMPS + c);
                col.add(idx as usize)
            };
        }
        // SAFETY: `nparts` and `n_ors` cover `ntests`.
        let (np_k, no_k) = unsafe { (*nparts.add(k), *n_ors.add(k)) };

        for i in 0..np_k {
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C part qual evaluator.
            let st = unsafe {
                part_cb(
                    cb_ctx,
                    k as c_int,
                    i,
                    ev.as_ptr(),
                    lo,
                    hi,
                    buf.keep.as_mut_ptr(),
                    err,
                )
            };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: evaluates comparisons and OR groups.
            let st2 = unsafe {
                eval_keep_cmps(
                    buf,
                    x,
                    k as c_int,
                    no_k,
                    ev.as_ptr(),
                    &outer_cols,
                    true,
                    lo,
                    hi,
                    cb_ctx,
                    or_cb,
                    err,
                )
            };
            if !st2.is_ok() {
                return st2;
            }
            if xt.dim >= 0 {
                // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C dim residual evaluator.
                let st3 = unsafe {
                    dim_cb(
                        cb_ctx,
                        k as c_int,
                        ev.as_ptr(),
                        col,
                        buf.par.as_ptr(),
                        0,
                        lo,
                        hi,
                        buf.keep.as_mut_ptr(),
                        err,
                    )
                };
                if !st3.is_ok() {
                    return st3;
                }
            }
            let r_in = if i == 0 { rows } else { buf.prior.as_ptr() };
            let kn_out = if i == 0 {
                known_k
            } else {
                buf.scratch.as_mut_ptr()
            };
            // SAFETY: `lay`, `buf.keep`, `r_in`, `st_in.doc_valid`, `yes_k`, `kn_out` are valid.
            unsafe {
                sift_unnest_any(
                    &lay,
                    buf.keep.as_ptr(),
                    r_in,
                    st_in.doc_valid,
                    yes_k,
                    kn_out,
                );
                buf.prior
                    .copy_from_slice(slice::from_raw_parts(yes_k, VEC_WORDS));
            }
        }
    }
    SiftStatus::Ok
}

/// Full Rust driver for `sift_agg_row_test_one` (`src/agg/unnest/test.c`).
///
/// Sets `*late_err_idx_out` to the failing element index (`-1` when no late error should be raised).
///
/// # Safety
/// All pointers must be valid for their declared bounds.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_row_test_one(
    buf_ptr: *mut c_void,
    x_ptr: *const CSiftAggExt,
    k: c_int,
    nparts_k: c_int,
    n_ors_k: c_int,
    ev: *const CSiftVec,
    nel: u32,
    outer: *const CSiftVec,
    col: *const CSiftVec,
    row: u32,
    late_ptrs: *const *const c_void,
    cb_ctx: *mut c_void,
    part_cb: EvalPartCb,
    or_cb: EvalOrArmCb,
    dim_cb: EvalDimCb,
    passed_out: *mut bool,
    late_err_idx_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `passed_out` and `late_err_idx_out`.
    unsafe {
        *passed_out = false;
        *late_err_idx_out = -1;
    }
    if buf_ptr.is_null() || x_ptr.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: caller provides valid `RowTestsScratch` and `SiftAggExt`.
    let (buf, x) = unsafe { (&mut *buf_ptr.cast::<RowTestsScratch>(), &*x_ptr) };
    let xt = &x.test[k as usize];
    buf.reserve(nel as usize);

    let mut outer_cols = [ptr::null::<CSiftVec>(); SIFT_AGG_XCMPS];
    for (c, dst) in outer_cols
        .iter_mut()
        .enumerate()
        .take(xt.ncmps.max(0) as usize)
    {
        // SAFETY: `outer` covers `xt.ncmps`.
        *dst = unsafe { outer.add(c) };
    }
    let late_flags: Option<Vec<bool>> = if late_ptrs.is_null() || nel == 0 {
        None
    } else {
        // SAFETY: `late_ptrs` covers `nel` entries.
        let s = unsafe { slice::from_raw_parts(late_ptrs, nel as usize) };
        Some(s.iter().map(|p| !p.is_null()).collect())
    };

    for i in 0..nparts_k {
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C part qual evaluator.
        let st = unsafe { part_cb(cb_ctx, k, i, ev, 0, nel, buf.keep.as_mut_ptr(), err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: evaluates comparisons and OR groups.
        let st2 = unsafe {
            eval_keep_cmps(
                buf,
                x,
                k,
                n_ors_k,
                ev,
                &outer_cols,
                false,
                0,
                nel,
                cb_ctx,
                or_cb,
                err,
            )
        };
        if !st2.is_ok() {
            return st2;
        }
        if xt.dim >= 0 {
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C dim residual evaluator.
            let st3 = unsafe {
                dim_cb(
                    cb_ctx,
                    k,
                    ev,
                    col,
                    ptr::null(),
                    row,
                    0,
                    nel,
                    buf.keep.as_mut_ptr(),
                    err,
                )
            };
            if !st3.is_ok() {
                return st3;
            }
        }
        match find_first_pass_or_late_err(&buf.keep, nel, late_flags.as_deref()) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(e_idx) => {
                // SAFETY: `late_err_idx_out` is writable.
                unsafe { *late_err_idx_out = e_idx as c_int };
                return SiftStatus::Ok;
            }
        }
    }
    // SAFETY: `passed_out` is writable.
    unsafe { *passed_out = true };
    SiftStatus::Ok
}

/// Maps `(is_native, agg_class)` to `SiftVecType` (`dim_pay_vec_type` in `test_dim_exec.c`).
pub(crate) fn sift_rs_un_dim_pay_vec_type(is_native: bool, agg_class: u32) -> u32 {
    dim_pay_vec_type_code(is_native, agg_class)
}

/// Runs the `filter_lookup_on` retry loop (`src/agg/unnest/test_dim_exec.c`).
///
/// # Safety
/// `bs_mask`, `matches`, and `next_chain` (when `!dense`) must cover their declared lengths.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_dim_filter_on(
    cnt: u32,
    bs_mask: *const u64,
    matches: *mut u32,
    dense: bool,
    next_chain: *const u32,
    dim_nrows: u32,
    cb_ctx: *mut c_void,
    eval_cb: DimOnPredCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let words = (cnt as usize).div_ceil(64).min(VEC_WORDS);
    if words == 0 || bs_mask.is_null() || matches.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: caller provides `words` mask words, `cnt` match entries, and `dim_nrows` next chain.
    let (bs_m, mat, next_s) = unsafe {
        (
            slice::from_raw_parts(bs_mask, words),
            slice::from_raw_parts_mut(matches, cnt as usize),
            if dense || next_chain.is_null() {
                &[][..]
            } else {
                slice::from_raw_parts(next_chain, dim_nrows as usize)
            },
        )
    };
    let mut obs_mask = [0u64; VEC_WORDS];
    let mut pending = build_matched_mask(bs_m, words, mat, &mut obs_mask);
    let mut truthy = [false; VEC_LEN];

    while pending != 0 {
        let mut isnull_ptr: *const bool = ptr::null();
        let mut vals_ptr: *const usize = ptr::null();
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `eval_pred` callback.
        let st = unsafe {
            eval_cb(
                cb_ctx,
                obs_mask.as_ptr(),
                &mut isnull_ptr,
                &mut vals_ptr,
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: `isnull_ptr` and `vals_ptr` cover `cnt` PG Datum entries.
        let (nul_s, val_s) = unsafe {
            (
                slice::from_raw_parts(isnull_ptr, cnt as usize),
                slice::from_raw_parts(vals_ptr, cnt as usize),
            )
        };
        for r in 0..(cnt as usize) {
            truthy[r] = val_s[r] != 0;
        }
        pending = advance_lookup_on_retry(
            &mut obs_mask,
            words,
            nul_s,
            &truthy[..cnt as usize],
            mat,
            dense,
            next_s,
        );
    }
    SiftStatus::Ok
}

/// Applies evaluated PG residual predicate `(isnull, vals)` to `keep` (`sift_agg_dim_test_eval`).
///
/// # Safety
/// `keep`, `bs_mask`, `isnull`, and `vals` must cover their declared counts.
pub(crate) unsafe fn sift_rs_un_dim_apply_res(
    keep: *mut u64,
    at_word: u32,
    bs_mask: *const u64,
    cnt: u32,
    isnull: *const bool,
    vals: *const usize,
) {
    let words = (cnt as usize).div_ceil(64).min(VEC_WORDS);
    if words == 0 || keep.is_null() || bs_mask.is_null() || isnull.is_null() || vals.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid slices covering `at_word + words` and `cnt`.
    let (k_s, b_s, n_s, v_s) = unsafe {
        (
            slice::from_raw_parts_mut(keep, (at_word as usize) + words),
            slice::from_raw_parts(bs_mask, words),
            slice::from_raw_parts(isnull, cnt as usize),
            slice::from_raw_parts(vals, cnt as usize),
        )
    };
    let mut truthy = [false; VEC_LEN];
    for r in 0..(cnt as usize) {
        truthy[r] = v_s[r] != 0;
    }
    apply_res_pred_to_keep(
        k_s,
        at_word as usize,
        b_s,
        words,
        n_s,
        &truthy[..cnt as usize],
    );
}
