use crate::common::pfree;
use crate::leaf::pg::{CF2Batch, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    cbs_main, expr, f2_cur_mcxt, f2_palloc_in, scan, sift_f2as_bare_datum, sift_f2as_invariant, sift_f2as_jsonb_datum,
    sift_f2as_key_numeric, sift_f2as_numeric_exception, sift_f2as_values_datum,
};
use crate::leaf::trampolines::{
    sift_f2_scan_sink_maybe, sift_f2_scan_survey, sift_f2_store_bind_quals, sift_f2_store_compile_quals,
};
use crate::proj::host_store::CSiftStoreQuals;
pub use crate::proj::ord::*;
use crate::scan::layout::scan_state;
use crate::source::pred::CColView;
use crate::stats::vis::{VisMap, sift_agg_vis_trusted};
pub use crate::two::preagg::*;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_core::sys::root::col::abi::SiftColValue;

use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{SIFT_COLT_NUMERIC, SIFT_COLT_VARLENA, SIFT_COLTAG_JNULL, SIFT_COLTAG_WIDE_BLOB};
use sift_abi::pg::FLOAT4OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_table::types::CSiftF2Store;
#[inline]
fn sift_col_def_value_lanes_rs(d: &CColDef) -> usize {
    let arrlen_head = d.r#type == SIFT_COLT_VARLENA && d.lanes == 2 && (d.flags & 0x0004) == 0;
    let has_shape = d.lane == 0 && d.r#type == SIFT_COLT_VARLENA && (d.flags & 0x0004) != 0;
    if arrlen_head || has_shape || d.lanes < 2 { 1 } else { usize::from(d.lanes) }
}
#[inline]
unsafe fn f2as_leaf_val_rs(cv: &CColView, r: usize) -> SiftColValue {
    let mut v = SiftColValue::zero();
    unsafe {
        v.isnull = opt_slice(cv.isnull, r + 1)[r];
        if let Some(&tg) = opt_slice(cv.tag, r + 1).get(r) {
            v.tag = tg;
        }
        if !v.isnull {
            if cv.kind == SIFT_CELL_INT {
                v.v.i = opt_slice(cv.i, r + 1)[r];
            } else if cv.kind == SIFT_CELL_F8 {
                v.v.f = opt_slice(cv.f, r + 1)[r];
            } else {
                v.v.s = opt_slice(cv.s, r + 1)[r];
                v.len = opt_slice(cv.slen, r + 1)[r];
            }
        }
    }
    v
}
#[inline]
unsafe fn f2_num_exc_datum_err(
    def: *const CColDef,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let (dr, hr) = (&*def, &*cv);
        let ru = r as usize;
        if dr.r#type != SIFT_COLT_NUMERIC || opt_slice(hr.tag, ru + 1).get(ru).copied().unwrap_or(0) == 0 {
            return false;
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut req = expr::F2AsNumericException { row: r, view: crate::common::host_arg(cv), ..Default::default() };
        let st = sift_f2as_numeric_exception(&mut req, err);
        drop(_old_mcxt);
        if st != SiftStatus::Ok {
            return false;
        }

        *d = req.datum as usize;
        true
    }
}
#[inline]
unsafe fn f2_index_datum_err(
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    head: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut vals = [SiftColValue::zero(); 8];
        let lanes = sift_col_def_value_lanes_rs(&*def).min(vals.len());
        for (out, col) in vals.iter_mut().zip(sift_pg_base::guard::opt_slice(head, lanes)) {
            *out = f2as_leaf_val_rs(col, r as usize);
        }
        if vals[0].isnull {
            return f2_num_exc_datum_err(&*(def), head, r, cx, &mut *(d), err);
        }
        let mut req = expr::F2AsValuesDatum {
            type_id: typid,
            length: i32::from(typlen),
            by_value: typbyval,
            values: crate::common::host_arg(def),
            context: vals.as_mut_ptr().cast(),
            nulls: cx.cast(),
            ..Default::default()
        };
        if sift_f2as_values_datum(&mut req, err) != SiftStatus::Ok {
            return false;
        }

        *d = req.datum as usize;
        true
    }
}
unsafe fn f2_table_datum_err(
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let (dr, c) = (&*def, &*cv);
        let ru = r as usize;
        if opt_slice(c.isnull, ru + 1)[ru] {
            return f2_num_exc_datum_err(def, cv, r, cx, d, err);
        }
        if c.kind == SIFT_CELL_INT {
            let iv = opt_slice(c.i, ru + 1)[ru];
            if dr.r#type == SIFT_COLT_NUMERIC {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                let mut req = expr::F2AsKeyNumeric { scale: i32::from(dr.scale), key: iv, ..Default::default() };
                let st = sift_f2as_key_numeric(&mut req, err);
                drop(_old_mcxt);
                if st != SiftStatus::Ok {
                    return false;
                }

                *d = req.datum as usize;
            } else {
                *d = sift_abi::datum::from_len(typlen, iv);
            }
        } else if c.kind == SIFT_CELL_F8 {
            let fv = opt_slice(c.f, ru + 1)[ru];

            *d = if typid == FLOAT4OID { sift_pg_base::pg::float4::datum(fv) } else { fv.to_bits() as usize };
        } else if bare && opt_slice(c.tag, ru + 1).get(ru).copied().unwrap_or(0) != SIFT_COLTAG_WIDE_BLOB {
            let mut req = expr::F2AsBareDatum {
                type_id: typid,
                view: crate::common::host_arg(opt_slice(c.s, ru + 1)[ru]),
                row: opt_slice(c.slen, ru + 1)[ru],
                context: (cx).cast(),
                ..Default::default()
            };
            if sift_f2as_bare_datum(&mut req, err) != SiftStatus::Ok {
                return false;
            }

            *d = req.datum as usize;
        } else {
            let slen = opt_slice(c.slen, ru + 1)[ru] as usize;
            let dst = f2_palloc_in(cx, slen, false, err);
            if crate::common::err_failed(err) {
                return false;
            }
            copy_opt(opt_slice(c.s, ru + 1)[ru].cast::<u8>(), dst.cast::<u8>(), slen);
            *d = dst as usize;
        }
        true
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_index_datum(
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    head: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            ok = f2_index_datum_err(def, typid, typlen, typbyval, head, r, cx, d, eb);
            crate::common::err_status(eb)
        });
    }
    ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_table_datum(
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            ok = f2_table_datum_err(def, typid, typlen, bare, cv, r, cx, d, eb);
            crate::common::err_status(eb)
        });
    }
    ok
}
pub unsafe fn sift_f2as_pg_datum_one(
    kind: c_int,
    def: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef,
    typid: u32,
    typlen: i16,
    flag: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if kind == 0 {
            return f2_index_datum_err(def.cast(), typid, typlen, flag, cv, r, cx, d, err);
        }
        if kind == 1 {
            return f2_table_datum_err(def.cast(), typid, typlen, flag, cv, r, cx, d, err);
        }
        let c = &*cv;
        let ru = r as usize;
        let xp = opt_slice(c.xpay, ru + 1).get(ru).copied().unwrap_or(ptr::null());
        if !opt_slice(c.isnull, ru + 1)[ru] {
            let mut req = expr::F2AsJsonbDatum {
                is_string: true,
                view: crate::common::host_arg(cv),
                row: r,
                ..Default::default()
            };
            if sift_f2as_jsonb_datum(&mut req, err) != SiftStatus::Ok {
                return false;
            }

            *d = req.datum as usize;
            true
        } else if !xp.is_null() {
            let xl = opt_slice(c.xplen, ru + 1)[ru] as usize;
            let dst = f2_palloc_in(ptr::null_mut(), xl, false, err);
            if crate::common::err_failed(err) {
                return false;
            }
            copy_opt(xp.cast::<u8>(), dst.cast::<u8>(), xl);
            *d = dst as usize;
            true
        } else if opt_slice(c.tag, ru + 1).get(ru).copied() == Some(SIFT_COLTAG_JNULL) {
            let mut req = expr::F2AsJsonbDatum { is_string: false, ..Default::default() };
            if sift_f2as_jsonb_datum(&mut req, err) != SiftStatus::Ok {
                return false;
            }

            *d = req.datum as usize;
            true
        } else {
            false
        }
    }
}
/* ---- Hybrid scan / survey / zone quals ---- */
use sift_pg_agg_exec::abi::spec::{CSiftHybridBatch, CSiftHybridScan, SiftHybridSink};
struct F2AsHybridArg {
    sink: SiftHybridSink,
    arg: *mut c_void,
    table: bool,
    vis: VisMap,
}
pub(crate) unsafe fn f2as_hybrid_sink_rs(arg: *mut c_void, batch: *const CF2Batch) {
    unsafe {
        let a = &mut *arg.cast::<F2AsHybridArg>();
        let b = &*batch;
        let mut hb = CSiftHybridBatch {
            tid: b.tid,
            live: b.live,
            n: b.n,
            exact_vis: a.table,
            cols: b.views.cast(),
            ..Default::default()
        };
        if a.table {
            (a.sink)(a.arg, &hb);
            return;
        }
        let words = ((b.n.max(0) as usize) + 63) / 64;
        let mut eb = SiftErrBuf::zero();
        let any = f2_palloc_in(ptr::null_mut(), words.max(1) * 8, false, &mut eb).cast::<u64>();
        if crate::common::err_failed(&eb) {
            pg_rs_call(ptr::null_mut(), |_| crate::common::err_status(&eb));
            return;
        }
        {
            crate::preagg::core::host::run_pg_res((), || {
                a.vis.turn_to(b.part.cast::<sift_pg_base::abi::CSiftPartDesc>().as_ref())
            });
            let any_mu: *mut MaybeUninit<u64> = any.cast();
            let any_sl = opt_slice_mut(any_mu, words);
            let (live_sl, maybe_sl) = (opt_slice(b.live, words), opt_slice(b.maybe, words));
            for w in 0..words {
                any_sl[w].write(live_sl[w] | maybe_sl[w]);
            }
            hb.live = any;
            hb.maybe = b.maybe;
            hb.score = b.scores;
            hb.vm_trusted = Some(sift_agg_vis_trusted);
            hb.vm_arg = (&raw mut a.vis).cast();
            (a.sink)(a.arg, &hb);
            pfree(any.cast());
        }
    }
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_hybrid_scan(
    s: *const CSiftHybridScan,
    sink: SiftHybridSink,
    arg: *mut c_void,
) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let CSiftHybridScan {
                heap,
                index,
                snap,
                keys,
                nkeys,
                leaves,
                nleaves,
                bridge,
                granules_seen: g_seen,
                granules_skipped: g_skip,
                quals: q,
                ext_preds,
                n_ext_preds,
                parts_skipped,
                heap_decide,
            } = *s;
            let mut a = F2AsHybridArg { sink, arg, table: index.is_null(), vis: VisMap::new(ptr::null_mut()) };
            let cbs = cbs_main();
            let hybrid_cb = cbs[5]; // f2as_hybrid_sink_cb
            if a.table {
                let q = &*q.cast::<CSiftStoreQuals>();
                let mut store = ptr::null_mut();

                pg_rs_call(ptr::null_mut(), |eb| scan::sift_pg_f2scan_f2_store_open(heap, &mut store, eb));
                let store = store.cast::<CSiftF2Store>();
                let store_ref = &*store;
                let ncols = store_ref.ncols;
                let mut nan_leaves = ptr::null_mut();

                pg_rs_call(ptr::null_mut(), |eb| {
                    nan_leaves = f2_palloc_in(ptr::null_mut(), (ncols.max(1)) as usize, true, eb);
                    crate::common::err_status(eb)
                });
                let nan_sl = opt_slice_mut(nan_leaves.cast::<bool>(), ncols.max(1) as usize);
                for &leaf in opt_slice(leaves, nleaves.max(0) as usize) {
                    nan_sl[leaf as usize] = true;
                }

                if q.recheck {
                    let mut er = expr::F2AsInvariant { ..Default::default() };
                    er.message = c"sift: hybrid scan of table with undecidable qual".as_ptr().cast_mut();
                    pg_rs_call(ptr::null_mut(), |eb| sift_f2as_invariant(&mut er, eb));
                    return;
                }
                if q.possible {
                    let mut opts = CSiftStoreScanOpts {
                        rel: heap,
                        store,
                        snap,
                        preds: q.preds.cast(),
                        npreds: q.npreds,
                        leaves,
                        nan_leaves: nan_leaves.cast(),
                        nleaves,
                        bridge: bridge.cast(),
                        bridge_seen: g_seen,
                        bridge_skipped: g_skip,
                        ..Default::default()
                    };

                    pg_rs_call(ptr::null_mut(), |eb| {
                        scan::sift_pg_f2scan_f2_store_scan_sink(
                            (&raw mut opts).cast(),
                            hybrid_cb.cast(),
                            (&raw mut a).cast(),
                            eb,
                        )
                    });
                }
                return;
            }
            {
                a.vis = VisMap::new(f2_cur_mcxt().cast());
                let mut mr_value0: u64 = Default::default();
                pg_rs_call(ptr::null_mut(), |eb| {
                    scan::sift_pg_f2scan_f2_manifest_meta(index.cast(), false, &raw mut mr_value0, eb)
                });
                a.vis.fence(index, snap, mr_value0);
                let scan = begin_index_scan(heap, index, snap, keys, nkeys);
                let state = scan_state(scan);
                if n_ext_preds > 0 || !bridge.is_null() {
                    state.ext_preds.set(ext_preds.cast());
                    state.n_ext_preds.set(n_ext_preds);
                    state.bridge_parts_skipped.set(parts_skipped);
                }
                if !bridge.is_null() {
                    state.bridge.set(bridge.cast());
                    state.bridge_seen.set(g_seen);
                    state.bridge_skipped.set(g_skip);
                    state.heap_decide.set(state.heap_decide.get() | heap_decide);
                }
                sift_f2_scan_sink_maybe(scan.cast(), hybrid_cb, (&raw mut a).cast(), leaves, nleaves);
                pg_rs_call(ptr::null_mut(), |eb| scan::sift_pg_f2scan_index_endscan(scan.cast(), eb));
                crate::preagg::core::host::run_pg_res((), || a.vis.close());
            }
        }
    })
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_hybrid_survey(s: *const CSiftHybridScan) -> u64 {
    unsafe {
        let CSiftHybridScan { heap, index, snap, keys, nkeys, ext_preds, n_ext_preds, .. } = *s;
        {
            let scan = begin_index_scan(heap, index, snap, keys, nkeys);
            if n_ext_preds > 0 {
                let state = scan_state(scan);
                state.ext_preds.set(ext_preds.cast());
                state.n_ext_preds.set(n_ext_preds);
                state.bridge_parts_skipped.set(ptr::null_mut());
            }
            let n = sift_f2_scan_survey(scan.cast());
            pg_rs_call(ptr::null_mut(), |eb| scan::sift_pg_f2scan_index_endscan(scan.cast(), eb));
            n
        }
    }
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_zone_compile_quals_tramp(
    heap: *mut HostRel,
    indexqual: *mut c_void,
    jsonqual: *mut c_void,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    let mut q = ptr::null_mut();
    let mut sr_ptr1: *mut u8 = core::ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            q = f2_palloc_in(cx, 56, true, eb);
            crate::common::err_status(eb)
        });
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_f2_store_open(heap.cast(), (&raw mut sr_ptr1).cast(), eb)
        });
        sift_f2_store_compile_quals(heap.cast(), sr_ptr1.cast(), indexqual.cast(), jsonqual.cast(), cx, q.cast());
    }
    q
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_zone_bind_quals_tramp(
    heap: *mut HostRel,
    q: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
) {
    let mut sr_ptr1: *mut u8 = core::ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_f2_store_open(heap.cast(), (&raw mut sr_ptr1).cast(), eb)
        });
        sift_f2_store_bind_quals(heap.cast(), sr_ptr1.cast(), q, econtext.cast());
    }
}
unsafe fn begin_index_scan(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: c_int,
) -> *mut sift_abi::HostIndexScan {
    let mut scan = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_index_beginscan(heap.cast(), index.cast(), snap.cast(), &mut scan, nkeys, eb)
        });
        pg_rs_call(ptr::null_mut(), |eb| scan::sift_pg_f2scan_index_rescan(scan, keys, nkeys, eb));
    }
    scan
}
