use crate::pg::NodeOpt;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys as pg;
pub(crate) fn path_outer(p: *const PgNode) -> *mut PgNode {
    unsafe {
        let param = pg::pg_path_param(p.cast());
        if param.is_null() { ptr::null_mut() } else { pg::pg_param_outer(param).cast() }
    }
}
pub(crate) fn simple_rel(p: *const PgNode, i: i64) -> *mut PgNode {
    if p.is_null() || i <= 0 {
        return ptr::null_mut();
    }
    unsafe {
        let rels = pg::pg_planner_rels(p.cast());
        if rels.is_null() || i >= i64::from(pg::pg_planner_rel_count(p.cast())) {
            ptr::null_mut()
        } else {
            (rels.add(i as usize).read().cast::<c_void>()).cast()
        }
    }
}
pub(crate) fn parent_members(p: *const PgNode) -> Result<u64, SiftError> {
    let mut result = 0;
    unsafe { host_result!(sift_ap_parent_members(p.cast(), &raw mut result)) }?;
    Ok(result)
}
unsafe extern "C" {
    fn sift_ap_parent_members(p: *const c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
}
unsafe extern "C" {
    fn sift_ap_rel_flags(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_row_kind(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_disabled(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_descending(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_scan_flags(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_part_count(p: *const c_void) -> u64;
}
pub(crate) use sift_plan_ir::host_inspect_records::{
    ApIndexRelation, ApInterval, ApPartKey, ApRelation, ApStoreFeatures, Attribute,
};
unsafe extern "C" {
    fn sift_ap_part_key(p: *const c_void, idx: i64) -> ApPartKey;
}
unsafe extern "C" {
    fn sift_ap_index_metadata(rel: *const c_void) -> ApIndexRelation;
    fn sift_ap_relation_info(p: *const c_void) -> ApRelation;
}
unsafe extern "C" {
    fn sift_ap_features(p: *const c_void) -> ApStoreFeatures;
}
unsafe extern "C" {
    fn sift_ap_interval(p: *const c_void) -> ApInterval;
}
unsafe extern "C" {
    fn sift_ap_source(p: *const c_void, idx: i64) -> u64;
}
unsafe extern "C" {
    fn sift_ap_tid(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_group_path(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_agg_path(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_method_flags(p: *const c_void) -> u64;
}
unsafe extern "C" {
    fn sift_ap_scan_order(p: *const c_void) -> u64;
}
pub(crate) fn tuple_attr(desc: *const PgNode, idx: i64) -> Attribute {
    unsafe {
        let n = pg::pg_tupdesc_natts(desc.cast()) as u64;
        if idx as u64 >= n {
            return Attribute { ty: 0, typmod: 0, collation: 0, flags: n << 32 };
        }
        let attr = pg::pg_tupdesc_full_attr(desc.cast(), idx as usize);
        Attribute {
            ty: pg::pg_att_type(attr) as u64,
            typmod: pg::pg_att_typmod(attr) as u64,
            collation: pg::pg_att_collation(attr) as u64,
            flags: (n << 32) | ((pg::pg_att_byval(attr) as u64) << 16) | pg::pg_att_len(attr) as u16 as u64,
        }
    }
}
pub(crate) fn relation_attr(p: *const PgNode, idx: i64) -> Attribute {
    let desc = relation_desc(p);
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
pub(crate) fn upper_target(p: *const PgNode, i: u64) -> u64 {
    unsafe { u64_p(p.byte_add(pg::pg_layout().planner_upper).cast::<*mut PgNode>().add(i as usize).read()) }
}
pub(crate) fn append_rel(p: NodeOpt<'_>, i: u64) -> *mut PgNode {
    unsafe {
        p.as_ptr()
            .cast_const()
            .byte_add(pg::pg_layout().planner_append)
            .cast::<*mut *mut PgNode>()
            .read()
            .add(i as usize)
            .read()
    }
}
pub(crate) fn partition_rel(p: NodeOpt<'_>, i: u64) -> *mut PgNode {
    unsafe { (pg::pg_relopt_parts(p.as_ptr().cast()).add(i as usize).read().cast::<c_void>()).cast() }
}
pub(crate) fn string_value(p: *const PgNode) -> *mut PgNode {
    unsafe { pg::pg_str_value(p.cast()).cast() }
}
pub(crate) fn integer_value(p: *const PgNode) -> u64 {
    unsafe { pg::pg_int_value(p.cast()) as u64 }
}
pub(crate) fn boolean_value(p: *const PgNode) -> u64 {
    unsafe { u64::from(pg::pg_bool_value(p.cast())) }
}
pub(crate) fn rel_flags(p: *const PgNode) -> u64 {
    unsafe { sift_ap_rel_flags(p.cast()) }
}
pub(crate) fn row_kind(p: *const PgNode) -> u64 {
    unsafe { sift_ap_row_kind(p.cast()) }
}
pub(crate) fn disabled(p: *const PgNode) -> u64 {
    unsafe { sift_ap_disabled(p.cast()) }
}
pub(crate) fn descending(p: *const PgNode) -> u64 {
    unsafe { sift_ap_descending(p.cast()) }
}
pub(crate) fn scan_flags(p: *const PgNode) -> u64 {
    unsafe { sift_ap_scan_flags(p.cast()) }
}
pub(crate) fn part_count(p: *const PgNode) -> *mut PgNode {
    unsafe { crate::pg::node_ptr(sift_ap_part_count(p.cast())) }
}
pub(crate) fn part_key(p: NodeOpt<'_>, idx: i64) -> ApPartKey {
    unsafe { sift_ap_part_key(p.as_ptr().cast(), idx) }
}
pub(crate) fn index_relation(rel: *const PgNode) -> ApIndexRelation {
    unsafe { sift_ap_index_metadata(rel.cast()) }
}
pub(crate) fn relation_info(p: *const PgNode) -> ApRelation {
    unsafe { sift_ap_relation_info(p.cast()) }
}
pub(crate) fn features(p: *const PgNode) -> ApStoreFeatures {
    unsafe { sift_ap_features(p.cast()) }
}
pub(crate) fn interval(p: *const PgNode) -> ApInterval {
    unsafe { sift_ap_interval(p.cast()) }
}
pub(crate) fn source(p: *const PgNode, idx: i64) -> *mut PgNode {
    unsafe { crate::pg::node_ptr(sift_ap_source(p.cast(), idx)) }
}
pub(crate) fn tid(p: *const PgNode) -> u64 {
    unsafe { sift_ap_tid(p.cast()) }
}
pub(crate) fn group_path(p: *const PgNode) -> u64 {
    unsafe { sift_ap_group_path(p.cast()) }
}
pub(crate) fn agg_path(p: NodeOpt<'_>) -> u64 {
    unsafe { sift_ap_agg_path(p.as_ptr().cast()) }
}
pub(crate) fn method_flags(p: *const PgNode) -> u64 {
    unsafe { sift_ap_method_flags(p.cast()) }
}
pub(crate) fn scan_order(p: NodeOpt<'_>) -> u64 {
    unsafe { sift_ap_scan_order(p.as_ptr().cast()) }
}
pub(crate) fn relation_desc(p: *const PgNode) -> *mut PgNode {
    unsafe { pg::pg_relation_desc(p.cast()).cast() }
}
pub fn struct_size(id: u64) -> u64 {
    unsafe { sift_ap_struct_size(id) }
}
