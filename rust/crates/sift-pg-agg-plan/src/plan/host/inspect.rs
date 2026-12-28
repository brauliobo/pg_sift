use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_sys as pg;
pub(crate) fn path_outer(p: *const sift_abi::PgNode) -> *mut sift_abi::PgNode {
    unsafe {
        let param = pg::pg_path_param(p.cast());
        if param.is_null() {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        } else {
            pg::pg_param_outer(param).cast::<c_void>().cast()
        }
    }
}
pub(crate) fn upper_target(p: *const sift_abi::PgNode, i: u64) -> u64 {
    unsafe {
        u64_p(
            p.byte_add(pg::pg_layout().planner_upper)
                .cast::<*mut sift_abi::PgNode>()
                .add(i as usize)
                .read(),
        )
    }
}
pub(crate) fn simple_rel(p: *const sift_abi::PgNode, i: i64) -> *mut sift_abi::PgNode {
    unsafe {
        if i < 0 || i >= i64::from(pg::pg_planner_rel_count(p.cast())) {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        } else {
            (pg::pg_planner_rels(p.cast())
                .add(i as usize)
                .read()
                .cast::<c_void>())
            .cast()
        }
    }
}
pub(crate) fn append_rel(p: *const sift_abi::PgNode, i: u64) -> *mut sift_abi::PgNode {
    unsafe {
        p.byte_add(pg::pg_layout().planner_append)
            .cast::<*mut *mut sift_abi::PgNode>()
            .read()
            .add(i as usize)
            .read()
    }
}
pub(crate) fn partition_rel(p: *const sift_abi::PgNode, i: u64) -> *mut sift_abi::PgNode {
    unsafe {
        (pg::pg_relopt_parts(p.cast())
            .add(i as usize)
            .read()
            .cast::<c_void>())
        .cast()
    }
}
pub(crate) fn group_entry(p: *const sift_abi::PgNode) -> u64 {
    unsafe {
        u64::from(
            !p.is_null()
                && pg::pg_node_tag(p.cast()) == pg::pg_layout().t_rangetblentry
                && pg::pg_rte_kind(p.cast()) == pg::pg_layout().sift_rte_group,
        )
    }
}
pub(crate) fn string_value(p: *const sift_abi::PgNode) -> *mut sift_abi::PgNode {
    unsafe { pg::pg_str_value(p.cast()).cast::<c_void>().cast() }
}
pub(crate) fn integer_value(p: *const sift_abi::PgNode) -> u64 {
    unsafe { pg::pg_int_value(p.cast()) as u64 }
}
pub(crate) fn boolean_value(p: *const sift_abi::PgNode) -> u64 {
    unsafe { u64::from(pg::pg_bool_value(p.cast())) }
}
pub(crate) fn parent_members(p: *const sift_abi::PgNode) -> Result<u64, SiftError> {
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
pub(crate) fn rel_flags(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_rel_flags(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_row_kind(p: *const c_void) -> u64;
}
pub(crate) fn row_kind(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_row_kind(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_float_value(p: *const c_void) -> u64;
}
pub(crate) fn float_value(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_float_value(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_disabled(p: *const c_void) -> u64;
}
pub(crate) fn disabled(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_disabled(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_descending(p: *const c_void) -> u64;
}
pub(crate) fn descending(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_descending(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_scan_flags(p: *const c_void) -> u64;
}
pub(crate) fn scan_flags(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_scan_flags(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_part_count(p: *const c_void) -> u64;
}
pub(crate) fn part_count(p: *const sift_abi::PgNode) -> *mut sift_abi::PgNode {
    unsafe { sift_ap_part_count(p.cast()) as usize as *mut sift_abi::PgNode }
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
pub(crate) fn part_key(p: *const sift_abi::PgNode, idx: i64) -> ApPartKey {
    unsafe { sift_ap_part_key(p.cast(), idx) }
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
pub(crate) fn index_relation(rel: *const sift_abi::PgNode) -> ApIndexRelation {
    unsafe { sift_ap_index_metadata(rel.cast()) }
}
pub(crate) fn relation_info(p: *const sift_abi::PgNode) -> ApRelation {
    unsafe { sift_ap_relation_info(p.cast()) }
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
pub(crate) fn features(p: *const sift_abi::PgNode) -> ApStoreFeatures {
    unsafe { sift_ap_features(p.cast()) }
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
pub(crate) fn interval(p: *const sift_abi::PgNode) -> ApInterval {
    unsafe { sift_ap_interval(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_source(p: *const c_void, idx: i64) -> u64;
}
pub(crate) fn source(p: *const sift_abi::PgNode, idx: i64) -> *mut sift_abi::PgNode {
    unsafe { sift_ap_source(p.cast(), idx) as usize as *mut sift_abi::PgNode }
}
unsafe extern "C" {
    fn sift_ap_tid(p: *const c_void) -> u64;
}
pub(crate) fn tid(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_tid(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_group_path(p: *const c_void) -> u64;
}
pub(crate) fn group_path(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_group_path(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_agg_path(p: *const c_void) -> u64;
}
pub(crate) fn agg_path(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_agg_path(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_method_flags(p: *const c_void) -> u64;
}
pub(crate) fn method_flags(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_method_flags(p.cast()) }
}
unsafe extern "C" {
    fn sift_ap_scan_order(p: *const c_void) -> u64;
}
pub(crate) fn scan_order(p: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_ap_scan_order(p.cast()) }
}
pub(crate) fn relation_desc(p: *const sift_abi::PgNode) -> *mut sift_abi::PgNode {
    unsafe { pg::pg_relation_desc(p.cast()).cast() }
}
pub(crate) struct Attribute {
    pub(crate) ty: u64,
    pub(crate) typmod: u64,
    pub(crate) collation: u64,
    pub(crate) flags: u64,
}
pub(crate) fn tuple_attr(desc: *const sift_abi::PgNode, idx: i64) -> Attribute {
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
pub(crate) fn relation_attr(p: *const sift_abi::PgNode, idx: i64) -> Attribute {
    let desc = relation_desc(p);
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
    unsafe { sift_ap_struct_size(id) }
}
