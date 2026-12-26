//! Parallel window thread-pool driver (`SiftParWinSpill`, `SiftAggParWinRun`)
//! (replaces Part 2 of `src/host_pg/agg_exec_par_threads.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::agg::{CSiftParArenas, CSiftWinFuncSpec, SIFT_AGG_MAX_COLS};
use crate::agg::exec::abi::vec::{CSiftVec, SVEC_F64, SVEC_I64};
use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::par::group::SIFT_ARENA_ALIGN;
use crate::agg::exec::par::rows::CSiftParOps;
use crate::agg::exec::par::tseries::CSiftErr;
use crate::agg::exec::par::win_slots::{
    sift_rs_par_win_push_row, sift_rs_par_win_ring_drop, sift_rs_par_win_ring_new,
    sift_rs_par_win_seal_slot, sift_rs_par_win_slot_clear, sift_rs_par_win_slot_n,
    sift_rs_par_win_slot_shrink, sift_rs_par_win_spill_trailing, sift_rs_par_win_start_part,
    sift_rs_par_win_starts_part, sift_rs_par_win_wanted,
};
use crate::agg::exec::par::winpart::{
    CSiftParWinItem, CSiftParWinKey, CSiftParWinSpec, sift_par_win_func_ok, sift_par_win_run,
};
use crate::agg::exec::spill::rows_abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::agg::exec::unnest::leaf::CSiftAggWindowSpec;
use crate::agg::exec::win::frame::sift_win_needs_frame_buf;
use crate::agg::exec::win::partsort::{
    CSiftAggBatch, CSiftAggSource, CSiftWinPsKey, CSiftWinPsSpec, CSiftWinSpillOut,
    sift_win_ps_elem_size,
};
use crate::agg::exec::win::stream_abi::{
    CSiftWinBatch, CSiftWinStats, CSiftWinVal, CSiftWindowSpec, SIFT_WIN_NO_LIMIT, SWIN_MODE_WINDOW,
};
use crate::agg::exec::win::stream_step::sift_window_free;
use crate::r3_apv_ffi::par_win::{
    sift_rs_par_win_budget, sift_rs_par_win_cell_of, sift_rs_par_win_col_type,
    sift_rs_par_win_elem_size, sift_rs_par_win_seal_col, sift_rs_par_win_vec_cell,
};
use crate::r3_csys_ffi::par_pool::sift_par_pool_threads;

use crate::agg::exec::abi::{
    par::SIFT_PAR_RING,
    win_topn::{CSiftAggInput, CSiftParCfg},
};
use crate::agg::exec::win::spill_run::{
    CSiftWinSpill, sift_win_spill_begin, sift_win_spill_end, sift_win_spill_put,
    sift_win_spill_read, sift_win_spill_sort,
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::{
        entry::{sift_window_create, sift_window_step},
        handles::sift_win_carry_put,
        pg_leaves::{
            PG_MAX_ALLOC_SIZE, c_try, check_interrupts, float_overflow_error, invariant_check,
            mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc_zeroed, mcxt_alloc0, pwt_pg_entry,
            sift_rs_own,
        },
    },
    pg::externs::{MemoryContextReset, pfree, sift_rs_owned_drop, work_mem},
    sys::crt::host::{
        par_host::{sift_par_arenas_create, sift_par_run},
        runtime_ext::sift_mem_allocset_create,
    },
};

pub(crate) type SiftAggParWinEmitFn =
    unsafe extern "C" fn(*mut c_void, u64, *const CSiftWinVal, *const bool);

/* ---- 1. SiftParWinSpill ---- */

#[repr(C)]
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

unsafe fn spill_col(
    s: *mut CSiftParWinSpill,
    cols: &mut [i32; SIFT_AGG_MAX_COLS],
    slot: i32,
    t: u32,
) -> Result<i32, SiftError> {
    // SAFETY: assigns column index for `slot` in `s`.
    unsafe {
        if cols[slot as usize] < 0 {
            invariant_check(
                ((*s).ncols as usize) < SIFT_AGG_MAX_COLS,
                "window: too many columns to spill",
            )?;
            cols[slot as usize] = (*s).ncols;
            (*s).vtype[(*s).ncols as usize] = t;
            (*s).ncols += 1;
        }
        Ok(cols[slot as usize])
    }
}

pub(crate) unsafe fn sift_par_win_spill_open(
    cx: *mut HostMemCtx,
    ws: *const CSiftParWinSpec,
    ord_slot: *const c_int,
    arg_slot: *const c_int,
    max_bytes: u64,
) -> *mut CSiftParWinSpill {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let s = mcxt_alloc_aligned(
                cx,
                size_of::<CSiftParWinSpill>(),
                align_of::<CSiftParWinSpill>(),
                true,
            )?
            .cast::<CSiftParWinSpill>();
            let scx =
                c_try(|| sift_mem_allocset_create(cx.cast(), c"sift agg window spill".as_ptr()))?;
            let bcx =
                c_try(|| sift_mem_allocset_create(scx, c"sift agg window spill batch".as_ptr()))?;
            (*s).cx = scx.cast();
            (*s).bcx = bcx.cast();
            let n_ord = (*ws).n_ord;
            let nfuncs = (*ws).nfuncs;
            (*s).win = CSiftWindowSpec {
                mode: SWIN_MODE_WINDOW,
                n_part: 1,
                n_ord,
                n_funcs: nfuncs,
                funcs: (*ws).func as *mut _,
                topk: core::mem::zeroed(),
                has_frame: false,
                _pad: [0; 7],
                frame: core::mem::zeroed(),
                offset: 0,
                limit: SIFT_WIN_NO_LIMIT,
            };
            (*s).arg_col =
                mcxt_alloc(scx.cast(), (nfuncs.max(1) as usize) * size_of::<c_int>())?.cast();
            (*s).ord_col =
                mcxt_alloc(scx.cast(), (n_ord.max(1) as usize) * size_of::<c_int>())?.cast();
            (*s).ord =
                mcxt_alloc(scx.cast(), (n_ord.max(1) as usize) * size_of::<CSiftVec>())?.cast();
            (*s).peer = mcxt_alloc(
                scx.cast(),
                (n_ord.max(1) as usize) * size_of::<[i64; VEC_LEN]>(),
            )?
            .cast();
            let mut ps: CSiftWinPsSpec = core::mem::zeroed();
            ps.n_ord = n_ord;
            ps.max_bytes = max_bytes;
            let ps_ord = mcxt_alloc(
                scx.cast(),
                (n_ord.max(1) as usize) * size_of::<CSiftWinPsKey>(),
            )?
            .cast::<CSiftWinPsKey>();
            let mut cols = [-1i32; SIFT_AGG_MAX_COLS];
            for f in 0..(nfuncs as usize) {
                let aslot = *arg_slot.add(f);
                *(*s).arg_col.add(f) = if aslot < 0 {
                    -1
                } else {
                    let ct = sift_rs_par_win_col_type(
                        (*(*ws).func.cast::<CSiftWinFuncSpec>().add(f)).arg_type,
                    );
                    spill_col(s, &mut cols, aslot, ct)?
                };
            }
            for k in 0..(n_ord as usize) {
                let ord_k = &*(*ws).ord.add(k);
                let col = spill_col(
                    s,
                    &mut cols,
                    *ord_slot.add(k),
                    if ord_k.f64_key { SVEC_F64 } else { SVEC_I64 },
                )?;
                *(*s).ord_col.add(k) = col;
                *ps_ord.add(k) = CSiftWinPsKey {
                    slot: col,
                    desc: ord_k.desc,
                    nulls_first: ord_k.nulls_first,
                    _pad: [0; 2],
                    typid: 0,
                    collid: 0,
                };
            }
            ps.ord = ps_ord;
            ps.ncols = (*s).ncols;
            ps.r#type = (*s).vtype;
            for c in 0..((*s).ncols as usize) {
                let esz = sift_win_ps_elem_size((*s).vtype[c]);
                (*s).buf[c] = mcxt_alloc_aligned(
                    scx.cast(),
                    esz * VEC_LEN + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    false,
                )?
                .cast();
                (*s).state[c] = mcxt_alloc0(scx.cast(), VEC_LEN)?.cast();
            }
            (*s).out = CSiftWinSpillOut {
                cx: bcx.cast(),
                col: (*s).buf,
                state: (*s).state,
                tag: (*s).tag.as_mut_ptr(),
                peer: mcxt_alloc(scx.cast(), (n_ord.max(1) as usize) * size_of::<*mut i64>())?
                    .cast(),
            };
            for k in 0..(n_ord as usize) {
                *(*s).out.peer.add(k) = (*(*s).peer.add(k)).as_mut_ptr();
            }
            (*s).sp = c_try(|| sift_win_spill_begin(scx.cast(), &raw const ps, max_bytes))?;
            Ok(s)
        })
    }
}

pub(crate) unsafe fn sift_par_win_spill_put(
    s: *mut CSiftParWinSpill,
    tag: u64,
    ord: *const i64,
    ord_null: *const u8,
    arg: *const i64,
    arg_null: *const u8,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut state = [0u8; SIFT_AGG_MAX_COLS];
            let mut cell = [0i64; SIFT_AGG_MAX_COLS];
            let mut cp = [ptr::null::<c_char>(); SIFT_AGG_MAX_COLS];
            for k in 0..((*s).win.n_ord as usize) {
                let c = *(*s).ord_col.add(k) as usize;
                state[c] = sift_rs_par_win_cell_of(
                    (*s).vtype[c],
                    *ord.add(k),
                    *ord_null.add(k) != 0,
                    &raw mut cell[c],
                );
            }
            for f in 0..((*s).win.n_funcs as usize) {
                let c = *(*s).arg_col.add(f);
                if c >= 0 {
                    let cu = c as usize;
                    state[cu] = sift_rs_par_win_cell_of(
                        (*s).vtype[cu],
                        *arg.add(f),
                        *arg_null.add(f) != 0,
                        &raw mut cell[cu],
                    );
                }
            }
            for c in 0..((*s).ncols as usize) {
                cp[c] = (&raw const cell[c]).cast();
            }
            let sp = (*s).sp;
            c_try(|| sift_win_spill_put(sp, tag, state.as_ptr(), cp.as_ptr()))
        });
    }
}

unsafe extern "C" fn spill_next_cb(p: *mut c_void, out: *mut CSiftWinBatch) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let s = p.cast::<CSiftParWinSpill>();
            check_interrupts()?;
            c_try(|| MemoryContextReset(((*s).bcx).cast()))?;
            let m = c_try(|| sift_win_spill_read((*s).sp, VEC_LEN as u16, &raw mut (*s).out))?;
            if m == 0 {
                return Ok(false);
            }
            (*out).n = m;
            (*out).tag = (*s).tag.as_ptr();
            (*s).part = CSiftVec {
                data: (*s).zero.as_mut_ptr().cast(),
                len: m,
                all_valid: true,
                dense: true,
                r#type: SVEC_I64,
                ..core::mem::zeroed()
            };
            *(*out).part = &raw const (*s).part;
            for k in 0..((*s).win.n_ord as usize) {
                *(*s).ord.add(k) = CSiftVec {
                    data: (*(*s).peer.add(k)).as_mut_ptr().cast(),
                    len: m,
                    all_valid: true,
                    dense: true,
                    r#type: SVEC_I64,
                    ..core::mem::zeroed()
                };
                *(*out).ord.add(k) = (*s).ord.add(k);
            }
            for f in 0..((*s).win.n_funcs as usize) {
                let c = *(*s).arg_col.add(f);
                if c >= 0 {
                    let cu = c as usize;
                    let hn = sift_rs_par_win_seal_col(
                        (*s).state[cu],
                        m,
                        (*s).valid[cu].as_mut_ptr(),
                        (*s).nan[cu].as_mut_ptr(),
                    );
                    (*s).vec[cu] = CSiftVec {
                        data: (*s).buf[cu].cast(),
                        valid: (*s).valid[cu].as_mut_ptr(),
                        nan: if hn {
                            (*s).nan[cu].as_mut_ptr()
                        } else {
                            ptr::null_mut()
                        },
                        len: m,
                        dense: true,
                        r#type: (*s).vtype[cu],
                        ..core::mem::zeroed()
                    };
                    *(*out).arg.add(f) = &raw const (*s).vec[cu];
                }
            }
            Ok(true)
        })
    }
}

pub(crate) unsafe fn sift_par_win_spill_start(
    s: *mut CSiftParWinSpill,
    max_bytes: u64,
    emit: unsafe extern "C" fn(*mut c_void, *const u8),
    arg: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| sift_win_spill_sort((*s).sp))?;
            (*s).engine = c_try(|| {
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
            Ok(())
        });
    }
}

pub(crate) unsafe fn sift_par_win_spill_step(s: *mut CSiftParWinSpill) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| c_try(|| sift_window_step(((*s).engine).cast()))) }
}

pub(crate) unsafe fn sift_par_win_spill_close(s: *mut CSiftParWinSpill) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if !(*s).engine.is_null() {
                sift_window_free((*s).engine.cast());
            }
            c_try(|| {
                sift_win_spill_end((*s).sp);
                MemoryContextDelete(((*s).cx).cast());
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

pub(crate) unsafe fn sift_agg_par_win_wanted(
    spec: *const CSiftAggWindowSpec,
    inp: *const CSiftAggInput,
) -> bool {
    // SAFETY: checks whether parallel window threads support `spec`.
    unsafe {
        let win = &(*spec).win;
        if !(*spec).winx.is_null()
            || !(*spec).partsort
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
        for k in 0..(win.n_part as usize) {
            pt[k] = (*inp).col[*(*spec).part_slot.add(k) as usize].r#type;
        }
        for k in 0..(win.n_ord as usize) {
            ot[k] = (*inp).col[*(*spec).ord_slot.add(k) as usize].r#type;
        }
        for f in 0..(win.n_funcs as usize) {
            let fn_s = win.funcs.add(f);
            fok[f] = sift_par_win_func_ok(fn_s.cast());
            frf[f] = (*fn_s).range_frame;
        }
        sift_rs_par_win_wanted(
            !(*spec).winx.is_null(),
            (*spec).partsort,
            win.mode,
            win.topk.active,
            sift_win_needs_frame_buf(win),
            sift_par_pool_threads(),
            win.n_part,
            pt.as_ptr(),
            win.n_ord,
            ot.as_ptr(),
            win.n_funcs,
            fok.as_ptr(),
            frf.as_ptr(),
        )
    }
}

#[inline]
unsafe fn batch_act(b: &CSiftAggBatch, r: u32) -> bool {
    if b.mask.is_null() {
        true
    } else {
        // SAFETY: `b.mask` covers `r >> 6`.
        ((unsafe { *b.mask.add((r >> 6) as usize) } >> (r & 63)) & 1) != 0
    }
}

#[inline]
unsafe fn read_part_key(w: *mut CSiftAggParWinRun, r: u32) {
    // SAFETY: reads partition key columns for row `r`.
    unsafe {
        for k in 0..((*w).n_part as usize) {
            let sl = *(*w).part_slot.add(k) as usize;
            *(*w).tmp_part.add(k) =
                sift_rs_par_win_vec_cell((*w).cur.col.add(sl), r, (*w).tmp_part_null.add(k));
        }
    }
}

#[inline]
unsafe fn read_row_vals(w: *mut CSiftAggParWinRun, r: u32) {
    // SAFETY: reads order and argument columns for row `r`.
    unsafe {
        for k in 0..((*w).ws.n_ord as usize) {
            let sl = *(*w).ord_slot.add(k) as usize;
            *(*w).tmp_ord.add(k) =
                sift_rs_par_win_vec_cell((*w).cur.col.add(sl), r, (*w).tmp_ord_null.add(k));
        }
        for f in 0..((*w).ws.nfuncs as usize) {
            let sl = *(*w).arg_slot.add(f);
            if sl >= 0 {
                *(*w).tmp_arg.add(f) = sift_rs_par_win_vec_cell(
                    (*w).cur.col.add(sl as usize),
                    r,
                    (*w).tmp_arg_null.add(f),
                );
            }
        }
    }
}

unsafe fn next_batch(w: *mut CSiftAggParWinRun) -> Result<bool, SiftError> {
    // SAFETY: pulls next batch from `w->src` and records carry columns.
    unsafe {
        if (*w).src_done {
            return Ok(false);
        }
        check_interrupts()?;
        let src = (*w).src;
        let next_fn = (*src).next.unwrap_or_else(|| unreachable!());
        if !c_try(|| next_fn(src, &raw mut (*w).cur))? {
            (*w).src_done = true;
            return Ok(false);
        }
        invariant_check(!(*w).cur.tag.is_null(), "the rows of a window have no tag")?;
        if !(*w).carry.is_null() {
            let carry = (*w).carry;
            let bp = (&raw const (*w).cur).cast::<c_void>();
            c_try(|| sift_win_carry_put(carry.cast(), bp.cast()))?;
        }
        (*w).cur_live = true;
        (*w).cpos = 0;
        Ok(true)
    }
}

unsafe fn seal_slot(w: *mut CSiftAggParWinRun, item: u32) {
    // SAFETY: seals ring slot `item` into `w->slot[item].item`.
    unsafe {
        let n = sift_rs_par_win_seal_slot(
            (*w).ring,
            item,
            (&raw mut (*(*w).slot.add(item as usize)).item).cast(),
        );
        (*w).inflight_bytes += u64::from(n) * (*w).row_bytes;
    }
}

unsafe extern "C" fn spill_row_cb(
    ctx: *mut c_void,
    tag: u64,
    ord: *const i64,
    ord_null: *const u8,
    arg: *const i64,
    arg_null: *const u8,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    // SAFETY: runs inside `run_ffi` delegating to `sift_par_win_spill_put`.
    unsafe {
        crate::guard::run_ffi(err, || {
            c_try(|| sift_par_win_spill_put(ctx.cast(), tag, ord, ord_null, arg, arg_null))
        })
    }
}

unsafe extern "C" fn win_feed_cb(ctx: *mut c_void, item: u32) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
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
            sift_rs_par_win_slot_clear((*w).ring, item);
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
                    let st =
                        sift_rs_par_win_starts_part((*w).ring, (*w).tmp_part, (*w).tmp_part_null);
                    if st && sift_rs_par_win_slot_n((*w).ring, item) >= (*w).target {
                        seal_slot(w, item);
                        return Ok(true);
                    }
                    if st {
                        sift_rs_par_win_start_part(
                            (*w).ring,
                            item,
                            (*w).tmp_part,
                            (*w).tmp_part_null,
                        );
                    }
                    read_row_vals(w, r);
                    (*w).stats.rows_in += 1;
                    let step_b = (*w).row_bytes.max((*w).serial_row_bytes);
                    if sift_rs_par_win_push_row(
                        (*w).ring,
                        item,
                        *(*w).cur.tag.add(r as usize),
                        (*w).tmp_ord,
                        (*w).tmp_ord_null,
                        (*w).tmp_arg,
                        (*w).tmp_arg_null,
                        step_b,
                        (*w).max_part_bytes,
                    ) {
                        (*s).spill = c_try(|| {
                            sift_par_win_spill_open(
                                (*w).cx,
                                &raw const (*w).ws,
                                (*w).ord_slot,
                                (*w).arg_slot,
                                (*w).max_part_bytes,
                            )
                        })?;
                        (*w).has_spill = true;
                        let sp = (*s).spill.cast::<c_void>();
                        crate::guard::host_try(|eb| {
                            sift_rs_par_win_spill_trailing((*w).ring, item, sp, spill_row_cb, eb)
                        })?;
                        (*w).cpos += 1;
                        seal_slot(w, item);
                        return Ok(true);
                    }
                    (*w).cpos += 1;
                }
                (*w).cur_live = false;
            }
            if sift_rs_par_win_slot_n((*w).ring, item) == 0 && (*s).spill.is_null() {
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
    // SAFETY: worker-thread pure Rust partition evaluation.
    unsafe {
        let w = &*ctx.cast::<CSiftAggParWinRun>();
        let s = &*w.slot.add((lo % w.nslots) as usize);
        if s.item.n > 0 && !sift_par_win_run(&raw const w.ws, &raw const s.item, err.cast()) {
            return false;
        }
        *done = 1;
        true
    }
}

unsafe extern "C" fn win_rel_cb(ctx: *mut c_void, item: u32) {
    // SAFETY: leader-thread release updates `ready`.
    unsafe { (*ctx.cast::<CSiftAggParWinRun>()).ready = item + 1 };
}

unsafe extern "C" fn win_fb_cb(_ctx: *mut c_void, _item: u32) {
    // SAFETY: PG float overflow error on worker fallback.
    unsafe { float_overflow_error() };
}

unsafe extern "C" fn spill_emit_cb(arg: *mut c_void, row: *const u8) {
    // SAFETY: forwards spilled `SiftWinRow` (`tag` at 0, `res` at 16, `flags` after `res[nfuncs]`) to `w->emit`.
    unsafe {
        let w = &*arg.cast::<CSiftAggParWinRun>();
        let tag = *row.cast::<u64>();
        let res = row.add(16).cast::<CSiftWinVal>();
        let flags = res.add(w.ws.nfuncs as usize).cast::<bool>();
        (w.emit)(w.emit_arg, tag, res, flags);
    }
}

static WIN_OPS: CSiftParOps = CSiftParOps {
    feed_slot: win_feed_cb as *const c_void,
    release_slot: win_rel_cb as *const c_void,
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: win_fb_cb as *const c_void,
    phase1: Some(win_p1_cb),
    prepare: None,
    seal: None,
    phase2: None,
    finish: None,
    overflow_drain: None,
};

pub(crate) unsafe fn sift_agg_par_win_open(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggWindowSpec,
    inp: *const CSiftAggInput,
    src: *mut CSiftAggSource,
    carry: *mut c_void,
    emit: SiftAggParWinEmitFn,
    arg: *mut c_void,
) -> *mut CSiftAggParWinRun {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let nt = sift_par_pool_threads();
            let win = &(*spec).win;
            let pcx =
                c_try(|| sift_mem_allocset_create(cx.cast(), c"sift agg window threads".as_ptr()))?;
            let w = mcxt_alloc_zeroed::<CSiftAggParWinRun>(pcx.cast())?;
            (*w).cx = pcx.cast();
            (*w).src = src;
            (*w).carry = carry;
            (*w).emit = emit;
            (*w).emit_arg = arg;
            (*w).nthreads = nt;
            (*w).nslots = (2 * nt) as u32;
            (*w).slot =
                mcxt_alloc0(pcx.cast(), size_of::<WinSlot>() * ((*w).nslots as usize))?.cast();
            (*w).arenas = c_try(|| {
                sift_par_arenas_create(
                    pcx,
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
            (*w).ws = CSiftParWinSpec {
                n_ord: win.n_ord,
                ord: ord_arr,
                nfuncs: win.n_funcs,
                func: win.funcs.cast(),
            };
            (*w).n_part = win.n_part;
            (*w).part_slot = (*spec).part_slot;
            (*w).ord_slot = (*spec).ord_slot;
            (*w).arg_slot = (*spec).arg_slot;
            (*w).tmp_part =
                mcxt_alloc(pcx.cast(), (win.n_part.max(1) as usize) * size_of::<i64>())?.cast();
            (*w).tmp_part_null = mcxt_alloc(pcx.cast(), win.n_part.max(1) as usize)?.cast();
            (*w).tmp_ord =
                mcxt_alloc(pcx.cast(), (win.n_ord.max(1) as usize) * size_of::<i64>())?.cast();
            (*w).tmp_ord_null = mcxt_alloc(pcx.cast(), win.n_ord.max(1) as usize)?.cast();
            (*w).tmp_arg =
                mcxt_alloc(pcx.cast(), (win.n_funcs.max(1) as usize) * size_of::<i64>())?.cast();
            (*w).tmp_arg_null = mcxt_alloc(pcx.cast(), win.n_funcs.max(1) as usize)?.cast();
            for k in 0..(win.n_ord as usize) {
                let ps_ord = &*(*spec).ps.ord.add(k);
                let oslot = *(*spec).ord_slot.add(k) as usize;
                *ord_arr.add(k) = CSiftParWinKey {
                    desc: ps_ord.desc,
                    nulls_first: ps_ord.nulls_first,
                    f64_key: (*inp).col[oslot].r#type == SVEC_F64,
                };
            }
            let mut has_arg = [false; SIFT_AGG_MAX_COLS];
            let mut nargs = 0i32;
            for f in 0..(win.n_funcs as usize) {
                has_arg[f] = *(*spec).arg_slot.add(f) >= 0;
                nargs += i32::from(has_arg[f]);
            }
            (*w).ring = sift_rs_par_win_ring_new(
                (*w).nslots,
                win.n_part,
                win.n_ord,
                win.n_funcs,
                has_arg.as_ptr(),
            );
            let ring_p = (*w).ring;
            (*w).ring_own = c_try(|| sift_rs_own(pcx.cast(), ring_p, sift_rs_par_win_ring_drop))?;
            let mut scol = 0u64;
            for c in 0..((*inp).ncols as usize) {
                scol += (sift_rs_par_win_elem_size((*inp).col[c].r#type) as u64) + 1;
            }
            sift_rs_par_win_budget(
                work_mem as u64,
                PG_MAX_ALLOC_SIZE as u64,
                (*w).nslots,
                win.n_ord,
                win.n_funcs,
                nargs,
                size_of::<CSiftWinVal>(),
                scol,
                &raw mut (*w).serial_row_bytes,
                &raw mut (*w).max_part_bytes,
                &raw mut (*w).row_bytes,
                &raw mut (*w).budget,
                &raw mut (*w).target,
            );
            Ok(w)
        })
    }
}

pub(crate) unsafe fn sift_agg_par_win_step(w: *mut CSiftAggParWinRun) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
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
                    let cfg = CSiftParCfg {
                        mode: SIFT_PAR_RING,
                        nthreads: (*w).nthreads as u32,
                        items: 0,
                        ring_slots: (*w).nslots,
                    };
                    let ar = (*w).arenas;
                    let _ = c_try(|| {
                        sift_par_run(
                            (&raw const cfg).cast(),
                            (&raw const WIN_OPS).cast(),
                            w.cast(),
                            ar.cast(),
                            ptr::null_mut(),
                        )
                    })?;
                    if (*w).ready == 0 {
                        return Ok(false);
                    }
                }
                let s = (*w).slot.add((*w).out_slot as usize);
                if (*w).out_row < (*s).item.n {
                    let o = (*w).out_row as usize;
                    (*w).out_row += 1;
                    let nf = (*w).ws.nfuncs as usize;
                    let emit = (*w).emit;
                    let earg = (*w).emit_arg;
                    let tag = *(*s).item.otag.add(o);
                    let res = (*s).item.res.cast::<CSiftWinVal>().add(o * nf);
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
                                    (*w).ring,
                                    (*w).tmp_part,
                                    (*w).tmp_part_null,
                                ) {
                                    break 'spill_feed;
                                }
                                read_row_vals(w, r);
                                let sp = (*s).spill;
                                let tag = *(*w).cur.tag.add(r as usize);
                                c_try(|| {
                                    sift_par_win_spill_put(
                                        sp,
                                        tag,
                                        (*w).tmp_ord,
                                        (*w).tmp_ord_null,
                                        (*w).tmp_arg,
                                        (*w).tmp_arg_null,
                                    );
                                })?;
                                (*w).stats.rows_in += 1;
                                (*w).cpos += 1;
                            }
                            (*w).cur_live = false;
                        }
                        let sp = (*s).spill;
                        let max_b = (*w).max_part_bytes;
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
                sift_rs_par_win_slot_shrink((*w).ring, (*w).out_slot, (*w).target);
                (*w).out_slot += 1;
                (*w).out_row = 0;
            }
        })
    }
}

pub(crate) unsafe fn sift_agg_par_win_stats(w: *const CSiftAggParWinRun) -> *const CSiftWinStats {
    // SAFETY: `w` is valid.
    unsafe { &raw const (*w).stats }
}

pub(crate) unsafe fn sift_agg_par_win_threads(w: *const CSiftAggParWinRun) -> c_int {
    // SAFETY: `w` is valid.
    unsafe { (*w).nthreads }
}

pub(crate) unsafe extern "C" fn sift_agg_par_win_close(w: *mut CSiftAggParWinRun) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            for i in 0..((*w).nslots as usize) {
                let sp = (*(*w).slot.add(i)).spill;
                if !sp.is_null() {
                    c_try(|| sift_par_win_spill_close(sp))?;
                }
            }
            let own = (*w).ring_own;
            let cx = (*w).cx;
            c_try(|| {
                sift_rs_owned_drop(own);
                MemoryContextDelete(cx.cast());
            })
        });
    }
}
