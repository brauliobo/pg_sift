//! `SIFT_HOST_TRY`-guarded Format 1 predicate compiler (`sift_f1_pred_of`),
//! `sift_f1_zone_tests`, linear/sum accumulators, and count-only checks.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_host::SiftError;

use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_agv_ffi::cube_approx::{sift_agg_linear_fits, sift_agg_linear_sum};
use crate::r3_apv_ffi::core_a::misc::sift_agg_spec_cubeable;
use crate::r3_f1_bm_ffi::f1_engine::pg_cal_key::{
    SiftF1CalTestC, SiftSrcFoldArgsC, leaf_int, leaf_plain,
};
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::{AggAccC, SiftF1PredC};
use crate::r3_f1_bm_ffi::f1_engine::{
    F1P_AND, F1P_ANY, F1P_CAL, F1P_NOTNULL, F1P_NULL, F1P_OR, SAGG_COUNT_STAR, SCV_CODE, SF1O_EQ,
    SF1O_NE, SF1P_CMP, SIFT_AGG_JLEAF_VATT, sift_agg_vatt_is_held, sift_agg_vatt_is_member,
    sift_agg_vatt_is_type, sift_agg_vatt_leaf,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{list_len, list_nth_ptr, palloc_cur, rel_meta_info};
use crate::r3_f1_bm_ffi::root::scan_sample_ffi::sift_rs_eng_pred_cmp_op_name;
use crate::r3_f1_ws_ffi::abi::SiftF1ScanC;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible};
use crate::r3_f1_ws_ffi::store_ops::{sift_f1_att_leaf, sift_f1_reader_of};
use crate::simd_ffi::agg_kern::SiftI128;
use sift_abi::ffi::CSiftI128;

use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

use crate::r3_f1_bm_ffi::pg_req_a::{
    F1A_TAG_BOOL_EXPR as TAG_BOOL_EXPR, F1A_TAG_CONST as TAG_CONST,
    F1A_TAG_NULL_TEST as TAG_NULL_TEST, F1A_TAG_OP_EXPR as TAG_OP_EXPR,
    F1A_TAG_RESTRICT_INFO as TAG_RESTRICT_INFO, F1A_TAG_SAO_EXPR as TAG_SAO_EXPR,
    F1A_TAG_VAR as TAG_VAR,
};

pub(crate) use super::pg_cal_key::{
    SiftF1CalKeyC, SiftF1ZoneTestsC, leaf_int as leaf_int_pub, leaf_plain as leaf_plain_pub,
    sift_cpg_f1_cal_key_fits, sift_cpg_f1_cal_key_put, sift_cpg_f1_cal_key_vec,
    sift_f1_cal_key_open, sift_f1_pred_cbs_ptr,
};

#[inline]
fn pred_int_like(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

#[inline]
fn pred_comparable(vt: u32, ct: u32) -> bool {
    (pred_int_like(vt) && pred_int_like(ct))
        || (vt == ct && matches!(vt, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID))
}

unsafe fn pred_cmp_op(opno: u32) -> Result<c_int, SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 4).u(0, opno).b(0, false);
    unsafe { call1(1, &mut r)? };
    Ok(unsafe { sift_rs_eng_pred_cmp_op_name(r.p[2].cast()) })
}

pub(crate) unsafe fn heap_att_leaf_impl(
    index: *mut c_void,
    lay: *const SiftSrcLayoutC,
    att: c_int,
) -> Result<*const SiftSrcLeafC, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    for i in 0..im.natts as usize {
        if i32::from(unsafe { *im.indkey.add(i) }) == att {
            return Ok(unsafe { sift_f1_att_leaf(lay, (i + 1) as c_int) });
        }
    }
    Ok(ptr::null())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_heap_att_leaf(
    index: *mut c_void,
    lay: *const SiftSrcLayoutC,
    att: c_int,
) -> *const SiftSrcLeafC {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = heap_att_leaf_impl(index, lay, att)?;
                Ok(())
            })
        });
    }
    out
}

unsafe fn pred_qual_leaf(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    att: c_int,
) -> Result<*const SiftSrcLeafC, SiftError> {
    let hm = unsafe { rel_meta_info(host)? };
    if hm.indrelid == 0 {
        if att <= hm.natts {
            Ok(unsafe { sift_f1_att_leaf(lay, att) })
        } else {
            Ok(ptr::null())
        }
    } else {
        unsafe { heap_att_leaf_impl(host, lay, att) }
    }
}

unsafe fn pred_null_leaf(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    att: c_int,
) -> Result<*const SiftSrcLeafC, SiftError> {
    if att >= SIFT_AGG_JLEAF_VATT {
        let is_special = sift_agg_vatt_is_type(att)
            || sift_agg_vatt_is_held(att)
            || sift_agg_vatt_is_member(att);
        if is_special {
            return Ok(ptr::null());
        }
        let jl = sift_agg_vatt_leaf(att);
        return Ok(unsafe { sift_f1_att_leaf(lay, SIFT_AGG_JLEAF_VATT + jl) });
    }
    unsafe { pred_qual_leaf(host, lay, att) }
}

fn pred_str_test(
    l: *const SiftSrcLeafC,
    vt: u32,
    ct: u32,
    collid: u32,
    det: bool,
    op: c_int,
) -> bool {
    if !leaf_plain(l) {
        return false;
    }
    let lr = unsafe { &*l };
    lr.vtype == SCV_CODE
        && !lr.astext
        && vt == TEXTOID
        && ct == TEXTOID
        && collid != 0
        && ((op != SF1O_EQ && op != SF1O_NE) || det)
}

unsafe fn leaf_pred_of(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    clause: *mut c_void,
    p: &mut SiftF1PredC,
) -> Result<bool, SiftError> {
    *p = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut ni = SiftF1APgReq::sub(1).i(1, 0).p(0, clause);
    unsafe { call1_infallible(1, &mut ni) };
    let tag = ni.i32s[2];
    if tag == TAG_NULL_TEST {
        if ni.b[0] {
            return Ok(false);
        }
        let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, ni.p[1]);
        unsafe { call1_infallible(1, &mut vi) };
        if vi.i32s[2] != TAG_VAR || vi.i32s[3] != 1 || vi.i32s[5] != 0 || vi.i32s[4] <= 0 {
            return Ok(false);
        }
        let l = unsafe { pred_null_leaf(host, lay, vi.i32s[4])? };
        if l.is_null() || unsafe { (*l).wide || (*l).lossy } {
            return Ok(false);
        }
        p.kind = if ni.b[1] { F1P_NULL } else { F1P_NOTNULL };
        p.leaf = unsafe { (*l).id };
        return Ok(true);
    }
    if tag == TAG_OP_EXPR && unsafe { list_len(ni.p[1]) } == 2 {
        let a0 = unsafe { list_nth_ptr(ni.p[1], 0) };
        let a1 = unsafe { list_nth_ptr(ni.p[1], 1) };
        let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, a0);
        let mut ki = SiftF1APgReq::sub(1).i(1, 0).p(0, a1);
        unsafe {
            call1_infallible(1, &mut vi);
            call1_infallible(1, &mut ki);
        }
        if vi.i32s[2] != TAG_VAR
            || vi.i32s[3] != 1
            || vi.i32s[5] != 0
            || vi.i32s[4] <= 0
            || ki.i32s[2] != TAG_CONST
            || ki.b[0]
        {
            return Ok(false);
        }
        let op = unsafe { pred_cmp_op(ni.u32s[0])? };
        let l = unsafe { pred_qual_leaf(host, lay, vi.i32s[4])? };
        if op == 0 || l.is_null() {
            return Ok(false);
        }
        p.kind = SF1P_CMP;
        p.leaf = unsafe { (*l).id };
        p.op = op;
        if pred_str_test(l, vi.u32s[0], ki.u32s[0], ni.u32s[1], ni.b[1], op) {
            p.collid = ni.u32s[1];
            let sp =
                unsafe { palloc_cur(size_of::<*const c_void>(), false)? }.cast::<*const c_void>();
            // Detoast text datum so `ph_text_bytes` receives a valid `text *`.
            let mut rt = SiftF1APgReq::sub(2).i(1, 1).u64v(0, ki.u64s[0]);
            unsafe { call1(1, &mut rt)? };
            let mut rc = SiftF1APgReq::sub(2)
                .i(1, 4)
                .i(2, 3)
                .p(0, rt.p[1])
                .u(0, rt.u32s[0])
                .b(1, true);
            unsafe { call1(0, &mut rc)? };
            unsafe { *sp = rc.u64s[0] as usize as *const c_void };
            p.str_arr = sp;
            p.n = 1;
            return Ok(true);
        }
        if !pred_comparable(vi.u32s[0], ki.u32s[0]) || !leaf_int(l) {
            return Ok(false);
        }
        let mut rik = SiftF1APgReq::sub(2)
            .i(1, 4)
            .i(2, 2)
            .u(0, ki.u32s[0])
            .u64v(0, ki.u64s[0]);
        unsafe { call1(0, &mut rik)? };
        p.val = rik.i64s[0];
        return Ok(true);
    }
    if tag == TAG_SAO_EXPR {
        if !ni.b[0]
            || unsafe { pred_cmp_op(ni.u32s[0])? } != SF1O_EQ
            || unsafe { list_len(ni.p[1]) } != 2
        {
            return Ok(false);
        }
        let a0 = unsafe { list_nth_ptr(ni.p[1], 0) };
        let a1 = unsafe { list_nth_ptr(ni.p[1], 1) };
        let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, a0);
        let mut ki = SiftF1APgReq::sub(1).i(1, 0).p(0, a1);
        unsafe {
            call1_infallible(1, &mut vi);
            call1_infallible(1, &mut ki);
        }
        if vi.i32s[2] != TAG_VAR
            || vi.i32s[3] != 1
            || vi.i32s[5] != 0
            || vi.i32s[4] <= 0
            || ki.i32s[2] != TAG_CONST
            || ki.b[0]
        {
            return Ok(false);
        }
        let l = unsafe { pred_qual_leaf(host, lay, vi.i32s[4])? };
        if l.is_null() {
            return Ok(false);
        }
        p.kind = F1P_ANY;
        p.leaf = unsafe { (*l).id };
        let mut ret = SiftF1APgReq::sub(0).i(1, 3).i(2, 2).u(0, ki.u32s[0]);
        unsafe { call1(1, &mut ret)? };
        let elem = ret.u32s[1];
        if pred_str_test(l, vi.u32s[0], elem, ni.u32s[1], ni.b[1], SF1O_EQ) {
            let mut rd = SiftF1APgReq::sub(2).i(1, 0).u64v(0, ki.u64s[0]).b(0, true);
            unsafe { call1(1, &mut rd)? };
            let n = rd.i32s[3].max(0) as usize;
            let el = rd.p[2].cast::<u64>();
            let nl = rd.p[3].cast::<bool>();
            let sp = unsafe { palloc_cur(n.max(1) * size_of::<*const c_void>(), false)? }
                .cast::<*const c_void>();
            let mut m = 0usize;
            for i in 0..n {
                if !unsafe { *nl.add(i) } {
                    let mut rt = SiftF1APgReq::sub(2).i(1, 1).u64v(0, unsafe { *el.add(i) });
                    unsafe { call1(1, &mut rt)? };
                    let mut rc = SiftF1APgReq::sub(2)
                        .i(1, 4)
                        .i(2, 3)
                        .p(0, rt.p[1])
                        .u(0, rt.u32s[0])
                        .b(1, true);
                    unsafe { call1(0, &mut rc)? };
                    unsafe { *sp.add(m) = rc.u64s[0] as usize as *const c_void };
                    m += 1;
                }
            }
            p.str_arr = sp;
            p.n = m as c_int;
            return Ok(true);
        }
        if !leaf_int(l) || !pred_comparable(vi.u32s[0], elem) {
            return Ok(false);
        }
        let mut rd = SiftF1APgReq::sub(2).i(1, 0).u64v(0, ki.u64s[0]).b(0, true);
        unsafe { call1(1, &mut rd)? };
        let n = rd.i32s[3].max(0) as usize;
        let el = rd.p[2].cast::<u64>();
        let nl = rd.p[3].cast::<bool>();
        let sp = unsafe { palloc_cur(n.max(1) * size_of::<i64>(), false)? }.cast::<i64>();
        let mut m = 0usize;
        for i in 0..n {
            if !unsafe { *nl.add(i) } {
                let mut rik = SiftF1APgReq::sub(2)
                    .i(1, 4)
                    .i(2, 2)
                    .u(0, elem)
                    .u64v(0, unsafe { *el.add(i) });
                unsafe { call1(0, &mut rik)? };
                unsafe { *sp.add(m) = rik.i64s[0] };
                m += 1;
            }
        }
        p.set = sp;
        p.n = m as c_int;
        return Ok(true);
    }
    Ok(false)
}

unsafe fn cal_pred_of(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    clause: *mut c_void,
    p: &mut SiftF1PredC,
) -> Result<bool, SiftError> {
    let mut rv = SiftF1APgReq::sub(1).i(1, 1).i(2, 5).p(0, clause);
    unsafe { f1a2_try(3, &mut rv)? };
    if !rv.b[0] || unsafe { list_len(rv.p[1]) } != 1 {
        return Ok(false);
    }
    let vars = rv.p[1];
    let v0 = unsafe { list_nth_ptr(vars, 0) };
    let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, v0);
    unsafe { call1_infallible(1, &mut vi) };
    if vi.i32s[2] != TAG_VAR || vi.i32s[3] != 1 || vi.i32s[5] != 0 || vi.i32s[4] <= 0 {
        return Ok(false);
    }
    let l = unsafe { pred_qual_leaf(host, lay, vi.i32s[4])? };
    if l.is_null() || !leaf_int(l) {
        return Ok(false);
    }
    let mut ret = SiftF1APgReq::sub(0).i(1, 3).i(2, 1).p(0, clause);
    unsafe { call1(1, &mut ret)? };
    let mut rvol = SiftF1APgReq::sub(0).i(1, 2).i(2, 2).p(0, clause);
    unsafe { call1(1, &mut rvol)? };
    let mut rpw = SiftF1APgReq::sub(0).i(1, 0).i(2, 1).p(0, clause);
    unsafe { f1a2_try(2, &mut rpw)? };
    if ret.u32s[1] != BOOLOID || rvol.b[0] || rpw.b[0] {
        return Ok(false);
    }
    let mut rrn = SiftF1APgReq::sub(1).i(1, 1).i(2, 4).p(0, clause).p(1, vars);
    unsafe { f1a2_try(3, &mut rrn)? };
    let e = rrn.p[2];
    let mut rcg = SiftF1APgReq::sub(1).i(1, 1).i(2, 1).p(0, e);
    unsafe { f1a2_try(3, &mut rcg)? };
    let cells = rcg.i32s[3];
    if cells == 0 {
        return Ok(false);
    }
    let typid = unsafe { (*l).typid };
    let mut rop = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 3)
        .p(
            0,
            unsafe { crate::r3_f1_bm_ffi::root::a3_ops::cur_mcxt() }.cast(),
        )
        .p(1, e)
        .u(0, typid);
    unsafe { f1a2_try(3, &mut rop)? };
    let ct = unsafe { palloc_cur(size_of::<SiftF1CalTestC>(), false)? }.cast::<SiftF1CalTestC>();
    unsafe {
        *ct = SiftF1CalTestC {
            x: rop.p[3],
            typid,
            cells,
        };
    }
    *p = unsafe { MaybeUninit::zeroed().assume_init() };
    p.kind = F1P_CAL;
    p.leaf = unsafe { (*l).id };
    p.cal = ct.cast();
    Ok(true)
}

unsafe fn pred_and_of(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    clause: *mut c_void,
    p: &mut SiftF1PredC,
) -> Result<bool, SiftError> {
    let mut ni = SiftF1APgReq::sub(1).i(1, 0).p(0, clause);
    unsafe { call1_infallible(1, &mut ni) };
    if !(ni.i32s[2] == TAG_BOOL_EXPR && ni.b[0]) {
        return unsafe { leaf_pred_of(host, lay, clause, p) };
    }
    let args = ni.p[1];
    let n = unsafe { list_len(args) } as usize;
    let kids =
        unsafe { palloc_cur(n.max(1) * size_of::<SiftF1PredC>(), true)? }.cast::<SiftF1PredC>();
    *p = unsafe { MaybeUninit::zeroed().assume_init() };
    p.kind = F1P_AND;
    p.kid = kids;
    for i in 0..n {
        let arg = unsafe { list_nth_ptr(args, i as i32) };
        let k = unsafe { &mut *kids.add(i) };
        p.n += 1;
        if !unsafe { leaf_pred_of(host, lay, arg, k)? } || k.leaf != unsafe { (*kids).leaf } {
            return Ok(false);
        }
    }
    p.leaf = unsafe { (*kids).leaf };
    Ok(true)
}

pub(crate) unsafe fn pred_of_impl(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    mut clause: *mut c_void,
    p: &mut SiftF1PredC,
) -> Result<bool, SiftError> {
    let mut ni = SiftF1APgReq::sub(1).i(1, 0).p(0, clause);
    unsafe { call1_infallible(1, &mut ni) };
    if ni.i32s[2] == TAG_RESTRICT_INFO {
        clause = ni.p[1];
        ni = SiftF1APgReq::sub(1).i(1, 0).p(0, clause);
        unsafe { call1_infallible(1, &mut ni) };
    }
    if !(ni.i32s[2] == TAG_BOOL_EXPR && ni.b[1]) {
        return Ok(unsafe {
            leaf_pred_of(host, lay, clause, p)? || cal_pred_of(host, lay, clause, p)?
        });
    }
    let args = ni.p[1];
    let n = unsafe { list_len(args) } as usize;
    let kids =
        unsafe { palloc_cur(n.max(1) * size_of::<SiftF1PredC>(), true)? }.cast::<SiftF1PredC>();
    *p = unsafe { MaybeUninit::zeroed().assume_init() };
    p.kind = F1P_OR;
    p.kid = kids;
    for i in 0..n {
        let arg = unsafe { list_nth_ptr(args, i as i32) };
        let k = unsafe { &mut *kids.add(i) };
        p.n += 1;
        if !unsafe { pred_and_of(host, lay, arg, k)? } || k.leaf != unsafe { (*kids).leaf } {
            return Ok(false);
        }
    }
    p.leaf = unsafe { (*kids).leaf };
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_pred_of(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    clause: *mut c_void,
    p: *mut SiftF1PredC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = pred_of_impl(host, lay, clause, &mut *p)?;
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_line_acc(
    lin: *const c_void,
    n: i64,
    sum: i128,
    lo: i64,
    hi: i64,
    out: *mut AggAccC,
) -> bool {
    let o = unsafe { &mut *out };
    *o = unsafe { MaybeUninit::zeroed().assume_init() };
    o.n = n;
    if n == 0 {
        return true;
    }
    if !unsafe { sift_agg_linear_fits(lin.cast(), lo, hi) } {
        return false;
    }
    let mut s = CSiftI128 { lo: 0, hi: 0 };
    let src = CSiftI128 {
        lo: sum as u64,
        hi: (sum >> 64) as i64,
    };
    if !unsafe { sift_agg_linear_sum(lin.cast(), src, n, &mut s) } {
        return false;
    }
    o.v0 = s.lo;
    o.v1 = s.hi;
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_sum_acc(
    is_float: bool,
    n: i64,
    isum: i128,
    fsum: f64,
    out: *mut AggAccC,
) {
    let o = unsafe { &mut *out };
    o.n = n;
    if n == 0 {
        return;
    }
    if is_float {
        o.v0 = fsum.to_bits();
        o.v1 = 0;
    } else {
        o.v0 = isum as u64;
        o.v1 = (isum >> 64) as i64;
    }
}

pub(crate) unsafe fn count_only_impl(a: &SiftSrcFoldArgsC, scan: *const SiftF1ScanC) -> bool {
    let spec = unsafe { &*a.spec.cast::<CSiftAggSpec>() };
    if a.is_table
        || a.emit.is_some()
        || !a.star.is_null()
        || !a.gate.is_null()
        || a.stats.is_null()
        || !unsafe { sift_agg_spec_cubeable(a.spec.cast(), false, false, false) }
        || spec.nkeys != 0
        || spec.constant_groups
        || spec.vqual_prune_n != unsafe { list_len(spec.vqual) }
        || spec.naggs != 1
    {
        return false;
    }
    let a0 = unsafe { &*spec.agg };
    if a0.kind != SAGG_COUNT_STAR || a0.fclause != 0 {
        return false;
    }
    if !scan.is_null() {
        let sc = unsafe { &*scan };
        if !sc.keep.is_null() || !sc.bridge.is_null() || sc.ntypes > 0 || sc.tid_range {
            return false;
        }
    }
    true
}

pub(crate) unsafe fn count_only_reader_impl(
    a: &SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
) -> *const c_void {
    if unsafe { count_only_impl(a, scan) } {
        sift_f1_reader_of(a.is_table)
    } else {
        ptr::null()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_count_only(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
) -> bool {
    unsafe { count_only_impl(&*a, scan) }
}

pub unsafe extern "C" fn sift_f1_count_only_reader(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
) -> *const c_void {
    unsafe { count_only_reader_impl(&*a, scan) }
}

pub unsafe extern "C" fn sift_f1_zone_tests_preds(
    t: *const SiftF1ZoneTestsC,
    n: *mut c_int,
) -> *const SiftF1PredC {
    unsafe {
        if t.is_null() {
            *n = 0;
            ptr::null()
        } else {
            *n = (*t).n;
            (*t).pred
        }
    }
}

pub(crate) unsafe fn zone_tests_impl(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    quals: *mut c_void,
) -> Result<*mut SiftF1ZoneTestsC, SiftError> {
    let nq = unsafe { list_len(quals) } as usize;
    let t = unsafe { palloc_cur(size_of::<SiftF1ZoneTestsC>(), true)? }.cast::<SiftF1ZoneTestsC>();
    let preds =
        unsafe { palloc_cur(nq.max(1) * size_of::<SiftF1PredC>(), true)? }.cast::<SiftF1PredC>();
    unsafe { (*t).pred = preds };
    for i in 0..nq {
        let q = unsafe { list_nth_ptr(quals, i as i32) };
        let p = unsafe { &mut *preds.add(i) };
        unsafe { (*t).n += 1 };
        if !unsafe { pred_of_impl(host, lay, q, p)? } {
            return Ok(ptr::null_mut());
        }
    }
    Ok(t)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_zone_tests(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    quals: *mut c_void,
) -> *mut SiftF1ZoneTestsC {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = zone_tests_impl(host, lay, quals)?;
                Ok(())
            })
        });
    }
    out
}
