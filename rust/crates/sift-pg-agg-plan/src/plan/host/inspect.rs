use crate::guard::host_try;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_sys as pg;

pub(crate) fn path_outer(p: *const c_void) -> u64 {
    // SAFETY: parameterized paths own a live ParamPathInfo.
    unsafe {
        let param = pg::pg_path_param(p.cast());
        if param.is_null() {
            0
        } else {
            pg::pg_param_outer(param) as u64
        }
    }
}
pub(crate) fn upper_target(p: *const c_void, i: u64) -> u64 {
    // SAFETY: the stage indexes PlannerInfo.upper_targets.
    unsafe {
        p.byte_add(pg::pg_layout().planner_upper)
            .cast::<*mut c_void>()
            .add(i as usize)
            .read() as u64
    }
}
pub(crate) fn simple_rel(p: *const c_void, i: i64) -> u64 {
    // SAFETY: the relation array has simple_rel_array_size slots.
    unsafe {
        if i < 0 || i >= i64::from(pg::pg_planner_rel_count(p.cast())) {
            0
        } else {
            pg::pg_planner_rels(p.cast()).add(i as usize).read() as u64
        }
    }
}
pub(crate) fn append_rel(p: *const c_void, i: u64) -> u64 {
    // SAFETY: the live root contains an append relation array indexed by relation number.
    unsafe {
        p.byte_add(pg::pg_layout().planner_append)
            .cast::<*mut *mut c_void>()
            .read()
            .add(i as usize)
            .read() as u64
    }
}
pub(crate) fn partition_rel(p: *const c_void, i: u64) -> u64 {
    // SAFETY: the caller supplies an existing partition of the relation.
    unsafe { pg::pg_relopt_parts(p.cast()).add(i as usize).read() as u64 }
}
pub(crate) fn group_entry(p: *const c_void) -> u64 {
    // SAFETY: the tag check establishes the RangeTblEntry layout.
    unsafe {
        u64::from(
            !p.is_null()
                && pg::pg_node_tag(p.cast()) == pg::pg_layout().t_rangetblentry
                && pg::pg_rte_kind(p.cast()) == pg::pg_layout().sift_rte_group,
        )
    }
}
pub(crate) fn string_value(p: *const c_void) -> u64 {
    // SAFETY: the caller identified a String node.
    unsafe { pg::pg_str_value(p.cast()) as u64 }
}
pub(crate) fn integer_value(p: *const c_void) -> u64 {
    // SAFETY: the caller identified an Integer node.
    unsafe { pg::pg_int_value(p.cast()) as u64 }
}
pub(crate) fn boolean_value(p: *const c_void) -> u64 {
    // SAFETY: the caller identified a Boolean node.
    unsafe { u64::from(pg::pg_bool_value(p.cast())) }
}
pub(crate) fn parent_members(p: *const c_void) -> Result<u64, SiftError> {
    let mut result = 0;
    // SAFETY: PG 17 may allocate a filtered list inside the error boundary.
    host_try(|err| unsafe { sift_ap_parent_members(p, &raw mut result, err) })?;
    Ok(result)
}
unsafe extern "C" {
    fn sift_ap_parent_members(p: *const c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
}
unsafe extern "C" {
    fn sift_ap_rel_flags(p: *const c_void) -> u64;
}
pub(crate) fn rel_flags(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live RelOptInfo for this read.
    unsafe { sift_ap_rel_flags(p) }
}
unsafe extern "C" {
    fn sift_ap_row_kind(p: *const c_void) -> u64;
}
pub(crate) fn row_kind(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live RowCompareExpr for this read.
    unsafe { sift_ap_row_kind(p) }
}
unsafe extern "C" {
    fn sift_ap_float_value(p: *const c_void) -> u64;
}
pub(crate) fn float_value(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live Float for this read.
    unsafe { sift_ap_float_value(p) }
}
unsafe extern "C" {
    fn sift_ap_disabled(p: *const c_void) -> u64;
}
pub(crate) fn disabled(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live Path for this read.
    unsafe { sift_ap_disabled(p) }
}
unsafe extern "C" {
    fn sift_ap_descending(p: *const c_void) -> u64;
}
pub(crate) fn descending(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live PathKey for this read.
    unsafe { sift_ap_descending(p) }
}
unsafe extern "C" {
    fn sift_ap_scan_flags(p: *const c_void) -> u64;
}
pub(crate) fn scan_flags(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live CustomScan for this read.
    unsafe { sift_ap_scan_flags(p) }
}
unsafe extern "C" {
    fn sift_ap_part_count(p: *const c_void) -> u64;
}
pub(crate) fn part_count(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live RelOptInfo for this read.
    unsafe { sift_ap_part_count(p) }
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ApPartKey {
    pub(crate) exprs: u64,
    pub(crate) family: u64,
    pub(crate) collation: u64,
}
unsafe extern "C" {
    fn sift_ap_part_key(p: *const c_void, idx: i64) -> ApPartKey;
}
pub(crate) fn part_key(p: *const c_void, idx: i64) -> ApPartKey {
    // SAFETY: the planner supplies a live RelOptInfo for this read.
    unsafe { sift_ap_part_key(p, idx) }
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ApRelation {
    pub(crate) natts: u64,
    pub(crate) generated: u64,
    pub(crate) options: u64,
    pub(crate) size: u64,
    pub(crate) oid: u64,
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ApIndexRelation {
    pub(crate) oid: u32,
    pub(crate) am: u32,
    pub(crate) index_relid: u32,
    pub(crate) first_key: i16,
    pub(crate) has_index: bool,
    pub(crate) valid_lead: bool,
}
unsafe extern "C" {
    fn sift_ap_index_metadata(rel: *const c_void) -> ApIndexRelation;
    fn sift_ap_relation_info(p: *const c_void) -> ApRelation;
}
pub(crate) fn index_relation(rel: *const c_void) -> ApIndexRelation {
    // SAFETY: the relation stays open while the host reads its catalog fields.
    unsafe { sift_ap_index_metadata(rel) }
}

pub(crate) fn relation_info(p: *const c_void) -> ApRelation {
    // SAFETY: the planner supplies a live RelationData for this read.
    unsafe { sift_ap_relation_info(p) }
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ApStoreFeatures {
    pub(crate) zone: u64,
    pub(crate) order: u64,
    pub(crate) json: u64,
    pub(crate) scope: u64,
}
unsafe extern "C" {
    fn sift_ap_features(p: *const c_void) -> ApStoreFeatures;
}
pub(crate) fn features(p: *const c_void) -> ApStoreFeatures {
    // SAFETY: the planner supplies a live SiftStoreOps for this read.
    unsafe { sift_ap_features(p) }
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ApInterval {
    pub(crate) infinite: u64,
    pub(crate) month: u64,
    pub(crate) day: u64,
    pub(crate) time: u64,
}
unsafe extern "C" {
    fn sift_ap_interval(p: *const c_void) -> ApInterval;
}
pub(crate) fn interval(p: *const c_void) -> ApInterval {
    // SAFETY: the planner supplies a live Const for this read.
    unsafe { sift_ap_interval(p) }
}
unsafe extern "C" {
    fn sift_ap_source(p: *const c_void, idx: i64) -> u64;
}
pub(crate) fn source(p: *const c_void, idx: i64) -> u64 {
    // SAFETY: the planner supplies a live SiftAggRelSource for this read.
    unsafe { sift_ap_source(p, idx) }
}
unsafe extern "C" {
    fn sift_ap_tid(p: *const c_void) -> u64;
}
pub(crate) fn tid(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live Const for this read.
    unsafe { sift_ap_tid(p) }
}
unsafe extern "C" {
    fn sift_ap_group_path(p: *const c_void) -> u64;
}
pub(crate) fn group_path(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live CustomPath for this read.
    unsafe { sift_ap_group_path(p) }
}
unsafe extern "C" {
    fn sift_ap_agg_path(p: *const c_void) -> u64;
}
pub(crate) fn agg_path(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live CustomPath for this read.
    unsafe { sift_ap_agg_path(p) }
}
unsafe extern "C" {
    fn sift_ap_method_flags(p: *const c_void) -> u64;
}
pub(crate) fn method_flags(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live CustomScan for this read.
    unsafe { sift_ap_method_flags(p) }
}
unsafe extern "C" {
    fn sift_ap_scan_order(p: *const c_void) -> u64;
}
pub(crate) fn scan_order(p: *const c_void) -> u64 {
    // SAFETY: the planner supplies a live CustomScan for this read.
    unsafe { sift_ap_scan_order(p) }
}

pub(crate) fn relation_desc(p: *const c_void) -> *mut c_void {
    // SAFETY: a live Relation contains a tuple descriptor.
    unsafe { pg::pg_relation_desc(p.cast()).cast() }
}
pub(crate) struct Attribute {
    pub(crate) ty: u64,
    pub(crate) typmod: u64,
    pub(crate) collation: u64,
    pub(crate) flags: u64,
}
pub(crate) fn tuple_attr(desc: *const c_void, idx: i64) -> Attribute {
    // SAFETY: a descriptor holds natts full attributes after the compact array.
    unsafe {
        let n = pg::pg_tupdesc_natts(desc.cast()) as u64;
        if idx as u64 >= n {
            return Attribute {
                ty: 0,
                typmod: 0,
                collation: 0,
                flags: n << 32,
            };
        }
        let attr = pg::pg_tupdesc_full_attr(desc.cast(), idx as usize);
        Attribute {
            ty: pg::pg_att_type(attr) as u64,
            typmod: pg::pg_att_typmod(attr) as u64,
            collation: pg::pg_att_collation(attr) as u64,
            flags: (n << 32)
                | ((pg::pg_att_byval(attr) as u64) << 16)
                | pg::pg_att_len(attr) as u16 as u64,
        }
    }
}
pub(crate) fn relation_attr(p: *const c_void, idx: i64) -> Attribute {
    let desc = relation_desc(p);
    // SAFETY: the relation has a live descriptor and the attribute number is one-based.
    unsafe {
        let attr = pg::pg_tupdesc_full_attr(desc.cast(), (idx - 1) as usize);
        let generated = attr
            .byte_add(pg::pg_layout().att_generated)
            .cast::<u8>()
            .read()
            == b's';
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
pub fn struct_size(id: u64) -> u64 {
    // SAFETY: the host bounds checks the index into its static layout.
    unsafe { sift_ap_struct_size(id) }
}
