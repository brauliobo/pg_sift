use crate::pg::NodeOpt;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys as pg;
use sift_pg_sys::pg as sys;
pub(crate) fn parent_members(p: PgRef<'_, sys::EquivalenceClass>) -> Result<u64, SiftError> {
    let mut result = 0;
    crate::plan::host::invoke::host_call!(sift_ap_parent_members(p.as_ptr().cast(), &mut result))?;
    Ok(result)
}
unsafe extern "C" {
    fn sift_ap_parent_members(p: *const c_void, out: &mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    #[link_name = "sift_ap_rel_flags"]
    pub(crate) safe fn rel_flags(p: PgRef<'_, sys::RelOptInfo>) -> u64;
    #[link_name = "sift_ap_row_kind"]
    pub(crate) safe fn row_kind(p: PgRef<'_, sys::RowCompareExpr>) -> u64;
    #[link_name = "sift_ap_disabled"]
    pub(crate) safe fn disabled(p: PgRef<'_, sys::Path>) -> u64;
    #[link_name = "sift_ap_descending"]
    pub(crate) safe fn descending(p: PgRef<'_, sys::PathKey>) -> u64;
    #[link_name = "sift_ap_scan_flags"]
    pub(crate) safe fn scan_flags(p: PgRef<'_, sys::CustomScan>) -> u64;
    #[link_name = "sift_ap_part_count"]
    pub(crate) safe fn part_count(p: PgRef<'_, sys::RelOptInfo>) -> u64;
}
pub(crate) use sift_plan_ir::host_inspect_records::{
    ApIndexRelation, ApInterval, ApPartKey, ApRelation, ApStoreFeatures, Attribute,
};
unsafe extern "C" {
    #[link_name = "sift_ap_part_key"]
    pub(crate) safe fn part_key(p: PgRef<'_, sys::RelOptInfo>, idx: i64) -> ApPartKey;
    #[link_name = "sift_ap_index_metadata"]
    pub(crate) safe fn index_relation(rel: PgRef<'_, sys::RelationData>) -> ApIndexRelation;
    #[link_name = "sift_ap_relation_info"]
    pub(crate) safe fn relation_info(p: PgRef<'_, sys::RelationData>) -> ApRelation;
    #[link_name = "sift_ap_features"]
    pub(crate) safe fn features(p: Option<&sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>) -> ApStoreFeatures;
    #[link_name = "sift_ap_interval"]
    pub(crate) safe fn interval(p: PgRef<'_, sys::Const>) -> ApInterval;
    #[link_name = "sift_ap_tid"]
    pub(crate) safe fn tid(p: PgRef<'_, sys::Const>) -> u64;
    #[link_name = "sift_ap_group_path"]
    pub(crate) safe fn group_path(p: PgRef<'_, sys::CustomPath>) -> u64;
    #[link_name = "sift_ap_agg_path"]
    pub(crate) safe fn agg_path(p: PgRef<'_, sys::CustomPath>) -> u64;
    #[link_name = "sift_ap_method_flags"]
    pub(crate) safe fn method_flags(p: PgRef<'_, sys::CustomScan>) -> u64;
    #[link_name = "sift_ap_scan_order"]
    pub(crate) safe fn scan_order(p: PgRef<'_, sys::CustomScan>) -> u64;
}
pub(crate) fn tuple_attr(desc: PgRef<'_, sys::TupleDescData>, idx: i64) -> Attribute {
    unsafe {
        let n = pg::pg_tupdesc_natts(desc.as_ptr().cast()) as u64;
        if idx as u64 >= n {
            return Attribute { ty: 0, typmod: 0, collation: 0, flags: n << 32 };
        }
        let attr = pg::pg_tupdesc_full_attr(desc.as_ptr().cast(), idx as usize);
        Attribute {
            ty: pg::pg_att_type(attr) as u64,
            typmod: pg::pg_att_typmod(attr) as u64,
            collation: pg::pg_att_collation(attr) as u64,
            flags: (n << 32) | ((pg::pg_att_byval(attr) as u64) << 16) | pg::pg_att_len(attr) as u16 as u64,
        }
    }
}
pub(crate) fn relation_attr(p: PgRef<'_, sys::RelationData>, idx: i64) -> Attribute {
    let desc = relation_desc(p).as_ptr();
    unsafe {
        let attr = pg::pg_tupdesc_full_attr(desc.cast(), (idx - 1) as usize);
        let generated = attr.byte_add(pg::pg_layout().att_generated).cast::<u8>().read() == b's';
        Attribute {
            ty: pg::pg_att_type(attr) as u64,
            typmod: pg::pg_att_typmod(attr) as u64,
            collation: pg::pg_att_collation(attr) as u64,
            flags: u64::from(pg::pg_att_isdropped(attr))
                | (u64::from(pg::pg_att_notnull(attr)) << 1)
                | (u64::from(generated) << 2),
        }
    }
}
unsafe extern "C" {
    fn sift_ap_struct_size(id: u64) -> u64;
}
pub(crate) fn upper_target(p: PgRef<'_, sys::PlannerInfo>, i: u64) -> u64 {
    crate::plan::host::invoke::raw!(u64_p((*p.as_ptr()).upper_targets[i as usize]))
}
pub(crate) fn append_rel(p: NodeOpt<'_>, i: u64) -> Option<PgRef<'_, sys::AppendRelInfo>> {
    let root = crate::plan::fields::typed::<sys::PlannerInfo>(p)?;
    crate::plan::host::invoke::raw!(PgRef::from_raw(*(*root.as_ptr()).append_rel_array.add(i as usize)))
}
pub(crate) fn string_value(p: Option<PgRef<'_, sys::String>>) -> Option<PgRef<'_, core::ffi::c_char>> {
    crate::plan::host::invoke::opt_ref!(p?.sval()?.as_ptr())
}
pub(crate) fn integer_value(p: Option<PgRef<'_, sys::Integer>>) -> u64 {
    p.map_or(0, |n| n.ival() as u64)
}
pub(crate) fn boolean_value(p: Option<PgRef<'_, sys::Boolean>>) -> u64 {
    p.map_or(0, |n| u64::from(n.boolval()))
}
pub(crate) fn relation_desc(p: PgRef<'_, sys::RelationData>) -> Option<PgRef<'_, sift_abi::PgTupleDesc>> {
    crate::plan::host::invoke::opt_ref!(pg::pg_relation_desc(p.as_ptr().cast()))
}
pub fn struct_size(id: u64) -> u64 {
    crate::plan::host::invoke::raw!(sift_ap_struct_size(id))
}
