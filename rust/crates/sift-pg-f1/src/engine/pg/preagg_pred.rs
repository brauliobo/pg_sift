//! `SIFT_HOST_TRY`-guarded Format 1 predicate compiler,
//! zone tests, linear/sum accumulators, and count-only checks.

use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg_leaf;

use sift_host::SiftError;
use sift_pg_agg_exec::group::rec::fsum_of_double;
use sift_pg_agg_exec::misc::sift_agg_exact_float;

use crate::abi::ws::SiftF1ScanC;

use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::engine::pg::cal_key::SiftF1CalTestC;
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::cal_key::leaf_int;
use crate::engine::pg::cal_key::leaf_plain;
use crate::engine::preagg_orch::{AggAccC, SiftF1PredC};
use crate::engine::{
    F1P_AND, F1P_ANY, F1P_CAL, F1P_NOTNULL, F1P_NULL, F1P_OR, JSON_LEAF_ATTR_BASE, SAGG_COUNT_STAR,
    SCV_CODE, SF1O_EQ, SF1O_NE, SF1P_CMP, sift_agg_vatt_is_held, sift_agg_vatt_is_member,
    sift_agg_vatt_is_type, sift_agg_vatt_leaf,
};
use crate::execution_kernels::agg_abi::CSiftAggSpec;
use crate::host::sift_agg_spec_cubeable;
use crate::root::pg_callbacks::{list_len, list_nth_ptr, palloc_cur, rel_meta_info};
use crate::root::scan_sample_exports::sift_rs_eng_pred_cmp_op_name;
use crate::store_run::sift_f1_att_leaf;
use crate::store_run::sift_f1_reader_of;
use sift_abi::ffi::CSiftI128;
use sift_pg_agg_exec::cube_approx::{sift_agg_linear_fits, sift_agg_linear_sum};

use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

use crate::abi::pg_req::{
    F1A_TAG_BOOL_EXPR as TAG_BOOL_EXPR, F1A_TAG_CONST as TAG_CONST,
    F1A_TAG_NULL_TEST as TAG_NULL_TEST, F1A_TAG_OPER_EXPR as TAG_OPER_EXPR,
    F1A_TAG_RESTRICT_INFO as TAG_RESTRICT_INFO, F1A_TAG_SAO_EXPR as TAG_SAO_EXPR,
    F1A_TAG_VAR as TAG_VAR,
};

pub(crate) use crate::engine::pg::cal_key::SiftF1ZoneTestsC;

#[inline]
fn pred_int_like(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

#[inline]
fn pred_comparable(vt: u32, ct: u32) -> bool {
    (pred_int_like(vt) && pred_int_like(ct))
        || (vt == ct && matches!(vt, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID))
}

fn pred_cmp_op(opno: u32) -> Result<c_int, SiftError> {
    let r = unsafe { pg::operator_name(opno) }?;
    Ok(unsafe { sift_rs_eng_pred_cmp_op_name(r.cast()) })
}

pub(crate) unsafe fn heap_att_leaf_impl(
    index: *mut sift_abi::HostRel,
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

unsafe fn pred_qual_leaf(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    att: c_int,
) -> Result<*const SiftSrcLeafC, SiftError> {
    let hm = unsafe { rel_meta_info(host.cast())? };
    if hm.indrelid == 0 {
        if att <= hm.natts {
            Ok(unsafe { sift_f1_att_leaf(lay, att) })
        } else {
            Ok(ptr::null())
        }
    } else {
        unsafe { heap_att_leaf_impl(host.cast(), lay, att) }
    }
}

unsafe fn pred_null_leaf(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    att: c_int,
) -> Result<*const SiftSrcLeafC, SiftError> {
    if att >= JSON_LEAF_ATTR_BASE {
        let is_special = sift_agg_vatt_is_type(att)
            || sift_agg_vatt_is_held(att)
            || sift_agg_vatt_is_member(att);
        if is_special {
            return Ok(ptr::null());
        }
        let jl = sift_agg_vatt_leaf(att);
        return Ok(unsafe { sift_f1_att_leaf(lay, JSON_LEAF_ATTR_BASE + jl) });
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
    let ni = unsafe { pg::inspect_node(clause) }.unwrap_or_default();
    let tag = ni.0;
    if tag == TAG_NULL_TEST {
        if ni.4 {
            return Ok(false);
        }
        let vi = unsafe { pg::inspect_node(ni.3) }.unwrap_or_default();
        if vi.0 != TAG_VAR || vi.7 != 1 || vi.9 != 0 || vi.8 <= 0 {
            return Ok(false);
        }
        let l = unsafe { pred_null_leaf(host, lay, vi.8)? };
        if l.is_null() || unsafe { (*l).wide || (*l).lossy } {
            return Ok(false);
        }
        p.kind = if ni.5 { F1P_NULL } else { F1P_NOTNULL };
        p.leaf = unsafe { (*l).id };
        return Ok(true);
    }
    if tag == TAG_OPER_EXPR && unsafe { list_len(ni.3.cast()) } == 2 {
        let Some((vi, ki)) = (unsafe { comparison_args(ni.3.cast()) }) else {
            return Ok(false);
        };
        let op = pred_cmp_op(ni.1)?;
        let l = unsafe { pred_qual_leaf(host, lay, vi.8)? };
        if op == 0 || l.is_null() {
            return Ok(false);
        }
        p.kind = SF1P_CMP;
        p.leaf = unsafe { (*l).id };
        p.op = op;
        if pred_str_test(l, vi.1, ki.1, ni.2, ni.5, op) {
            p.collid = ni.2;
            let sp =
                unsafe { palloc_cur(size_of::<*const c_void>(), false)? }.cast::<*const c_void>();
            // Detoast text datum so `ph_text_bytes` receives a valid `text *`.
            let rt = unsafe { pg::scan_datum_get_text_pp(ki.6) }?;
            let rc = unsafe { pg::f4_datum(0, false, 0.0, true, rt.0, rt.1, false, 0) }?;
            unsafe { *sp = rc as usize as *const c_void };
            p.str_arr = sp;
            p.n = 1;
            return Ok(true);
        }
        if !pred_comparable(vi.1, ki.1) || !leaf_int(l) {
            return Ok(false);
        }
        let rik = unsafe { pg::int_key(ki.1, ki.6) }?;
        p.val = rik;
        return Ok(true);
    }
    if tag == TAG_SAO_EXPR {
        if !ni.4 || pred_cmp_op(ni.1)? != SF1O_EQ || unsafe { list_len(ni.3.cast()) } != 2 {
            return Ok(false);
        }
        let Some((vi, ki)) = (unsafe { comparison_args(ni.3.cast()) }) else {
            return Ok(false);
        };
        let l = unsafe { pred_qual_leaf(host, lay, vi.8)? };
        if l.is_null() {
            return Ok(false);
        }
        p.kind = F1P_ANY;
        p.leaf = unsafe { (*l).id };
        let ret = unsafe { pg::get_element_type(ki.1) }?;
        let elem = ret;
        if pred_str_test(l, vi.1, elem, ni.2, ni.5, SF1O_EQ) {
            let rd = unsafe { pg::datum_get_array_type_p(ki.6, true) }?;
            let n = rd.6.max(0) as usize;
            let el = rd.4.cast::<u64>();
            let nl = rd.5.cast::<bool>();
            let sp = unsafe { palloc_cur(n.max(1) * size_of::<*const c_void>(), false)? }
                .cast::<*const c_void>();
            let mut m = 0usize;
            for i in 0..n {
                if !unsafe { *nl.add(i) } {
                    let rt = unsafe { pg::scan_datum_get_text_pp(*el.add(i)) }?;
                    let rc = unsafe { pg::f4_datum(0, false, 0.0, true, rt.0, rt.1, false, 0) }?;
                    unsafe { *sp.add(m) = rc as usize as *const c_void };
                    m += 1;
                }
            }
            p.str_arr = sp;
            p.n = m as c_int;
            return Ok(true);
        }
        if !leaf_int(l) || !pred_comparable(vi.1, elem) {
            return Ok(false);
        }
        let rd = unsafe { pg::datum_get_array_type_p(ki.6, true) }?;
        let n = rd.6.max(0) as usize;
        let el = rd.4.cast::<u64>();
        let nl = rd.5.cast::<bool>();
        let sp = unsafe { palloc_cur(n.max(1) * size_of::<i64>(), false)? }.cast::<i64>();
        let mut m = 0usize;
        for i in 0..n {
            if !unsafe { *nl.add(i) } {
                let rik = unsafe { pg::int_key(elem, *el.add(i)) }?;
                unsafe { *sp.add(m) = rik };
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
    // SAFETY: caller upholds PG leaf call invariants.
    let rv =
        unsafe { pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 5, p0: clause).try_run()? };
    if !rv.b0 || unsafe { list_len(rv.p1.cast()) } != 1 {
        return Ok(false);
    }
    let vars = rv.p1;
    let v0 = unsafe { list_nth_ptr(vars.cast(), 0) };
    let vi = unsafe { pg::inspect_node(v0) }.unwrap_or_default();
    if vi.0 != TAG_VAR || vi.7 != 1 || vi.9 != 0 || vi.8 <= 0 {
        return Ok(false);
    }
    let l = unsafe { pred_qual_leaf(host, lay, vi.8)? };
    if l.is_null() || !leaf_int(l) {
        return Ok(false);
    }
    let ret = unsafe { pg::expr_type(clause) }?;
    let rvol = unsafe { pg::contain_volatile_functions(clause) }?;
    // SAFETY: caller upholds PG leaf call invariants.
    let rpw = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 1, p0: clause).try_run()?
    };
    if ret != BOOLOID || rvol || rpw.b0 {
        return Ok(false);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let rrn = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 4, p0: clause, p1: vars).try_run()?
    };
    let e = rrn.p2;
    // SAFETY: caller upholds PG leaf call invariants.
    let rcg = unsafe { pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 1, p0: e).try_run()? };
    let cells = rcg.i32s_3;
    if cells == 0 {
        return Ok(false);
    }
    let typid = unsafe { (*l).typid };
    // SAFETY: caller upholds PG leaf call invariants.
    let rop = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 3, p0:  crate::root::pg_callbacks::cur_mcxt() , p1: e, u32s_0: typid).try_run()?
    };
    let ct = unsafe { palloc_cur(size_of::<SiftF1CalTestC>(), false)? }.cast::<SiftF1CalTestC>();
    unsafe {
        *ct = SiftF1CalTestC {
            x: rop.p3.cast(),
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
    let ni = unsafe { pg::inspect_node(clause) }.unwrap_or_default();
    if !(ni.0 == TAG_BOOL_EXPR && ni.4) {
        return unsafe { leaf_pred_of(host, lay, clause, p) };
    }
    unsafe {
        compound_pred(ni.3.cast(), p, F1P_AND, |arg, k| {
            leaf_pred_of(host, lay, arg, k)
        })
    }
}

pub(crate) unsafe fn pred_of_impl(
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    mut clause: *mut c_void,
    p: &mut SiftF1PredC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut ni = pg::inspect_node(clause).unwrap_or_default();
        if ni.0 == TAG_RESTRICT_INFO {
            clause = ni.3;
            ni = pg::inspect_node(clause).unwrap_or_default();
        }
        if !(ni.0 == TAG_BOOL_EXPR && ni.5) {
            return Ok(leaf_pred_of(host, lay, clause, p)? || cal_pred_of(host, lay, clause, p)?);
        }

        compound_pred(ni.3.cast(), p, F1P_OR, |arg, k| {
            pred_and_of(host, lay, arg, k)
        })
    }
}

pub(crate) unsafe fn sift_f1_line_acc(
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

pub(crate) unsafe fn sift_f1_sum_acc(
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
    if is_float && !sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed) {
        *o = fsum_of_double(fsum, n);
    } else if is_float {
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
        || spec.vqual_prune_n != unsafe { list_len(spec.vqual.cast()) }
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
    quals: *mut sift_abi::PgList,
) -> Result<*mut SiftF1ZoneTestsC, SiftError> {
    let nq = unsafe { list_len(quals) } as usize;
    let t = unsafe { palloc_cur(size_of::<SiftF1ZoneTestsC>(), true)? }.cast::<SiftF1ZoneTestsC>();
    let preds =
        unsafe { palloc_cur(nq.max(1) * size_of::<SiftF1PredC>(), true)? }.cast::<SiftF1PredC>();
    unsafe { (*t).pred = preds };
    for i in 0..nq {
        let (q, p) = unsafe { (list_nth_ptr(quals, i as i32), &mut *preds.add(i)) };
        unsafe { (*t).n += 1 };
        if !unsafe { pred_of_impl(host, lay, q, p)? } {
            return Ok(ptr::null_mut());
        }
    }
    Ok(t)
}

pub(crate) unsafe fn binary_args(args: *mut sift_abi::PgList) -> (pg::NodeInfo, pg::NodeInfo) {
    let (a0, a1) = unsafe { (list_nth_ptr(args, 0), list_nth_ptr(args, 1)) };
    let vi = unsafe { pg::inspect_node(a0) }.unwrap_or_default();
    let ki = unsafe { pg::inspect_node(a1) }.unwrap_or_default();
    (vi, ki)
}

unsafe fn comparison_args(args: *mut sift_abi::PgList) -> Option<(pg::NodeInfo, pg::NodeInfo)> {
    let (vi, ki) = unsafe { binary_args(args) };
    if vi.0 != TAG_VAR || vi.7 != 1 || vi.9 != 0 || vi.8 <= 0 || ki.0 != TAG_CONST || ki.4 {
        return None;
    }
    Some((vi, ki))
}

unsafe fn compound_pred(
    args: *mut sift_abi::PgList,
    p: &mut SiftF1PredC,
    kind: c_int,
    mut child: impl FnMut(*mut c_void, &mut SiftF1PredC) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let n = unsafe { list_len(args) } as usize;
    let kids =
        unsafe { palloc_cur(n.max(1) * size_of::<SiftF1PredC>(), true)? }.cast::<SiftF1PredC>();
    *p = unsafe { MaybeUninit::zeroed().assume_init() };
    p.kind = kind;
    p.kid = kids;
    for i in 0..n {
        let (arg, k) = unsafe { (list_nth_ptr(args, i as i32), &mut *kids.add(i)) };
        p.n += 1;
        if !child(arg, k)? || k.leaf != unsafe { (*kids).leaf } {
            return Ok(false);
        }
    }
    p.leaf = unsafe { (*kids).leaf };
    Ok(true)
}
