use crate::abi::agg::CAggAcc;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::CSiftBatchSel;
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::first::exec::{
    CSiftAggFirst, CSiftAggFirstKeys, sift_rs_agg_first_new, sift_rs_agg_first_next,
    sift_rs_agg_first_offer,
};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::{sift_rs_cells_dist_update, sift_rs_cells_update};
use crate::group::dist::sift_rs_group_dist_init;
use crate::group::fast::{
    CSiftWideBatch, str_batch_upsert, wide_batch_build, wide_batch_init, wide_batch_upsert,
    wide_dict_upsert,
};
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
    sift_rs_group_agg_datum, sift_rs_group_bulk_any, sift_rs_group_bulk_next,
    sift_rs_group_bulk_settle, sift_rs_group_fold_rec, sift_rs_group_ht_any,
    sift_rs_group_key_datums, sift_rs_group_raise_overflow, sift_rs_group_tlht_next,
};
use crate::pipe::stream_step::{
    CSiftStreamBatch, CSiftStreamExec, CSiftStreamGroup, CSiftStreamRow, sift_rs_stream_add_source,
    sift_rs_stream_init, sift_rs_stream_step,
};
use crate::scan::vet::{CSiftAggVet, sift_rs_agg_tid_mask, sift_rs_agg_vet_mask};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::rows::{
    CSiftAggRows, sift_rs_agg_rows_finish, sift_rs_agg_rows_new, sift_rs_agg_rows_next,
    sift_rs_agg_rows_put, sift_rs_agg_rows_put_raw, sift_rs_agg_rows_skip, sift_rs_agg_rows_update,
};
use crate::topn::topk_run::{
    CSiftAggTopKRun, sift_rs_topk_run_finish, sift_rs_topk_run_new, sift_rs_topk_run_next,
    sift_rs_topk_run_offer_groups,
};
use crate::two::fold::{
    TwoFold, sift_rs_two_fold_finish, sift_rs_two_fold_outer_spec, sift_rs_two_run_raw,
};
use crate::two::hash::{CTwoHash, sift_rs_two_hash_next, sift_rs_two_hash_probe};
use crate::win::stream_abi::{CSiftWindowExec, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn};
use crate::win::stream_step::{sift_rs_window_create, sift_rs_window_step};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::pg::frame::pg_rs_call;
pub unsafe fn group_dist_init(g: *mut CSiftAggGroup) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_group_dist_init(g, eb)) };
}
pub unsafe fn sift_agg_first_new(
    cx: *mut HostMemCtx,
    td: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    budget: u64,
) -> *mut CSiftAggFirst {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_first_new(cx, td.cast(), keys, budget, &raw mut out, eb)
        });
    }
    out
}
pub unsafe fn sift_agg_first_offer(f: *mut CSiftAggFirst, sl: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_agg_first_offer(f, sl, eb)) };
}
pub unsafe fn sift_agg_first_next(f: *mut CSiftAggFirst, sl: *mut c_void) -> bool {
    let mut got = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_first_next(f, sl, &raw mut got, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cells_update(
                g,
                ptr::null(),
                n,
                true,
                kv,
                ptr::null(),
                acc,
                0,
                ptr::null(),
                eb,
            )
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cells_update(g, bs, 0, false, kv, av, acc, fm, ptr::null(), eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cells_update(g, bs, 0, false, kv, av, acc, fm, am, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cells_dist_update(
                g,
                &raw const agg,
                1,
                ptr::null(),
                n,
                true,
                kv,
                ptr::null(),
                arg,
                0,
                eb,
            )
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
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cells_dist_update(
                g,
                &raw const agg,
                1,
                bs,
                0,
                false,
                kv,
                av,
                ptr::null_mut(),
                fm,
                eb,
            )
        });
    }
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cells_dist_update(
                g,
                &raw const agg,
                1,
                bs,
                0,
                false,
                kv,
                av,
                ptr::null_mut(),
                fm,
                eb,
            )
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cells_dist_update(g, aggs, na, bs, 0, false, kv, av, ptr::null_mut(), fm, eb)
        });
    }
}
pub unsafe extern "C" fn sift_window_create(
    cx: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
    next: Option<WinNextFn>,
    skip: Option<WinSkipFn>,
    src: *mut c_void,
    emit: Option<WinEmitFn>,
    emit_arg: *mut c_void,
) -> *mut CSiftWindowExec {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_window_create(
                cx,
                spec,
                max_bytes,
                next,
                skip,
                src,
                emit,
                emit_arg,
                &raw mut out,
                eb,
            )
        });
    }
    out
}
pub unsafe extern "C" fn sift_window_step(w: *mut CSiftWindowExec) -> bool {
    let mut emitted = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_window_step(w, &raw mut emitted, eb)
        });
    }
    emitted
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gtopk_new(
    cx: *mut HostMemCtx,
    k: u32,
    td: *mut c_void,
    nitems: c_int,
    items: *const CSiftAggTopKItem,
    ties: bool,
) -> *mut CSiftGTopK {
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_new(cx, k, td, nitems, items, ties))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gtopk_put(t: *mut CSiftGTopK, v: *const u64, n: *const bool) {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_put(t, v, n)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gtopk_finish(t: *mut CSiftGTopK) {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_finish(t)) }
}
#[unsafe(no_mangle)]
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
    td: *mut c_void,
) -> *mut CSiftAggTopKRun {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_topk_run_new(cx, sp, td)) }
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
    q: *mut c_void,
    ec: *mut c_void,
    sl: *mut c_void,
) {
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            sift_rs_topk_run_offer_groups(r, g, q, ec, sl)?;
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_rows_new(cx, sp, &raw mut out, eb)
        });
    }
    out
}
pub unsafe extern "C" fn sift_agg_rows_put(
    r: *mut CSiftAggRows,
    v: *const u64,
    n: *const bool,
    tid: u64,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_agg_rows_put(r, v, n, tid, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_update(
    r: *mut CSiftAggRows,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    tid: *const u64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_rows_update(r, bs, kv, tid, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_rows_put_raw(r, iv, s.cast(), sl, n, tid, eb)
        });
    }
}
pub unsafe extern "C" fn sift_agg_rows_finish(r: *mut CSiftAggRows) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_agg_rows_finish(r, eb)) };
}
pub unsafe extern "C" fn sift_agg_rows_next(
    r: *mut CSiftAggRows,
    sr: *mut u32,
    tid: *mut u64,
) -> bool {
    let mut got = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_rows_next(r, sr, tid, &raw mut got, eb)
        });
    }
    got
}
pub unsafe fn sift_agg_rows_skip(r: *mut CSiftAggRows, n: i64) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_agg_rows_skip(r, n, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_probe(h: *mut CTwoHash, cell: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_two_hash_probe(h, cell, eb)) };
}
pub unsafe extern "C" fn sift_two_hash_next(h: *mut CTwoHash) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_two_hash_next(h, &raw mut out, eb)
        });
    }
    out
}
pub unsafe fn sift_two_fold_finish(f: *mut TwoFold) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_two_fold_finish(f, &raw mut out, eb)
        });
    }
    out
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_fold_outer_spec(
    spec: *const c_void,
    plan: *const c_void,
    left_spine: bool,
    cx: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_two_fold_outer_spec(spec, plan, left_spine, cx, &raw mut out, eb)
        });
    }
    out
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_two_run_raw(ist, sr, g, keys, nkeys, snap, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_stream_init(
                se, nk, nv, descending, rows_mode, offset, limit, eg, er, arg, eb,
            )
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_add_source(
    se: *mut CSiftStreamExec,
    nx: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool>,
    sr: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_stream_add_source(se, nx, sr, eb)
        });
    }
}
pub unsafe fn sift_stream_step(se: *mut CSiftStreamExec) -> bool {
    let mut more = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_stream_step(se, &raw mut more, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_vet_mask(v, tid, off, why, n, bs, &raw mut active, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_agg_tid_mask(v, lo, hi, tid, off, n, bs, &raw mut active, eb)
        });
    }
    active
}
pub unsafe fn sift_wide_batch_init(wb: *mut CSiftWideBatch, cx: *mut HostMemCtx, rows: u16) {
    unsafe { crate::common::pg_run_void(|| wide_batch_init(wb, cx, rows)) };
}
pub unsafe fn sift_wide_batch_build(
    wb: *mut CSiftWideBatch,
    ki: *const c_int,
    nk: c_int,
    kv: *const *mut CSiftVec,
    sl: *const u16,
    n: u16,
) {
    unsafe { crate::common::pg_run_void(|| wide_batch_build(wb, ki, nk, kv, sl, n)) };
}
pub unsafe fn sift_wide_batch_upsert(
    ht: *mut CSiftSaltedHT,
    wb: *const CSiftWideBatch,
    n: u16,
    sl: *mut *mut CSiftAggSlot64,
) {
    unsafe { crate::common::pg_run_void(|| wide_batch_upsert(ht, wb, n, sl)) };
}
pub unsafe fn sift_wide_dict_upsert(
    wb: *mut CSiftWideBatch,
    cx: *mut HostMemCtx,
    ht: *mut CSiftSaltedHT,
    ki: *const c_int,
    nk: c_int,
    kv: *const *mut CSiftVec,
    sl: *const u16,
    n: u16,
    h: *mut u64,
    s: *mut *mut CSiftAggSlot64,
) -> bool {
    let mut handled = false;
    unsafe {
        crate::common::pg_run_void(|| {
            wide_dict_upsert(wb, cx, ht, ki, nk, kv, sl, n, h, s, &raw mut handled)
        });
    }
    handled
}
pub unsafe fn sift_str_batch_upsert(
    ht: *mut CSiftSaltedHT,
    kv: *const CSiftVec,
    sl: *const u16,
    n: u16,
    h: *mut u64,
    s: *mut *mut CSiftAggSlot64,
) {
    unsafe { crate::common::pg_run_void(|| str_batch_upsert(ht, kv, sl, n, h, s)) };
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
        pg_rs_call(ptr::null_mut(), |eb| {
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_gid_fold_slice_run(g, s, n, av, eb)
        });
    }
}
pub unsafe extern "C" fn group_compact_any(
    g: *const CSiftAggGroup,
    s: *const CAggSet,
    fn_cb: *mut c_void,
) -> bool {
    let mut found = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_compact_any(g, s, fn_cb, &raw mut found, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_compact_next(g, s, v, n, &raw mut acc, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_tlht_next(g, s, v, n, &raw mut acc, eb)
        });
    }
    acc
}
pub unsafe fn group_bulk_settle(g: *mut CSiftAggGroup) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_group_bulk_settle(g, eb)) };
}
pub unsafe fn group_bulk_next(g: *mut CSiftAggGroup, v: *mut u64, n: *mut bool) -> bool {
    let mut got = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_bulk_next(g, v, n, &raw mut got, eb)
        });
    }
    got
}
pub unsafe extern "C" fn group_bulk_any(g: *const CSiftAggGroup, fn_cb: *mut c_void) -> bool {
    let mut found = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_bulk_any(g, fn_cb, &raw mut found, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_fold_rec(g, k, s, kn, a, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_key_datums(g, s, ht, sl, v, n, want, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_ht_any(g, m, ht, fn_cb, &raw mut found, eb)
        });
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_agg_datum(g, a, acc, m, &raw mut d, isn, eb)
        });
    }
    d
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_raise_overflow(
    g: *const CSiftAggGroup,
    m: u32,
    acc: *const CAggAcc,
) -> bool {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_group_raise_overflow(g, m, acc, eb)
        });
    }
    false
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_exec_abi_entry: sift_pg_base::FnTable<24> = sift_pg_base::FnTable([
    group_bulk_any as *const ::core::ffi::c_void,
    group_compact_any as *const ::core::ffi::c_void,
    group_ht_any as *const ::core::ffi::c_void,
    sift_agg_group_fold_rec as *const ::core::ffi::c_void,
    sift_agg_group_merge_cells as *const ::core::ffi::c_void,
    sift_agg_group_merge_dist as *const ::core::ffi::c_void,
    sift_agg_group_update_cells_prov as *const ::core::ffi::c_void,
    sift_agg_group_update_dist_batch as *const ::core::ffi::c_void,
    sift_agg_group_update_dist_cells as *const ::core::ffi::c_void,
    sift_agg_group_update_dist_cells_prov as *const ::core::ffi::c_void,
    sift_agg_rows_finish as *const ::core::ffi::c_void,
    sift_agg_rows_new as *const ::core::ffi::c_void,
    sift_agg_rows_next as *const ::core::ffi::c_void,
    sift_agg_rows_put as *const ::core::ffi::c_void,
    sift_agg_rows_put_raw as *const ::core::ffi::c_void,
    sift_agg_tid_mask as *const ::core::ffi::c_void,
    sift_agg_topk_run_groups as *const ::core::ffi::c_void,
    sift_agg_topk_run_new as *const ::core::ffi::c_void,
    sift_agg_topk_run_next as *const ::core::ffi::c_void,
    sift_agg_vet_mask as *const ::core::ffi::c_void,
    sift_two_fold_outer_spec as *const ::core::ffi::c_void,
    sift_two_hash_next as *const ::core::ffi::c_void,
    sift_two_hash_probe as *const ::core::ffi::c_void,
    sift_window_create as *const ::core::ffi::c_void,
]);
