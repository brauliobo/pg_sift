use crate::leaf::pg::{CF2Batch, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    cbs_main, expr, f2_cur_mcxt, f2_palloc_in, scan, sift_f2as_bare_datum, sift_f2as_invariant, sift_f2as_jsonb_datum,
    sift_f2as_key_numeric, sift_f2as_numeric_exception, sift_f2as_values_datum,
};
use crate::leaf::trampolines::{
    sift_f2_scan_sink_maybe, sift_f2_scan_survey, sift_f2_store_bind_quals, sift_f2_store_compile_quals,
};
use crate::preagg::core::abi::CSiftStoreQuals;
use crate::preagg::core::views::ColViewRef;
pub use crate::proj::ord::*;
use crate::scan::layout::scan_state;
use crate::source::pred::CColView;
use crate::stats::vis::{VisMap, sift_agg_vis_trusted};
pub use crate::two::preagg::*;
use core::ffi::{c_int, c_void};
use sift_host::SiftError;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_core::sys::root::col::abi::SiftColValue;

use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{SIFT_COLT_NUMERIC, SIFT_COLT_VARLENA, SIFT_COLTAG_JNULL, SIFT_COLTAG_WIDE_BLOB};
use sift_abi::pg::FLOAT4OID;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_table::types::CSiftF2Store;
#[inline]
pub(crate) fn sift_col_def_value_lanes_rs(d: &CColDef) -> usize {
    let arrlen_head = d.r#type == SIFT_COLT_VARLENA && d.lanes == 2 && (d.flags & 0x0004) == 0;
    let has_shape = d.lane == 0 && d.r#type == SIFT_COLT_VARLENA && (d.flags & 0x0004) != 0;
    if arrlen_head || has_shape || d.lanes < 2 { 1 } else { usize::from(d.lanes) }
}
#[inline]
fn f2as_leaf_val_rs(cv: ColViewRef<'_>, r: usize) -> SiftColValue {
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
fn f2_num_exc_datum_err(
    def: &CColDef,
    cv: ColViewRef<'_>,
    r: c_int,
    cx: Option<&HostMemCtx>,
) -> Result<Option<usize>, SiftError> {
    unsafe {
        let ru = r as usize;
        if def.r#type != SIFT_COLT_NUMERIC || opt_slice(cv.tag, ru + 1).get(ru).copied().unwrap_or(0) == 0 {
            return Ok(None);
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sift_pg_base::pg::mem::context_ptr(cx).cast());
        let mut req = expr::F2AsNumericException { row: r, view: crate::common::host_arg(&*cv), ..Default::default() };
        pg_try(|eb| sift_f2as_numeric_exception(&mut req, eb))?;

        Ok(Some(req.datum as usize))
    }
}
#[inline]
pub(crate) fn f2_index_datum_err(
    def: &CColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    cols: &[CColView],
    r: c_int,
    cx: Option<&HostMemCtx>,
) -> Result<Option<usize>, SiftError> {
    unsafe {
        let mut vals = [SiftColValue::zero(); 8];

        for (out, col) in vals.iter_mut().zip(cols) {
            *out = f2as_leaf_val_rs(ColViewRef::new(col), r as usize);
        }
        if vals[0].isnull {
            return f2_num_exc_datum_err(def, ColViewRef::new(&cols[0]), r, cx);
        }
        let mut req = expr::F2AsValuesDatum {
            type_id: typid,
            length: i32::from(typlen),
            by_value: typbyval,
            values: crate::common::host_arg(def),
            context: vals.as_mut_ptr().cast(),
            nulls: sift_pg_base::pg::mem::context_ptr(cx).cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_values_datum(&mut req, eb))?;

        Ok(Some(req.datum as usize))
    }
}
pub(crate) fn f2_table_datum_err(
    def: &CColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: &CColView,
    r: c_int,
    cx: Option<&HostMemCtx>,
) -> Result<Option<usize>, SiftError> {
    let context = sift_pg_base::pg::mem::context_ptr(cx);
    unsafe {
        let c = cv;
        let ru = r as usize;
        if opt_slice(c.isnull, ru + 1)[ru] {
            return f2_num_exc_datum_err(def, ColViewRef::new(cv), r, cx);
        }
        let datum = if c.kind == SIFT_CELL_INT {
            let iv = opt_slice(c.i, ru + 1)[ru];
            if def.r#type == SIFT_COLT_NUMERIC {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(context.cast());
                let mut req = expr::F2AsKeyNumeric { scale: i32::from(def.scale), key: iv, ..Default::default() };
                pg_try(|eb| sift_f2as_key_numeric(&mut req, eb))?;

                req.datum as usize
            } else {
                sift_abi::datum::from_len(typlen, iv)
            }
        } else if c.kind == SIFT_CELL_F8 {
            let fv = opt_slice(c.f, ru + 1)[ru];

            if typid == FLOAT4OID { sift_pg_base::pg::float4::datum(fv) } else { fv.to_bits() as usize }
        } else if bare && opt_slice(c.tag, ru + 1).get(ru).copied().unwrap_or(0) != SIFT_COLTAG_WIDE_BLOB {
            let mut req = expr::F2AsBareDatum {
                type_id: typid,
                view: crate::common::host_arg(opt_slice(c.s, ru + 1)[ru]),
                row: opt_slice(c.slen, ru + 1)[ru],
                context: (context).cast(),
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_bare_datum(&mut req, eb))?;

            req.datum as usize
        } else {
            let slen = opt_slice(c.slen, ru + 1)[ru] as usize;
            let dst = crate::common::call_eb(|eb| f2_palloc_in(context, slen, false, eb))?;
            copy_opt(opt_slice(c.s, ru + 1)[ru].cast::<u8>(), dst.cast::<u8>(), slen);
            dst as usize
        };
        Ok(Some(datum))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_index_datum(
    def: &CColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    head: *const CColView,
    r: c_int,
    cx: Option<&HostMemCtx>,
    d: &mut usize,
) -> bool {
    let mut ok = false;
    unsafe {
        sift_pg_base::pg::frame::global::result(|| {
            if let Some(value) = f2_index_datum_err(
                def,
                typid,
                typlen,
                typbyval,
                opt_slice(head, sift_col_def_value_lanes_rs(def).min(8)),
                r,
                cx,
            )? {
                *d = value;
                ok = true;
            }
            Ok(())
        });
    }
    ok
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_table_datum(
    def: &CColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: &CColView,
    r: c_int,
    cx: Option<&HostMemCtx>,
    d: &mut usize,
) -> bool {
    let mut ok = false;
    sift_pg_base::pg::frame::global::result(|| {
        if let Some(value) = f2_table_datum_err(def, typid, typlen, bare, cv, r, cx)? {
            *d = value;
            ok = true;
        }
        Ok(())
    });
    ok
}
pub(crate) fn jsonb_datum(c: &CColView, r: c_int) -> Result<Option<usize>, SiftError> {
    unsafe {
        let ru = r as usize;
        let xp = opt_slice(c.xpay, ru + 1).get(ru).copied().unwrap_or(ptr::null());
        if !opt_slice(c.isnull, ru + 1)[ru] {
            let mut req = expr::F2AsJsonbDatum {
                is_string: true,
                view: crate::common::host_arg(c),
                row: r,
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_jsonb_datum(&mut req, eb))?;

            Ok(Some(req.datum as usize))
        } else if !xp.is_null() {
            let xl = opt_slice(c.xplen, ru + 1)[ru] as usize;
            let dst = crate::common::call_eb(|eb| f2_palloc_in(ptr::null_mut(), xl, false, eb))?;
            copy_opt(xp.cast::<u8>(), dst.cast::<u8>(), xl);
            Ok(Some(dst as usize))
        } else if opt_slice(c.tag, ru + 1).get(ru).copied() == Some(SIFT_COLTAG_JNULL) {
            let mut req = expr::F2AsJsonbDatum { is_string: false, ..Default::default() };
            pg_try(|eb| sift_f2as_jsonb_datum(&mut req, eb))?;

            Ok(Some(req.datum as usize))
        } else {
            Ok(None)
        }
    }
}
/* ---- Hybrid scan / survey / zone quals ---- */
use sift_pg_agg_exec::abi::spec::{CSiftHybridBatch, CSiftHybridScan, SiftHybridSink};
pub(crate) struct F2AsHybridArg {
    sink: SiftHybridSink,
    arg: *mut c_void,
    table: bool,
    vis: VisMap,
}
pub(crate) fn f2as_hybrid_sink_rs(a: &mut F2AsHybridArg, b: &CF2Batch) {
    unsafe {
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
        sift_pg_base::pg::frame::global::result(|| {
            a.vis.turn_to(b.part.cast::<sift_pg_base::abi::CSiftPartDesc>().as_ref())?;
            let any = sift_pg_base::pg::mem::alloc_typed::<u64>(words, false)?;
            let (live_sl, maybe_sl) = (opt_slice(b.live, words), opt_slice(b.maybe, words));
            for w in 0..words {
                sift_pg_base::guard::opt_slice_mut(any, w + 1)[w] = live_sl[w] | maybe_sl[w];
            }
            hb.live = any;
            hb.maybe = b.maybe;
            hb.score = b.scores;
            hb.vm_trusted = Some(sift_agg_vis_trusted);
            hb.vm_arg = (&raw mut a.vis).cast();
            (a.sink)(a.arg, &hb);
            crate::common::pfree(any.cast());
            Ok(())
        });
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
                keys: _,
                nkeys: _,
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
            let mut a = F2AsHybridArg { sink, arg, table: index.is_null(), vis: VisMap::new(None) };
            let cbs = cbs_main();
            let hybrid_cb = cbs[4]; // f2as_hybrid_sink_cb
            if a.table {
                let q = &*q.cast::<CSiftStoreQuals>();
                let mut store = ptr::null_mut();

                sift_pg_base::pg::frame::global::call(|eb| scan::sift_pg_f2scan_f2_store_open(heap, &mut store, eb));
                let store = store.cast::<CSiftF2Store>();
                let store_ref = &*store;
                let ncols = store_ref.ncols;
                let mut nan_leaves = ptr::null_mut();

                sift_pg_base::pg::frame::global::call(|eb| {
                    nan_leaves = f2_palloc_in(ptr::null_mut(), (ncols.max(1)) as usize, true, eb);
                    sift_abi::SiftStatus::from_u32(eb.status)
                });
                let nan_sl = opt_slice_mut(nan_leaves.cast::<bool>(), ncols.max(1) as usize);
                for &leaf in opt_slice(leaves, nleaves.max(0) as usize) {
                    nan_sl[leaf as usize] = true;
                }

                if q.recheck {
                    let mut er = expr::F2AsInvariant { ..Default::default() };
                    er.message = c"sift: hybrid scan of table with undecidable qual".as_ptr().cast_mut();
                    sift_pg_base::pg::frame::global::call(|eb| sift_f2as_invariant(&mut er, eb));
                    return;
                }
                if q.possible {
                    let opts = CSiftStoreScanOpts {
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

                    sift_pg_base::pg::frame::global::result(|| {
                        sift_pg_f2_storage::storage::store::scan::scan_table(
                            &opts,
                            |batch| {
                                f2as_hybrid_sink_rs(&mut a, batch);
                                Ok(())
                            },
                            None,
                            || {},
                        )
                    });
                }
                return;
            }
            {
                a.vis = VisMap::new(f2_cur_mcxt().as_ref());
                let mut mr_value0: u64 = Default::default();
                sift_pg_base::pg::frame::global::call(|eb| {
                    scan::sift_pg_f2scan_f2_manifest_meta(index.cast(), false, &raw mut mr_value0, eb)
                });
                a.vis.fence(&*index, snap.as_ref(), mr_value0);
                let scan = begin_index_scan(HybridScanRef::new(&*s));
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
                sift_f2_scan_sink_maybe(scan.as_ptr().cast(), hybrid_cb, (&raw mut a).cast(), leaves, nleaves);
                sift_pg_base::pg::frame::global::call(|eb| {
                    scan::sift_pg_f2scan_index_endscan(scan.as_ptr().cast(), eb)
                });
                crate::preagg::core::host::run_pg_res((), || a.vis.close());
            }
        }
    })
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_hybrid_survey(s: *const CSiftHybridScan) -> u64 {
    unsafe {
        let CSiftHybridScan { ext_preds, n_ext_preds, .. } = *s;
        {
            let scan = begin_index_scan(HybridScanRef::new(&*s));
            if n_ext_preds > 0 {
                let state = scan_state(scan);
                state.ext_preds.set(ext_preds.cast());
                state.n_ext_preds.set(n_ext_preds);
                state.bridge_parts_skipped.set(ptr::null_mut());
            }
            let n = sift_f2_scan_survey(scan.as_ptr().cast::<sift_abi::HostF2Scan>().as_mut());
            sift_pg_base::pg::frame::global::call(|eb| scan::sift_pg_f2scan_index_endscan(scan.as_ptr().cast(), eb));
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
        sift_pg_base::pg::frame::global::call(|eb| {
            q = f2_palloc_in(cx, 56, true, eb);
            sift_abi::SiftStatus::from_u32(eb.status)
        });
        sift_pg_base::pg::frame::global::call(|eb| {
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
        sift_pg_base::pg::frame::global::call(|eb| {
            scan::sift_pg_f2scan_f2_store_open(heap.cast(), (&raw mut sr_ptr1).cast(), eb)
        });
        sift_f2_store_bind_quals(
            &*heap,
            sr_ptr1.cast::<sift_pg_table::types::CSiftF2Store>().as_ref(),
            &mut *q.cast(),
            econtext.as_mut(),
        );
    }
}
type HybridScanRef<'a> = crate::preagg::core::views::ValidRef<'a, CSiftHybridScan>;
fn begin_index_scan<'a>(s: HybridScanRef<'a>) -> &'a sift_abi::HostIndexScan {
    let s = s.0;
    let mut scan = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            scan::sift_pg_f2scan_index_beginscan(s.heap.cast(), s.index.cast(), s.snap.cast(), &mut scan, s.nkeys, eb)
        });
        sift_pg_base::pg::frame::global::call(|eb| scan::sift_pg_f2scan_index_rescan(scan, s.keys, s.nkeys, eb));
        &*scan
    }
}
