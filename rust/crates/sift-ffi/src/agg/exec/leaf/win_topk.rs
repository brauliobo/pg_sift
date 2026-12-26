//! Unified PG leaf wrappers for `two_fold`, `win_partsort`, `group_topk`, and `topn_topk_run`.

use crate::agg::exec::leaf::leaf_take;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::agg::CAggAcc;
use crate::agg::exec::abi::spec::CSiftAggCall;
use crate::agg::exec::abi::vec::CSiftAggSlot64;
use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup};
use crate::agg::exec::group::cells::{sift_rs_cells_dist_update, sift_rs_cells_update};
use crate::agg::exec::group::compact_emit::sift_rs_compact_next_slot;
use crate::agg::exec::group::topk::CSiftAggTopKItem;
use crate::agg::exec::two::hash::{sift_rs_two_hash_next, sift_rs_two_hash_probe};
use crate::agg::exec::win::partsort::{
    CSiftAggBatch, CSiftAggSource, CSiftWinPsSpec, CSiftWinSpillOut,
};

use crate::agg::exec::leaf::first_cells::sift_r3_datum_copy_in;
use crate::agg::exec::leaf::grp_compact::group_compact_key_datums_rs;
use crate::agg::exec::leaf::grp_rec_out::{group_agg_datum_rs, group_key_datums_rs};
use crate::agg::exec::leaf::{
    LOP_EXEC_PROC_NODE, LOP_GROUP_CALL_CB, LOP_GROUP_LIFECYCLE, LOP_GTOPK_CMP, LOP_GTOPK_INIT,
    LOP_GTOPK_ROW, LOP_GTOPK_SORT, LOP_MCXT_CREATE, LOP_PS_DATUM_CMP, LOP_PS_INIT_DATUM_COL,
    LOP_PS_SPILL_OP, LOP_PS_SRC_NEXT, LOP_PS_VARSTR_CMP, LOP_TF_ALLOC_OUTER_SPEC, LOP_TF_EVAL_EXPR,
    LOP_TF_FLUSH, LOP_TF_PUT_STRVIEW, LOP_TF_RUN_RAW, LOP_TF_SLOT_GETATTR, LOP_TOPK_HAVING,
    LOP_TUPLESORT_PERFORM, LQ_COLLATE_IS_C, LQ_DROP_SLOT, LQ_GTOPK_SORT_END, LQ_GTOPK_SSUP_AT,
    LQ_PS_SPILL_END, LQ_PS_SRC_CLOSE, LQ_SET_OUTER_TUPLE, LQ_TOPK_TMP_RELEASE, LQ_WORK_BUDGET,
    SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- 4. `two_fold` ----

pub(crate) unsafe fn sift_r3_tf_put_strview(
    data: *mut c_void,
    r: u16,
    d: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = data;
    a.u[0] = u64::from(r);
    a.u[1] = d as u64;
    unsafe { leaf_op(LOP_TF_PUT_STRVIEW, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_tf_datum_copy(
    d: usize,
    typbyval: bool,
    typlen: i16,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut res = 0u64;
    let st = unsafe {
        sift_r3_datum_copy_in(ptr::null_mut(), d as u64, typbyval, typlen, &mut res, err)
    };
    if st.is_ok() {
        unsafe { *out = res as usize };
    }
    st
}

pub(crate) unsafe fn sift_r3_tf_flush(
    group: *mut c_void,
    bs: *mut c_void,
    n: u16,
    keyvec: *mut *mut c_void,
    argvec: *mut *mut c_void,
    bcx: *mut c_void,
    econtext: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_void(
            LOP_TF_FLUSH,
            &[group, bs, keyvec.cast(), argvec.cast(), bcx, econtext],
            &[u64::from(n)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_tf_eval_expr(
    econtext: *mut c_void,
    scantuple: *mut c_void,
    outertuple: *mut c_void,
    expr: *mut c_void,
    reset_after: bool,
    out_val: *mut usize,
    out_null: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::agg::exec::leaf::leaf_call(
            LOP_TF_EVAL_EXPR,
            &[econtext, scantuple, outertuple, expr],
            &[u64::from(reset_after)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *out_val = a.u[1] as usize;
                *out_null = a.u[2] != 0;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_tf_slot_getattr(
    slot: *mut c_void,
    attno: c_int,
    out_val: *mut usize,
    out_null: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = slot;
    a.i[0] = i64::from(attno);
    let st = unsafe { leaf_op(LOP_TF_SLOT_GETATTR, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *out_val = a.u[0] as usize;
            *out_null = a.u[1] != 0;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_tf_set_outer_tuple(econtext: *mut c_void, spine: *mut c_void) {
    unsafe { leaf_q(LQ_SET_OUTER_TUPLE, econtext, spine, 0) };
}

pub(crate) unsafe fn sift_r3_tf_merge_dist(
    group: *mut c_void,
    distinct: c_int,
    keyvec: *const *mut c_void,
    dist_arg: *mut c_void,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_cells_dist_update(
            group.cast(),
            &distinct,
            1,
            ptr::null(),
            n,
            true,
            keyvec.cast(),
            ptr::null(),
            dist_arg.cast(),
            0,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_tf_merge_cells(
    group: *mut c_void,
    keyvec: *const *mut c_void,
    acc: *const c_void,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_cells_update(
            group.cast(),
            ptr::null(),
            n,
            true,
            keyvec.cast(),
            ptr::null(),
            acc.cast(),
            0,
            ptr::null(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_tf_group_finish(
    group: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = group;
    unsafe { leaf_op(LOP_GROUP_LIFECYCLE, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_tf_alloc_outer_spec(
    spec: *const c_void,
    cx: *mut c_void,
    out_spec: *mut *mut c_void,
    out_aggs: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = spec.cast_mut();
    a.p[1] = cx;
    let st = unsafe { leaf_op(LOP_TF_ALLOC_OUTER_SPEC, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *out_spec = a.p[2];
            *out_aggs = a.p[3];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_tf_exec_arm_next(
    arm: *mut c_void,
    out_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = arm;
    let st = unsafe { leaf_op(LOP_EXEC_PROC_NODE, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_slot = a.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_tf_hash_probe(
    hash: *mut c_void,
    cell: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_two_hash_probe(hash.cast(), cell, err) }
}

pub(crate) unsafe fn sift_r3_tf_hash_next(
    hash: *mut c_void,
    out_spine: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_two_hash_next(hash.cast(), out_spine, err) }
}

pub(crate) unsafe fn sift_r3_tf_run_raw(
    ist: *mut c_void,
    src: *mut c_void,
    group: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = ist;
    a.p[1] = src;
    a.p[2] = group;
    a.p[3] = keys;
    a.p[4] = snap;
    a.i[0] = i64::from(nkeys);
    unsafe { leaf_op(LOP_TF_RUN_RAW, &mut a, err) }
}

// ---- 5. `win_partsort`, `group_topk`, `topn_topk_run` ----

pub(crate) unsafe fn sift_r3_ps_collate_is_c(collid: u32) -> bool {
    unsafe { leaf_q(LQ_COLLATE_IS_C, ptr::null(), ptr::null(), i64::from(collid)) != 0 }
}

pub(crate) unsafe fn sift_r3_ps_varstr_cmp(
    va: *const u8,
    alen: i32,
    vb: *const u8,
    blen: i32,
    collid: u32,
    cmp_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_i32(
            LOP_PS_VARSTR_CMP,
            &[va.cast_mut().cast(), vb.cast_mut().cast()],
            &[u64::from(collid)],
            &[i64::from(alen), i64::from(blen)],
            2,
            cmp_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_ps_datum_cmp(
    cmp_fn: *mut c_void,
    collid: u32,
    va: u64,
    vb: u64,
    cmp_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_i32(
            LOP_PS_DATUM_CMP,
            &[cmp_fn],
            &[u64::from(collid), va, vb],
            &[],
            0,
            cmp_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_ps_init_datum_col(
    cx: *mut HostMemCtx,
    typid: u32,
    typlen_out: *mut i16,
    typbyval_out: *mut bool,
    cmp_fn_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cx.cast();
    a.u[0] = u64::from(typid);
    let st = unsafe { leaf_op(LOP_PS_INIT_DATUM_COL, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *typlen_out = a.i[0] as i16;
            *typbyval_out = a.u[1] != 0;
            *cmp_fn_out = a.p[1];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_ps_src_next(
    s: *mut CSiftAggSource,
    out: *mut CSiftAggBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = s.cast();
    a.p[1] = out.cast();
    let st = unsafe { leaf_op(LOP_PS_SRC_NEXT, &mut a, err) };
    if st.is_ok() {
        unsafe { *got_out = a.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_ps_src_close(s: *mut CSiftAggSource) {
    unsafe { leaf_q(LQ_PS_SRC_CLOSE, s.cast(), ptr::null(), 0) };
}

pub(crate) unsafe fn sift_r3_ps_spill_begin(
    cx: *mut HostMemCtx,
    spec: *const CSiftWinPsSpec,
    max_bytes: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_ptr(
            LOP_PS_SPILL_OP,
            &[cx.cast(), spec.cast_mut().cast()],
            &[0, max_bytes],
            &[],
            2,
            out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_ps_spill_put(
    sp: *mut c_void,
    tag: u64,
    state: *const u8,
    cell: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = sp;
    a.p[1] = state.cast_mut().cast();
    a.p[2] = cell.cast_mut().cast();
    a.u[1] = tag;
    unsafe { leaf_op(LOP_PS_SPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_ps_spill_sort(sp: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = sp;
    unsafe { leaf_op(LOP_PS_SPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_ps_spill_read(
    sp: *mut c_void,
    m: u16,
    out: *mut CSiftWinSpillOut,
    got_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::agg::exec::leaf::leaf_call(
            LOP_PS_SPILL_OP,
            &[sp, out.cast()],
            &[3, u64::from(m)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe { *got_out = a.u[2] as u16 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_ps_spill_end(sp: *mut c_void) {
    unsafe { leaf_q(LQ_PS_SPILL_END, sp, ptr::null(), 0) };
}

unsafe extern "C" {
    pub(crate) fn sift_r3_ps_vtable(
        next_out: *mut Option<
            unsafe extern "C" fn(*mut CSiftAggSource, *mut CSiftAggBatch) -> bool,
        >,
        fetch_out: *mut Option<
            unsafe extern "C" fn(
                *mut CSiftAggSource,
                u64,
                *const i16,
                i32,
                *mut u64,
                *mut bool,
            ) -> bool,
        >,
        close_out: *mut Option<unsafe extern "C" fn(*mut CSiftAggSource)>,
    );
    pub(crate) fn sift_r3_topk_cand_lazy_fn()
    -> unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64;
}

pub(crate) unsafe fn sift_r3_gtopk_work_budget() -> u64 {
    unsafe { leaf_q(LQ_WORK_BUDGET, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_gtopk_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    nitems: i32,
    items: *const CSiftAggTopKItem,
    natts_out: *mut i32,
    ssup_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::agg::exec::leaf::leaf_call(
            LOP_GTOPK_INIT,
            &[cx.cast(), desc, items.cast_mut().cast()],
            &[],
            &[i64::from(nitems)],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *natts_out = a.i[1] as i32;
                *ssup_out = a.p[3];
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_gtopk_ssup_at(ssup: *mut c_void, i: i32) -> *mut c_void {
    unsafe { leaf_q(LQ_GTOPK_SSUP_AT, ssup, ptr::null(), i64::from(i)) as usize as *mut c_void }
}

pub(crate) unsafe fn sift_r3_gtopk_cmp_item(
    ssup: *mut c_void,
    i: i32,
    va: u64,
    a_null: bool,
    vb: u64,
    b_null: bool,
    cmp_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = ssup;
    a.i[0] = i64::from(i);
    a.u[1] = va;
    a.u[2] = u64::from(a_null);
    a.u[3] = vb;
    a.u[4] = u64::from(b_null);
    let st = unsafe { leaf_op(LOP_GTOPK_CMP, &mut a, err) };
    if st.is_ok() {
        unsafe { *cmp_out = a.i[1] as i32 };
    }
    st
}

unsafe fn gtopk_cmp_cb(
    sub_op: u64,
    cb: *mut c_void,
    ctx: *mut c_void,
    i: i32,
    worst: u64,
    worst_null: bool,
    order: *mut c_void,
    cmp_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_i32(
            LOP_GTOPK_CMP,
            &[cb, ctx, order],
            &[sub_op, worst, u64::from(worst_null)],
            &[i64::from(i)],
            1,
            cmp_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_gtopk_call_compare(
    compare: unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32,
    ctx: *mut c_void,
    i: i32,
    worst: u64,
    worst_null: bool,
    order: *mut c_void,
    cmp_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        gtopk_cmp_cb(
            1,
            compare as *const () as *mut c_void,
            ctx,
            i,
            worst,
            worst_null,
            order,
            cmp_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_gtopk_call_value_cmp(
    value: unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64,
    ctx: *mut c_void,
    i: i32,
    worst: u64,
    worst_null: bool,
    order: *mut c_void,
    cmp_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        gtopk_cmp_cb(
            2,
            value as *const () as *mut c_void,
            ctx,
            i,
            worst,
            worst_null,
            order,
            cmp_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_gtopk_row_bytes(
    desc: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    total_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = desc;
    a.p[1] = values.cast_mut().cast();
    a.p[2] = isnull.cast_mut().cast();
    let st = unsafe { leaf_op(LOP_GTOPK_ROW, &mut a, err) };
    if st.is_ok() {
        unsafe { *total_out = a.u[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_gtopk_pack_row(
    desc: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    dst_values: *mut u64,
    dst_isnull: *mut bool,
    vbuf: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = desc;
    a.p[1] = values.cast_mut().cast();
    a.p[2] = isnull.cast_mut().cast();
    a.p[3] = dst_values.cast();
    a.p[4] = dst_isnull.cast();
    a.p[5] = vbuf.cast();
    unsafe { leaf_op(LOP_GTOPK_ROW, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_gtopk_sort_begin(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    nitems: i32,
    items: *const CSiftAggTopKItem,
    k: u32,
    ties: bool,
    sort_out: *mut *mut c_void,
    in_out: *mut *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = cx.cast();
    a.p[1] = desc;
    a.p[2] = items.cast_mut().cast();
    a.i[0] = i64::from(nitems);
    a.u[1] = u64::from(k);
    a.u[2] = u64::from(ties);
    // SAFETY: the out-pointers are valid and are written only on success.
    unsafe {
        leaf_take(LOP_GTOPK_SORT, a, err, |a| {
            (*sort_out, *in_out, *slot_out) = (a.p[3], a.p[4], a.p[5])
        })
    }
}

pub(crate) unsafe fn sift_r3_gtopk_sort_put(
    sort: *mut c_void,
    in_slot: *mut c_void,
    natts: i32,
    values: *const u64,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_sort_put(
            LOP_GTOPK_SORT,
            1,
            sort,
            in_slot,
            natts,
            values,
            isnull,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_gtopk_sort_perform(
    sort: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = sort;
    unsafe { leaf_op(LOP_TUPLESORT_PERFORM, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_gtopk_sort_next(
    sort: *mut c_void,
    out_slot: *mut c_void,
    vals_out: *mut *const u64,
    nulls_out: *mut *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = sort;
    a.p[1] = out_slot;
    let st = unsafe { leaf_op(LOP_GTOPK_SORT, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *vals_out = a.p[2].cast();
            *nulls_out = a.p[3].cast();
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_gtopk_sort_end(
    sort: *mut c_void,
    in_slot: *mut c_void,
    out_slot: *mut c_void,
) {
    unsafe {
        leaf_q(LQ_GTOPK_SORT_END, sort, in_slot, 0);
        leaf_q(LQ_DROP_SLOT, out_slot, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_topk_run_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    natts_out: *mut i32,
    tmp_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cx.cast();
    a.p[1] = desc;
    a.i[0] = 4; // topk tmp allocset + desc->natts
    let st = unsafe { leaf_op(LOP_MCXT_CREATE, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *tmp_out = a.p[2].cast();
            *natts_out = a.i[1] as i32;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_topk_tmp_release(tmp: *mut HostMemCtx, uses: *mut u32) {
    unsafe { leaf_q(LQ_TOPK_TMP_RELEASE, tmp.cast(), uses.cast(), 0) };
}

pub(crate) unsafe fn sift_r3_topk_having(
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    natts: i32,
    values: *const u64,
    isnull: *const bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_bool(
            LOP_TOPK_HAVING,
            &[
                qual,
                ec,
                slot,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
            ],
            &[],
            &[i64::from(natts)],
            0,
            ok_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_topk_group_next(
    g: *mut CSiftAggGroup,
    values: *mut u64,
    isnull: *mut bool,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_bool(
            LOP_GROUP_LIFECYCLE,
            &[g.cast(), values.cast(), isnull.cast()],
            &[1],
            &[],
            1,
            got_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_topk_cand_keys(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    slot: *const CSiftAggSlot64,
    cslot: *const u64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !cslot.is_null() {
        unsafe { group_compact_key_datums_rs(g, set, cslot, values, isnull, want, err) }
    } else {
        unsafe { group_key_datums_rs(g, set, &(*set).ht, slot, values, isnull, want, err) }
    }
}

pub(crate) unsafe fn sift_r3_topk_agg_datum(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
    mask: u32,
    val_out: *mut u64,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { group_agg_datum_rs(g, a, acc, mask, val_out, isnull_out, err) }
}

pub(crate) unsafe fn sift_r3_topk_compact_each(
    set: *const CAggSet,
    cb: unsafe extern "C" fn(*mut c_void, *const u64),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut at = 0u64;
        loop {
            let slot = sift_rs_compact_next_slot((*set).cmp.cast(), &mut at);
            if slot.is_null() {
                break;
            }
            let mut a = SiftAggLeafArgs::default();
            a.u[0] = 2; // compact_fn(arg, slot)
            a.p[0] = cb as *const () as *mut c_void;
            a.p[1] = arg;
            a.p[2] = slot.cast_mut().cast();
            let st = leaf_op(LOP_GROUP_CALL_CB, &mut a, err);
            if !st.is_ok() {
                return st;
            }
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_topk_cand_whole_fn()
-> unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64 {
    crate::agg::exec::topn::topk_run::sift_rs_topk_cand_whole_cb
}
