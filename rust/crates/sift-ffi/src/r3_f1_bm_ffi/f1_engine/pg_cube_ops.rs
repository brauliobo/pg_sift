//! `SIFT_HOST_TRY`-guarded Format 1 cube/dict-count AST extraction, public C
//! pre-aggregate sink constructors, and `f1_preagg_ops` callbacks.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_pwt_ffi::inline_helpers::sift_collate_is_c;
use crate::flip2_f1::reader_preagg::SiftSrcPreaggC;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::plan_pg_ffi::sift_agg_class;
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec};
use crate::r3_agv_ffi::cube_approx::{sift_agg_key_cubeable, sift_agg_spec_cube_aggs};
use crate::r3_apv_ffi::core_a::misc::sift_agg_agg_linear;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::f1_engine::cube_abi::{CubeBindInC, DcBindInC, SiftF1UnitSinkC};
use crate::r3_f1_bm_ffi::f1_engine::cube_orch::{
    sift_rs_f1_cube_begin, sift_rs_f1_cube_offer, sift_rs_f1_cube_set_group,
};
use crate::r3_f1_bm_ffi::f1_engine::cube_sinks::{
    sift_rs_f1_dc_offer, sift_rs_f1_dict_count_begin, sift_rs_f1_ktab_begin, sift_rs_f1_ktab_offer,
    sift_rs_f1_rollup_coverage,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_cal_key::{
    SiftSrcFoldArgsC, leaf_int, leaf_plain, sift_f1_cal_key_open,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_gorder::SiftF1RelC;
use crate::r3_f1_bm_ffi::f1_engine::pg_preagg_pred::{
    count_only_reader_impl, heap_att_leaf_impl, pred_of_impl,
};
use crate::r3_f1_bm_ffi::f1_engine::preagg::sift_rs_f1_range_count_begin;
use crate::r3_f1_bm_ffi::f1_engine::preagg_eval_ffi::sift_rs_eng_dc_implies;
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::{CubeAggFlatC, SiftF1PredC};
use crate::r3_f1_bm_ffi::f1_engine::{
    F1_LIKE_PREFIX, F1P_NOTNULL, F1P_NULL, SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_TEXT,
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_PREFIX,
    SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    cur_mcxt, list_len, list_nth_ptr, mcxt_switch, palloc_cur,
};
use crate::r3_f1_bm_ffi::root::scan_sample_ffi::sift_rs_eng_dc_cmp_op;
use crate::r3_f1_ws_ffi::abi::{SiftF1ScanC, SiftSrcUnitC};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::store_ops::{sift_f1_att_leaf, sift_f1_reader_of};
use crate::shred::sift_like_parse;

use crate::r3_f1_bm_ffi::pg_req_a::{
    F1A_TAG_CONST as TAG_CONST, F1A_TAG_OP_EXPR as TAG_OP_EXPR, F1A_TAG_RELABEL as TAG_RELABEL,
    F1A_TAG_VAR as TAG_VAR,
};
use sift_abi::pg::{NUMERICOID, TEXTOID};
const F1_TEXTLIKE_OID: u32 = 850;

pub(crate) use super::pg_cube_rd::{
    sift_cpg_f1_agg_merge_cells, sift_cpg_f1_agg_merge_dist, sift_cpg_f1_agg_sketch_acc,
    sift_cpg_f1_agg_takes_cells, sift_cpg_f1_leaf_typid_text, sift_cpg_f1_pre_stats_ratio,
    sift_cpg_f1_preagg_rollups, sift_cpg_f1_sink_offer, sift_cpg_f1_stats_add,
    sift_cpg_f1rd_seg_count, sift_cpg_f1rd_seg_hist, sift_cpg_f1rd_unit_agg,
    sift_cpg_f1rd_unit_except, sift_cpg_f1rd_unit_hist, sift_cpg_f1rd_unit_hll,
    sift_cpg_f1rd_unit_keeps_except, sift_cpg_f1rd_unit_presence, sift_cpg_f1rd_unit_rollup,
    sift_cpg_f1rd_unit_rows, sift_cpg_f1rd_unit_seg,
};

unsafe extern "C" fn cube_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_cube_offer(arg, rd, src, u, &mut out, eb)
        });
    }
    out
}

unsafe extern "C" fn ktab_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_ktab_offer(arg, rd, src, u, &mut out, eb)
        });
    }
    out
}

unsafe extern "C" fn dc_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_dc_offer(arg, rd, src, u, &mut out, eb)
        });
    }
    out
}

fn cube_leaf_measure(l: *const SiftSrcLeafC, a: &CSiftAggCall) -> bool {
    if l.is_null() {
        return false;
    }
    let lr = unsafe { &*l };
    !lr.wide
        && !lr.lossy
        && (lr.typid != NUMERICOID
            || (a.kind != SAGG_COUNT_DISTINCT && lr.vtype == SCV_I64 && lr.scale == a.arg.scale))
}

unsafe fn cube_extract_body(
    a: &SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
    cx: *mut HostMemCtx,
    out: &mut CubeBindInC,
) -> Result<bool, SiftError> {
    let spec = unsafe { &*a.spec.cast::<CSiftAggSpec>() };
    if a.emit.is_some()
        || !a.star.is_null()
        || !a.gate.is_null()
        || a.stats.is_null()
        || spec.nkeys > 2
        || !unsafe { sift_agg_spec_cube_aggs(a.spec.cast(), true) }
    {
        return Ok(false);
    }
    if !scan.is_null() {
        let sc = unsafe { &*scan };
        if !sc.keep.is_null() || !sc.bridge.is_null() || sc.ntypes > 0 || sc.tid_range {
            return Ok(false);
        }
    }
    let rd = sift_f1_reader_of(a.is_table);
    let mut rlay = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 1)
        .p(0, a.host)
        .b(0, a.is_table);
    unsafe { f1a2_try(2, &mut rlay)? };
    let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
    let mut pa: SiftSrcPreaggC = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut rcaps = SiftF1APgReq::sub(1).i(1, 1).i(2, 14).p(0, rd.cast_mut());
    unsafe { f1a2_try(2, &mut rcaps)? };
    if rcaps.b[4] {
        let mut rpa = SiftF1APgReq::sub(1)
            .i(1, 0)
            .i(2, 3)
            .p(0, a.host)
            .p(3, ptr::from_mut(&mut pa).cast())
            .b(0, a.is_table);
        unsafe { f1a2_try(2, &mut rpa)? };
    }
    out.group = a.group;
    out.stats = a.stats;
    out.nkeys = spec.nkeys;
    out.dist_leaf = -1;
    out.offer_tramp = cube_offer_tramp;
    if spec.nkeys == 1 && !unsafe { sift_agg_key_cubeable(a.spec.cast(), 0) } {
        out.cal_key = unsafe { sift_f1_cal_key_open(cx, spec, lay, &mut out.key_leaf[0]) }.cast();
        if out.cal_key.is_null() {
            return Ok(false);
        }
    } else {
        for i in 0..spec.nkeys as usize {
            let k = unsafe { &*spec.key.add(i) };
            let l = unsafe { sift_f1_att_leaf(lay, k.attno) };
            let cls = unsafe { sift_agg_class(k.typid) } as u32;
            out.key_text[i] = cls == SAGG_C_TEXT;
            if !unsafe { sift_agg_key_cubeable(a.spec.cast(), i as c_int) }
                || !leaf_plain(l)
                || cls == SAGG_C_BOOL
            {
                return Ok(false);
            }
            let vt = unsafe { (*l).vtype };
            if (out.key_text[i] && vt != SCV_CODE)
                || (!out.key_text[i] && vt != SCV_I32 && vt != SCV_I64)
            {
                return Ok(false);
            }
            out.key_leaf[i] = unsafe { (*l).id };
        }
    }
    let old = unsafe { mcxt_switch(cx) };
    let body_res = (|| -> Result<bool, SiftError> {
        let na = spec.naggs.max(1) as usize;
        let aggs =
            unsafe { palloc_cur(na * size_of::<CubeAggFlatC>(), true)? }.cast::<CubeAggFlatC>();
        let agg_text = unsafe { palloc_cur(na * size_of::<bool>(), true)? }.cast::<bool>();
        let lins = unsafe { palloc_cur(na * 64, true)? };
        for j in 0..spec.naggs as usize {
            let ac = unsafe { &*spec.agg.add(j) };
            let l = if ac.kind == SAGG_COUNT_STAR {
                ptr::null()
            } else {
                unsafe { sift_f1_att_leaf(lay, ac.arg.attno) }
            };
            let cls = unsafe { sift_agg_class(ac.arg.typid) } as u32;
            let lin_p = unsafe { lins.add(j * 64).cast::<c_void>() };
            let dst = unsafe { &mut *aggs.add(j) };
            *dst = CubeAggFlatC {
                kind: ac.kind as c_int,
                slot: -1,
                leaf: if !l.is_null() { unsafe { (*l).id } } else { -1 },
                is_float: cls == SAGG_C_F64,
                linear: false,
                sketch: ac.kind == SAGG_GEN_PG,
                _pad0: 0,
                nf: 0,
                f: ptr::null(),
                lin: lin_p,
            };
            if dst.sketch {
                if spec.nkeys > 0 || !leaf_plain(l) || !pa.hll[unsafe { (*l).id } as usize] {
                    return Ok(false);
                }
                continue;
            }
            dst.linear = unsafe { sift_agg_agg_linear(a.spec.cast(), ac, lin_p.cast()) };
            if ac.fclause > 0 {
                let clause = unsafe { list_nth_ptr(spec.filter, ac.fclause - 1) };
                let mut rce = SiftF1APgReq::sub(0)
                    .i(1, 0)
                    .i(2, 2)
                    .p(0, clause)
                    .p(1, a.host);
                unsafe { f1a2_try(2, &mut rce)? };
                if ac.kind == SAGG_COUNT_DISTINCT || rce.b[0] {
                    return Ok(false);
                }
                let mut rhq = SiftF1APgReq::sub(0)
                    .i(1, 3)
                    .i(2, 3)
                    .p(0, a.host)
                    .p(1, clause)
                    .b(1, true);
                unsafe { f1a2_try(3, &mut rhq)? };
                let quals = rhq.p[2];
                let nq = unsafe { list_len(quals) } as usize;
                let fp = unsafe { palloc_cur(nq.max(1) * size_of::<SiftF1PredC>(), true)? }
                    .cast::<SiftF1PredC>();
                for qi in 0..nq {
                    let q = unsafe { list_nth_ptr(quals, qi as i32) };
                    if !unsafe { pred_of_impl(a.host, lay, q, &mut *fp.add(qi))? } {
                        return Ok(false);
                    }
                    dst.nf += 1;
                }
                dst.f = fp;
                out.filtered = true;
            }
            if ac.kind != SAGG_COUNT_STAR {
                let lref = unsafe { &*l };
                if !cube_leaf_measure(l, ac)
                    || (cls == SAGG_C_F64) != (lref.vtype == SCV_F64)
                    || (cls == SAGG_C_TEXT && lref.vtype != SCV_CODE)
                {
                    return Ok(false);
                }
            }
            if ac.kind == SAGG_COUNT_DISTINCT {
                let lref = unsafe { &*l };
                if lref.vtype != SCV_CODE && lref.vtype != SCV_I32 && lref.vtype != SCV_I64 {
                    return Ok(false);
                }
                unsafe { *agg_text.add(j) = lref.vtype == SCV_CODE };
                if spec.nkeys > 0 {
                    if !(lref.id == out.key_leaf[0] && out.cal_key.is_null()) {
                        return Ok(false);
                    }
                    continue;
                }
                out.one_dist = out.dist_leaf < 0 || (out.one_dist && out.dist_leaf == lref.id);
                if out.dist_leaf < 0 {
                    out.dist_leaf = lref.id;
                    out.dist_agg = j as c_int;
                }
                continue;
            }
            if (dst.linear && !leaf_int(l))
                || ((ac.kind == SAGG_SUM || ac.kind == SAGG_AVG) && cls == SAGG_C_F64)
            {
                return Ok(false);
            }
            if spec.nkeys > 0
                && !l.is_null()
                && unsafe { (*l).id } == out.key_leaf[0]
                && ac.kind != SAGG_COUNT
            {
                return Ok(false);
            }
            if matches!(ac.kind, SAGG_MIN | SAGG_MAX | SAGG_SUM | SAGG_AVG) && cls == SAGG_C_TEXT {
                return Ok(false);
            }
        }
        let n1 = unsafe { list_len(a.quals) } as usize;
        let n2 = unsafe { list_len(spec.vqual) } as usize;
        let preds = unsafe { palloc_cur((n1 + n2).max(1) * size_of::<SiftF1PredC>(), true)? }
            .cast::<SiftF1PredC>();
        out.nprune = n1 as c_int + spec.vqual_prune_n;
        for idx in 0..(n1 + n2) {
            let q = if idx < n1 {
                unsafe { list_nth_ptr(a.quals, idx as i32) }
            } else {
                unsafe { list_nth_ptr(spec.vqual, (idx - n1) as i32) }
            };
            let p = unsafe { &mut *preds.add(out.npred as usize) };
            out.npred += 1;
            if !unsafe { pred_of_impl(a.host, lay, q, p)? }
                || (out.npred > out.nprune && p.kind != F1P_NULL && p.kind != F1P_NOTNULL)
            {
                return Ok(false);
            }
        }
        out.naggs = spec.naggs;
        out.aggs = aggs;
        out.agg_text = agg_text;
        out.preds = preds;
        Ok(true)
    })();
    unsafe { mcxt_switch(old) };
    body_res
}

pub(crate) unsafe fn sift_cpg_f1_cube_extract(
    va: *const c_void,
    vscan: *const c_void,
    cx: *mut HostMemCtx,
    out: *mut CubeBindInC,
    ok_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let ok = unsafe {
                cube_extract_body(&*va.cast::<SiftSrcFoldArgsC>(), vscan.cast(), cx, &mut *out)?
            };
            unsafe { *ok_out = ok };
            Ok(())
        })(),
        eb,
    )
}

unsafe fn dc_bind_one(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    clause: *mut c_void,
    leaf_out: &mut c_int,
    op_out: &mut c_int,
    vp: &mut *const u8,
    vl: &mut u32,
) -> Result<bool, SiftError> {
    let mut ni = SiftF1APgReq::sub(1).i(1, 0).p(0, clause);
    unsafe { call1_infallible(1, &mut ni) };
    if ni.i32s[2] != TAG_OP_EXPR || unsafe { list_len(ni.p[1]) } != 2 {
        return Ok(false);
    }
    let a0 = unsafe { list_nth_ptr(ni.p[1], 0) };
    let a1 = unsafe { list_nth_ptr(ni.p[1], 1) };
    let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, a0);
    unsafe { call1_infallible(1, &mut vi) };
    if vi.i32s[2] == TAG_RELABEL && vi.u32s[0] == TEXTOID {
        vi = SiftF1APgReq::sub(1).i(1, 0).p(0, vi.p[1]);
        unsafe { call1_infallible(1, &mut vi) };
    }
    let mut ki = SiftF1APgReq::sub(1).i(1, 0).p(0, a1);
    unsafe { call1_infallible(1, &mut ki) };
    if vi.i32s[2] != TAG_VAR
        || vi.i32s[3] != 1
        || vi.i32s[5] != 0
        || vi.i32s[4] <= 0
        || vi.u32s[0] != TEXTOID
        || ki.i32s[2] != TAG_CONST
        || ki.b[0]
        || ki.u32s[0] != TEXTOID
        || ni.u32s[1] == 0
        || !ni.b[1]
    {
        return Ok(false);
    }
    let l = unsafe { heap_att_leaf_impl(host, lay, vi.i32s[4])? };
    if l.is_null() {
        return Ok(false);
    }
    let lref = unsafe { &*l };
    if lref.wide || lref.lossy || lref.astext || lref.vtype != SCV_CODE {
        return Ok(false);
    }
    *leaf_out = lref.id;
    let mut rt = SiftF1APgReq::sub(2).i(1, 1).u64v(0, ki.u64s[0]);
    unsafe { call1(1, &mut rt)? };
    let mut len = rt.u32s[0];
    let mut ropc = SiftF1APgReq::sub(0).i(1, 4).u(0, ni.u32s[0]).b(0, false);
    unsafe { call1(1, &mut ropc)? };
    // Check `get_opcode(opno) != F_TEXTLIKE` via opname `"~~"` (which is `F_TEXTLIKE` on text)!
    let is_like = !ropc.p[2].is_null()
        && unsafe { core::ffi::CStr::from_ptr(ropc.p[2].cast()).to_bytes() } == b"~~";
    let _ = F1_TEXTLIKE_OID;
    if !is_like {
        *vp = rt.p[1].cast();
        *vl = len;
        let is_c = unsafe { sift_collate_is_c(ni.u32s[1]) };
        *op_out = unsafe { sift_rs_eng_dc_cmp_op(ropc.p[2].cast(), is_c) };
        return Ok(*op_out != 0);
    }
    let lit = unsafe { palloc_cur(len as usize + 1, false)? };
    let sh = unsafe { sift_like_parse(rt.p[1].cast(), len, lit, &mut len) };
    *op_out = match sh as u32 {
        F1_LIKE_PREFIX => SIFT_COLOP_PREFIX as c_int,
        SIFT_LIKE_EQUAL => SIFT_COLOP_EQ as c_int,
        SIFT_LIKE_CONTAINS => SIFT_COLOP_CONTAINS as c_int,
        _ => 0,
    };
    if *op_out == 0 {
        return Ok(false);
    }
    *vp = lit;
    *vl = len;
    Ok(true)
}

pub(crate) unsafe fn sift_cpg_f1_dc_extract(
    va: *const c_void,
    vscan: *const c_void,
    cx: *mut HostMemCtx,
    out: *mut DcBindInC,
    ok_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let a = unsafe { &*va.cast::<SiftSrcFoldArgsC>() };
            let out = unsafe { &mut *out };
            let rd = unsafe { count_only_reader_impl(a, vscan.cast()) };
            if rd.is_null() {
                unsafe { *ok_out = false };
                return Ok(());
            }
            let mut rcaps = SiftF1APgReq::sub(1).i(1, 1).i(2, 14).p(0, rd.cast_mut());
            unsafe { f1a2_try(2, &mut rcaps)? };
            if !rcaps.b[2] {
                unsafe { *ok_out = false };
                return Ok(());
            }
            let spec = unsafe { &*a.spec.cast::<CSiftAggSpec>() };
            let n1 = unsafe { list_len(spec.vqual) } as usize;
            let n2 = unsafe { list_len(a.quals) } as usize;
            if n1 + n2 == 0 {
                unsafe { *ok_out = false };
                return Ok(());
            }
            let old = unsafe { mcxt_switch(cx) };
            let res = (|| -> Result<bool, SiftError> {
                let mut rlay = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 1)
                    .p(0, a.host)
                    .b(0, a.is_table);
                unsafe { f1a2_try(2, &mut rlay)? };
                let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
                let mut bound = true;
                for idx in 0..(n1 + n2) {
                    if !bound {
                        break;
                    }
                    let t = if idx < n1 {
                        unsafe { list_nth_ptr(spec.vqual, idx as i32) }
                    } else {
                        unsafe { list_nth_ptr(a.quals, (idx - n1) as i32) }
                    };
                    if idx == 0 {
                        bound = unsafe {
                            dc_bind_one(
                                a.host,
                                lay,
                                t,
                                &mut out.leaf,
                                &mut out.op,
                                &mut out.val_ptr,
                                &mut out.val_len,
                            )?
                        };
                    } else {
                        let (mut ol, mut oop, mut ovp, mut ovl) = (0, 0, ptr::null(), 0);
                        bound = unsafe {
                            dc_bind_one(a.host, lay, t, &mut ol, &mut oop, &mut ovp, &mut ovl)?
                                && sift_rs_eng_dc_implies(
                                    out.leaf,
                                    out.op,
                                    out.val_ptr,
                                    out.val_len,
                                    ol,
                                    oop,
                                    ovp,
                                    ovl,
                                )
                        };
                    }
                }
                Ok(bound)
            })();
            unsafe { mcxt_switch(old) };
            let ok = res?;
            if ok {
                out.group = a.group;
                out.stats = a.stats;
                out.offer_tramp = dc_offer_tramp;
            }
            unsafe { *ok_out = ok };
            Ok(())
        })(),
        eb,
    )
}

/* ---- Public C sink constructors & `f1_preagg_ops` callbacks ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_cube_begin(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
    cx: *mut HostMemCtx,
) -> *mut SiftF1UnitSinkC {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_cube_begin(a.cast(), scan.cast(), cx, &mut out, eb)
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_cube_set_group(sink: *mut SiftF1UnitSinkC, g: *mut c_void) {
    unsafe { sift_rs_f1_cube_set_group(sink.cast(), g) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_ktab_begin(
    a: *const SiftSrcFoldArgsC,
    cx: *mut HostMemCtx,
    cube: *mut SiftF1UnitSinkC,
) -> *mut SiftF1UnitSinkC {
    let mut out = cube.cast::<c_void>();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let ar = &*a;
            let rd = sift_f1_reader_of(ar.is_table);
            let mut rcaps = SiftF1APgReq::sub(1).i(1, 1).i(2, 14).p(0, rd.cast_mut());
            let _ = f1a2_try(2, &mut rcaps);
            sift_rs_f1_ktab_begin(
                ar.stats,
                cx,
                cube.cast(),
                rcaps.b[1],
                ktab_offer_tramp,
                &mut out,
                eb,
            )
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_dict_count_begin(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
    cx: *mut HostMemCtx,
    next: *mut SiftF1UnitSinkC,
) -> *mut SiftF1UnitSinkC {
    let mut out = next.cast::<c_void>();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_dict_count_begin(a.cast(), scan.cast(), cx, next.cast(), &mut out, eb)
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_range_count_begin(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
    cx: *mut HostMemCtx,
    next: *mut SiftF1UnitSinkC,
) -> *mut SiftF1UnitSinkC {
    let mut out = next.cast::<c_void>();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_range_count_begin(
                a.cast(),
                scan.cast(),
                cx.cast(),
                next.cast(),
                &mut out,
                eb,
            )
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pa_keeps_cubes(relid: u32, is_table: bool) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, relid)
                    .b(0, true)
                    .b(1, is_table);
                f1a2_try(2, &mut rop)?;
                let mut pa: SiftSrcPreaggC = MaybeUninit::zeroed().assume_init();
                let mut rpa = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 3)
                    .p(0, rel.rel)
                    .p(3, ptr::from_mut(&mut pa).cast())
                    .b(0, is_table);
                let res = f1a2_try(2, &mut rpa);
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = f1a2_try(2, &mut rcl);
                res?;
                out = pa.aggs && pa.ndims > 0;
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pa_answered(
    relid: u32,
    is_table: bool,
    spec: *const c_void,
    quals: *mut c_void,
) -> f64 {
    if is_table {
        return 0.0;
    }
    let mut out = 0.0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, relid)
                    .b(0, true)
                    .b(1, is_table);
                f1a2_try(2, &mut rop)?;
                let res = (|| -> Result<f64, SiftError> {
                    let mut stats: CSiftAggScanStats = MaybeUninit::zeroed().assume_init();
                    let a = SiftSrcFoldArgsC {
                        spec,
                        group: ptr::null_mut(),
                        stats: ptr::from_mut(&mut stats).cast(),
                        star: ptr::null_mut(),
                        rows: ptr::null_mut(),
                        gate: ptr::null(),
                        emit: None,
                        emit_arg: ptr::null_mut(),
                        host: rel.rel,
                        is_table,
                        quals,
                        estate: ptr::null_mut(),
                    };
                    let mut sink = ptr::null_mut();
                    let mut eb2 = SiftErrBuf::zeroed();
                    check_host_st(
                        sift_rs_f1_cube_begin(
                            ptr::from_ref(&a).cast(),
                            ptr::null(),
                            cur_mcxt(),
                            &mut sink,
                            &mut eb2,
                        ),
                        &eb2,
                    )?;
                    let mut cov = 0.0f64;
                    if !sink.is_null() {
                        let mut pa: SiftSrcPreaggC = MaybeUninit::zeroed().assume_init();
                        let mut rpa = SiftF1APgReq::sub(1)
                            .i(1, 0)
                            .i(2, 3)
                            .p(0, rel.rel)
                            .p(3, ptr::from_mut(&mut pa).cast())
                            .b(0, is_table);
                        f1a2_try(2, &mut rpa)?;
                        check_host_st(
                            sift_rs_f1_rollup_coverage(
                                sink,
                                ptr::from_ref(&pa).cast(),
                                rel.rel,
                                &mut cov,
                                &mut eb2,
                            ),
                            &eb2,
                        )?;
                    }
                    let mut st: SiftSrcStatsC = MaybeUninit::zeroed().assume_init();
                    if cov > 0.0 {
                        let mut rst = SiftF1APgReq::sub(1)
                            .i(1, 0)
                            .i(2, 2)
                            .p(0, rel.rel)
                            .p(3, ptr::from_mut(&mut st).cast())
                            .b(0, is_table);
                        f1a2_try(2, &mut rst)?;
                    }
                    Ok((st.exact_frac + cov - 1.0).max(0.0))
                })();
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = f1a2_try(2, &mut rcl);
                out = res?;
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pa_stored_share(spec: *const CSiftAggSpec) -> f64 {
    let s = unsafe { &*spec };
    unsafe { sift_rs_f1_pa_answered(s.relid, s.is_table, spec.cast(), ptr::null_mut()) }
}
