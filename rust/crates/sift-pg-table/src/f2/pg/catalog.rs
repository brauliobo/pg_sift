use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use crate::f2::ops_vtable::{FetchOrder, SiftTableFormatOps};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::handles::SiftCheck;
use sift_pg_base::pg::externs::sift_tbl_is_table;
use sift_pg_base::pg::externs::{RelationGetIndexList, find_inheritance_children, try_table_open};
use sift_pg_base::pg::server as pg_server;
use sift_pg_sys::pg::{
    AclMaskHow, AlterTableStmt, DefElem, LockRelationOid, RangeVar, get_index_am_oid, get_relname_relid,
    get_table_am_oid, object_ownercheck, pg_class_aclmask,
};

use sift_pg_sys::pg::{defGetBoolean, defGetInt32, has_subclass as pg_has_subclass};
unsafe extern "C" {
    fn sift_tbl_ops(rel: *mut sift_abi::HostRel) -> *mut SiftTableFormatOps;
    fn RangeVarGetRelidExtended(
        relation: *const RangeVar,
        lockmode: c_int,
        flags: u32,
        callback: Option<unsafe extern "C" fn(*const RangeVar, u32, u32, *mut u8)>,
        callback_arg: *mut u8,
    ) -> u32;
    fn RangeVarCallbackOwnsRelation(relation: *const RangeVar, relid: u32, oldrelid: u32, arg: *mut u8);
    fn makeRangeVarFromNameList(names: *mut sift_abi::PgList) -> *mut RangeVar;
    fn stringToQualifiedNameList(string: *const c_char, escontext: *mut sift_abi::PgNode) -> *mut sift_abi::PgList;
}

/// Tells if a table holds rows back until its transaction ends, and what tells the order it reads rows in best.
///
/// # Safety
/// The relation is open, and the call is one that may raise.
pub fn sift_tbl_read_rules(rel: &sift_abi::HostRel) -> (bool, Option<FetchOrder>) {
    // SAFETY: as the caller promises, and the operations of a format are statics.
    unsafe {
        if !sift_tbl_is_table(rel.as_ptr()) {
            return (false, None);
        }
        let ops = &*sift_tbl_ops(rel.as_ptr());
        (ops.stages_rows, ops.fetch_order)
    }
}

pg_try! {
    rel_namespace(in_oid: u32) -> u32 => sift_pg_sys::pg::get_rel_namespace(in_oid);
    rel_kind(in_oid: u32) -> u8 => sift_pg_sys::pg::get_rel_relkind(in_oid) as u8;
    rel_am(in_oid: u32) -> u32 => sift_pg_sys::pg::get_rel_relam(in_oid);
    try_index_relation(in_oid: u32) -> u32 => sift_pg_sys::pg::IndexGetRelation(in_oid, true);
    index_relation(in_oid: u32) -> u32 => sift_pg_sys::pg::IndexGetRelation(in_oid, false);
    attnum(in_str: *const core::ffi::c_char, in_oid: u32) -> i16 => sift_pg_sys::pg::get_attnum(in_oid, in_str);
    open_relation(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::relation_open(in_oid, in_mode);
    open_table(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::table_open(in_oid, in_mode);
    open_index(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::index_open(in_oid, in_mode);
    try_open_index(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::try_index_open(in_oid, in_mode);
    relname_oid(in_str: *const core::ffi::c_char, in_oid: u32) -> u32 => get_relname_relid(in_str, in_oid);
    table_am_oid(in_str: *const core::ffi::c_char) -> u32 => get_table_am_oid(in_str, true);
    index_am_oid(in_str: *const core::ffi::c_char) -> u32 => get_index_am_oid(in_str, true);
    owner_check(in_oid: u32, in_oid2: u32, in_oid2b: u32) -> bool => object_ownercheck(in_oid2, in_oid, if in_oid2b != 0 { in_oid2b } else { sift_pg_sys::pg::GetUserId() });
    index_list(in_relation: *mut sift_abi::HostRel) -> *mut sift_abi::PgList => RelationGetIndexList(in_relation);
    acl_mask(in_oid: u32, in_mask: u64) -> u64 => pg_class_aclmask(in_oid, sift_pg_sys::pg::GetUserId(), in_mask, AclMaskHow::ACLMASK_ANY);
    format_ops(in_relation: *mut sift_abi::HostRel) -> *mut SiftTableFormatOps => sift_tbl_ops(in_relation);
    lock_relation(in_oid: u32, in_mode: i32) => LockRelationOid(in_oid, in_mode);
    children(in_oid: u32, in_mode: i32) -> *mut sift_abi::PgList => find_inheritance_children(in_oid, in_mode);
    append(in_list: *mut sift_abi::PgList, in_arg: *mut c_void) -> *mut sift_abi::PgList => pg_server::lappend(in_list, in_arg);
    append_oid(in_list: *mut sift_abi::PgList, in_oid: u32) -> *mut sift_abi::PgList => pg_server::lappend_oid(in_list, in_oid);
    range_oid(rangevar: *mut RangeVar) -> u32 => RangeVarGetRelidExtended(rangevar, 0, 1, None, ptr::null_mut());
    owned_relation(rangevar: *mut RangeVar, in_mode: i32) -> u32 => RangeVarGetRelidExtended(rangevar, in_mode, 1, Some(RangeVarCallbackOwnsRelation), ptr::null_mut());
    make_range(in_list: *mut sift_abi::PgList) -> *mut RangeVar => makeRangeVarFromNameList(in_list);
    qualified_name(in_str: *const core::ffi::c_char, node: *mut sift_abi::PgNode) -> *mut sift_abi::PgList => stringToQualifiedNameList(in_str, node);
    try_open_table(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => try_table_open(in_oid, in_mode);
    def_bool(defelem: *mut DefElem) -> bool => defGetBoolean(defelem);
    def_int(defelem: *mut DefElem) -> i32 => defGetInt32(defelem);
    has_subclass(in_oid: u32) -> bool => pg_has_subclass(in_oid);
}
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_event_trigger(in_fc: *mut sift_abi::HostCallInfo, out_ok: *mut bool, out_tree: *mut *mut sift_abi::PgNode, out_event: *mut *mut core::ffi::c_char);
}
pg_call!(is_sift_table(in_oid: u32) -> bool => sift_table_pg_is_sift_table);
pg_call!(namespace_oid(in_str: *const core::ffi::c_char) -> u32 => sift_table_pg_namespace_oid);
pg_call!(relation_exists(in_oid: u32) -> bool => sift_table_pg_relation_exists);
pg_call!(col_am() -> u32 => sift_table_pg_col_am);
pg_call!(scope_am() -> u32 => sift_table_pg_scope_am);
pg_call!(require_relation(in_oid: u32) -> u32 => sift_table_pg_require_relation);
pg_call!(meta_status(in_relation: *mut sift_abi::HostRel) -> i32 => sift_table_pg_meta_status);
pg_call!(inheritors(in_oid: u32, in_mode: i32) -> *mut sift_abi::PgList => sift_table_pg_inheritors);
pg_call!(#[link_name = "sift_pg_command_counter_increment"] command_increment() => sift_table_pg_command_increment);
pg_call!(lock_index_heap(
    rangevar: *mut RangeVar,
    in_mode: i32,
    in_mode2: i32
) -> u32 => sift_table_pg_lock_index_heap);
pg_call!(#[link_name = "sift_pg_relation_close"] close_relation(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_relation);
pg_call!(#[link_name = "sift_pg_table_close"] close_table(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_table);
pg_call!(#[link_name = "sift_pg_index_close"] close_index(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_index);
pg_call!(has_extension() -> bool => sift_table_pg_has_extension);
pg_call!(drop_bases(
    in_relation: *mut sift_abi::HostRel,
    in_list: *mut sift_abi::PgList,
    in_bool: bool
) -> *mut sift_abi::PgList => sift_table_pg_drop_bases);
pg_call!(wants_restart(in_relation: *mut sift_abi::HostRel) -> bool => sift_table_pg_wants_restart);
pg_call!(refresh_index(in_relation: *mut sift_abi::HostRel, in_relation2: *mut sift_abi::HostRel) => sift_table_pg_refresh_index);
pg_call!(set_options(
    in_node: *mut sift_abi::PgNode,
    in_relation: *mut sift_abi::HostRel,
    in_list: *mut sift_abi::PgList,
    in_oid: u32
) -> bool => sift_table_pg_set_options);
pg_call!(partition_ddl(node: *mut sift_abi::PgNode) => sift_table_pg_partition_ddl);
pg_call!(maintenance_option(
    defelem: *mut DefElem
) -> MaintenanceOption {
    ok: bool,
    name: *mut core::ffi::c_char,
    value: *mut core::ffi::c_char
} => sift_table_pg_maintenance_option);
pg_call!(copy_alter(
    altertablestmt: *mut AlterTableStmt,
    in_list: *mut sift_abi::PgList
) -> *mut AlterTableStmt => sift_table_pg_copy_alter);
#[derive(Debug, Default)]
pub struct EventTrigger {
    pub ok: bool,
    pub tree: *mut c_void,
    pub event: *mut c_void,
}
#[inline]
pub fn event_trigger(in_fc: &sift_abi::HostCallInfo) -> Result<EventTrigger, SiftError> {
    let mut output: EventTrigger = Default::default();
    // SAFETY: `sift_table_pg_event_trigger` populates the out pointers.
    unsafe {
        sift_table_pg_event_trigger(
            core::ptr::from_ref(in_fc).cast_mut(),
            &mut output.ok,
            (&raw mut output.tree).cast(),
            (&raw mut output.event).cast(),
        )
    };
    Ok(output)
}
pg_call!(alter_lock(altertablestmt: *mut AlterTableStmt) -> i32 => sift_table_pg_alter_lock);
pg_try! {
    option_check(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel, in_str: *const core::ffi::c_char, in_str2: *const core::ffi::c_char, in_char: *mut core::ffi::c_char) -> bool => (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).option_check_set.is_some_and(|f| f(in_relation, in_str, in_str2, in_char.cast()));
    option_known(in_ops: *mut SiftTableFormatOps, in_str: *const core::ffi::c_char) -> bool => (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).option_known.is_some_and(|f| f(in_str));
    option_default(in_ops: *mut SiftTableFormatOps, in_str: *const core::ffi::c_char, in_char: *mut core::ffi::c_char) -> *mut core::ffi::c_char => (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).option_default.map_or(core::ptr::null_mut(), |f| f(in_str, in_char.cast()));
    paths_changed(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel) => if let Some(f) = (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).paths_changed { f(in_relation); };
    dropping(in_ops: *mut SiftTableFormatOps, in_oid: u32) => if let Some(f) = (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).dropping { f(in_oid); };
    check(in_ops: *mut SiftTableFormatOps, in_check: Option<&SiftCheck>, in_relation: *mut sift_abi::HostRel) => if let Some(f) = (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).check { f(in_check.map_or(core::ptr::null_mut(), |c| core::ptr::from_ref(c).cast_mut()), in_relation); };
    ddl_before(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel, node: *mut sift_abi::PgNode) => if let Some(f) = (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).ddl_before { f(in_relation, node.cast()); };
    ddl_after(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel, node: *mut sift_abi::PgNode) => if let Some(f) = (*in_ops.cast::<crate::f2::ops_vtable::SiftTableFormatOps>()).ddl_after { f(in_relation, node); };
    validate_compression(in_str: *const core::ffi::c_char) => sift_pg_col::am::tramps::sift_col_validate_compression(in_str);
    require_table(in_relation: *mut sift_abi::HostRel) => crate::am::router::sift_tbl_require(in_relation.as_ref());
    check_publication(in_relation: *mut sift_abi::HostRel) => { let _ = crate::am::wal::sift_tbl_check_publication(in_relation); };
}
#[inline]
pub fn option_flags(in_ops: &SiftTableFormatOps) -> Result<u32, SiftError> {
    // SAFETY: `in_ops` borrows a valid `SiftTableFormatOps` vtable.
    let ops = unsafe { &*core::ptr::from_ref(in_ops).cast::<crate::f2::ops_vtable::SiftTableFormatOps>() };
    Ok(u32::from(ops.option_known.is_some()) | (u32::from(ops.option_check_set.is_some()) << 1))
}
pg_call!(acl_error(in_str: *const core::ffi::c_char, in_oid: u32, in_kind: i8, aclresult: i32) => sift_table_pg_acl_error);
pg_call!(invalidate_class(in_oid: u32) => sift_table_pg_invalidate_class);
pg_call!(table_am(in_oid: u32) -> u32 => sift_table_pg_table_am);
pg_call!(open_verifiable(in_oid: u32) -> *mut sift_abi::HostRel => sift_table_pg_open_verifiable);
pg_call!(request_base(in_relation: *mut sift_abi::HostRel) => sift_table_pg_request_base);
pg_call!(request_refresh(in_relation: *mut sift_abi::HostRel) => sift_table_pg_request_refresh);
pg_call!(alter_options(in_relation: *mut sift_abi::HostRel, in_relation2: *mut sift_abi::HostRel, in_amount: u64) => sift_table_pg_alter_options);
pg_call!(localize_base(in_relation: *mut sift_abi::HostRel) => sift_table_pg_localize_base);
pg_call!(sync_parent(in_relation: *mut sift_abi::HostRel) => sift_table_pg_sync_parent);
pg_call!(renamed_base(in_relation: *mut sift_abi::HostRel, in_oid: u32) => sift_table_pg_renamed_base);
pg_call!(sync_partitions(in_oid: u32) => sift_table_pg_sync_partitions);
pg_call!(check_lookup_type(in_str: *const core::ffi::c_char, in_oid: u32) => sift_table_pg_check_lookup_type);
pg_call!(require_acl(in_oid: u32, in_mask: u32) => sift_table_pg_require_acl);
pg_call!(require_writable(in_str: *const core::ffi::c_char) => sift_table_pg_require_writable);
