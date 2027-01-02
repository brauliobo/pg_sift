use crate::abi::vec::SVEC_F64;
use crate::c::sift_host_limit_get;
use crate::common::pg_alloc_bytes;
use crate::group::abi::SIFT_SEL_SLACK;
use crate::views::VecView;
use crate::win::rolling::{rolling_bytes, rolling_eval, rolling_needed_cap, rolling_push_input, rolling_reset};
use crate::win::stream::{
    EmitSrc, accumulate, close_partition, drain, emit_row, finish_peer, grow_ring, replay_spill, snapshot, wants_row,
};
use crate::win::stream_abi::{
    CSiftWinVal, CSiftWindowExec, CSiftWindowSpec, PgSlice, SIFT_WIN_MAX_OFFSET, SWIN_DENSE_RANK, SWIN_FIRST_VALUE,
    SWIN_LAG, SWIN_LEAD, SWIN_MAX, SWIN_MIN, SWIN_MODE_DISTINCT_FIRST, SWIN_MODE_WINDOW, SWIN_RANK, SWIN_ROW_NUMBER,
    WinEmitFn, WinNextFn, WinSkipFn, is_range_func, sift_win_frame_dict_stats, sift_win_frame_draining,
    sift_win_frame_free, sift_win_frame_reset, sift_win_needs_frame_buf, slice_bit, win_row_size,
};
use core::mem::size_of;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, PgBox, borrow::PgRef};
use sift_pg_base::pg::{McxtRef, check_interrupts};
use sift_simd::bits::mask_to_sel16;
use sift_vec::{VEC_LEN, VEC_WORDS};
fn norm_col(w: &mut CSiftWindowExec, c: usize, vv: &VecView<'_>) {
    let cn = usize::from(w.cn);
    let d = &mut w.col[c * VEC_LEN..c * VEC_LEN + cn];
    let dv = &mut w.colv[c * VEC_WORDS..(c + 1) * VEC_WORDS];
    dv.fill(0);
    let sel = (!w.batch.mask.is_null()).then(|| &w.sel[..cn]);
    for (j, dst) in d.iter_mut().enumerate() {
        let r = sel.map_or(j, |s| usize::from(s[j]));
        let valid = vv.is_valid(r);
        *dst = if valid { vv.int_at(r) } else { 0 };
        dv[j >> 6] |= u64::from(valid) << (j & 63);
    }
}
#[inline]
fn val_at(w: &CSiftWindowExec, f: usize, i: usize) -> (CSiftWinVal, bool) {
    let acol = (w.spec.n_part + w.spec.n_ord) as usize + f;
    if !w.col_bit(acol, i) {
        return (CSiftWinVal::default(), true);
    }
    let raw = w.col(acol)[i];
    let v = if w.funcs()[f].arg_type == SVEC_F64 {
        CSiftWinVal { raw: [raw as u64, 0] }
    } else {
        CSiftWinVal::from_i64(raw)
    };
    (v, false)
}
fn key_differs(w: &CSiftWindowExec, c0: usize, i: usize, cur: &[i64], cur_nulls: &[bool]) -> bool {
    for k in 0..cur.len() {
        let isnull = !w.col_bit(c0 + k, i);
        if isnull != cur_nulls[k] || (!isnull && w.col(c0 + k)[i] != cur[k]) {
            return true;
        }
    }
    false
}
fn next_set(m: &[u64; VEC_WORDS], from: u16, n: u16) -> u16 {
    let nw = usize::from(n).div_ceil(64);
    let w0 = usize::from(from) >> 6;
    for (w, &word) in m.iter().enumerate().take(nw).skip(w0) {
        let mask = if w == w0 { u64::MAX << (from & 63) } else { u64::MAX };
        let x = word & mask;
        if x != 0 {
            return n.min((w * 64 + x.trailing_zeros() as usize) as u16);
        }
    }
    n
}
fn topk_value(w: &CSiftWindowExec, peer_start: bool) -> i64 {
    let tf = w.spec.topk.func as usize;
    let (fn_spec, s) = (w.funcs()[tf], &w.fs[tf]);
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
fn take_row(w: &mut CSiftWindowExec, i: usize, peer_start: bool) -> Result<(), SiftError> {
    unsafe {
        if let Some(fb) = w.fb.as_mut() {
            let (orig_r, tag) = w.row_orig_and_tag(i);
            crate::win::frame::sift_rs_win_frame_push(fb, &w.batch, orig_r, tag, peer_start)?;
            w.n_recv += 1;
            w.st.max_pending = w.st.max_pending.max(w.n_recv);
            return Ok(());
        }
        if w.n_recv - w.pend_first >= u64::from(w.cap) {
            grow_ring(w)?;
        }
        let cur_idx = w.n_recv;
        w.fill_row(false, cur_idx, i);
        let nfuncs = w.spec.n_funcs as usize;
        for f in 0..nfuncs {
            let fn_spec = w.funcs()[f];
            let has_arg = !opt_slice(w.batch.arg, nfuncs)[f].is_null();
            let (arg, is_null) = if has_arg { val_at(w, f, i) } else { (CSiftWinVal::default(), true) };
            if fn_spec.rows_frame {
                let lead = fn_spec.frame_end.max(0) as u64;
                rolling_push_input(&mut w.fs[f].roll, cur_idx, arg, is_null);
                if cur_idx >= lead {
                    let (target, mut v) = (cur_idx - lead, CSiftWinVal::default());
                    let ok = rolling_eval(&fn_spec, &mut w.fs[f].roll, target, cur_idx + 1, &mut v)?;
                    w.set_res(target, f, v, !ok);
                }
                continue;
            }
            match fn_spec.kind {
                SWIN_ROW_NUMBER => w.set_res(cur_idx, f, CSiftWinVal::from_i64((cur_idx as i64) + 1), false),
                SWIN_RANK => {
                    let s = &mut w.fs[f];
                    if peer_start {
                        s.rank = (cur_idx as i64) + 1;
                    }
                    let rv = s.rank;
                    w.set_res(cur_idx, f, CSiftWinVal::from_i64(rv), false);
                }
                SWIN_DENSE_RANK => {
                    let s = &mut w.fs[f];
                    if peer_start {
                        s.dense += 1;
                    }
                    let dv = s.dense;
                    w.set_res(cur_idx, f, CSiftWinVal::from_i64(dv), false);
                }
                SWIN_FIRST_VALUE => {
                    let (fv, fnul) = {
                        let s = &mut w.fs[f];
                        if cur_idx == 0 {
                            s.first = arg;
                            s.first_null = is_null;
                            s.has_first = true;
                        }
                        (s.first, s.first_null)
                    };
                    w.set_res(cur_idx, f, fv, fnul);
                }
                SWIN_LAG => {
                    let off = fn_spec.offset as usize;
                    if off == 0 {
                        w.set_res(cur_idx, f, arg, is_null);
                    } else {
                        let slot = (cur_idx % (off as u64)) as usize;
                        if cur_idx < off as u64 {
                            w.default_of(cur_idx, f);
                        } else {
                            let s = &w.fs[f];
                            let (hv, hn) = (*s.hist.add(slot), *s.hist_null.add(slot) != 0);
                            w.set_res(cur_idx, f, hv, hn);
                        }
                        let s = &mut w.fs[f];
                        *s.hist.add(slot) = arg;
                        *s.hist_null.add(slot) = u8::from(is_null);
                    }
                }
                SWIN_LEAD => w.set_res(cur_idx, f, arg, is_null),
                _ => {
                    accumulate(w, f, arg, is_null)?;
                    if !fn_spec.range_frame {
                        let mut val = CSiftWinVal::default();
                        let ok = snapshot(w, f, &mut val)?;
                        w.set_res(cur_idx, f, val, !ok);
                    }
                }
            }
        }
        w.n_recv += 1;
        w.st.max_pending = w.st.max_pending.max(w.n_recv - w.pend_first);
        Ok(())
    }
}
fn reset_partition(w: &mut CSiftWindowExec, i: usize) {
    w.save_cur(false, i);
    w.has_cur = true;
    w.part_finalized = false;
    w.skipping = false;
    let nf = w.spec.n_funcs as usize;
    for f in 0..nf {
        let rows_frame = w.funcs()[f].rows_frame;
        let s = &mut w.fs[f];
        s.count = 0;
        s.sum_i = 0;
        s.sum_f = 0.0;
        s.mm = CSiftWinVal::default();
        s.rank = 0;
        s.dense = 0;
        if rows_frame {
            rolling_reset(&mut s.roll);
        }
    }
}
fn skip_partition(w: &mut CSiftWindowExec) -> Result<(), SiftError> {
    w.skipping = true;
    w.st.skips += 1;
    if let Some(skip_fn) = w.skip {
        return unsafe {
            crate::leaf::direct::try_pg(|| skip_fn(w.src.cast(), w.cur_part.as_ptr(), w.cur_pnull.as_ptr()))
        };
    }
    Ok(())
}
fn row_step(w: &mut CSiftWindowExec, i: usize, pstart: bool, ostart: bool) -> Result<bool, SiftError> {
    let peer_start = pstart || ostart;
    if pstart {
        close_partition(w)?;
        if !wants_row(w) {
            return Ok(false);
        }
        reset_partition(w, i);
    } else if ostart && w.has_range {
        finish_peer(w)?;
        drain(w, false)?;
        if !wants_row(w) {
            return Ok(false);
        }
    }
    if peer_start {
        w.save_cur(true, i);
    }
    w.st.rows_looked += 1;
    if w.spec.mode != SWIN_MODE_WINDOW {
        w.fill_row(true, 0, i);
        if w.spec.mode == SWIN_MODE_DISTINCT_FIRST {
            emit_row(w, EmitSrc::Distinct)?;
            skip_partition(w)?;
        } else {
            w.has_cand = true;
            w.n_recv += 1;
        }
    } else if w.spec.topk.active && topk_value(w, peer_start) > w.spec.topk.k {
        skip_partition(w)?;
    } else {
        take_row(w, i, peer_start)?;
        if w.spec.topk.active
            && w.funcs()[w.spec.topk.func as usize].kind == SWIN_ROW_NUMBER
            && (w.n_recv as i64) >= w.spec.topk.k
        {
            skip_partition(w)?;
        }
    }
    Ok(true)
}
fn run_starts(values: &[i64], valid: &[u64], out: &mut [u64]) {
    let mut before = 0u64;
    for (w, ((slot, chunk), &valid)) in out.iter_mut().zip(values.chunks(64)).zip(valid).enumerate() {
        let from = w * 64;
        let changed = chunk
            .iter()
            .enumerate()
            .fold(0u64, |word, (i, &x)| word | (u64::from(x != values[(from + i).saturating_sub(1)]) << i));
        let valid = valid & (u64::MAX >> (64 - chunk.len()));
        let previous = valid << 1 | before;
        let rows = u64::MAX >> (64 - chunk.len());
        *slot = ((valid ^ previous) | (valid & changed)) & rows | u64::from(w == 0);
        before = valid >> 63;
    }
}
fn prepare_batch(w: &mut CSiftWindowExec) {
    let (nk, no, nf) = (w.spec.n_part as usize, w.spec.n_ord as usize, w.spec.n_funcs as usize);
    let b = w.batch;
    unsafe {
        w.cn = if !b.mask.is_null() {
            let mask_s = opt_slice(b.mask, usize::from(b.n).div_ceil(64));
            mask_to_sel16(&mut w.sel, mask_s, b.n)
        } else {
            b.n
        };
        w.st.rows_in += u64::from(w.cn);
        if w.cn == 0 {
            return;
        }
        let max_row = usize::from(b.n);
        for (k, &vp) in opt_slice(b.part, nk).iter().enumerate() {
            norm_col(w, k, &VecView::with_len(&*vp, max_row));
        }
        for (k, &vp) in opt_slice(b.ord, no).iter().enumerate() {
            norm_col(w, nk + k, &VecView::with_len(&*vp, max_row));
        }
        if w.fb.is_null() {
            for (f, &vp) in opt_slice(b.arg, nf).iter().enumerate() {
                if !vp.is_null() {
                    norm_col(w, nk + no + f, &VecView::with_len(&*vp, max_row));
                }
            }
        }
    }
    w.pchg = [0u64; VEC_WORDS];
    w.ochg = [0u64; VEC_WORDS];
    let nw = usize::from(w.cn).div_ceil(64);
    for k in 0..(nk + no) {
        let mut tmp = [0u64; VEC_WORDS];
        run_starts(w.col(k), &w.colv(k)[..nw], &mut tmp);
        let dst = if k < nk { &mut w.pchg } else { &mut w.ochg };
        for (d, &t) in dst.iter_mut().zip(&tmp).take(nw) {
            *d |= t;
        }
    }
}
pub fn sift_rs_window_create<'a, S, E>(
    cxt: McxtRef<'a>,
    sp: &CSiftWindowSpec,
    max_bytes: u64,
    next: Option<WinNextFn>,
    skip: Option<WinSkipFn>,
    src: Option<PgRef<'_, S>>,
    emit: Option<WinEmitFn>,
    emit_arg: Option<PgRef<'_, E>>,
) -> Result<PgBox<'a, CSiftWindowExec>, SiftError> {
    unsafe {
        let alloc = |bytes: usize, align, zero| pg_alloc_bytes(cxt.as_ptr(), bytes, align, zero);
        let mut owner = cxt.zeroed::<CSiftWindowExec>()?;
        let w = &mut *owner;
        w.spec = *sp;
        let (np, no, nf) = (sp.n_part.max(0) as usize, sp.n_ord.max(0) as usize, sp.n_funcs.max(0) as usize);
        let ncols = np + no + nf;
        w.alloc_core_bufs(cxt, np, no, nf)?;
        let mut fbytes =
            (ncols as u64) * ((VEC_LEN * 8 + VEC_WORDS * 8) as u64) + ((VEC_LEN + SIFT_SEL_SLACK) * 2) as u64;
        for fn_spec in opt_slice(sp.funcs, nf) {
            if fn_spec.kind == SWIN_LAG {
                fbytes += u64::from(fn_spec.offset) * (size_of::<CSiftWinVal>() as u64 + 1);
            }
            if fn_spec.rows_frame {
                fbytes += rolling_bytes(fn_spec);
            }
        }
        w.fixed_bytes = fbytes;
        w.done = sp.limit == 0;
        w.cxt = cxt.as_ptr();
        w.next = next;
        w.skip = skip;
        w.src = src.map_or(core::ptr::null_mut(), |p| p.as_ptr().cast());
        w.emit = emit;
        w.emit_arg = emit_arg.map_or(core::ptr::null_mut(), |p| p.as_ptr().cast());
        w.row_size = win_row_size(sp.n_funcs);
        if sift_win_needs_frame_buf(sp) {
            if sp.topk.active {
                return Err(SiftError::unsupported(
                    "a top-K of each partition cannot go with a general frame or ranking value function",
                    "Run the window function in PostgreSQL.",
                ));
            }
            w.max_bytes = max_bytes.max(w.fixed_bytes + 128 * (w.row_size as u64));
            w.fb = crate::win::frame::sift_rs_win_frame_create(cxt, sp, w.max_bytes)?.into_raw();
            w.frame_row = PgSlice::alloc(cxt, w.row_size, 0, 16)?;
            return Ok(owner);
        }
        let max_off = sift_host_limit_get(c"win_offset".as_ptr(), SIFT_WIN_MAX_OFFSET) as u32;
        for (f, fn_spec) in opt_slice(sp.funcs, nf).iter().enumerate() {
            if fn_spec.kind == SWIN_LEAD {
                w.max_lead = w.max_lead.max(fn_spec.offset);
            }
            if fn_spec.rows_frame {
                w.has_rows_frame = true;
                if fn_spec.frame_end > 0 {
                    w.max_lead = w.max_lead.max(fn_spec.frame_end as u32);
                }
                let rs = &mut w.fs[f].roll;
                rs.rb_cap = rolling_needed_cap(fn_spec);
                rs.rb_val = alloc((rs.rb_cap as usize) * size_of::<CSiftWinVal>(), 16, true)?.cast();
                rs.rb_null = alloc(rs.rb_cap as usize, 1, true)?.cast();
                if fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX {
                    rs.dq_idx = alloc((rs.rb_cap as usize) * 8, 8, true)?.cast();
                }
            }
            w.has_range |= is_range_func(fn_spec);
            if (fn_spec.kind == SWIN_LAG || fn_spec.kind == SWIN_LEAD) && fn_spec.offset > max_off {
                return Err(SiftError::limit(
                    format!("window offset {} is above the limit {}", fn_spec.offset, max_off),
                    format!("Use an offset of at most {}.", max_off),
                ));
            }
            if fn_spec.kind == SWIN_LAG && fn_spec.offset > 0 {
                let s = &mut w.fs[f];
                s.hist = alloc((fn_spec.offset as usize) * size_of::<CSiftWinVal>(), 16, true)?.cast();
                s.hist_null = alloc(fn_spec.offset as usize, 1, true)?.cast();
            }
        }
        if sp.topk.active && sp.mode != SWIN_MODE_WINDOW {
            return Err(SiftError::unsupported(
                "a top-K of each partition is of a window, not of DISTINCT ON",
                "Run the DISTINCT ON without a top-K.",
            ));
        }
        if sp.topk.active && (w.max_lead > 0 || w.has_range) {
            return Err(SiftError::unsupported(
                "a top-K of each partition cannot go with a LEAD or a RANGE frame",
                "Use ROWS frames and no LEAD, or take the rows after the window.",
            ));
        }
        w.cap = 64;
        while w.cap < w.max_lead + 2 {
            w.cap *= 2;
        }
        w.max_bytes = max_bytes.max(w.fixed_bytes + u64::from(w.cap) * (w.row_size as u64));
        w.ring = PgSlice::alloc(cxt, (w.cap as usize) * w.row_size, 0, 16)?;
        if sp.mode != SWIN_MODE_WINDOW {
            w.distinct_row = PgSlice::alloc(cxt, w.row_size, 0, 16)?;
        }
        Ok(owner)
    }
}
pub fn sift_window_free(mut w: PgBox<'_, CSiftWindowExec>) {
    if let Some(fb) = unsafe { PgBox::from_raw(w.fb) } {
        sift_win_frame_free(fb);
    }
    w.free_buffers();
}
pub fn sift_rs_window_step(w: &mut CSiftWindowExec) -> Result<bool, SiftError> {
    w.yield_at = w.st.rows_out + 1;
    unsafe {
        while wants_row(w) {
            if w.frame_draining {
                drain(w, true)?;
                if let Some(fb) = w.fb.as_mut()
                    && !sift_win_frame_draining(fb)
                {
                    sift_win_frame_reset(fb);
                    (w.frame_draining, w.has_cur, w.n_recv, w.pend_first, w.group_first) = (false, false, 0, 0, 0);
                }
                if !wants_row(w) {
                    break;
                }
            }
            if w.spill_rewound {
                replay_spill(w)?;
            }
            if w.spec.mode == SWIN_MODE_WINDOW {
                drain(w, false)?;
            }
            if !wants_row(w) {
                break;
            }
            if w.pos < w.cn {
                let (i, nk) = (usize::from(w.pos), w.spec.n_part as usize);
                let pstart = if i == 0 {
                    if !w.has_cur { true } else { key_differs(w, 0, 0, &w.cur_part, &w.cur_pnull) }
                } else {
                    slice_bit(&w.pchg, i)
                };
                let ostart =
                    if i == 0 { key_differs(w, nk, 0, &w.cur_ord, &w.cur_onull) } else { slice_bit(&w.ochg, i) };
                if w.skipping && !pstart {
                    w.pos = next_set(&w.pchg, w.pos + 1, w.cn);
                } else if row_step(w, i, pstart, ostart)? {
                    w.pos += 1;
                }
            } else if w.eof {
                close_partition(w)?;
                break;
            } else {
                check_interrupts()?;
                w.batch.n = 0;
                w.pos = 0;
                let got = if let Some(next_fn) = w.next {
                    crate::leaf::direct::try_pg(|| next_fn(w.src.cast(), &mut w.batch))?
                } else {
                    false
                };
                w.eof = !got;
                prepare_batch(w);
            }
        }
        if let Some(fb) = w.fb.as_ref() {
            (w.st.dict_hits, w.st.dict_entries) = sift_win_frame_dict_stats(fb);
        }
    }
    Ok(w.st.rows_out == w.yield_at)
}
