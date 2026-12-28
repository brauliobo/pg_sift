use crate::abi::agg::CAggAcc;
use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel};
use crate::first::exec::CSiftAggFirstKeys;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::host::{sift_rs_group_fold_row, sift_rs_group_merge_acc};
use crate::leaf::{LeafOp, leaf_take};
use crate::leaf::{
    SiftAggLeafArgs, agg_set_bytes, first_free_pg, first_over_budget, first_pass_free_pg,
    first_row_cx_reset, first_tstore_end, fmasks_rows, group_row_takes, group_set_needs_check,
    leaf_op, store_min_tup,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use crate::spill::group_ops::sift_rs_group_spill_if_over;
use crate::win::dict::{SiftRsWinDictInternPrepArgs, sift_rs_win_dict_intern_prep};
use crate::win::frame::{CSiftWinDict, CSiftWinVarLoc, sift_rs_win_frame_create};
use crate::win::frame_eval::{sift_rs_win_frame_finish, sift_rs_win_frame_next};
use crate::win::stream_abi::{CSiftWinBatch, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx, HostSlot, SiftErrBuf, SiftStatus};
pub unsafe fn sift_r3_first_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    pg_out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LeafOp::FirstInit as u32,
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
    unsafe { first_free_pg(pg_state) };
}
#[derive(Debug)]
pub struct SiftR3FirstPassNewPgArgs<'a0, 'a1, 'a2> {
    pub parent_cx: *mut HostMemCtx,
    pub pg_state: *mut c_void,
    pub keys: *const CSiftAggFirstKeys,
    pub budget: u64,
    pub make_sort: bool,
    pub cx_out: &'a0 mut *mut HostMemCtx,
    pub sort_out: &'a1 mut *mut c_void,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_r3_first_pass_new_pg(
    SiftR3FirstPassNewPgArgs {
        parent_cx,
        pg_state,
        keys,
        budget,
        make_sort,
        cx_out,
        sort_out,
        err,
    }: SiftR3FirstPassNewPgArgs<'_, '_, '_>,
) -> SiftStatus {
    match unsafe {
        crate::leaf::leaf_call(
            LeafOp::FirstPassNew as u32,
            &[parent_cx.cast(), pg_state, keys.cast_mut().cast()],
            &[budget, u64::from(make_sort)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            {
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
    unsafe { first_pass_free_pg(cx.cast(), sort) };
}
pub unsafe fn sift_r3_first_row_hash(
    pg_state: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    slot: *mut c_void,
    level: i32,
    hash_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftAggLeafArgs::new(
        &[pg_state, keys.cast_mut().cast(), slot],
        &[],
        &[i64::from(level)],
    );
    unsafe {
        leaf_take(LeafOp::FirstRowHash as u32, a, err, |a| {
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
    same_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LeafOp::FirstSameHeld as u32,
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
    before_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LeafOp::FirstBeforeHeld as u32,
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
    tup_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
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
    let base = unsafe { first_over_budget(pass_cx.cast(), slot) };
    base + u64::from(cap.max(64)) * 16 > budget
}
pub unsafe fn sift_r3_first_spill_put(
    cx: *mut HostMemCtx,
    part_io: &mut *mut c_void,
    slot: *mut c_void,
    kb: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let part_io = part_io;
            crate::pg::externs::CurrentMemoryContext = cx;
            if (*part_io).is_null() {
                *part_io = crate::shared::externs::tuplestore_begin_heap(
                    false,
                    false,
                    i64::from(kb) as core::ffi::c_int,
                );
            }
            crate::shared::externs::tuplestore_puttupleslot(*part_io, slot.cast());
        })
    }
}
pub unsafe fn sift_r3_first_sort_offer(
    pg_state: *mut c_void,
    sort: *mut c_void,
    slot: *mut c_void,
    seq: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::FirstSortOffer as u32,
            &[pg_state, sort, slot],
            &[],
            &[seq],
            err,
        )
    }
}
#[derive(Debug)]
pub struct SiftR3FirstSortNextArgs<'a0, 'a1> {
    pub pg_state: *mut c_void,
    pub keys: *const CSiftAggFirstKeys,
    pub pass_cx: *mut HostMemCtx,
    pub sort: *mut c_void,
    pub first_call: bool,
    pub last_io: *mut *mut c_void,
    pub slot: *mut c_void,
    pub got_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_first_sort_next(
    SiftR3FirstSortNextArgs {
        pg_state,
        keys,
        pass_cx,
        sort,
        first_call,
        last_io,
        slot,
        got_out,
        err,
    }: SiftR3FirstSortNextArgs<'_, '_>,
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
    let st = unsafe { leaf_op(LeafOp::FirstSortNext as u32, &mut a, err) };
    if st.is_ok() {
        {
            let [_, has_row, ..] = a.u;
            *got_out = has_row != 0
        };
    }
    st
}
pub unsafe fn sift_r3_first_tstore_get(
    pg_state: *mut c_void,
    tstore: *mut c_void,
    slot_out: &mut *mut HostSlot,
    got_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[pg_state, tstore], &[], &[]);
    let st = unsafe { leaf_op(LeafOp::FirstTstoreGet as u32, &mut a, err) };
    if st.is_ok() {
        let [_, _, tuple_slot, ..] = a.p;
        *slot_out = tuple_slot.cast();
        let [has_row, ..] = a.u;
        *got_out = has_row != 0;
    }
    st
}
pub unsafe fn sift_r3_first_tstore_end(tstore: *mut c_void) {
    unsafe { first_tstore_end(tstore) };
}
pub unsafe fn sift_r3_first_store_tup(tup: *mut c_void, slot: *mut HostSlot) {
    unsafe { store_min_tup(tup, slot.cast()) };
}
pub unsafe fn sift_r3_first_row_cx_reset(pg_state: *mut c_void) {
    unsafe { first_row_cx_reset(pg_state) };
}
pub unsafe fn group_row_takes_c(g: *const CSiftAggGroup, a: *const CSiftAggCall, r: u16) -> bool {
    unsafe { group_row_takes(g.cast(), a.cast(), i64::from(r)) != 0 }
}
pub unsafe fn group_filter_take_c(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    bs: *const CSiftBatchSel,
    taken_out: &mut u16,
) -> *const u64 {
    let mut err = SiftErrBuf::default();
    let (mut take, mut count) = (ptr::null(), 0);
    unsafe {
        let _ = super::direct::try_pg_err(&mut err, || {
            take =
                crate::group::filter_derive::group_filter_take(g.cast(), a.cast(), bs, &mut count);
        });
        *taken_out = count;
    }
    take
}
pub unsafe fn sift_r3_agg_set_ext(set: &CAggSet, slot: *const CSiftAggSlot64) -> *mut u8 {
    unsafe { crate::group::gid_fold::set_slot_ext(set, slot) }
}
pub unsafe fn sift_r3_agg_set_bytes(set: *const CAggSet) -> u64 {
    unsafe { agg_set_bytes(set.cast()) }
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
    unsafe { group_set_needs_check((&raw const a).cast()) != 0 }
}
pub unsafe fn sift_r3_fmasks_rows(fm: *const c_void) -> *const u64 {
    unsafe { fmasks_rows(fm) as usize as *const u64 }
}
pub(crate) unsafe fn sift_r3_cells_table_only_pg(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::grp_compact::native_group_compact_flush(g, set, false)?;
        if (*set).tlht.is_null() && (*set).ht.count == 0 && !(*g).spilled {
            return crate::leaf::direct::try_pg(|| {
                crate::host::group_presize_set(g, set);
            });
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftR3CellsEnterPgArgs<'a0> {
    pub g: *mut CSiftAggGroup,
    pub bs: *const CSiftBatchSel,
    pub keyvec_io: *mut *const *mut CSiftVec,
    pub argvec: *const *mut CSiftVec,
    pub eval_fclause_mask: u64,
    pub eval_filters: bool,
    pub old_cx_out: &'a0 mut *mut c_void,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_cells_enter_pg(
    SiftR3CellsEnterPgArgs {
        g,
        bs,
        keyvec_io,
        argvec,
        eval_fclause_mask,
        eval_filters,
        old_cx_out,
        err,
    }: SiftR3CellsEnterPgArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LeafOp::CellsEnter as u32,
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
    old_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = sift_rs_group_spill_if_over(g.cast(), err);
        sift_r3_mcxt_switch(old_cx);
        st
    }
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
            let _ = crate::host::group_grouped_slots(g, set, chunk, keyvec.cast_mut().cast());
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
pub unsafe fn sift_r3_win_frame_create(
    cxt: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut fb = ptr::null_mut();
        let st = sift_rs_win_frame_create(cxt, spec, max_bytes, &mut fb, err);
        if st.is_ok() {
            *out = fb.cast();
        }
        st
    }
}
pub unsafe fn sift_r3_win_frame_finish(fb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_rs_win_frame_finish(fb.cast(), err) }
}
pub unsafe fn sift_r3_win_frame_next(
    fb: *mut c_void,
    row: *mut u8,
    got_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_win_frame_next(fb.cast(), row, got_out, err) }
}
pub unsafe fn sift_r3_win_call_next(
    next_fn: WinNextFn,
    src: *mut c_void,
    batch: *mut CSiftWinBatch,
    got_out: &mut bool,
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
    out: &mut f64,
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
    let st = unsafe { leaf_op(LeafOp::WinCb as u32, &mut a, err) };
    if st.is_ok() {
        {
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
    let args = unsafe {
        SiftAggLeafArgs::new(&[parent.cast()], &[], &[i64::from(kind)])
            .dispatch(LeafOp::McxtCreate as u32)?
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
                let (mut tl, mut bv) = (0i16, false);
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
    added: &mut u64,
    code_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut code, mut found) = (0u32, false);
        crate::try_status!(sift_rs_win_dict_intern_prep(SiftRsWinDictInternPrepArgs {
            d_ptr: &mut *d,
            cx,
            p,
            len,
            code_out: &mut code,
            added_out: added,
            found_out: &mut found,
            err
        }));
        if !found {
            let mut txt = 0u64;
            crate::try_status!(sift_r3_cstring_to_text_in(cx, p, len, &mut txt, err));
            *(*d).vals.add(code as usize) = (txt as usize as *mut c_void).cast();
        }
        *code_out = code;
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftR3WinVarWriteArgs<'a0, 'a1> {
    pub cxt: *mut HostMemCtx,
    pub var_spill: *mut *mut HostBufFile,
    pub var_off: &'a0 mut i64,
    pub is_str: bool,
    pub typbyval: bool,
    pub typlen: i16,
    pub d: u64,
    pub seek: bool,
    pub loc_out: &'a1 mut CSiftWinVarLoc,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_win_var_write(
    SiftR3WinVarWriteArgs {
        cxt,
        var_spill,
        var_off,
        is_str,
        typbyval,
        typlen,
        d,
        seek,
        loc_out,
        err,
    }: SiftR3WinVarWriteArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let offset: i64;
                let length: u64;
                let sp = var_spill.cast::<*mut c_void>();
                let (off, is_s) = (var_off, is_str);
                if (*sp).is_null() {
                    let old = crate::pg::externs::CurrentMemoryContext;
                    crate::pg::externs::CurrentMemoryContext = cxt;
                    *sp = crate::shared::externs::BufFileCreateTemp(false);
                    crate::pg::externs::CurrentMemoryContext = old;
                }
                let (buf, sz) = if is_s {
                    let p = d as usize as *mut c_void;
                    let sz = crate::abi::pg_sys::datumGetSize(d, false, -1);
                    (p, sz)
                } else {
                    let (tl, bv) = (i32::from(typlen), typbyval);
                    let est = crate::abi::pg_sys::datumEstimateSpace(d, false, bv, tl);
                    let b = crate::abi::pg_sys::MemoryContextAlloc(
                        crate::pg::externs::CurrentMemoryContext,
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
    out: &mut u64,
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
                crate::pg::externs::CurrentMemoryContext = tmp_cx;
                let buf = crate::abi::pg_sys::MemoryContextAlloc(
                    crate::pg::externs::CurrentMemoryContext,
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
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                if !cx.cast::<c_void>().is_null() {
                    crate::pg::externs::CurrentMemoryContext = cx;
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
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                if !cx.cast::<c_void>().is_null() {
                    crate::pg::externs::CurrentMemoryContext = cx;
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
    out: &mut usize,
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
