pub mod cube_abi;
pub mod cube_orch;
pub mod cube_sinks;
pub mod element_scan;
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
pub(crate) mod pred;
pub(crate) mod sink;
pub(crate) mod stored;
pub mod unnest_driver;
pub mod unnest_orch;
pub(crate) use crate::abi::ws::{JSON_LEAF_ATTR_BASE, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64};
pub use crate::consts::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};
pub use crate::consts::{SF1V_SOME, SIFT_CAL_DAY, SIFT_CAL_MONTH};
pub(crate) use crate::table::col_am::preds_core::{SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL};
use core::ffi::c_int;
pub use sift_f1_col::engine_logic::{SIFT_AGG_CELL_DAY, SIFT_AGG_CELL_MONTH, SIFT_AGG_CELL_YEAR};
pub use sift_f1_col::engine_rules::{
    F1_AGG_JF8_VATT, F1_AGG_JTYPE_VATT, F1_LIKE_PREFIX, F1P_AND, F1P_ANY, F1P_CAL, F1P_NOTNULL, F1P_NULL, F1P_OR,
    SF1O_EQ, SF1O_GE, SF1O_GT, SF1O_LE, SF1O_LT, SF1O_NE, SF1P_CMP, SF1V_ALL, SF1V_NONE, sift_agg_jvatt_base,
    sift_agg_member_vatt, sift_agg_vatt_is_held, sift_agg_vatt_is_int_cast, sift_agg_vatt_is_json,
    sift_agg_vatt_is_member, sift_agg_vatt_is_presence, sift_agg_vatt_is_type, sift_agg_vatt_leaf,
    sift_rs_eng_cmp_holds, sift_rs_eng_grain_in, sift_rs_eng_int_bound_narrow, sift_rs_eng_strat_range,
    sift_rs_eng_walk_budget_calc, sift_rs_eng_walk_rows_est,
};
pub(crate) use sift_pg_base::abi::consts::{SAGG_E_ELEMS_TEXT, SAGG_E_RECORDSET, SVD_PG_EXPR};
pub(crate) use sift_pg_base::abi::consts::{SAGG_SRC_ATTR, SIFT_AGG_SCALE_DATUM};
mod planner;
pub use planner::*;
pub(crate) use sift_abi::agg::{
    SAGG_AVG, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT,
    SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SAGG_SUM, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_NUM64,
    SVEC_STRVIEW,
};
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LT, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SUFFIX,
};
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
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_engine: sift_pg_base::FnTable<8> = sift_pg_base::FnTable([
    pg::cube::sift_f1_cube_begin as *const (),
    pg::cube::sift_f1_cube_set_group as *const (),
    pg::cube::sift_f1_dict_count_begin as *const (),
    pg::cube::sift_f1_ktab_begin as *const (),
    pg::cube::sift_f1_range_count_begin as *const (),
    pg::src_docs::sift_f1_src_fetch_row as *const (),
    pg::src_jsonb::sift_f1_src_bind_tests as *const (),
    pg::src_jsonb::sift_f1_src_tid_pages as *const (),
]);
