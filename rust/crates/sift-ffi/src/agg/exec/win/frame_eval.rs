//! Live C-ABI replacement for `src/agg/win/frame.c` — frame bounds, exclusion,
//! `sift_win_frame_finish`, and `sift_win_frame_next`.

use core::ptr;
use core::slice;
use sift_abi::float::f8_cmp;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_exec::win::frame_math::{
    EXCL_NONE, FrameDesc, PeerRange, cume_dist, effective_frame as safe_effective_frame,
    frame_bounds as safe_frame_bounds, is_full_partition_agg as safe_is_full_partition_agg,
    kth_included as safe_kth_included, last_included as safe_last_included, ntile_bucket,
    percent_rank, row_excluded as safe_row_excluded,
};

use crate::agg::exec::abi::vec::SVEC_F64;
use crate::agg::exec::common::set_err;

use crate::agg::exec::win::frame::{
    CSiftWinFrameBuf, FRAME_ERR_NTH_VALUE, FRAME_ERR_NTILE, frame_row_cell_ptr, frame_row_peer_grp,
    frame_row_tag, load_row, load_row_meta, sift_r3_mcxt_reset,
};
use crate::agg::exec::win::stream_abi::{
    CSiftWinFrame, CSiftWinFuncSpec, CSiftWinNum, CSiftWinVal, CSiftWindowSpec, CWinI128, SWIN_AVG,
    SWIN_COUNT, SWIN_COUNT_STAR, SWIN_CUME_DIST, SWIN_DENSE_RANK, SWIN_FIRST_VALUE, SWIN_LAG,
    SWIN_LAST_VALUE, SWIN_LEAD, SWIN_MAX, SWIN_MIN, SWIN_NTH_VALUE, SWIN_NTILE, SWIN_PERCENT_RANK,
    SWIN_RANK, SWIN_ROW_NUMBER, SWIN_SUM, sift_win_avg_integer, win_f8_add,
};

#[inline]
const fn to_frame_desc(fr: CSiftWinFrame) -> FrameDesc {
    FrameDesc {
        mode: fr.mode,
        start_kind: fr.start_kind,
        end_kind: fr.end_kind,
        exclude: fr.exclude,
        start_off: fr.start_off,
        end_off: fr.end_off,
    }
}

#[inline]
const fn effective_frame(spec: &CSiftWindowSpec, fn_spec: &CSiftWinFuncSpec) -> FrameDesc {
    safe_effective_frame(
        spec.has_frame,
        to_frame_desc(spec.frame),
        fn_spec.rows_frame,
        fn_spec.range_frame,
        fn_spec.frame_start,
        fn_spec.frame_end,
    )
}

#[inline]
unsafe fn peer_range_at(fb: &CSiftWinFrameBuf, g: u64) -> PeerRange {
    // SAFETY: `g < fb.npeers`.
    let p = unsafe { *fb.peers.add(g as usize) };
    PeerRange {
        start: p.start,
        end: p.end,
    }
}

unsafe fn frame_bounds(fb: &CSiftWinFrameBuf, fr: FrameDesc, r: u64, g: u64) -> (i64, i64) {
    let peers_raw = if fb.npeers == 0 || fb.peers.is_null() {
        &[]
    } else {
        // SAFETY: `fb.peers` points to `fb.npeers` initialized `PeerSpan` entries.
        unsafe { slice::from_raw_parts(fb.peers, fb.npeers as usize) }
    };
    let mut stack_peers = [PeerRange::default(); 64];
    if peers_raw.len() <= stack_peers.len() {
        for (dst, src) in stack_peers.iter_mut().zip(peers_raw.iter()) {
            *dst = PeerRange {
                start: src.start,
                end: src.end,
            };
        }
        return safe_frame_bounds(fb.nrows, &stack_peers[..peers_raw.len()], fr, r, g);
    }
    let peers: Vec<PeerRange> = peers_raw
        .iter()
        .map(|p| PeerRange {
            start: p.start,
            end: p.end,
        })
        .collect();
    safe_frame_bounds(fb.nrows, &peers, fr, r, g)
}

#[inline]
unsafe fn row_excluded(fb: &CSiftWinFrameBuf, ex: u32, j: u64, r: u64, g: u64) -> bool {
    // SAFETY: `g < fb.npeers`.
    let peer = unsafe { peer_range_at(fb, g) };
    safe_row_excluded(ex, peer, j, r)
}

#[inline]
unsafe fn kth_included(
    fb: &CSiftWinFrameBuf,
    ex: u32,
    s: i64,
    e: i64,
    r: u64,
    g: u64,
    k: u64,
) -> i64 {
    // SAFETY: `g < fb.npeers`.
    let peer = unsafe { peer_range_at(fb, g) };
    safe_kth_included(ex, peer, s, e, r, k)
}

#[inline]
unsafe fn last_included(fb: &CSiftWinFrameBuf, ex: u32, s: i64, e: i64, r: u64, g: u64) -> i64 {
    // SAFETY: `g < fb.npeers`.
    let peer = unsafe { peer_range_at(fb, g) };
    safe_last_included(ex, peer, s, e, r)
}

#[allow(clippy::too_many_arguments)]
unsafe fn eval_nav(
    fb: &mut CSiftWinFrameBuf,
    f: usize,
    target: i64,
    scratch: *mut u8,
    rcx: *mut HostMemCtx,
    out: &mut CSiftWinVal,
    isnull: &mut bool,
    isnan_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *isnan_out = false;
    if target < 0 {
        *isnull = true;
        return SiftStatus::Ok;
    }
    // SAFETY: `target >= 0` is within `0..fb.nrows`.
    let st = unsafe { load_row(fb, target as u64, scratch, rcx, err) };
    if !st.is_ok() {
        return st;
    }
    // SAFETY: `scratch` holds loaded row.
    let cell = unsafe { *frame_row_cell_ptr(scratch, f) };
    if cell.null {
        *isnull = true;
        return SiftStatus::Ok;
    }
    *isnull = false;
    if cell.nan {
        *isnan_out = true;
        return SiftStatus::Ok;
    }
    *out = cell.arg;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn eval_agg_range(
    fb: &mut CSiftWinFrameBuf,
    f: usize,
    fn_spec: &CSiftWinFuncSpec,
    ex: u32,
    s: i64,
    e: i64,
    r: u64,
    g: u64,
    scratch: *mut u8,
    out: &mut CSiftWinVal,
    isnull: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cnt = 0u64;
    let mut sum_i = 0i128;
    let mut sum_f = 0.0f64;
    let mut mm = CSiftWinVal::default();
    let flt = fn_spec.arg_type == SVEC_F64;
    let count = if e >= s { e - s + 1 } else { 0 };

    for off in 0..count {
        let j = (s + off) as u64;
        // SAFETY: `g < fb.npeers`.
        if unsafe { row_excluded(fb, ex, j, r, g) } {
            continue;
        }
        if fn_spec.kind == SWIN_COUNT_STAR {
            cnt += 1;
            continue;
        }
        // SAFETY: loads row metadata for `j`.
        let st = unsafe { load_row_meta(fb, j, scratch, err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: reads `scratch.cell[f]`.
        let cell = unsafe { *frame_row_cell_ptr(scratch, f) };
        if cell.null {
            continue;
        }
        if fn_spec.kind == SWIN_SUM || fn_spec.kind == SWIN_AVG {
            if flt {
                if cnt > 0 {
                    // SAFETY: `err` is valid.
                    match unsafe { win_f8_add(fn_spec, sum_f, cell.arg.as_f64(), err) } {
                        Ok(v) => sum_f = v,
                        Err(st) => return st,
                    }
                } else {
                    sum_f = cell.arg.as_f64();
                }
            } else {
                sum_i = sum_i.wrapping_add(i128::from(cell.arg.as_i64()));
            }
        } else if fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX {
            let mn = fn_spec.kind == SWIN_MIN;
            if cnt == 0 {
                mm = cell.arg;
            } else if flt {
                let c = f8_cmp(mm.as_f64(), cell.arg.as_f64());
                if if mn { c >= 0 } else { c <= 0 } {
                    mm = cell.arg;
                }
            } else if if mn {
                cell.arg.as_i64() < mm.as_i64()
            } else {
                cell.arg.as_i64() > mm.as_i64()
            } {
                mm = cell.arg;
            }
        }
        cnt += 1;
    }

    if fn_spec.kind == SWIN_COUNT_STAR || fn_spec.kind == SWIN_COUNT {
        *isnull = false;
        *out = CSiftWinVal::from_i64(cnt as i64);
        return SiftStatus::Ok;
    }
    if cnt == 0 {
        *isnull = true;
        return SiftStatus::Ok;
    }
    *isnull = false;
    if fn_spec.kind == SWIN_SUM {
        *out = if flt {
            CSiftWinVal::from_f64(sum_f)
        } else {
            CSiftWinVal::from_i128(sum_i)
        };
    } else if fn_spec.kind == SWIN_AVG {
        if flt {
            *out = CSiftWinVal::from_f64(sum_f / (cnt as f64));
        } else {
            let mut num = CSiftWinNum::default();
            let sum128 = CWinI128 {
                lo: sum_i as u64,
                hi: (sum_i >> 64) as i64,
            };
            // SAFETY: `num` is writable.
            if !unsafe { sift_win_avg_integer(sum128, cnt, &mut num) } {
                set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "window: the average of integers does not fit",
                );
                return SiftStatus::ErrInvariant;
            }
            *out = CSiftWinVal::from_num(num);
        }
    } else {
        *out = mm;
    }
    SiftStatus::Ok
}

#[inline]
const fn is_full_partition_agg(fr: FrameDesc, fn_spec: &CSiftWinFuncSpec) -> bool {
    safe_is_full_partition_agg(fr, fn_spec.kind)
}

unsafe fn init_ntile(
    fb: &mut CSiftWinFrameBuf,
    f: usize,
    fn_spec: &CSiftWinFuncSpec,
    row0: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: computes NTILE bucket count from constant or first non-null row.
    unsafe {
        if fn_spec.nth_const {
            let ff = &mut *fb.func.add(f);
            ff.ntile_null = fn_spec.nth_null;
            ff.ntile_n = fn_spec.nth_val;
            ff.ntile_start = 0;
        } else {
            let cur = fb.scratch;
            let mut pos = 0u64;
            ptr::copy_nonoverlapping(row0, cur, fb.row_size);
            while pos < fb.nrows && (*frame_row_cell_ptr(cur, f)).null {
                pos += 1;
                if pos < fb.nrows {
                    let st = load_row_meta(fb, pos, cur, err);
                    if !st.is_ok() {
                        return st;
                    }
                }
            }
            let ff = &mut *fb.func.add(f);
            ff.ntile_null = pos >= fb.nrows;
            ff.ntile_start = pos;
            ff.ntile_n = if ff.ntile_null {
                0
            } else {
                (*frame_row_cell_ptr(cur, f)).arg.as_i64()
            };
        }
        let ff = &*fb.func.add(f);
        if !ff.ntile_null && ff.ntile_n <= 0 {
            set_err(
                err,
                SiftStatus::ErrInvalidParam,
                "argument of ntile must be greater than zero",
            );
            if !err.is_null() {
                (*err).arg0 = FRAME_ERR_NTILE;
            }
            return SiftStatus::ErrInvalidParam;
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_win_frame_finish`.
///
/// # Safety
/// `fb_ptr`, `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_win_frame_finish(
    fb_ptr: *mut CSiftWinFrameBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: finalizes buffered partition and precomputes NTILE / full-partition aggs.
    unsafe {
        let fb = &mut *fb_ptr;
        if fb.finished {
            return SiftStatus::Ok;
        }
        fb.finished = true;
        if fb.nrows == 0 {
            return SiftStatus::Ok;
        }
        let row0 = fb.cur;
        let scratch = fb.scratch;
        let part_cx = fb.part_cx;
        let st = load_row(fb, 0, row0, part_cx, err);
        if !st.is_ok() {
            return st;
        }
        let nf = fb.spec.n_funcs as usize;
        for f in 0..nf {
            let fn_spec = *fb.spec.funcs.add(f);
            let fr = effective_frame(&fb.spec, &fn_spec);
            if fn_spec.kind == SWIN_NTILE {
                let st = init_ntile(fb, f, &fn_spec, row0, err);
                if !st.is_ok() {
                    return st;
                }
            }
            if is_full_partition_agg(fr, &fn_spec) {
                let mut val = CSiftWinVal::default();
                let mut isnull = false;
                let st = eval_agg_range(
                    fb,
                    f,
                    &fn_spec,
                    EXCL_NONE,
                    0,
                    (fb.nrows as i64) - 1,
                    0,
                    0,
                    scratch,
                    &mut val,
                    &mut isnull,
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
                let ff = &mut *fb.func.add(f);
                ff.full_val = val;
                ff.full_null = isnull;
            }
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_win_frame_next`.
///
/// # Safety
/// `fb_ptr`, `out_row`, `got_out`, `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_win_frame_next(
    fb_ptr: *mut CSiftWinFrameBuf,
    out_row: *mut u8,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: evaluates all window functions for next partition row `r`.
    unsafe {
        let fb = &mut *fb_ptr;
        if !fb.finished {
            let st = sift_rs_win_frame_finish(fb_ptr, err);
            if !st.is_ok() {
                return st;
            }
        }
        let p = fb.nrows;
        if fb.emit_pos >= p {
            *got_out = false;
            return SiftStatus::Ok;
        }
        if fb.spilled {
            sift_r3_mcxt_reset(fb.emit_cx);
        }
        let r = fb.emit_pos;
        fb.emit_pos += 1;
        let cur = fb.cur;
        let scratch = fb.scratch;
        let rcx = if fb.spilled { fb.emit_cx } else { fb.part_cx };
        let st = load_row(fb, r, cur, rcx, err);
        if !st.is_ok() {
            return st;
        }
        let g = frame_row_peer_grp(cur);
        *out_row.cast::<u64>() = frame_row_tag(cur);
        *out_row.add(8).cast::<u64>() = r;
        let nf = fb.spec.n_funcs as usize;
        let out_res = out_row.add(16).cast::<CSiftWinVal>();
        let flags = out_res.add(nf).cast::<bool>();

        for f in 0..nf {
            let fn_spec = *fb.spec.funcs.add(f);
            let mut val = CSiftWinVal::default();
            let mut isnull = false;
            let mut isnan_res = false;
            let peer = *fb.peers.add(g as usize);

            match fn_spec.kind {
                SWIN_ROW_NUMBER => val = CSiftWinVal::from_i64((r as i64) + 1),
                SWIN_RANK => val = CSiftWinVal::from_i64((peer.start as i64) + 1),
                SWIN_DENSE_RANK => val = CSiftWinVal::from_i64((g as i64) + 1),
                SWIN_PERCENT_RANK => {
                    val = CSiftWinVal::from_f64(percent_rank(p, peer.start));
                }
                SWIN_CUME_DIST => {
                    val = CSiftWinVal::from_f64(cume_dist(p, peer.end));
                }
                SWIN_NTILE => {
                    let ff = &*fb.func.add(f);
                    if ff.ntile_null || r < ff.ntile_start {
                        isnull = true;
                    } else {
                        val = CSiftWinVal::from_i64(ntile_bucket(
                            p,
                            ff.ntile_n as u64,
                            r - ff.ntile_start,
                        ));
                    }
                }
                SWIN_LAG => {
                    let off = u64::from(fn_spec.offset);
                    if r < off {
                        isnull = !fn_spec.has_default;
                        if fn_spec.has_default {
                            val = fn_spec.default_val;
                        }
                    } else {
                        let st = eval_nav(
                            fb,
                            f,
                            (r - off) as i64,
                            scratch,
                            rcx,
                            &mut val,
                            &mut isnull,
                            &mut isnan_res,
                            err,
                        );
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
                SWIN_LEAD => {
                    let off = u64::from(fn_spec.offset);
                    if r + off >= p {
                        isnull = !fn_spec.has_default;
                        if fn_spec.has_default {
                            val = fn_spec.default_val;
                        }
                    } else {
                        let st = eval_nav(
                            fb,
                            f,
                            (r + off) as i64,
                            scratch,
                            rcx,
                            &mut val,
                            &mut isnull,
                            &mut isnan_res,
                            err,
                        );
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
                SWIN_FIRST_VALUE => {
                    let fr = effective_frame(&fb.spec, &fn_spec);
                    let (lo, hi) = frame_bounds(fb, fr, r, g);
                    let target = kth_included(fb, fr.exclude, lo, hi, r, g, 0);
                    let st = eval_nav(
                        fb,
                        f,
                        target,
                        scratch,
                        rcx,
                        &mut val,
                        &mut isnull,
                        &mut isnan_res,
                        err,
                    );
                    if !st.is_ok() {
                        return st;
                    }
                }
                SWIN_LAST_VALUE => {
                    let fr = effective_frame(&fb.spec, &fn_spec);
                    let (lo, hi) = frame_bounds(fb, fr, r, g);
                    let target = last_included(fb, fr.exclude, lo, hi, r, g);
                    let st = eval_nav(
                        fb,
                        f,
                        target,
                        scratch,
                        rcx,
                        &mut val,
                        &mut isnull,
                        &mut isnan_res,
                        err,
                    );
                    if !st.is_ok() {
                        return st;
                    }
                }
                SWIN_NTH_VALUE => {
                    let cell = *frame_row_cell_ptr(cur, f);
                    let n_null = if fn_spec.nth_const {
                        fn_spec.nth_null
                    } else {
                        cell.nth_null
                    };
                    let n_val = if fn_spec.nth_const {
                        fn_spec.nth_val
                    } else {
                        cell.nth
                    };
                    if n_null {
                        isnull = true;
                    } else if n_val <= 0 {
                        set_err(
                            err,
                            SiftStatus::ErrInvalidParam,
                            "argument of nth_value must be greater than zero",
                        );
                        if !err.is_null() {
                            (*err).arg0 = FRAME_ERR_NTH_VALUE;
                        }
                        return SiftStatus::ErrInvalidParam;
                    } else {
                        let fr = effective_frame(&fb.spec, &fn_spec);
                        let (lo, hi) = frame_bounds(fb, fr, r, g);
                        let target = kth_included(fb, fr.exclude, lo, hi, r, g, (n_val - 1) as u64);
                        let st = eval_nav(
                            fb,
                            f,
                            target,
                            scratch,
                            rcx,
                            &mut val,
                            &mut isnull,
                            &mut isnan_res,
                            err,
                        );
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
                _ => {
                    let fr = effective_frame(&fb.spec, &fn_spec);
                    if is_full_partition_agg(fr, &fn_spec) {
                        let ff = &*fb.func.add(f);
                        val = ff.full_val;
                        isnull = ff.full_null;
                    } else {
                        let (lo, hi) = frame_bounds(fb, fr, r, g);
                        let st = eval_agg_range(
                            fb,
                            f,
                            &fn_spec,
                            fr.exclude,
                            lo,
                            hi,
                            r,
                            g,
                            scratch,
                            &mut val,
                            &mut isnull,
                            err,
                        );
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
            }
            *out_res.add(f) = val;
            *flags.add(f) = isnull;
            *flags.add(nf + f) = isnan_res;
        }
        *got_out = true;
    }
    SiftStatus::Ok
}
