use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::entry::sift_window_create;
use crate::abi::handles::sift_win_carry_put;
use crate::abi::pg_leaves::{
    PG_MAX_ALLOC_SIZE, c_try, check_interrupts, float_overflow_error, invariant_check, mcxt_alloc, mcxt_alloc_aligned,
    mcxt_alloc_zeroed, mcxt_alloc0, pwt_pg_entry, sift_rs_own,
};
use crate::abi::vec::{SVEC_F64, SVEC_I64};
use crate::group::cmp::CSiftArena;
use crate::host::{
    sift_mem_allocset_create, sift_par_arenas_create, sift_par_pool_threads, sift_rs_par_win_budget,
    sift_rs_par_win_cell_of, sift_rs_par_win_col_type, sift_rs_par_win_elem_size, sift_rs_par_win_seal_col,
    sift_rs_par_win_vec_cell,
};
use crate::par::group::SIFT_ARENA_ALIGN;
use crate::par::rows::par_run_ring;
use crate::par::tseries::CSiftErr;
use crate::par::win_slots::{RsParWinRing, WinRow, new_ring, sift_rs_par_win_ring_drop};
use crate::par::winpart::{CSiftParWinItem, CSiftParWinKey, CSiftParWinSpec, sift_par_win_func_ok, sift_par_win_run};
use crate::pg::externs::{MemoryContextReset, pfree, sift_rs_owned_drop, work_mem};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::win::frame::sift_win_needs_frame_buf;
use crate::win::partsort::{
    CSiftAggBatch, CSiftAggSource, CSiftWinPsKey, CSiftWinPsSpec, CSiftWinSpillOut, sift_win_ps_elem_size,
};
use crate::win::spill_run::{
    CSiftWinSpill, sift_win_spill_begin, sift_win_spill_end, sift_win_spill_put, sift_win_spill_read,
    sift_win_spill_sort,
};
use crate::win::stream_abi::{
    CSiftWinBatch, CSiftWinStats, CSiftWinVal, CSiftWindowSpec, SIFT_WIN_NO_LIMIT, SWIN_MODE_WINDOW,
};
use crate::win::stream_step::sift_window_free;
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_exec::par::win_slots::par_win_wanted;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::runtime::par_run::{CParArenas, CParOps};
use sift_vec::{VEC_LEN, VEC_WORDS};
pub type SiftAggParWinEmitFn = unsafe extern "C" fn(*mut c_void, u64, *const CSiftWinVal, *const bool);
/* ---- 1. SiftParWinSpill ---- */
#[repr(C)]
#[derive(Debug)]
pub struct CSiftParWinSpill {
    cx: *mut HostMemCtx,
    bcx: *mut HostMemCtx,
    sp: *mut CSiftWinSpill,
    engine: *mut c_void,
    win: CSiftWindowSpec,
    ncols: c_int,
    arg_col: *mut c_int,
    ord_col: *mut c_int,
    vtype: [u32; SIFT_AGG_MAX_COLS],
    out: CSiftWinSpillOut,
    state: [*mut u8; SIFT_AGG_MAX_COLS],
    peer: *mut [i64; VEC_LEN],
    buf: [*mut u8; SIFT_AGG_MAX_COLS],
    valid: [[u64; VEC_WORDS]; SIFT_AGG_MAX_COLS],
    nan: [[u64; VEC_WORDS]; SIFT_AGG_MAX_COLS],
    zero: [i64; VEC_LEN],
    tag: [u64; VEC_LEN],
    part: CSiftVec,
    ord: *mut CSiftVec,
    vec: [CSiftVec; SIFT_AGG_MAX_COLS],
}
fn spill_col(
    s: &mut CSiftParWinSpill,
    cols: &mut [i32; SIFT_AGG_MAX_COLS],
    slot: i32,
    t: u32,
) -> Result<i32, SiftError> {
    {
        if cols[slot as usize] < 0 {
            invariant_check((s.ncols as usize) < SIFT_AGG_MAX_COLS, "window: too many columns to spill")?;
            cols[slot as usize] = s.ncols;
            s.vtype[s.ncols as usize] = t;
            s.ncols += 1;
        }
        Ok(cols[slot as usize])
    }
}
pub fn sift_par_win_spill_open(
    cx: &HostMemCtx,
    ws: &CSiftParWinSpec,
    ord_slot: &[c_int],
    arg_slot: &[c_int],
    max_bytes: u64,
) -> *mut CSiftParWinSpill {
    let cx: *mut HostMemCtx = ptr::from_ref(cx).cast_mut();
    unsafe {
        pwt_pg_entry(|| {
            let s = &mut *mcxt_alloc_aligned(
                &*cx.cast(),
                size_of::<CSiftParWinSpill>(),
                align_of::<CSiftParWinSpill>(),
                true,
            )?
            .cast::<CSiftParWinSpill>();
            let scx = c_try(|| sift_mem_allocset_create(cx, c"sift agg window spill".as_ptr()))?;
            let bcx = c_try(|| sift_mem_allocset_create(scx.cast(), c"sift agg window spill batch".as_ptr()))?;
            s.cx = scx.cast();
            s.bcx = bcx.cast();
            let (n_ord, nfuncs) = (ws.n_ord, ws.nfuncs);
            let (n_ord_u, nfuncs_u) = (n_ord.max(0) as usize, nfuncs.max(0) as usize);
            s.win = CSiftWindowSpec {
                mode: SWIN_MODE_WINDOW,
                n_part: 1,
                n_ord,
                n_funcs: nfuncs,
                funcs: ws.func.cast_mut(),
                topk: sift_pg_base::zero::FromZeros::new_zeroed(),
                has_frame: false,
                _pad: [0; 7],
                frame: sift_pg_base::zero::FromZeros::new_zeroed(),
                offset: 0,
                limit: SIFT_WIN_NO_LIMIT,
            };
            s.arg_col = mcxt_alloc(&*scx.cast(), (nfuncs.max(1) as usize) * size_of::<c_int>())?.cast();
            s.ord_col = mcxt_alloc(&*scx.cast(), (n_ord.max(1) as usize) * size_of::<c_int>())?.cast();
            s.ord = mcxt_alloc(&*scx.cast(), (n_ord.max(1) as usize) * size_of::<CSiftVec>())?.cast();
            s.peer = mcxt_alloc(&*scx.cast(), (n_ord.max(1) as usize) * size_of::<[i64; VEC_LEN]>())?.cast();
            let mut ps: CSiftWinPsSpec = sift_pg_base::zero::FromZeros::new_zeroed();
            ps.n_ord = n_ord;
            ps.max_bytes = max_bytes;
            let ps_ord =
                mcxt_alloc(&*scx.cast(), (n_ord.max(1) as usize) * size_of::<CSiftWinPsKey>())?.cast::<CSiftWinPsKey>();
            let mut cols = [-1i32; SIFT_AGG_MAX_COLS];
            let arg_cols = opt_slice_mut(s.arg_col, nfuncs_u);
            let ws_funcs = opt_slice(ws.func, nfuncs_u);
            for f in 0..nfuncs_u {
                let aslot = arg_slot[f];
                arg_cols[f] = if aslot < 0 {
                    -1
                } else {
                    let ct = sift_rs_par_win_col_type(ws_funcs[f].arg_type);
                    spill_col(s, &mut cols, aslot, ct)?
                };
            }
            let ws_ords = opt_slice(ws.ord, n_ord_u);
            let ord_cols = opt_slice_mut(s.ord_col, n_ord_u);
            let ps_ords = opt_slice_mut(ps_ord, n_ord_u);
            for k in 0..n_ord_u {
                let ord_k = &ws_ords[k];
                let col = spill_col(s, &mut cols, ord_slot[k], if ord_k.f64_key { SVEC_F64 } else { SVEC_I64 })?;
                ord_cols[k] = col;
                ps_ords[k] = CSiftWinPsKey {
                    slot: col,
                    desc: ord_k.desc,
                    nulls_first: ord_k.nulls_first,
                    _pad: [0; 2],
                    typid: 0,
                    collid: 0,
                };
            }
            ps.ord = ps_ord;
            ps.ncols = s.ncols;
            ps.r#type = s.vtype;
            for c in 0..(s.ncols as usize) {
                let esz = sift_win_ps_elem_size(s.vtype[c]);
                s.buf[c] =
                    mcxt_alloc_aligned(&*scx.cast(), esz * VEC_LEN + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?.cast();
                s.state[c] = mcxt_alloc0(&*scx.cast(), VEC_LEN)?.cast();
            }
            s.out = CSiftWinSpillOut {
                cx: bcx.cast(),
                col: s.buf,
                state: s.state,
                tag: s.tag.as_mut_ptr(),
                peer: mcxt_alloc(&*scx.cast(), (n_ord.max(1) as usize) * size_of::<*mut i64>())?.cast(),
            };
            let out_peers = opt_slice_mut(s.out.peer, n_ord_u);
            let peers = opt_slice_mut(s.peer, n_ord_u);
            for k in 0..n_ord_u {
                out_peers[k] = peers[k].as_mut_ptr();
            }
            s.sp = sift_win_spill_begin(McxtRef::from_raw(scx.cast()), &ps, max_bytes)?.into_raw();
            Ok(ptr::from_mut(s))
        })
    }
}
fn spill_put(s: &CSiftParWinSpill, tag: u64, row: WinRow<'_>) -> Result<(), SiftError> {
    unsafe {
        let WinRow { ord, ord_null, arg, arg_null } = row;
        let mut state = [0u8; SIFT_AGG_MAX_COLS];
        let mut cell = [0i64; SIFT_AGG_MAX_COLS];
        let mut cp = [&[][..]; SIFT_AGG_MAX_COLS];
        let n_ord = s.win.n_ord.max(0) as usize;
        let ord_col = opt_slice(s.ord_col, n_ord);
        for k in 0..n_ord {
            let c = ord_col[k] as usize;
            state[c] = sift_rs_par_win_cell_of(s.vtype[c], ord[k], ord_null[k] != 0, &mut cell[c]);
        }
        let n_funcs = s.win.n_funcs.max(0) as usize;
        let arg_col = opt_slice(s.arg_col, n_funcs);
        for f in 0..n_funcs {
            let c = arg_col[f];
            if c >= 0 {
                let cu = c as usize;
                state[cu] = sift_rs_par_win_cell_of(s.vtype[cu], arg[f], arg_null[f] != 0, &mut cell[cu]);
            }
        }
        let nc = s.ncols as usize;
        for c in 0..nc {
            let bytes = opt_slice(ptr::from_ref(&cell[c]).cast(), size_of::<i64>());
            cp[c] = &bytes[..sift_win_ps_elem_size(s.vtype[c])];
        }
        sift_win_spill_put(&mut *s.sp, tag, &state[..nc], &cp[..nc])
    }
}
unsafe extern "C" fn spill_next_cb(p: *mut c_void, out: *mut CSiftWinBatch) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let s = &mut *p.cast::<CSiftParWinSpill>();
            let out = &mut *out;
            check_interrupts()?;
            c_try(|| MemoryContextReset(s.bcx))?;
            let m = c_try(|| sift_win_spill_read(&mut *s.sp, VEC_LEN as u16, &s.out))?;
            if m == 0 {
                return Ok(false);
            }
            out.n = m;
            out.tag = s.tag.as_ptr();
            s.part = CSiftVec::from_parts(CSiftVecParts {
                data: s.zero.as_mut_ptr().cast(),
                len: m,
                all_valid: true,
                dense: true,
                r#type: SVEC_I64,
                ..Default::default()
            })?;
            *out.part = &raw const s.part;
            let n_ord = s.win.n_ord.max(0) as usize;
            let s_ord = opt_slice_mut(s.ord, n_ord);
            let s_peer = opt_slice_mut(s.peer, n_ord);
            let out_ord = opt_slice_mut(out.ord, n_ord);
            for k in 0..n_ord {
                s_ord[k] = CSiftVec::from_parts(CSiftVecParts {
                    data: s_peer[k].as_mut_ptr().cast(),
                    len: m,
                    all_valid: true,
                    dense: true,
                    r#type: SVEC_I64,
                    ..Default::default()
                })?;
                out_ord[k] = &raw const s_ord[k];
            }
            let n_funcs = s.win.n_funcs.max(0) as usize;
            let arg_col = opt_slice(s.arg_col, n_funcs);
            let out_arg = opt_slice_mut(out.arg, n_funcs);
            for f in 0..n_funcs {
                let c = arg_col[f];
                if c >= 0 {
                    let cu = c as usize;
                    let hn =
                        sift_rs_par_win_seal_col(opt_slice(s.state[cu], m as usize), &mut s.valid[cu], &mut s.nan[cu]);
                    s.vec[cu] = CSiftVec::from_parts(CSiftVecParts {
                        data: s.buf[cu].cast(),
                        valid: s.valid[cu].as_mut_ptr(),
                        nan: if hn { s.nan[cu].as_mut_ptr() } else { ptr::null_mut() },
                        len: m,
                        dense: true,
                        r#type: s.vtype[cu],
                        ..Default::default()
                    })?;
                    out_arg[f] = &raw const s.vec[cu];
                }
            }
            Ok(true)
        })
    }
}
pub fn sift_par_win_spill_start<T>(
    s: &mut CSiftParWinSpill,
    max_bytes: u64,
    emit: unsafe extern "C" fn(*mut c_void, *const u8),
    arg: &mut T,
) {
    let s_p = ptr::from_mut(s);
    let arg_p = ptr::from_mut(arg).cast();
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| sift_win_spill_sort(&mut *(*s_p).sp))?;
            let engine = c_try(|| {
                sift_window_create(
                    (*s_p).cx,
                    &raw const (*s_p).win,
                    max_bytes,
                    Some(spill_next_cb),
                    None,
                    s_p.cast(),
                    Some(emit),
                    arg_p,
                )
            })?
            .cast();
            (*s_p).engine = engine;
            Ok(())
        });
    }
}
pub fn sift_par_win_spill_step(s: &mut CSiftParWinSpill) -> bool {
    unsafe { pwt_pg_entry(|| crate::win::stream_step::sift_rs_window_step(&mut *s.engine.cast())) }
}
pub fn sift_par_win_spill_close(s: &mut CSiftParWinSpill) {
    let s_p = ptr::from_mut(s);
    unsafe {
        pwt_pg_entry(|| {
            let (engine, sp, cx) = (s.engine, s.sp, s.cx);
            if let Some(engine) = sift_pg_base::pg::PgBox::from_raw(engine.cast()) {
                sift_window_free(engine);
            }
            c_try(|| {
                sift_win_spill_end(sift_pg_base::pg::PgBox::from_raw(sp));
                MemoryContextDelete(cx);
                pfree(s_p.cast());
            })
        });
    }
}
/* ---- 2. SiftAggParWinRun ---- */
#[repr(C)]
struct WinSlot {
    spill: *mut CSiftParWinSpill,
    item: CSiftParWinItem,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParWinRun {
    cx: *mut HostMemCtx,
    ws: CSiftParWinSpec,
    src: *mut CSiftAggSource,
    carry: *mut c_void,
    emit: SiftAggParWinEmitFn,
    emit_arg: *mut c_void,
    n_part: c_int,
    part_slot: *mut c_int,
    ord_slot: *mut c_int,
    arg_slot: *mut c_int,
    nthreads: c_int,
    ring: *mut RsParWinRing,
    ring_own: *mut c_void,
    slot: *mut WinSlot,
    nslots: u32,
    ready: u32,
    out_slot: u32,
    out_row: u32,
    cpos: u32,
    target: u32,
    arenas: *mut CParArenas,
    spill_started: bool,
    cur_live: bool,
    src_done: bool,
    has_spill: bool,
    cur: CSiftAggBatch,
    tmp_part: *mut i64,
    tmp_ord: *mut i64,
    tmp_arg: *mut i64,
    tmp_part_null: *mut u8,
    tmp_ord_null: *mut u8,
    tmp_arg_null: *mut u8,
    serial_row_bytes: u64,
    max_part_bytes: u64,
    row_bytes: u64,
    budget: u64,
    inflight_bytes: u64,
    stats: CSiftWinStats,
}
pub fn sift_agg_par_win_wanted(spec: &CSiftAggWindowSpec, inp: &CSiftAggInput) -> bool {
    unsafe {
        let win = &spec.win;
        if !spec.winx.is_null()
            || !spec.partsort
            || win.funcs.is_null()
            || (win.n_part as usize) > SIFT_AGG_MAX_COLS
            || (win.n_ord as usize) > SIFT_AGG_MAX_COLS
            || (win.n_funcs as usize) > SIFT_AGG_MAX_COLS
        {
            return false;
        }
        let mut pt = [0u32; SIFT_AGG_MAX_COLS];
        let mut ot = [0u32; SIFT_AGG_MAX_COLS];
        let mut fok = [false; SIFT_AGG_MAX_COLS];
        let mut frf = [false; SIFT_AGG_MAX_COLS];
        let (np, no, nf) = (win.n_part.max(0) as usize, win.n_ord.max(0) as usize, win.n_funcs.max(0) as usize);
        for (k, &sl) in opt_slice(spec.part_slot, np).iter().enumerate() {
            pt[k] = inp.col[sl as usize].r#type;
        }
        for (k, &sl) in opt_slice(spec.ord_slot, no).iter().enumerate() {
            ot[k] = inp.col[sl as usize].r#type;
        }
        for (f, fn_s) in win.funcs().iter().enumerate() {
            fok[f] = sift_par_win_func_ok(fn_s);
            frf[f] = fn_s.range_frame;
        }
        par_win_wanted(
            !spec.winx.is_null(),
            spec.partsort,
            win.mode,
            win.topk.active,
            sift_win_needs_frame_buf(win),
            sift_par_pool_threads(),
            &pt[..np],
            &ot[..no],
            &fok[..nf],
            &frf[..nf],
        )
    }
}
#[inline]
fn batch_act(mask: &[u64], r: u32) -> bool {
    mask.is_empty() || ((mask[(r >> 6) as usize] >> (r & 63)) & 1) != 0
}
#[inline]
fn read_part_key(w: &CSiftAggParWinRun, r: u32) -> (&[i64], &[u8]) {
    unsafe {
        let np = w.n_part.max(0) as usize;
        let part_slots = opt_slice(w.part_slot, np);
        let ncols = part_slots.iter().copied().max().map_or(0, |m| (m + 1).max(0) as usize);
        let cols = opt_slice(w.cur.col, ncols);
        let tmp_part = opt_slice_mut(w.tmp_part, np);
        let tmp_null = opt_slice_mut(w.tmp_part_null, np);
        for k in 0..np {
            tmp_part[k] = sift_rs_par_win_vec_cell(&cols[part_slots[k] as usize], r, &mut tmp_null[k]);
        }
        (tmp_part, tmp_null)
    }
}
#[inline]
fn read_row_vals(w: &CSiftAggParWinRun, r: u32) -> WinRow<'_> {
    unsafe {
        let (no, nf) = (w.ws.n_ord.max(0) as usize, w.ws.nfuncs.max(0) as usize);
        let (ord_slots, arg_slots) = (opt_slice(w.ord_slot, no), opt_slice(w.arg_slot, nf));
        let ncols = ord_slots.iter().chain(arg_slots).copied().max().map_or(0, |m| (m + 1).max(0) as usize);
        let cols = opt_slice(w.cur.col, ncols);
        let (tmp_ord, tmp_ord_null) = (opt_slice_mut(w.tmp_ord, no), opt_slice_mut(w.tmp_ord_null, no));
        for k in 0..no {
            tmp_ord[k] = sift_rs_par_win_vec_cell(&cols[ord_slots[k] as usize], r, &mut tmp_ord_null[k]);
        }
        let (tmp_arg, tmp_arg_null) = (opt_slice_mut(w.tmp_arg, nf), opt_slice_mut(w.tmp_arg_null, nf));
        for f in 0..nf {
            let sl = arg_slots[f];
            if sl >= 0 {
                tmp_arg[f] = sift_rs_par_win_vec_cell(&cols[sl as usize], r, &mut tmp_arg_null[f]);
            }
        }
        WinRow { ord: tmp_ord, ord_null: tmp_ord_null, arg: tmp_arg, arg_null: tmp_arg_null }
    }
}
fn next_batch(w: &mut CSiftAggParWinRun) -> Result<bool, SiftError> {
    unsafe {
        if w.src_done {
            return Ok(false);
        }
        check_interrupts()?;
        let src = w.src;
        let next_fn = sift_pg_base::guard::require_cb((*src).next, "next")?;
        if !c_try(|| next_fn(src, &raw mut w.cur))? {
            w.src_done = true;
            return Ok(false);
        }
        invariant_check(!w.cur.tag.is_null(), "the rows of a window have no tag")?;
        if !w.carry.is_null() {
            let bp: *const u8 = (&raw const w.cur).cast();
            c_try(|| sift_win_carry_put(w.carry.cast(), bp.cast()))?;
        }
        w.cur_live = true;
        w.cpos = 0;
        Ok(true)
    }
}
unsafe extern "C" fn win_feed_cb(ctx: *mut c_void, item: u32) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let w = ctx.cast::<CSiftAggParWinRun>();
            if item == (*w).nslots || (*w).has_spill || (item > 0 && (*w).inflight_bytes >= (*w).budget) {
                return Ok(false);
            }
            let s = &raw mut opt_slice_mut((*w).slot, (*w).nslots as usize)[item as usize];
            let seal = move || {
                let sealed = (*(*w).ring).seal(item);
                (*w).inflight_bytes += u64::from(sealed.n) * (*w).row_bytes;
                (*s).item = sealed;
            };
            (*(*w).ring).clear(item);
            loop {
                if !(*w).cur_live && !next_batch(&mut *w)? {
                    break;
                }
                let mask = opt_slice((*w).cur.mask, usize::from((*w).cur.n).div_ceil(64));
                while (*w).cpos < u32::from((*w).cur.n) {
                    let r = (*w).cpos;
                    if !batch_act(mask, r) {
                        (*w).cpos += 1;
                        continue;
                    }
                    let key = read_part_key(&*w, r);
                    let st = (*(*w).ring).starts_part(key);
                    if st && (*(*w).ring).len(item) >= (*w).target {
                        seal();
                        return Ok(true);
                    }
                    if st {
                        (*(*w).ring).start_part(item, key);
                    }
                    (*w).stats.rows_in += 1;
                    let row = read_row_vals(&*w, r);
                    let step_b = (*w).row_bytes.max((*w).serial_row_bytes);
                    let tag = opt_slice((*w).cur.tag, usize::from((*w).cur.n))[r as usize];
                    if (*(*w).ring).push(item, tag, row, step_b, (*w).max_part_bytes) {
                        let sp = c_try(|| {
                            sift_par_win_spill_open(
                                &*(*w).cx,
                                &(*w).ws,
                                opt_slice((*w).ord_slot, (*w).ws.n_ord.max(0) as usize),
                                opt_slice((*w).arg_slot, (*w).ws.nfuncs.max(0) as usize),
                                (*w).max_part_bytes,
                            )
                        })?;
                        (*s).spill = sp;
                        (*w).has_spill = true;
                        (*(*w).ring).spill_trailing(item, |tag, row| spill_put(&*sp, tag, row))?;
                        (*w).cpos += 1;
                        seal();
                        return Ok(true);
                    }
                    (*w).cpos += 1;
                }
                (*w).cur_live = false;
            }
            if (*(*w).ring).len(item) == 0 && (*s).spill.is_null() {
                return Ok(false);
            }
            seal();
            Ok(true)
        })
    }
}
unsafe extern "C" fn win_p1_cb(
    ctx: *mut c_void,
    _worker: c_int,
    lo: u32,
    _hi: u32,
    _sc: *mut CSiftArena,
    done: *mut u32,
    err: *mut CSiftErr,
) -> bool {
    unsafe {
        let w = ctx.cast::<CSiftAggParWinRun>();
        let s = &opt_slice((*w).slot, (*w).nslots as usize)[(lo % (*w).nslots) as usize];
        if s.item.n > 0 && !sift_par_win_run(&raw const (*w).ws, &raw const s.item, err.cast()) {
            return false;
        }
        *done = 1;
        true
    }
}
unsafe extern "C" fn win_rel_cb(ctx: *mut c_void, item: u32) {
    unsafe { (*ctx.cast::<CSiftAggParWinRun>()).ready = item + 1 };
}
extern "C" fn win_fb_cb(_ctx: *mut c_void, _item: u32) {
    unsafe { float_overflow_error() };
}
unsafe extern "C" fn spill_emit_cb(arg: *mut c_void, row: *const u8) {
    unsafe {
        let w = arg.cast::<CSiftAggParWinRun>();
        let nf = (*w).ws.nfuncs as usize;
        let bytes = opt_slice(row, 16 + nf * (size_of::<CSiftWinVal>() + 1));
        let tag = u64::from_ne_bytes(bytes[..8].try_into().unwrap_or([0; 8]));
        let res = bytes[16..].as_ptr().cast::<CSiftWinVal>();
        let flags = bytes[16 + nf * size_of::<CSiftWinVal>()..].as_ptr().cast::<bool>();
        ((*w).emit)((*w).emit_arg, tag, res, flags);
    }
}
static WIN_OPS: CParOps = CParOps {
    feed_slot: Some(win_feed_cb),
    release_slot: Some(win_rel_cb),
    may_feed: None,
    release_emits: false,
    fallback_item: Some(win_fb_cb),
    phase1: Some(win_p1_cb),
    prepare: None,
    seal: None,
    phase2: None,
    finish: None,
    overflow_drain: None,
};
pub fn sift_agg_par_win_open<T>(
    cx: &mut HostMemCtx,
    spec: &CSiftAggWindowSpec,
    inp: &CSiftAggInput,
    src: &mut CSiftAggSource,
    carry: Option<&mut crate::abi::handles::CSiftWinCarry>,
    emit: SiftAggParWinEmitFn,
    arg: &mut T,
) -> *mut CSiftAggParWinRun {
    let cx = ptr::from_mut(cx);
    let src = ptr::from_mut(src);
    let carry = carry.map_or(ptr::null_mut(), |c| ptr::from_mut(c).cast());
    let arg = ptr::from_mut(arg).cast();
    unsafe {
        pwt_pg_entry(|| {
            let nt = sift_par_pool_threads();
            let win = &spec.win;
            let pcx = c_try(|| sift_mem_allocset_create(cx, c"sift agg window threads".as_ptr()))?;
            let w = &mut *mcxt_alloc_zeroed::<CSiftAggParWinRun>(&*pcx.cast())?;
            w.cx = pcx.cast();
            w.src = src;
            w.carry = carry;
            w.emit = emit;
            w.emit_arg = arg;
            w.nthreads = nt;
            w.nslots = (2 * nt) as u32;
            w.slot = mcxt_alloc0(&*pcx.cast(), size_of::<WinSlot>() * (w.nslots as usize))?.cast();
            w.arenas = c_try(|| {
                sift_par_arenas_create(pcx.cast(), nt as u32, SIFT_ARENA_ALIGN, SIFT_ARENA_ALIGN, SIFT_ARENA_ALIGN)
            })?;
            let ord_arr = mcxt_alloc(&*pcx.cast(), (win.n_ord.max(1) as usize) * size_of::<CSiftParWinKey>())?
                .cast::<CSiftParWinKey>();
            w.ws = CSiftParWinSpec { n_ord: win.n_ord, ord: ord_arr, nfuncs: win.n_funcs, func: win.funcs };
            w.n_part = win.n_part;
            w.part_slot = spec.part_slot;
            w.ord_slot = spec.ord_slot;
            w.arg_slot = spec.arg_slot;
            let alloc0 = |n: usize| mcxt_alloc0(&*pcx.cast(), n);
            w.tmp_part = alloc0((win.n_part.max(1) as usize) * size_of::<i64>())?.cast();
            w.tmp_part_null = alloc0(win.n_part.max(1) as usize)?.cast();
            w.tmp_ord = alloc0((win.n_ord.max(1) as usize) * size_of::<i64>())?.cast();
            w.tmp_ord_null = alloc0(win.n_ord.max(1) as usize)?.cast();
            w.tmp_arg = alloc0((win.n_funcs.max(1) as usize) * size_of::<i64>())?.cast();
            w.tmp_arg_null = alloc0(win.n_funcs.max(1) as usize)?.cast();
            let no = win.n_ord.max(0) as usize;
            for ((out, ps_ord), &oslot) in
                opt_slice_mut(ord_arr, no).iter_mut().zip(opt_slice(spec.ps.ord, no)).zip(opt_slice(spec.ord_slot, no))
            {
                *out = CSiftParWinKey {
                    desc: ps_ord.desc,
                    nulls_first: ps_ord.nulls_first,
                    f64_key: inp.col[oslot as usize].r#type == SVEC_F64,
                };
            }
            let mut has_arg = [false; SIFT_AGG_MAX_COLS];
            let mut nargs = 0i32;
            for (f, &sl) in opt_slice(spec.arg_slot, win.n_funcs.max(0) as usize).iter().enumerate() {
                has_arg[f] = sl >= 0;
                nargs += i32::from(has_arg[f]);
            }
            w.ring = Box::into_raw(new_ring(
                w.nslots,
                win.n_part,
                win.n_ord,
                has_arg[..win.n_funcs.max(0) as usize].to_vec(),
            ));
            let ring_p = w.ring;
            w.ring_own = c_try(|| sift_rs_own(pcx.cast(), ring_p.cast(), sift_rs_par_win_ring_drop))?;
            let mut scol = 0u64;
            for c in 0..(inp.ncols as usize) {
                scol += (sift_rs_par_win_elem_size(inp.col[c].r#type) as u64) + 1;
            }
            (w.serial_row_bytes, w.max_part_bytes, w.row_bytes, w.budget, w.target) = sift_rs_par_win_budget(
                work_mem as u64,
                PG_MAX_ALLOC_SIZE as u64,
                w.nslots,
                win.n_ord,
                win.n_funcs,
                nargs,
                size_of::<CSiftWinVal>(),
                scol,
            );
            Ok(ptr::from_mut(w))
        })
    }
}
pub fn sift_agg_par_win_step(w: &mut CSiftAggParWinRun) -> bool {
    let w = ptr::from_mut(w);
    unsafe {
        pwt_pg_entry(|| {
            loop {
                if (*w).out_slot >= (*w).ready {
                    if (*w).src_done {
                        return Ok(false);
                    }
                    (*w).ready = 0;
                    (*w).out_slot = 0;
                    (*w).inflight_bytes = 0;
                    (*w).has_spill = false;
                    let (nt, nslots, ar) = ((*w).nthreads as u32, (*w).nslots, (*w).arenas);
                    let _ = par_run_ring(nt, nslots, &WIN_OPS, &mut *w, &mut *ar, None)?;
                    if (*w).ready == 0 {
                        return Ok(false);
                    }
                }
                let s = &mut opt_slice_mut((*w).slot, (*w).nslots as usize)[(*w).out_slot as usize];
                if (*w).out_row < s.item.n {
                    let o = (*w).out_row as usize;
                    (*w).out_row += 1;
                    let (nf, emit, earg, n) = ((*w).ws.nfuncs as usize, (*w).emit, (*w).emit_arg, s.item.n as usize);
                    let tag = opt_slice(s.item.otag, n)[o];
                    let res = opt_slice(s.item.res, n * nf)[o * nf..].as_ptr();
                    let nulls = opt_slice(s.item.res_nulls, n * nf)[o * nf..].as_ptr();
                    c_try(|| emit(earg, tag, res, nulls))?;
                    (*w).stats.rows_out += 1;
                    return Ok(true);
                }
                if !s.spill.is_null() {
                    if !(*w).spill_started {
                        'spill_feed: while (*w).cur_live || next_batch(&mut *w)? {
                            let mask = opt_slice((*w).cur.mask, usize::from((*w).cur.n).div_ceil(64));
                            while (*w).cpos < u32::from((*w).cur.n) {
                                let r = (*w).cpos;
                                if !batch_act(mask, r) {
                                    (*w).cpos += 1;
                                    continue;
                                }
                                let key = read_part_key(&*w, r);
                                if (*(*w).ring).starts_part(key) {
                                    break 'spill_feed;
                                }
                                let row = read_row_vals(&*w, r);
                                let sp = s.spill;
                                let tag = opt_slice((*w).cur.tag, usize::from((*w).cur.n))[r as usize];
                                spill_put(&*sp, tag, row)?;
                                (*w).stats.rows_in += 1;
                                (*w).cpos += 1;
                            }
                            (*w).cur_live = false;
                        }
                        let (sp, max_b) = (s.spill, (*w).max_part_bytes);
                        c_try(|| sift_par_win_spill_start(&mut *sp, max_b, spill_emit_cb, &mut *w))?;
                        (*w).spill_started = true;
                    }
                    let sp = s.spill;
                    if c_try(|| sift_par_win_spill_step(&mut *sp))? {
                        (*w).stats.rows_out += 1;
                        return Ok(true);
                    }
                    c_try(|| sift_par_win_spill_close(&mut *sp))?;
                    (*s).spill = ptr::null_mut();
                    (*w).spill_started = false;
                }
                (*(*w).ring).shrink((*w).out_slot, (*w).target);
                (*w).out_slot += 1;
                (*w).out_row = 0;
            }
        })
    }
}
pub fn sift_agg_par_win_stats(w: &CSiftAggParWinRun) -> &CSiftWinStats {
    &w.stats
}
pub fn sift_agg_par_win_threads(w: &CSiftAggParWinRun) -> c_int {
    w.nthreads
}
pub fn sift_agg_par_win_close(w: &mut CSiftAggParWinRun) {
    unsafe {
        pwt_pg_entry(|| {
            for slot in opt_slice(w.slot, w.nslots as usize) {
                if !slot.spill.is_null() {
                    c_try(|| sift_par_win_spill_close(&mut *slot.spill))?;
                }
            }
            let (own, cx) = (w.ring_own, w.cx);
            c_try(|| {
                sift_rs_owned_drop(own.cast());
                MemoryContextDelete(cx);
            })
        });
    }
}
