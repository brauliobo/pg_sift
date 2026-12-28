pub mod cube_abi;
pub mod cube_orch;
pub mod cube_sinks;
pub mod gorder;
pub mod gorder_exec;
pub mod misc_driver;
pub mod misc_orch;
#[cfg(feature = "testing")]
pub mod misc_test_sql;
pub mod pagg_sql;
pub mod pg;
pub mod preagg;
pub mod preagg_eval;
pub mod preagg_orch;
pub mod unnest;
pub mod unnest_driver;
pub mod unnest_exec;
pub mod unnest_orch;
use core::ffi::c_int;
pub const SF1V_NONE: c_int = 0;
pub use crate::consts::SF1V_SOME;
pub const SF1V_ALL: c_int = 2;
pub const SF1O_LT: c_int = 1;
pub const SF1O_LE: c_int = 2;
pub const SF1O_EQ: c_int = 3;
pub const SF1O_GE: c_int = 4;
pub const SF1O_GT: c_int = 5;
pub const SF1O_NE: c_int = 6;
pub use crate::consts::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};
pub use crate::consts::{SIFT_CAL_DAY, SIFT_CAL_MONTH};
pub use sift_f1_col::engine_logic::{SIFT_AGG_CELL_DAY, SIFT_AGG_CELL_MONTH, SIFT_AGG_CELL_YEAR};
const GORD_UNIT_FETCH: f64 = 16.0;
const GORD_VET_PAGE: f64 = 4.0;
const GORD_NEXT_FETCH: f64 = 0.25;
const GORD_PLAN_COVER: f64 = 0.9;
pub fn sift_rs_eng_cmp_holds(op: c_int, c: c_int) -> bool {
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
pub(crate) fn sift_rs_eng_grain_in(cells: c_int, grain: c_int) -> bool {
    match grain {
        SIFT_CAL_DAY => (cells & SIFT_AGG_CELL_DAY) != 0,
        SIFT_CAL_MONTH => (cells & SIFT_AGG_CELL_MONTH) != 0,
        _ => (cells & SIFT_AGG_CELL_YEAR) != 0,
    }
}
pub(crate) fn sift_rs_eng_int_bound_narrow(
    strat: c_int,
    v: i64,
    has_lo: &mut bool,
    lo: &mut i64,
    has_hi: &mut bool,
    hi: &mut i64,
) {
    let (hlo, rlo, hhi, rhi) = (&mut *has_lo, &mut *lo, &mut *has_hi, &mut *hi);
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
pub(crate) fn sift_rs_eng_strat_range(strat: c_int, v: i64, lo: &mut i64, hi: &mut i64) -> bool {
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
    *lo = rlo;
    *hi = rhi;
    true
}
#[derive(Debug)]
pub struct SiftRsEngWalkBudgetCalcArgs<'a0> {
    pub rows: f64,
    pub relpages: f64,
    pub vis: f64,
    pub corr: f64,
    pub cur_rows: u64,
    pub skip_rows: u64,
    pub uquals: bool,
    pub out_budget: &'a0 mut u64,
}
pub fn sift_rs_eng_walk_budget_calc(
    SiftRsEngWalkBudgetCalcArgs {
        rows,
        relpages,
        vis,
        corr,
        cur_rows,
        skip_rows,
        uquals,
        out_budget,
    }: SiftRsEngWalkBudgetCalcArgs<'_>,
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
    *out_budget = (fetches - winners) as u64;
    true
}
pub(crate) fn sift_rs_eng_walk_rows_est(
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
pub(crate) use crate::abi::ws::{
    JSON_LEAF_ATTR_BASE, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64,
};
pub(crate) use crate::table::col_am::preds_core::{SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL};
pub(crate) use sift_pg_base::abi::consts::{
    SAGG_E_ELEMS_TEXT, SAGG_E_RECORDSET, SIFT_AGG_JHELD_VATT, SIFT_AGG_JPRES_VATT, SVD_PG_EXPR,
};
pub(crate) use sift_pg_base::abi::consts::{SAGG_SRC_ATTR, SIFT_AGG_SCALE_DATUM};
pub(crate) use sift_pg_base::abi::consts::{
    SIFT_AGG_JB_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JTEXT_VATT,
    SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
};
mod planner;
pub use planner::*;
pub(crate) use sift_abi::agg::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT,
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_GROUPING, SAGG_MAX,
    SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_NUM64,
    SVEC_STRVIEW,
};
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX,
};
pub(crate) const F1_AGG_JTYPE_VATT: c_int = SIFT_AGG_JVIRT_VATT;
pub(crate) const F1_AGG_JF8_VATT: c_int = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
pub(crate) const F1_LIKE_PREFIX: u32 = 2;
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
pub(crate) fn sift_agg_col_is_flag(c: &sift_pg_agg_exec::expr_str::CSiftAggCol) -> bool {
    c.src == SAGG_SRC_ATTR
        && c.derive == 0
        && c.jleaf == 0
        && (SIFT_AGG_XFLAG_VATT..SIFT_AGG_XFLAG_VATT + 16).contains(&c.attno)
}
#[inline]
pub(crate) fn sift_agg_col_input_attno(c: &sift_pg_agg_exec::expr_str::CSiftAggCol) -> c_int {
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
) -> sift_pg_agg_exec::expr_str::CSiftAggCol {
    sift_pg_agg_exec::expr_str::CSiftAggCol {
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
    sr: &crate::execution_kernels::agg_abi::CSiftAggSpec,
) -> c_int {
    unsafe {
        let mut at = 2 * sr.naggs;
        for i in 0..sr.naggs as usize {
            at += (*sr.agg.add(i)).nxcols;
        }
        at
    }
}
#[inline]
pub(crate) unsafe fn sift_agg_spec_nvec(
    s: *const crate::execution_kernels::agg_abi::CSiftAggSpec,
) -> c_int {
    unsafe { sift_agg_spec_fvec(&*s) + (*s).nfcols }
}
#[inline]
pub(crate) unsafe fn sift_agg_vec_takes_nan(
    spec: *const crate::execution_kernels::agg_abi::CSiftAggSpec,
    v: c_int,
) -> bool {
    unsafe {
        use sift_abi::pg::NUMERICOID;
        let sr = &*spec;
        let f = v - sift_agg_spec_fvec(&*spec);
        if f >= 0 && f < sr.nfcols {
            let fc = &sr.fcol[f as usize];
            return fc.typid == NUMERICOID && fc.derive == 0;
        }
        if v >= 2 * sr.naggs {
            return true;
        }
        if v < sr.naggs {
            let a = &*sr.agg.add(v as usize);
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
        sift_pg_agg_exec::s1_gen_exports::sift_agg_vec_of_gen(spec.cast(), v)
    }
}
#[inline]
pub(crate) fn sift_agg_elem_fn_tests_only(fn_kind: u32) -> bool {
    fn_kind == ELEM_PATH || fn_kind == ELEM_INT_ARRAY
}
#[inline]
pub(crate) fn sift_agg_stream_joined(
    xr: &crate::execution_kernels::agg_abi::CSiftAggExt,
    s: c_int,
) -> bool {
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
pub(crate) fn sift_agg_ext_stream(
    x: &crate::execution_kernels::agg_abi::CSiftAggExt,
    s: c_int,
) -> *const crate::execution_kernels::agg_abi::CSiftAggXElem {
    let xr = x;
    if s == 0 {
        core::ptr::addr_of!(xr.elem)
    } else {
        core::ptr::addr_of!(xr.streams[(s - 1) as usize])
    }
}
#[inline]
pub(crate) unsafe fn sift_agg_ext_stream_names(
    x: &crate::execution_kernels::agg_abi::CSiftAggExt,
    s: c_int,
) -> *mut core::ffi::c_void {
    unsafe {
        let xr = x;
        if s == 0 {
            xr.elem_names
        } else {
            crate::root::pg_callbacks::list_nth_ptr(xr.stream_names.cast(), s - 1)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_agg_ext_stream_array(
    x: &crate::execution_kernels::agg_abi::CSiftAggExt,
    s: c_int,
) -> *mut core::ffi::c_void {
    unsafe {
        let xr = x;
        if s == 0 {
            if xr.elem_array.is_null() {
                core::ptr::null_mut()
            } else {
                crate::root::pg_callbacks::list_nth_ptr(xr.elem_array.cast(), 0)
            }
        } else {
            crate::root::pg_callbacks::list_nth_ptr(xr.stream_arrays.cast(), s - 1)
        }
    }
}
#[inline]
pub(crate) fn sift_agg_xdim_key_is_col(
    xd: &crate::execution_kernels::agg_abi::CSiftAggXDim,
    k: c_int,
) -> bool {
    xd.kx[k as usize] == 0
}
#[inline]
pub(crate) fn sift_agg_key_bin_ptr(
    spec: &crate::execution_kernels::agg_abi::CSiftAggSpec,
    key: c_int,
) -> *const crate::execution_kernels::agg_abi::CSiftAggBin {
    for b in 0..spec.nbins as usize {
        if spec.bin[b].key == key {
            return core::ptr::addr_of!(spec.bin[b]);
        }
    }
    core::ptr::null()
}
#[inline]
pub(crate) unsafe fn sift_agg_unnest_cardinality_input(
    e: *const crate::execution_kernels::agg_abi::CSiftAggXElem,
    c: &crate::abi::src::SiftAggInColC,
) -> bool {
    use sift_abi::pg::INT4OID;
    let (er, cr) = unsafe { (&*e, c) };
    er.r#fn == ELEM_UNNEST
        && er.group_leaf >= 0
        && cr.typid == INT4OID
        && i32::from(cr.attno) == SIFT_AGG_JHELD_VATT + er.group_leaf
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_engine: sift_pg_base::FnTable<17> = sift_pg_base::FnTable([
    pg::cube::sift_f1_cube_begin as *const ::core::ffi::c_void,
    pg::cube::sift_f1_cube_set_group as *const ::core::ffi::c_void,
    pg::cube::sift_f1_dict_count_begin as *const ::core::ffi::c_void,
    pg::cube::sift_f1_ktab_begin as *const ::core::ffi::c_void,
    pg::cube::sift_f1_range_count_begin as *const ::core::ffi::c_void,
    pg::src_docs::sift_f1_src_fetch_row as *const ::core::ffi::c_void,
    pg::src_docs::sift_f1_src_fill_docs as *const ::core::ffi::c_void,
    pg::src_docs::sift_f1_src_filter_types as *const ::core::ffi::c_void,
    pg::src_docs::sift_f1_src_put_f8_int as *const ::core::ffi::c_void,
    pg::src_docs::sift_f1_src_put_num_match as *const ::core::ffi::c_void,
    pg::src_docs::sift_f1_src_read_types as *const ::core::ffi::c_void,
    pg::src_jsonb::sift_f1_src_bind_tests as *const ::core::ffi::c_void,
    pg::src_jsonb::sift_f1_src_filter_key as *const ::core::ffi::c_void,
    pg::src_jsonb::sift_f1_src_read_presence as *const ::core::ffi::c_void,
    pg::src_jsonb::sift_f1_src_text_pass as *const ::core::ffi::c_void,
    pg::src_jsonb::sift_f1_src_tid_narrow as *const ::core::ffi::c_void,
    pg::src_jsonb::sift_f1_src_tid_pages as *const ::core::ffi::c_void,
]);
