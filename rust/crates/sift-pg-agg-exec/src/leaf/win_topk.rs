//! Unified PG leaf wrappers for `two_fold`, `win_partsort`, `group_topk`, and `topn_topk_run`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::vec::CSiftAggSlot64;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::{sift_rs_cells_dist_update, sift_rs_cells_update};
use crate::group::topk::CSiftAggTopKItem;
use crate::two::hash::{sift_rs_two_hash_next, sift_rs_two_hash_probe};
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource, CSiftWinPsSpec, CSiftWinSpillOut};

use crate::leaf::first_cells::sift_r3_datum_copy_in;
use crate::leaf::grp_compact::group_compact_key_datums_rs;
use crate::leaf::grp_rec_out::group_key_datums_rs;
use crate::leaf::{
    LOP_EXEC_PROC_NODE, LOP_GTOPK_CMP, LOP_GTOPK_INIT, LOP_GTOPK_ROW, LOP_GTOPK_SORT,
    LOP_MCXT_CREATE, LOP_PS_INIT_DATUM_COL, LOP_TF_EVAL_EXPR, LOP_TF_PUT_STRVIEW,
    LOP_TF_SLOT_GETATTR, LOP_TOPK_HAVING, LQ_COLLATE_IS_C, LQ_DROP_SLOT, LQ_GTOPK_SORT_END,
    LQ_GTOPK_SSUP_AT, LQ_PS_SPILL_END, LQ_PS_SRC_CLOSE, LQ_SET_OUTER_TUPLE, LQ_TOPK_TMP_RELEASE,
    LQ_WORK_BUDGET, SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- 4. `two_fold` ----

pub unsafe fn sift_r3_tf_put_strview(
    data: *mut c_void,
    r: u16,
    d: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_TF_PUT_STRVIEW,
            &[data],
            &[u64::from(r), d as u64],
            &[],
            err,
        )
    }
}

pub unsafe fn sift_r3_tf_datum_copy(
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

pub unsafe fn sift_r3_tf_flush(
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
        super::direct::try_pg_err(err, || {
            let bs = &mut *bs.cast::<crate::abi::vec::CSiftBatchSel>();
            let n = n;
            bs.mask = [0u64; sift_vec::VEC_WORDS];
            let full = (n / 64) as usize;
            for w in 0..full {
                bs.mask[w] = u64::MAX;
            }
            if (n % 64) != 0 {
                bs.mask[full] = (1u64 << (n % 64)) - 1;
            }
            bs.n_raw = n;
            bs.n_active = n;
            bs.all_active = true;
            bs.has_sel = false;
            crate::host::sift_agg_group_update(group.cast(), bs, keyvec.cast(), argvec.cast());
            crate::pg::externs::MemoryContextReset(bcx.cast());
            let _ =
                crate::abi::pg_leaves::plan_op(11, &[0, crate::abi::pg_leaves::p_u64(econtext)]);
        })
    }
}

pub(crate) unsafe fn eval_fold_expr(
    econtext: *mut c_void,
    scantuple: *mut c_void,
    outertuple: *mut c_void,
    expr: *mut c_void,
    reset_after: bool,
) -> Result<(usize, bool), sift_host::SiftError> {
    let args = SiftAggLeafArgs::new(
        &[econtext, scantuple, outertuple, expr],
        &[u64::from(reset_after)],
        &[],
    );
    // SAFETY: The expression and its input slots belong to the current executor context.
    let [_, datum, null_flag, ..] = unsafe { args.dispatch(LOP_TF_EVAL_EXPR)? }.u;
    Ok((datum as usize, null_flag != 0))
}

pub unsafe fn sift_r3_tf_slot_getattr(
    slot: *mut c_void,
    attno: c_int,
    out_val: *mut usize,
    out_null: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[slot], &[], &[i64::from(attno)]);
    let st = unsafe { leaf_op(LOP_TF_SLOT_GETATTR, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [datum, null_flag, ..] = a.u;
            *out_val = datum as usize;
            *out_null = null_flag != 0;
        }
    }
    st
}

pub unsafe fn sift_r3_tf_set_outer_tuple(econtext: *mut c_void, spine: *mut c_void) {
    unsafe { leaf_q(LQ_SET_OUTER_TUPLE, econtext, spine, 0) };
}

pub unsafe fn sift_r3_tf_merge_dist(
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

pub unsafe fn sift_r3_tf_merge_cells(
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

pub unsafe fn sift_r3_tf_group_finish(group: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::host::sift_agg_group_finish(group.cast());
        })
    }
}

pub unsafe fn sift_r3_tf_alloc_outer_spec(
    spec: *const c_void,
    cx: *mut c_void,
    out_spec: *mut *mut c_void,
    out_aggs: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let result_spec: *mut c_void;
                let result_aggs: *mut c_void;
                let spec = &*spec.cast_mut().cast::<crate::abi::spec::CSiftAggSpec>();
                let os = crate::abi::pg_sys::MemoryContextAlloc(
                    cx.cast(),
                    core::mem::size_of::<crate::abi::spec::CSiftAggSpec>(),
                )
                .cast::<crate::abi::spec::CSiftAggSpec>();
                let naggs = spec.naggs.max(1) as usize;
                let oa = crate::abi::pg_sys::MemoryContextAlloc(
                    cx.cast(),
                    naggs * core::mem::size_of::<crate::abi::spec::CSiftAggCall>(),
                )
                .cast::<crate::abi::spec::CSiftAggCall>();
                ptr::copy_nonoverlapping(spec, os, 1);
                ptr::copy_nonoverlapping(spec.agg, oa, naggs);
                result_spec = os.cast();
                result_aggs = oa.cast();
                (result_spec, result_aggs)
            },
            |(result_spec, result_aggs)| {
                *out_spec = result_spec;
                *out_aggs = result_aggs;
            },
        )
    }
}

pub unsafe fn sift_r3_tf_exec_arm_next(
    arm: *mut c_void,
    out_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[arm], &[], &[]);
    let st = unsafe { leaf_op(LOP_EXEC_PROC_NODE, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, tuple_slot, ..] = a.p;
            *out_slot = tuple_slot
        };
    }
    st
}

pub unsafe fn sift_r3_tf_hash_probe(
    hash: *mut c_void,
    cell: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_two_hash_probe(hash.cast(), cell, err) }
}

pub unsafe fn sift_r3_tf_hash_next(
    hash: *mut c_void,
    out_spine: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_two_hash_next(hash.cast(), out_spine, err) }
}

pub unsafe fn sift_r3_tf_run_raw(
    ist: *mut c_void,
    src: *mut c_void,
    group: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let ist = crate::abi::state::agg_state_tail(ist);
            let src = &*src.cast::<crate::abi::win_topn::CSiftAggScanSrc>();
            let cx = crate::host::sift_mem_allocset_create(
                crate::pg::externs::CurrentMemoryContext.cast(),
                c"sift agg two raw pass".as_ptr(),
            );
            let saved = crate::pg::externs::CurrentMemoryContext;
            crate::pg::externs::CurrentMemoryContext = cx.cast();
            if !ist.star.is_null() {
                crate::host::sift_agg_star_open_raw(ist.star.cast());
            }
            let f: unsafe extern "C" fn(
                *const crate::abi::spec::CSiftAggSpec,
                *mut crate::group::abi::CSiftAggGroup,
                *mut c_void,
                *mut c_void,
                *mut c_void,
                core::ffi::c_int,
                *mut c_void,
                *const c_void,
                *mut crate::abi::spec::CSiftAggScanStats,
                *mut c_void,
            ) = crate::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_run);
            loop {
                f(
                    src.spec,
                    group.cast(),
                    src.heap.cast(),
                    src.index.cast(),
                    keys,
                    nkeys,
                    snap,
                    src.router,
                    &raw mut ist.stats,
                    ist.star,
                );
                crate::pg::externs::MemoryContextReset(cx.cast());
                if ist.star.is_null() || !crate::host::sift_agg_star_next_raw(ist.star.cast()) {
                    break;
                }
            }
            crate::pg::externs::CurrentMemoryContext = saved;
            sift_pg_base::abi::externs::MemoryContextDelete(cx.cast());
        })
    }
}

// ---- 5. `win_partsort`, `group_topk`, `topn_topk_run` ----

pub unsafe fn sift_r3_ps_collate_is_c(collid: u32) -> bool {
    unsafe { leaf_q(LQ_COLLATE_IS_C, ptr::null(), ptr::null(), i64::from(collid)) != 0 }
}

pub unsafe fn sift_r3_ps_varstr_cmp(
    va: *const u8,
    alen: i32,
    vb: *const u8,
    blen: i32,
    collid: u32,
    cmp_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                i64::from(crate::abi::pg_sys::varstr_cmp(
                    va.cast_mut().cast(),
                    i64::from(alen) as core::ffi::c_int,
                    vb.cast_mut().cast(),
                    i64::from(blen) as core::ffi::c_int,
                    collid,
                ))
            },
            |value| *cmp_out = value as i32,
        )
    }
}

pub unsafe fn sift_r3_ps_datum_cmp(
    cmp_fn: *mut c_void,
    collid: u32,
    va: u64,
    vb: u64,
    cmp_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || i64::from(crate::abi::pg_sys::FunctionCall2Coll(cmp_fn, collid, va, vb) as i32),
            |value| *cmp_out = value as i32,
        )
    }
}

pub(crate) unsafe fn datum_column(
    cx: *mut HostMemCtx,
    typid: u32,
) -> Result<(i16, bool, *mut c_void), sift_host::SiftError> {
    // SAFETY: PostgreSQL creates the comparator in the live sort context.
    let args = unsafe {
        SiftAggLeafArgs::new(&[cx.cast()], &[u64::from(typid)], &[])
            .dispatch(LOP_PS_INIT_DATUM_COL)?
    };
    let [length, ..] = args.i;
    let [_, by_value, ..] = args.u;
    let [_, compare, ..] = args.p;
    Ok((length as i16, by_value != 0, compare))
}

pub unsafe fn sift_r3_ps_src_next(
    s: *mut CSiftAggSource,
    out: *mut CSiftAggBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let next_fn: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool =
                    *s.cast::<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>();
                u64::from(next_fn(s.cast::<c_void>(), out.cast::<c_void>()))
            },
            |got| *got_out = got != 0,
        )
    }
}

pub unsafe fn sift_r3_ps_src_close(s: *mut CSiftAggSource) {
    unsafe { leaf_q(LQ_PS_SRC_CLOSE, s.cast(), ptr::null(), 0) };
}

pub unsafe fn sift_r3_ps_spill_begin(
    cx: *mut HostMemCtx,
    spec: *const CSiftWinPsSpec,
    max_bytes: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                crate::win::spill_run::sift_win_spill_begin(
                    cx.cast(),
                    spec.cast_mut().cast(),
                    max_bytes,
                )
                .cast()
            },
            |value| *out = value,
        )
    }
}

pub unsafe fn sift_r3_ps_spill_put(
    sp: *mut c_void,
    tag: u64,
    state: *const u8,
    cell: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            crate::win::spill_run::sift_win_spill_put(sp.cast(), tag, state, cell.cast()),
            err,
        )
    }
}

pub unsafe fn sift_r3_ps_spill_sort(sp: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::win::spill_run::sift_win_spill_sort(sp.cast());
        })
    }
}

pub unsafe fn sift_r3_ps_spill_read(
    sp: *mut c_void,
    m: u16,
    out: *mut CSiftWinSpillOut,
    got_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::win::spill_run::sift_win_spill_read(sp.cast(), m, out.cast()),
            |got| *got_out = got,
        )
    }
}

pub unsafe fn sift_r3_ps_spill_end(sp: *mut c_void) {
    unsafe { leaf_q(LQ_PS_SPILL_END, sp, ptr::null(), 0) };
}

unsafe extern "C" {
    pub fn sift_r3_ps_vtable(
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
}

pub unsafe fn sift_r3_gtopk_work_budget() -> u64 {
    unsafe { leaf_q(LQ_WORK_BUDGET, ptr::null(), ptr::null(), 0) }
}

pub unsafe fn sift_r3_gtopk_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    nitems: i32,
    items: *const CSiftAggTopKItem,
) -> Result<(i32, *mut c_void), SiftError> {
    let args = SiftAggLeafArgs::new(
        &[cx.cast(), desc, items.cast_mut().cast()],
        &[],
        &[i64::from(nitems)],
    );
    let a = unsafe { args.dispatch(LOP_GTOPK_INIT)? };
    let [_, attributes, ..] = a.i;
    let [_, _, _, support, ..] = a.p;
    Ok((attributes as i32, support))
}

pub unsafe fn sift_r3_gtopk_ssup_at(ssup: *mut c_void, i: i32) -> *mut c_void {
    unsafe { leaf_q(LQ_GTOPK_SSUP_AT, ssup, ptr::null(), i64::from(i)) as usize as *mut c_void }
}

pub unsafe fn sift_r3_gtopk_cmp_item(
    ssup: *mut c_void,
    i: i32,
    va: u64,
    a_null: bool,
    vb: u64,
    b_null: bool,
) -> Result<i32, SiftError> {
    let args = SiftAggLeafArgs::new(
        &[ssup],
        &[0, va, u64::from(a_null), vb, u64::from(b_null)],
        &[i64::from(i)],
    );
    let [_, cmp, ..] = unsafe { args.dispatch(LOP_GTOPK_CMP)? }.i;
    Ok(cmp as i32)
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
        crate::leaf::leaf_output(
            LOP_GTOPK_CMP,
            &[cb, ctx, order],
            &[sub_op, worst, u64::from(worst_null)],
            &[i64::from(i)],
            cmp_out,
            err,
            |args| {
                let [_, value, ..] = args.i;
                value as i32
            },
        )
    }
}

pub unsafe fn sift_r3_gtopk_call_compare(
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

pub unsafe fn sift_r3_gtopk_call_value_cmp(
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

pub unsafe fn sift_r3_gtopk_row_bytes(
    desc: *mut c_void,
    values: *const u64,
    isnull: *const bool,
) -> Result<u64, SiftError> {
    let args = SiftAggLeafArgs::new(
        &[desc, values.cast_mut().cast(), isnull.cast_mut().cast()],
        &[0],
        &[],
    );
    let [_, size, ..] = unsafe { args.dispatch(LOP_GTOPK_ROW)? }.u;
    Ok(size)
}

pub unsafe fn sift_r3_gtopk_pack_row(
    desc: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    dst_values: *mut u64,
    dst_isnull: *mut bool,
    vbuf: *mut u8,
) -> Result<(), SiftError> {
    let args = SiftAggLeafArgs::new(
        &[
            desc,
            values.cast_mut().cast(),
            isnull.cast_mut().cast(),
            dst_values.cast(),
            dst_isnull.cast(),
            vbuf.cast(),
        ],
        &[1],
        &[],
    );
    unsafe {
        args.dispatch(LOP_GTOPK_ROW)?;
    }
    Ok(())
}

pub unsafe fn sift_r3_gtopk_sort_begin(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    nitems: i32,
    items: *const CSiftAggTopKItem,
    k: u32,
    ties: bool,
) -> Result<(*mut c_void, *mut c_void, *mut c_void), SiftError> {
    let args = SiftAggLeafArgs::new(
        &[cx.cast(), desc, items.cast_mut().cast()],
        &[0, u64::from(k), u64::from(ties)],
        &[i64::from(nitems)],
    );
    let [_, _, _, sort, input, output, ..] = unsafe { args.dispatch(LOP_GTOPK_SORT)? }.p;
    Ok((sort, input, output))
}

pub unsafe fn sift_r3_gtopk_sort_put(
    sort: *mut c_void,
    in_slot: *mut c_void,
    natts: i32,
    values: *const u64,
    isnull: *const bool,
) -> Result<(), SiftError> {
    let args = SiftAggLeafArgs::new(
        &[
            sort,
            in_slot,
            values.cast_mut().cast(),
            isnull.cast_mut().cast(),
        ],
        &[1],
        &[i64::from(natts)],
    );
    unsafe {
        args.dispatch(LOP_GTOPK_SORT)?;
    }
    Ok(())
}

pub unsafe fn sift_r3_gtopk_sort_next(
    sort: *mut c_void,
    out_slot: *mut c_void,
) -> Result<(*const u64, *const bool), SiftError> {
    let args = SiftAggLeafArgs::new(&[sort, out_slot], &[2], &[]);
    let [_, _, values, nulls, ..] = unsafe { args.dispatch(LOP_GTOPK_SORT)? }.p;
    Ok((values.cast(), nulls.cast()))
}

pub unsafe fn sift_r3_gtopk_sort_end(
    sort: *mut c_void,
    in_slot: *mut c_void,
    out_slot: *mut c_void,
) {
    unsafe {
        leaf_q(LQ_GTOPK_SORT_END, sort, in_slot, 0);
        leaf_q(LQ_DROP_SLOT, out_slot, ptr::null(), 0);
    }
}

pub unsafe fn sift_r3_topk_run_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut c_void,
) -> Result<(i32, *mut HostMemCtx), SiftError> {
    let args = SiftAggLeafArgs::new(&[cx.cast(), desc], &[], &[4]);
    let a = unsafe { args.dispatch(LOP_MCXT_CREATE)? };
    let [_, _, context, ..] = a.p;
    let [_, natts, ..] = a.i;
    Ok((natts as i32, context.cast()))
}

pub unsafe fn sift_r3_topk_tmp_release(tmp: *mut HostMemCtx, uses: *mut u32) {
    unsafe { leaf_q(LQ_TOPK_TMP_RELEASE, tmp.cast(), uses.cast(), 0) };
}

pub unsafe fn sift_r3_topk_having(
    qual: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    natts: i32,
    values: *const u64,
    isnull: *const bool,
) -> Result<bool, SiftError> {
    let args = SiftAggLeafArgs::new(
        &[
            qual,
            ec,
            slot,
            values.cast_mut().cast(),
            isnull.cast_mut().cast(),
        ],
        &[],
        &[i64::from(natts)],
    );
    let [ok, ..] = unsafe { args.dispatch(LOP_TOPK_HAVING)? }.u;
    Ok(ok != 0)
}

pub unsafe fn sift_r3_topk_cand_keys(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    slot: *const CSiftAggSlot64,
    cslot: *const u64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), SiftError> {
    // SAFETY: Exactly one of the compact and salted slots supplies this candidate.
    unsafe {
        if !cslot.is_null() {
            group_compact_key_datums_rs(g, set, cslot, values, isnull, want)
        } else {
            group_key_datums_rs(g, set, &(*set).ht, slot, values, isnull, want)
        }
    }
}
