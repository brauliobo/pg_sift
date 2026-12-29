use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use crate::f2::ops_vtable::SiftTableFormatOps;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::handles::{AlterTableStmt, DefElem, RangeVar, SiftCheck};
use sift_pg_base::pg::{externs as pg_externs, server as pg_server};

unsafe extern "C" {
    fn get_relname_relid(relname: *const c_char, relnamespace: u32) -> u32;
    fn get_table_am_oid(amname: *const c_char, missing_ok: bool) -> u32;
    fn get_index_am_oid(amname: *const c_char, missing_ok: bool) -> u32;
    fn object_ownercheck(classid: u32, objectid: u32, roleid: u32) -> bool;
    fn RelationGetIndexList(relation: *mut sift_abi::HostRel) -> *mut sift_abi::PgList;
    fn pg_class_aclmask(table_oid: u32, roleid: u32, mask: u32, how: c_int) -> u32;
    fn sift_tbl_ops(rel: *mut sift_abi::HostRel) -> *mut SiftTableFormatOps;
    fn LockRelationOid(relid: u32, lockmode: c_int);
    fn find_inheritance_children(parentrelid: u32, lockmode: c_int) -> *mut sift_abi::PgList;
    fn RangeVarGetRelidExtended(
        relation: *const RangeVar,
        lockmode: c_int,
        flags: u32,
        callback: Option<unsafe extern "C" fn(*const RangeVar, u32, u32, *mut u8)>,
        callback_arg: *mut u8,
    ) -> u32;
    fn RangeVarCallbackOwnsRelation(
        relation: *const RangeVar,
        relid: u32,
        oldrelid: u32,
        arg: *mut u8,
    );
    fn makeRangeVarFromNameList(names: *mut sift_abi::PgList) -> *mut RangeVar;
    fn stringToQualifiedNameList(
        string: *const c_char,
        escontext: *mut sift_abi::PgNode,
    ) -> *mut sift_abi::PgList;
    fn try_table_open(relid: u32, lockmode: c_int) -> *mut sift_abi::HostRel;
    fn defGetBoolean(def: *mut DefElem) -> bool;
    fn defGetInt32(def: *mut DefElem) -> i32;
}

pg_try! {
    rel_namespace(in_oid: u32) -> u32 => pg_externs::get_rel_namespace(in_oid);
    rel_kind(in_oid: u32) -> u8 => pg_externs::get_rel_relkind(in_oid) as u8;
    rel_am(in_oid: u32) -> u32 => pg_server::get_rel_relam(in_oid);
    try_index_relation(in_oid: u32) -> u32 => pg_externs::IndexGetRelation(in_oid, true);
    index_relation(in_oid: u32) -> u32 => pg_externs::IndexGetRelation(in_oid, false);
    attnum(in_str: *mut core::ffi::c_char, in_oid: u32) -> i16 => pg_externs::get_attnum(in_oid, in_str);
    open_relation(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::relation_open(in_oid, in_mode);
    open_table(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::table_open(in_oid, in_mode);
    open_index(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::index_open(in_oid, in_mode);
    try_open_index(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => pg_server::try_index_open(in_oid, in_mode);
    relname_oid(in_str: *mut core::ffi::c_char, in_oid: u32) -> u32 => get_relname_relid(in_str, in_oid);
    table_am_oid(in_str: *mut core::ffi::c_char) -> u32 => get_table_am_oid(in_str, true);
    index_am_oid(in_str: *mut core::ffi::c_char) -> u32 => get_index_am_oid(in_str, true);
    owner_check(in_oid: u32, in_oid2: u32, in_oid2b: u32) -> bool => object_ownercheck(in_oid2, in_oid, if in_oid2b != 0 { in_oid2b } else { pg_externs::GetUserId() });
    index_list(in_relation: *mut sift_abi::HostRel) -> *mut sift_abi::PgList => RelationGetIndexList(in_relation);
    acl_mask(in_oid: u32, in_mask: u64) -> u64 => pg_class_aclmask(in_oid, pg_externs::GetUserId(), in_mask as u32, 1) as u64;
    format_ops(in_relation: *mut sift_abi::HostRel) -> *mut SiftTableFormatOps => sift_tbl_ops(in_relation);
    lock_relation(in_oid: u32, in_mode: i32) => LockRelationOid(in_oid, in_mode);
    children(in_oid: u32, in_mode: i32) -> *mut sift_abi::PgList => find_inheritance_children(in_oid, in_mode);
    append(in_list: *mut sift_abi::PgList, in_arg: *mut c_void) -> *mut sift_abi::PgList => pg_server::lappend(in_list, in_arg);
    append_oid(in_list: *mut sift_abi::PgList, in_oid: u32) -> *mut sift_abi::PgList => pg_server::lappend_oid(in_list, in_oid);
    range_oid(rangevar: *mut RangeVar) -> u32 => RangeVarGetRelidExtended(rangevar, 0, 1, None, ptr::null_mut());
    owned_relation(rangevar: *mut RangeVar, in_mode: i32) -> u32 => RangeVarGetRelidExtended(rangevar, in_mode, 1, Some(RangeVarCallbackOwnsRelation), ptr::null_mut());
    make_range(in_list: *mut sift_abi::PgList) -> *mut RangeVar => makeRangeVarFromNameList(in_list);
    qualified_name(in_str: *mut core::ffi::c_char, node: *mut sift_abi::PgNode) -> *mut sift_abi::PgList => stringToQualifiedNameList(in_str, node);
    try_open_table(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => try_table_open(in_oid, in_mode);
    def_bool(defelem: *mut DefElem) -> bool => defGetBoolean(defelem);
    def_int(defelem: *mut DefElem) -> i32 => defGetInt32(defelem);
}
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_event_trigger(in_fc: *mut sift_abi::HostCallInfo, out_ok: *mut bool, out_tree: *mut *mut sift_abi::PgNode, out_event: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_option_flags(in_ops: *mut SiftTableFormatOps, out_value: *mut u32);
}
sift_pg_base::pg_status! {
    pub fn sift_table_pg_has_subclass(in_oid: u32, out_value: *mut bool);
    pub fn sift_table_pg_is_sift_table(in_oid: u32, out_value: *mut bool);
    pub fn sift_table_pg_namespace_oid(in_str: *mut core::ffi::c_char, out_value: *mut u32);
    pub fn sift_table_pg_relation_exists(in_oid: u32, out_value: *mut bool);
    pub fn sift_table_pg_col_am(out_value: *mut u32);
    pub fn sift_table_pg_scope_am(out_value: *mut u32);
    pub fn sift_table_pg_require_relation(in_oid: u32, out_value: *mut u32);
    pub fn sift_table_pg_meta_status(in_relation: *mut sift_abi::HostRel, out_value: *mut i32);
    pub fn sift_table_pg_inheritors(in_oid: u32, in_mode: i32, out_value: *mut *mut sift_abi::PgList);
    #[link_name = "sift_pg_command_counter_increment"]
    pub fn sift_table_pg_command_increment();
    pub fn sift_table_pg_lock_index_heap(rangevar: *mut RangeVar, in_mode: i32, in_mode2: i32, out_value: *mut u32);
    #[link_name = "sift_pg_relation_close"]
    pub fn sift_table_pg_close_relation(in_relation: *mut sift_abi::HostRel, in_mode: i32);
    #[link_name = "sift_pg_table_close"]
    pub fn sift_table_pg_close_table(in_relation: *mut sift_abi::HostRel, in_mode: i32);
    #[link_name = "sift_pg_index_close"]
    pub fn sift_table_pg_close_index(in_relation: *mut sift_abi::HostRel, in_mode: i32);
    pub fn sift_table_pg_has_extension(out_value: *mut bool);
    pub fn sift_table_pg_drop_bases(in_relation: *mut sift_abi::HostRel, in_list: *mut sift_abi::PgList, in_bool: bool, out_value: *mut *mut sift_abi::PgList);
    pub fn sift_table_pg_wants_restart(in_relation: *mut sift_abi::HostRel, out_value: *mut bool);
    pub fn sift_table_pg_refresh_index(in_relation: *mut sift_abi::HostRel, in_relation2: *mut sift_abi::HostRel);
    pub fn sift_table_pg_set_options(in_node: *mut sift_abi::PgNode, in_relation: *mut sift_abi::HostRel, in_list: *mut sift_abi::PgList, in_oid: u32, out_value: *mut bool);
    pub fn sift_table_pg_partition_ddl(node: *mut sift_abi::PgNode);
    pub fn sift_table_pg_maintenance_option(defelem: *mut DefElem, out_ok: *mut bool, out_name: *mut *mut core::ffi::c_char, out_value: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_copy_alter(altertablestmt: *mut AlterTableStmt, in_list: *mut sift_abi::PgList, out_value: *mut *mut AlterTableStmt);
    pub fn sift_table_pg_alter_lock(altertablestmt: *mut AlterTableStmt, out_value: *mut i32);
    pub fn sift_table_pg_option_check(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel, in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char, in_char: *mut core::ffi::c_char, out_value: *mut bool);
    pub fn sift_table_pg_option_known(in_ops: *mut SiftTableFormatOps, in_str: *mut core::ffi::c_char, out_value: *mut bool);
    pub fn sift_table_pg_option_default(in_ops: *mut SiftTableFormatOps, in_str: *mut core::ffi::c_char, in_char: *mut core::ffi::c_char, out_value: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_paths_changed(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_dropping(in_ops: *mut SiftTableFormatOps, in_oid: u32);
    pub fn sift_table_pg_check(in_ops: *mut SiftTableFormatOps, in_check: *mut SiftCheck, in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_ddl_before(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel, node: *mut sift_abi::PgNode);
    pub fn sift_table_pg_ddl_after(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel, node: *mut sift_abi::PgNode);
    pub fn sift_table_pg_acl_error(in_str: *mut core::ffi::c_char, in_oid: u32, in_kind: i8, aclresult: i32);
    pub fn sift_table_pg_invalidate_class(in_oid: u32);
    pub fn sift_table_pg_table_am(in_oid: u32, out_value: *mut u32);
    pub fn sift_table_pg_open_verifiable(in_oid: u32, out_value: *mut *mut sift_abi::HostRel);
    pub fn sift_table_pg_request_base(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_request_refresh(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_alter_options(in_relation: *mut sift_abi::HostRel, in_relation2: *mut sift_abi::HostRel, in_amount: u64);
    pub fn sift_table_pg_localize_base(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_sync_parent(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_renamed_base(in_relation: *mut sift_abi::HostRel, in_oid: u32);
    pub fn sift_table_pg_sync_partitions(in_oid: u32);
    pub fn sift_table_pg_check_lookup_type(in_str: *mut core::ffi::c_char, in_oid: u32);
    pub fn sift_table_pg_validate_compression(in_str: *mut core::ffi::c_char);
    pub fn sift_table_pg_require_acl(in_oid: u32, in_mask: u32);
    pub fn sift_table_pg_require_writable(in_str: *mut core::ffi::c_char);
    pub fn sift_table_pg_require_table(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_check_publication(in_relation: *mut sift_abi::HostRel);
}
pg_call!(has_subclass(in_oid: u32) -> bool => sift_table_pg_has_subclass);
pg_call!(is_sift_table(in_oid: u32) -> bool => sift_table_pg_is_sift_table);
pg_call!(namespace_oid(in_str: *mut core::ffi::c_char) -> u32 => sift_table_pg_namespace_oid);
pg_call!(relation_exists(in_oid: u32) -> bool => sift_table_pg_relation_exists);
pg_call!(col_am() -> u32 => sift_table_pg_col_am);
pg_call!(scope_am() -> u32 => sift_table_pg_scope_am);
pg_call!(require_relation(in_oid: u32) -> u32 => sift_table_pg_require_relation);
pg_call!(meta_status(in_relation: *mut sift_abi::HostRel) -> i32 => sift_table_pg_meta_status);
pg_call!(inheritors(in_oid: u32, in_mode: i32) -> *mut sift_abi::PgList => sift_table_pg_inheritors);
pg_call!(command_increment() => sift_table_pg_command_increment);
pg_call!(lock_index_heap(
    rangevar: *mut RangeVar,
    in_mode: i32,
    in_mode2: i32
) -> u32 => sift_table_pg_lock_index_heap);
pg_call!(close_relation(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_relation);
pg_call!(close_table(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_table);
pg_call!(close_index(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_index);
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
pub fn event_trigger(in_fc: *mut sift_abi::HostCallInfo) -> Result<EventTrigger, SiftError> {
    let mut output: EventTrigger = Default::default();
    // SAFETY: `sift_table_pg_event_trigger` populates the out pointers.
    unsafe {
        sift_table_pg_event_trigger(
            in_fc,
            &mut output.ok,
            (&raw mut output.tree).cast(),
            (&raw mut output.event).cast(),
        )
    };
    Ok(output)
}
pg_call!(alter_lock(altertablestmt: *mut AlterTableStmt) -> i32 => sift_table_pg_alter_lock);
pg_call!(option_check(
    in_ops: *mut SiftTableFormatOps,
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut core::ffi::c_char,
    in_str2: *mut core::ffi::c_char,
    in_char: *mut core::ffi::c_char
) -> bool => sift_table_pg_option_check);
pg_call!(option_known(in_ops: *mut SiftTableFormatOps, in_str: *mut core::ffi::c_char) -> bool => sift_table_pg_option_known);
pg_call!(option_default(
    in_ops: *mut SiftTableFormatOps,
    in_str: *mut core::ffi::c_char,
    in_char: *mut core::ffi::c_char
) -> *mut core::ffi::c_char => sift_table_pg_option_default);
pg_call!(paths_changed(in_ops: *mut SiftTableFormatOps, in_relation: *mut sift_abi::HostRel) => sift_table_pg_paths_changed);
pg_call!(dropping(in_ops: *mut SiftTableFormatOps, in_oid: u32) => sift_table_pg_dropping);
pg_call!(check(in_ops: *mut SiftTableFormatOps, in_check: *mut SiftCheck, in_relation: *mut sift_abi::HostRel) => sift_table_pg_check);
pg_call!(ddl_before(
    in_ops: *mut SiftTableFormatOps,
    in_relation: *mut sift_abi::HostRel,
    node: *mut sift_abi::PgNode
) => sift_table_pg_ddl_before);
pg_call!(ddl_after(
    in_ops: *mut SiftTableFormatOps,
    in_relation: *mut sift_abi::HostRel,
    node: *mut sift_abi::PgNode
) => sift_table_pg_ddl_after);
#[inline]
pub fn option_flags(in_ops: *mut c_void) -> Result<u32, SiftError> {
    let mut output: u32 = Default::default();
    // SAFETY: `in_ops` points to a valid `SiftTableFormatOps`.
    unsafe { sift_table_pg_option_flags(in_ops.cast(), &mut output) };
    Ok(output)
}
pg_call!(acl_error(in_str: *mut core::ffi::c_char, in_oid: u32, in_kind: i8, aclresult: i32) => sift_table_pg_acl_error);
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
pg_call!(check_lookup_type(in_str: *mut core::ffi::c_char, in_oid: u32) => sift_table_pg_check_lookup_type);
pg_call!(validate_compression(in_str: *mut core::ffi::c_char) => sift_table_pg_validate_compression);
pg_call!(require_acl(in_oid: u32, in_mask: u32) => sift_table_pg_require_acl);
pg_call!(require_writable(in_str: *mut core::ffi::c_char) => sift_table_pg_require_writable);
pg_call!(require_table(in_relation: *mut sift_abi::HostRel) => sift_table_pg_require_table);
pg_call!(check_publication(in_relation: *mut sift_abi::HostRel) => sift_table_pg_check_publication);
