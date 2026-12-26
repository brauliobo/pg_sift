//! Streaming window lifecycle (`create`/`free`/`stats`) and batch stepping (`src/agg/window.c`).

use crate::agg::exec::group::abi::SIFT_SEL_SLACK;
use crate::agg::exec::spill::rows_abi::SIFT_VEC_ALIGN;
use crate::agg::exec::spill::rows_abi::SIFT_VEC_PAD;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::vec::{CSiftVec, SVEC_F64, SVEC_I32};
use crate::agg::exec::common::alloc_pg_bytes;
use crate::c_host::{
    sift_host_buffile_close, sift_host_check_interrupts, sift_host_free, sift_host_limit_get,
};

use crate::agg::exec::common::aggk;
use crate::agg::exec::win::rolling::{
    rolling_bytes, rolling_eval, rolling_needed_cap, rolling_push_input, rolling_reset,
};
use crate::agg::exec::win::stream::{
    accumulate, bit_at, close_partition, col_ptr, colv_ptr, default_of, drain, emit_row,
    finish_peer, grow_ring, replay_spill, set_res, slot_of, snapshot, wants_row,
};
use crate::agg::exec::win::stream_abi::{
    CSiftWinStats, CSiftWinVal, CSiftWindowExec, CSiftWindowSpec, FuncState, SIFT_WIN_MAX_OFFSET,
    SWIN_DENSE_RANK, SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LEAD, SWIN_MAX, SWIN_MIN,
    SWIN_MODE_DISTINCT_FIRST, SWIN_MODE_WINDOW, SWIN_RANK, SWIN_ROW_NUMBER, WinEmitFn, WinNextFn,
    WinSkipFn, is_range_func, sift_r3_win_call_next, sift_r3_win_call_skip,
    sift_r3_win_frame_create, sift_r3_win_frame_push, sift_win_frame_dict_stats,
    sift_win_frame_draining, sift_win_frame_free, sift_win_frame_reset, sift_win_needs_frame_buf,
    win_row_size,
};

unsafe fn norm_col(w: &mut CSiftWindowExec, c: usize, v: &CSiftVec) {
    let d = col_ptr(w, c);
    let dv = colv_ptr(w, c);
    // SAFETY: zeroes validity words and compacts `w.cn` values into `d`/`dv`.
    unsafe {
        ptr::write_bytes(dv, 0, VEC_WORDS);
        for j in 0..(w.cn as usize) {
            let r = if !w.batch.mask.is_null() {
                usize::from(*w.sel.add(j))
            } else {
                j
            };
            let valid = v.all_valid || bit_at(v.valid, r);
            let x = if valid {
                if v.r#type == SVEC_I32 {
                    i64::from(*v.data.cast::<i32>().add(r))
                } else {
                    *v.data.cast::<i64>().add(r)
                }
            } else {
                0
            };
            *d.add(j) = x;
            *dv.add(j >> 6) |= u64::from(valid) << (j & 63);
        }
    }
}

#[inline]
unsafe fn val_at(w: &CSiftWindowExec, f: usize, i: usize) -> (CSiftWinVal, bool) {
    let acol = (w.spec.n_part + w.spec.n_ord) as usize + f;
    // SAFETY: `i < w.cn` and `acol < ncols`.
    unsafe {
        let is_null = !bit_at(colv_ptr(w, acol), i);
        if is_null {
            return (CSiftWinVal::default(), true);
        }
        let fn_spec = &*w.spec.funcs.add(f);
        let raw = *col_ptr(w, acol).add(i);
        let v = if fn_spec.arg_type == SVEC_F64 {
            CSiftWinVal {
                raw: [raw as u64, 0],
            }
        } else {
            CSiftWinVal::from_i64(raw)
        };
        (v, false)
    }
}

unsafe fn key_differs(
    w: &CSiftWindowExec,
    c0: usize,
    n: usize,
    i: usize,
    cur: *const i64,
    cur_nulls: *const bool,
) -> bool {
    for k in 0..n {
        // SAFETY: `c0 + k < ncols`, `k < n`, `i < w.cn`.
        unsafe {
            let isnull = !bit_at(colv_ptr(w, c0 + k), i);
            if isnull != *cur_nulls.add(k) || (!isnull && *col_ptr(w, c0 + k).add(i) != *cur.add(k))
            {
                return true;
            }
        }
    }
    false
}

fn next_set(m: &[u64; VEC_WORDS], from: u16, n: u16) -> u16 {
    let nw = usize::from(n).div_ceil(64);
    let w0 = usize::from(from) >> 6;
    for (w, &word) in m.iter().enumerate().take(nw).skip(w0) {
        let mask = if w == w0 {
            u64::MAX << (from & 63)
        } else {
            u64::MAX
        };
        let x = word & mask;
        if x != 0 {
            return n.min((w * 64 + x.trailing_zeros() as usize) as u16);
        }
    }
    n
}

unsafe fn fill_row(w: &CSiftWindowExec, i: usize, row: *mut u8) {
    // SAFETY: writes `tag`, `part_idx`, and clears `2 * n_funcs` flag bytes.
    unsafe {
        let r = if !w.batch.mask.is_null() {
            usize::from(*w.sel.add(i))
        } else {
            i
        };
        let tag = if !w.batch.tag.is_null() {
            *w.batch.tag.add(r)
        } else {
            0
        };
        *row.cast::<u64>() = tag;
        *row.add(8).cast::<u64>() = w.n_recv;
        let nfuncs = w.spec.n_funcs as usize;
        let flags = row.add(16).cast::<CSiftWinVal>().add(nfuncs).cast::<u8>();
        ptr::write_bytes(flags, 0, 2 * nfuncs);
    }
}

unsafe fn topk_value(w: &CSiftWindowExec, peer_start: bool) -> i64 {
    let tf = w.spec.topk.func as usize;
    // SAFETY: `tf < w.spec.n_funcs`.
    let (fn_spec, s) = unsafe { (&*w.spec.funcs.add(tf), &*w.fs.add(tf)) };
    match fn_spec.kind {
        SWIN_ROW_NUMBER => (w.n_recv as i64) + 1,
        SWIN_RANK => {
            if peer_start {
                (w.n_recv as i64) + 1
            } else {
                s.rank
            }
        }
        _ => {
            if peer_start {
                s.dense + 1
            } else {
                s.dense
            }
        }
    }
}

unsafe fn take_row(
    w: &mut CSiftWindowExec,
    i: usize,
    peer_start: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !w.fb.is_null() {
        // SAFETY: reads tag and pushes row to frame buffer via trampoline.
        let (orig_r, tag) = unsafe {
            let r = if !w.batch.mask.is_null() {
                u32::from(*w.sel.add(i))
            } else {
                i as u32
            };
            let t = if !w.batch.tag.is_null() {
                *w.batch.tag.add(r as usize)
            } else {
                0
            };
            (r, t)
        };
        // SAFETY: trampoline wraps `sift_win_frame_push`.
        let st = unsafe { sift_r3_win_frame_push(w.fb, &w.batch, orig_r, tag, peer_start, err) };
        if !st.is_ok() {
            return st;
        }
        w.n_recv += 1;
        w.st.max_pending = w.st.max_pending.max(w.n_recv);
        return SiftStatus::Ok;
    }
    if w.n_recv - w.pend_first >= u64::from(w.cap) {
        // SAFETY: grows or spills ring.
        let st = unsafe { grow_ring(w, err) };
        if !st.is_ok() {
            return st;
        }
    }
    let row = slot_of(w, w.n_recv);
    // SAFETY: zeroes row slot and fills header.
    unsafe {
        ptr::write_bytes(row, 0, w.row_size);
        fill_row(w, i, row);
    }
    let nfuncs = w.spec.n_funcs as usize;
    for f in 0..nfuncs {
        // SAFETY: `f < nfuncs`.
        let fn_spec = unsafe { *w.spec.funcs.add(f) };
        // SAFETY: `w.batch.arg` has `nfuncs` slots.
        let has_arg = unsafe { !(*w.batch.arg.add(f)).is_null() };
        let (arg, is_null) = if has_arg {
            // SAFETY: `i < w.cn`.
            unsafe { val_at(w, f, i) }
        } else {
            (CSiftWinVal::default(), true)
        };
        if fn_spec.rows_frame {
            let lead = fn_spec.frame_end.max(0) as u64;
            // SAFETY: `w.fs[f].roll` is initialized.
            unsafe { rolling_push_input(&mut (*w.fs.add(f)).roll, w.n_recv, arg, is_null) };
            if w.n_recv >= lead {
                let target = w.n_recv - lead;
                let mut v = CSiftWinVal::default();
                // SAFETY: evaluates sliding window for `target`.
                let ok = match unsafe {
                    rolling_eval(
                        &fn_spec,
                        &mut (*w.fs.add(f)).roll,
                        target,
                        w.n_recv + 1,
                        &mut v,
                        err,
                    )
                } {
                    Ok(b) => b,
                    Err(st) => return st,
                };
                // SAFETY: `target` is live in ring.
                unsafe { set_res(w, slot_of(w, target), f, v, !ok) };
            }
            continue;
        }
        match fn_spec.kind {
            SWIN_ROW_NUMBER => {
                // SAFETY: `row` is valid.
                unsafe {
                    set_res(
                        w,
                        row,
                        f,
                        CSiftWinVal::from_i64((w.n_recv as i64) + 1),
                        false,
                    )
                };
            }
            SWIN_RANK => {
                // SAFETY: `f < nfuncs`.
                let s = unsafe { &mut *w.fs.add(f) };
                if peer_start {
                    s.rank = (w.n_recv as i64) + 1;
                }
                let rv = s.rank;
                // SAFETY: `row` is valid.
                unsafe { set_res(w, row, f, CSiftWinVal::from_i64(rv), false) };
            }
            SWIN_DENSE_RANK => {
                // SAFETY: `f < nfuncs`.
                let s = unsafe { &mut *w.fs.add(f) };
                if peer_start {
                    s.dense += 1;
                }
                let dv = s.dense;
                // SAFETY: `row` is valid.
                unsafe { set_res(w, row, f, CSiftWinVal::from_i64(dv), false) };
            }
            SWIN_LAG => {
                if fn_spec.offset == 0 {
                    // SAFETY: `row` is valid.
                    unsafe { set_res(w, row, f, arg, is_null) };
                } else {
                    let at = (w.n_recv % u64::from(fn_spec.offset)) as usize;
                    // SAFETY: `hist` and `hist_null` hold `fn_spec.offset` entries.
                    unsafe {
                        let s = &mut *w.fs.add(f);
                        if w.n_recv >= u64::from(fn_spec.offset) {
                            set_res(w, row, f, *s.hist.add(at), *s.hist_null.add(at) != 0);
                        } else {
                            default_of(w, &fn_spec, row, f);
                        }
                        *s.hist.add(at) = arg;
                        *s.hist_null.add(at) = u8::from(is_null);
                    }
                }
            }
            SWIN_LEAD => {
                // SAFETY: `row` is valid.
                unsafe { set_res(w, row, f, arg, is_null) };
            }
            SWIN_FIRST_VALUE => {
                // SAFETY: `f < nfuncs`.
                let (fv, fnul) = unsafe {
                    let s = &mut *w.fs.add(f);
                    if w.n_recv == 0 {
                        s.first = arg;
                        s.first_null = is_null;
                    }
                    (s.first, s.first_null)
                };
                // SAFETY: `row` is valid.
                unsafe { set_res(w, row, f, fv, fnul) };
            }
            _ => {
                // SAFETY: accumulates into running state.
                let st = unsafe { accumulate(w, f, arg, is_null, err) };
                if !st.is_ok() {
                    return st;
                }
                if !fn_spec.range_frame {
                    let mut v = CSiftWinVal::default();
                    // SAFETY: snapshots running state.
                    let ok = match unsafe { snapshot(w, f, &mut v, err) } {
                        Ok(b) => b,
                        Err(st) => return st,
                    };
                    // SAFETY: `row` is valid.
                    unsafe { set_res(w, row, f, v, !ok) };
                }
            }
        }
    }
    w.n_recv += 1;
    w.st.max_pending = w.st.max_pending.max(w.n_recv - w.pend_first);
    SiftStatus::Ok
}

unsafe fn reset_partition(w: &mut CSiftWindowExec, i: usize) {
    let np = w.spec.n_part as usize;
    let nf = w.spec.n_funcs as usize;
    // SAFETY: copies partition key of row `i` and resets per-function state.
    unsafe {
        for k in 0..np {
            *w.cur_part.add(k) = *col_ptr(w, k).add(i);
            *w.cur_pnull.add(k) = !bit_at(colv_ptr(w, k), i);
        }
        w.has_cur = true;
        w.part_finalized = false;
        w.skipping = false;
        for f in 0..nf {
            let s = &mut *w.fs.add(f);
            s.count = 0;
            s.sum_i = 0;
            s.sum_f = 0.0;
            s.mm = CSiftWinVal::default();
            s.rank = 0;
            s.dense = 0;
            if (*w.spec.funcs.add(f)).rows_frame {
                rolling_reset(&mut s.roll);
            }
        }
    }
}

unsafe fn skip_partition(w: &mut CSiftWindowExec, err: *mut SiftErrBuf) -> SiftStatus {
    w.skipping = true;
    w.st.skips += 1;
    if let Some(skip_fn) = w.skip {
        // SAFETY: trampoline wraps `skip_fn` in `SIFT_HOST_TRY`.
        return unsafe { sift_r3_win_call_skip(skip_fn, w.src, w.cur_part, w.cur_pnull, err) };
    }
    SiftStatus::Ok
}

unsafe fn row_step(
    w: &mut CSiftWindowExec,
    i: usize,
    pstart: bool,
    ostart: bool,
    advanced_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let peer_start = pstart || ostart;
    if pstart {
        // SAFETY: closes previous partition.
        let st = unsafe { close_partition(w, err) };
        if !st.is_ok() {
            return st;
        }
        if !wants_row(w) {
            *advanced_out = false;
            return SiftStatus::Ok;
        }
        // SAFETY: initializes new partition from row `i`.
        unsafe { reset_partition(w, i) };
    } else if ostart && w.has_range {
        // SAFETY: finishes previous peer group and drains ready rows.
        let st = unsafe { finish_peer(w, err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: drains ready rows.
        let st = unsafe { drain(w, false, err) };
        if !st.is_ok() {
            return st;
        }
        if !wants_row(w) {
            *advanced_out = false;
            return SiftStatus::Ok;
        }
    }
    if peer_start {
        let np = w.spec.n_part as usize;
        let no = w.spec.n_ord as usize;
        // SAFETY: records current order key from row `i`.
        unsafe {
            for k in 0..no {
                *w.cur_ord.add(k) = *col_ptr(w, np + k).add(i);
                *w.cur_onull.add(k) = !bit_at(colv_ptr(w, np + k), i);
            }
        }
    }
    w.st.rows_looked += 1;
    if w.spec.mode != SWIN_MODE_WINDOW {
        let nf = w.spec.n_funcs as usize;
        // SAFETY: populates `distinct_row` and marks function flags null.
        unsafe {
            fill_row(w, i, w.distinct_row);
            let flags = w
                .distinct_row
                .add(16)
                .cast::<CSiftWinVal>()
                .add(nf)
                .cast::<bool>();
            for f in 0..nf {
                *flags.add(f) = true;
            }
        }
        if w.spec.mode == SWIN_MODE_DISTINCT_FIRST {
            // SAFETY: emits first row and skips remaining partition rows.
            let st = unsafe { emit_row(w, w.distinct_row, err) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: skips partition.
            let st = unsafe { skip_partition(w, err) };
            if !st.is_ok() {
                return st;
            }
        } else {
            w.has_cand = true;
            w.n_recv += 1;
        }
    } else if w.spec.topk.active
        // SAFETY: `w.spec.topk.func` is valid.
        && unsafe { topk_value(w, peer_start) } > w.spec.topk.k
    {
        // SAFETY: skips partition past Top-K threshold.
        let st = unsafe { skip_partition(w, err) };
        if !st.is_ok() {
            return st;
        }
    } else {
        // SAFETY: processes row `i`.
        let st = unsafe { take_row(w, i, peer_start, err) };
        if !st.is_ok() {
            return st;
        }
        if w.spec.topk.active {
            // SAFETY: `w.spec.topk.func` is valid.
            let tk_kind = unsafe { (*w.spec.funcs.add(w.spec.topk.func as usize)).kind };
            if tk_kind == SWIN_ROW_NUMBER && (w.n_recv as i64) >= w.spec.topk.k {
                // SAFETY: skips remainder of partition after K rows.
                let st = unsafe { skip_partition(w, err) };
                if !st.is_ok() {
                    return st;
                }
            }
        }
    }
    *advanced_out = true;
    SiftStatus::Ok
}

unsafe fn prepare_batch(w: &mut CSiftWindowExec) {
    let nk = w.spec.n_part as usize;
    let no = w.spec.n_ord as usize;
    let nf = w.spec.n_funcs as usize;
    // SAFETY: invokes SIMD kernels and compacts key/arg vectors.
    unsafe {
        w.cn = if !w.batch.mask.is_null() {
            (aggk().mask_to_sel16)(w.sel, w.batch.mask, w.batch.n)
        } else {
            w.batch.n
        };
        w.st.rows_in += u64::from(w.cn);
        if w.cn == 0 {
            return;
        }
        for k in 0..nk {
            norm_col(w, k, &**w.batch.part.add(k));
        }
        for k in 0..no {
            norm_col(w, nk + k, &**w.batch.ord.add(k));
        }
        if w.fb.is_null() {
            for f in 0..nf {
                let vp = *w.batch.arg.add(f);
                if !vp.is_null() {
                    norm_col(w, nk + no + f, &*vp);
                }
            }
        }
        w.pchg = [0u64; VEC_WORDS];
        w.ochg = [0u64; VEC_WORDS];
        let nw = usize::from(w.cn).div_ceil(64);
        let ne_fn = aggk().stream_run_ne_i64;
        for k in 0..(nk + no) {
            ne_fn(w.tmp.as_mut_ptr(), col_ptr(w, k), colv_ptr(w, k), w.cn);
            let dst = if k < nk { &mut w.pchg } else { &mut w.ochg };
            for (d, &t) in dst.iter_mut().zip(w.tmp.iter()).take(nw) {
                *d |= t;
            }
        }
    }
}

/// Rust entrypoint for `sift_window_create`.
///
/// # Safety
/// `spec`, `out`, `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_window_create(
    cxt: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
    next: Option<WinNextFn>,
    skip: Option<WinSkipFn>,
    src: *mut c_void,
    emit: Option<WinEmitFn>,
    emit_arg: *mut c_void,
    out: *mut *mut CSiftWindowExec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `CSiftWindowExec` and all backing arrays in `cxt`.
    unsafe {
        let sp = &*spec;
        let w_ptr = alloc_pg_bytes(cxt, size_of::<CSiftWindowExec>(), 16, true, err)
            .cast::<CSiftWindowExec>();
        if w_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let w = &mut *w_ptr;
        w.spec = *sp;
        let np = sp.n_part.max(0) as usize;
        let no = sp.n_ord.max(0) as usize;
        let nf = sp.n_funcs.max(0) as usize;
        let ncols = np + no + nf;

        macro_rules! alloc_or_oom {
            ($bytes:expr, $align:expr, $zero:expr) => {{
                let p = alloc_pg_bytes(cxt, $bytes, $align, $zero, err);
                if p.is_null() {
                    return SiftStatus::ErrOom;
                }
                p
            }};
        }

        w.cur_part = alloc_or_oom!(np * size_of::<i64>(), 8, false).cast();
        w.cur_ord = alloc_or_oom!(no * size_of::<i64>(), 8, true).cast();
        w.cur_pnull = alloc_or_oom!(np * size_of::<bool>(), 1, false).cast();
        w.cur_onull = alloc_or_oom!(no * size_of::<bool>(), 1, true).cast();
        w.range_val = alloc_or_oom!(nf * size_of::<CSiftWinVal>(), 16, true).cast();
        w.range_nulls = alloc_or_oom!(nf * size_of::<bool>(), 1, false).cast();
        w.fs = alloc_or_oom!(nf * size_of::<FuncState>(), 16, true).cast();
        w.batch.part = alloc_or_oom!(np * size_of::<*const CSiftVec>(), 8, false).cast();
        w.batch.ord = alloc_or_oom!(no * size_of::<*const CSiftVec>(), 8, false).cast();
        w.batch.arg = alloc_or_oom!(nf * size_of::<*const CSiftVec>(), 8, true).cast();
        w.batch.arg2 = alloc_or_oom!(nf * size_of::<*const CSiftVec>(), 8, true).cast();

        let mut fbytes = (ncols as u64) * ((VEC_LEN * 8 + VEC_WORDS * 8) as u64)
            + ((VEC_LEN + SIFT_SEL_SLACK) * 2) as u64;
        for f in 0..nf {
            let fn_spec = &*sp.funcs.add(f);
            if fn_spec.kind == SWIN_LAG {
                fbytes += u64::from(fn_spec.offset) * (size_of::<CSiftWinVal>() as u64 + 1);
            }
            if fn_spec.rows_frame {
                fbytes += rolling_bytes(fn_spec);
            }
        }
        w.fixed_bytes = fbytes;
        w.done = sp.limit == 0;
        w.cxt = cxt;
        w.next = next;
        w.skip = skip;
        w.src = src;
        w.emit = emit;
        w.emit_arg = emit_arg;
        w.col = alloc_or_oom!(ncols * VEC_LEN * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true).cast();
        w.colv = alloc_or_oom!(ncols * VEC_WORDS * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true).cast();
        w.sel = alloc_or_oom!((VEC_LEN + SIFT_SEL_SLACK) * 2, SIFT_VEC_ALIGN, true).cast();
        w.row_size = win_row_size(sp.n_funcs);

        if sift_win_needs_frame_buf(spec) {
            if sp.topk.active {
                crate::agg::exec::abi::vec::write_err_buf(
                    err,
                    SiftStatus::ErrUnsupported,
                    "a top-K of each partition cannot go with a general frame or ranking value function",
                    None,
                    Some("Run the window function in PostgreSQL."),
                );
                return SiftStatus::ErrUnsupported;
            }
            w.max_bytes = max_bytes.max(w.fixed_bytes + 128 * (w.row_size as u64));
            let st = sift_r3_win_frame_create(cxt, spec, w.max_bytes, &mut w.fb, err);
            if !st.is_ok() {
                return st;
            }
            w.frame_row = alloc_or_oom!(w.row_size, 16, true).cast();
            *out = w_ptr;
            return SiftStatus::Ok;
        }

        let max_off = sift_host_limit_get(c"win_offset".as_ptr(), SIFT_WIN_MAX_OFFSET) as u32;
        for f in 0..nf {
            let fn_spec = &*sp.funcs.add(f);
            if fn_spec.kind == SWIN_LEAD {
                w.max_lead = w.max_lead.max(fn_spec.offset);
            }
            if fn_spec.rows_frame {
                w.has_rows_frame = true;
                if fn_spec.frame_end > 0 {
                    w.max_lead = w.max_lead.max(fn_spec.frame_end as u32);
                }
                let rs = &mut (*w.fs.add(f)).roll;
                rs.rb_cap = rolling_needed_cap(fn_spec);
                rs.rb_val =
                    alloc_or_oom!((rs.rb_cap as usize) * size_of::<CSiftWinVal>(), 16, true).cast();
                rs.rb_null = alloc_or_oom!(rs.rb_cap as usize, 1, true).cast();
                if fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX {
                    rs.dq_idx = alloc_or_oom!((rs.rb_cap as usize) * 8, 8, true).cast();
                }
            }
            w.has_range |= is_range_func(fn_spec);
            if (fn_spec.kind == SWIN_LAG || fn_spec.kind == SWIN_LEAD) && fn_spec.offset > max_off {
                crate::agg::exec::abi::vec::write_err_buf(
                    err,
                    SiftStatus::ErrLimit,
                    &format!(
                        "window offset {} is above the limit {}",
                        fn_spec.offset, max_off
                    ),
                    None,
                    Some(&format!("Use an offset of at most {}.", max_off)),
                );
                return SiftStatus::ErrLimit;
            }
            if fn_spec.kind == SWIN_LAG && fn_spec.offset > 0 {
                let s = &mut *w.fs.add(f);
                s.hist = alloc_or_oom!(
                    (fn_spec.offset as usize) * size_of::<CSiftWinVal>(),
                    16,
                    true
                )
                .cast();
                s.hist_null = alloc_or_oom!(fn_spec.offset as usize, 1, true).cast();
            }
        }
        if sp.topk.active && sp.mode != SWIN_MODE_WINDOW {
            crate::agg::exec::abi::vec::write_err_buf(
                err,
                SiftStatus::ErrUnsupported,
                "a top-K of each partition is of a window, not of DISTINCT ON",
                None,
                Some("Run the DISTINCT ON without a top-K."),
            );
            return SiftStatus::ErrUnsupported;
        }
        if sp.topk.active && (w.max_lead > 0 || w.has_range) {
            crate::agg::exec::abi::vec::write_err_buf(
                err,
                SiftStatus::ErrUnsupported,
                "a top-K of each partition cannot go with a LEAD or a RANGE frame",
                None,
                Some("Use ROWS frames and no LEAD, or take the rows after the window."),
            );
            return SiftStatus::ErrUnsupported;
        }
        w.cap = 64;
        while w.cap < w.max_lead + 2 {
            w.cap *= 2;
        }
        w.max_bytes = max_bytes.max(w.fixed_bytes + u64::from(w.cap) * (w.row_size as u64));
        w.ring = alloc_or_oom!((w.cap as usize) * w.row_size, 16, true).cast();
        if sp.mode != SWIN_MODE_WINDOW {
            w.distinct_row = alloc_or_oom!(w.row_size, 16, true).cast();
        }
        *out = w_ptr;
    }
    SiftStatus::Ok
}

/// Frees all allocations owned by `SiftWindowExec`.
///
/// # Safety
/// `w_ptr` must point to a live `CSiftWindowExec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_window_free(w_ptr: *mut CSiftWindowExec) {
    // SAFETY: frees all PG allocations owned by `w_ptr`.
    unsafe {
        let w = &mut *w_ptr;
        for f in 0..(w.spec.n_funcs as usize) {
            let s = &*w.fs.add(f);
            if !s.hist.is_null() {
                sift_host_free(s.hist.cast());
            }
            if !s.hist_null.is_null() {
                sift_host_free(s.hist_null.cast());
            }
            if !s.roll.rb_val.is_null() {
                sift_host_free(s.roll.rb_val.cast());
            }
            if !s.roll.rb_null.is_null() {
                sift_host_free(s.roll.rb_null.cast());
            }
            if !s.roll.dq_idx.is_null() {
                sift_host_free(s.roll.dq_idx.cast());
            }
        }
        if !w.fb.is_null() {
            sift_win_frame_free(w.fb.cast());
        }
        if !w.spill.is_null() {
            sift_host_buffile_close(w.spill);
        }
        for p in [
            w.frame_row.cast::<c_void>(),
            w.replay.cast(),
            w.distinct_row.cast(),
            w.ring.cast(),
            w.cur_part.cast(),
            w.cur_ord.cast(),
            w.cur_pnull.cast(),
            w.cur_onull.cast(),
            w.range_val.cast(),
            w.range_nulls.cast(),
        ] {
            if !p.is_null() {
                sift_host_free(p);
            }
        }
        sift_host_free(w.fs.cast());
        sift_host_free(w.batch.part.cast());
        sift_host_free(w.batch.ord.cast());
        sift_host_free(w.batch.arg.cast());
        sift_host_free(w.batch.arg2.cast());
        sift_host_free(w.col.cast());
        sift_host_free(w.colv.cast());
        sift_host_free(w.sel.cast());
        sift_host_free(w_ptr.cast());
    }
}

/// Returns a pointer to `SiftWindowExec`'s stats block.
///
/// # Safety
/// `w` must point to a valid `CSiftWindowExec`.
pub unsafe extern "C" fn sift_window_stats(w: *const CSiftWindowExec) -> *const CSiftWinStats {
    // SAFETY: `w` is valid.
    unsafe { &(*w).st }
}

/// Rust entrypoint for `sift_window_step`.
///
/// # Safety
/// `w_ptr`, `emitted_out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_rs_window_step(
    w_ptr: *mut CSiftWindowExec,
    emitted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w_ptr` is initialized.
    let w = unsafe { &mut *w_ptr };
    w.yield_at = w.st.rows_out + 1;
    while wants_row(w) {
        if w.frame_draining {
            // SAFETY: drains frame buffer.
            let st = unsafe { drain(w, true, err) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: checks whether frame buffer finished draining.
            if !unsafe { sift_win_frame_draining(w.fb.cast()) } {
                // SAFETY: resets frame buffer.
                unsafe { sift_win_frame_reset(w.fb.cast()) };
                w.frame_draining = false;
                w.has_cur = false;
                w.n_recv = 0;
                w.pend_first = 0;
                w.group_first = 0;
            }
            if !wants_row(w) {
                break;
            }
        }
        if w.spill_rewound {
            // SAFETY: replays spilled rows.
            let st = unsafe { replay_spill(w, err) };
            if !st.is_ok() {
                return st;
            }
        }
        if w.spec.mode == SWIN_MODE_WINDOW {
            // SAFETY: drains ready ring rows.
            let st = unsafe { drain(w, false, err) };
            if !st.is_ok() {
                return st;
            }
        }
        if !wants_row(w) {
            break;
        }
        if w.pos < w.cn {
            let i = usize::from(w.pos);
            let nk = w.spec.n_part as usize;
            let no = w.spec.n_ord as usize;
            let pstart = if i == 0 {
                if !w.has_cur {
                    true
                } else {
                    // SAFETY: checks partition key difference against `cur_part`.
                    unsafe { key_differs(w, 0, nk, 0, w.cur_part, w.cur_pnull) }
                }
            } else {
                // SAFETY: `i < VEC_LEN`.
                unsafe { bit_at(w.pchg.as_ptr(), i) }
            };
            let ostart = if i == 0 {
                // SAFETY: checks order key difference against `cur_ord`.
                unsafe { key_differs(w, nk, no, 0, w.cur_ord, w.cur_onull) }
            } else {
                // SAFETY: `i < VEC_LEN`.
                unsafe { bit_at(w.ochg.as_ptr(), i) }
            };
            if w.skipping && !pstart {
                w.pos = next_set(&w.pchg, w.pos + 1, w.cn);
            } else {
                let mut advanced = false;
                // SAFETY: processes row `i`.
                let st = unsafe { row_step(w, i, pstart, ostart, &mut advanced, err) };
                if !st.is_ok() {
                    return st;
                }
                if advanced {
                    w.pos += 1;
                }
            }
        } else if w.eof {
            // SAFETY: closes final partition.
            let st = unsafe { close_partition(w, err) };
            if !st.is_ok() {
                return st;
            }
            break;
        } else {
            // SAFETY: checks interrupts via `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_check_interrupts(err) };
            if !st.is_ok() {
                return st;
            }
            w.batch.n = 0;
            w.pos = 0;
            let mut got = false;
            if let Some(next_fn) = w.next {
                // SAFETY: trampoline wraps `next_fn` in `SIFT_HOST_TRY`.
                let st =
                    unsafe { sift_r3_win_call_next(next_fn, w.src, &mut w.batch, &mut got, err) };
                if !st.is_ok() {
                    return st;
                }
            }
            w.eof = !got;
            // SAFETY: compacts incoming batch.
            unsafe { prepare_batch(w) };
        }
    }
    if !w.fb.is_null() {
        // SAFETY: reads frame dict stats.
        unsafe {
            sift_win_frame_dict_stats(w.fb.cast(), &mut w.st.dict_hits, &mut w.st.dict_entries)
        };
    }
    // SAFETY: `emitted_out` is valid.
    unsafe { *emitted_out = w.st.rows_out == w.yield_at };
    SiftStatus::Ok
}
