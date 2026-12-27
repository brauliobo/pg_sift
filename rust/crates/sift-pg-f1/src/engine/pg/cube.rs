//! `SIFT_HOST_TRY`-guarded Format 1 cube/dict-count AST extraction, public C
//! pre-aggregate sink constructors, and `f1_preagg_ops` callbacks.

use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::engine::cube_abi::with_f1_rel;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg_leaf;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::abi::pg_req::pg_rs_call;
use crate::abi::ws::{SiftF1ScanC, SiftSrcUnitC};

use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::engine::cube_abi::{CubeBindInC, DcBindInC, SiftF1UnitSinkC};
use crate::engine::cube_orch::{
    sift_rs_f1_cube_begin, sift_rs_f1_cube_offer, sift_rs_f1_cube_set_group,
};
use crate::engine::cube_sinks::{
    sift_rs_f1_dc_offer, sift_rs_f1_dict_count_begin, sift_rs_f1_ktab_begin, sift_rs_f1_ktab_offer,
    sift_rs_f1_rollup_coverage,
};
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::cal_key::leaf_int;
use crate::engine::pg::cal_key::leaf_plain;
use crate::engine::pg::cal_key::sift_f1_cal_key_open;
use crate::engine::pg::preagg_pred::count_only_reader_impl;
use crate::engine::pg::preagg_pred::heap_att_leaf_impl;
use crate::engine::pg::preagg_pred::pred_of_impl;
use crate::engine::preagg::sift_rs_f1_range_count_begin;
use crate::engine::preagg_eval::sift_rs_eng_dc_implies;
use crate::engine::preagg_orch::{CubeAggFlatC, SiftF1PredC};
use crate::engine::{
    F1_LIKE_PREFIX, F1P_NOTNULL, F1P_NULL, SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_TEXT,
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ,
    SIFT_COL_CMP_PREFIX, SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL,
};
use crate::execution_kernels::agg_abi::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec};
use crate::host::sift_agg_class;
use crate::pagg::reader_preagg::SiftSrcPreaggC;
use crate::root::pg_callbacks::{cur_mcxt, list_len, list_nth_ptr, mcxt_switch, palloc_cur};
use crate::root::scan_sample_exports::sift_rs_eng_dc_cmp_op;
use crate::shred::sift_like_parse;
use crate::store_run::sift_f1_att_leaf;
use crate::store_run::sift_f1_reader_of;
use sift_pg_agg_exec::compat::agg_pwt_ffi::inline_helpers::sift_collate_is_c;
use sift_pg_agg_exec::cube_approx::{sift_agg_key_cubeable, sift_agg_spec_cube_aggs};
use sift_pg_agg_exec::host::sift_agg_agg_linear;

use crate::abi::pg_req::{
    F1A_TAG_CONST as TAG_CONST, F1A_TAG_OPER_EXPR as TAG_OPER_EXPR, F1A_TAG_RELABEL as TAG_RELABEL,
    F1A_TAG_VAR as TAG_VAR,
};
use sift_abi::pg::{NUMERICOID, TEXTOID};
const F1_TEXTLIKE_OID: u32 = 850;

pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_agg_merge_cells;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_agg_merge_dist;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_agg_sketch_acc;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_agg_takes_cells;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_leaf_typid_text;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_pre_stats_ratio;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_preagg_rollups;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_sink_offer;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1_stats_add;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_seg_count;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_seg_hist;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_agg;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_except;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_hist;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_hll;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_keeps_except;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_presence;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_rollup;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_rows;
pub(crate) use crate::engine::pg::cube_rd::sift_cpg_f1rd_unit_seg;

unsafe extern "C" fn cube_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_f1_cube_offer(arg, rd, src, u, out)
        })
    }
}

unsafe extern "C" fn ktab_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_f1_ktab_offer(arg, rd, src, u, out)
        })
    }
}

unsafe extern "C" fn dc_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |out| {
            sift_rs_f1_dc_offer(arg, rd, src, u, out)
        })
    }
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
    let mut rlay =
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: a.host, b0: a.is_table);
    unsafe { rlay.try_call()? };
    let lay = rlay.p3.cast::<SiftSrcLayoutC>();
    let mut pa: SiftSrcPreaggC = unsafe { MaybeUninit::zeroed().assume_init() };
    // SAFETY: caller upholds PG leaf call invariants.
    let rcaps = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast_mut()).try_run()?
    };
    if rcaps.b4 {
        // SAFETY: caller upholds PG leaf call invariants.
        let _rpa = unsafe {
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 3, p0: a.host, p3: ptr::from_mut(&mut pa), b0: a.is_table).try_run()?
        };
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
        for (i, k) in unsafe { sift_pg_base::guard::opt_slice(spec.key, spec.nkeys as usize) }
            .iter()
            .enumerate()
        {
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
        for (j, ac) in unsafe { sift_pg_base::guard::opt_slice(spec.agg, spec.naggs as usize) }
            .iter()
            .enumerate()
        {
            let l = if ac.kind == SAGG_COUNT_STAR {
                ptr::null()
            } else {
                unsafe { sift_f1_att_leaf(lay, ac.arg.attno) }
            };
            let cls = unsafe { sift_agg_class(ac.arg.typid) } as u32;
            let (lin_p, dst) = unsafe { (lins.add(j * 64).cast::<c_void>(), &mut *aggs.add(j)) };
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
                let clause = unsafe { list_nth_ptr(spec.filter.cast(), ac.fclause - 1) };
                // SAFETY: caller upholds PG leaf call invariants.
                let rce = unsafe {
                    pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 2, p0: clause, p1: a.host).try_run()?
                };
                if ac.kind == SAGG_COUNT_DISTINCT || rce.b0 {
                    return Ok(false);
                }
                // SAFETY: caller upholds PG leaf call invariants.
                let rhq = unsafe {
                    pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: a.host, p1: clause, b1: true).try_run()?
                };
                let quals = rhq.p2;
                let nq = unsafe { list_len(quals.cast()) } as usize;
                let fp = unsafe { palloc_cur(nq.max(1) * size_of::<SiftF1PredC>(), true)? }
                    .cast::<SiftF1PredC>();
                for qi in 0..nq {
                    let q = unsafe { list_nth_ptr(quals.cast(), qi as i32) };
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
        let n2 = unsafe { list_len(spec.vqual.cast()) } as usize;
        let preds = unsafe { palloc_cur((n1 + n2).max(1) * size_of::<SiftF1PredC>(), true)? }
            .cast::<SiftF1PredC>();
        out.nprune = n1 as c_int + spec.vqual_prune_n;
        for idx in 0..(n1 + n2) {
            let q = if idx < n1 {
                unsafe { list_nth_ptr(a.quals, idx as i32) }
            } else {
                unsafe { list_nth_ptr(spec.vqual.cast(), (idx - n1) as i32) }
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
    out: &mut CubeBindInC,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    let ok =
        unsafe { cube_extract_body(&*va.cast::<SiftSrcFoldArgsC>(), vscan.cast(), cx, &mut *out)? };
    *ok_out = ok;
    Ok(())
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
    let ni = unsafe { pg::inspect_node(clause) }.unwrap_or_default();
    if ni.0 != TAG_OPER_EXPR || unsafe { list_len(ni.3.cast()) } != 2 {
        return Ok(false);
    }
    let (a0, a1) = unsafe { (list_nth_ptr(ni.3.cast(), 0), list_nth_ptr(ni.3.cast(), 1)) };
    let mut vi = unsafe { pg::inspect_node(a0) }.unwrap_or_default();
    if vi.0 == TAG_RELABEL && vi.1 == TEXTOID {
        vi = unsafe { pg::inspect_node(vi.3) }.unwrap_or_default();
    }
    let ki = unsafe { pg::inspect_node(a1) }.unwrap_or_default();
    if vi.0 != TAG_VAR
        || vi.7 != 1
        || vi.9 != 0
        || vi.8 <= 0
        || vi.1 != TEXTOID
        || ki.0 != TAG_CONST
        || ki.4
        || ki.1 != TEXTOID
        || ni.2 == 0
        || !ni.5
    {
        return Ok(false);
    }
    let l = unsafe { heap_att_leaf_impl(host.cast(), lay, vi.8)? };
    if l.is_null() {
        return Ok(false);
    }
    let lref = unsafe { &*l };
    if lref.wide || lref.lossy || lref.astext || lref.vtype != SCV_CODE {
        return Ok(false);
    }
    *leaf_out = lref.id;
    let rt = unsafe { pg::scan_datum_get_text_pp(ki.6) }?;
    let mut len = rt.1;
    let ropc = unsafe { pg::operator_name(ni.1) }?;
    // Check `get_opcode(opno) != F_TEXTLIKE` via opname `"~~"` (which is `F_TEXTLIKE` on text)!
    let is_like =
        !ropc.is_null() && unsafe { core::ffi::CStr::from_ptr(ropc.cast()).to_bytes() } == b"~~";
    let _ = F1_TEXTLIKE_OID;
    if !is_like {
        *vp = rt.0.cast();
        *vl = len;
        let is_c = unsafe { sift_collate_is_c(ni.2) };
        *op_out = unsafe { sift_rs_eng_dc_cmp_op(ropc.cast(), is_c) };
        return Ok(*op_out != 0);
    }
    let lit = unsafe { palloc_cur(len as usize + 1, false)? };
    let sh = unsafe { sift_like_parse(rt.0.cast(), len, lit, &mut len) };
    *op_out = match sh as u32 {
        F1_LIKE_PREFIX => SIFT_COL_CMP_PREFIX as c_int,
        SIFT_LIKE_EQUAL => SIFT_COL_CMP_EQ as c_int,
        SIFT_LIKE_CONTAINS => SIFT_COL_CMP_CONTAINS as c_int,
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
    out: &mut DcBindInC,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let a = &*va.cast::<SiftSrcFoldArgsC>();
        let out = &mut *out;
        let rd = count_only_reader_impl(a, vscan.cast());
        if rd.is_null() {
            *ok_out = false;
            return Ok(());
        }
        let mut rcaps =
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast_mut());
        rcaps.try_call()?;
        if !rcaps.b2 {
            *ok_out = false;
            return Ok(());
        }
        let spec = &*a.spec.cast::<CSiftAggSpec>();
        let n1 = list_len(spec.vqual.cast()) as usize;
        let n2 = list_len(a.quals) as usize;
        if n1 + n2 == 0 {
            *ok_out = false;
            return Ok(());
        }
        let old = mcxt_switch(cx);
        let res = (|| -> Result<bool, SiftError> {
            let rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: a.host, b0: a.is_table).try_run()?;
            let lay = rlay.p3.cast::<SiftSrcLayoutC>();
            let mut bound = true;
            for idx in 0..(n1 + n2) {
                if !bound {
                    break;
                }
                let t = if idx < n1 {
                    list_nth_ptr(spec.vqual.cast(), idx as i32)
                } else {
                    list_nth_ptr(a.quals, (idx - n1) as i32)
                };
                if idx == 0 {
                    bound = dc_bind_one(
                        a.host,
                        lay,
                        t,
                        &mut out.leaf,
                        &mut out.op,
                        &mut out.val_ptr,
                        &mut out.val_len,
                    )?;
                } else {
                    let (mut ol, mut oop, mut ovp, mut ovl) = (0, 0, ptr::null(), 0);
                    bound = dc_bind_one(a.host, lay, t, &mut ol, &mut oop, &mut ovp, &mut ovl)?
                        && sift_rs_eng_dc_implies(
                            out.leaf,
                            out.op,
                            out.val_ptr,
                            out.val_len,
                            ol,
                            oop,
                            ovp,
                            ovl,
                        );
                }
            }
            Ok(bound)
        })();
        mcxt_switch(old);
        let ok = res?;
        if ok {
            out.group = a.group;
            out.stats = a.stats;
            out.offer_tramp = dc_offer_tramp;
        }
        *ok_out = ok;
        Ok(())
    }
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
        pg_result(ptr::null_mut(), || {
            sift_rs_f1_cube_begin(a.cast(), scan.cast(), cx, &mut out)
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
            let mut rcaps =
                pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast_mut());
            let _ = rcaps.try_call();
            crate::guard::run_ffi(eb, || {
                sift_rs_f1_ktab_begin(
                    ar.stats,
                    cx,
                    cube.cast(),
                    rcaps.b1,
                    ktab_offer_tramp,
                    &mut out,
                )
            })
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
        pg_result(ptr::null_mut(), || {
            sift_rs_f1_dict_count_begin(a.cast(), scan.cast(), cx, next.cast(), &mut out)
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
        pg_result(ptr::null_mut(), || {
            sift_rs_f1_range_count_begin(a.cast(), scan.cast(), cx.cast(), next.cast(), &mut out)
        });
    }
    out.cast()
}

pub unsafe extern "C" fn sift_rs_f1_pa_keeps_cubes(relid: u32, is_table: bool) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let pa = with_f1_rel(relid, is_table, |rel| preagg_info(rel.rel, is_table))?;
            out = pa.aggs && pa.ndims > 0;
            Ok(())
        });
    }
    out
}

pub unsafe extern "C" fn sift_rs_f1_pa_answered(
    relid: u32,
    is_table: bool,
    spec: *const c_void,
    quals: *mut sift_abi::PgList,
) -> f64 {
    if is_table {
        return 0.0;
    }
    let mut out = 0.0;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let res = with_f1_rel(relid, is_table, |rel| -> Result<f64, SiftError> {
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
                    host: rel.rel.cast(),
                    is_table,
                    quals,
                    estate: ptr::null_mut(),
                };
                let mut sink = ptr::null_mut();
                sift_rs_f1_cube_begin(
                    ptr::from_ref(&a).cast(),
                    ptr::null(),
                    cur_mcxt(),
                    &mut sink,
                )?;
                let mut cov = 0.0f64;
                if !sink.is_null() {
                    let pa = preagg_info(rel.rel, is_table)?;
                    sift_rs_f1_rollup_coverage(sink, ptr::from_ref(&pa).cast(), rel.rel, &mut cov)?;
                }
                let mut st: SiftSrcStatsC = MaybeUninit::zeroed().assume_init();
                if cov > 0.0 {
                    let _rst = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: rel.rel, p3: ptr::from_mut(&mut st), b0: is_table).try_run()?;
                }
                Ok((st.exact_frac + cov - 1.0).max(0.0))
            });
            out = res?;
            Ok(())
        });
    }
    out
}

pub unsafe extern "C" fn sift_rs_f1_pa_stored_share(spec: *const CSiftAggSpec) -> f64 {
    let s = unsafe { &*spec };
    unsafe { sift_rs_f1_pa_answered(s.relid, s.is_table, spec.cast(), ptr::null_mut()) }
}

pub(crate) unsafe fn preagg_info(
    rel: *mut sift_abi::HostRel,
    is_table: bool,
) -> Result<SiftSrcPreaggC, SiftError> {
    let mut pa: SiftSrcPreaggC = unsafe { MaybeUninit::zeroed().assume_init() };
    // SAFETY: caller upholds PG leaf call invariants.
    let _rpa = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 3, p0: rel, p3: ptr::from_mut(&mut pa), b0: is_table).try_run()?
    };
    Ok(pa)
}
