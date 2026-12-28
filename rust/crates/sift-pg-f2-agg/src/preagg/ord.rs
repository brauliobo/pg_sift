use crate::common::pfree;
use crate::leaf::pg::CF2Batch;
use crate::leaf::pg::CSiftStoreScanOpts;
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_main, f2_cur_mcxt, f2_mcxt_switch, f2_op_err, f2_palloc_in,
    sift_f2as_bare_datum, sift_f2as_invariant, sift_f2as_jsonb_datum, sift_f2as_key_numeric,
    sift_f2as_numeric_exception, sift_f2as_values_datum,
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
use sift_pg_agg_abi::sys::hybrid_driver::CSiftHybridBatch;
use sift_pg_agg_plan::plan::hybrid::state::CSiftHybridScan;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SiftColValue;

use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{
    SIFT_COLT_NUMERIC, SIFT_COLT_VARLENA, SIFT_COLTAG_JNULL, SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::pg::FLOAT4OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::abi::base::CColDef;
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
    def: &CColDef,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: &mut usize,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let hr = &*cv;
        if def.r#type != SIFT_COLT_NUMERIC || hr.tag.is_null() || *hr.tag.add(r as usize) == 0 {
            return false;
        }
        let old = f2_mcxt_switch(cx);
        let mut req = SiftF2AsPgReq::default().i(1, r).p(0, cv.cast_mut());
        let st = sift_f2as_numeric_exception(&mut req, err);
        let _ = f2_mcxt_switch(old);
        if st != SiftStatus::Ok {
            return false;
        }
        *d = req.u64s[0] as usize;
        true
    }
}
struct F2IndexDatumErrArgs<'a0> {
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: &'a0 mut SiftErrBuf,
}
#[inline]
unsafe fn f2_index_datum_err(
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    head: *const CColView,
    r: c_int,
    F2IndexDatumErrArgs { cx, d, err }: F2IndexDatumErrArgs<'_>,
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
        let mut req = SiftF2AsPgReq::default()
            .u(0, typid)
            .i(1, i32::from(typlen))
            .b(0, typbyval)
            .p(0, def.cast_mut())
            .p(1, vals.as_mut_ptr())
            .p(2, cx);
        if sift_f2as_values_datum(&mut req, err) != SiftStatus::Ok {
            return false;
        }
        *d = req.u64s[0] as usize;
        true
    }
}
struct F2TableDatumErrArgs<'a0> {
    def: *const CColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: &'a0 mut SiftErrBuf,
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
    }: F2TableDatumErrArgs<'_>,
) -> bool {
    unsafe {
        let (c, ru) = (&*cv, r as usize);
        if *c.isnull.add(ru) {
            return f2_num_exc_datum_err(&*(def), cv, r, cx, &mut *(d), err);
        }
        if c.kind == SIFT_CELL_INT {
            let iv = *c.i.add(ru);
            if { (*def).r#type } == SIFT_COLT_NUMERIC {
                let old = f2_mcxt_switch(cx);
                let mut req = SiftF2AsPgReq::default()
                    .i(1, i32::from((*def).scale))
                    .i64v(0, iv);
                let st = sift_f2as_key_numeric(&mut req, err);
                let _ = f2_mcxt_switch(old);
                if st != SiftStatus::Ok {
                    return false;
                }
                *d = req.u64s[0] as usize;
            } else {
                *d = match typlen {
                    1 => (iv as u8) as usize,
                    2 => (iv as u16) as usize,
                    4 => (iv as u32) as usize,
                    _ => iv as usize,
                };
            }
        } else if c.kind == SIFT_CELL_F8 {
            let fv = *c.f.add(ru);
            *d = if typid == FLOAT4OID {
                f4_to_datum(fv)
            } else {
                fv.to_bits() as usize
            };
        } else if bare && (c.tag.is_null() || *c.tag.add(ru) != SIFT_COLTAG_WIDE_BLOB) {
            let mut req = SiftF2AsPgReq::default()
                .u(0, typid)
                .p(0, (*c.s.add(ru)).cast_mut())
                .u(1, *c.slen.add(ru))
                .p(1, cx);
            if sift_f2as_bare_datum(&mut req, err) != SiftStatus::Ok {
                return false;
            }
            *d = req.u64s[0] as usize;
        } else {
            let slen = (*c.slen.add(ru)) as usize;
            let dst = f2_palloc_in(cx, slen, false, err);
            if crate::common::err_failed(err) {
                return false;
            }
            if slen > 0 {
                ptr::copy_nonoverlapping((*c.s.add(ru)).cast::<u8>(), dst.cast::<u8>(), slen);
            }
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
        pg_global::call(|eb| {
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
        pg_global::call(|eb| {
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
pub struct SiftF2asPgDatumOneArgs<'a0> {
    pub kind: c_int,
    pub def: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef,
    pub typid: u32,
    pub typlen: i16,
    pub flag: bool,
    pub cv: *const CColView,
    pub r: c_int,
    pub cx: *mut HostMemCtx,
    pub d: *mut usize,
    pub err: &'a0 mut SiftErrBuf,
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
    }: SiftF2asPgDatumOneArgs<'_>,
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
        let (c, ru) = (&*cv, r as usize);
        if !(*c.isnull.add(ru)) {
            let mut req = SiftF2AsPgReq::default()
                .b(0, true)
                .p(0, cv.cast_mut())
                .i(1, r);
            if sift_f2as_jsonb_datum(&mut req, err) != SiftStatus::Ok {
                return false;
            }
            *d = req.u64s[0] as usize;
            true
        } else if !c.xpay.is_null() && !(*c.xpay.add(ru)).is_null() {
            let xl = (*c.xplen.add(ru)) as usize;
            let dst = f2_palloc_in(ptr::null_mut(), xl, false, err);
            if crate::common::err_failed(err) {
                return false;
            }
            ptr::copy_nonoverlapping((*c.xpay.add(ru)).cast::<u8>(), dst.cast::<u8>(), xl);
            *d = dst as usize;
            true
        } else if !c.tag.is_null() && *c.tag.add(ru) == SIFT_COLTAG_JNULL {
            let mut req = SiftF2AsPgReq::default().b(0, false);
            if sift_f2as_jsonb_datum(&mut req, err) != SiftStatus::Ok {
                return false;
            }
            *d = req.u64s[0] as usize;
            true
        } else {
            false
        }
    }
}
/* ---- Hybrid scan / survey / zone quals ---- */
#[repr(C)]
struct F2AsHybridArg {
    sink: unsafe extern "C" fn(*mut c_void, *const c_void),
    arg: *mut c_void,
    table: bool,
    _pad: [u8; 7],
    vis: [u64; 19], // AggVisMap == 152 bytes
}
pub(crate) unsafe fn f2as_hybrid_sink_rs(arg: *mut c_void, b_p: *mut c_void) {
    unsafe {
        let (a, b) = (&mut *arg.cast::<F2AsHybridArg>(), &*b_p.cast::<CF2Batch>());
        let mut hb: CSiftHybridBatch = FromZeros::new_zeroed();
        hb.tid = b.tid;
        hb.live = b.live;
        hb.n = b.n;
        hb.cols = b.views.cast();
        hb.exact_vis = a.table;
        if a.table {
            (a.sink)(a.arg, (&raw const hb).cast());
            return;
        }
        let words = ((b.n.max(0) as usize) + 63) / 64;
        let mut eb = SiftErrBuf::default();
        let any = f2_palloc_in(ptr::null_mut(), words.max(1) * 8, false, &mut eb).cast::<u64>();
        if crate::common::err_failed(&eb) {
            pg_global::call(|_| crate::common::err_status(&eb));
            return;
        }
        let mut vr = SiftF2AsPgReq::sub(8).ptrs((a.vis.as_mut_ptr(), b.part.cast_mut()));
        pg_global::call(|e| f2_op_err(10, &mut vr, e));
        let live = sift_pg_base::guard::opt_slice(b.live, words);
        let maybe = sift_pg_base::guard::opt_slice(b.maybe, words);
        let out = core::slice::from_raw_parts_mut(any.cast::<core::mem::MaybeUninit<u64>>(), words);
        for ((out, l), m) in out.iter_mut().zip(live).zip(maybe) {
            out.write(l | m);
        }
        hb.live = any;
        hb.maybe = b.maybe;
        hb.score = b.scores;
        hb.vm_trusted = Some(sift_agg_vis_trusted);
        hb.vm_arg = a.vis.as_mut_ptr().cast();
        (a.sink)(a.arg, (&raw const hb).cast());
        pfree(any.cast());
    }
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_hybrid_scan(
    s: *const c_void,
    sink: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        let scan = &*s.cast::<CSiftHybridScan>();
        let heap = scan.heap;
        let index: *mut HostRel = scan.index;
        let snap: *mut sift_abi::HostSnap = scan.snap;
        let keys: *mut c_void = scan.keys;
        let nkeys: c_int = scan.nkeys;
        let leaves: *const c_int = scan.leaves;
        let nleaves: c_int = scan.nleaves;
        let bridge: *const c_void = scan.bridge;
        let g_seen: *mut u64 = scan.granules_seen;
        let g_skip: *mut u64 = scan.granules_skipped;
        let sink_fn: unsafe extern "C" fn(*mut c_void, *const c_void) = *(&raw const sink).cast();
        let mut a = F2AsHybridArg {
            sink: sink_fn,
            arg,
            table: index.is_null(),
            _pad: [0; 7],
            vis: [0; 19],
        };
        let cbs = cbs_main();
        let hybrid_cb = cbs[5]; // f2as_hybrid_sink_cb
        if a.table {
            let q = scan.quals.cast::<CSiftStoreQuals>();
            let mut sr = SiftF2AsPgReq::sub(2).p(0, heap);
            pg_global::call(|eb| f2_op_err(3, &mut sr, eb));
            let store = sr.p[1].cast::<sift_pg_table::types::CSiftF2Store>();
            let ncols: c_int = (*store).ncols;
            let mut nan_leaves = ptr::null_mut();
            pg_global::call(|eb| {
                nan_leaves = f2_palloc_in(ptr::null_mut(), (ncols.max(1)) as usize, true, eb);
                crate::common::err_status(eb)
            });
            for i in 0..nleaves.max(0) as usize {
                *nan_leaves.cast::<bool>().add(*leaves.add(i) as usize) = true;
            }
            let recheck: bool = (*q).recheck;
            if recheck {
                let mut er = SiftF2AsPgReq::default();
                er.p[0] = c"sift: hybrid scan of table with undecidable qual"
                    .as_ptr()
                    .cast_mut()
                    .cast();
                pg_global::call(|eb| sift_f2as_invariant(&mut er, eb));
                return;
            }
            let possible: bool = (*q).possible;
            if possible {
                let mut opts: CSiftStoreScanOpts = FromZeros::new_zeroed();
                opts.rel = heap;
                opts.store = store;
                opts.snap = snap;
                opts.preds = (*q).preds.cast();
                opts.npreds = (*q).npreds;
                opts.leaves = leaves;
                opts.nleaves = nleaves;
                opts.nan_leaves = nan_leaves.cast();
                opts.bridge = bridge.cast();
                opts.bridge_seen = g_seen;
                opts.bridge_skipped = g_skip;
                let op = &raw mut opts;
                let mut r = SiftF2AsPgReq::sub(7).ptrs((op, hybrid_cb, &raw mut a));
                pg_global::call(|eb| f2_op_err(9, &mut r, eb));
            }
            return;
        }
        let ext_preds: *const c_void = scan.ext_preds.cast();
        let n_ext_preds: c_int = scan.n_ext_preds;
        let parts_skipped: *mut u64 = scan.parts_skipped;
        let heap_decide: bool = scan.heap_decide;
        {
            sift_agg_vis_init(a.vis.as_mut_ptr().cast(), f2_cur_mcxt());
            let mut mr = SiftF2AsPgReq::sub(11).b(0, false).p(0, index);
            pg_global::call(|eb| f2_op_err(4, &mut mr, eb));
            let mut fr = SiftF2AsPgReq::sub(6)
                .ptrs((a.vis.as_mut_ptr(), index, snap))
                .u64v(0, mr.u64s[0]);
            pg_global::call(|eb| f2_op_err(10, &mut fr, eb));
            let mut br = SiftF2AsPgReq::sub(0).i(1, nkeys).ptrs((heap, index, snap));
            pg_global::call(|eb| f2_op_err(9, &mut br, eb));
            let scan = br.p[3];
            let mut rr = SiftF2AsPgReq::sub(1).i(1, nkeys).ptrs((scan, keys));
            pg_global::call(|eb| f2_op_err(9, &mut rr, eb));
            if n_ext_preds > 0 || !bridge.is_null() {
                sift_f2_scan_set_ext_preds(scan, ext_preds.cast(), n_ext_preds, parts_skipped);
            }
            if !bridge.is_null() {
                sift_f2_scan_set_bridge(scan, bridge, g_seen, g_skip);
                if heap_decide {
                    sift_f2_scan_set_heap_decide(scan);
                }
            }
            sift_f2_scan_sink_maybe(scan.cast(), hybrid_cb, (&raw mut a).cast(), leaves, nleaves);
            let mut er = SiftF2AsPgReq::sub(2).p(0, scan);
            pg_global::call(|eb| f2_op_err(9, &mut er, eb));
            let mut vr = SiftF2AsPgReq::sub(7).p(0, a.vis.as_mut_ptr());
            pg_global::call(|eb| f2_op_err(10, &mut vr, eb));
        }
    }
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_hybrid_survey(s: *const c_void) -> u64 {
    unsafe {
        let scan = &*s.cast::<CSiftHybridScan>();
        let heap = scan.heap;
        let index: *mut HostRel = scan.index;
        let snap: *mut sift_abi::HostSnap = scan.snap;
        let keys: *mut c_void = scan.keys;
        let nkeys: c_int = scan.nkeys;
        let ext_preds: *const c_void = scan.ext_preds.cast();
        let n_ext_preds: c_int = scan.n_ext_preds;
        {
            let mut br = SiftF2AsPgReq::sub(0).i(1, nkeys).ptrs((heap, index, snap));
            pg_global::call(|eb| f2_op_err(9, &mut br, eb));
            let scan = br.p[3];
            let mut rr = SiftF2AsPgReq::sub(1).i(1, nkeys).ptrs((scan, keys));
            pg_global::call(|eb| f2_op_err(9, &mut rr, eb));
            if n_ext_preds > 0 {
                sift_f2_scan_set_ext_preds(scan, ext_preds.cast(), n_ext_preds, ptr::null_mut());
            }
            let n = sift_f2_scan_survey(scan.cast());
            let mut er = SiftF2AsPgReq::sub(2).p(0, scan);
            pg_global::call(|eb| f2_op_err(9, &mut er, eb));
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
    let mut sr = SiftF2AsPgReq::sub(2).p(0, heap);
    unsafe {
        pg_global::call(|eb| {
            q = f2_palloc_in(cx, 56, true, eb);
            crate::common::err_status(eb)
        });
        pg_global::call(|eb| f2_op_err(3, &mut sr, eb));
        sift_f2_store_compile_quals(heap.cast(), sr.p[1].cast(), indexqual, jsonqual, cx, q);
    }
    q
}
pub(crate) unsafe extern "C" fn sift_f2as_pg_zone_bind_quals_tramp(
    heap: *mut HostRel,
    q: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
) {
    let mut sr = SiftF2AsPgReq::sub(2).p(0, heap);
    unsafe {
        pg_global::call(|eb| f2_op_err(3, &mut sr, eb));
        sift_f2_store_bind_quals(heap.cast(), sr.p[1].cast(), q, econtext.cast());
    }
}
