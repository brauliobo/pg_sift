//! Thin C-ABI shim for range and network containment integer-lane encoding & evaluation
//! (`sift_col_am::shape`).

use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_col_am::shape::{
    CIDROID, COLW_R_ELEM, COLW_R_UNARY, DATEOID, INETOID, INT4OID, INT8OID, NET_W6, SPAN_FIT,
    ShapePlan, ShapePredSpec, TIMESTAMPOID, TIMESTAMPTZOID, bitmap_andnot_into, bitmap_or_into,
    build_inet_plan, build_range_plan, build_unary_plan, encode_range_span, filter_parity_bits,
    inet_v4_host_bits, net_node,
};

use crate::guard::{opt_slice, opt_slice_mut};

use super::col_abi::{
    SIFT_COL_SHAPE_INET, SIFT_COL_SHAPE_PREDS, SIFT_COL_SHAPE_RANGE, SIFT_COLOP_IN,
    SIFT_COLOP_NOTNULL, SIFT_COLW_SHAPE, SiftColDef, SiftColPred, SiftColSel, SiftColValue,
    SiftColVec, SiftColWTest, def_shape,
};
use super::host_alloc_in;

/// Compiled range/network shape test owned in the caller's `MemoryContext`.
#[repr(C)]
struct SiftColShape {
    nalt: c_int,
    npred: [c_int; 2],
    pred: [[SiftColPred; SIFT_COL_SHAPE_PREDS]; 2],
    val: [[SiftColValue; SIFT_COL_SHAPE_PREDS]; 2],
    anc: [SiftColValue; (NET_W6 as usize) + 1],
    decide_all: bool,
    decide_rows: bool,
    fn_info: *mut c_void,
    operand: usize,
    unary: bool,
    negate: bool,
    parity: c_int,
}

#[inline]
unsafe fn sift_col_sel_idx(sel: *const SiftColSel, idx: *mut u32) {
    let _ = unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_idx(sel.cast(), idx) };
}

#[inline]
unsafe fn sift_col_sel_count(sel: *mut SiftColSel) -> u32 {
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_count(sel.cast()) }
}

unsafe extern "C" {
    fn sift_flip7_shape_range_elem_oid(typid: u32) -> u32;
    fn sift_flip7_shape_range_deser(
        d: usize,
        empty: *mut bool,
        lo_inf: *mut bool,
        lo_inc: *mut bool,
        lo_val: *mut i64,
        hi_inf: *mut bool,
        hi_inc: *mut bool,
        hi_val: *mut i64,
    ) -> bool;
    fn sift_flip7_shape_inet_info(d: usize, is_v4: *mut bool, bits: *mut c_int, prefix: *mut u64);
    fn sift_flip7_shape_elem_key(typid: u32, operand: usize) -> i64;
    fn sift_flip7_shape_fmgr_init(op: c_int, mcxt: *mut HostMemCtx) -> *mut c_void;
    fn sift_flip7_shape_decide(
        unit: *const c_void,
        col: c_int,
        fn_info: *mut c_void,
        operand: usize,
        unary: bool,
        negate: bool,
        rows: *mut SiftColSel,
    );
    fn sift_col_filter(
        unit: *const c_void,
        preds: *const SiftColPred,
        npreds: c_int,
        sel: *mut SiftColSel,
    ) -> bool;
    fn sift_col_read(unit: *const c_void, col: c_int, sel: *const SiftColSel, vec: *mut SiftColVec);
    fn sift_colw_sel_copy(unit: *const c_void, base: *const SiftColSel) -> *mut SiftColSel;
    fn sift_colw_ovf_rows(unit: *const c_void, col: c_int, sel: *const SiftColSel, out: *mut u64);
    fn sift_flip7_col_unit_def_shape(unit: *const c_void, col: c_int) -> c_int;
}

fn materialize_plan(sh: &mut SiftColShape, wt: &mut SiftColWTest, plan: &ShapePlan) {
    wt.verdict = plan.verdict;
    sh.nalt = plan.nalt as c_int;
    sh.decide_all = plan.decide_all;
    sh.decide_rows = plan.decide_rows;
    sh.unary = plan.unary;
    sh.negate = plan.negate;
    sh.parity = plan.parity;
    for (i, &node) in plan.anc.iter().enumerate() {
        sh.anc[i] = SiftColValue::from_i64(node);
    }
    let anc_ptr = sh.anc.as_ptr();
    for alt in 0..2 {
        sh.npred[alt] = plan.alts[alt].len() as c_int;
        for (k, &spec) in plan.alts[alt].iter().enumerate() {
            match spec {
                ShapePredSpec::Scalar { col, op, key } => {
                    sh.val[alt][k] = SiftColValue::from_i64(key);
                    sh.pred[alt][k] = SiftColPred {
                        col,
                        op,
                        nvals: 1,
                        vals: &raw const sh.val[alt][k],
                        collid: 0,
                        exc_pass: false,
                    };
                }
                ShapePredSpec::NotNull { col } => {
                    sh.pred[alt][k] = SiftColPred {
                        col,
                        op: SIFT_COLOP_NOTNULL as c_int,
                        nvals: 0,
                        vals: ptr::null(),
                        collid: 0,
                        exc_pass: false,
                    };
                }
                ShapePredSpec::Ancestors { col, count } => {
                    sh.pred[alt][k] = SiftColPred {
                        col,
                        op: SIFT_COLOP_IN as c_int,
                        nvals: count as c_int,
                        vals: anc_ptr,
                        collid: 0,
                        exc_pass: false,
                    };
                }
            }
        }
    }
}

/// Returns shape class (`SIFT_COL_SHAPE_RANGE`, `SIFT_COL_SHAPE_INET`, or `0`) for PostgreSQL type `typid`.
pub(crate) fn sift_col_shape_of(typid: u32) -> c_int {
    if typid == INETOID || typid == CIDROID {
        return SIFT_COL_SHAPE_INET;
    }
    // SAFETY: queries PG range typecache inside `PG_TRY`.
    let elem = unsafe { sift_flip7_shape_range_elem_oid(typid) };
    match elem {
        INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID => SIFT_COL_SHAPE_RANGE,
        _ => 0,
    }
}

/// Decodes range datum `d` into `(first, last)` integer-lane endpoints; returns false on overflow.
///
/// # Safety
/// `first` and `last` must be valid writable pointers; `d` must be a valid range `Datum`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_range_span(d: usize, first: *mut i64, last: *mut i64) -> bool {
    let (mut empty, mut lo_inf, mut lo_inc, mut hi_inf, mut hi_inc) =
        (false, false, false, false, false);
    let (mut lo_val, mut hi_val) = (0i64, 0i64);
    // SAFETY: deserializes PostgreSQL `RangeType` via `PG_TRY`-guarded C helper.
    if !unsafe {
        sift_flip7_shape_range_deser(
            d,
            &mut empty,
            &mut lo_inf,
            &mut lo_inc,
            &mut lo_val,
            &mut hi_inf,
            &mut hi_inc,
            &mut hi_val,
        )
    } {
        return false;
    }
    if let Some((f, l)) = encode_range_span(empty, lo_inf, lo_inc, lo_val, hi_inf, hi_inc, hi_val) {
        // SAFETY: caller guarantees `first` and `last` are writable.
        unsafe {
            *first = f;
            *last = l;
        }
        true
    } else {
        false
    }
}

/// Populates the 2 shape lanes `v[1..=2]` from datum `d` for head leaf `def`.
///
/// # Safety
/// `def` must be readable and `v` must point to at least 3 writable `SiftColValue`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shape_values(
    def: *const SiftColDef,
    d: usize,
    v: *mut SiftColValue,
) {
    // SAFETY: caller guarantees `def` is readable and `v` holds 3 writable slots.
    let (Some(def_ref), vals) = (unsafe { def.as_ref() }, unsafe { opt_slice_mut(v, 3) }) else {
        return;
    };
    if vals.len() < 3 {
        return;
    }
    if def_shape(def_ref) == SIFT_COL_SHAPE_RANGE {
        let (mut first, mut last) = (0i64, 0i64);
        // SAFETY: `d` is a valid range datum.
        if unsafe { sift_col_range_span(d, &mut first, &mut last) } {
            vals[1].v.i = first;
            vals[2].v.i = last;
        } else {
            vals[1].isnull = true;
            vals[1].overflow = true;
            vals[2].isnull = true;
            vals[2].overflow = true;
        }
    } else {
        let (mut is_v4, mut bits, mut prefix) = (true, 0i32, 0u64);
        // SAFETY: `d` is a valid inet/cidr datum.
        unsafe { sift_flip7_shape_inet_info(d, &mut is_v4, &mut bits, &mut prefix) };
        let (node, _, _) = net_node(is_v4, prefix, bits);
        vals[1].v.i = node;
        if is_v4 {
            vals[2].v.i = inet_v4_host_bits(prefix, bits);
        } else {
            vals[2].isnull = true;
        }
    }
}

/// Compiles a range or network shape test into `t` using memory context `mcxt`.
///
/// # Safety
/// `def`, `mcxt`, and `t` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shape_test(
    def: *const SiftColDef,
    typid: u32,
    op: c_int,
    operand: usize,
    mcxt: *mut HostMemCtx,
    t: *mut SiftColWTest,
) {
    // SAFETY: caller guarantees `def` and `t` are valid.
    let (Some(def_ref), Some(wt)) = (unsafe { def.as_ref() }, unsafe { t.as_mut() }) else {
        return;
    };
    // SAFETY: allocates zeroed `SiftColShape` in `mcxt`.
    let sh_ptr = unsafe {
        host_alloc_in(
            mcxt,
            size_of::<SiftColShape>(),
            align_of::<SiftColShape>(),
            true,
        )
    }
    .cast::<SiftColShape>();
    // SAFETY: `sh_ptr` is freshly allocated when non-null.
    let Some(sh) = (unsafe { sh_ptr.as_mut() }) else {
        return;
    };
    sh.operand = operand;
    // SAFETY: initializes `FmgrInfo` in `mcxt`.
    sh.fn_info = unsafe { sift_flip7_shape_fmgr_init(op, mcxt) };
    wt.shape = sh_ptr.cast();
    wt.pred.col = def_ref.id as c_int;
    let col = def_ref.id as c_int;

    let plan = if op >= COLW_R_UNARY {
        let elem = if op >= sift_col_am::shape::COLW_R_LOWER_INC {
            // SAFETY: queries range element OID inside `PG_TRY`.
            unsafe { sift_flip7_shape_range_elem_oid(typid) }
        } else {
            0
        };
        build_unary_plan(col, elem, op)
    } else if def_shape(def_ref) == SIFT_COL_SHAPE_INET {
        let (mut is_v4, mut bits, mut prefix) = (true, 0i32, 0u64);
        // SAFETY: extracts inet fields via C helper without longjmp.
        unsafe { sift_flip7_shape_inet_info(operand, &mut is_v4, &mut bits, &mut prefix) };
        build_inet_plan(col, op, is_v4, bits, prefix)
    } else if op == COLW_R_ELEM {
        // SAFETY: reads element key via PG helper.
        let v = unsafe { sift_flip7_shape_elem_key(typid, operand) };
        let fits = v > -SPAN_FIT && v < SPAN_FIT;
        build_range_plan(col, op, fits, false, 2 * v, 2 * v)
    } else {
        let (mut empty, mut lo_inf, mut lo_inc, mut hi_inf, mut hi_inc) =
            (false, false, false, false, false);
        let (mut lo_val, mut hi_val) = (0i64, 0i64);
        // SAFETY: deserializes range operand via `PG_TRY`-guarded C helper.
        let ok = unsafe {
            sift_flip7_shape_range_deser(
                operand,
                &mut empty,
                &mut lo_inf,
                &mut lo_inc,
                &mut lo_val,
                &mut hi_inf,
                &mut hi_inc,
                &mut hi_val,
            )
        };
        let encoded = ok
            .then(|| encode_range_span(empty, lo_inf, lo_inc, lo_val, hi_inf, hi_inc, hi_val))
            .flatten();
        match encoded {
            Some((f, l)) => build_range_plan(col, op, true, empty, f, l),
            None => build_range_plan(col, op, false, empty, 0, 0),
        }
    };
    materialize_plan(sh, wt, &plan);
}

/// Exposes the disjunctive lane-predicate alternatives of a shape test for unit pruning.
///
/// # Safety
/// `t`, `alt`, and `npred` must be valid pointers (`alt` and `npred` of length 2).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_alts(
    t: *const SiftColWTest,
    alt: *mut *const SiftColPred,
    npred: *mut c_int,
) -> c_int {
    // SAFETY: caller guarantees `t`, `alt[..2]`, and `npred[..2]` are valid.
    let (Some(wt), alt_sl, npred_sl) = (
        unsafe { t.as_ref() },
        unsafe { opt_slice_mut(alt, 2) },
        unsafe { opt_slice_mut(npred, 2) },
    ) else {
        return 0;
    };
    if wt.verdict != SIFT_COLW_SHAPE || wt.shape.is_null() || alt_sl.len() < 2 || npred_sl.len() < 2
    {
        return 0;
    }
    // SAFETY: `wt.shape` points to a valid `SiftColShape`.
    let sh = unsafe { &*wt.shape.cast::<SiftColShape>() };
    if sh.decide_all {
        return 0;
    }
    for a in 0..(sh.nalt as usize).min(2) {
        alt_sl[a] = sh.pred[a].as_ptr();
        npred_sl[a] = sh.npred[a];
    }
    sh.nalt
}

fn sel_or_into(dst: *mut SiftColSel, src: *const SiftColSel) {
    // SAFETY: `dst` and `src` hold identical `nwords` valid bitmaps.
    unsafe {
        let nw = (*dst).nwords as usize;
        bitmap_or_into(opt_slice_mut((*dst).bits, nw), opt_slice((*src).bits, nw));
        sift_col_sel_count(dst);
    }
}

fn sel_andnot_into(dst: *mut SiftColSel, src: *const SiftColSel) {
    // SAFETY: `dst` and `src` hold identical `nwords` valid bitmaps.
    unsafe {
        let nw = (*dst).nwords as usize;
        bitmap_andnot_into(opt_slice_mut((*dst).bits, nw), opt_slice((*src).bits, nw));
        sift_col_sel_count(dst);
    }
}

fn parity_rows(unit: *const c_void, sh: &SiftColShape, rows: *mut SiftColSel) {
    // SAFETY: `rows` is valid.
    let count = unsafe { (*rows).count } as usize;
    if count == 0 {
        return;
    }
    let mut vec = SiftColVec {
        store: 0,
        n: 0,
        i: ptr::null(),
        f: ptr::null(),
        codes: ptr::null(),
        dict: ptr::null(),
        voff: ptr::null(),
        vbytes: ptr::null(),
        nulls: ptr::null(),
        ovf: ptr::null(),
        offsets: ptr::null(),
        nrows: 0,
    };
    let mut idx = vec![0u32; count + 16];
    // SAFETY: reads parity lane and selection indices via C helpers.
    unsafe {
        sift_col_read(unit, sh.parity, rows, &mut vec);
        sift_col_sel_idx(rows, idx.as_mut_ptr());
        let nw = (*rows).nwords as usize;
        let vals = opt_slice(vec.i, count);
        let bits = opt_slice_mut((*rows).bits, nw);
        filter_parity_bits(vals, &idx[..count], sh.negate, bits);
        sift_col_sel_count(rows);
    }
}

/// Applies compiled shape test `t` to `unit`, narrowing `sel` in place.
///
/// # Safety
/// `unit`, `t`, and `sel` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shape_apply(
    unit: *const c_void,
    t: *const SiftColWTest,
    sel: *mut SiftColSel,
) -> bool {
    if unit.is_null() || sel.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `t` is valid.
    let Some(wt) = (unsafe { t.as_ref() }) else {
        return false;
    };
    if wt.shape.is_null() {
        return false;
    }
    // SAFETY: `wt.shape` is a valid `SiftColShape` and `unit` is valid.
    let (sh, col_shape) = unsafe {
        (
            &*wt.shape.cast::<SiftColShape>(),
            sift_flip7_col_unit_def_shape(unit, wt.pred.col),
        )
    };
    let col = wt.pred.col;

    if sh.nalt == 1 && !sh.decide_all && !sh.decide_rows && col_shape == SIFT_COL_SHAPE_INET {
        // SAFETY: narrows `sel` in place via lane predicates.
        unsafe {
            if !sift_col_filter(unit, sh.pred[0].as_ptr(), sh.npred[0], sel) {
                opt_slice_mut((*sel).bits, (*sel).nwords as usize).fill(0);
            }
            return sift_col_sel_count(sel) > 0;
        }
    }

    // SAFETY: allocates and zeroes working selection bitmaps via C helpers.
    let (res, hard) = unsafe {
        let res = sift_colw_sel_copy(unit, sel);
        let hard = sift_colw_sel_copy(unit, sel);
        opt_slice_mut((*res).bits, (*res).nwords as usize).fill(0);
        opt_slice_mut((*hard).bits, (*hard).nwords as usize).fill(0);
        (res, hard)
    };

    if sh.decide_all {
        let nn = SiftColPred {
            col,
            op: SIFT_COLOP_NOTNULL as c_int,
            nvals: 0,
            vals: ptr::null(),
            collid: 0,
            exc_pass: false,
        };
        // SAFETY: filters non-null rows into `hard`.
        unsafe {
            if sift_col_filter(unit, &nn, 1, sel) {
                let nw = (*sel).nwords as usize;
                opt_slice_mut((*hard).bits, nw).copy_from_slice(opt_slice((*sel).bits, nw));
            }
        }
    } else {
        for a in 0..(sh.nalt as usize) {
            // SAFETY: evaluates alternative `a` and ORs into `res`.
            let one = unsafe { sift_colw_sel_copy(unit, sel) };
            // SAFETY: filters `one` using alternative `a`.
            if unsafe { sift_col_filter(unit, sh.pred[a].as_ptr(), sh.npred[a], one) } {
                sel_or_into(res, one);
            }
        }
        if col_shape == SIFT_COL_SHAPE_RANGE {
            // SAFETY: collects overflow rows into `hard` and removes them from `res`.
            unsafe { sift_colw_ovf_rows(unit, col + 1, sel, (*hard).bits) };
            sel_andnot_into(res, hard);
        }
        if sh.parity != 0 {
            parity_rows(unit, sh, res);
        }
        if sh.decide_rows {
            sel_or_into(hard, res);
            // SAFETY: zeroes `res` bitmap.
            unsafe { opt_slice_mut((*res).bits, (*res).nwords as usize).fill(0) };
        }
    }

    // SAFETY: decides candidate rows in `hard` using PostgreSQL's operator inside `PG_TRY`.
    unsafe {
        sift_col_sel_count(hard);
        sift_flip7_shape_decide(unit, col, sh.fn_info, sh.operand, sh.unary, sh.negate, hard);
        sel_or_into(res, hard);
        let nw = (*sel).nwords as usize;
        opt_slice_mut((*sel).bits, nw).copy_from_slice(opt_slice((*res).bits, nw));
        sift_col_sel_count(sel) > 0
    }
}
