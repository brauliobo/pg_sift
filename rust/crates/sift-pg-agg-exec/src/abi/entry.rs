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
use crate::two::fold::sift_rs_two_fold_outer_spec;
use crate::two::hash::{CTwoHash, two_hash_next, two_hash_probe};
use crate::win::stream_abi::{CSiftWindowExec, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn};
use crate::win::stream_step::sift_rs_window_create;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_abi::handles::{SiftAggSpec, SiftTwoExtPlan};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::ExprState;
pub fn group_dist_init(g: &mut CSiftAggGroup) {
    crate::common::pg_run_void(|| sift_rs_group_dist_init(g));
}
pub unsafe extern "C" fn sift_agg_group_merge_cells(
    g: *mut CSiftAggGroup,
    kv: *const *mut CSiftVec,
    acc: *const Acc,
    n: u16,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_cells_update(&mut *g, ptr::null(), n, true, kv, ptr::null(), acc, 0, ptr::null(), eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_update_cells(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const Acc,
) {
    unsafe {
        sift_agg_group_update_cells_prov(g, bs, kv, av, acc, if av.is_null() { 0 } else { u64::MAX }, ptr::null())
    };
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
    unsafe { pg_global::call(|eb| sift_rs_cells_update(&mut *g, bs, 0, false, kv, av, acc, fm, am, eb)) };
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
            sift_rs_cells_dist_update(&mut *g, &raw const agg, 1, ptr::null(), n, true, kv, ptr::null(), arg, 0, eb)
        })
    };
}
pub unsafe extern "C" fn sift_agg_group_update_dist_cells(
    g: *mut CSiftAggGroup,
    agg: c_int,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    flt: bool,
) {
    unsafe { sift_agg_group_update_dist_cells_prov(g, agg, bs, kv, av, if flt { u64::MAX } else { 0 }) };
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
            sift_rs_cells_dist_update(&mut *g, &raw const agg, 1, bs, 0, false, kv, av, ptr::null_mut(), fm, eb)
        })
    };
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
            sift_rs_cells_dist_update(&mut *g, aggs, na, bs, 0, false, kv, av, ptr::null_mut(), fm, eb)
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
    unsafe {
        let t = &mut *t;
        let natts = t.natts as usize;
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            sift_rs_gtopk_put(t, crate::guard::opt_slice(v, natts), crate::guard::opt_slice(n, natts))
        })
    }
}
macro_rules! opt_mut {
    ($p:expr) => {
        $p.map_or(ptr::null_mut(), ptr::from_mut)
    };
}
macro_rules! opt_ref {
    ($p:expr) => {
        $p.map_or(ptr::null(), ptr::from_ref)
    };
}
pub extern "C" fn sift_gtopk_finish(t: Option<&mut CSiftGTopK>) {
    if let Some(t) = t {
        crate::abi::pg_leaves::pwt_pg_entry(|| sift_rs_gtopk_finish(t));
    }
}
pub extern "C" fn sift_gtopk_next(
    t: Option<&mut CSiftGTopK>,
    v: Option<&mut *const u64>,
    n: Option<&mut *const bool>,
) -> bool {
    let (Some(t), Some(v), Some(n)) = (t, v, n) else { return false };
    crate::abi::pg_leaves::pwt_pg_entry(|| {
        let Some((values, nulls)) = sift_rs_gtopk_next(t)? else { return Ok(false) };
        (*v, *n) = (values, nulls);
        Ok(true)
    })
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
pub extern "C" fn sift_agg_topk_run_groups(
    r: Option<&mut CSiftAggTopKRun>,
    g: Option<&mut CSiftAggGroup>,
    q: Option<&mut ExprState>,
    ec: Option<&mut sift_abi::PgExprContext>,
    sl: Option<&mut sift_abi::HostSlot>,
) {
    let (Some(run), Some(g)) = (r, g) else { return };
    unsafe {
        crate::abi::pg_leaves::pwt_pg_entry(|| {
            let having = sift_pg_base::pg::borrow::PgRef::from_raw(opt_mut!(q).cast_const())
                .map(|qual| crate::topn::topk_run::Having { qual, ec: &*opt_mut!(ec), slot: &*opt_mut!(sl) });
            sift_rs_topk_run_offer_groups(run, g, having)?;
            sift_rs_topk_run_finish(run)
        });
    }
}
pub extern "C" fn sift_agg_rows_new(cx: Option<&mut HostMemCtx>, sp: Option<&CSiftAggSpec>) -> *mut CSiftAggRows {
    let Some(sp) = sp else { return ptr::null_mut() };
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        sift_rs_agg_rows_new(McxtRef::from_raw(opt_mut!(cx)), sp).map(|rows| rows.as_ptr())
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
        let (iv_s, s_s, sl_s, n_s) = (
            crate::guard::opt_slice(iv, count),
            crate::guard::opt_slice(s, count),
            crate::guard::opt_slice(sl, count),
            crate::guard::opt_slice(n, count),
        );
        let text = (!s_s.is_empty() && !sl_s.is_empty())
            .then_some(|i: usize| crate::guard::opt_slice(s_s[i].cast(), sl_s[i] as usize));
        sift_rs_agg_rows_put_raw(&mut *r, |i| iv_s[i], text, n_s, tid)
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
pub extern "C" fn sift_two_hash_probe(h: Option<&mut CTwoHash>, cell: Option<&mut sift_abi::HostSlot>) {
    if let Some(h) = h {
        crate::common::pg_run_void(|| unsafe { two_hash_probe(h, opt_mut!(cell).cast()) });
    }
}
pub extern "C" fn sift_two_hash_next(h: Option<&mut CTwoHash>) -> *mut sift_abi::HostSlot {
    h.map_or(ptr::null_mut(), |h| crate::common::pg_run(ptr::null_mut(), || two_hash_next(h)))
}
pub extern "C" fn sift_two_fold_outer_spec(
    spec: Option<&SiftAggSpec>,
    plan: Option<&SiftTwoExtPlan>,
    left_spine: bool,
    cx: Option<&mut sift_abi::HostMemCtx>,
) -> *mut SiftAggSpec {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            crate::common::status(
                sift_rs_two_fold_outer_spec(
                    &*opt_ref!(spec).cast(),
                    &*opt_ref!(plan).cast(),
                    left_spine,
                    &mut *opt_mut!(cx),
                )
                .map(|p| out = p),
                eb,
            )
        });
    }
    out.cast()
}
pub fn sift_two_run_raw(
    ist: &mut sift_abi::handles::SiftAggState,
    sr: &crate::abi::win_topn::CSiftAggScanSrc,
    g: &mut crate::group::abi::CSiftAggGroup,
    keys: &mut [sift_pg_base::sys::pg::ScanKeyData],
    snap: &sift_abi::HostSnap,
) {
    unsafe {
        pg_global::call(|eb| {
            crate::common::status(
                crate::leaf::sift_r3_tf_run_raw(
                    crate::abi::state::agg_state_tail(ptr::from_mut(ist).cast()),
                    sr,
                    g,
                    keys,
                    snap,
                ),
                eb,
            )
        });
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_stream_init(
    se: Option<&mut CSiftStreamExec>,
    nk: c_int,
    nv: c_int,
    descending: bool,
    rows_mode: bool,
    offset: u64,
    limit: u64,
    eg: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup)>,
    er: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow)>,
    arg: Option<&mut c_void>,
) {
    let Some(se) = se else { return };
    let output = StreamEmitCallbacks { emit_group: eg, emit_row: er, arg: opt_mut!(arg) };
    unsafe {
        pg_global::result(|| {
            sift_rs_stream_init(&mut *ptr::from_mut(se).cast(), nk, nv, descending, rows_mode, offset, limit, output)
        });
    }
}
pub extern "C" fn sift_stream_add_source(
    se: Option<&mut CSiftStreamExec>,
    nx: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool>,
    sr: Option<&mut c_void>,
) {
    if let Some(se) = se {
        pg_global::result(|| sift_rs_stream_add_source(se, StreamSource { next: nx, src: opt_mut!(sr) }));
    }
}
pub fn sift_stream_step(se: &mut CSiftStreamExec) -> bool {
    pg_global::result_out(false, |more| {
        *more = sift_rs_stream_step(se)?;
        Ok(())
    })
}
macro_rules! agg_tid_mask_ffi {
    ($tid:expr, $off:expr, $n:expr, |$tids:ident| $call:expr) => {
        unsafe {
            let $tids = sift_pg_base::guard::opt_slice($tid, ($off + $n).max(0) as usize);
            pg_global::result_out(0, |active| {
                *active = $call?;
                Ok(())
            })
        }
    };
}
pub unsafe extern "C" fn sift_agg_vet_mask(
    v: *mut CSiftAggVet,
    tid: *const u64,
    off: c_int,
    why: u32,
    n: c_int,
    bs: *mut CSiftBatchSel,
) -> u16 {
    agg_tid_mask_ffi!(tid, off, n, |tids| sift_rs_agg_vet_mask(&mut *v, tids, off, why, n, &mut *bs))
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
    agg_tid_mask_ffi!(tid, off, n, |tids| sift_rs_agg_tid_mask(&mut *v, lo, hi, tids, off, n, &mut *bs))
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
pub fn group_sets_settle(g: &mut CSiftAggGroup) {
    crate::common::pg_run_void(|| group_sets_settle_rs(g));
}
pub unsafe fn group_compact_batch(
    g: &mut CSiftAggGroup,
    s: *mut CAggSet,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) -> bool {
    crate::common::pg_run(false, || unsafe {
        let index = SetIndex::of(&*g, &*s);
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
pub extern "C" fn group_compact_any(
    g: Option<&CSiftAggGroup>,
    s: Option<&CAggSet>,
    fn_cb: Option<&mut c_void>,
) -> bool {
    let (Some(g), Some(s)) = (g, s) else { return false };
    crate::common::pg_run(false, || unsafe {
        sift_rs_group_compact_any(g, s, crate::abi::pg_leaves::fn_ptr(opt_mut!(fn_cb).cast()))
    })
}
pub unsafe fn group_bulk_settle(g: *mut CSiftAggGroup) {
    unsafe { pg_global::call(|eb| sift_rs_group_bulk_settle(&mut *g, eb)) };
}
pub extern "C" fn group_bulk_any(g: Option<&CSiftAggGroup>, fn_cb: Option<&mut c_void>) -> bool {
    g.is_some_and(|g| {
        crate::common::pg_run(false, || unsafe {
            sift_rs_group_bulk_any(g, crate::abi::pg_leaves::fn_ptr(opt_mut!(fn_cb).cast()))
        })
    })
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
pub extern "C" fn group_ht_any(
    g: Option<&CSiftAggGroup>,
    m: u32,
    ht: Option<&CSiftSaltedHT>,
    fn_cb: Option<&mut c_void>,
) -> bool {
    let (Some(g), Some(ht)) = (g, ht) else { return false };
    crate::common::pg_run(false, || unsafe {
        native_group_ht_any(g, m, ht, crate::abi::pg_leaves::fn_ptr(opt_mut!(fn_cb).cast()))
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
