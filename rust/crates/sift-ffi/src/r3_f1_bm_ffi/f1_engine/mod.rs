//! Format 1 aggregate/order/unnest engine cutover (`src/col/f1_engine/*.c`).

pub mod cube_abi;
pub mod cube_orch;
pub mod cube_sinks;
pub mod gorder;
pub mod gorder_exec;
pub mod misc_driver;
pub mod misc_orch;
pub mod misc_test_sql;
pub mod pagg_sql;
pub mod pg_cal_key;
pub mod pg_cube_ops;
pub mod pg_cube_rd;
pub mod pg_gorder;
pub mod pg_gorder_op;
pub mod pg_hyb_scope;
pub mod pg_pagg_rc;
pub mod pg_preagg_pred;
pub mod pg_src_docs;
pub mod pg_src_jsonb;
#[cfg(feature = "testing")]
pub mod pg_test_sql;
pub mod pg_topn;
pub mod pg_unnest;
pub mod pg_unnest_batch;
pub mod pg_unnest_open;
pub mod pg_unnest_par;
pub mod preagg;
pub mod preagg_eval_ffi;
pub mod preagg_orch;
pub mod unnest;
pub mod unnest_driver;
pub mod unnest_exec;
pub mod unnest_orch;

use core::ffi::c_int;

pub const SF1V_NONE: c_int = 0;
pub const SF1V_SOME: c_int = 1;
pub const SF1V_ALL: c_int = 2;

pub const SF1O_LT: c_int = 1;
pub const SF1O_LE: c_int = 2;
pub const SF1O_EQ: c_int = 3;
pub const SF1O_GE: c_int = 4;
pub const SF1O_GT: c_int = 5;
pub const SF1O_NE: c_int = 6;

pub const SIFT_CAL_DAY: c_int = 1;
pub const SIFT_CAL_MONTH: c_int = 2;
pub const SIFT_AGG_CELL_DAY: c_int = 1;
pub const SIFT_AGG_CELL_MONTH: c_int = 2;
pub const SIFT_AGG_CELL_YEAR: c_int = 4;

pub const BT_LESS: c_int = 1;
pub const BT_LESS_EQUAL: c_int = 2;
pub const BT_EQUAL: c_int = 3;
pub const BT_GREATER_EQUAL: c_int = 4;
pub const BT_GREATER: c_int = 5;

const GORD_UNIT_FETCH: f64 = 16.0;
const GORD_VET_PAGE: f64 = 4.0;
const GORD_NEXT_FETCH: f64 = 0.25;
const GORD_PLAN_COVER: f64 = 0.9;

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
pub unsafe extern "C" fn sift_rs_eng_cmp_holds(op: c_int, c: c_int) -> bool {
    match op {
        SF1O_LT => c < 0,
        SF1O_LE => c <= 0,
        SF1O_EQ => c == 0,
        SF1O_GE => c >= 0,
        SF1O_GT => c > 0,
        SF1O_NE => c != 0,
        _ => false,
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_grain_in(cells: c_int, grain: c_int) -> bool {
    match grain {
        SIFT_CAL_DAY => (cells & SIFT_AGG_CELL_DAY) != 0,
        SIFT_CAL_MONTH => (cells & SIFT_AGG_CELL_MONTH) != 0,
        _ => (cells & SIFT_AGG_CELL_YEAR) != 0,
    }
}

/// # Safety
/// `has_lo`, `lo`, `has_hi`, `hi` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_int_bound_narrow(
    strat: c_int,
    v: i64,
    has_lo: *mut bool,
    lo: *mut i64,
    has_hi: *mut bool,
    hi: *mut i64,
) {
    // SAFETY: out pointers are non-null.
    let (hlo, rlo, hhi, rhi) = unsafe { (&mut *has_lo, &mut *lo, &mut *has_hi, &mut *hi) };
    let apply_end = |is_hi: bool,
                     strict: bool,
                     h_dst: &mut bool,
                     r_dst: &mut i64,
                     h_opp: &mut bool,
                     r_opp: &mut i64| {
        let e = if strict {
            let shifted = if is_hi {
                v.checked_sub(1)
            } else {
                v.checked_add(1)
            };
            match shifted {
                Some(x) => x,
                None => {
                    *h_opp = true;
                    *r_opp = if is_hi { 1 } else { 0 };
                    if is_hi { 0 } else { 1 }
                }
            }
        } else {
            v
        };
        *r_dst = if *h_dst {
            if is_hi {
                (*r_dst).min(e)
            } else {
                (*r_dst).max(e)
            }
        } else {
            e
        };
        *h_dst = true;
    };
    if strat == BT_LESS || strat == BT_LESS_EQUAL || strat == BT_EQUAL {
        apply_end(true, strat == BT_LESS, hhi, rhi, hlo, rlo);
    }
    if strat == BT_GREATER || strat == BT_GREATER_EQUAL || strat == BT_EQUAL {
        apply_end(false, strat == BT_GREATER, hlo, rlo, hhi, rhi);
    }
}

/// # Safety
/// `lo`, `hi` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_strat_range(
    strat: c_int,
    v: i64,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    let mut rlo = i64::MIN;
    let mut rhi = i64::MAX;
    if strat == BT_LESS {
        match v.checked_sub(1) {
            Some(x) => rhi = x,
            None => return false,
        }
    } else if strat == BT_GREATER {
        match v.checked_add(1) {
            Some(x) => rlo = x,
            None => return false,
        }
    } else {
        if strat != BT_GREATER_EQUAL {
            rhi = v;
        }
        if strat != BT_LESS_EQUAL {
            rlo = v;
        }
    }
    // SAFETY: out pointers are non-null.
    unsafe {
        *lo = rlo;
        *hi = rhi;
    }
    true
}

/// # Safety
/// `out_budget` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_eng_walk_budget_calc(
    rows: f64,
    relpages: f64,
    vis: f64,
    corr: f64,
    cur_rows: u64,
    skip_rows: u64,
    uquals: bool,
    out_budget: *mut u64,
) -> bool {
    let denom = 1.0 - corr * corr * (1.0 - GORD_NEXT_FETCH);
    let fetches = (rows / GORD_UNIT_FETCH
        + GORD_VET_PAGE * (1.0 - vis) * rows.min(relpages.max(1.0)))
        / denom;
    let skipped = if uquals { skip_rows.min(cur_rows) } else { 0 };
    let winners = rows.min((cur_rows - skipped) as f64);
    if fetches < winners {
        return false;
    }
    // SAFETY: `out_budget` is non-null.
    unsafe { *out_budget = (fetches - winners) as u64 };
    true
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_walk_rows_est(
    pinned: bool,
    gord_cover: f64,
    ndistinct: f64,
    sel: f64,
    rows: u64,
    budget: u64,
) -> f64 {
    if !pinned && gord_cover < GORD_PLAN_COVER {
        return -1.0;
    }
    let rest = if pinned && ndistinct > 0.0 {
        (sel * ndistinct).min(1.0)
    } else {
        sel
    };
    let walked = (rows as f64) / rest.max(1e-9);
    if walked <= (budget as f64) {
        walked
    } else {
        -1.0
    }
}

pub(crate) use crate::abi::consts::{SAGG_SRC_ATTR, SIFT_AGG_SCALE_DATUM};
pub(crate) use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::{
    SIFT_AGG_JB_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JTEXT_VATT,
    SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
};
pub(crate) use crate::r3_f1_ws_ffi::abi::{
    SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_AGG_JLEAF_VATT,
};
pub(crate) use crate::r3_tbl2_ffi::col_am_preds_core::{SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL};
pub(crate) use crate::unnest_pg::abi::{
    SAGG_E_EACH, SAGG_E_EACH_TEXT, SAGG_E_ELEMS_INT, SAGG_E_ELEMS_TEXT, SAGG_E_MEMBERS,
    SAGG_E_PATH, SAGG_E_RECORDSET, SAGG_E_UNNEST, SIFT_AGG_JHELD_VATT, SIFT_AGG_JPRES_VATT,
    SIFT_AGG_XFLAG_VATT, SVD_PG_EXPR,
};
pub(crate) use sift_abi::agg::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64,
    SAGG_C_NONE, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GEN_PG,
    SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT, SVEC_BOOL, SVEC_DATUM,
    SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW,
};
pub(crate) use sift_abi::col::{
    SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_ISNULL, SIFT_COLOP_LT, SIFT_COLOP_PREFIX,
    SIFT_COLOP_SUFFIX,
};

pub(crate) const F1_AGG_JTYPE_VATT: c_int = SIFT_AGG_JVIRT_VATT;
pub(crate) const F1_AGG_JF8_VATT: c_int = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
pub(crate) const F1_LIKE_PREFIX: u32 = 2;
pub(crate) const SIFT_LIKE_SUFFIX: u32 = 3;

pub(crate) const F1P_NULL: c_int = 0;
pub(crate) const F1P_NOTNULL: c_int = 1;
pub(crate) const SF1P_CMP: c_int = 2;
pub(crate) const F1P_ANY: c_int = 3;
pub(crate) const F1P_AND: c_int = 4;
pub(crate) const F1P_OR: c_int = 5;
pub(crate) const F1P_CAL: c_int = 6;

#[inline]
pub(crate) fn sift_agg_vatt_is_json(attno: c_int) -> bool {
    attno >= SIFT_AGG_JVIRT_VATT
}

#[inline]
pub(crate) fn sift_agg_vatt_is_member(attno: c_int) -> bool {
    attno >= SIFT_AGG_JMEMBER_VATT
}

#[inline]
pub(crate) fn sift_agg_vatt_leaf(attno: c_int) -> c_int {
    (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub(crate) fn sift_agg_vatt_is_presence(attno: c_int) -> bool {
    (SIFT_AGG_JPRES_VATT..SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN).contains(&attno)
}

#[inline]
pub(crate) fn sift_agg_vatt_is_held(attno: c_int) -> bool {
    (SIFT_AGG_JHELD_VATT..SIFT_AGG_JHELD_VATT + SIFT_AGG_JVIRT_SPAN).contains(&attno)
}

#[inline]
pub(crate) fn sift_agg_vatt_is_type(attno: c_int) -> bool {
    (F1_AGG_JTYPE_VATT..SIFT_AGG_JTEXT_VATT).contains(&attno) || sift_agg_vatt_is_presence(attno)
}

#[inline]
pub(crate) fn sift_agg_vatt_is_int_cast(attno: c_int) -> bool {
    (SIFT_AGG_JINT_VATT..SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN).contains(&attno)
}

#[inline]
pub(crate) fn sift_agg_member_vatt(jmember: c_int, jsonb_cast: bool) -> c_int {
    SIFT_AGG_JMEMBER_VATT + 2 * (jmember - 1) + c_int::from(jsonb_cast)
}

#[inline]
pub(crate) fn sift_agg_jvatt_base(jtype: bool, jint: bool, typid: u32) -> c_int {
    use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT8OID};
    if jtype {
        if typid == BOOLOID {
            SIFT_AGG_JPRES_VATT
        } else {
            F1_AGG_JTYPE_VATT
        }
    } else if jint {
        SIFT_AGG_JINT_VATT
    } else if typid == FLOAT8OID || typid == FLOAT4OID {
        F1_AGG_JF8_VATT
    } else if typid == BOOLOID {
        SIFT_AGG_JB_VATT
    } else if typid == INT8OID {
        SIFT_AGG_JHELD_VATT
    } else {
        SIFT_AGG_JTEXT_VATT
    }
}

#[inline]
pub(crate) fn sift_agg_col_is_flag(c: &crate::agg_exec_f2_ffi::expr_str::CSiftAggCol) -> bool {
    c.src == SAGG_SRC_ATTR
        && c.derive == 0
        && c.jleaf == 0
        && (SIFT_AGG_XFLAG_VATT..SIFT_AGG_XFLAG_VATT + 16).contains(&c.attno)
}

#[inline]
pub(crate) fn sift_agg_col_input_attno(c: &crate::agg_exec_f2_ffi::expr_str::CSiftAggCol) -> c_int {
    if c.jmember > 0 {
        return sift_agg_member_vatt(c.jmember, c.jsonb_cast);
    }
    if c.jleaf == 0 {
        return c.attno;
    }
    sift_agg_jvatt_base(c.jtype, c.jint, c.typid) + c.jleaf - 1
}

#[inline]
pub(crate) fn sift_agg_vatt_col(
    attno: c_int,
    att: c_int,
    typid: u32,
    scale: c_int,
) -> crate::agg_exec_f2_ffi::expr_str::CSiftAggCol {
    crate::agg_exec_f2_ffi::expr_str::CSiftAggCol {
        attno: att,
        typid,
        scale,
        jleaf: sift_agg_vatt_leaf(attno) + 1,
        jmember: 0,
        jtype: sift_agg_vatt_is_type(attno),
        jsonb_cast: false,
        jint: sift_agg_vatt_is_int_cast(attno),
        src: 0,
        dim: 0,
        slot: 0,
        derive: 0,
        collid: 0,
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_spec_fvec(
    s: *const crate::r3_aex_ffi::agg_abi::CSiftAggSpec,
) -> c_int {
    let sr = unsafe { &*s };
    let mut at = 2 * sr.naggs;
    for i in 0..sr.naggs as usize {
        at += unsafe { (*sr.agg.add(i)).nxcols };
    }
    at
}

#[inline]
pub(crate) unsafe fn sift_agg_spec_nvec(
    s: *const crate::r3_aex_ffi::agg_abi::CSiftAggSpec,
) -> c_int {
    unsafe { sift_agg_spec_fvec(s) + (*s).nfcols }
}

#[inline]
pub(crate) unsafe fn sift_agg_vec_takes_nan(
    spec: *const crate::r3_aex_ffi::agg_abi::CSiftAggSpec,
    v: c_int,
) -> bool {
    use sift_abi::pg::NUMERICOID;
    let sr = unsafe { &*spec };
    let f = v - unsafe { sift_agg_spec_fvec(spec) };
    if f >= 0 && f < sr.nfcols {
        let fc = &sr.fcol[f as usize];
        return fc.typid == NUMERICOID && fc.derive == 0;
    }
    if v >= 2 * sr.naggs {
        return true;
    }
    if v < sr.naggs {
        let a = unsafe { &*sr.agg.add(v as usize) };
        let reads = a.kind != SAGG_COUNT_STAR && a.kind != SAGG_GROUPING;
        let takes = matches!(
            a.kind,
            SAGG_COUNT
                | SAGG_SUM
                | SAGG_AVG
                | SAGG_MIN
                | SAGG_MAX
                | SAGG_SUM_DISTINCT
                | SAGG_AVG_DISTINCT
        ) || (a.kind == SAGG_COUNT_DISTINCT && a.nxcols == 0);
        if reads && (takes || a.nxcols > 0) {
            return true;
        }
    }
    unsafe { crate::r3_agv_ffi::s1_gen_exports::sift_agg_vec_of_gen(spec.cast(), v) }
}

#[inline]
pub(crate) fn sift_agg_elem_fn_tests_only(fn_kind: u32) -> bool {
    fn_kind == SAGG_E_PATH || fn_kind == SAGG_E_ELEMS_INT
}

#[inline]
pub(crate) unsafe fn sift_agg_stream_joined(
    x: *const crate::r3_aex_ffi::agg_abi::CSiftAggExt,
    s: c_int,
) -> bool {
    let xr = unsafe { &*x };
    let mut any = false;
    for k in 0..xr.ntests as usize {
        if xr.test[k].stream == s {
            if !xr.test[k].joined {
                return false;
            }
            any = true;
        }
    }
    any
}

#[inline]
pub(crate) unsafe fn sift_agg_ext_stream(
    x: *const crate::r3_aex_ffi::agg_abi::CSiftAggExt,
    s: c_int,
) -> *const crate::r3_aex_ffi::agg_abi::CSiftAggXElem {
    let xr = unsafe { &*x };
    if s == 0 {
        core::ptr::addr_of!(xr.elem)
    } else {
        core::ptr::addr_of!(xr.streams[(s - 1) as usize])
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_ext_stream_names(
    x: *const crate::r3_aex_ffi::agg_abi::CSiftAggExt,
    s: c_int,
) -> *mut core::ffi::c_void {
    let xr = unsafe { &*x };
    if s == 0 {
        xr.elem_names
    } else {
        unsafe { crate::r3_f1_bm_ffi::root::a3_ops::list_nth_ptr(xr.stream_names, s - 1) }
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_ext_stream_array(
    x: *const crate::r3_aex_ffi::agg_abi::CSiftAggExt,
    s: c_int,
) -> *mut core::ffi::c_void {
    let xr = unsafe { &*x };
    if s == 0 {
        if xr.elem_array.is_null() {
            core::ptr::null_mut()
        } else {
            unsafe { crate::r3_f1_bm_ffi::root::a3_ops::list_nth_ptr(xr.elem_array, 0) }
        }
    } else {
        unsafe { crate::r3_f1_bm_ffi::root::a3_ops::list_nth_ptr(xr.stream_arrays, s - 1) }
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_xdim_key_is_col(
    xd: *const crate::r3_aex_ffi::agg_abi::CSiftAggXDim,
    k: c_int,
) -> bool {
    unsafe { (*xd).kx[k as usize] == 0 }
}

#[inline]
pub(crate) fn sift_agg_key_bin_ptr(
    spec: &crate::r3_aex_ffi::agg_abi::CSiftAggSpec,
    key: c_int,
) -> *const crate::r3_aex_ffi::agg_abi::CSiftAggBin {
    for b in 0..spec.nbins as usize {
        if spec.bin[b].key == key {
            return core::ptr::addr_of!(spec.bin[b]);
        }
    }
    core::ptr::null()
}

#[inline]
pub(crate) unsafe fn sift_agg_unnest_cardinality_input(
    e: *const crate::r3_aex_ffi::agg_abi::CSiftAggXElem,
    c: *const crate::r3_f1_ws_ffi::abi_src::SiftAggInColC,
) -> bool {
    use sift_abi::pg::INT4OID;
    let er = unsafe { &*e };
    let cr = unsafe { &*c };
    er.r#fn == SAGG_E_UNNEST
        && er.group_leaf >= 0
        && cr.typid == INT4OID
        && i32::from(cr.attno) == SIFT_AGG_JHELD_VATT + er.group_leaf
}
