use crate::abi::agg::{CSiftParArenas, CSiftWinFuncSpec, SIFT_AGG_MAX_COLS};
use crate::abi::entry::{sift_window_create, sift_window_step};
use crate::abi::handles::sift_win_carry_put;
use crate::abi::pg_leaves::{
    PG_MAX_ALLOC_SIZE, c_try, check_interrupts, float_overflow_error, invariant_check, mcxt_alloc,
    mcxt_alloc_aligned, mcxt_alloc_zeroed, mcxt_alloc0, pwt_pg_entry, sift_rs_own,
};
use crate::abi::vec::{SVEC_F64, SVEC_I64};
use crate::group::cmp::CSiftArena;
use crate::host::{
    sift_mem_allocset_create, sift_par_arenas_create, sift_par_pool_threads,
    sift_rs_par_win_budget, sift_rs_par_win_cell_of, sift_rs_par_win_col_type,
    sift_rs_par_win_elem_size, sift_rs_par_win_seal_col, sift_rs_par_win_vec_cell,
};
use crate::par::group::SIFT_ARENA_ALIGN;
use crate::par::rows::{CSiftParOps, par_run_ring};
use crate::par::tseries::CSiftErr;
use crate::par::win_slots::{
    sift_rs_par_win_push_row, sift_rs_par_win_ring_drop, sift_rs_par_win_ring_new,
    sift_rs_par_win_seal_slot, sift_rs_par_win_slot_clear, sift_rs_par_win_slot_n,
    sift_rs_par_win_slot_shrink, sift_rs_par_win_start_part, sift_rs_par_win_starts_part,
    sift_rs_par_win_wanted, spill_trailing,
};
use crate::par::winpart::{
    CSiftParWinItem, CSiftParWinKey, CSiftParWinSpec, sift_par_win_func_ok, sift_par_win_run,
};
use crate::pg::externs::{MemoryContextReset, pfree, sift_rs_owned_drop, work_mem};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::spill::rows_abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::win::frame::sift_win_needs_frame_buf;
use crate::win::partsort::{
    CSiftAggBatch, CSiftAggSource, CSiftWinPsKey, CSiftWinPsSpec, CSiftWinSpillOut,
    sift_win_ps_elem_size,
};
use crate::win::spill_run::{
    CSiftWinSpill, sift_win_spill_begin, sift_win_spill_end, sift_win_spill_put,
    sift_win_spill_read, sift_win_spill_sort,
};
use crate::win::stream_abi::{
    CSiftWinBatch, CSiftWinStats, CSiftWinVal, CSiftWindowSpec, SIFT_WIN_NO_LIMIT, SWIN_MODE_WINDOW,
};
use crate::win::stream_step::sift_window_free;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::{VEC_LEN, VEC_WORDS};
pub type SiftAggParWinEmitFn =
    unsafe extern "C" fn(*mut c_void, u64, *const CSiftWinVal, *const bool);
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
            invariant_check(
                (s.ncols as usize) < SIFT_AGG_MAX_COLS,
                "window: too many columns to spill",
            )?;
            cols[slot as usize] = s.ncols;
            s.vtype[s.ncols as usize] = t;
            s.ncols += 1;
        }
        Ok(cols[slot as usize])
    }
}
pub unsafe fn sift_par_win_spill_open(
    cx: *mut HostMemCtx,
    ws: *const CSiftParWinSpec,
    ord_slot: *const c_int,
    arg_slot: *const c_int,
    max_bytes: u64,
) -> *mut CSiftParWinSpill {
    unsafe {
        pwt_pg_entry(|| {
            let s = &mut *mcxt_alloc_aligned(
                cx,
                size_of::<CSiftParWinSpill>(),
                align_of::<CSiftParWinSpill>(),
                true,
            )?
            .cast::<CSiftParWinSpill>();
            let ws = &*ws;
            let scx = c_try(|| sift_mem_allocset_create(cx, c"sift agg window spill".as_ptr()))?;
            let bcx = c_try(|| {
                sift_mem_allocset_create(scx.cast(), c"sift agg window spill batch".as_ptr())
            })?;
            s.cx = scx.cast();
            s.bcx = bcx.cast();
            let (n_ord, nfuncs) = (ws.n_ord, ws.nfuncs);
            let (n_ord_u, nfuncs_u) = (n_ord.max(0) as usize, nfuncs.max(0) as usize);
            s.win = CSiftWindowSpec {
                mode: SWIN_MODE_WINDOW,
                n_part: 1,
                n_ord,
                n_funcs: nfuncs,
                funcs: ws.func as *mut _,
                topk: sift_pg_base::zero::FromZeros::new_zeroed(),
                has_frame: false,
                _pad: [0; 7],
                frame: sift_pg_base::zero::FromZeros::new_zeroed(),
                offset: 0,
                limit: SIFT_WIN_NO_LIMIT,
            };
            s.arg_col =
                mcxt_alloc(scx.cast(), (nfuncs.max(1) as usize) * size_of::<c_int>())?.cast();
            s.ord_col =
                mcxt_alloc(scx.cast(), (n_ord.max(1) as usize) * size_of::<c_int>())?.cast();
            s.ord = mcxt_alloc(scx.cast(), (n_ord.max(1) as usize) * size_of::<CSiftVec>())?.cast();
            s.peer = mcxt_alloc(
                scx.cast(),
                (n_ord.max(1) as usize) * size_of::<[i64; VEC_LEN]>(),
            )?
            .cast();
            let mut ps: CSiftWinPsSpec = sift_pg_base::zero::FromZeros::new_zeroed();
            ps.n_ord = n_ord;
            ps.max_bytes = max_bytes;
            let ps_ord = mcxt_alloc(
                scx.cast(),
                (n_ord.max(1) as usize) * size_of::<CSiftWinPsKey>(),
            )?
            .cast::<CSiftWinPsKey>();
            let mut cols = [-1i32; SIFT_AGG_MAX_COLS];
            let arg_slots = opt_slice(arg_slot, nfuncs_u);
            let arg_cols = opt_slice_mut(s.arg_col, nfuncs_u);
            let ws_funcs_ptr: *const CSiftWinFuncSpec = ws.func.cast();
            let ws_funcs = opt_slice(ws_funcs_ptr, nfuncs_u);
            for f in 0..nfuncs_u {
                let aslot = arg_slots[f];
                arg_cols[f] = if aslot < 0 {
                    -1
                } else {
                    let ct = sift_rs_par_win_col_type(ws_funcs[f].arg_type);
                    spill_col(s, &mut cols, aslot, ct)?
                };
            }
            let ws_ords = opt_slice(ws.ord, n_ord_u);
            let ord_slots = opt_slice(ord_slot, n_ord_u);
            let ord_cols = opt_slice_mut(s.ord_col, n_ord_u);
            let ps_ords = opt_slice_mut(ps_ord, n_ord_u);
            for k in 0..n_ord_u {
                let ord_k = &ws_ords[k];
                let col = spill_col(
                    s,
                    &mut cols,
                    ord_slots[k],
                    if ord_k.f64_key { SVEC_F64 } else { SVEC_I64 },
                )?;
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
                s.buf[c] = mcxt_alloc_aligned(
                    scx.cast(),
                    esz * VEC_LEN + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    false,
                )?
                .cast();
                s.state[c] = mcxt_alloc0(scx.cast(), VEC_LEN)?.cast();
            }
            s.out = CSiftWinSpillOut {
                cx: bcx.cast(),
                col: s.buf,
                state: s.state,
                tag: s.tag.as_mut_ptr(),
                peer: mcxt_alloc(scx.cast(), (n_ord.max(1) as usize) * size_of::<*mut i64>())?
                    .cast(),
            };
            let out_peers = opt_slice_mut(s.out.peer, n_ord_u);
            let peers = opt_slice_mut(s.peer, n_ord_u);
            for k in 0..n_ord_u {
                out_peers[k] = peers[k].as_mut_ptr();
            }
            s.sp = c_try(|| sift_win_spill_begin(scx.cast(), &raw const ps, max_bytes))?;
            Ok(ptr::from_mut(s))
        })
    }
}
pub unsafe fn sift_par_win_spill_put(
    s: *mut CSiftParWinSpill,
    tag: u64,
    ord: *const i64,
    ord_null: *const u8,
    arg: *const i64,
    arg_null: *const u8,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*s;
        let mut state = [0u8; SIFT_AGG_MAX_COLS];
        let mut cell = [0i64; SIFT_AGG_MAX_COLS];
        let mut cp = [ptr::null::<c_char>(); SIFT_AGG_MAX_COLS];
        let n_ord = s.win.n_ord.max(0) as usize;
        let ord_col = opt_slice(s.ord_col, n_ord);
        let ord = opt_slice(ord, n_ord);
        let ord_null = opt_slice(ord_null, n_ord);
        for k in 0..n_ord {
            let c = ord_col[k] as usize;
            state[c] =
                sift_rs_par_win_cell_of(s.vtype[c], ord[k], ord_null[k] != 0, &raw mut cell[c]);
        }
        let n_funcs = s.win.n_funcs.max(0) as usize;
        let arg_col = opt_slice(s.arg_col, n_funcs);
        let arg = opt_slice(arg, n_funcs);
        let arg_null = opt_slice(arg_null, n_funcs);
        for f in 0..n_funcs {
            let c = arg_col[f];
            if c >= 0 {
                let cu = c as usize;
                state[cu] = sift_rs_par_win_cell_of(
                    s.vtype[cu],
                    arg[f],
                    arg_null[f] != 0,
                    &raw mut cell[cu],
                );
            }
        }
        for c in 0..(s.ncols as usize) {
            cp[c] = (&raw const cell[c]).cast();
        }
        sift_win_spill_put(s.sp, tag, state.as_ptr(), cp.as_ptr())
    }
}
unsafe extern "C" fn spill_next_cb(p: *mut c_void, out: *mut CSiftWinBatch) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let s = &mut *p.cast::<CSiftParWinSpill>();
            let out = &mut *out;
            check_interrupts()?;
            c_try(|| MemoryContextReset(s.bcx))?;
            let m = c_try(|| sift_win_spill_read(s.sp, VEC_LEN as u16, &raw mut s.out))?;
            if m == 0 {
                return Ok(false);
            }
            out.n = m;
            out.tag = s.tag.as_ptr();
            s.part = CSiftVec {
                data: s.zero.as_mut_ptr().cast(),
                len: m,
                all_valid: true,
                dense: true,
                r#type: SVEC_I64,
                ..sift_pg_base::zero::FromZeros::new_zeroed()
            };
            *out.part = &raw const s.part;
            let n_ord = s.win.n_ord.max(0) as usize;
            let s_ord = opt_slice_mut(s.ord, n_ord);
            let s_peer = opt_slice_mut(s.peer, n_ord);
            let out_ord = opt_slice_mut(out.ord, n_ord);
            for k in 0..n_ord {
                s_ord[k] = CSiftVec {
                    data: s_peer[k].as_mut_ptr().cast(),
                    len: m,
                    all_valid: true,
                    dense: true,
                    r#type: SVEC_I64,
                    ..sift_pg_base::zero::FromZeros::new_zeroed()
                };
                out_ord[k] = &raw const s_ord[k];
            }
            let n_funcs = s.win.n_funcs.max(0) as usize;
            let arg_col = opt_slice(s.arg_col, n_funcs);
            let out_arg = opt_slice_mut(out.arg, n_funcs);
            for f in 0..n_funcs {
                let c = arg_col[f];
                if c >= 0 {
                    let cu = c as usize;
                    let hn = sift_rs_par_win_seal_col(
                        s.state[cu],
                        m,
                        s.valid[cu].as_mut_ptr(),
                        s.nan[cu].as_mut_ptr(),
                    );
                    s.vec[cu] = CSiftVec {
                        data: s.buf[cu].cast(),
                        valid: s.valid[cu].as_mut_ptr(),
                        nan: if hn {
                            s.nan[cu].as_mut_ptr()
                        } else {
                            ptr::null_mut()
                        },
                        len: m,
                        dense: true,
                        r#type: s.vtype[cu],
                        ..sift_pg_base::zero::FromZeros::new_zeroed()
                    };
                    out_arg[f] = &raw const s.vec[cu];
                }
            }
            Ok(true)
        })
    }
}
pub unsafe fn sift_par_win_spill_start(
    s: *mut CSiftParWinSpill,
    max_bytes: u64,
    emit: unsafe extern "C" fn(*mut c_void, *const u8),
    arg: *mut c_void,
) {
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| sift_win_spill_sort((*s).sp))?;
            let engine = c_try(|| {
                sift_window_create(
                    (*s).cx,
                    &raw const (*s).win,
                    max_bytes,
                    Some(spill_next_cb),
                    None,
                    s.cast(),
                    Some(emit),
                    arg,
                )
            })?
            .cast();
            (*s).engine = engine;
            Ok(())
        });
    }
}
pub unsafe fn sift_par_win_spill_step(s: *mut CSiftParWinSpill) -> bool {
    unsafe { pwt_pg_entry(|| c_try(|| sift_window_step((*s).engine.cast()))) }
}
pub unsafe fn sift_par_win_spill_close(s: *mut CSiftParWinSpill) {
    unsafe {
        pwt_pg_entry(|| {
            let (engine, sp, cx) = {
                let r = &*s;
                (r.engine, r.sp, r.cx)
            };
            if !engine.is_null() {
                sift_window_free(engine.cast());
            }
            c_try(|| {
                sift_win_spill_end(sp);
                MemoryContextDelete(cx);
                pfree(s.cast());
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
    ring: *mut c_void,
    ring_own: *mut c_void,
    slot: *mut WinSlot,
    nslots: u32,
    ready: u32,
    out_slot: u32,
    out_row: u32,
    cpos: u32,
    target: u32,
    arenas: *mut CSiftParArenas,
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
pub unsafe fn sift_agg_par_win_wanted(
    spec: *const CSiftAggWindowSpec,
    inp: *const CSiftAggInput,
) -> bool {
    unsafe {
        let (spec, inp) = (&*spec, &*inp);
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
        let (np, no, nf) = (
            win.n_part.max(0) as usize,
            win.n_ord.max(0) as usize,
            win.n_funcs.max(0) as usize,
        );
        for (k, &sl) in opt_slice(spec.part_slot, np).iter().enumerate() {
            pt[k] = inp.col[sl as usize].r#type;
        }
        for (k, &sl) in opt_slice(spec.ord_slot, no).iter().enumerate() {
            ot[k] = inp.col[sl as usize].r#type;
        }
        for (f, fn_s) in opt_slice(win.funcs, nf).iter().enumerate() {
            fok[f] = sift_par_win_func_ok(ptr::from_ref(fn_s).cast());
            frf[f] = fn_s.range_frame;
        }
        sift_rs_par_win_wanted(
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
fn batch_act(b: &CSiftAggBatch, r: u32) -> bool {
    if b.mask.is_null() {
        true
    } else {
        ((unsafe { *b.mask.add((r >> 6) as usize) } >> (r & 63)) & 1) != 0
    }
}
#[inline]
unsafe fn read_part_key(w: *mut CSiftAggParWinRun, r: u32) {
    unsafe {
        let np = (*w).n_part.max(0) as usize;
        let part_slots = opt_slice((*w).part_slot, np);
        let tmp_part = opt_slice_mut((*w).tmp_part, np);
        let tmp_null = opt_slice_mut((*w).tmp_part_null, np);
        for k in 0..np {
            let sl = part_slots[k] as usize;
            tmp_part[k] = sift_rs_par_win_vec_cell((*w).cur.col.add(sl), r, &raw mut tmp_null[k]);
        }
    }
}
#[inline]
unsafe fn read_row_vals(w: *mut CSiftAggParWinRun, r: u32) {
    unsafe {
        let no = (*w).ws.n_ord.max(0) as usize;
        let ord_slots = opt_slice((*w).ord_slot, no);
        let tmp_ord = opt_slice_mut((*w).tmp_ord, no);
        let tmp_ord_null = opt_slice_mut((*w).tmp_ord_null, no);
        for k in 0..no {
            let sl = ord_slots[k] as usize;
            tmp_ord[k] =
                sift_rs_par_win_vec_cell((*w).cur.col.add(sl), r, &raw mut tmp_ord_null[k]);
        }
        let nf = (*w).ws.nfuncs.max(0) as usize;
        let arg_slots = opt_slice((*w).arg_slot, nf);
        let tmp_arg = opt_slice_mut((*w).tmp_arg, nf);
        let tmp_arg_null = opt_slice_mut((*w).tmp_arg_null, nf);
        for f in 0..nf {
            let sl = arg_slots[f];
            if sl >= 0 {
                tmp_arg[f] = sift_rs_par_win_vec_cell(
                    (*w).cur.col.add(sl as usize),
                    r,
                    &raw mut tmp_arg_null[f],
                );
            }
        }
    }
}
unsafe fn next_batch(w: *mut CSiftAggParWinRun) -> Result<bool, SiftError> {
    unsafe {
        if (*w).src_done {
            return Ok(false);
        }
        check_interrupts()?;
        let src = (*w).src;
        let next_fn = sift_pg_base::guard::require_cb((*src).next, "next")?;
        if !c_try(|| next_fn(src, &raw mut (*w).cur))? {
            (*w).src_done = true;
            return Ok(false);
        }
        invariant_check(!(*w).cur.tag.is_null(), "the rows of a window have no tag")?;
        if !(*w).carry.is_null() {
            let bp: *const u8 = (&raw const (*w).cur).cast();
            c_try(|| sift_win_carry_put((*w).carry.cast(), bp.cast()))?;
        }
        (*w).cur_live = true;
        (*w).cpos = 0;
        Ok(true)
    }
}
unsafe fn seal_slot(w: *mut CSiftAggParWinRun, item: u32) {
    unsafe {
        let n = sift_rs_par_win_seal_slot(
            (*w).ring.cast(),
            item,
            (&raw mut (*(*w).slot.add(item as usize)).item).cast(),
        );
        (*w).inflight_bytes += u64::from(n) * (*w).row_bytes;
    }
}
unsafe extern "C" fn win_feed_cb(ctx: *mut c_void, item: u32) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let w = ctx.cast::<CSiftAggParWinRun>();
            if item == (*w).nslots
                || (*w).has_spill
                || (item > 0 && (*w).inflight_bytes >= (*w).budget)
            {
                return Ok(false);
            }
            let s = (*w).slot.add(item as usize);
            sift_rs_par_win_slot_clear((*w).ring.cast(), item);
            loop {
                if !(*w).cur_live && !next_batch(w)? {
                    break;
                }
                while (*w).cpos < u32::from((*w).cur.n) {
                    let r = (*w).cpos;
                    if !batch_act(&(*w).cur, r) {
                        (*w).cpos += 1;
                        continue;
                    }
                    read_part_key(w, r);
                    let st = sift_rs_par_win_starts_part(
                        (*w).ring.cast(),
                        (*w).tmp_part,
                        (*w).tmp_part_null,
                    );
                    if st && sift_rs_par_win_slot_n((*w).ring.cast(), item) >= (*w).target {
                        seal_slot(w, item);
                        return Ok(true);
                    }
                    if st {
                        sift_rs_par_win_start_part(
                            (*w).ring.cast(),
                            item,
                            (*w).tmp_part,
                            (*w).tmp_part_null,
                        );
                    }
                    read_row_vals(w, r);
                    (*w).stats.rows_in += 1;
                    let step_b = (*w).row_bytes.max((*w).serial_row_bytes);
                    if sift_rs_par_win_push_row(
                        (*w).ring.cast(),
                        item,
                        *(*w).cur.tag.add(r as usize),
                        (*w).tmp_ord,
                        (*w).tmp_ord_null,
                        (*w).tmp_arg,
                        (*w).tmp_arg_null,
                        step_b,
                        (*w).max_part_bytes,
                    ) {
                        let sp = c_try(|| {
                            sift_par_win_spill_open(
                                (*w).cx,
                                &raw const (*w).ws,
                                (*w).ord_slot,
                                (*w).arg_slot,
                                (*w).max_part_bytes,
                            )
                        })?;
                        (*s).spill = sp;
                        (*w).has_spill = true;
                        spill_trailing((*w).ring.cast(), item, |tag, ord, on, arg, an| {
                            sift_par_win_spill_put(sp, tag, ord, on, arg, an)
                        })?;
                        (*w).cpos += 1;
                        seal_slot(w, item);
                        return Ok(true);
                    }
                    (*w).cpos += 1;
                }
                (*w).cur_live = false;
            }
            if sift_rs_par_win_slot_n((*w).ring.cast(), item) == 0 && (*s).spill.is_null() {
                return Ok(false);
            }
            seal_slot(w, item);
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
        let s = (*w).slot.add((lo % (*w).nslots) as usize);
        if (*s).item.n > 0 && !sift_par_win_run(&raw const (*w).ws, &raw const (*s).item, err.cast())
        {
            return false;
        }
        *done = 1;
        true
    }
}
unsafe extern "C" fn win_rel_cb(ctx: *mut c_void, item: u32) {
    unsafe { (*ctx.cast::<CSiftAggParWinRun>()).ready = item + 1 };
}
unsafe extern "C" fn win_fb_cb(_ctx: *mut c_void, _item: u32) {
    unsafe { float_overflow_error() };
}
unsafe extern "C" fn spill_emit_cb(arg: *mut c_void, row: *const u8) {
    unsafe {
        let w = arg.cast::<CSiftAggParWinRun>();
        let tag = ptr::read_unaligned(row.cast::<u64>());
        let res = row.add(16).cast::<CSiftWinVal>();
        let flags = res.add((*w).ws.nfuncs as usize).cast::<bool>();
        ((*w).emit)((*w).emit_arg, tag, res, flags);
    }
}
static WIN_OPS: CSiftParOps = CSiftParOps {
    feed_slot: (win_feed_cb as *const u8).cast(),
    release_slot: (win_rel_cb as *const u8).cast(),
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: (win_fb_cb as *const u8).cast(),
    phase1: Some(win_p1_cb),
    prepare: None,
    seal: None,
    phase2: None,
    finish: None,
    overflow_drain: None,
};
pub unsafe fn sift_agg_par_win_open(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggWindowSpec,
    inp: *const CSiftAggInput,
    src: *mut CSiftAggSource,
    carry: *mut c_void,
    emit: SiftAggParWinEmitFn,
    arg: *mut c_void,
) -> *mut CSiftAggParWinRun {
    unsafe {
        pwt_pg_entry(|| {
            let (spec, inp) = (&*spec, &*inp);
            let nt = sift_par_pool_threads();
            let win = &spec.win;
            let pcx = c_try(|| sift_mem_allocset_create(cx, c"sift agg window threads".as_ptr()))?;
            let w = &mut *mcxt_alloc_zeroed::<CSiftAggParWinRun>(pcx.cast())?;
            w.cx = pcx.cast();
            w.src = src;
            w.carry = carry;
            w.emit = emit;
            w.emit_arg = arg;
            w.nthreads = nt;
            w.nslots = (2 * nt) as u32;
            w.slot = mcxt_alloc0(pcx.cast(), size_of::<WinSlot>() * (w.nslots as usize))?.cast();
            w.arenas = c_try(|| {
                sift_par_arenas_create(
                    pcx.cast(),
                    nt as u32,
                    SIFT_ARENA_ALIGN,
                    SIFT_ARENA_ALIGN,
                    SIFT_ARENA_ALIGN,
                )
            })?
            .cast();
            let ord_arr = mcxt_alloc(
                pcx.cast(),
                (win.n_ord.max(1) as usize) * size_of::<CSiftParWinKey>(),
            )?
            .cast::<CSiftParWinKey>();
            w.ws = CSiftParWinSpec {
                n_ord: win.n_ord,
                ord: ord_arr,
                nfuncs: win.n_funcs,
                func: win.funcs.cast(),
            };
            w.n_part = win.n_part;
            w.part_slot = spec.part_slot;
            w.ord_slot = spec.ord_slot;
            w.arg_slot = spec.arg_slot;
            w.tmp_part =
                mcxt_alloc(pcx.cast(), (win.n_part.max(1) as usize) * size_of::<i64>())?.cast();
            w.tmp_part_null = mcxt_alloc(pcx.cast(), win.n_part.max(1) as usize)?.cast();
            w.tmp_ord =
                mcxt_alloc(pcx.cast(), (win.n_ord.max(1) as usize) * size_of::<i64>())?.cast();
            w.tmp_ord_null = mcxt_alloc(pcx.cast(), win.n_ord.max(1) as usize)?.cast();
            w.tmp_arg =
                mcxt_alloc(pcx.cast(), (win.n_funcs.max(1) as usize) * size_of::<i64>())?.cast();
            w.tmp_arg_null = mcxt_alloc(pcx.cast(), win.n_funcs.max(1) as usize)?.cast();
            let no = win.n_ord.max(0) as usize;
            let ps_ords = opt_slice(spec.ps.ord, no);
            let ord_slots = opt_slice(spec.ord_slot, no);
            let out_ords = opt_slice_mut(ord_arr, no);
            for k in 0..no {
                let ps_ord = &ps_ords[k];
                let oslot = ord_slots[k] as usize;
                out_ords[k] = CSiftParWinKey {
                    desc: ps_ord.desc,
                    nulls_first: ps_ord.nulls_first,
                    f64_key: inp.col[oslot].r#type == SVEC_F64,
                };
            }
            let mut has_arg = [false; SIFT_AGG_MAX_COLS];
            let mut nargs = 0i32;
            for (f, &sl) in opt_slice(spec.arg_slot, win.n_funcs.max(0) as usize)
                .iter()
                .enumerate()
            {
                has_arg[f] = sl >= 0;
                nargs += i32::from(has_arg[f]);
            }
            w.ring = sift_rs_par_win_ring_new(
                w.nslots,
                win.n_part,
                win.n_ord,
                win.n_funcs,
                has_arg.as_ptr(),
            );
            let ring_p = w.ring;
            w.ring_own = c_try(|| sift_rs_own(pcx.cast(), ring_p, sift_rs_par_win_ring_drop))?;
            let mut scol = 0u64;
            for c in 0..(inp.ncols as usize) {
                scol += (sift_rs_par_win_elem_size(inp.col[c].r#type) as u64) + 1;
            }
            sift_rs_par_win_budget(
                work_mem as u64,
                PG_MAX_ALLOC_SIZE as u64,
                w.nslots,
                win.n_ord,
                win.n_funcs,
                nargs,
                size_of::<CSiftWinVal>(),
                scol,
                &raw mut w.serial_row_bytes,
                &raw mut w.max_part_bytes,
                &raw mut w.row_bytes,
                &raw mut w.budget,
                &raw mut w.target,
            );
            Ok(ptr::from_mut(w))
        })
    }
}
pub unsafe fn sift_agg_par_win_step(w: *mut CSiftAggParWinRun) -> bool {
    unsafe {
        pwt_pg_entry(|| loop {
            if (*w).out_slot >= (*w).ready {
                if (*w).src_done {
                    return Ok(false);
                }
                (*w).ready = 0;
                (*w).out_slot = 0;
                (*w).inflight_bytes = 0;
                (*w).has_spill = false;
                let (nt, nslots, ar) = ((*w).nthreads as u32, (*w).nslots, (*w).arenas);
                let _ = par_run_ring(nt, nslots, &WIN_OPS, w, ar.cast(), ptr::null_mut())?;
                if (*w).ready == 0 {
                    return Ok(false);
                }
            }
            let s = (*w).slot.add((*w).out_slot as usize);
            if (*w).out_row < (*s).item.n {
                let o = (*w).out_row as usize;
                (*w).out_row += 1;
                let (nf, emit, earg) = ((*w).ws.nfuncs as usize, (*w).emit, (*w).emit_arg);
                let tag = *(*s).item.otag.add(o);
                let res = (*s).item.res.add(o * nf);
                let nulls = (*s).item.res_nulls.add(o * nf);
                c_try(|| emit(earg, tag, res, nulls))?;
                (*w).stats.rows_out += 1;
                return Ok(true);
            }
            if !(*s).spill.is_null() {
                if !(*w).spill_started {
                    'spill_feed: while (*w).cur_live || next_batch(w)? {
                        while (*w).cpos < u32::from((*w).cur.n) {
                            let r = (*w).cpos;
                            if !batch_act(&(*w).cur, r) {
                                (*w).cpos += 1;
                                continue;
                            }
                            read_part_key(w, r);
                            if sift_rs_par_win_starts_part(
                                (*w).ring.cast(),
                                (*w).tmp_part,
                                (*w).tmp_part_null,
                            ) {
                                break 'spill_feed;
                            }
                            read_row_vals(w, r);
                            let sp = (*s).spill;
                            let tag = *(*w).cur.tag.add(r as usize);
                            sift_par_win_spill_put(
                                sp,
                                tag,
                                (*w).tmp_ord,
                                (*w).tmp_ord_null,
                                (*w).tmp_arg,
                                (*w).tmp_arg_null,
                            )?;
                            (*w).stats.rows_in += 1;
                            (*w).cpos += 1;
                        }
                        (*w).cur_live = false;
                    }
                    let (sp, max_b) = ((*s).spill, (*w).max_part_bytes);
                    c_try(|| sift_par_win_spill_start(sp, max_b, spill_emit_cb, w.cast()))?;
                    (*w).spill_started = true;
                }
                let sp = (*s).spill;
                if c_try(|| sift_par_win_spill_step(sp))? {
                    (*w).stats.rows_out += 1;
                    return Ok(true);
                }
                c_try(|| sift_par_win_spill_close(sp))?;
                (*s).spill = ptr::null_mut();
                (*w).spill_started = false;
            }
            sift_rs_par_win_slot_shrink((*w).ring.cast(), (*w).out_slot, (*w).target);
            (*w).out_slot += 1;
            (*w).out_row = 0;
        })
    }
}
pub unsafe fn sift_agg_par_win_stats(w: *const CSiftAggParWinRun) -> *const CSiftWinStats {
    unsafe { &raw const (*w).stats }
}
pub fn sift_agg_par_win_threads(w: &CSiftAggParWinRun) -> c_int {
    w.nthreads
}
pub unsafe fn sift_agg_par_win_close(w: *mut CSiftAggParWinRun) {
    unsafe {
        pwt_pg_entry(|| {
            let w = &*w;
            for slot in opt_slice(w.slot, w.nslots as usize) {
                if !slot.spill.is_null() {
                    c_try(|| sift_par_win_spill_close(slot.spill))?;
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
