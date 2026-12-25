//! Unified PG leaf wrappers and direct Rust calls for `first_exec`, `group_cells`,
//! `window_*`, `win_frame`, `two_fold`, `win_partsort`, `group_topk`, and `topn_topk_run`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::agg1_exec_ffi::CAggAcc;
use crate::agg1_exec_ffi::group_compact_emit::sift_rs_compact_next_slot;
use crate::agg1_exec_ffi::win_dict::{sift_rs_win_dict_intern_prep, sift_rs_win_dict_spill};
use crate::flip5_agg_exec::CSiftAggSlot64;
use crate::r3_aex_ffi::agg_abi::CSiftAggCall;
use crate::r3_aex_ffi::first_exec::CSiftAggFirstKeys;
use crate::r3_aex_ffi::group_abi::{CAggSet, CSiftAggGroup};
use crate::r3_aex_ffi::group_cells::{sift_rs_cells_dist_update, sift_rs_cells_update};
use crate::r3_aex_ffi::group_spill_ops::sift_rs_group_spill_if_over;
use crate::r3_aex_ffi::group_topk::CSiftAggTopKItem;
use crate::r3_aex_ffi::sift_r3_mcxt_switch;
use crate::r3_aex_ffi::two_hash::{sift_rs_two_hash_next, sift_rs_two_hash_probe};
use crate::r3_aex_ffi::win_frame::{
    CSiftWinDict, CSiftWinFrameBuf, CSiftWinVarLoc, sift_rs_win_frame_create,
    sift_rs_win_frame_push,
};
use crate::r3_aex_ffi::win_frame_eval::{sift_rs_win_frame_finish, sift_rs_win_frame_next};
use crate::r3_aex_ffi::win_partsort::{
    CSiftAggBatch, CSiftAggSource, CSiftWinPsSpec, CSiftWinSpillOut,
};
use crate::r3_aex_ffi::window_abi::{
    CSiftWinBatch, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn,
};
use crate::r3_apv_ffi::group_ffi::{sift_rs_group_fold_row, sift_rs_group_merge_acc};

use super::grp_compact::{group_compact_flush_rs, group_compact_key_datums_rs};
use super::grp_rec_out::{group_agg_datum_rs, group_key_datums_rs};
use super::{
    LOP_CELLS_ENTER, LOP_CELLS_GROUPED_SLOTS, LOP_CELLS_PRESIZE, LOP_CSTRING_TO_TEXT,
    LOP_DATUM_COPY, LOP_DATUM_SIZE, LOP_EXEC_PROC_NODE, LOP_FIRST_BEFORE_HELD, LOP_FIRST_COPY_MIN,
    LOP_FIRST_INIT, LOP_FIRST_PASS_NEW, LOP_FIRST_ROW_HASH, LOP_FIRST_SAME_HELD,
    LOP_FIRST_SORT_NEXT, LOP_FIRST_SORT_OFFER, LOP_FIRST_SPILL_PUT, LOP_FIRST_TSTORE_GET,
    LOP_GET_TYPLENBYVAL, LOP_GROUP_CALL_CB, LOP_GROUP_FILTER_TAKE, LOP_GROUP_LIFECYCLE,
    LOP_GTOPK_CMP, LOP_GTOPK_INIT, LOP_GTOPK_ROW, LOP_GTOPK_SORT, LOP_MCXT_CREATE,
    LOP_PS_DATUM_CMP, LOP_PS_INIT_DATUM_COL, LOP_PS_SPILL_OP, LOP_PS_SRC_NEXT, LOP_PS_VARSTR_CMP,
    LOP_TF_ALLOC_OUTER_SPEC, LOP_TF_EVAL_EXPR, LOP_TF_FLUSH, LOP_TF_PUT_STRVIEW, LOP_TF_RUN_RAW,
    LOP_TF_SLOT_GETATTR, LOP_TOPK_HAVING, LOP_TUPLESORT_PERFORM, LOP_WIN_CB, LOP_WIN_VAR_READ,
    LOP_WIN_VAR_WRITE, LQ_AGG_SET_BYTES, LQ_COLLATE_IS_C, LQ_DROP_SLOT, LQ_FIRST_FREE_PG,
    LQ_FIRST_OVER_BUDGET, LQ_FIRST_PASS_FREE_PG, LQ_FIRST_ROW_CX_RESET, LQ_FIRST_TSTORE_END,
    LQ_FMASKS_ROWS, LQ_FN_PTR, LQ_GROUP_ROW_TAKES, LQ_GROUP_SET_NEEDS_CHECK, LQ_GTOPK_SORT_END,
    LQ_GTOPK_SSUP_AT, LQ_PS_SPILL_END, LQ_PS_SRC_CLOSE, LQ_SET_OUTER_TUPLE, LQ_STORE_MIN_TUP,
    LQ_TOPK_TMP_RELEASE, LQ_WORK_BUDGET, SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- 1. `first_exec` ----

pub(crate) unsafe fn sift_r3_first_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    pg_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_ptr(
            LOP_FIRST_INIT,
            &[cx.cast(), desc, keys.cast_mut().cast()],
            &[],
            &[],
            3,
            pg_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_first_free_pg(pg_state: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_FREE_PG, pg_state, ptr::null(), 0) };
}

pub(crate) unsafe fn sift_r3_first_pass_new_pg(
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
        super::leaf_call(
            LOP_FIRST_PASS_NEW,
            &[parent_cx.cast(), pg_state, keys.cast_mut().cast()],
            &[budget, u64::from(make_sort)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *cx_out = a.p[3].cast();
                *sort_out = a.p[4];
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_first_pass_free_pg(cx: *mut HostMemCtx, sort: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_PASS_FREE_PG, cx.cast(), sort, 0) };
}

pub(crate) unsafe fn sift_r3_first_row_hash(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    slot: *mut c_void,
    level: i32,
    hash_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = pg_state;
    a.p[1] = keys.cast_mut().cast();
    a.p[2] = slot;
    a.i[0] = i64::from(level);
    let st = unsafe { leaf_op(LOP_FIRST_ROW_HASH, &mut a, err) };
    if st.is_ok() {
        unsafe { *hash_out = a.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn sift_r3_first_same_group_held(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    slot: *mut c_void,
    held_tup: *mut c_void,
    same_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_bool(
            LOP_FIRST_SAME_HELD,
            &[pg_state, keys.cast_mut().cast(), slot, held_tup],
            &[],
            &[],
            0,
            same_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_first_sorts_before_held(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    slot: *mut c_void,
    before_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_bool(
            LOP_FIRST_BEFORE_HELD,
            &[pg_state, keys.cast_mut().cast(), slot],
            &[],
            &[],
            0,
            before_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_first_copy_min_tup(
    cx: *mut HostMemCtx,
    slot: *mut c_void,
    tup_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cx.cast();
    a.p[1] = slot;
    let st = unsafe { leaf_op(LOP_FIRST_COPY_MIN, &mut a, err) };
    if st.is_ok() {
        unsafe { *tup_out = a.p[2] };
    }
    st
}

pub(crate) unsafe fn sift_r3_first_over_budget(
    pass_cx: *mut HostMemCtx,
    slot: *mut c_void,
    cap: u32,
    budget: u64,
) -> bool {
    let base = unsafe { leaf_q(LQ_FIRST_OVER_BUDGET, pass_cx.cast(), slot, 0) };
    base + u64::from(cap.max(64)) * 16 > budget
}

pub(crate) unsafe fn sift_r3_first_spill_put(
    cx: *mut HostMemCtx,
    part_io: *mut *mut c_void,
    slot: *mut c_void,
    kb: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cx.cast();
    a.p[1] = part_io.cast();
    a.p[2] = slot;
    a.i[0] = i64::from(kb);
    unsafe { leaf_op(LOP_FIRST_SPILL_PUT, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_first_sort_offer(
    pg_state: *mut c_void,
    sort: *mut c_void,
    slot: *mut c_void,
    seq: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = pg_state;
    a.p[1] = sort;
    a.p[2] = slot;
    a.i[0] = seq;
    unsafe { leaf_op(LOP_FIRST_SORT_OFFER, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_first_sort_next(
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
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = pg_state;
    a.p[1] = keys.cast_mut().cast();
    a.p[2] = pass_cx.cast();
    a.p[3] = sort;
    a.p[4] = last_io.cast();
    a.p[5] = slot;
    a.u[0] = u64::from(first_call);
    let st = unsafe { leaf_op(LOP_FIRST_SORT_NEXT, &mut a, err) };
    if st.is_ok() {
        unsafe { *got_out = a.u[1] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_first_tstore_get(
    pg_state: *mut c_void,
    tstore: *mut c_void,
    slot_out: *mut *mut c_void,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = pg_state;
    a.p[1] = tstore;
    let st = unsafe { leaf_op(LOP_FIRST_TSTORE_GET, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *slot_out = a.p[2];
            *got_out = a.u[0] != 0;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_first_tstore_end(tstore: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_TSTORE_END, tstore, ptr::null(), 0) };
}

pub(crate) unsafe fn sift_r3_first_store_tup(tup: *mut c_void, slot: *mut c_void) {
    unsafe { leaf_q(LQ_STORE_MIN_TUP, tup, slot, 0) };
}

pub(crate) unsafe fn sift_r3_first_row_cx_reset(pg_state: *mut c_void) {
    unsafe { leaf_q(LQ_FIRST_ROW_CX_RESET, pg_state, ptr::null(), 0) };
}

// ---- 2. `group_cells` ----

pub(crate) unsafe fn group_row_takes_c(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    r: u16,
) -> bool {
    unsafe { leaf_q(LQ_GROUP_ROW_TAKES, g.cast(), a.cast(), i64::from(r)) != 0 }
}

pub(crate) unsafe fn group_filter_take_c(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    bs: *const CSiftBatchSel,
    taken_out: *mut u16,
) -> *const u64 {
    let mut args = SiftAggLeafArgs::default();
    args.p[0] = g.cast_mut().cast();
    args.p[1] = a.cast_mut().cast();
    args.p[2] = bs.cast_mut().cast();
    let mut err = SiftErrBuf::default();
    let _ = unsafe { leaf_op(LOP_GROUP_FILTER_TAKE, &mut args, &mut err) };
    unsafe { *taken_out = args.u[0] as u16 };
    args.p[3].cast()
}

pub(crate) unsafe fn sift_r3_agg_set_ext(
    set: *const CAggSet,
    slot: *const CSiftAggSlot64,
) -> *mut u8 {
    unsafe { crate::r3_aex_ffi::group_dist_tiered::sift_ht_ext_ptr(&(*set).ht, slot) }
}

pub(crate) unsafe fn sift_r3_agg_set_bytes(set: *const CAggSet) -> u64 {
    unsafe { leaf_q(LQ_AGG_SET_BYTES, set.cast(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_group_set_needs_check(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    ht_bytes: u64,
    was_near: bool,
    row_cap: u16,
) -> bool {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = g.cast_mut().cast();
    a.p[1] = set.cast_mut().cast();
    a.u[0] = ht_bytes;
    a.u[1] = u64::from(was_near);
    a.u[2] = u64::from(row_cap);
    unsafe {
        leaf_q(
            LQ_GROUP_SET_NEEDS_CHECK,
            (&raw const a).cast(),
            ptr::null(),
            0,
        ) != 0
    }
}

pub(crate) unsafe fn sift_r3_fmasks_rows(fm: *const c_void) -> *const u64 {
    unsafe { leaf_q(LQ_FMASKS_ROWS, fm, ptr::null(), 0) as usize as *const u64 }
}

pub(crate) unsafe fn sift_r3_cells_table_only_pg(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = group_compact_flush_rs(g, set, false, err);
        if !st.is_ok() {
            return st;
        }
        if (*set).tlht.is_null() && (*set).ht.count == 0 && !(*g).spilled {
            let mut a = SiftAggLeafArgs::default();
            a.p[0] = g.cast();
            a.p[1] = set.cast();
            return leaf_op(LOP_CELLS_PRESIZE, &mut a, err);
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_cells_enter_pg(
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
        super::leaf_out_ptr(
            LOP_CELLS_ENTER,
            &[
                g.cast(),
                bs.cast_mut().cast(),
                keyvec_io.cast(),
                argvec.cast_mut().cast(),
            ],
            &[eval_fclause_mask, u64::from(eval_filters)],
            &[],
            4,
            old_cx_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_cells_leave_pg(
    g: *mut CSiftAggGroup,
    old_cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { sift_rs_group_spill_if_over(g.cast(), err) };
    unsafe { sift_r3_mcxt_switch(old_cx.cast()) };
    st
}

pub(crate) unsafe fn sift_r3_cells_grouped_slots(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    chunk: u16,
    keyvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = g.cast();
    a.p[1] = set.cast();
    a.p[2] = keyvec.cast_mut().cast();
    a.u[0] = u64::from(chunk);
    unsafe { leaf_op(LOP_CELLS_GROUPED_SLOTS, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_cells_merge_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    dst: *mut CAggAcc,
    src: *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_group_merge_acc(g, a, dst, src, err) }
}

pub(crate) unsafe fn sift_r3_cells_fold_row(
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

pub(crate) unsafe fn sift_r3_win_frame_create(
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

pub(crate) unsafe fn sift_r3_win_frame_push(
    fb: *mut c_void,
    batch: *const CSiftWinBatch,
    r: u32,
    tag: u64,
    peer_start: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_win_frame_push(fb.cast(), batch, r, tag, peer_start, err) }
}

pub(crate) unsafe fn sift_r3_win_frame_finish(fb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_rs_win_frame_finish(fb.cast(), err) }
}

pub(crate) unsafe fn sift_r3_win_frame_next(
    fb: *mut c_void,
    row: *mut u8,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_win_frame_next(fb.cast(), row, got_out, err) }
}

pub(crate) unsafe fn sift_r3_win_call_next(
    next_fn: WinNextFn,
    src: *mut c_void,
    batch: *mut CSiftWinBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_bool(
            LOP_WIN_CB,
            &[next_fn as *const () as *mut c_void, src, batch.cast()],
            &[0],
            &[],
            1,
            got_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_win_call_skip(
    skip_fn: WinSkipFn,
    src: *mut c_void,
    part: *const i64,
    pnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_WIN_CB,
            &[
                skip_fn as *const () as *mut c_void,
                src,
                part.cast_mut().cast(),
                pnull.cast_mut().cast(),
            ],
            &[1],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_win_call_emit(
    emit_fn: WinEmitFn,
    arg: *mut c_void,
    row: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_WIN_CB,
            &[
                emit_fn as *const () as *mut c_void,
                arg,
                row.cast_mut().cast(),
            ],
            &[2],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_win_f8_add_slow(
    is_avg: bool,
    is_f4: bool,
    va: f64,
    vb: f64,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 3;
    a.u[1] = u64::from(is_avg);
    a.u[2] = u64::from(is_f4);
    a.u[3] = va.to_bits();
    a.u[4] = vb.to_bits();
    let st = unsafe { leaf_op(LOP_WIN_CB, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = f64::from_bits(a.u[5]) };
    }
    st
}

pub(crate) unsafe fn sift_r3_mcxt_create_allocset(
    parent: *mut HostMemCtx,
    kind: i32,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = parent.cast();
    a.i[0] = i64::from(kind);
    let st = unsafe { leaf_op(LOP_MCXT_CREATE, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = a.p[1].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_get_typlenbyval(
    typid: u32,
    len_out: *mut i16,
    byval_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = u64::from(typid);
    let st = unsafe { leaf_op(LOP_GET_TYPLENBYVAL, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *len_out = a.i[0] as i16;
            *byval_out = a.u[1] != 0;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_win_dict_intern(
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
        let st =
            sift_rs_win_dict_intern_prep(d.cast(), cx, p, len, &mut code, added, &mut found, err);
        if !st.is_ok() {
            return st;
        }
        if !found {
            let mut txt = 0u64;
            let st = sift_r3_cstring_to_text_in(cx, p, len, &mut txt, err);
            if !st.is_ok() {
                return st;
            }
            *(*d).vals.add(code as usize) = txt as usize as *mut c_void;
        }
        *code_out = code;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_win_dict_spill(
    d: *const CSiftWinDict,
    cx: *mut HostMemCtx,
    var_spill: *mut HostBufFile,
    var_off: *mut i64,
    out: *mut *mut CSiftWinVarLoc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_win_dict_spill(d.cast(), cx, var_spill.cast(), var_off, out.cast(), err) }
}

pub(crate) unsafe fn sift_r3_win_var_write(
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
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cxt.cast();
    a.p[1] = var_spill.cast();
    a.p[2] = var_off.cast();
    a.u[0] = u64::from(is_str);
    a.u[1] = u64::from(typbyval);
    a.u[2] = d;
    a.u[3] = u64::from(seek);
    a.i[0] = i64::from(typlen);
    let st = unsafe { leaf_op(LOP_WIN_VAR_WRITE, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *loc_out = CSiftWinVarLoc {
                off: a.i[1],
                len: a.u[4] as u32,
            };
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_win_var_read(
    var_spill: *mut HostBufFile,
    loc: *const CSiftWinVarLoc,
    is_str: bool,
    tmp_cx: *mut HostMemCtx,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = var_spill.cast();
    a.p[1] = tmp_cx.cast();
    a.u[0] = u64::from(is_str);
    a.u[1] = u64::from(unsafe { (*loc).len });
    a.i[0] = unsafe { (*loc).off };
    let st = unsafe { leaf_op(LOP_WIN_VAR_READ, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = a.u[2] };
    }
    st
}

pub(crate) unsafe fn sift_r3_cstring_to_text_in(
    cx: *mut HostMemCtx,
    p: *const u8,
    len: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cx.cast();
    a.p[1] = p.cast_mut().cast();
    a.u[0] = u64::from(len);
    let st = unsafe { leaf_op(LOP_CSTRING_TO_TEXT, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = a.u[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_datum_copy_in(
    cx: *mut HostMemCtx,
    d: u64,
    typbyval: bool,
    typlen: i16,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cx.cast();
    a.u[0] = d;
    a.u[1] = u64::from(typbyval);
    a.i[0] = i64::from(typlen);
    let st = unsafe { leaf_op(LOP_DATUM_COPY, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = a.u[2] };
    }
    st
}

pub(crate) unsafe fn sift_r3_datum_size(
    d: u64,
    typbyval: bool,
    typlen: i16,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = d;
    a.u[1] = u64::from(typbyval);
    a.i[0] = i64::from(typlen);
    let st = unsafe { leaf_op(LOP_DATUM_SIZE, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = a.u[2] as usize };
    }
    st
}
