use crate::pg::{NodeOpt, planner_oids};

use sift_pg_agg_abi::pwt_pg_leaves;
use sift_pg_agg_exec::abi::pg_sys;

use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::crt::host_cb as native_ast;
#[cfg(feature = "host-pg")]
pub mod callbacks;
#[cfg(feature = "host-pg")]
pub mod col_scan;
#[cfg(feature = "host-pg")]
pub mod datum;
#[cfg(feature = "host-pg")]
pub mod direct;
#[cfg(feature = "host-pg")]
pub mod driver;
#[cfg(feature = "host-pg")]
pub mod explain;
#[cfg(feature = "host-pg")]
pub mod misc;
#[cfg(feature = "host-pg")]
pub mod pipe;
#[cfg(feature = "host-pg")]
pub mod scan;
pub(crate) mod snapshot;
use self::ca::Request;
pub use crate::abi::consts::{RECORDOID, SAGG_SRC_ATTR, SIFT_STAR_MAX_DIMS, SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVD_PG_EXPR};

pub use crate::plan::consts::{
    DEFAULT_COLLATION_OID, FIRST_NORMAL_OBJECT_ID, PG_CATALOG_NAMESPACE,
    SIFT_AGG_SCALE_DATUM_ATTNO as SIFT_AGG_SCALE_DATUM,
};

use core::ptr;
pub use sift_abi::agg::DERIVE_EXTRACT as SVD_EXTRACT;
pub use sift_abi::agg::{
    SAGG_AVG, SAGG_C_TEXT, SAGG_COUNT_ROWS, SAGG_SUM, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128,
    SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
pub use sift_abi::ffi::CSiftInterval16;
pub use sift_abi::hash::SIFT_FIB64;
pub use sift_abi::pg::{BITOID, MONEY_OID as CASHOID, RECORDARRAYOID, VARBITOID};
pub use sift_abi::pg::{
    BOOLOID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};

use sift_host::SiftError;

pub use sift_pg_agg_exec::consts::{SIFT_AGG_MAX_KEYS, SSO_SCAN};
use std::ffi::CString;
pub mod ca;
#[inline]
pub fn slot_descriptor(slot: &sift_abi::HostSlot) -> Result<PgRef<'_, sift_abi::PgTupleDesc>, SiftError> {
    unsafe {
        sift_pg_base::pg::planner::live((*slot.as_ptr().cast::<sift_pg_sys::pg::TupleTableSlot>()).tts_tupleDescriptor)
    }
}
#[inline]
pub fn rs_void<F: FnOnce() -> Result<(), SiftError>>(f: F) {
    unsafe { pg_global::result(f) };
}
#[inline]
pub fn rs_out<T: Copy + Default, F: FnOnce() -> Result<T, SiftError>>(f: F) -> T {
    let mut out = T::default();
    unsafe {
        pg_global::result(|| {
            out = f()?;
            Ok(())
        });
    }
    out
}
pub use sift_pg_base::pg::pstrdup_in_checked as pg_strdup_cx;

pub fn pg_alloc_cx(
    cx: sift_pg_base::pg::McxtRef<'_>,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<sift_pg_base::pg::PgBox<'_, [core::mem::MaybeUninit<u8>]>, SiftError> {
    let data = sift_pg_base::pg::palloc_aligned_in_checked(cx.as_ptr(), bytes, align, zero)?;
    unsafe { sift_pg_base::pg::PgBox::from_raw(ptr::slice_from_raw_parts_mut(data.cast(), bytes)) }
        .ok_or_else(|| SiftError::invariant("missing allocated buffer"))
}
pub use direct::alloc_context as pg_mcxt_create;
#[inline]
pub fn base_type(typid: u32) -> Result<u32, SiftError> {
    if typid >= FIRST_NORMAL_OBJECT_ID { Ok(native_ast::base_type(u32::from(typid))? as u32) } else { Ok(typid) }
}
pub use crate::hooks::sift_r3_sp_agg_class as agg_class;
#[inline]
pub(crate) fn pg_gucs() -> Result<ca::Budgets, SiftError> {
    let mut a = ca::Budgets::default();
    a.execute()?;
    Ok(a)
}
pub fn pg_list_len(list: Option<PgRef<'_, sift_pg_sys::Node>>) -> Result<usize, SiftError> {
    Ok(crate::pg::list_len(list) as usize)
}
pub fn pg_list_nth_int(list: PgIntList<'_>, idx: usize) -> Result<i32, SiftError> {
    Ok(list.get(idx).unwrap_or_default())
}
#[inline]
pub fn pg_list_nth_oid(list: PgOidList<'_>, idx: usize) -> Result<u32, SiftError> {
    Ok(crate::plan::host::client::list_oid(planner_oids(&(list.as_ptr() as *mut sift_abi::PgNode)), idx as i64) as u32)
}
use sift_pg_sys::pg::{Plan, PlanState};

pub fn arm_state(state: PgRef<'_, PlanState>) -> Result<(Option<PgRef<'_, PlanState>>, PgRef<'_, Plan>), SiftError> {
    let s = snapshot::plan_state(state.as_ptr().cast(), false)?;
    unsafe { Ok((PgRef::from_raw(s.outer.cast()), sift_pg_base::pg::planner::live(s.plan)?)) }
}
pub fn arm_scan(state: PgRef<'_, PlanState>) -> Result<(bool, Option<PgRef<'_, PlanState>>), SiftError> {
    let s = snapshot::scan_state(state.as_ptr().cast(), ptr::null_mut())?;
    let subquery = s.kind == 3;
    let child = if subquery { unsafe { PgRef::from_raw(s.child_or_index.cast()) } } else { None };
    Ok((subquery, child))
}
pub fn arm_tree(plan: PgRef<'_, Plan>) -> Result<(bool, bool), SiftError> {
    let s = snapshot::plan_tree(plan.as_ptr().cast(), ptr::null_mut())?;
    Ok((s.sort_or_gather, !s.quals.is_null()))
}
pub fn arm_details(plan: PgRef<'_, Plan>) -> Result<(u32, u32, bool), SiftError> {
    let s = snapshot::plan_details(plan.as_ptr().cast())?;
    Ok((s.kind, s.subtype, s.aggregate))
}
pub fn scan_plan_qual(state: &sift_abi::handles::SiftAggState) -> Result<bool, SiftError> {
    Ok(!snapshot::scan_node(state.as_ptr().cast())?.arg6.is_null())
}
pub fn text_bytes_equal(collid: u32) -> Result<bool, SiftError> {
    Ok(native_ast::byte_equal(u32::from(collid))? != 0)
}
pub fn pg_list_nth(
    list: PgListRef<'_, sift_pg_sys::Node>,
    idx: usize,
) -> Result<Option<PgRef<'_, sift_pg_sys::Node>>, SiftError> {
    Ok(list.get(idx))
}
pub fn cstring_lossy(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', " ")).unwrap_or_else(|_| CString::default()))
}
pub fn reset_expr(ctx: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { pwt_pg_leaves::c_try(|| pg_sys::sift_plan_reset(ctx.as_ptr().cast())) }
}
