//! Unified PG leaf wrappers and direct Rust calls for `first_exec`, `group_cells`,
//! `window_*`, `win_frame`, `two_fold`, `win_partsort`, `group_topk`, and `topn_topk_run`.

use crate::leaf::leaf_take;
use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::agg::CAggAcc;
use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::CSiftAggSlot64;
use crate::abi::vec::CSiftBatchSel;
use crate::first::exec::CSiftAggFirstKeys;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::host::{sift_rs_group_fold_row, sift_rs_group_merge_acc};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use crate::spill::group_ops::sift_rs_group_spill_if_over;
use crate::win::dict::{sift_rs_win_dict_intern_prep, sift_rs_win_dict_spill};
use crate::win::frame::{
    CSiftWinDict, CSiftWinFrameBuf, CSiftWinVarLoc, sift_rs_win_frame_create,
    sift_rs_win_frame_push,
};
use crate::win::frame_eval::{sift_rs_win_frame_finish, sift_rs_win_frame_next};
use crate::win::stream_abi::{CSiftWinBatch, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn};

use crate::leaf::{
    LOP_CELLS_ENTER, LOP_FIRST_BEFORE_HELD, LOP_FIRST_INIT, LOP_FIRST_PASS_NEW, LOP_FIRST_ROW_HASH,
    LOP_FIRST_SAME_HELD, LOP_FIRST_SORT_NEXT, LOP_FIRST_SORT_OFFER, LOP_FIRST_TSTORE_GET,
    LOP_MCXT_CREATE, LOP_WIN_CB, LQ_AGG_SET_BYTES, LQ_FIRST_FREE_PG, LQ_FIRST_OVER_BUDGET,
    LQ_FIRST_PASS_FREE_PG, LQ_FIRST_ROW_CX_RESET, LQ_FIRST_TSTORE_END, LQ_FMASKS_ROWS,
    LQ_GROUP_ROW_TAKES, LQ_GROUP_SET_NEEDS_CHECK, LQ_STORE_MIN_TUP, SiftAggLeafArgs, leaf_op,
    leaf_q,
};

// ---- 1. `first_exec` ----

pub unsafe fn sift_r3_first_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    pg_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LOP_FIRST_INIT,
            &[cx.cast(), desc, keys.cast_mut().cast()],
            &[],
            &[],
            pg_out,
            err,
            |args| {
                let [_, _, _, value, ..] = args.p;
                value
            },
        )
    }
}

pub unsafe fn sift_r3_first_free_pg(pg_state: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_FREE_PG, pg_state, ptr::null(), 0) };
}

pub unsafe fn sift_r3_first_pass_new_pg(
    parent_cx: *mut HostMemCtx,
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    budget: u64,
    make_sort: bool,
    cx_out: *mut *mut HostMemCtx,
    sort_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::leaf::leaf_call(
            LOP_FIRST_PASS_NEW,
            &[parent_cx.cast(), pg_state, keys.cast_mut().cast()],
            &[budget, u64::from(make_sort)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                let [_, _, _, context, sort_state, ..] = a.p;
                *cx_out = context.cast();
                *sort_out = sort_state;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub unsafe fn sift_r3_first_pass_free_pg(cx: *mut HostMemCtx, sort: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_PASS_FREE_PG, cx.cast(), sort, 0) };
}

pub unsafe fn sift_r3_first_row_hash(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    slot: *mut c_void,
    level: i32,
    hash_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftAggLeafArgs::new(
        &[pg_state, keys.cast_mut().cast(), slot],
        &[],
        &[i64::from(level)],
    );
    // SAFETY: the out-pointers are valid and are written only on success.
    unsafe {
        leaf_take(LOP_FIRST_ROW_HASH, a, err, |a| {
            let [row_hash, ..] = a.u;
            *hash_out = row_hash as u32;
        })
    }
}

pub unsafe fn sift_r3_first_same_group_held(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    slot: *mut c_void,
    held_tup: *mut c_void,
    same_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LOP_FIRST_SAME_HELD,
            &[pg_state, keys.cast_mut().cast(), slot, held_tup],
            &[],
            &[],
            same_out,
            err,
            |args| {
                let [value, ..] = args.u;
                value != 0
            },
        )
    }
}

pub unsafe fn sift_r3_first_sorts_before_held(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    slot: *mut c_void,
    before_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LOP_FIRST_BEFORE_HELD,
            &[pg_state, keys.cast_mut().cast(), slot],
            &[],
            &[],
            before_out,
            err,
            |args| {
                let [value, ..] = args.u;
                value != 0
            },
        )
    }
}

pub unsafe fn sift_r3_first_copy_min_tup(
    cx: *mut HostMemCtx,
    slot: *mut c_void,
    tup_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let old = crate::abi::pg_leaves::mcxt_switch(cx);
        let res = crate::abi::pg_leaves::pg_op(6, &[1, crate::abi::pg_leaves::p_u64(slot)]);
        crate::abi::pg_leaves::mcxt_switch(old);
        match res {
            Ok(r) => {
                *tup_out = crate::abi::pg_leaves::u64_p(r[0]);
                SiftStatus::Ok
            }
            Err(e) => crate::guard::write_error(err, &e),
        }
    }
}

pub unsafe fn sift_r3_first_over_budget(
    pass_cx: *mut HostMemCtx,
    slot: *mut c_void,
    cap: u32,
    budget: u64,
) -> bool {
    let base = unsafe { leaf_q(LQ_FIRST_OVER_BUDGET, pass_cx.cast(), slot, 0) };
    base + u64::from(cap.max(64)) * 16 > budget
}

pub unsafe fn sift_r3_first_spill_put(
    cx: *mut HostMemCtx,
    part_io: *mut *mut c_void,
    slot: *mut c_void,
    kb: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let part_io = part_io.cast::<*mut c_void>();
            crate::pg::externs::CurrentMemoryContext = cx.cast();
            if (*part_io).is_null() {
                *part_io = crate::shared::externs::tuplestore_begin_heap(
                    false,
                    false,
                    i64::from(kb) as core::ffi::c_int,
                );
            }
            crate::shared::externs::tuplestore_puttupleslot(*part_io, slot);
        })
    }
}

pub unsafe fn sift_r3_first_sort_offer(
    pg_state: *mut c_void,
    sort: *mut c_void,
    slot: *mut c_void,
    seq: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_FIRST_SORT_OFFER,
            &[pg_state, sort, slot],
            &[],
            &[seq],
            err,
        )
    }
}

pub unsafe fn sift_r3_first_sort_next(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    pass_cx: *mut HostMemCtx,
    sort: *mut c_void,
    first_call: bool,
    last_io: *mut *mut c_void,
    slot: *mut c_void,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(
        &[
            pg_state,
            keys.cast_mut().cast(),
            pass_cx.cast(),
            sort,
            last_io.cast(),
            slot,
        ],
        &[u64::from(first_call)],
        &[],
    );
    let st = unsafe { leaf_op(LOP_FIRST_SORT_NEXT, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, has_row, ..] = a.u;
            *got_out = has_row != 0
        };
    }
    st
}

pub unsafe fn sift_r3_first_tstore_get(
    pg_state: *mut c_void,
    tstore: *mut c_void,
    slot_out: *mut *mut c_void,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[pg_state, tstore], &[], &[]);
    let st = unsafe { leaf_op(LOP_FIRST_TSTORE_GET, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, _, tuple_slot, ..] = a.p;
            *slot_out = tuple_slot;
            let [has_row, ..] = a.u;
            *got_out = has_row != 0;
        }
    }
    st
}

pub unsafe fn sift_r3_first_tstore_end(tstore: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_TSTORE_END, tstore, ptr::null(), 0) };
}

pub unsafe fn sift_r3_first_store_tup(tup: *mut c_void, slot: *mut c_void) {
    unsafe { leaf_q(LQ_STORE_MIN_TUP, tup, slot, 0) };
}

pub unsafe fn sift_r3_first_row_cx_reset(pg_state: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_ROW_CX_RESET, pg_state, ptr::null(), 0) };
}

// ---- 2. `group_cells` ----

pub unsafe fn group_row_takes_c(g: *const CSiftAggGroup, a: *const CSiftAggCall, r: u16) -> bool {
    unsafe { leaf_q(LQ_GROUP_ROW_TAKES, g.cast(), a.cast(), i64::from(r)) != 0 }
}

pub unsafe fn group_filter_take_c(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    bs: *const CSiftBatchSel,
    taken_out: *mut u16,
) -> *const u64 {
    let mut err = SiftErrBuf::default();
    let mut take = ptr::null();
    let mut count = 0;
    unsafe {
        let _ = super::direct::try_pg_err(&mut err, || {
            take =
                crate::group::filter_derive::group_filter_take(g.cast(), a.cast(), bs, &mut count);
        });
        *taken_out = count;
    }
    take
}

pub unsafe fn sift_r3_agg_set_ext(set: *const CAggSet, slot: *const CSiftAggSlot64) -> *mut u8 {
    unsafe { crate::group::gid_fold::set_slot_ext(&*set.cast(), slot) }
}

pub unsafe fn sift_r3_agg_set_bytes(set: *const CAggSet) -> u64 {
    unsafe { leaf_q(LQ_AGG_SET_BYTES, set.cast(), ptr::null(), 0) }
}

pub unsafe fn sift_r3_group_set_needs_check(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    ht_bytes: u64,
    was_near: bool,
    row_cap: u16,
) -> bool {
    let a = SiftAggLeafArgs::new(
        &[g.cast_mut().cast(), set.cast_mut().cast()],
        &[ht_bytes, u64::from(was_near), u64::from(row_cap)],
        &[],
    );
    unsafe {
        leaf_q(
            LQ_GROUP_SET_NEEDS_CHECK,
            (&raw const a).cast(),
            ptr::null(),
            0,
        ) != 0
    }
}

pub unsafe fn sift_r3_fmasks_rows(fm: *const c_void) -> *const u64 {
    unsafe { leaf_q(LQ_FMASKS_ROWS, fm, ptr::null(), 0) as usize as *const u64 }
}

pub(crate) unsafe fn sift_r3_cells_table_only_pg(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::grp_compact::native_group_compact_flush(g, set, false)?;
        if (*set).tlht.is_null() && (*set).ht.count == 0 && !(*g).spilled {
            return crate::leaf::direct::try_pg(|| {
                crate::host::group_presize_set(g.cast(), set.cast());
            });
        }
        Ok(())
    }
}

pub unsafe fn sift_r3_cells_enter_pg(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    keyvec_io: *mut *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    eval_fclause_mask: u64,
    eval_filters: bool,
    old_cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LOP_CELLS_ENTER,
            &[
                g.cast(),
                bs.cast_mut().cast(),
                keyvec_io.cast(),
                argvec.cast_mut().cast(),
            ],
            &[eval_fclause_mask, u64::from(eval_filters)],
            &[],
            old_cx_out,
            err,
            |args| {
                let [_, _, _, _, value, ..] = args.p;
                value
            },
        )
    }
}

pub unsafe fn sift_r3_cells_leave_pg(
    g: *mut CSiftAggGroup,
    old_cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { sift_rs_group_spill_if_over(g.cast(), err) };
    unsafe { sift_r3_mcxt_switch(old_cx.cast()) };
    st
}

pub unsafe fn sift_r3_cells_grouped_slots(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    chunk: u16,
    keyvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let _ = crate::host::group_grouped_slots(
                g.cast(),
                set.cast(),
                chunk,
                keyvec.cast_mut().cast(),
            );
        })
    }
}

pub unsafe fn sift_r3_cells_merge_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    dst: *mut CAggAcc,
    src: *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_group_merge_acc(g, a, dst, src, err) }
}

pub unsafe fn sift_r3_cells_fold_row(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_group_fold_row(g, a, acc, v, ptr::null(), r, err) }
}

// ---- 3. `window_*` and `win_frame` ----

pub unsafe fn sift_r3_win_frame_create(
    cxt: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut fb: *mut CSiftWinFrameBuf = ptr::null_mut();
    let st = unsafe { sift_rs_win_frame_create(cxt, spec, max_bytes, &mut fb, err) };
    if st.is_ok() {
        unsafe { *out = fb.cast() };
    }
    st
}

pub unsafe fn sift_r3_win_frame_push(
    fb: *mut c_void,
    batch: *const CSiftWinBatch,
    r: u32,
    tag: u64,
    peer_start: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_win_frame_push(fb.cast(), batch, r, tag, peer_start, err) }
}

pub unsafe fn sift_r3_win_frame_finish(fb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_rs_win_frame_finish(fb.cast(), err) }
}

pub unsafe fn sift_r3_win_frame_next(
    fb: *mut c_void,
    row: *mut u8,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_win_frame_next(fb.cast(), row, got_out, err) }
}

pub unsafe fn sift_r3_win_call_next(
    next_fn: WinNextFn,
    src: *mut c_void,
    batch: *mut CSiftWinBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || u64::from(next_fn(src, batch)),
            |value| *got_out = value != 0,
        )
    }
}

pub unsafe fn sift_r3_win_call_skip(
    skip_fn: WinSkipFn,
    src: *mut c_void,
    part: *const i64,
    pnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            skip_fn(src, part, pnull);
        })
    }
}

pub unsafe fn sift_r3_win_call_emit(
    emit_fn: WinEmitFn,
    arg: *mut c_void,
    row: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit_fn(arg, row);
        })
    }
}

pub unsafe fn sift_r3_win_f8_add_slow(
    is_avg: bool,
    is_f4: bool,
    va: f64,
    vb: f64,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(
        &[],
        &[
            3,
            u64::from(is_avg),
            u64::from(is_f4),
            va.to_bits(),
            vb.to_bits(),
        ],
        &[],
    );
    let st = unsafe { leaf_op(LOP_WIN_CB, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, _, _, _, _, sum_bits, ..] = a.u;
            *out = f64::from_bits(sum_bits)
        };
    }
    st
}

pub(crate) unsafe fn create_allocset(
    parent: *mut HostMemCtx,
    kind: i32,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    // SAFETY: The parent remains live through the child allocation.
    let args = unsafe {
        SiftAggLeafArgs::new(&[parent.cast()], &[], &[i64::from(kind)]).dispatch(LOP_MCXT_CREATE)?
    };
    let [_, context, ..] = args.p;
    Ok(context.cast())
}

pub unsafe fn sift_r3_get_typlenbyval(
    typid: u32,
    len_out: *mut i16,
    byval_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let result_len: i64;
                let byval: u64;
                let mut tl = 0i16;
                let mut bv = false;
                crate::abi::pg_sys::get_typlenbyval(typid, &raw mut tl, &raw mut bv);
                result_len = i64::from(tl);
                byval = u64::from(bv);
                (result_len, byval)
            },
            |(result_len, byval)| {
                *len_out = result_len as i16;
                *byval_out = byval != 0;
            },
        )
    }
}

pub unsafe fn sift_r3_win_dict_intern(
    d: *mut CSiftWinDict,
    cx: *mut HostMemCtx,
    p: *const u8,
    len: u32,
    added: *mut u64,
    code_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut code = 0u32;
        let mut found = false;
        crate::try_status!(sift_rs_win_dict_intern_prep(
            d.cast(),
            cx,
            p,
            len,
            &mut code,
            added,
            &mut found,
            err
        ));
        if !found {
            let mut txt = 0u64;
            crate::try_status!(sift_r3_cstring_to_text_in(cx, p, len, &mut txt, err));
            *(*d).vals.add(code as usize) = (txt as usize as *mut c_void).cast();
        }
        *code_out = code;
        SiftStatus::Ok
    }
}

pub unsafe fn sift_r3_win_dict_spill(
    d: *const CSiftWinDict,
    cx: *mut HostMemCtx,
    var_spill: *mut HostBufFile,
    var_off: *mut i64,
    out: *mut *mut CSiftWinVarLoc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_win_dict_spill(d.cast(), cx, var_spill.cast(), var_off, out.cast(), err) }
}

pub unsafe fn sift_r3_win_var_write(
    cxt: *mut HostMemCtx,
    var_spill: *mut *mut HostBufFile,
    var_off: *mut i64,
    is_str: bool,
    typbyval: bool,
    typlen: i16,
    d: u64,
    seek: bool,
    loc_out: *mut CSiftWinVarLoc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let offset: i64;
                let length: u64;
                let sp = var_spill.cast::<*mut c_void>();
                let off = var_off.cast::<i64>();
                let is_s = is_str;
                if (*sp).is_null() {
                    let old = crate::pg::externs::CurrentMemoryContext;
                    crate::pg::externs::CurrentMemoryContext = cxt.cast();
                    *sp = crate::shared::externs::BufFileCreateTemp(false);
                    crate::pg::externs::CurrentMemoryContext = old;
                }
                let (buf, sz) = if is_s {
                    let p = d as usize as *mut c_void;
                    let sz = crate::abi::pg_sys::datumGetSize(d, false, -1);
                    (p, sz)
                } else {
                    let tl = i32::from(typlen);
                    let bv = typbyval;
                    let est = crate::abi::pg_sys::datumEstimateSpace(d, false, bv, tl);
                    let b = crate::abi::pg_sys::MemoryContextAlloc(
                        crate::pg::externs::CurrentMemoryContext.cast(),
                        est,
                    );
                    let mut at = b.cast::<core::ffi::c_char>();
                    crate::abi::pg_sys::datumSerialize(d, false, bv, tl, &raw mut at);
                    let real_sz = (at as usize) - (b as usize);
                    (b, real_sz)
                };
                if seek {
                    crate::abi::pg_sys::BufFileSeek(*sp, 0, *off, 0);
                }
                crate::abi::pg_sys::BufFileWrite(*sp, buf, sz);
                if !is_s {
                    crate::pg::externs::pfree(buf);
                }
                offset = *off;
                length = sz as u64;
                *off += sz as i64;
                (offset, length)
            },
            |(offset, length)| {
                *loc_out = CSiftWinVarLoc {
                    off: offset,
                    len: length as u32,
                };
            },
        )
    }
}

pub unsafe fn sift_r3_win_var_read(
    var_spill: *mut HostBufFile,
    loc: *const CSiftWinVarLoc,
    is_str: bool,
    tmp_cx: *mut HostMemCtx,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let result_out: u64;
                let rc =
                    crate::abi::pg_sys::BufFileSeek(var_spill.cast::<c_void>(), 0, (*loc).off, 0);
                if rc != 0 {
                    let _ = crate::abi::pg_leaves::invariant_check(
                        false,
                        "window: could not seek frame varlena spill",
                    );
                }
                crate::pg::externs::CurrentMemoryContext = tmp_cx.cast();
                let buf = crate::abi::pg_sys::MemoryContextAlloc(
                    crate::pg::externs::CurrentMemoryContext.cast(),
                    (u64::from((*loc).len)) as usize,
                );
                crate::abi::pg_sys::BufFileReadExact(
                    var_spill.cast::<c_void>(),
                    buf,
                    (u64::from((*loc).len)) as usize,
                );
                if is_str {
                    result_out = buf as usize as u64;
                } else {
                    let mut p = buf.cast::<core::ffi::c_char>();
                    let mut nl = false;
                    result_out = crate::abi::pg_sys::datumRestore(&raw mut p, &raw mut nl);
                    crate::pg::externs::pfree(buf);
                };
                result_out
            },
            |result_out| *out = result_out,
        )
    }
}

pub unsafe fn sift_r3_cstring_to_text_in(
    cx: *mut HostMemCtx,
    p: *const u8,
    len: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                if !cx.cast::<c_void>().is_null() {
                    crate::pg::externs::CurrentMemoryContext = cx.cast();
                }
                crate::abi::pg_sys::cstring_to_text_with_len(
                    p.cast_mut().cast(),
                    u64::from(len) as core::ffi::c_int,
                ) as usize as u64
            },
            |result_out| *out = result_out,
        )
    }
}

pub unsafe fn sift_r3_datum_copy_in(
    cx: *mut HostMemCtx,
    d: u64,
    typbyval: bool,
    typlen: i16,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                if !cx.cast::<c_void>().is_null() {
                    crate::pg::externs::CurrentMemoryContext = cx.cast();
                }
                crate::abi::pg_sys::datumCopy(d, typbyval, typlen as core::ffi::c_int)
            },
            |result_out| *out = result_out,
        )
    }
}

pub unsafe fn sift_r3_datum_size(
    d: u64,
    typbyval: bool,
    typlen: i16,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::abi::pg_sys::datumGetSize(d, typbyval, typlen as core::ffi::c_int) as u64,
            |result_out| *out = result_out as usize,
        )
    }
}
