use crate::abi::vec::SVEC_F64;
use crate::win::frame_eval::{sift_rs_win_frame_finish, sift_rs_win_frame_next};
use crate::win::rolling::rolling_eval;
use crate::win::stream_abi::{
    CSiftWinVal, CSiftWindowExec, SIFT_WIN_NO_LIMIT, SWIN_AVG, SWIN_COUNT, SWIN_COUNT_STAR, SWIN_MAX, SWIN_MIN,
    SWIN_MODE_DISTINCT_LAST, SWIN_MODE_WINDOW, SWIN_SUM, is_range_func, row_set_res, sift_r3_win_call_emit,
    sift_win_avg_integer, sift_win_frame_draining, sift_win_frame_reset, win_f8_add,
};
use sift_abi::float::f8_cmp;
use sift_host::SiftError;
use sift_pg_base::pg::{SpillFile, check_interrupts};

#[inline]
pub unsafe fn bit_at(m: *const u64, i: usize) -> bool {
    ((unsafe { *m.add(i >> 6) } >> (i & 63)) & 1) != 0
}
#[inline]
pub fn wants_row(w: &CSiftWindowExec) -> bool {
    !w.done && w.st.rows_out < w.yield_at
}
#[derive(Copy, Clone)]
pub(super) enum EmitSrc {
    Ring(u64),
    Replay,
    Distinct,
    Frame,
}
pub(super) fn emit_row(w: &mut CSiftWindowExec, src: EmitSrc) -> Result<(), SiftError> {
    let cur_seen = w.seen;
    w.seen += 1;
    if cur_seen < w.spec.offset {
        return Ok(());
    }
    if let Some(emit_fn) = w.emit {
        let row = match src {
            EmitSrc::Ring(idx) => w.slot(idx).as_ptr(),
            EmitSrc::Replay => w.replay.as_ptr(),
            EmitSrc::Distinct => w.distinct_row.as_ptr(),
            EmitSrc::Frame => w.frame_row.as_ptr(),
        };
        unsafe { sift_r3_win_call_emit(emit_fn, w.emit_arg.cast(), row)? };
    }
    w.st.rows_out += 1;
    if w.spec.limit != SIFT_WIN_NO_LIMIT && w.seen - w.spec.offset >= w.spec.limit {
        w.done = true;
    }
    Ok(())
}
fn spill_file(w: &CSiftWindowExec) -> Result<&SpillFile, SiftError> {
    w.spill.as_ref().ok_or_else(|| SiftError::invariant("window spill file missing"))
}
fn spill_ring(w: &mut CSiftWindowExec) -> Result<(), SiftError> {
    let upto = w.n_recv - u64::from(w.max_lead);
    if w.spill.is_none() {
        w.spill = Some(SpillFile::for_query()?);
        w.ensure_replay()?;
    }
    for i in w.pend_first..upto {
        w.resolve_lead(i);
        spill_file(w)?.write(w.slot(i))?;
        if (i & 1023) == 0 {
            check_interrupts()?;
        }
    }
    w.n_spilled += upto - w.pend_first;
    w.pend_first = upto;
    Ok(())
}
pub fn grow_ring(w: &mut CSiftWindowExec) -> Result<(), SiftError> {
    if !w.try_grow_ring()? {
        spill_ring(w)?;
    }
    Ok(())
}
pub fn snapshot(w: &CSiftWindowExec, f: usize, v: &mut CSiftWinVal) -> Result<bool, SiftError> {
    let (fn_spec, s) = (w.funcs()[f], &w.fs[f]);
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
            *v = if flt { CSiftWinVal::from_f64(s.sum_f) } else { CSiftWinVal::from_i128(s.sum_i) };
            Ok(true)
        }
        SWIN_AVG => {
            if s.count == 0 {
                return Ok(false);
            }
            win_avg_snapshot(flt, s.sum_f, s.sum_i, s.count, v)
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
pub fn win_avg_snapshot(
    flt: bool,
    sum_f: f64,
    sum_i: i128,
    count: u64,
    out: &mut CSiftWinVal,
) -> Result<bool, SiftError> {
    if flt {
        *out = CSiftWinVal::from_f64(sum_f / (count as f64));
        return Ok(true);
    }
    if !sift_win_avg_integer(sum_i, count, out) {
        return Err(SiftError::invariant("window: the average of integers does not fit"));
    }
    Ok(true)
}
pub fn win_minmax_update_words(mm_words: &mut [u64; 2], count: u64, arg_words: [u64; 2], flt: bool, is_min: bool) {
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
pub fn win_minmax_update(mm: &mut CSiftWinVal, count: u64, arg: CSiftWinVal, flt: bool, is_min: bool) {
    win_minmax_update_words(&mut mm.raw, count, arg.raw, flt, is_min);
}
pub fn accumulate(w: &mut CSiftWindowExec, f: usize, arg: CSiftWinVal, is_null: bool) -> Result<(), SiftError> {
    let fn_spec = w.funcs()[f];
    let s = &mut w.fs[f];
    let flt = fn_spec.arg_type == SVEC_F64;
    if fn_spec.kind == SWIN_COUNT_STAR {
        s.count += 1;
        return Ok(());
    }
    if is_null {
        return Ok(());
    }
    if fn_spec.kind == SWIN_SUM || fn_spec.kind == SWIN_AVG {
        if flt {
            s.sum_f = if s.count > 0 { win_f8_add(&fn_spec, s.sum_f, arg.as_f64())? } else { arg.as_f64() };
        } else {
            s.sum_i = s.sum_i.wrapping_add(i128::from(arg.as_i64()));
        }
    } else if fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX {
        win_minmax_update(&mut s.mm, s.count, arg, flt, fn_spec.kind == SWIN_MIN);
    }
    s.count += 1;
    Ok(())
}
pub fn replay_spill(w: &mut CSiftWindowExec) -> Result<(), SiftError> {
    let nfuncs = w.spec.n_funcs as usize;
    while w.n_spilled > 0 && wants_row(w) {
        check_interrupts()?;
        let file = w.spill.as_ref().ok_or_else(|| SiftError::invariant("window spill file missing"))?;
        file.read(&mut w.replay)?;
        for f in 0..nfuncs {
            if is_range_func(&w.funcs()[f]) {
                row_set_res(nfuncs, &mut w.replay, f, w.range_val[f], w.range_nulls[f]);
            }
        }
        w.n_spilled -= 1;
        emit_row(w, EmitSrc::Replay)?;
    }
    if w.n_spilled == 0 {
        (w.spill, w.spill_rewound) = (None, false);
    }
    Ok(())
}
pub fn finish_peer(w: &mut CSiftWindowExec) -> Result<(), SiftError> {
    if w.group_first == w.n_recv {
        return Ok(());
    }
    let nfuncs = w.spec.n_funcs as usize;
    for f in 0..nfuncs {
        if is_range_func(&w.funcs()[f]) {
            let mut val = CSiftWinVal::default();
            let is_null = !snapshot(w, f, &mut val)?;
            (w.range_val[f], w.range_nulls[f]) = (val, is_null);
            let start = w.group_first.max(w.pend_first);
            for i in start..w.n_recv {
                w.set_res(i, f, val, is_null);
            }
        }
    }
    w.group_first = w.n_recv;
    if let Some(file) = &w.spill {
        file.rewind()?;
        w.spill_rewound = true;
        return replay_spill(w);
    }
    Ok(())
}
pub fn drain(w: &mut CSiftWindowExec, closing: bool) -> Result<(), SiftError> {
    if let Some(fb) = unsafe { w.fb.as_mut() } {
        if !closing {
            return Ok(());
        }
        unsafe { sift_rs_win_frame_finish(fb)? };
        while wants_row(w) {
            if !unsafe { sift_rs_win_frame_next(fb, &mut w.frame_row)? } {
                break;
            }
            emit_row(w, EmitSrc::Frame)?;
            let pf = w.pend_first;
            w.pend_first += 1;
            if (pf & 1023) == 0 {
                check_interrupts()?;
            }
        }
        return Ok(());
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
        w.resolve_lead(idx);
        emit_row(w, EmitSrc::Ring(idx))?;
        w.pend_first += 1;
        if (idx & 1023) == 0 {
            check_interrupts()?;
        }
    }
    Ok(())
}
pub fn close_partition(w: &mut CSiftWindowExec) -> Result<(), SiftError> {
    if !w.has_cur {
        return Ok(());
    }
    if w.spec.mode == SWIN_MODE_DISTINCT_LAST && w.has_cand {
        w.has_cand = false;
        emit_row(w, EmitSrc::Distinct)?;
    }
    if w.spec.mode == SWIN_MODE_WINDOW {
        if let Some(fb) = unsafe { w.fb.as_mut() } {
            w.frame_draining = true;
            drain(w, true)?;
            if sift_win_frame_draining(fb) {
                return Ok(());
            }
            sift_win_frame_reset(fb);
            (w.frame_draining, w.has_cur, w.n_recv, w.pend_first, w.group_first) = (false, false, 0, 0, 0);
            return Ok(());
        }
        if !w.part_finalized {
            if w.has_rows_frame {
                let nfuncs = w.spec.n_funcs as usize;
                for f in 0..nfuncs {
                    let fn_spec = w.funcs()[f];
                    if fn_spec.rows_frame && fn_spec.frame_end > 0 {
                        let from = w.n_recv.saturating_sub(fn_spec.frame_end as u64);
                        let n_recv = w.n_recv;
                        for t in from..n_recv {
                            let mut v = CSiftWinVal::default();
                            let ok = rolling_eval(&fn_spec, &mut w.fs[f].roll, t, n_recv, &mut v)?;
                            w.set_res(t, f, v, !ok);
                        }
                    }
                }
            }
            if w.has_range {
                finish_peer(w)?;
            }
            w.part_finalized = true;
        }
        drain(w, true)?;
        if w.pend_first < w.n_recv {
            return Ok(());
        }
    }
    (w.has_cur, w.part_finalized, w.n_recv, w.pend_first, w.group_first) = (false, false, 0, 0, 0);
    Ok(())
}
