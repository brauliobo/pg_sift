use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use sift_abi::handles::{
    BuildSnapshot, DropIndexSession, GlobalVisState, HeapTupleData, LogicalDecodingContext,
    MinimalTupleData, ParamListInfoData, PlannedStmt, QueryCompletion, QueryEnvironment,
    SysScanDescData, TmIndexDeleteOp, XLogRecordBuffer,
};

unsafe extern "C" {
    fn detoast_external_attr(
        attr: *mut sift_abi::handles::Varlena,
    ) -> *mut sift_abi::handles::Varlena;
    fn heap_form_tuple(
        tuple_desc: *mut sift_abi::PgTupleDesc,
        values: *mut u64,
        isnull: *mut bool,
    ) -> *mut HeapTupleData;
    fn heap_deform_tuple(
        tuple: *mut HeapTupleData,
        tuple_desc: *mut sift_abi::PgTupleDesc,
        values: *mut u64,
        isnull: *mut bool,
    );
    fn RelationGetIndexAttrBitmap(
        relation: *mut sift_abi::HostRel,
        attr_kind: i32,
    ) -> *mut sift_abi::PgBitmapset;
}

const INDEX_ATTR_BITMAP_IDENTITY_KEY: i32 = 2;

pg_try! {
    end_scan(sysscandesc: *mut SysScanDescData) => sift_pg_base::pg::externs::systable_endscan(sysscandesc);
    detoast_external(in_datum: usize) -> usize => detoast_external_attr(in_datum as *mut sift_abi::handles::Varlena) as usize;
    form_tuple(in_descriptor: *mut sift_abi::PgTupleDesc, in_values: *mut u64, in_nulls: *mut bool) -> *mut HeapTupleData => heap_form_tuple(in_descriptor, in_values, in_nulls);
    deform_tuple(in_descriptor: *mut sift_abi::PgTupleDesc, in_tuple: *mut HeapTupleData, in_values: *mut u64, in_nulls: *mut bool) => heap_deform_tuple(in_tuple, in_descriptor, in_values, in_nulls);
    identity_attrs(in_relation: *mut sift_abi::HostRel) -> *mut sift_abi::PgBitmapset => RelationGetIndexAttrBitmap(in_relation, INDEX_ATTR_BITMAP_IDENTITY_KEY);
    names_array(in_values: *mut u64, in_number: i32) -> usize => sift_pg_base::pg::externs::construct_array_builtin(in_values.cast(), in_number, sift_abi::pg::TEXTOID) as usize;
}
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_index_delete_info(in_relation: *mut sift_abi::HostRel, tm_indexdeleteop: *mut TmIndexDeleteOp, out_visibility: *mut *mut GlobalVisState, out_count: *mut i32);
}
sift_pg_base::pg_status! {
    pub fn sift_table_pg_delete_policy(in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char, in_oid: u32);
    pub fn sift_table_pg_read_policies(in_str: *mut core::ffi::c_char, rebindpushcb: *mut c_void, in_arg: *mut c_void);
    pub fn sift_table_pg_rebind_policy(in_str: *mut core::ffi::c_char, in_oid: u32, in_oid2: u32);
    pub fn sift_table_pg_config_scan(in_relation: *mut sift_abi::HostRel, in_oid: u32, in_bool: bool, out_value: *mut *mut SysScanDescData);
    pub fn sift_table_pg_config_next(in_relation: *mut sift_abi::HostRel, sysscandesc: *mut SysScanDescData, out_tuple: *mut *mut HeapTupleData, out_name: *mut *mut core::ffi::c_char, out_value: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_delete_tuple(in_relation: *mut sift_abi::HostRel, in_tuple: *mut HeapTupleData);
    pub fn sift_table_pg_insert_option(in_relation: *mut sift_abi::HostRel, in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char, in_oid: u32);
    pub fn sift_table_pg_slot_attrs(in_slot: *mut sift_abi::HostSlot, out_natts: *mut i32, out_values: *mut *mut u64, out_nulls: *mut *mut bool, out_desc: *mut *mut sift_abi::PgTupleDesc);
    pub fn sift_table_pg_minimal_tuple(in_relation: *mut sift_abi::HostRel, in_slot: *mut sift_abi::HostSlot, in_values: *mut u64, out_ok: *mut bool, out_tuple: *mut *mut MinimalTupleData);
    pub fn sift_table_pg_read_trigger(in_fc: *mut sift_abi::HostCallInfo, in_bool: bool, out_old_id: *mut u32, out_new_id: *mut u32, out_updated: *mut bool, out_tuple: *mut *mut HeapTupleData);
    pub fn sift_table_pg_publication(in_relation: *mut sift_abi::HostRel, out_ok: *mut bool, out_published: *mut bool, out_xid: *mut u64);
    pub fn sift_table_pg_slot_decodes(out_value: *mut bool);
    pub fn sift_table_pg_log_change(in_relation: *mut sift_abi::HostRel, minimaltuple: *mut MinimalTupleData, in_tuple: *mut HeapTupleData, in_flags: u8);
    pub fn sift_table_pg_enqueue_change(logicaldecodingcontext: *mut LogicalDecodingContext, xlogrecordbuffer: *mut XLogRecordBuffer, in_number: i32);
    pub fn sift_table_pg_damaged_change(xlogrecordbuffer: *mut XLogRecordBuffer, in_number: u32);
    pub fn sift_table_pg_parse_integer(in_str: *mut core::ffi::c_char, in_number: i32, out_ok: *mut bool, out_value: *mut i32, out_hint: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_text_datum(in_str: *mut core::ffi::c_char, out_value: *mut usize);
    pub fn sift_table_pg_primary_key(in_relation: *mut sift_abi::HostRel, out_attnum: *mut i16, out_natts: *mut i32);
    pub fn sift_table_pg_option_names(in_fc: *mut sift_abi::HostCallInfo, in_relation: *mut sift_abi::HostRel, out_names: *mut *mut u64, out_count: *mut i32);
    pub fn sift_table_pg_option_name(in_values: *mut u64, in_number: i32, out_datum: *mut usize, out_name: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_option_text(in_str: *mut core::ffi::c_char, out_value: *mut *mut c_void);
    pub fn sift_table_pg_removable(globalvisstate: *mut GlobalVisState, in_xid: u32, out_value: *mut bool);
    pub fn sift_table_pg_pack_context(out_value: *mut *mut sift_abi::HostMemCtx);
    pub fn sift_table_pg_reindex_ready(in_oid: u32, in_xid: u32, out_value: *mut bool);
    pub fn sift_table_pg_validation_build(out_build: *mut *mut BuildSnapshot, out_context: *mut *mut sift_abi::HostMemCtx);
    pub fn sift_table_pg_validation_begin(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_validation_end(in_relation: *mut sift_abi::HostRel, buildsnapshot: *mut BuildSnapshot, out_snapshot: *mut *mut sift_abi::HostSnap);
    pub fn sift_table_pg_drop_session(in_relation: *mut sift_abi::HostRel, dropindexsession: *mut DropIndexSession, in_list: *mut sift_abi::PgList, in_oid: u32);
    pub fn sift_table_pg_collect_addresses(in_str: *mut core::ffi::c_char, oidpushcb: *mut c_void, in_arg: *mut c_void);
    pub fn sift_table_pg_utility_next(plannedstmt: *mut PlannedStmt, in_str: *mut core::ffi::c_char, paramlistinfo: *mut ParamListInfoData, queryenvironment: *mut QueryEnvironment, destreceiver: *mut c_void, querycompletion: *mut QueryCompletion, in_bool: bool, processutilitycontext: i32);
    pub fn sift_table_pg_constraint_attr(in_str: *mut core::ffi::c_char, in_oid: u32, out_value: *mut i16);
}
pg_call!(delete_policy(in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char, in_oid: u32) => sift_table_pg_delete_policy);
pg_call!(read_policies(
    in_str: *mut core::ffi::c_char,
    rebindpushcb: *mut c_void,
    in_arg: *mut c_void
) => sift_table_pg_read_policies);
pg_call!(rebind_policy(in_str: *mut core::ffi::c_char, in_oid: u32, in_oid2: u32) => sift_table_pg_rebind_policy);
pg_call!(config_scan(
    in_relation: *mut sift_abi::HostRel,
    in_oid: u32,
    in_bool: bool
) -> *mut SysScanDescData => sift_table_pg_config_scan);
pg_call!(config_next(
    in_relation: *mut sift_abi::HostRel,
    sysscandesc: *mut SysScanDescData
) -> ConfigNext {
    tuple: *mut HeapTupleData,
    name: *mut core::ffi::c_char,
    value: *mut core::ffi::c_char
} => sift_table_pg_config_next);
pg_call!(delete_tuple(in_relation: *mut sift_abi::HostRel, in_tuple: *mut HeapTupleData) => sift_table_pg_delete_tuple);
pg_call!(insert_option(
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut core::ffi::c_char,
    in_str2: *mut core::ffi::c_char,
    in_oid: u32
) => sift_table_pg_insert_option);
pg_call!(slot_attrs(
    in_slot: *mut sift_abi::HostSlot
) -> SlotAttrs {
    natts: i32,
    values: *mut u64,
    nulls: *mut bool,
    desc: *mut sift_abi::PgTupleDesc
} => sift_table_pg_slot_attrs);
pg_call!(minimal_tuple(
    in_relation: *mut sift_abi::HostRel,
    in_slot: *mut sift_abi::HostSlot,
    in_values: *mut u64
) -> MinimalTuple { ok: bool, tuple: *mut MinimalTupleData } => sift_table_pg_minimal_tuple);
pg_call!(read_trigger(
    in_fc: *mut sift_abi::HostCallInfo,
    in_bool: bool
) -> ReadTrigger {
    old_id: u32,
    new_id: u32,
    updated: bool,
    tuple: *mut HeapTupleData
} => sift_table_pg_read_trigger);
pg_call!(publication(
    in_relation: *mut sift_abi::HostRel
) -> Publication { ok: bool, published: bool, xid: u64 } => sift_table_pg_publication);
pg_call!(slot_decodes() -> bool => sift_table_pg_slot_decodes);
pg_call!(log_change(
    in_relation: *mut sift_abi::HostRel,
    minimaltuple: *mut MinimalTupleData,
    in_tuple: *mut HeapTupleData,
    in_flags: u8
) => sift_table_pg_log_change);
pg_call!(enqueue_change(
    logicaldecodingcontext: *mut LogicalDecodingContext,
    xlogrecordbuffer: *mut XLogRecordBuffer,
    in_number: i32
) => sift_table_pg_enqueue_change);
pg_call!(damaged_change(xlogrecordbuffer: *mut XLogRecordBuffer, in_number: u32) => sift_table_pg_damaged_change);
pg_call!(parse_integer(
    in_str: *mut core::ffi::c_char,
    in_number: i32
) -> ParseInteger { ok: bool, value: i32, hint: *mut core::ffi::c_char } => sift_table_pg_parse_integer);
pg_call!(text_datum(in_str: *mut core::ffi::c_char) -> usize => sift_table_pg_text_datum);
pg_call!(primary_key(
    in_relation: *mut sift_abi::HostRel
) -> PrimaryKey { attnum: i16, natts: i32 } => sift_table_pg_primary_key);
pg_call!(option_names(
    in_fc: *mut sift_abi::HostCallInfo,
    in_relation: *mut sift_abi::HostRel
) -> OptionNames { names: *mut u64, count: i32 } => sift_table_pg_option_names);
pg_call!(option_name(
    in_values: *mut u64,
    in_number: i32
) -> OptionName { datum: usize, name: *mut core::ffi::c_char } => sift_table_pg_option_name);
pg_call!(option_text(in_str: *mut core::ffi::c_char) -> *mut c_void => sift_table_pg_option_text);
pg_call!(removable(globalvisstate: *mut GlobalVisState, in_xid: u32) -> bool => sift_table_pg_removable);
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
            tm_indexdeleteop.cast(),
            (&raw mut output.visibility).cast(),
            &mut output.count,
        )
    };
    Ok(output)
}
pg_call!(reindex_ready(in_oid: u32, in_xid: u32) -> bool => sift_table_pg_reindex_ready);
pg_call!(validation_build() -> ValidationBuild { build: *mut BuildSnapshot, context: *mut sift_abi::HostMemCtx } => sift_table_pg_validation_build);
pg_call!(validation_begin(in_relation: *mut sift_abi::HostRel) => sift_table_pg_validation_begin);
pg_call!(validation_end(
    in_relation: *mut sift_abi::HostRel,
    buildsnapshot: *mut BuildSnapshot
) -> *mut sift_abi::HostSnap => sift_table_pg_validation_end);
pg_call!(drop_session(
    in_relation: *mut sift_abi::HostRel,
    dropindexsession: *mut DropIndexSession,
    in_list: *mut sift_abi::PgList,
    in_oid: u32
) => sift_table_pg_drop_session);
pg_call!(collect_addresses(
    in_str: *mut core::ffi::c_char,
    oidpushcb: *mut c_void,
    in_arg: *mut c_void
) => sift_table_pg_collect_addresses);
pg_call!(utility_next(
    plannedstmt: *mut PlannedStmt,
    in_str: *mut core::ffi::c_char,
    paramlistinfo: *mut ParamListInfoData,
    queryenvironment: *mut QueryEnvironment,
    destreceiver: *mut c_void,
    querycompletion: *mut QueryCompletion,
    in_bool: bool,
    processutilitycontext: i32
) => sift_table_pg_utility_next);
pg_call!(constraint_attr(in_str: *mut core::ffi::c_char, in_oid: u32) -> i16 => sift_table_pg_constraint_attr);
