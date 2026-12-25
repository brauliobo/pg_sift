#![allow(unused_imports)]
//! Rust port of direct datum, hybrid scan, preagg cover, two_preagg_ctx, and
//! callback helpers previously in `src/host_pg/f2_agg_pg_f2as.c` / `_ord.c` / `_scan.c` / `_sink.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_I32, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64,
};
use sift_abi::col::{
    SIFT_COLT_NUMERIC, SIFT_COLT_VARLENA, SIFT_COLTAG_JNULL, SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

pub use super::migrated_ord_ops::*;
use super::pg_bridge_a::{sift_f2as_pg_mcxt_delete, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use super::pg_leaf::CF2Batch;
use super::pg_req::{
    SiftF2AsPgReq, cbs_main, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err, f2_ext1, f2_ext2,
    f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_aligned,
    f2_palloc_in, f2_pred_implied, f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open,
    f2_slot_op, f2_type_oid, ptr_off_mut, rd_off, wr_off,
};
use super::trampolines::{
    sift_f2_scan_sink_maybe, sift_f2_scan_survey, sift_f2_store_bind_quals,
    sift_f2_store_compile_quals,
};
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2_derived_compact_ffi::scope::sift_scope_router_wants_part;
use crate::f2d_storage_ffi::abi::{CColDef, CColValue};
use crate::f2d_storage_ffi::abi_structs::CSiftF2PartPin;
use crate::f2e_f2agg_ffi::colstat::{sift_agg_vis_init, sift_agg_vis_trusted};
use crate::f2e_f2agg_ffi::preagg_elem_month::plan::sift_agg_preagg_star_vec_type;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_bridge::{sift_f2_scan_set_ext_preds, sift_f2_scan_set_heap_decide};
use crate::flip5_agg_exec::gather::sift_gather_width;
use crate::r3_aex_ffi::unnest_leaf_ffi::sift_agg_month_unit_stride;
use crate::r3_core_ffi::core_entry_pg_ops::sift_catalog;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_release;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::agg_two_core_ffi::spine::{
    two_preagg_find_month_leaf, two_preagg_joins_ok,
};
use crate::r3_f2as_ffi::agg_two_fold_ffi::par_batch::two_preagg_batch_init;
use crate::r3_f2as_ffi::scan_fetch_part::sift_f2_scan_set_bridge;

const SIFT_PREAGG_PART: c_int = 0;
const SIFT_PREAGG_GRANULE: c_int = 1;
const SIFT_PREAGG_UNIT_WHOLE_PART: c_int = 1;
const SIFT_PREAGG_UNIT_SINGLE_GRAN: c_int = 3;
const SIFT_GVIS_SETTLED: c_int = 1;
const SIFT_PART_ID_ANY: u32 = u32::MAX;
const SIFT_MUNIT_MONTH: c_int = 0;
const SAGG_J_RANGE_SMALL: c_int = 5;
const STWO_KEY_NONE: u8 = 0;
const STWO_KEY_ELEM: u8 = 1;
const STWO_KEY_RDIM_PAY: u8 = 2;
const STWO_KEY_DIM: u8 = 6;
const STWO_KEY_JEXPR: u8 = 7;
const STWO_KEY_DERIVE: u8 = 8;
const STWO_KEY_CONST: u8 = 9;
const STWO_KEY_SPINE: u8 = 10;
const SIFT_VEC_PAD: usize = 64;
const SIFT_VEC_ALIGN: usize = 64;

unsafe extern "C" {
    fn pfree(ptr: *mut c_void);
    fn MemoryContextReset(cx: *mut HostMemCtx);
    fn RecoveryInProgress() -> bool;
    fn sift_agg_key_generic(spec: *const c_void, col: *const c_void) -> bool;
    fn sift_f2pg_two_sort_stored(ctx: *mut c_void, err: *mut SiftErrBuf);
    fn two_preagg_open_stored(ctx: *mut c_void);
    fn two_preagg_close_stored(ctx: *mut c_void);
    fn two_preagg_try_granule(arg: *mut c_void, o: *const c_void) -> bool;
    fn two_preagg_batch_flush(arg: *mut c_void);
    fn sift_agg_par_end(par: *mut c_void);
    #[cfg(feature = "testing")]
    static mut sift_preagg_read_stats: [u64; 32];
}

pub use super::migrated_two_preagg::*;

#[inline]
unsafe fn sift_col_def_value_lanes_rs(d: &CColDef) -> usize {
    let arrlen_head = d.r#type == SIFT_COLT_VARLENA && d.lanes == 2 && (d.flags & 0x0004) == 0;
    let has_shape = d.lane == 0 && d.r#type == SIFT_COLT_VARLENA && (d.flags & 0x0004) != 0;
    if arrlen_head || has_shape || d.lanes < 2 {
        1
    } else {
        usize::from(d.lanes)
    }
}

#[inline]
unsafe fn f2as_leaf_val_rs(cv: &CColView, r: usize) -> CColValue {
    let mut v = MaybeUninit::<CColValue>::zeroed();
    let p = v.as_mut_ptr().cast::<c_void>();
    unsafe {
        let isnull = *cv.isnull.add(r);
        let tag = if !cv.tag.is_null() {
            *cv.tag.add(r)
        } else {
            0u8
        };
        wr_off(p, 24, isnull); // SiftColValue.isnull at offset 24
        wr_off(p, 44, tag); // SiftColValue.tag at offset 44
        if !isnull {
            if cv.kind as u32 == SIFT_CELL_INT {
                wr_off(p, 0, *cv.i.add(r));
            } else if cv.kind as u32 == SIFT_CELL_F8 {
                wr_off(p, 0, *cv.f.add(r));
            } else {
                wr_off(p, 0, *cv.s.add(r));
                wr_off(p, 8, *cv.slen.add(r));
            }
        }
        v.assume_init()
    }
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
    let hr = unsafe { &*cv };
    if unsafe { (*def).r#type } != SIFT_COLT_NUMERIC
        || hr.tag.is_null()
        || unsafe { *hr.tag.add(r as usize) } == 0
    {
        return false;
    }
    let old = unsafe { f2_mcxt_switch(cx.cast()) };
    let mut req = SiftF2AsPgReq::sub(1).i(1, r).p(0, cv.cast_mut().cast());
    let st = unsafe { f2_ext_err(4, &mut req, err) };
    let _ = unsafe { f2_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        return false;
    }
    unsafe { *d = req.u64s[0] as usize };
    true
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
    let mut vals = [MaybeUninit::<CColValue>::zeroed(); 8];
    let lanes = unsafe { sift_col_def_value_lanes_rs(&*def) };
    let ru = r as usize;
    for k in 0..lanes.min(8) {
        vals[k].write(unsafe { f2as_leaf_val_rs(&*head.add(k), ru) });
    }
    let v0_null: bool = unsafe { rd_off(vals[0].as_ptr().cast(), 24) };
    if v0_null {
        return unsafe { f2_num_exc_datum_err(def, head, r, cx, d, err) };
    }
    let mut req = SiftF2AsPgReq::sub(0)
        .u(0, typid)
        .i(1, i32::from(typlen))
        .b(0, typbyval)
        .p(0, def.cast_mut().cast())
        .p(1, vals.as_mut_ptr().cast())
        .p(2, cx.cast());
    if unsafe { f2_ext_err(4, &mut req, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe { *d = req.u64s[0] as usize };
    true
}

#[inline]
#[allow(clippy::too_many_arguments)]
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
    let c = unsafe { &*cv };
    let ru = r as usize;
    if unsafe { *c.isnull.add(ru) } {
        return unsafe { f2_num_exc_datum_err(def, cv, r, cx, d, err) };
    }
    if c.kind as u32 == SIFT_CELL_INT {
        let iv = unsafe { *c.i.add(ru) };
        if unsafe { (*def).r#type } == SIFT_COLT_NUMERIC {
            let old = unsafe { f2_mcxt_switch(cx.cast()) };
            let mut req = SiftF2AsPgReq::sub(2)
                .i(1, i32::from(unsafe { (*def).scale }))
                .i64v(0, iv);
            let st = unsafe { f2_ext_err(4, &mut req, err) };
            let _ = unsafe { f2_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                return false;
            }
            unsafe { *d = req.u64s[0] as usize };
        } else {
            unsafe {
                *d = match typlen {
                    1 => (iv as u8) as usize,
                    2 => (iv as u16) as usize,
                    4 => (iv as u32) as usize,
                    _ => iv as usize,
                };
            }
        }
    } else if c.kind as u32 == SIFT_CELL_F8 {
        let fv = unsafe { *c.f.add(ru) };
        unsafe {
            *d = if typid == FLOAT4OID {
                f4_to_datum(fv)
            } else {
                fv.to_bits() as usize
            };
        }
    } else if bare && (c.tag.is_null() || unsafe { *c.tag.add(ru) } != SIFT_COLTAG_WIDE_BLOB) {
        let mut req = SiftF2AsPgReq::sub(5)
            .u(0, typid)
            .p(0, unsafe { *c.s.add(ru) }.cast_mut().cast())
            .u(1, unsafe { *c.slen.add(ru) })
            .p(1, cx.cast());
        if unsafe { f2_ext_err(4, &mut req, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *d = req.u64s[0] as usize };
    } else {
        let slen = unsafe { *c.slen.add(ru) } as usize;
        let dst = unsafe { f2_palloc_in(cx.cast(), slen, false, err) };
        if super::err_failed(err) {
            return false;
        }
        unsafe {
            if slen > 0 {
                ptr::copy_nonoverlapping((*c.s.add(ru)).cast::<u8>(), dst.cast::<u8>(), slen);
            }
            *d = dst as usize;
        }
    }
    true
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
            super::err_status(eb)
        });
    }
    ok
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
            super::err_status(eb)
        });
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_datum_one(
    kind: c_int,
    def: *const crate::f2_part_l0_ffi::zone_verdict::SiftColDef,
    typid: u32,
    typlen: i16,
    flag: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d: *mut usize,
    err: *mut SiftErrBuf,
) -> bool {
    if kind == 0 {
        return unsafe { f2_index_datum_err(def.cast(), typid, typlen, flag, cv, r, cx, d, err) };
    }
    if kind == 1 {
        return unsafe { f2_table_datum_err(def.cast(), typid, typlen, flag, cv, r, cx, d, err) };
    }
    let c = unsafe { &*cv };
    let ru = r as usize;
    if !unsafe { *c.isnull.add(ru) } {
        let mut req = SiftF2AsPgReq::sub(6)
            .b(0, true)
            .p(0, cv.cast_mut().cast())
            .i(1, r);
        if unsafe { f2_ext_err(4, &mut req, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *d = req.u64s[0] as usize };
        true
    } else if !c.xpay.is_null() && !unsafe { *c.xpay.add(ru) }.is_null() {
        let xl = unsafe { *c.xplen.add(ru) } as usize;
        let dst = unsafe { f2_palloc_in(ptr::null_mut(), xl, false, err) };
        if super::err_failed(err) {
            return false;
        }
        unsafe {
            ptr::copy_nonoverlapping((*c.xpay.add(ru)).cast::<u8>(), dst.cast::<u8>(), xl);
            *d = dst as usize;
        }
        true
    } else if !c.tag.is_null() && unsafe { *c.tag.add(ru) } == SIFT_COLTAG_JNULL {
        let mut req = SiftF2AsPgReq::sub(6).b(0, false);
        if unsafe { f2_ext_err(4, &mut req, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *d = req.u64s[0] as usize };
        true
    } else {
        false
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
    let a = unsafe { &mut *arg.cast::<F2AsHybridArg>() };
    let b = unsafe { &*b_p.cast::<CF2Batch>() };
    let mut hb = [0u8; 80]; // SiftHybridBatch == 80 bytes
    let hbp = hb.as_mut_ptr().cast::<c_void>();
    if a.table {
        unsafe {
            wr_off(hbp, 0, b.tid);
            wr_off(hbp, 8, b.live);
            wr_off(hbp, 32, b.n);
            wr_off(hbp, 44, true); // exact_vis
            wr_off(hbp, 64, b.views);
            (a.sink)(a.arg, hbp);
        }
        return;
    }
    let words = ((b.n.max(0) as usize) + 63) / 64;
    let mut eb = SiftErrBuf::zeroed();
    let any =
        unsafe { f2_palloc_in(ptr::null_mut(), words.max(1) * 8, false, &mut eb) }.cast::<u64>();
    if super::err_failed(&eb) {
        unsafe { pg_rs_call(ptr::null_mut(), |_| super::err_status(&eb)) };
        return;
    }
    let mut vr = SiftF2AsPgReq::sub(8)
        .p(0, a.vis.as_mut_ptr().cast())
        .p(1, b.part.cast_mut().cast());
    unsafe {
        pg_rs_call(ptr::null_mut(), |e| f2_op_err(10, &mut vr, e));
        for w in 0..words {
            *any.add(w) = *b.live.add(w) | *b.maybe.add(w);
        }
        wr_off(hbp, 0, b.tid);
        wr_off(hbp, 8, any.cast_const());
        wr_off(hbp, 24, b.maybe);
        wr_off(hbp, 16, b.scores);
        wr_off(hbp, 32, b.n);
        wr_off(hbp, 44, false);
        wr_off(hbp, 48, sift_agg_vis_trusted as *const () as *const c_void);
        wr_off(hbp, 56, a.vis.as_mut_ptr().cast::<c_void>());
        wr_off(hbp, 64, b.views);
        (a.sink)(a.arg, hbp);
        pfree(any.cast());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2as_pg_hybrid_scan(
    s: *const c_void,
    sink: *const c_void,
    arg: *mut c_void,
) {
    let heap: *mut c_void = unsafe { rd_off(s, 0) };
    let index: *mut c_void = unsafe { rd_off(s, 8) };
    let snap: *mut c_void = unsafe { rd_off(s, 16) };
    let keys: *mut c_void = unsafe { rd_off(s, 24) };
    let nkeys: c_int = unsafe { rd_off(s, 32) };
    let leaves: *const c_int = unsafe { rd_off(s, 56) };
    let nleaves: c_int = unsafe { rd_off(s, 64) };
    let bridge: *const c_void = unsafe { rd_off(s, 72) };
    let g_seen: *mut u64 = unsafe { rd_off(s, 80) };
    let g_skip: *mut u64 = unsafe { rd_off(s, 88) };
    let sink_fn: unsafe extern "C" fn(*mut c_void, *const c_void) =
        unsafe { *(&raw const sink).cast() };
    let mut a = F2AsHybridArg {
        sink: sink_fn,
        arg,
        table: index.is_null(),
        _pad: [0; 7],
        vis: [0; 19],
    };
    let cbs = unsafe { cbs_main() };
    let hybrid_cb = cbs[5]; // f2as_hybrid_sink_cb
    if a.table {
        let q: *const c_void = unsafe { rd_off(s, 112) };
        let mut sr = SiftF2AsPgReq::sub(2).p(0, heap);
        unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_op_err(3, &mut sr, eb)) };
        let store = sr.p[1];
        let ncols: c_int = unsafe { rd_off(store, 180) };
        let mut nan_leaves = ptr::null_mut();
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                nan_leaves = f2_palloc_in(ptr::null_mut(), (ncols.max(1)) as usize, true, eb);
                super::err_status(eb)
            });
            for i in 0..nleaves.max(0) as usize {
                *nan_leaves.cast::<bool>().add(*leaves.add(i) as usize) = true;
            }
        }
        let recheck: bool = unsafe { rd_off(q, 29) };
        if recheck {
            let mut er = SiftF2AsPgReq::sub(2);
            er.p[0] = c"sift: hybrid scan of table with undecidable qual"
                .as_ptr()
                .cast_mut()
                .cast();
            unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_ext_err(10, &mut er, eb)) };
            return;
        }
        let possible: bool = unsafe { rd_off(q, 28) };
        if possible {
            let mut o = [0u8; 280]; // SiftStoreScanOpts
            let op = o.as_mut_ptr().cast::<c_void>();
            unsafe {
                wr_off(op, 0, heap);
                wr_off(op, 8, store);
                wr_off(op, 16, snap);
                wr_off(op, 32, rd_off::<*const c_void>(q, 16));
                wr_off(op, 40, rd_off::<c_int>(q, 24));
                wr_off(op, 48, leaves);
                wr_off(op, 64, nleaves);
                wr_off(op, 56, nan_leaves);
                wr_off(op, 96, bridge);
                wr_off(op, 112, g_seen);
                wr_off(op, 120, g_skip);
            }
            let mut r = SiftF2AsPgReq::sub(7)
                .p(0, op)
                .p(1, hybrid_cb)
                .p(2, (&raw mut a).cast());
            unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_op_err(9, &mut r, eb)) };
        }
        return;
    }
    let ext_preds: *const c_void = unsafe { rd_off(s, 40) };
    let n_ext_preds: c_int = unsafe { rd_off(s, 48) };
    let parts_skipped: *mut u64 = unsafe { rd_off(s, 96) };
    let heap_decide: bool = unsafe { rd_off(s, 104) };
    unsafe {
        sift_agg_vis_init(a.vis.as_mut_ptr().cast(), f2_cur_mcxt().cast());
        let mut mr = SiftF2AsPgReq::sub(11).b(0, false).p(0, index);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(4, &mut mr, eb));
        let mut fr = SiftF2AsPgReq::sub(6)
            .p(0, a.vis.as_mut_ptr().cast())
            .p(1, index)
            .p(2, snap)
            .u64v(0, mr.u64s[0]);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(10, &mut fr, eb));
        let mut br = SiftF2AsPgReq::sub(0)
            .i(1, nkeys)
            .p(0, heap)
            .p(1, index)
            .p(2, snap);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(9, &mut br, eb));
        let scan = br.p[3];
        let mut rr = SiftF2AsPgReq::sub(1).i(1, nkeys).p(0, scan).p(1, keys);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(9, &mut rr, eb));
        if n_ext_preds > 0 || !bridge.is_null() {
            sift_f2_scan_set_ext_preds(scan, ext_preds.cast(), n_ext_preds, parts_skipped);
        }
        if !bridge.is_null() {
            sift_f2_scan_set_bridge(scan, bridge, g_seen, g_skip);
            if heap_decide {
                sift_f2_scan_set_heap_decide(scan);
            }
        }
        sift_f2_scan_sink_maybe(scan, hybrid_cb, (&raw mut a).cast(), leaves, nleaves);
        let mut er = SiftF2AsPgReq::sub(2).p(0, scan);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(9, &mut er, eb));
        let mut vr = SiftF2AsPgReq::sub(7).p(0, a.vis.as_mut_ptr().cast());
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(10, &mut vr, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2as_pg_hybrid_survey(s: *const c_void) -> u64 {
    let heap: *mut c_void = unsafe { rd_off(s, 0) };
    let index: *mut c_void = unsafe { rd_off(s, 8) };
    let snap: *mut c_void = unsafe { rd_off(s, 16) };
    let keys: *mut c_void = unsafe { rd_off(s, 24) };
    let nkeys: c_int = unsafe { rd_off(s, 32) };
    let ext_preds: *const c_void = unsafe { rd_off(s, 40) };
    let n_ext_preds: c_int = unsafe { rd_off(s, 48) };
    unsafe {
        let mut br = SiftF2AsPgReq::sub(0)
            .i(1, nkeys)
            .p(0, heap)
            .p(1, index)
            .p(2, snap);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(9, &mut br, eb));
        let scan = br.p[3];
        let mut rr = SiftF2AsPgReq::sub(1).i(1, nkeys).p(0, scan).p(1, keys);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(9, &mut rr, eb));
        if n_ext_preds > 0 {
            sift_f2_scan_set_ext_preds(scan, ext_preds.cast(), n_ext_preds, ptr::null_mut());
        }
        let n = sift_f2_scan_survey(scan);
        let mut er = SiftF2AsPgReq::sub(2).p(0, scan);
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(9, &mut er, eb));
        n
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2as_pg_zone_compile_quals_tramp(
    heap: *mut c_void,
    indexqual: *mut c_void,
    jsonqual: *mut c_void,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    let mut q = ptr::null_mut();
    let mut sr = SiftF2AsPgReq::sub(2).p(0, heap);
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            q = f2_palloc_in(cx.cast(), 56, true, eb);
            super::err_status(eb)
        });
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(3, &mut sr, eb));
        sift_f2_store_compile_quals(heap, sr.p[1], indexqual, jsonqual, cx, q);
    }
    q
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2as_pg_zone_bind_quals_tramp(
    heap: *mut c_void,
    q: *mut c_void,
    econtext: *mut c_void,
) {
    let mut sr = SiftF2AsPgReq::sub(2).p(0, heap);
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(3, &mut sr, eb));
        sift_f2_store_bind_quals(heap, sr.p[1], q, econtext);
    }
}
