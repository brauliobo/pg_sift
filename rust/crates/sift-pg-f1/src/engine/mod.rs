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
pub(crate) use crate::abi::ws::{
    JSON_LEAF_ATTR_BASE, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64,
};
pub use crate::consts::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};
pub use crate::consts::{SF1V_SOME, SIFT_CAL_DAY, SIFT_CAL_MONTH};
pub(crate) use crate::table::col_am::preds_core::{SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL};
use core::ffi::c_int;
pub use sift_f1_col::engine_logic::{SIFT_AGG_CELL_DAY, SIFT_AGG_CELL_MONTH, SIFT_AGG_CELL_YEAR};
pub use sift_f1_col::engine_rules::{
    F1_AGG_JF8_VATT, F1_AGG_JTYPE_VATT, F1_LIKE_PREFIX, F1P_AND, F1P_ANY, F1P_CAL, F1P_NOTNULL,
    F1P_NULL, F1P_OR, SF1O_EQ, SF1O_GE, SF1O_GT, SF1O_LE, SF1O_LT, SF1O_NE, SF1P_CMP, SF1V_ALL,
    SF1V_NONE, sift_agg_jvatt_base, sift_agg_member_vatt, sift_agg_vatt_is_held,
    sift_agg_vatt_is_int_cast, sift_agg_vatt_is_json, sift_agg_vatt_is_member,
    sift_agg_vatt_is_presence, sift_agg_vatt_is_type, sift_agg_vatt_leaf, sift_rs_eng_cmp_holds,
    sift_rs_eng_grain_in, sift_rs_eng_int_bound_narrow, sift_rs_eng_strat_range,
    sift_rs_eng_walk_budget_calc, sift_rs_eng_walk_rows_est,
};
pub(crate) use sift_pg_base::abi::consts::{
    SAGG_E_ELEMS_TEXT, SAGG_E_RECORDSET, SIFT_AGG_JHELD_VATT, SVD_PG_EXPR,
};
pub(crate) use sift_pg_base::abi::consts::{SAGG_SRC_ATTR, SIFT_AGG_SCALE_DATUM};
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
) -> *mut sift_abi::PgList {
    unsafe {
        let xr = x;
        if s == 0 {
            xr.elem_names.cast()
        } else {
            crate::root::pg_callbacks::list_at(xr.stream_names.cast(), s - 1).cast()
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_agg_ext_stream_array(
    x: &crate::execution_kernels::agg_abi::CSiftAggExt,
    s: c_int,
) -> *mut sift_abi::handles::Expr {
    unsafe {
        let xr = x;
        if s == 0 {
            if xr.elem_array.is_null() {
                core::ptr::null_mut()
            } else {
                crate::root::pg_callbacks::list_at(xr.elem_array.cast(), 0).cast()
            }
        } else {
            crate::root::pg_callbacks::list_at(xr.stream_arrays.cast(), s - 1).cast()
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
    pg::cube::sift_f1_cube_begin as *const (),
    pg::cube::sift_f1_cube_set_group as *const (),
    pg::cube::sift_f1_dict_count_begin as *const (),
    pg::cube::sift_f1_ktab_begin as *const (),
    pg::cube::sift_f1_range_count_begin as *const (),
    pg::src_docs::sift_f1_src_fetch_row as *const (),
    pg::src_docs::sift_f1_src_fill_docs as *const (),
    pg::src_docs::sift_f1_src_filter_types as *const (),
    pg::src_docs::sift_f1_src_put_f8_int as *const (),
    pg::src_docs::sift_f1_src_put_num_match as *const (),
    pg::src_docs::sift_f1_src_read_types as *const (),
    pg::src_jsonb::sift_f1_src_bind_tests as *const (),
    pg::src_jsonb::sift_f1_src_filter_key as *const (),
    pg::src_jsonb::sift_f1_src_read_presence as *const (),
    pg::src_jsonb::sift_f1_src_text_pass as *const (),
    pg::src_jsonb::sift_f1_src_tid_narrow as *const (),
    pg::src_jsonb::sift_f1_src_tid_pages as *const (),
]);
