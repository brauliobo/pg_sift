use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
unsafe extern "C" {
    pub fn sift_table_pg_delete_policy(
        in_str: *mut c_void,
        in_str2: *mut c_void,
        in_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_read_policies(
        in_str: *mut c_void,
        rebindpushcb: *mut c_void,
        in_arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_rebind_policy(
        in_str: *mut c_void,
        in_oid: u32,
        in_oid2: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_config_scan(
        in_relation: *mut sift_abi::HostRel,
        in_oid: u32,
        in_bool: bool,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_config_next(
        in_relation: *mut sift_abi::HostRel,
        sysscandesc: *mut c_void,
        out_tuple: *mut *mut c_void,
        out_name: *mut *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_end_scan(sysscandesc: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_delete_tuple(
        in_relation: *mut sift_abi::HostRel,
        in_tuple: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_insert_option(
        in_relation: *mut sift_abi::HostRel,
        in_str: *mut c_void,
        in_str2: *mut c_void,
        in_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_slot_attrs(
        in_slot: *mut c_void,
        out_natts: *mut i32,
        out_values: *mut *mut c_void,
        out_nulls: *mut *mut c_void,
        out_desc: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_detoast_external(
        in_datum: usize,
        out_value: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_minimal_tuple(
        in_relation: *mut sift_abi::HostRel,
        in_slot: *mut c_void,
        in_values: *mut c_void,
        out_ok: *mut bool,
        out_tuple: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_form_tuple(
        in_descriptor: *mut c_void,
        in_values: *mut c_void,
        in_nulls: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_deform_tuple(
        in_descriptor: *mut c_void,
        in_tuple: *mut c_void,
        in_values: *mut c_void,
        in_nulls: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_identity_attrs(
        in_relation: *mut sift_abi::HostRel,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_read_trigger(
        in_fc: *mut sift_abi::HostCallInfo,
        in_bool: bool,
        out_old_id: *mut u32,
        out_new_id: *mut u32,
        out_updated: *mut bool,
        out_tuple: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_publication(
        in_relation: *mut sift_abi::HostRel,
        out_ok: *mut bool,
        out_published: *mut bool,
        out_xid: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_slot_decodes(out_value: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_log_change(
        in_relation: *mut sift_abi::HostRel,
        minimaltuple: *mut c_void,
        in_tuple: *mut c_void,
        in_flags: u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_enqueue_change(
        logicaldecodingcontext: *mut c_void,
        xlogrecordbuffer: *mut c_void,
        in_number: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_damaged_change(
        xlogrecordbuffer: *mut c_void,
        in_number: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_parse_integer(
        in_str: *mut c_void,
        in_number: i32,
        out_ok: *mut bool,
        out_value: *mut i32,
        out_hint: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_names_array(
        in_values: *mut c_void,
        in_number: i32,
        out_value: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_text_datum(
        in_str: *mut c_void,
        out_value: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_primary_key(
        in_relation: *mut sift_abi::HostRel,
        out_attnum: *mut i16,
        out_natts: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_option_names(
        in_fc: *mut sift_abi::HostCallInfo,
        in_relation: *mut sift_abi::HostRel,
        out_names: *mut *mut c_void,
        out_count: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_option_name(
        in_values: *mut c_void,
        in_number: i32,
        out_datum: *mut usize,
        out_name: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_option_text(
        in_str: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_removable(
        globalvisstate: *mut c_void,
        in_xid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_pack_context(
        out_value: *mut *mut sift_abi::HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_index_delete_info(
        in_relation: *mut sift_abi::HostRel,
        tm_indexdeleteop: *mut c_void,
        out_visibility: *mut *mut c_void,
        out_count: *mut i32,
    );
    pub fn sift_table_pg_reindex_ready(
        in_oid: u32,
        in_xid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_validation_build(
        out_build: *mut *mut c_void,
        out_context: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_validation_begin(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_validation_end(
        in_relation: *mut sift_abi::HostRel,
        buildsnapshot: *mut c_void,
        out_snapshot: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_drop_session(
        in_relation: *mut sift_abi::HostRel,
        dropindexsession: *mut c_void,
        in_list: *mut c_void,
        in_oid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_collect_addresses(
        in_str: *mut c_void,
        oidpushcb: *mut c_void,
        in_arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_utility_next(
        plannedstmt: *mut c_void,
        in_str: *mut c_void,
        paramlistinfo: *mut c_void,
        queryenvironment: *mut c_void,
        destreceiver: *mut c_void,
        querycompletion: *mut c_void,
        in_bool: bool,
        processutilitycontext: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_constraint_attr(
        in_str: *mut c_void,
        in_oid: u32,
        out_value: *mut i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pg_call!(delete_policy(in_str: *mut c_void, in_str2: *mut c_void, in_oid: u32) => sift_table_pg_delete_policy);
pg_call!(read_policies(
    in_str: *mut c_void,
    rebindpushcb: *mut c_void,
    in_arg: *mut c_void
) => sift_table_pg_read_policies);
pg_call!(rebind_policy(in_str: *mut c_void, in_oid: u32, in_oid2: u32) => sift_table_pg_rebind_policy);
pg_call!(config_scan(
    in_relation: *mut sift_abi::HostRel,
    in_oid: u32,
    in_bool: bool
) -> *mut c_void => sift_table_pg_config_scan);
pg_call!(config_next(
    in_relation: *mut sift_abi::HostRel,
    sysscandesc: *mut c_void
) -> ConfigNext {
    tuple: *mut c_void,
    name: *mut c_void,
    value: *mut c_void
} => sift_table_pg_config_next);
pg_call!(end_scan(sysscandesc: *mut c_void) => sift_table_pg_end_scan);
pg_call!(delete_tuple(in_relation: *mut sift_abi::HostRel, in_tuple: *mut c_void) => sift_table_pg_delete_tuple);
pg_call!(insert_option(
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut c_void,
    in_str2: *mut c_void,
    in_oid: u32
) => sift_table_pg_insert_option);
pg_call!(slot_attrs(
    in_slot: *mut c_void
) -> SlotAttrs {
    natts: i32,
    values: *mut c_void,
    nulls: *mut c_void,
    desc: *mut c_void
} => sift_table_pg_slot_attrs);
pg_call!(detoast_external(in_datum: usize) -> usize => sift_table_pg_detoast_external);
pg_call!(minimal_tuple(
    in_relation: *mut sift_abi::HostRel,
    in_slot: *mut c_void,
    in_values: *mut c_void
) -> MinimalTuple { ok: bool, tuple: *mut c_void } => sift_table_pg_minimal_tuple);
pg_call!(form_tuple(
    in_descriptor: *mut c_void,
    in_values: *mut c_void,
    in_nulls: *mut c_void
) -> *mut c_void => sift_table_pg_form_tuple);
pg_call!(deform_tuple(
    in_descriptor: *mut c_void,
    in_tuple: *mut c_void,
    in_values: *mut c_void,
    in_nulls: *mut c_void
) => sift_table_pg_deform_tuple);
pg_call!(identity_attrs(in_relation: *mut sift_abi::HostRel) -> *mut c_void => sift_table_pg_identity_attrs);
pg_call!(read_trigger(
    in_fc: *mut sift_abi::HostCallInfo,
    in_bool: bool
) -> ReadTrigger {
    old_id: u32,
    new_id: u32,
    updated: bool,
    tuple: *mut c_void
} => sift_table_pg_read_trigger);
pg_call!(publication(
    in_relation: *mut sift_abi::HostRel
) -> Publication { ok: bool, published: bool, xid: u64 } => sift_table_pg_publication);
pg_call!(slot_decodes() -> bool => sift_table_pg_slot_decodes);
pg_call!(log_change(
    in_relation: *mut sift_abi::HostRel,
    minimaltuple: *mut c_void,
    in_tuple: *mut c_void,
    in_flags: u8
) => sift_table_pg_log_change);
pg_call!(enqueue_change(
    logicaldecodingcontext: *mut c_void,
    xlogrecordbuffer: *mut c_void,
    in_number: i32
) => sift_table_pg_enqueue_change);
pg_call!(damaged_change(xlogrecordbuffer: *mut c_void, in_number: u32) => sift_table_pg_damaged_change);
pg_call!(parse_integer(
    in_str: *mut c_void,
    in_number: i32
) -> ParseInteger { ok: bool, value: i32, hint: *mut c_void } => sift_table_pg_parse_integer);
pg_call!(names_array(in_values: *mut c_void, in_number: i32) -> usize => sift_table_pg_names_array);
pg_call!(text_datum(in_str: *mut c_void) -> usize => sift_table_pg_text_datum);
pg_call!(primary_key(
    in_relation: *mut sift_abi::HostRel
) -> PrimaryKey { attnum: i16, natts: i32 } => sift_table_pg_primary_key);
pg_call!(option_names(
    in_fc: *mut sift_abi::HostCallInfo,
    in_relation: *mut sift_abi::HostRel
) -> OptionNames { names: *mut c_void, count: i32 } => sift_table_pg_option_names);
pg_call!(option_name(
    in_values: *mut c_void,
    in_number: i32
) -> OptionName { datum: usize, name: *mut c_void } => sift_table_pg_option_name);
pg_call!(option_text(in_str: *mut c_void) -> *mut c_void => sift_table_pg_option_text);
pg_call!(removable(globalvisstate: *mut c_void, in_xid: u32) -> bool => sift_table_pg_removable);
pg_call!(pack_context() -> *mut sift_abi::HostMemCtx => sift_table_pg_pack_context);
#[derive(Debug, Default)]
pub struct IndexDeleteInfo {
    pub visibility: *mut c_void,
    pub count: i32,
}
#[inline]
pub fn index_delete_info(
    in_relation: *mut sift_abi::HostRel,
    tm_indexdeleteop: *mut c_void,
) -> Result<IndexDeleteInfo, SiftError> {
    let mut output: IndexDeleteInfo = Default::default();
    unsafe {
        sift_table_pg_index_delete_info(
            in_relation,
            tm_indexdeleteop,
            &mut output.visibility,
            &mut output.count,
        )
    };
    Ok(output)
}
pg_call!(reindex_ready(in_oid: u32, in_xid: u32) -> bool => sift_table_pg_reindex_ready);
pg_call!(validation_build() -> ValidationBuild { build: *mut c_void, context: *mut c_void } => sift_table_pg_validation_build);
pg_call!(validation_begin(in_relation: *mut sift_abi::HostRel) => sift_table_pg_validation_begin);
pg_call!(validation_end(
    in_relation: *mut sift_abi::HostRel,
    buildsnapshot: *mut c_void
) -> *mut c_void => sift_table_pg_validation_end);
pg_call!(drop_session(
    in_relation: *mut sift_abi::HostRel,
    dropindexsession: *mut c_void,
    in_list: *mut c_void,
    in_oid: u32
) => sift_table_pg_drop_session);
pg_call!(collect_addresses(
    in_str: *mut c_void,
    oidpushcb: *mut c_void,
    in_arg: *mut c_void
) => sift_table_pg_collect_addresses);
pg_call!(utility_next(
    plannedstmt: *mut c_void,
    in_str: *mut c_void,
    paramlistinfo: *mut c_void,
    queryenvironment: *mut c_void,
    destreceiver: *mut c_void,
    querycompletion: *mut c_void,
    in_bool: bool,
    processutilitycontext: i32
) => sift_table_pg_utility_next);
pg_call!(constraint_attr(in_str: *mut c_void, in_oid: u32) -> i16 => sift_table_pg_constraint_attr);
