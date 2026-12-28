use crate::common::pfree;
use crate::leaf::pg::{CF2Batch, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    cbs_main, expr, f2_cur_mcxt, f2_mcxt_switch, f2_palloc_in, scan, sift_f2as_bare_datum,
    sift_f2as_invariant, sift_f2as_jsonb_datum, sift_f2as_key_numeric, sift_f2as_numeric_exception,
    sift_f2as_values_datum,
};
use crate::leaf::trampolines::{
    sift_f2_scan_sink_maybe, sift_f2_scan_survey, sift_f2_store_bind_quals,
    sift_f2_store_compile_quals,
};
use crate::proj::host_store::CSiftStoreQuals;
pub use crate::proj::ord::*;
use crate::scan::bridge::{sift_f2_scan_set_ext_preds, sift_f2_scan_set_heap_decide};
use crate::scan::fetch_part::sift_f2_scan_set_bridge;
use crate::source::pred::CColView;
use crate::stats::colstat::{sift_agg_vis_init, sift_agg_vis_trusted};
pub use crate::two::preagg::*;
use core::ffi::{c_int, c_void};
use sift_pg_core::sys::root::col::abi::SiftColValue;

use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{
    SIFT_COLT_NUMERIC, SIFT_COLT_VARLENA, SIFT_COLTAG_JNULL, SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::pg::FLOAT4OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_table::types::CSiftF2Store;
#[inline]
fn sift_col_def_value_lanes_rs(d: &CColDef) -> usize {
    let arrlen_head = d.r#type == SIFT_COLT_VARLENA && d.lanes == 2 && (d.flags & 0x0004) == 0;
    let has_shape = d.lane == 0 && d.r#type == SIFT_COLT_VARLENA && (d.flags & 0x0004) != 0;
    if arrlen_head || has_shape || d.lanes < 2 {
        1
    } else {
        usize::from(d.lanes)
    }
}
#[inline]
unsafe fn f2as_leaf_val_rs(cv: &CColView, r: usize) -> SiftColValue {
    let mut v = SiftColValue::zero();
    unsafe {
        v.isnull = *cv.isnull.add(r);
        if !cv.tag.is_null() {
            v.tag = *cv.tag.add(r);
        }
        if !v.isnull {
            if cv.kind == SIFT_CELL_INT {
                v.v.i = *cv.i.add(r);
            } else if cv.kind == SIFT_CELL_F8 {
                v.v.f = *cv.f.add(r);
            } else {
                v.v.s = *cv.s.add(r);
                v.len = *cv.slen.add(r);
            }
        }
    }
    v
}
#[inline]
fn f4_to_datum(v: f64) -> usize {
    let f = v as f32;
    f.to_bits() as usize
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
        let hr = { &*cv };
        if { (*def).r#type } != SIFT_COLT_NUMERIC || hr.tag.is_null() || { *hr.tag.add(r as usize) }
            == 0
        {
            return false;
        }
        let old = { f2_mcxt_switch(cx.cast()) };
        let mut req =
            sift_pg_base::req!(expr::F2AsNumericException; row: r, view: (cv.cast_mut()).cast());
        let st = { sift_f2as_numeric_exception(&mut req, err) };
        let _ = { f2_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            return false;
        }
        {
            *d = req.datum as usize
        };
        true
    }
}
struct F2IndexDatumErrArgs {
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: *mut SiftErrBuf,
}
#[inline]
unsafe fn f2_index_datum_err(
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    head: *const CColView,
    r: c_int,
    F2IndexDatumErrArgs { cx, d, err }: F2IndexDatumErrArgs,
) -> bool {
    unsafe {
        let mut vals = [SiftColValue::zero(); 8];
        let lanes = sift_col_def_value_lanes_rs(&*def).min(vals.len());
        for (out, col) in vals
            .iter_mut()
            .zip(sift_pg_base::guard::opt_slice(head, lanes))
        {
            *out = f2as_leaf_val_rs(col, r as usize);
        }
        if vals[0].isnull {
            return f2_num_exc_datum_err(&*(def), head, r, cx, &mut *(d), err);
        }
        let mut req = sift_pg_base::req!(expr::F2AsValuesDatum; type_id: typid, length: i32::from(typlen), by_value: typbyval, values: (def.cast_mut()).cast(), context: (vals.as_mut_ptr()).cast(), nulls: (cx).cast());
        if { sift_f2as_values_datum(&mut req, err) } != SiftStatus::Ok {
            return false;
        }
        {
            *d = req.datum as usize
        };
        true
    }
}
struct F2TableDatumErrArgs {
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: *mut SiftErrBuf,
}
unsafe fn f2_table_datum_err(
    F2TableDatumErrArgs {
        def,
        typid,
        typlen,
        bare,
        cv,
        r,
        cx,
        d,
        err,
    }: F2TableDatumErrArgs,
) -> bool {
    unsafe {
        let c = { &*cv };
        let ru = r as usize;
        if *c.isnull.add(ru) {
            return f2_num_exc_datum_err(def, cv, r, cx, d, err);
        }
        if c.kind == SIFT_CELL_INT {
            let iv = { *c.i.add(ru) };
            if { (*def).r#type } == SIFT_COLT_NUMERIC {
                let old = { f2_mcxt_switch(cx.cast()) };
                let mut req = expr::F2AsKeyNumeric {
                    scale: i32::from({ (*def).scale }),
                    key: iv,
                    ..Default::default()
                };
                let st = { sift_f2as_key_numeric(&mut req, err) };
                let _ = { f2_mcxt_switch(old) };
                if st != SiftStatus::Ok {
                    return false;
                }
                {
                    *d = req.datum as usize
                };
            } else {
                {
                    *d = match typlen {
                        1 => (iv as u8) as usize,
                        2 => (iv as u16) as usize,
                        4 => (iv as u32) as usize,
                        _ => iv as usize,
                    };
                }
            }
        } else if c.kind == SIFT_CELL_F8 {
            let fv = { *c.f.add(ru) };
            {
                *d = if typid == FLOAT4OID {
                    f4_to_datum(fv)
                } else {
                    fv.to_bits() as usize
                };
            }
        } else if bare && (c.tag.is_null() || { *c.tag.add(ru) } != SIFT_COLTAG_WIDE_BLOB) {
            let mut req = expr::F2AsBareDatum {
                type_id: typid,
                view: ({ *c.s.add(ru) }.cast_mut()).cast(),
                row: { *c.slen.add(ru) },
                context: (cx).cast(),
                ..Default::default()
            };
            if { sift_f2as_bare_datum(&mut req, err) } != SiftStatus::Ok {
                return false;
            }
            {
                *d = req.datum as usize
            };
        } else {
            let slen = { *c.slen.add(ru) } as usize;
            let dst = { f2_palloc_in(cx, slen, false, err) };
            if crate::common::err_failed(err) {
                return false;
            }
            {
                if slen > 0 {
                    ptr::copy_nonoverlapping((*c.s.add(ru)).cast::<u8>(), dst.cast::<u8>(), slen);
                }
                *d = dst as usize;
            }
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
            ok = f2_index_datum_err(
                def,
                typid,
                typlen,
                typbyval,
                head,
                r,
                F2IndexDatumErrArgs { cx, d, err: eb },
            );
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
            ok = f2_table_datum_err(F2TableDatumErrArgs {
                def,
                typid,
                typlen,
                bare,
                cv,
                r,
                cx,
                d,
                err: eb,
            });
            crate::common::err_status(eb)
        });
    }
    ok
}
#[derive(Debug)]
pub struct SiftF2asPgDatumOneArgs {
    pub kind: c_int,
    pub def: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef,
    pub typid: u32,
    pub typlen: i16,
    pub flag: bool,
    pub cv: *const CColView,
    pub r: c_int,
    pub cx: *mut HostMemCtx,
    pub d: *mut usize,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_datum_one(
    SiftF2asPgDatumOneArgs {
        kind,
        def,
        typid,
        typlen,
        flag,
        cv,
        r,
        cx,
        d,
        err,
    }: SiftF2asPgDatumOneArgs,
) -> bool {
    unsafe {
        if kind == 0 {
            return f2_index_datum_err(
                def.cast(),
                typid,
                typlen,
                flag,
                cv,
                r,
                F2IndexDatumErrArgs { cx, d, err },
            );
        }
        if kind == 1 {
            return f2_table_datum_err(F2TableDatumErrArgs {
                def: def.cast(),
                typid,
                typlen,
                bare: flag,
                cv,
                r,
                cx,
                d,
                err,
            });
        }
        let c = { &*cv };
        let ru = r as usize;
        if !{ *c.isnull.add(ru) } {
            let mut req = sift_pg_base::req!(expr::F2AsJsonbDatum; is_string: true, view: (cv.cast_mut()).cast(), row: r);
            if { sift_f2as_jsonb_datum(&mut req, err) } != SiftStatus::Ok {
                return false;
            }
            {
                *d = req.datum as usize
            };
            true
        } else if !c.xpay.is_null() && !{ *c.xpay.add(ru) }.is_null() {
            let xl = { *c.xplen.add(ru) } as usize;
            let dst = { f2_palloc_in(ptr::null_mut(), xl, false, err) };
            if crate::common::err_failed(err) {
                return false;
            }
            {
                ptr::copy_nonoverlapping((*c.xpay.add(ru)).cast::<u8>(), dst.cast::<u8>(), xl);
                *d = dst as usize;
            }
            true
        } else if !c.tag.is_null() && { *c.tag.add(ru) } == SIFT_COLTAG_JNULL {
            let mut req = sift_pg_base::req!(expr::F2AsJsonbDatum; is_string: false);
            if { sift_f2as_jsonb_datum(&mut req, err) } != SiftStatus::Ok {
                return false;
            }
            {
                *d = req.datum as usize
            };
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
    vis: [u64; 19],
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
        let any = { f2_palloc_in(ptr::null_mut(), words.max(1) * 8, false, &mut eb) }.cast::<u64>();
        if crate::common::err_failed(&eb) {
            {
                pg_rs_call(ptr::null_mut(), |_| crate::common::err_status(&eb))
            };
            return;
        }
        {
            pg_rs_call(ptr::null_mut(), |e| {
                scan::sift_pg_f2scan_agg_vis_part(
                    (a.vis.as_mut_ptr()).cast(),
                    (b.part.cast_mut()).cast(),
                    e,
                )
            });
            for w in 0..words {
                *any.add(w) = *b.live.add(w) | *b.maybe.add(w);
            }
            hb.live = any;
            hb.maybe = b.maybe;
            hb.score = b.scores;
            hb.vm_trusted = Some(sift_agg_vis_trusted);
            hb.vm_arg = a.vis.as_mut_ptr().cast();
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
    } = unsafe { *s };
    let mut a = F2AsHybridArg {
        sink,
        arg,
        table: index.is_null(),
        vis: [0; 19],
    };
    let cbs = { cbs_main() };
    let hybrid_cb = cbs[5]; // f2as_hybrid_sink_cb
    if a.table {
        let q = unsafe { &*q.cast::<CSiftStoreQuals>() };
        let mut store = ptr::null_mut();
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                scan::sift_pg_f2scan_f2_store_open(heap, &mut store, eb)
            })
        };
        let store = store.cast::<CSiftF2Store>();
        let ncols = unsafe { (*store).ncols };
        let mut nan_leaves = ptr::null_mut();
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                nan_leaves = f2_palloc_in(ptr::null_mut(), (ncols.max(1)) as usize, true, eb);
                crate::common::err_status(eb)
            });
            for i in 0..nleaves.max(0) as usize {
                *nan_leaves.cast::<bool>().add(*leaves.add(i) as usize) = true;
            }
        }
        if q.recheck {
            let mut er = expr::F2AsInvariant {
                ..Default::default()
            };
            er.message = c"sift: hybrid scan of table with undecidable qual"
                .as_ptr()
                .cast_mut();
            unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_f2as_invariant(&mut er, eb)) };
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
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    scan::sift_pg_f2scan_f2_store_scan_sink(
                        (&raw mut opts).cast(),
                        hybrid_cb.cast(),
                        (&raw mut a).cast(),
                        eb,
                    )
                })
            };
        }
        return;
    }
    unsafe {
        sift_agg_vis_init(a.vis.as_mut_ptr().cast(), f2_cur_mcxt());
        let mut mr_value0: u64 = Default::default();
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_f2_manifest_meta(index.cast(), false, &raw mut mr_value0, eb)
        });
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_agg_vis_fence(
                (a.vis.as_mut_ptr()).cast(),
                index.cast(),
                snap.cast(),
                mr_value0,
                eb,
            )
        });
        let scan = begin_index_scan(heap, index, snap, keys, nkeys);
        if n_ext_preds > 0 || !bridge.is_null() {
            sift_f2_scan_set_ext_preds(scan, ext_preds.cast(), n_ext_preds, parts_skipped);
        }
        if !bridge.is_null() {
            sift_f2_scan_set_bridge(scan.cast(), bridge.cast(), g_seen, g_skip);
            if heap_decide {
                sift_f2_scan_set_heap_decide(scan);
            }
        }
        sift_f2_scan_sink_maybe(scan.cast(), hybrid_cb, (&raw mut a).cast(), leaves, nleaves);
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_index_endscan(scan.cast(), eb)
        });
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_agg_vis_free((a.vis.as_mut_ptr()).cast(), eb)
        });
    }
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_hybrid_survey(s: *const CSiftHybridScan) -> u64 {
    unsafe {
        let CSiftHybridScan {
            heap,
            index,
            snap,
            keys,
            nkeys,
            ext_preds,
            n_ext_preds,
            ..
        } = *s;
        {
            let scan = begin_index_scan(heap, index, snap, keys, nkeys);
            if n_ext_preds > 0 {
                sift_f2_scan_set_ext_preds(scan, ext_preds.cast(), n_ext_preds, ptr::null_mut());
            }
            let n = sift_f2_scan_survey(scan.cast());
            pg_rs_call(ptr::null_mut(), |eb| {
                scan::sift_pg_f2scan_index_endscan(scan.cast(), eb)
            });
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
        sift_f2_store_compile_quals(
            heap.cast(),
            sr_ptr1.cast(),
            indexqual.cast(),
            jsonqual.cast(),
            cx,
            q.cast(),
        );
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
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
) -> *mut sift_abi::HostIndexScan {
    let mut scan = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_index_beginscan(
                heap.cast(),
                index.cast(),
                snap.cast(),
                &mut scan,
                nkeys,
                eb,
            )
        });
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_index_rescan(scan, keys, nkeys, eb)
        });
    }
    scan
}
