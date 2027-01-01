use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel, CSiftSaltedHT};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::{sift_rs_cells_dist_update, sift_rs_cells_update};
use crate::group::dist::sift_rs_group_dist_init;
use crate::group::fast::{CSiftWideBatch, str_batch_upsert, wide_batch_init};
use crate::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
use crate::group::topk::{
    CSiftAggTopKItem, CSiftGTopK, sift_rs_gtopk_finish, sift_rs_gtopk_new, sift_rs_gtopk_next, sift_rs_gtopk_put,
};
use crate::leaf::grp_compact::{
    group_sets_settle_rs, sift_rs_group_compact_any, sift_rs_group_compact_batch_run, sift_rs_group_gid_fold_slice_run,
};
use crate::leaf::grp_rec_out::{
    native_group_ht_any, sift_rs_group_bulk_any, sift_rs_group_bulk_settle, sift_rs_group_fold_rec,
    sift_rs_group_raise_overflow,
};
use crate::pipe::stream_step::{
    CSiftStreamBatch, CSiftStreamExec, CSiftStreamGroup, CSiftStreamRow, StreamEmitCallbacks, StreamSource,
    sift_rs_stream_add_source, sift_rs_stream_init, sift_rs_stream_step,
};
use crate::scan::vet::{CSiftAggVet, sift_rs_agg_tid_mask, sift_rs_agg_vet_mask};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group::SetIndex;
use crate::topn::rows::{
    CSiftAggRows, sift_rs_agg_rows_finish, sift_rs_agg_rows_new, sift_rs_agg_rows_next, sift_rs_agg_rows_put,
    sift_rs_agg_rows_put_raw, sift_rs_agg_rows_skip, sift_rs_agg_rows_update,
};
use crate::topn::topk_run::{
    CSiftAggTopKRun, sift_rs_topk_run_finish, sift_rs_topk_run_new, sift_rs_topk_run_next,
    sift_rs_topk_run_offer_groups,
};
use crate::two::fold::{TwoFold, sift_rs_two_fold_finish, sift_rs_two_fold_outer_spec};
use crate::two::hash::{CTwoHash, two_hash_next, two_hash_probe};
use crate::win::stream_abi::{CSiftWindowExec, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn};
use crate::win::stream_step::{sift_rs_window_create, sift_rs_window_step};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_abi::handles::{SiftAggSpec, SiftTwoExtPlan};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::ExprState;
pub unsafe fn group_dist_init(g: &mut CSiftAggGroup) {
    crate::common::pg_run_void(|| unsafe { sift_rs_group_dist_init(g) });
}
pub unsafe extern "C" fn sift_agg_group_merge_cells(
    g: *mut CSiftAggGroup,
    kv: *const *mut CSiftVec,
    acc: *const Acc,
    n: u16,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_cells_update(g, ptr::null(), n, true, kv, ptr::null(), acc, 0, ptr::null(), eb));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_update_cells(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const Acc,
) {
    let fm = if av.is_null() { 0 } else { u64::MAX };
    unsafe {
        pg_global::call(|eb| sift_rs_cells_update(g, bs, 0, false, kv, av, acc, fm, ptr::null(), eb));
    }
}
pub unsafe extern "C" fn sift_agg_group_update_cells_prov(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const Acc,
    fm: u64,
    am: *const u8,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_cells_update(g, bs, 0, false, kv, av, acc, fm, am, eb));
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
            sift_rs_cells_dist_update(g, &raw const agg, 1, ptr::null(), n, true, kv, ptr::null(), arg, 0, eb)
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
            sift_rs_cells_dist_update(g, &raw const agg, 1, bs, 0, false, kv, av, ptr::null_mut(), fm, eb)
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
        pg_global::call(|eb| sift_rs_cells_dist_update(g, aggs, na, bs, 0, false, kv, av, ptr::null_mut(), fm, eb));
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
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        sift_rs_window_create(
            McxtRef::from_raw(cx),
            &*spec,
            max_bytes,
            next,
            skip,
            PgRef::from_raw(src),
            emit,
            PgRef::from_raw(emit_arg),
        )
        .map(|w| w.into_raw())
    })
}
pub unsafe extern "C" fn sift_window_step(w: *mut CSiftWindowExec) -> bool {
    crate::common::pg_run(false, || unsafe { sift_rs_window_step(&mut *w) })
}
pub unsafe extern "C" fn sift_gtopk_new(
    cx: *mut HostMemCtx,
    k: u32,
    td: *mut sift_abi::PgTupleDesc,
    nitems: c_int,
    items: *const CSiftAggTopKItem,
    ties: bool,
) -> *mut CSiftGTopK {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_new(cx, k, td.cast(), nitems, items, ties)) }
}
pub unsafe extern "C" fn sift_gtopk_put(t: *mut CSiftGTopK, v: *const u64, n: *const bool) {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_put(&mut *t, v, n)) }
}
pub unsafe extern "C" fn sift_gtopk_finish(t: *mut CSiftGTopK) {
    unsafe { crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_finish(&mut *t)) }
}
pub unsafe extern "C" fn sift_gtopk_next(t: *mut CSiftGTopK, v: *mut *const u64, n: *mut *const bool) -> bool {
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
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            sift_rs_topk_run_new(McxtRef::from_raw(cx), &*sp, &*td).map(|run| run.as_ptr())
        })
    }
}
pub unsafe extern "C" fn sift_agg_topk_run_next(r: *mut CSiftAggTopKRun, v: *mut u64, n: *mut bool) -> bool {
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            let Some((values, nulls)) = sift_rs_topk_run_next(&mut *r)? else { return Ok(false) };
            sift_pg_base::guard::copy_opt(values.as_ptr(), v, values.len());
            sift_pg_base::guard::copy_opt(nulls.as_ptr(), n, nulls.len());
            Ok(true)
        })
    }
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
            let having = sift_pg_base::pg::borrow::PgRef::from_raw(q).map(|qual| crate::topn::topk_run::Having {
                qual,
                ec: &*ec,
                slot: &*sl,
            });
            let run = &mut *r;
            sift_rs_topk_run_offer_groups(run, &mut *g, having)?;
            sift_rs_topk_run_finish(run)
        })
    }
}
pub unsafe extern "C" fn sift_agg_rows_new(cx: *mut HostMemCtx, sp: *const CSiftAggSpec) -> *mut CSiftAggRows {
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        sift_rs_agg_rows_new(McxtRef::from_raw(cx), &*sp).map(|rows| rows.as_ptr())
    })
}
pub unsafe extern "C" fn sift_agg_rows_put(r: *mut CSiftAggRows, v: *const u64, n: *const bool, tid: u64) {
    crate::common::pg_run_void(|| unsafe {
        let count = (&*(*r).spec).keys.len();
        sift_rs_agg_rows_put(&mut *r, crate::guard::opt_slice(v, count), crate::guard::opt_slice(n, count), tid)
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_update(
    r: *mut CSiftAggRows,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    tid: *const u64,
) {
    crate::common::pg_run_void(|| unsafe {
        let count = (&*(*r).spec).keys.len();
        sift_rs_agg_rows_update(
            &mut *r,
            &*bs,
            crate::guard::opt_slice(kv.cast(), count),
            crate::guard::opt_slice(tid, (*bs).n_raw as usize),
        )
    });
}
pub unsafe extern "C" fn sift_agg_rows_put_raw(
    r: *mut CSiftAggRows,
    iv: *const i64,
    s: *const *const c_char,
    sl: *const u32,
    n: *const bool,
    tid: u64,
) {
    crate::common::pg_run_void(|| unsafe {
        let count = (&*(*r).spec).keys.len();
        let text = (!s.is_null() && !sl.is_null())
            .then_some(|i| crate::guard::opt_slice((*s.add(i)).cast(), *sl.add(i) as usize));
        sift_rs_agg_rows_put_raw(&mut *r, |i| *iv.add(i), text, crate::guard::opt_slice(n, count), tid)
    });
}
pub unsafe extern "C" fn sift_agg_rows_finish(r: *mut CSiftAggRows) {
    crate::common::pg_run_void(|| unsafe { sift_rs_agg_rows_finish(&mut *r) });
}
pub unsafe extern "C" fn sift_agg_rows_next(r: *mut CSiftAggRows, sr: *mut u32, tid: *mut u64) -> bool {
    crate::common::pg_run(false, || unsafe {
        let Some((source, addr)) = sift_rs_agg_rows_next(&mut *r)? else { return Ok(false) };
        sr.write(source);
        tid.write(addr);
        Ok(true)
    })
}
pub unsafe fn sift_agg_rows_skip(r: *mut CSiftAggRows, n: i64) {
    crate::common::pg_run_void(|| unsafe { sift_rs_agg_rows_skip(&mut *r, n) });
}
pub unsafe extern "C" fn sift_two_hash_probe(h: *mut CTwoHash, cell: *mut sift_abi::HostSlot) {
    crate::common::pg_run_void(|| unsafe { two_hash_probe(h, cell.cast()) });
}
pub unsafe extern "C" fn sift_two_hash_next(h: *mut CTwoHash) -> *mut sift_abi::HostSlot {
    crate::common::pg_run(ptr::null_mut(), || unsafe { two_hash_next(h) })
}
pub unsafe fn sift_two_fold_finish(f: *mut TwoFold) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| crate::common::status(sift_rs_two_fold_finish(f, &raw mut out), eb));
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
            crate::common::status(
                sift_rs_two_fold_outer_spec(spec.cast(), plan.cast(), left_spine, cx, &raw mut out),
                eb,
            )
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
            crate::common::status(
                crate::leaf::sift_r3_tf_run_raw(
                    crate::abi::state::agg_state_tail(ist),
                    &*sr.cast(),
                    &mut *g.cast(),
                    sift_pg_base::guard::opt_slice_mut(keys.cast(), nkeys as usize),
                    &*snap,
                ),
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
        let output = StreamEmitCallbacks { emit_group: eg, emit_row: er, arg };
        pg_global::result(|| {
            sift_rs_stream_init(&mut *se.cast(), nk, nv, descending, rows_mode, offset, limit, output)
        });
    }
}
pub unsafe extern "C" fn sift_stream_add_source(
    se: *mut CSiftStreamExec,
    nx: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool>,
    sr: *mut c_void,
) {
    unsafe {
        pg_global::result(|| sift_rs_stream_add_source(&mut *se, StreamSource { next: nx, src: sr }));
    }
}
pub unsafe fn sift_stream_step(se: *mut CSiftStreamExec) -> bool {
    unsafe {
        pg_global::result_out(false, |more| {
            *more = sift_rs_stream_step(&mut *se)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_vet_mask(
    v: *mut CSiftAggVet,
    tid: *const u64,
    off: c_int,
    why: u32,
    n: c_int,
    bs: *mut CSiftBatchSel,
) -> u16 {
    unsafe {
        let tids = sift_pg_base::guard::opt_slice(tid, (off + n).max(0) as usize);
        pg_global::result_out(0, |active| {
            *active = sift_rs_agg_vet_mask(&mut *v, tids, off, why, n, &mut *bs)?;
            Ok(())
        })
    }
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
    unsafe {
        let tids = sift_pg_base::guard::opt_slice(tid, (off + n).max(0) as usize);
        pg_global::result_out(0, |active| {
            *active = sift_rs_agg_tid_mask(&mut *v, lo, hi, tids, off, n, &mut *bs)?;
            Ok(())
        })
    }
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
pub unsafe fn group_sets_settle(g: &mut CSiftAggGroup) {
    unsafe { crate::common::pg_run_void(|| group_sets_settle_rs(g)) };
}
pub unsafe fn group_compact_batch(
    g: &mut CSiftAggGroup,
    s: *mut CAggSet,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) -> bool {
    crate::common::pg_run(false, || unsafe {
        let index = SetIndex::of(&*g, s);
        let spec = &*(*g).spec;
        let rows = usize::from((*bs).n_raw);
        let keys = crate::views::BatchColumns::new(crate::guard::opt_slice(kv, spec.keys.len()), rows);
        let args = crate::views::BatchColumns::new(crate::guard::opt_slice(av, spec.calls.len()), rows);
        sift_rs_group_compact_batch_run(&mut *g, index, &*bs, keys, args)
    })
}
pub unsafe fn group_gid_fold_slice(g: &mut CSiftAggGroup, s: *mut CAggSet, n: u16, av: *const *mut CSiftVec) {
    unsafe {
        let args = crate::guard::opt_slice(av.cast(), 2 * (&*(*g).spec).calls.len());
        crate::common::pg_run_void(|| sift_rs_group_gid_fold_slice_run(&mut *g, &mut *s, n, args));
    }
}
pub unsafe extern "C" fn group_compact_any(g: *const CSiftAggGroup, s: *const CAggSet, fn_cb: *mut c_void) -> bool {
    crate::common::pg_run(false, || unsafe {
        sift_rs_group_compact_any(&*g, &*s, crate::abi::pg_leaves::fn_ptr(fn_cb.cast()))
    })
}
pub unsafe fn group_bulk_settle(g: *mut CSiftAggGroup) {
    unsafe { pg_global::call(|eb| sift_rs_group_bulk_settle(&mut *g, eb)) };
}
pub unsafe extern "C" fn group_bulk_any(g: *const CSiftAggGroup, fn_cb: *mut c_void) -> bool {
    crate::common::pg_run(false, || unsafe { sift_rs_group_bulk_any(&*g, crate::abi::pg_leaves::fn_ptr(fn_cb.cast())) })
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
        use sift_pg_base::guard::opt_slice;
        let spec = &*(*g).spec;
        let keys = opt_slice(k, spec.keys.len());
        let strings = (!s.is_null()).then(|| opt_slice(s, spec.keys.len()));
        let states = opt_slice(a, spec.calls.len());
        pg_global::call(|eb| sift_rs_group_fold_rec(&mut *g, keys, strings, kn, states, eb));
    }
}
pub unsafe extern "C" fn group_ht_any(
    g: *const CSiftAggGroup,
    m: u32,
    ht: *const CSiftSaltedHT,
    fn_cb: *mut c_void,
) -> bool {
    crate::common::pg_run(false, || unsafe {
        native_group_ht_any(&*g, m, &*ht, crate::abi::pg_leaves::fn_ptr(fn_cb.cast()))
    })
}
pub unsafe extern "C" fn group_raise_overflow(g: *const CSiftAggGroup, m: u32, acc: *const Acc) -> bool {
    unsafe {
        pg_global::call(|eb| {
            crate::common::status(
                sift_rs_group_raise_overflow(&*g, m, crate::guard::opt_slice(acc, (&*(*g).spec).calls.len())),
                eb,
            )
        });
    }
    false
}
