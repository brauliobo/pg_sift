use crate::abi::vec::SVEC_F64;
use crate::c::{sift_host_buffile_close, sift_host_free, sift_host_limit_get};
use crate::common::{aggk, pg_alloc_bytes};
use crate::group::abi::SIFT_SEL_SLACK;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::rows_abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::win::rolling::{
    rolling_bytes, rolling_eval, rolling_needed_cap, rolling_push_input, rolling_reset,
};
use crate::win::stream::{
    accumulate, bit_at, close_partition, col_ptr, colv_ptr, default_of, drain, emit_row,
    finish_peer, grow_ring, replay_spill, set_res, slot_of, snapshot, wants_row,
};
use crate::win::stream_abi::{
    CSiftWinStats, CSiftWinVal, CSiftWindowExec, CSiftWindowSpec, FuncState, SIFT_WIN_MAX_OFFSET,
    SWIN_DENSE_RANK, SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LEAD, SWIN_MAX, SWIN_MIN,
    SWIN_MODE_DISTINCT_FIRST, SWIN_MODE_WINDOW, SWIN_RANK, SWIN_ROW_NUMBER, WinEmitFn, WinNextFn,
    WinSkipFn, is_range_func, sift_r3_win_call_next, sift_r3_win_call_skip,
    sift_r3_win_frame_create, sift_win_frame_dict_stats, sift_win_frame_draining,
    sift_win_frame_free, sift_win_frame_reset, sift_win_needs_frame_buf, win_row_size,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::check_interrupts;
use sift_vec::{VEC_LEN, VEC_WORDS};
fn norm_col(w: &mut CSiftWindowExec, c: usize, v: &CSiftVec) {
    let cn = w.cn as usize;
    let d_ptr = col_ptr(w, c);
    let dv_ptr = colv_ptr(w, c);
    unsafe {
        let dv = sift_pg_base::guard::opt_slice_mut(dv_ptr, VEC_WORDS);
        dv.fill(0);
        let d = sift_pg_base::guard::opt_slice_mut(d_ptr, cn);
        let sel = (!w.batch.mask.is_null()).then(|| sift_pg_base::guard::opt_slice(w.sel, cn));
        let max_row = match sel {
            Some(s) => s
                .iter()
                .copied()
                .map(usize::from)
                .max()
                .map_or(0, |m| m + 1),
            None => cn,
        };
        let vv = crate::views::VecView::with_len(v, max_row);
        for (j, dst) in d.iter_mut().enumerate() {
            let r = sel.map_or(j, |s| usize::from(s[j]));
            let valid = vv.is_valid(r);
            let x = if valid { vv.int_at(r) } else { 0 };
            *dst = x;
            dv[j >> 6] |= u64::from(valid) << (j & 63);
        }
    }
}
#[inline]
fn val_at(w: &CSiftWindowExec, f: usize, i: usize) -> (CSiftWinVal, bool) {
    let acol = (w.spec.n_part + w.spec.n_ord) as usize + f;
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
    unsafe {
        let (curs, cnulls) = (opt_slice(cur, n), opt_slice(cur_nulls, n));
        for k in 0..n {
            let isnull = !bit_at(colv_ptr(w, c0 + k), i);
            if isnull != cnulls[k] || (!isnull && *col_ptr(w, c0 + k).add(i) != curs[k]) {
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
        ptr::write_unaligned(row.cast::<u64>(), tag);
        ptr::write_unaligned(row.add(8).cast::<u64>(), w.n_recv);
        let nfuncs = w.spec.n_funcs as usize;
        let flags = row.add(16).cast::<CSiftWinVal>().add(nfuncs).cast::<u8>();
        sift_pg_base::guard::opt_slice_mut(flags, 2 * nfuncs).fill(0);
    }
}
fn topk_value(w: &CSiftWindowExec, peer_start: bool) -> i64 {
    let tf = w.spec.topk.func as usize;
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
unsafe fn take_row(w: &mut CSiftWindowExec, i: usize, peer_start: bool) -> Result<(), SiftError> {
    unsafe {
        if !w.fb.is_null() {
            let (orig_r, tag) = {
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
            crate::win::frame::sift_rs_win_frame_push(
                w.fb.cast(),
                &w.batch,
                orig_r,
                tag,
                peer_start,
            )?;
            w.n_recv += 1;
            w.st.max_pending = w.st.max_pending.max(w.n_recv);
            return Ok(());
        }
        if w.n_recv - w.pend_first >= u64::from(w.cap) {
            grow_ring(w)?;
        }
        let row = slot_of(w, w.n_recv);
        sift_pg_base::guard::opt_slice_mut(row, w.row_size).fill(0);
        fill_row(w, i, row);
        let nfuncs = w.spec.n_funcs as usize;
        for (f, &fn_spec) in sift_pg_base::guard::opt_slice(w.spec.funcs, nfuncs)
            .iter()
            .enumerate()
        {
            let has_arg = !(*w.batch.arg.add(f)).is_null();
            let (arg, is_null) = if has_arg {
                val_at(w, f, i)
            } else {
                (CSiftWinVal::default(), true)
            };
            if fn_spec.rows_frame {
                let lead = fn_spec.frame_end.max(0) as u64;
                rolling_push_input(&mut (*w.fs.add(f)).roll, w.n_recv, arg, is_null);
                if w.n_recv >= lead {
                    let (target, mut v) = (w.n_recv - lead, CSiftWinVal::default());
                    let ok = rolling_eval(
                        &fn_spec,
                        &mut (*w.fs.add(f)).roll,
                        target,
                        w.n_recv + 1,
                        &mut v,
                    )?;
                    set_res(w, slot_of(w, target), f, v, !ok);
                }
                continue;
            }
            match fn_spec.kind {
                SWIN_ROW_NUMBER => {
                    set_res(
                        w,
                        row,
                        f,
                        CSiftWinVal::from_i64((w.n_recv as i64) + 1),
                        false,
                    );
                }
                SWIN_RANK => {
                    let s = &mut *w.fs.add(f);
                    if peer_start {
                        s.rank = (w.n_recv as i64) + 1;
                    }
                    let rv = s.rank;
                    set_res(w, row, f, CSiftWinVal::from_i64(rv), false);
                }
                SWIN_DENSE_RANK => {
                    let s = &mut *w.fs.add(f);
                    if peer_start {
                        s.dense += 1;
                    }
                    let dv = s.dense;
                    set_res(w, row, f, CSiftWinVal::from_i64(dv), false);
                }
                SWIN_LAG => {
                    if fn_spec.offset == 0 {
                        set_res(w, row, f, arg, is_null);
                    } else {
                        let at = (w.n_recv % u64::from(fn_spec.offset)) as usize;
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
                SWIN_LEAD => set_res(w, row, f, arg, is_null),
                SWIN_FIRST_VALUE => {
                    let (fv, fnul) = {
                        let s = &mut *w.fs.add(f);
                        if w.n_recv == 0 {
                            s.first = arg;
                            s.first_null = is_null;
                        }
                        (s.first, s.first_null)
                    };
                    set_res(w, row, f, fv, fnul);
                }
                _ => {
                    accumulate(w, f, arg, is_null)?;
                    if !fn_spec.range_frame {
                        let mut v = CSiftWinVal::default();
                        let ok = snapshot(w, f, &mut v)?;
                        set_res(w, row, f, v, !ok);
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
    let (np, nf) = (w.spec.n_part as usize, w.spec.n_funcs as usize);
    unsafe {
        let (cur_part, cur_pnull) = (
            opt_slice_mut(w.cur_part, np),
            opt_slice_mut(w.cur_pnull, np),
        );
        for k in 0..np {
            cur_part[k] = *col_ptr(w, k).add(i);
            cur_pnull[k] = !bit_at(colv_ptr(w, k), i);
        }
        w.has_cur = true;
        w.part_finalized = false;
        w.skipping = false;
        for (s, fn_spec) in opt_slice_mut(w.fs, nf)
            .iter_mut()
            .zip(opt_slice(w.spec.funcs, nf))
        {
            s.count = 0;
            s.sum_i = 0;
            s.sum_f = 0.0;
            s.mm = CSiftWinVal::default();
            s.rank = 0;
            s.dense = 0;
            if fn_spec.rows_frame {
                rolling_reset(&mut s.roll);
            }
        }
    }
}
unsafe fn skip_partition(w: &mut CSiftWindowExec) -> Result<(), SiftError> {
    w.skipping = true;
    w.st.skips += 1;
    if let Some(skip_fn) = w.skip {
        return unsafe { sift_r3_win_call_skip(skip_fn, w.src, w.cur_part, w.cur_pnull) };
    }
    Ok(())
}
unsafe fn row_step(
    w: &mut CSiftWindowExec,
    i: usize,
    pstart: bool,
    ostart: bool,
) -> Result<bool, SiftError> {
    unsafe {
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
            let (np, no) = (w.spec.n_part as usize, w.spec.n_ord as usize);
            let (cur_ord, cur_onull) =
                (opt_slice_mut(w.cur_ord, no), opt_slice_mut(w.cur_onull, no));
            for k in 0..no {
                cur_ord[k] = *col_ptr(w, np + k).add(i);
                cur_onull[k] = !bit_at(colv_ptr(w, np + k), i);
            }
        }
        w.st.rows_looked += 1;
        if w.spec.mode != SWIN_MODE_WINDOW {
            let nf = w.spec.n_funcs as usize;
            fill_row(w, i, w.distinct_row);
            let flags = w
                .distinct_row
                .add(16)
                .cast::<CSiftWinVal>()
                .add(nf)
                .cast::<bool>();
            opt_slice_mut(flags, nf).fill(true);
            if w.spec.mode == SWIN_MODE_DISTINCT_FIRST {
                emit_row(w, w.distinct_row)?;
                skip_partition(w)?;
            } else {
                w.has_cand = true;
                w.n_recv += 1;
            }
        } else if w.spec.topk.active && topk_value(w, peer_start) > w.spec.topk.k {
            skip_partition(w)?;
        } else {
            take_row(w, i, peer_start)?;
            if w.spec.topk.active {
                let tk_kind = (*w.spec.funcs.add(w.spec.topk.func as usize)).kind;
                if tk_kind == SWIN_ROW_NUMBER && (w.n_recv as i64) >= w.spec.topk.k {
                    skip_partition(w)?;
                }
            }
        }
        Ok(true)
    }
}
fn prepare_batch(w: &mut CSiftWindowExec) {
    let (nk, no, nf) = (
        w.spec.n_part as usize,
        w.spec.n_ord as usize,
        w.spec.n_funcs as usize,
    );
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
            for (f, &vp) in sift_pg_base::guard::opt_slice(w.batch.arg, nf)
                .iter()
                .enumerate()
            {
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
pub unsafe fn sift_rs_window_create(
    cxt: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
    next: Option<WinNextFn>,
    skip: Option<WinSkipFn>,
    src: *mut u8,
    emit: Option<WinEmitFn>,
    emit_arg: *mut c_void,
) -> Result<*mut CSiftWindowExec, SiftError> {
    unsafe {
        let sp = &*spec;
        let alloc = |bytes: usize, align, zero| pg_alloc_bytes(cxt, bytes, align, zero);
        let w_ptr = alloc(size_of::<CSiftWindowExec>(), 16, true)?.cast::<CSiftWindowExec>();
        let w = &mut *w_ptr;
        w.spec = *sp;
        let np = sp.n_part.max(0) as usize;
        let no = sp.n_ord.max(0) as usize;
        let nf = sp.n_funcs.max(0) as usize;
        let ncols = np + no + nf;
        w.cur_part = alloc(np * size_of::<i64>(), 8, false)?.cast();
        w.cur_ord = alloc(no * size_of::<i64>(), 8, true)?.cast();
        w.cur_pnull = alloc(np * size_of::<bool>(), 1, false)?.cast();
        w.cur_onull = alloc(no * size_of::<bool>(), 1, true)?.cast();
        w.range_val = alloc(nf * size_of::<CSiftWinVal>(), 16, true)?.cast();
        w.range_nulls = alloc(nf * size_of::<bool>(), 1, false)?.cast();
        w.fs = alloc(nf * size_of::<FuncState>(), 16, true)?.cast();
        w.batch.part = alloc(np * size_of::<*const CSiftVec>(), 8, false)?.cast();
        w.batch.ord = alloc(no * size_of::<*const CSiftVec>(), 8, false)?.cast();
        w.batch.arg = alloc(nf * size_of::<*const CSiftVec>(), 8, true)?.cast();
        w.batch.arg2 = alloc(nf * size_of::<*const CSiftVec>(), 8, true)?.cast();
        let mut fbytes = (ncols as u64) * ((VEC_LEN * 8 + VEC_WORDS * 8) as u64)
            + ((VEC_LEN + SIFT_SEL_SLACK) * 2) as u64;
        for fn_spec in sift_pg_base::guard::opt_slice(sp.funcs, nf) {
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
        w.col = alloc(ncols * VEC_LEN * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true)?.cast();
        w.colv = alloc(ncols * VEC_WORDS * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true)?.cast();
        w.sel = alloc((VEC_LEN + SIFT_SEL_SLACK) * 2, SIFT_VEC_ALIGN, true)?.cast();
        w.row_size = win_row_size(sp.n_funcs);
        if sift_win_needs_frame_buf(spec) {
            if sp.topk.active {
                return Err(SiftError::unsupported(
                    "a top-K of each partition cannot go with a general frame or ranking value function",
                    "Run the window function in PostgreSQL.",
                ));
            }
            w.max_bytes = max_bytes.max(w.fixed_bytes + 128 * (w.row_size as u64));
            w.fb = sift_r3_win_frame_create(cxt, spec, w.max_bytes)?.cast();
            w.frame_row = alloc(w.row_size, 16, true)?.cast();
            return Ok(w_ptr);
        }
        let max_off = sift_host_limit_get(c"win_offset".as_ptr(), SIFT_WIN_MAX_OFFSET) as u32;
        for (f, fn_spec) in sift_pg_base::guard::opt_slice(sp.funcs, nf)
            .iter()
            .enumerate()
        {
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
                    alloc((rs.rb_cap as usize) * size_of::<CSiftWinVal>(), 16, true)?.cast();
                rs.rb_null = alloc(rs.rb_cap as usize, 1, true)?.cast();
                if fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX {
                    rs.dq_idx = alloc((rs.rb_cap as usize) * 8, 8, true)?.cast();
                }
            }
            w.has_range |= is_range_func(fn_spec);
            if (fn_spec.kind == SWIN_LAG || fn_spec.kind == SWIN_LEAD) && fn_spec.offset > max_off {
                return Err(SiftError::limit(
                    format!(
                        "window offset {} is above the limit {}",
                        fn_spec.offset, max_off
                    ),
                    format!("Use an offset of at most {}.", max_off),
                ));
            }
            if fn_spec.kind == SWIN_LAG && fn_spec.offset > 0 {
                let s = &mut *w.fs.add(f);
                s.hist = alloc(
                    (fn_spec.offset as usize) * size_of::<CSiftWinVal>(),
                    16,
                    true,
                )?
                .cast();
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
        w.ring = alloc((w.cap as usize) * w.row_size, 16, true)?.cast();
        if sp.mode != SWIN_MODE_WINDOW {
            w.distinct_row = alloc(w.row_size, 16, true)?.cast();
        }
        Ok(w_ptr)
    }
}
pub unsafe fn sift_window_free(w_ptr: *mut CSiftWindowExec) {
    unsafe {
        let w = &mut *w_ptr;
        for f in 0..(w.spec.n_funcs as usize) {
            let s = &*w.fs.add(f);
            if !s.hist.is_null() {
                sift_host_free(s.hist);
            }
            if !s.hist_null.is_null() {
                sift_host_free(s.hist_null);
            }
            if !s.roll.rb_val.is_null() {
                sift_host_free(s.roll.rb_val);
            }
            if !s.roll.rb_null.is_null() {
                sift_host_free(s.roll.rb_null);
            }
            if !s.roll.dq_idx.is_null() {
                sift_host_free(s.roll.dq_idx);
            }
        }
        if !w.fb.is_null() {
            sift_win_frame_free(w.fb.cast());
        }
        if !w.spill.is_null() {
            sift_host_buffile_close(w.spill);
        }
        for p in [
            w.frame_row.cast::<u8>(),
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
            sift_pg_base::guard::free_opt(p);
        }
        sift_host_free(w.fs);
        sift_host_free(w.batch.part);
        sift_host_free(w.batch.ord);
        sift_host_free(w.batch.arg);
        sift_host_free(w.batch.arg2);
        sift_host_free(w.col);
        sift_host_free(w.colv);
        sift_host_free(w.sel);
        sift_host_free(w_ptr);
    }
}
pub unsafe fn sift_window_stats(w: *const CSiftWindowExec) -> *const CSiftWinStats {
    unsafe { &(*w).st }
}
pub unsafe fn sift_rs_window_step(w: &mut CSiftWindowExec) -> Result<bool, SiftError> {
    unsafe {
        w.yield_at = w.st.rows_out + 1;
        while wants_row(w) {
            if w.frame_draining {
                drain(w, true)?;
                if !sift_win_frame_draining(w.fb.cast()) {
                    sift_win_frame_reset(w.fb.cast());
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
                let no = w.spec.n_ord as usize;
                let pstart = if i == 0 {
                    if !w.has_cur {
                        true
                    } else {
                        key_differs(w, 0, nk, 0, w.cur_part, w.cur_pnull)
                    }
                } else {
                    bit_at(w.pchg.as_ptr(), i)
                };
                let ostart = if i == 0 {
                    key_differs(w, nk, no, 0, w.cur_ord, w.cur_onull)
                } else {
                    bit_at(w.ochg.as_ptr(), i)
                };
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
                    sift_r3_win_call_next(next_fn, w.src, &mut w.batch)?
                } else {
                    false
                };
                w.eof = !got;
                prepare_batch(w);
            }
        }
        if !w.fb.is_null() {
            sift_win_frame_dict_stats(w.fb.cast(), &mut w.st.dict_hits, &mut w.st.dict_entries);
        }
        Ok(w.st.rows_out == w.yield_at)
    }
}
