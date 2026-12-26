//! Streaming window ring, peer-group spill, and partition drain (`src/agg/window.c`).

use core::ptr;
use sift_abi::float::f8_cmp;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::agg::exec::abi::vec::SVEC_F64;
use crate::agg::exec::common::{alloc_pg_bytes, set_err};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_check_interrupts, sift_host_free,
};

use crate::agg::exec::win::rolling::rolling_eval;
use crate::agg::exec::win::stream_abi::{
    CSiftWinFuncSpec, CSiftWinNum, CSiftWinVal, CSiftWindowExec, CWinI128, SIFT_WIN_NO_LIMIT,
    SWIN_AVG, SWIN_COUNT, SWIN_COUNT_STAR, SWIN_LEAD, SWIN_MAX, SWIN_MIN, SWIN_MODE_DISTINCT_LAST,
    SWIN_MODE_WINDOW, SWIN_SUM, is_range_func, sift_r3_win_call_emit, sift_r3_win_frame_finish,
    sift_r3_win_frame_next, sift_win_avg_integer, sift_win_frame_draining, sift_win_frame_reset,
    win_f8_add,
};

#[inline]
pub(crate) fn col_ptr(w: &CSiftWindowExec, c: usize) -> *mut i64 {
    // SAFETY: `w.col` has `ncols * VEC_LEN` entries.
    unsafe { w.col.add(c * VEC_LEN) }
}

#[inline]
pub(crate) fn colv_ptr(w: &CSiftWindowExec, c: usize) -> *mut u64 {
    // SAFETY: `w.colv` has `ncols * VEC_WORDS` entries.
    unsafe { w.colv.add(c * VEC_WORDS) }
}

#[inline]
pub(crate) unsafe fn bit_at(m: *const u64, i: usize) -> bool {
    // SAFETY: caller ensures `m` covers word `i >> 6`.
    ((unsafe { *m.add(i >> 6) } >> (i & 63)) & 1) != 0
}

#[inline]
pub(crate) fn slot_of(w: &CSiftWindowExec, idx: u64) -> *mut u8 {
    let sl = (idx & u64::from(w.cap - 1)) as usize;
    // SAFETY: `w.ring` has `w.cap * w.row_size` bytes.
    unsafe { w.ring.add(sl * w.row_size) }
}

#[inline]
pub(crate) unsafe fn set_res(
    w: &CSiftWindowExec,
    row: *mut u8,
    f: usize,
    v: CSiftWinVal,
    is_null: bool,
) {
    let nfuncs = w.spec.n_funcs as usize;
    // SAFETY: `row` has `16 + nfuncs * 16 + 2 * nfuncs` bytes.
    unsafe {
        let res = row.add(16).cast::<CSiftWinVal>();
        *res.add(f) = v;
        let flags = res.add(nfuncs).cast::<bool>();
        *flags.add(f) = is_null;
    }
}

#[inline]
unsafe fn get_res(w: &CSiftWindowExec, row: *const u8, f: usize) -> (CSiftWinVal, bool) {
    let nfuncs = w.spec.n_funcs as usize;
    // SAFETY: `row` has `16 + nfuncs * 16 + 2 * nfuncs` bytes.
    unsafe {
        let res = row.add(16).cast::<CSiftWinVal>();
        let flags = res.add(nfuncs).cast::<bool>();
        (*res.add(f), *flags.add(f))
    }
}

#[inline]
pub(crate) unsafe fn default_of(
    w: &CSiftWindowExec,
    fn_spec: &CSiftWinFuncSpec,
    row: *mut u8,
    f: usize,
) {
    let v = if fn_spec.has_default {
        fn_spec.default_val
    } else {
        CSiftWinVal::default()
    };
    // SAFETY: `row` is valid for `f`.
    unsafe { set_res(w, row, f, v, !fn_spec.has_default) };
}

unsafe fn resolve_lead(w: &CSiftWindowExec, row: *mut u8, idx: u64) {
    let nfuncs = w.spec.n_funcs as usize;
    for f in 0..nfuncs {
        // SAFETY: `f < nfuncs`.
        let fn_spec = unsafe { &*w.spec.funcs.add(f) };
        if fn_spec.kind != SWIN_LEAD {
            continue;
        }
        let target = idx + u64::from(fn_spec.offset);
        if target < w.n_recv {
            // SAFETY: `target` is still live in `w.ring`.
            let (v, n) = unsafe { get_res(w, slot_of(w, target), f) };
            // SAFETY: `row` is valid.
            unsafe { set_res(w, row, f, v, n) };
        } else {
            // SAFETY: `row` is valid.
            unsafe { default_of(w, fn_spec, row, f) };
        }
    }
}

#[inline]
pub(crate) fn wants_row(w: &CSiftWindowExec) -> bool {
    !w.done && w.st.rows_out < w.yield_at
}

pub(crate) unsafe fn emit_row(
    w: &mut CSiftWindowExec,
    row: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur_seen = w.seen;
    w.seen += 1;
    if cur_seen < w.spec.offset {
        return SiftStatus::Ok;
    }
    if let Some(emit_fn) = w.emit {
        // SAFETY: trampoline wraps `emit_fn` in `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_win_call_emit(emit_fn, w.emit_arg, row, err) };
        if !st.is_ok() {
            return st;
        }
    }
    w.st.rows_out += 1;
    if w.spec.limit != SIFT_WIN_NO_LIMIT && w.seen - w.spec.offset >= w.spec.limit {
        w.done = true;
    }
    SiftStatus::Ok
}

unsafe fn spill_ring(w: &mut CSiftWindowExec, err: *mut SiftErrBuf) -> SiftStatus {
    let upto = w.n_recv - u64::from(w.max_lead);
    if w.spill.is_null() {
        let mut bf = ptr::null_mut();
        // SAFETY: `sift_host_buffile_create_temp` wraps `BufFileCreateTemp` in `SIFT_HOST_TRY`.
        let st = unsafe { sift_host_buffile_create_temp(false, &mut bf, err) };
        if !st.is_ok() {
            return st;
        }
        w.spill = bf;
        if w.replay.is_null() {
            // SAFETY: allocates replay row buffer in `w.cxt`.
            let r = unsafe { alloc_pg_bytes(w.cxt, w.row_size, 16, true, err).cast::<u8>() };
            if r.is_null() {
                return SiftStatus::ErrOom;
            }
            w.replay = r;
        }
    }
    for i in w.pend_first..upto {
        let r = slot_of(w, i);
        // SAFETY: `r` is in `w.ring`.
        unsafe { resolve_lead(w, r, i) };
        // SAFETY: writes one `row_size` record via safe host BufFile helper.
        let st = unsafe { sift_host_buffile_write(w.spill, r, w.row_size, err) };
        if !st.is_ok() {
            return st;
        }
        if (i & 1023) == 0 {
            // SAFETY: checks interrupts via `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_check_interrupts(err) };
            if !st.is_ok() {
                return st;
            }
        }
    }
    w.n_spilled += upto - w.pend_first;
    w.pend_first = upto;
    SiftStatus::Ok
}

pub(crate) unsafe fn grow_ring(w: &mut CSiftWindowExec, err: *mut SiftErrBuf) -> SiftStatus {
    let ncap = u64::from(w.cap) * 2;
    let nbytes = ncap * (w.row_size as u64);
    if w.fixed_bytes + nbytes > w.max_bytes || nbytes > PG_MAX_ALLOC_SIZE as u64 {
        // SAFETY: spills peer group rows when ring cannot grow.
        return unsafe { spill_ring(w, err) };
    }
    // SAFETY: allocates doubled ring in `w.cxt`.
    let nr = unsafe { alloc_pg_bytes(w.cxt, nbytes as usize, 16, true, err).cast::<u8>() };
    if nr.is_null() {
        return SiftStatus::ErrOom;
    }
    for i in w.pend_first..w.n_recv {
        let dst = ((i & (ncap - 1)) as usize) * w.row_size;
        // SAFETY: `dst` fits `nr` and `slot_of(w, i)` is live.
        unsafe { ptr::copy_nonoverlapping(slot_of(w, i), nr.add(dst), w.row_size) };
    }
    // SAFETY: frees old ring allocation.
    unsafe { sift_host_free(w.ring.cast()) };
    w.ring = nr;
    w.cap = ncap as u32;
    SiftStatus::Ok
}

pub(crate) unsafe fn snapshot(
    w: &CSiftWindowExec,
    f: usize,
    v: &mut CSiftWinVal,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `f < w.spec.n_funcs`.
    let (fn_spec, s) = unsafe { (&*w.spec.funcs.add(f), &*w.fs.add(f)) };
    let flt = fn_spec.arg_type == SVEC_F64;
    *v = CSiftWinVal::default();
    match fn_spec.kind {
        SWIN_COUNT_STAR | SWIN_COUNT => {
            *v = CSiftWinVal::from_i64(s.count as i64);
            Ok(true)
        }
        SWIN_SUM => {
            if s.count == 0 {
                return Ok(false);
            }
            *v = if flt {
                CSiftWinVal::from_f64(s.sum_f)
            } else {
                CSiftWinVal::from_i128(s.sum_i)
            };
            Ok(true)
        }
        SWIN_AVG => {
            if s.count == 0 {
                return Ok(false);
            }
            // SAFETY: `err` is valid.
            unsafe { win_avg_snapshot(flt, s.sum_f, s.sum_i, s.count, v, err) }
        }
        _ => {
            if s.count == 0 {
                return Ok(false);
            }
            *v = s.mm;
            Ok(true)
        }
    }
}

pub(crate) unsafe fn win_avg_snapshot(
    flt: bool,
    sum_f: f64,
    sum_i: i128,
    count: u64,
    out: &mut CSiftWinVal,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if flt {
        *out = CSiftWinVal::from_f64(sum_f / (count as f64));
        return Ok(true);
    }
    let mut num = CSiftWinNum::default();
    let sum128 = CWinI128 {
        lo: sum_i as u64,
        hi: (sum_i >> 64) as i64,
    };
    // SAFETY: `num` is writable.
    if !unsafe { sift_win_avg_integer(sum128, count, &mut num) } {
        set_err(
            err,
            SiftStatus::ErrInvariant,
            "window: the average of integers does not fit",
        );
        return Err(SiftStatus::ErrInvariant);
    }
    *out = CSiftWinVal::from_num(num);
    Ok(true)
}

pub(crate) fn win_minmax_update_words(
    mm_words: &mut [u64; 2],
    count: u64,
    arg_words: [u64; 2],
    flt: bool,
    is_min: bool,
) {
    if count == 0 {
        *mm_words = arg_words;
    } else if flt {
        let c = f8_cmp(f64::from_bits(mm_words[0]), f64::from_bits(arg_words[0]));
        if if is_min { c >= 0 } else { c <= 0 } {
            *mm_words = arg_words;
        }
    } else if if is_min {
        (arg_words[0] as i64) < (mm_words[0] as i64)
    } else {
        (arg_words[0] as i64) > (mm_words[0] as i64)
    } {
        *mm_words = arg_words;
    }
}

pub(crate) fn win_minmax_update(
    mm: &mut CSiftWinVal,
    count: u64,
    arg: CSiftWinVal,
    flt: bool,
    is_min: bool,
) {
    win_minmax_update_words(&mut mm.raw, count, arg.raw, flt, is_min);
}

pub(crate) unsafe fn accumulate(
    w: &mut CSiftWindowExec,
    f: usize,
    arg: CSiftWinVal,
    is_null: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `f < w.spec.n_funcs`.
    let (fn_spec, s) = unsafe { (&*w.spec.funcs.add(f), &mut *w.fs.add(f)) };
    let flt = fn_spec.arg_type == SVEC_F64;
    if fn_spec.kind == SWIN_COUNT_STAR {
        s.count += 1;
        return SiftStatus::Ok;
    }
    if is_null {
        return SiftStatus::Ok;
    }
    if fn_spec.kind == SWIN_SUM || fn_spec.kind == SWIN_AVG {
        if flt {
            if s.count > 0 {
                // SAFETY: `err` is valid.
                match unsafe { win_f8_add(fn_spec, s.sum_f, arg.as_f64(), err) } {
                    Ok(v) => s.sum_f = v,
                    Err(st) => return st,
                }
            } else {
                s.sum_f = arg.as_f64();
            }
        } else {
            s.sum_i = s.sum_i.wrapping_add(i128::from(arg.as_i64()));
        }
    } else if fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX {
        win_minmax_update(&mut s.mm, s.count, arg, flt, fn_spec.kind == SWIN_MIN);
    }
    s.count += 1;
    SiftStatus::Ok
}

pub(crate) unsafe fn replay_spill(w: &mut CSiftWindowExec, err: *mut SiftErrBuf) -> SiftStatus {
    let nfuncs = w.spec.n_funcs as usize;
    while w.n_spilled > 0 && wants_row(w) {
        // SAFETY: checks interrupts via `SIFT_HOST_TRY`.
        let st = unsafe { sift_host_check_interrupts(err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: reads one spilled row into `w.replay`.
        let st = unsafe { sift_host_buffile_read_exact(w.spill, w.replay, w.row_size, err) };
        if !st.is_ok() {
            return st;
        }
        for f in 0..nfuncs {
            // SAFETY: `f < nfuncs`.
            let fn_spec = unsafe { &*w.spec.funcs.add(f) };
            if is_range_func(fn_spec) {
                // SAFETY: `range_val` / `range_nulls` have `nfuncs` entries.
                unsafe { set_res(w, w.replay, f, *w.range_val.add(f), *w.range_nulls.add(f)) };
            }
        }
        w.n_spilled -= 1;
        // SAFETY: `w.replay` holds the row to emit.
        let st = unsafe { emit_row(w, w.replay, err) };
        if !st.is_ok() {
            return st;
        }
    }
    if w.n_spilled == 0 {
        // SAFETY: closes spill BufFile.
        unsafe { sift_host_buffile_close(w.spill) };
        w.spill = ptr::null_mut();
        w.spill_rewound = false;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn finish_peer(w: &mut CSiftWindowExec, err: *mut SiftErrBuf) -> SiftStatus {
    if w.group_first == w.n_recv {
        return SiftStatus::Ok;
    }
    let nfuncs = w.spec.n_funcs as usize;
    for f in 0..nfuncs {
        // SAFETY: `f < nfuncs`.
        let fn_spec = unsafe { &*w.spec.funcs.add(f) };
        if is_range_func(fn_spec) {
            let mut val = CSiftWinVal::default();
            // SAFETY: `w`, `f`, `err` are valid.
            let ok = match unsafe { snapshot(w, f, &mut val, err) } {
                Ok(b) => b,
                Err(st) => return st,
            };
            let is_null = !ok;
            // SAFETY: `range_val` / `range_nulls` hold `nfuncs` entries.
            unsafe {
                *w.range_val.add(f) = val;
                *w.range_nulls.add(f) = is_null;
            }
            let start = w.group_first.max(w.pend_first);
            for i in start..w.n_recv {
                // SAFETY: `i` is live in `w.ring`.
                unsafe { set_res(w, slot_of(w, i), f, val, is_null) };
            }
        }
    }
    w.group_first = w.n_recv;
    if !w.spill.is_null() {
        // SAFETY: seeks spill file to start.
        let st = unsafe { sift_host_buffile_seek(w.spill, 0, 0, 0, err) };
        if !st.is_ok() {
            return st;
        }
        w.spill_rewound = true;
        // SAFETY: replays spilled peer rows.
        return unsafe { replay_spill(w, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn drain(
    w: &mut CSiftWindowExec,
    closing: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !w.fb.is_null() {
        if !closing {
            return SiftStatus::Ok;
        }
        // SAFETY: trampoline wraps `sift_win_frame_finish`.
        let st = unsafe { sift_r3_win_frame_finish(w.fb, err) };
        if !st.is_ok() {
            return st;
        }
        while wants_row(w) {
            let mut got = false;
            // SAFETY: trampoline wraps `sift_win_frame_next`.
            let st = unsafe { sift_r3_win_frame_next(w.fb, w.frame_row, &mut got, err) };
            if !st.is_ok() {
                return st;
            }
            if !got {
                break;
            }
            // SAFETY: `w.frame_row` is populated.
            let st = unsafe { emit_row(w, w.frame_row, err) };
            if !st.is_ok() {
                return st;
            }
            let pf = w.pend_first;
            w.pend_first += 1;
            if (pf & 1023) == 0 {
                // SAFETY: checks interrupts via `SIFT_HOST_TRY`.
                let st = unsafe { sift_host_check_interrupts(err) };
                if !st.is_ok() {
                    return st;
                }
            }
        }
        return SiftStatus::Ok;
    }
    let mut upto = w.n_recv;
    if !closing {
        upto = w.n_recv.saturating_sub(u64::from(w.max_lead));
        if w.has_range {
            upto = upto.min(w.group_first);
        }
    }
    while w.pend_first < upto && wants_row(w) {
        let idx = w.pend_first;
        let r = slot_of(w, idx);
        // SAFETY: `r` is in `w.ring`.
        unsafe { resolve_lead(w, r, idx) };
        // SAFETY: emits row `r`.
        let st = unsafe { emit_row(w, r, err) };
        if !st.is_ok() {
            return st;
        }
        w.pend_first += 1;
        if (idx & 1023) == 0 {
            // SAFETY: checks interrupts via `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_check_interrupts(err) };
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn close_partition(w: &mut CSiftWindowExec, err: *mut SiftErrBuf) -> SiftStatus {
    if !w.has_cur {
        return SiftStatus::Ok;
    }
    if w.spec.mode == SWIN_MODE_DISTINCT_LAST && w.has_cand {
        w.has_cand = false;
        // SAFETY: emits last candidate row.
        let st = unsafe { emit_row(w, w.distinct_row, err) };
        if !st.is_ok() {
            return st;
        }
    }
    if w.spec.mode == SWIN_MODE_WINDOW {
        if !w.fb.is_null() {
            w.frame_draining = true;
            // SAFETY: drains frame buffer.
            let st = unsafe { drain(w, true, err) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: queries frame buffer drain state.
            if unsafe { sift_win_frame_draining(w.fb.cast()) } {
                return SiftStatus::Ok;
            }
            // SAFETY: resets frame buffer for next partition.
            unsafe { sift_win_frame_reset(w.fb.cast()) };
            w.frame_draining = false;
            w.has_cur = false;
            w.n_recv = 0;
            w.pend_first = 0;
            w.group_first = 0;
            return SiftStatus::Ok;
        }
        if !w.part_finalized {
            if w.has_rows_frame {
                let nfuncs = w.spec.n_funcs as usize;
                for f in 0..nfuncs {
                    // SAFETY: `f < nfuncs`.
                    let fn_spec = unsafe { *w.spec.funcs.add(f) };
                    if fn_spec.rows_frame && fn_spec.frame_end > 0 {
                        let from = w.n_recv.saturating_sub(fn_spec.frame_end as u64);
                        for t in from..w.n_recv {
                            let mut v = CSiftWinVal::default();
                            // SAFETY: `w.fs[f].roll` is initialized for `rows_frame`.
                            let ok = match unsafe {
                                rolling_eval(
                                    &fn_spec,
                                    &mut (*w.fs.add(f)).roll,
                                    t,
                                    w.n_recv,
                                    &mut v,
                                    err,
                                )
                            } {
                                Ok(b) => b,
                                Err(st) => return st,
                            };
                            // SAFETY: `t` is live in `w.ring`.
                            unsafe { set_res(w, slot_of(w, t), f, v, !ok) };
                        }
                    }
                }
            }
            if w.has_range {
                // SAFETY: finishes trailing peer group.
                let st = unsafe { finish_peer(w, err) };
                if !st.is_ok() {
                    return st;
                }
            }
            w.part_finalized = true;
        }
        // SAFETY: drains pending ring rows.
        let st = unsafe { drain(w, true, err) };
        if !st.is_ok() {
            return st;
        }
        if w.pend_first < w.n_recv {
            return SiftStatus::Ok;
        }
    }
    w.has_cur = false;
    w.part_finalized = false;
    w.n_recv = 0;
    w.pend_first = 0;
    w.group_first = 0;
    SiftStatus::Ok
}
