use crate::abi::agg::CAggAcc;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel, CSiftSaltedHT};
use crate::first::exec::{
    CSiftAggFirst, CSiftAggFirstKeys, sift_rs_agg_first_new, sift_rs_agg_first_next,
    sift_rs_agg_first_offer,
};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::{
    SiftRsCellsDistUpdateArgs, SiftRsCellsUpdateArgs, sift_rs_cells_dist_update,
    sift_rs_cells_update,
};
use crate::group::dist::sift_rs_group_dist_init;
use crate::group::fast::{CSiftWideBatch, str_batch_upsert, wide_batch_init};
use crate::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
use crate::group::topk::{
    CSiftAggTopKItem, CSiftGTopK, sift_rs_gtopk_finish, sift_rs_gtopk_new, sift_rs_gtopk_next,
    sift_rs_gtopk_put,
};
use crate::leaf::grp_compact::{
    group_sets_settle_rs, sift_rs_group_compact_any, sift_rs_group_compact_batch_run,
    sift_rs_group_compact_next, sift_rs_group_gid_fold_slice_run,
};
use crate::leaf::grp_rec_out::{
    SiftRsGroupKeyDatumsArgs, sift_rs_group_agg_datum, sift_rs_group_bulk_any,
    sift_rs_group_bulk_next, sift_rs_group_bulk_settle, sift_rs_group_fold_rec,
    sift_rs_group_ht_any, sift_rs_group_key_datums, sift_rs_group_raise_overflow,
    sift_rs_group_tlht_next,
};
use crate::pipe::stream_step::{
    CSiftStreamBatch, CSiftStreamExec, CSiftStreamGroup, CSiftStreamRow, SiftRsStreamInitArgs,
    sift_rs_stream_add_source, sift_rs_stream_init, sift_rs_stream_step,
};
use crate::scan::vet::{
    CSiftAggVet, SiftRsAggTidMaskArgs, SiftRsAggVetMaskArgs, sift_rs_agg_tid_mask,
    sift_rs_agg_vet_mask,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::rows::{
    CSiftAggRows, sift_rs_agg_rows_finish, sift_rs_agg_rows_new, sift_rs_agg_rows_next,
    sift_rs_agg_rows_put, sift_rs_agg_rows_put_raw, sift_rs_agg_rows_skip, sift_rs_agg_rows_update,
};
use crate::topn::topk_run::{
    CSiftAggTopKRun, sift_rs_topk_run_finish, sift_rs_topk_run_new, sift_rs_topk_run_next,
    sift_rs_topk_run_offer_groups,
};
use crate::two::fold::{TwoFold, sift_rs_two_fold_finish, sift_rs_two_fold_outer_spec};
use crate::two::hash::{CTwoHash, sift_rs_two_hash_next, sift_rs_two_hash_probe};
use crate::win::stream_abi::{CSiftWindowExec, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn};
use crate::win::stream_step::{SiftRsWindowCreateArgs, sift_rs_window_create, sift_rs_window_step};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::handles::{ExprState, SiftAggSpec, SiftTwoExtPlan};
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe fn group_dist_init(g: *mut CSiftAggGroup) {
    unsafe { pg_global::call(|eb| sift_rs_group_dist_init(g, eb)) };
}
pub unsafe fn sift_agg_first_new(
    cx: *mut HostMemCtx,
    td: *mut sift_abi::PgTupleDesc,
    keys: *const CSiftAggFirstKeys,
    budget: u64,
) -> *mut CSiftAggFirst {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| sift_rs_agg_first_new(cx, td.cast(), keys, budget, &raw mut out, eb));
    }
    out
}
pub unsafe fn sift_agg_first_offer(f: *mut CSiftAggFirst, sl: *mut c_void) {
    unsafe { pg_global::call(|eb| sift_rs_agg_first_offer(f, sl.cast(), eb)) };
}
pub unsafe fn sift_agg_first_next(f: *mut CSiftAggFirst, sl: *mut c_void) -> bool {
    let mut got = false;
    unsafe {
        pg_global::call(|eb| sift_rs_agg_first_next(f, sl.cast(), &raw mut got, eb));
    }
    got
}
pub unsafe extern "C" fn sift_agg_group_merge_cells(
    g: *mut CSiftAggGroup,
    kv: *const *mut CSiftVec,
    acc: *const CAggAcc,
    n: u16,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_cells_update(SiftRsCellsUpdateArgs {
                g,
                bs_in: ptr::null(),
                all_n: n,
                use_all_rows: true,
                keyvec: kv,
                argvec: ptr::null(),
                acc,
                eval_fclause_mask: 0,
                agg_mode: ptr::null(),
                err: eb,
            })
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_update_cells(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const CAggAcc,
) {
    let fm = if av.is_null() { 0 } else { u64::MAX };
    unsafe {
        pg_global::call(|eb| {
            sift_rs_cells_update(SiftRsCellsUpdateArgs {
                g,
                bs_in: bs,
                all_n: 0,
                use_all_rows: false,
                keyvec: kv,
                argvec: av,
                acc,
                eval_fclause_mask: fm,
                agg_mode: ptr::null(),
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_agg_group_update_cells_prov(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const CAggAcc,
    fm: u64,
    am: *const u8,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_cells_update(SiftRsCellsUpdateArgs {
                g,
                bs_in: bs,
                all_n: 0,
                use_all_rows: false,
                keyvec: kv,
                argvec: av,
                acc,
                eval_fclause_mask: fm,
                agg_mode: am,
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_agg_group_merge_dist(
    g: *mut CSiftAggGroup,
    agg: c_int,
    kv: *const *mut CSiftVec,
    arg: *mut CSiftVec,
    n: u16,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_cells_dist_update(SiftRsCellsDistUpdateArgs {
                g,
                aggs_ptr: &raw const agg,
                naggs: 1,
                bs_in: ptr::null(),
                all_n: n,
                use_all_rows: true,
                keyvec: kv,
                argvec_in: ptr::null(),
                single_dist_arg: arg,
                eval_fclause_mask: 0,
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_agg_group_update_dist_cells(
    g: *mut CSiftAggGroup,
    agg: c_int,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    flt: bool,
) {
    let fm = if flt { u64::MAX } else { 0 };
    unsafe { sift_agg_group_update_dist_cells_prov(g, agg, bs, kv, av, fm) }
}
pub unsafe extern "C" fn sift_agg_group_update_dist_cells_prov(
    g: *mut CSiftAggGroup,
    agg: c_int,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    fm: u64,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_cells_dist_update(SiftRsCellsDistUpdateArgs {
                g,
                aggs_ptr: &raw const agg,
                naggs: 1,
                bs_in: bs,
                all_n: 0,
                use_all_rows: false,
                keyvec: kv,
                argvec_in: av,
                single_dist_arg: ptr::null_mut(),
                eval_fclause_mask: fm,
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_agg_group_update_dist_batch(
    g: *mut CSiftAggGroup,
    aggs: *const c_int,
    na: c_int,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    flt: bool,
) {
    let fm = if flt { u64::MAX } else { 0 };
    unsafe {
        pg_global::call(|eb| {
            sift_rs_cells_dist_update(SiftRsCellsDistUpdateArgs {
                g,
                aggs_ptr: aggs,
                naggs: na,
                bs_in: bs,
                all_n: 0,
                use_all_rows: false,
                keyvec: kv,
                argvec_in: av,
                single_dist_arg: ptr::null_mut(),
                eval_fclause_mask: fm,
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_window_create(
    cx: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
    next: Option<WinNextFn>,
    skip: Option<WinSkipFn>,
    src: *mut u8,
    emit: Option<WinEmitFn>,
    emit_arg: *mut c_void,
) -> *mut CSiftWindowExec {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            sift_rs_window_create(SiftRsWindowCreateArgs {
                cxt: cx,
                spec,
                max_bytes,
                next,
                skip,
                src: src.cast(),
                emit,
                emit_arg,
                out: &raw mut out,
                err: eb,
            })
        });
    }
    out
}
pub unsafe extern "C" fn sift_window_step(w: *mut CSiftWindowExec) -> bool {
    let mut emitted = false;
    unsafe {
        pg_global::call(|eb| sift_rs_window_step(&mut *w, &raw mut emitted, eb));
    }
    emitted
}
pub unsafe extern "C" fn sift_gtopk_new(
    cx: *mut HostMemCtx,
    k: u32,
    td: *mut sift_abi::PgTupleDesc,
    nitems: c_int,
    items: *const CSiftAggTopKItem,
    ties: bool,
) -> *mut CSiftGTopK {
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            sift_rs_gtopk_new(cx, k, td.cast(), nitems, items, ties)
        })
    }
}
pub unsafe extern "C" fn sift_gtopk_put(t: *mut CSiftGTopK, v: *const u64, n: *const bool) {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_put(&mut *t, v, n)) }
}
pub unsafe extern "C" fn sift_gtopk_finish(t: *mut CSiftGTopK) {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_finish(&mut *t)) }
}
pub unsafe extern "C" fn sift_gtopk_next(
    t: *mut CSiftGTopK,
    v: *mut *const u64,
    n: *mut *const bool,
) -> bool {
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            let Some((values, nulls)) = sift_rs_gtopk_next(t)? else {
                return Ok(false);
            };
            *v = values;
            *n = nulls;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_agg_topk_run_new(
    cx: *mut HostMemCtx,
    sp: *const CSiftAggSpec,
    td: *mut sift_abi::PgTupleDesc,
) -> *mut CSiftAggTopKRun {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_topk_run_new(cx, sp, td.cast())) }
}
pub unsafe extern "C" fn sift_agg_topk_run_next(
    r: *mut CSiftAggTopKRun,
    v: *mut u64,
    n: *mut bool,
) -> bool {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_topk_run_next(r, v, n)) }
}
pub unsafe extern "C" fn sift_agg_topk_run_groups(
    r: *mut CSiftAggTopKRun,
    g: *mut CSiftAggGroup,
    q: *mut ExprState,
    ec: *mut sift_abi::PgExprContext,
    sl: *mut sift_abi::HostSlot,
) {
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            sift_rs_topk_run_offer_groups(r, g, q.cast(), ec.cast(), sl.cast())?;
            sift_rs_topk_run_finish(r)
        })
    }
}
pub unsafe extern "C" fn sift_agg_rows_new(
    cx: *mut HostMemCtx,
    sp: *const CSiftAggSpec,
) -> *mut CSiftAggRows {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| sift_rs_agg_rows_new(cx, sp, &raw mut out, eb));
    }
    out
}
pub unsafe extern "C" fn sift_agg_rows_put(
    r: *mut CSiftAggRows,
    v: *const u64,
    n: *const bool,
    tid: u64,
) {
    unsafe { pg_global::call(|eb| sift_rs_agg_rows_put(r, v, n, tid, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_update(
    r: *mut CSiftAggRows,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    tid: *const u64,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_agg_rows_update(r, bs, kv, tid, eb));
    }
}
pub unsafe extern "C" fn sift_agg_rows_put_raw(
    r: *mut CSiftAggRows,
    iv: *const i64,
    s: *const *const c_char,
    sl: *const u32,
    n: *const bool,
    tid: u64,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_agg_rows_put_raw(r, iv, s.cast(), sl, n, tid, eb));
    }
}
pub unsafe extern "C" fn sift_agg_rows_finish(r: *mut CSiftAggRows) {
    unsafe { pg_global::call(|eb| sift_rs_agg_rows_finish(&mut *r, eb)) };
}
pub unsafe extern "C" fn sift_agg_rows_next(
    r: *mut CSiftAggRows,
    sr: *mut u32,
    tid: *mut u64,
) -> bool {
    let mut got = false;
    unsafe {
        pg_global::call(|eb| sift_rs_agg_rows_next(&mut *r, sr, tid, &raw mut got, eb));
    }
    got
}
pub unsafe fn sift_agg_rows_skip(r: *mut CSiftAggRows, n: i64) {
    unsafe { pg_global::call(|eb| sift_rs_agg_rows_skip(&mut *r, n, eb)) };
}
pub unsafe extern "C" fn sift_two_hash_probe(h: *mut CTwoHash, cell: *mut sift_abi::HostSlot) {
    unsafe { pg_global::call(|eb| sift_rs_two_hash_probe(h, cell.cast(), eb)) };
}
pub unsafe extern "C" fn sift_two_hash_next(h: *mut CTwoHash) -> *mut sift_abi::HostSlot {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| sift_rs_two_hash_next(h, &raw mut out, eb));
    }
    out.cast()
}
pub unsafe fn sift_two_fold_finish(f: *mut TwoFold) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| sift_rs_two_fold_finish(f, &raw mut out, eb));
    }
    out
}
pub unsafe extern "C" fn sift_two_fold_outer_spec(
    spec: *const SiftAggSpec,
    plan: *const SiftTwoExtPlan,
    left_spine: bool,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut SiftAggSpec {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            sift_rs_two_fold_outer_spec(spec.cast(), plan.cast(), left_spine, cx, &raw mut out, eb)
        });
    }
    out.cast()
}
pub unsafe fn sift_two_run_raw(
    ist: *mut c_void,
    sr: *mut c_void,
    g: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        pg_global::call(|eb| {
            crate::leaf::sift_r3_tf_run_raw(
                ist.cast(),
                sr.cast(),
                g.cast(),
                keys.cast(),
                nkeys,
                snap,
                eb,
            )
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_init(
    se: *mut CSiftStreamExec,
    nk: c_int,
    nv: c_int,
    descending: bool,
    rows_mode: bool,
    offset: u64,
    limit: u64,
    eg: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup)>,
    er: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow)>,
    arg: *mut c_void,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_stream_init(SiftRsStreamInitArgs {
                se,
                nkeys: nk,
                nvals: nv,
                descending,
                rows_mode,
                offset,
                limit,
                emit_group: eg,
                emit_row: er,
                arg,
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_stream_add_source(
    se: *mut CSiftStreamExec,
    nx: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool>,
    sr: *mut c_void,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_stream_add_source(se, nx, sr.cast(), eb));
    }
}
pub unsafe fn sift_stream_step(se: *mut CSiftStreamExec) -> bool {
    let mut more = false;
    unsafe {
        pg_global::call(|eb| sift_rs_stream_step(&mut *se, &raw mut more, eb));
    }
    more
}
pub unsafe extern "C" fn sift_agg_vet_mask(
    v: *mut CSiftAggVet,
    tid: *const u64,
    off: c_int,
    why: u32,
    n: c_int,
    bs: *mut CSiftBatchSel,
) -> u16 {
    let mut active = 0u16;
    unsafe {
        pg_global::call(|eb| {
            sift_rs_agg_vet_mask(SiftRsAggVetMaskArgs {
                v,
                tid,
                off,
                why,
                n,
                bs,
                active_out: &raw mut active,
                err: eb,
            })
        });
    }
    active
}
pub unsafe extern "C" fn sift_agg_tid_mask(
    v: *mut CSiftAggVet,
    lo: u64,
    hi: u64,
    tid: *const u64,
    off: c_int,
    n: c_int,
    bs: *mut CSiftBatchSel,
) -> u16 {
    let mut active = 0u16;
    unsafe {
        pg_global::call(|eb| {
            sift_rs_agg_tid_mask(SiftRsAggTidMaskArgs {
                v,
                lo,
                hi,
                tid,
                off,
                n,
                bs,
                active_out: &raw mut active,
                err: eb,
            })
        });
    }
    active
}
pub unsafe fn sift_wide_batch_init(wb: *mut CSiftWideBatch, cx: *mut HostMemCtx, rows: u16) {
    unsafe { crate::common::pg_run_void(|| wide_batch_init(wb, cx, rows)) };
}
pub unsafe fn sift_str_batch_upsert(
    ht: *mut CSiftSaltedHT,
    kv: *const CSiftVec,
    sl: *const u16,
    n: u16,
    h: *mut u64,
    s: *mut *mut CSiftAggSlot64,
) {
    unsafe { crate::common::pg_run_void(|| str_batch_upsert(ht, &*kv, sl, n, h, s)) };
}
pub unsafe fn group_sets_settle(g: *mut CSiftAggGroup) {
    unsafe { crate::common::pg_run_void(|| group_sets_settle_rs(g)) };
}
pub unsafe fn group_compact_batch(
    g: *mut CSiftAggGroup,
    s: *mut CAggSet,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) -> bool {
    let mut handled = false;
    unsafe {
        pg_global::call(|eb| {
            sift_rs_group_compact_batch_run(g, s, bs, kv, av, &raw mut handled, eb)
        });
    }
    handled
}
pub unsafe fn group_gid_fold_slice(
    g: *mut CSiftAggGroup,
    s: *mut CAggSet,
    n: u16,
    av: *const *mut CSiftVec,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_group_gid_fold_slice_run(g, s, n, av, eb));
    }
}
pub unsafe extern "C" fn group_compact_any(
    g: *const CSiftAggGroup,
    s: *const CAggSet,
    fn_cb: *mut c_void,
) -> bool {
    let mut found = false;
    unsafe {
        pg_global::call(|eb| sift_rs_group_compact_any(g, s, fn_cb, &raw mut found, eb));
    }
    found
}
pub unsafe fn group_compact_next(
    g: *mut CSiftAggGroup,
    s: *mut CAggSet,
    v: *mut u64,
    n: *mut bool,
) -> *const CAggAcc {
    let mut acc = ptr::null();
    unsafe {
        pg_global::call(|eb| sift_rs_group_compact_next(g, s, v, n, &raw mut acc, eb));
    }
    acc
}
pub unsafe fn group_tlht_next(
    g: *mut CSiftAggGroup,
    s: *mut CAggSet,
    v: *mut u64,
    n: *mut bool,
) -> *const CAggAcc {
    let mut acc = ptr::null();
    unsafe {
        pg_global::call(|eb| sift_rs_group_tlht_next(g, s, v, n, &raw mut acc, eb));
    }
    acc
}
pub unsafe fn group_bulk_settle(g: *mut CSiftAggGroup) {
    unsafe { pg_global::call(|eb| sift_rs_group_bulk_settle(g, eb)) };
}
pub unsafe fn group_bulk_next(g: *mut CSiftAggGroup, v: *mut u64, n: *mut bool) -> bool {
    let mut got = false;
    unsafe {
        pg_global::call(|eb| sift_rs_group_bulk_next(g, v, n, &raw mut got, eb));
    }
    got
}
pub unsafe extern "C" fn group_bulk_any(g: *const CSiftAggGroup, fn_cb: *mut c_void) -> bool {
    let mut found = false;
    unsafe {
        pg_global::call(|eb| sift_rs_group_bulk_any(g, fn_cb, &raw mut found, eb));
    }
    found
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_fold_rec(
    g: *mut CSiftAggGroup,
    k: *const i64,
    s: *const CSiftAggStrIn,
    kn: u64,
    a: *const CSiftAggAccIn,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_group_fold_rec(g, k, s, kn, a, eb));
    }
}
pub unsafe fn group_key_datums(
    g: *const CSiftAggGroup,
    s: *const CAggSet,
    ht: *const CSiftSaltedHT,
    sl: *const CSiftAggSlot64,
    v: *mut u64,
    n: *mut bool,
    want: u32,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_group_key_datums(SiftRsGroupKeyDatumsArgs {
                g,
                set: s,
                ht,
                s: &*sl,
                values: v,
                isnull: n,
                want,
                err: eb,
            })
        });
    }
}
pub unsafe extern "C" fn group_ht_any(
    g: *const CSiftAggGroup,
    m: u32,
    ht: *const CSiftSaltedHT,
    fn_cb: *mut c_void,
) -> bool {
    let mut found = false;
    unsafe {
        pg_global::call(|eb| sift_rs_group_ht_any(g, m, ht, fn_cb, &raw mut found, eb));
    }
    found
}
pub unsafe fn group_agg_datum(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
    m: u32,
    isn: *mut bool,
) -> u64 {
    let mut d = 0u64;
    unsafe {
        pg_global::call(|eb| sift_rs_group_agg_datum(g, a, acc, m, &raw mut d, isn, eb));
    }
    d
}
pub unsafe extern "C" fn group_raise_overflow(
    g: *const CSiftAggGroup,
    m: u32,
    acc: *const CAggAcc,
) -> bool {
    unsafe {
        pg_global::call(|eb| sift_rs_group_raise_overflow(g, m, acc, eb));
    }
    false
}
