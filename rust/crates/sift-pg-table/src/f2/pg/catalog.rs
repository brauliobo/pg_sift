use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
unsafe extern "C" {
    pub fn sift_table_pg_rel_namespace(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_rel_kind(
        in_oid: u32,
        out_value: *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_rel_am(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_try_index_relation(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_index_relation(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_has_subclass(
        in_oid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_is_sift_table(
        in_oid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_table_am(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_namespace_oid(
        in_str: *mut c_void,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_relname_oid(
        in_str: *mut c_void,
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_table_am_oid(
        in_str: *mut c_void,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_index_am_oid(
        in_str: *mut c_void,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_relation_exists(
        in_oid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_col_am(out_value: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_scope_am(out_value: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_owner_check(
        in_oid: u32,
        in_oid2: u32,
        in_oid2b: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_attnum(
        in_str: *mut c_void,
        in_oid: u32,
        out_value: *mut i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_index_list(
        in_relation: *mut sift_abi::HostRel,
        out_value: *mut *mut sift_abi::PgList,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_require_relation(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_meta_status(
        in_relation: *mut sift_abi::HostRel,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_acl_mask(
        in_oid: u32,
        in_mask: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_format_vtable(
        in_relation: *mut sift_abi::HostRel,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_lock_relation(
        in_oid: u32,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_inheritors(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut *mut sift_abi::PgList,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_children(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut *mut sift_abi::PgList,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_lappend"]
    pub fn sift_table_pg_append(
        in_list: *mut c_void,
        in_arg: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_lappend_oid"]
    pub fn sift_table_pg_append_oid(
        in_list: *mut sift_abi::PgList,
        in_oid: u32,
        out_value: *mut *mut sift_abi::PgList,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_command_counter_increment"]
    pub fn sift_table_pg_command_increment(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_range_oid(
        rangevar: *mut c_void,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_owned_relation(
        rangevar: *mut c_void,
        in_mode: i32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_lock_index_heap(
        rangevar: *mut c_void,
        in_mode: i32,
        in_mode2: i32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_make_range(
        in_list: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_qualified_name(
        in_str: *mut c_void,
        node: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_open_verifiable(
        in_oid: u32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_open_relation(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_open_table(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_open_index(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_try_open_table(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_try_open_index(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_relation_close"]
    pub fn sift_table_pg_close_relation(
        in_relation: *mut sift_abi::HostRel,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_table_close"]
    pub fn sift_table_pg_close_table(
        in_relation: *mut sift_abi::HostRel,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_index_close"]
    pub fn sift_table_pg_close_index(
        in_relation: *mut sift_abi::HostRel,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_has_extension(out_value: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_drop_bases(
        in_relation: *mut sift_abi::HostRel,
        in_list: *mut sift_abi::PgList,
        in_bool: bool,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_request_base(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_wants_restart(
        in_relation: *mut sift_abi::HostRel,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_request_refresh(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_refresh_index(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_alter_options(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        in_amount: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_localize_base(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_set_options(
        in_node: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
        in_list: *mut c_void,
        in_oid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_sync_parent(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_renamed_base(
        in_relation: *mut sift_abi::HostRel,
        in_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_sync_partitions(in_oid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_partition_ddl(node: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_check_lookup_type(
        in_str: *mut c_void,
        in_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_validate_compression(
        in_str: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_maintenance_option(
        defelem: *mut c_void,
        out_ok: *mut bool,
        out_name: *mut *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_copy_alter(
        altertablestmt: *mut c_void,
        in_list: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_def_bool(
        defelem: *mut c_void,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_def_int(
        defelem: *mut c_void,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_event_trigger(
        in_fc: *mut sift_abi::HostCallInfo,
        out_ok: *mut bool,
        out_tree: *mut *mut c_void,
        out_event: *mut *mut c_void,
    );
    pub fn sift_table_pg_alter_lock(
        altertablestmt: *mut c_void,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_option_check(
        in_ops: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
        in_str: *mut c_void,
        in_str2: *mut c_void,
        in_char: *mut c_void,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_option_known(
        in_ops: *mut c_void,
        in_str: *mut c_void,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_option_default(
        in_ops: *mut c_void,
        in_str: *mut c_void,
        in_char: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_paths_changed(
        in_ops: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_dropping(
        in_ops: *mut c_void,
        in_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_check(
        in_ops: *mut c_void,
        in_check: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_ddl_before(
        in_ops: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
        node: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_ddl_after(
        in_ops: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
        node: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_option_flags(in_ops: *mut c_void, out_value: *mut u32);
    pub fn sift_table_pg_require_acl(in_oid: u32, in_mask: u32, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn sift_table_pg_require_writable(in_str: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_require_table(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_check_publication(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_acl_error(
        in_str: *mut c_void,
        in_oid: u32,
        in_kind: i8,
        aclresult: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_invalidate_class(in_oid: u32, err: *mut SiftErrBuf) -> SiftStatus;
}
pg_call!(rel_namespace(in_oid: u32) -> u32 => sift_table_pg_rel_namespace);
pg_call!(rel_kind(in_oid: u32) -> u8 => sift_table_pg_rel_kind);
pg_call!(rel_am(in_oid: u32) -> u32 => sift_table_pg_rel_am);
pg_call!(try_index_relation(in_oid: u32) -> u32 => sift_table_pg_try_index_relation);
pg_call!(index_relation(in_oid: u32) -> u32 => sift_table_pg_index_relation);
pg_call!(has_subclass(in_oid: u32) -> bool => sift_table_pg_has_subclass);
pg_call!(is_sift_table(in_oid: u32) -> bool => sift_table_pg_is_sift_table);
pg_call!(table_am(in_oid: u32) -> u32 => sift_table_pg_table_am);
pg_call!(namespace_oid(in_str: *mut c_void) -> u32 => sift_table_pg_namespace_oid);
pg_call!(relname_oid(in_str: *mut c_void, in_oid: u32) -> u32 => sift_table_pg_relname_oid);
pg_call!(table_am_oid(in_str: *mut c_void) -> u32 => sift_table_pg_table_am_oid);
pg_call!(index_am_oid(in_str: *mut c_void) -> u32 => sift_table_pg_index_am_oid);
pg_call!(relation_exists(in_oid: u32) -> bool => sift_table_pg_relation_exists);
pg_call!(col_am() -> u32 => sift_table_pg_col_am);
pg_call!(scope_am() -> u32 => sift_table_pg_scope_am);
pg_call!(owner_check(in_oid: u32, in_oid2: u32, in_oid2b: u32) -> bool => sift_table_pg_owner_check);
pg_call!(attnum(in_str: *mut c_void, in_oid: u32) -> i16 => sift_table_pg_attnum);
pg_call!(index_list(in_relation: *mut sift_abi::HostRel) -> *mut sift_abi::PgList => sift_table_pg_index_list);
pg_call!(require_relation(in_oid: u32) -> u32 => sift_table_pg_require_relation);
pg_call!(meta_status(in_relation: *mut sift_abi::HostRel) -> i32 => sift_table_pg_meta_status);
pg_call!(acl_mask(in_oid: u32, in_mask: u32) -> u32 => sift_table_pg_acl_mask);
pg_call!(format_ops(in_relation: *mut sift_abi::HostRel) -> *mut c_void => sift_table_pg_format_vtable);
pg_call!(lock_relation(in_oid: u32, in_mode: i32) => sift_table_pg_lock_relation);
pg_call!(inheritors(in_oid: u32, in_mode: i32) -> *mut sift_abi::PgList => sift_table_pg_inheritors);
pg_call!(children(in_oid: u32, in_mode: i32) -> *mut sift_abi::PgList => sift_table_pg_children);
pg_call!(append(in_list: *mut c_void, in_arg: *mut c_void) -> *mut c_void => sift_table_pg_append);
pg_call!(append_oid(in_list: *mut sift_abi::PgList, in_oid: u32) -> *mut sift_abi::PgList => sift_table_pg_append_oid);
pg_call!(command_increment() => sift_table_pg_command_increment);
pg_call!(range_oid(rangevar: *mut c_void) -> u32 => sift_table_pg_range_oid);
pg_call!(owned_relation(rangevar: *mut c_void, in_mode: i32) -> u32 => sift_table_pg_owned_relation);
pg_call!(lock_index_heap(
    rangevar: *mut c_void,
    in_mode: i32,
    in_mode2: i32
) -> u32 => sift_table_pg_lock_index_heap);
pg_call!(make_range(in_list: *mut c_void) -> *mut c_void => sift_table_pg_make_range);
pg_call!(qualified_name(
    in_str: *mut c_void,
    node: *mut c_void
) -> *mut c_void => sift_table_pg_qualified_name);
pg_call!(open_verifiable(in_oid: u32) -> *mut c_void => sift_table_pg_open_verifiable);
pg_call!(open_relation(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => sift_table_pg_open_relation);
pg_call!(open_table(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => sift_table_pg_open_table);
pg_call!(open_index(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => sift_table_pg_open_index);
pg_call!(try_open_table(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => sift_table_pg_try_open_table);
pg_call!(try_open_index(in_oid: u32, in_mode: i32) -> *mut sift_abi::HostRel => sift_table_pg_try_open_index);
pg_call!(close_relation(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_relation);
pg_call!(close_table(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_table);
pg_call!(close_index(in_relation: *mut sift_abi::HostRel, in_mode: i32) => sift_table_pg_close_index);
pg_call!(has_extension() -> bool => sift_table_pg_has_extension);
pg_call!(drop_bases(
    in_relation: *mut sift_abi::HostRel,
    in_list: *mut sift_abi::PgList,
    in_bool: bool
) -> *mut c_void => sift_table_pg_drop_bases);
pg_call!(request_base(in_relation: *mut sift_abi::HostRel) => sift_table_pg_request_base);
pg_call!(wants_restart(in_relation: *mut sift_abi::HostRel) -> bool => sift_table_pg_wants_restart);
pg_call!(request_refresh(in_relation: *mut sift_abi::HostRel) => sift_table_pg_request_refresh);
pg_call!(refresh_index(in_relation: *mut sift_abi::HostRel, in_relation2: *mut sift_abi::HostRel) => sift_table_pg_refresh_index);
pg_call!(alter_options(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    in_amount: u64
) => sift_table_pg_alter_options);
pg_call!(localize_base(in_relation: *mut sift_abi::HostRel) => sift_table_pg_localize_base);
pg_call!(set_options(
    in_node: *mut c_void,
    in_relation: *mut sift_abi::HostRel,
    in_list: *mut c_void,
    in_oid: u32
) -> bool => sift_table_pg_set_options);
pg_call!(sync_parent(in_relation: *mut sift_abi::HostRel) => sift_table_pg_sync_parent);
pg_call!(renamed_base(in_relation: *mut sift_abi::HostRel, in_oid: u32) => sift_table_pg_renamed_base);
pg_call!(sync_partitions(in_oid: u32) => sift_table_pg_sync_partitions);
pg_call!(partition_ddl(node: *mut c_void) => sift_table_pg_partition_ddl);
pg_call!(check_lookup_type(in_str: *mut c_void, in_oid: u32) => sift_table_pg_check_lookup_type);
pg_call!(validate_compression(in_str: *mut c_void) => sift_table_pg_validate_compression);
pg_call!(maintenance_option(
    defelem: *mut c_void
) -> MaintenanceOption {
    ok: bool,
    name: *mut c_void,
    value: *mut c_void
} => sift_table_pg_maintenance_option);
pg_call!(copy_alter(
    altertablestmt: *mut c_void,
    in_list: *mut c_void
) -> *mut c_void => sift_table_pg_copy_alter);
pg_call!(def_bool(defelem: *mut c_void) -> bool => sift_table_pg_def_bool);
pg_call!(def_int(defelem: *mut c_void) -> i32 => sift_table_pg_def_int);
#[derive(Debug, Default)]
pub struct EventTrigger {
    pub ok: bool,
    pub tree: *mut c_void,
    pub event: *mut c_void,
}
#[inline]
pub fn event_trigger(in_fc: *mut sift_abi::HostCallInfo) -> Result<EventTrigger, SiftError> {
    let mut output: EventTrigger = Default::default();
    unsafe {
        sift_table_pg_event_trigger(in_fc, &mut output.ok, &mut output.tree, &mut output.event)
    };
    Ok(output)
}
pg_call!(alter_lock(altertablestmt: *mut c_void) -> i32 => sift_table_pg_alter_lock);
pg_call!(option_check(
    in_ops: *mut c_void,
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut c_void,
    in_str2: *mut c_void,
    in_char: *mut c_void
) -> bool => sift_table_pg_option_check);
pg_call!(option_known(in_ops: *mut c_void, in_str: *mut c_void) -> bool => sift_table_pg_option_known);
pg_call!(option_default(
    in_ops: *mut c_void,
    in_str: *mut c_void,
    in_char: *mut c_void
) -> *mut c_void => sift_table_pg_option_default);
pg_call!(paths_changed(in_ops: *mut c_void, in_relation: *mut sift_abi::HostRel) => sift_table_pg_paths_changed);
pg_call!(dropping(in_ops: *mut c_void, in_oid: u32) => sift_table_pg_dropping);
pg_call!(check(in_ops: *mut c_void, in_check: *mut c_void, in_relation: *mut sift_abi::HostRel) => sift_table_pg_check);
pg_call!(ddl_before(
    in_ops: *mut c_void,
    in_relation: *mut sift_abi::HostRel,
    node: *mut c_void
) => sift_table_pg_ddl_before);
pg_call!(ddl_after(
    in_ops: *mut c_void,
    in_relation: *mut sift_abi::HostRel,
    node: *mut c_void
) => sift_table_pg_ddl_after);
#[inline]
pub fn option_flags(in_ops: *mut c_void) -> Result<u32, SiftError> {
    let mut output: u32 = Default::default();
    unsafe { sift_table_pg_option_flags(in_ops, &mut output) };
    Ok(output)
}
pg_call!(require_acl(in_oid: u32, in_mask: u32) => sift_table_pg_require_acl);
pg_call!(require_writable(in_str: *mut c_void) => sift_table_pg_require_writable);
pg_call!(require_table(in_relation: *mut sift_abi::HostRel) => sift_table_pg_require_table);
pg_call!(check_publication(in_relation: *mut sift_abi::HostRel) => sift_table_pg_check_publication);
pg_call!(acl_error(in_str: *mut c_void, in_oid: u32, in_kind: i8, aclresult: i32) => sift_table_pg_acl_error);
pg_call!(invalidate_class(in_oid: u32) => sift_table_pg_invalidate_class);
