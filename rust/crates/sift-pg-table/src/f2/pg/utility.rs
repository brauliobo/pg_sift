use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use sift_abi::handles::{BuildSnapshot, DropIndexSession, TmIndexDeleteOp};
use sift_pg_base::sys::pg::{
    GlobalVisState, HeapTupleData, LogicalDecodingContext, MinimalTupleData, ParamListInfoData, PlannedStmt,
    QueryCompletion, QueryEnvironment, SysScanDescData, XLogRecordBuffer,
};

unsafe extern "C" {
    fn detoast_external_attr(attr: *mut sift_abi::handles::Varlena) -> *mut sift_abi::handles::Varlena;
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
}

pg_try! {
    end_scan(sysscandesc: *mut SysScanDescData) => sift_pg_base::pg::externs::systable_endscan(sysscandesc);
    detoast_external(in_datum: usize) -> usize => detoast_external_attr(in_datum as *mut sift_abi::handles::Varlena) as usize;
    form_tuple(in_descriptor: *mut sift_abi::PgTupleDesc, in_values: *mut u64, in_nulls: *mut bool) -> *mut HeapTupleData => heap_form_tuple(in_descriptor, in_values, in_nulls);
    deform_tuple(in_descriptor: *mut sift_abi::PgTupleDesc, in_tuple: *mut HeapTupleData, in_values: *mut u64, in_nulls: *mut bool) => heap_deform_tuple(in_tuple, in_descriptor, in_values, in_nulls);
    identity_attrs(in_relation: *mut sift_abi::HostRel) -> *mut sift_abi::PgBitmapset => sift_pg_sys::pg::RelationGetIndexAttrBitmap(in_relation.cast(), sift_pg_sys::pg::IndexAttrBitmapKind::INDEX_ATTR_BITMAP_IDENTITY_KEY).cast();
    names_array(in_values: *mut u64, in_number: i32) -> usize => sift_pg_base::pg::externs::construct_array_builtin(in_values.cast(), in_number, sift_abi::pg::TEXTOID) as usize;
}
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_index_delete_info(in_relation: *mut sift_abi::HostRel, tm_indexdeleteop: *mut TmIndexDeleteOp, out_visibility: *mut *mut GlobalVisState, out_count: *mut i32);
}
pg_try! {
    delete_policy(in_str: *const core::ffi::c_char, in_str2: *const core::ffi::c_char, in_oid: u32) => crate::am::dml_leaves::delete_policy(in_str, in_str2, in_oid);
    read_policies(in_str: *const core::ffi::c_char, rebindpushcb: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u8), in_arg: *mut c_void) => {
        crate::am::dml_leaves::read_policies(in_str, rebindpushcb, in_arg);
    };
    rebind_policy(in_str: *const core::ffi::c_char, in_oid: u32, in_oid2: u32) => crate::am::dml_leaves::rebind_policy(in_str, in_oid, in_oid2);
}
#[derive(Debug, Default)]
pub struct ConfigNext {
    pub tuple: *mut HeapTupleData,
    pub name: *mut core::ffi::c_char,
    pub value: *mut core::ffi::c_char,
}
#[derive(Debug, Default)]
pub struct SlotAttrs {
    pub natts: i32,
    pub values: *mut usize,
    pub nulls: *mut bool,
    pub desc: *mut sift_abi::PgTupleDesc,
}
#[derive(Debug, Default)]
pub struct MinimalTuple {
    pub ok: bool,
    pub tuple: *mut MinimalTupleData,
}
#[inline]
pub fn config_scan(
    in_relation: *mut sift_abi::HostRel,
    in_oid: u32,
    in_bool: bool,
) -> Result<*mut SysScanDescData, SiftError> {
    let idx = sift_pg_base::pg::pg_try_call(|| unsafe {
        let ix = sift_pg_sys::pg::RelationGetIndexList(in_relation.cast());
        let idx = sift_pg_base::pg::borrow::PgOidList::from_raw(ix).get(0).unwrap_or(0);
        sift_pg_sys::pg::list_free(ix);
        idx
    })?;
    if !in_bool && idx == 0 {
        return Err(SiftError::invariant("sift.table_option_values has no index"));
    }
    sift_pg_base::pg::pg_try_call(|| unsafe {
        let mut k = core::mem::MaybeUninit::<sift_pg_sys::pg::ScanKeyData>::zeroed();
        sift_pg_sys::pg::ScanKeyInit(
            k.as_mut_ptr(),
            1,
            sift_pg_sys::pg::BTEqualStrategyNumber as u16,
            sift_pg_sys::pg::F_OIDEQ,
            in_oid as usize,
        );
        sift_pg_sys::pg::systable_beginscan(in_relation.cast(), idx, idx != 0, core::ptr::null_mut(), 1, k.as_mut_ptr())
    })
}
pg_try! {
    config_next(in_relation: *mut sift_abi::HostRel, sysscandesc: *mut SysScanDescData) -> ConfigNext => {
        let tup = sift_pg_sys::pg::systable_getnext(sysscandesc);
        if tup.is_null() {
            ConfigNext::default()
        } else {
            let d = (*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att;
            let mut nl = false;
            let name = sift_pg_sys::pg::text_to_cstring(sift_pg_sys::pg::pg_detoast_datum_packed(
                sift_pg_sys::pg::heap_getattr(tup, 2, d, &mut nl) as *mut sift_pg_sys::pg::varlena,
            ));
            let value = sift_pg_sys::pg::text_to_cstring(sift_pg_sys::pg::pg_detoast_datum_packed(
                sift_pg_sys::pg::heap_getattr(tup, 3, d, &mut nl) as *mut sift_pg_sys::pg::varlena,
            ));
            ConfigNext { tuple: tup, name, value }
        }
    };
    slot_attrs(in_slot: *mut sift_abi::HostSlot) -> SlotAttrs => {
        let sl = in_slot.cast::<sift_pg_sys::pg::TupleTableSlot>();
        let natts = (*(*sl).tts_tupleDescriptor).natts;
        if i32::from((*sl).tts_nvalid) < natts {
            sift_pg_sys::pg::slot_getsomeattrs_int(sl, natts);
        }
        SlotAttrs {
            natts,
            values: (*sl).tts_values,
            nulls: (*sl).tts_isnull,
            desc: (*sl).tts_tupleDescriptor.cast(),
        }
    };
    minimal_tuple(in_relation: *mut sift_abi::HostRel, in_slot: *mut sift_abi::HostSlot, in_values: *mut u64) -> MinimalTuple => {
        let mut sf = false;
        let sl = in_slot.cast::<sift_pg_sys::pg::TupleTableSlot>();
        let tuple = if !in_values.is_null() {
            let d = (*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att;
            let ex = sift_pg_sys::pg::MakeSingleTupleTableSlot(d, &raw const sift_pg_sys::pg::TTSOpsVirtual);
            let n = (*d).natts as usize;
            sift_pg_base::guard::copy_opt(in_values.cast::<usize>(), (*ex).tts_values, n);
            sift_pg_base::guard::copy_opt((*sl).tts_isnull, (*ex).tts_isnull, n);
            let _ = sift_pg_sys::pg::ExecStoreVirtualTuple(ex);
            let mt = sift_pg_sys::pg::exec_fetch_slot_minimal_tuple(ex, &raw mut sf);
            sift_pg_sys::pg::ExecDropSingleTupleTableSlot(ex);
            mt
        } else {
            sift_pg_sys::pg::exec_fetch_slot_minimal_tuple(sl, &raw mut sf)
        };
        MinimalTuple { ok: sf, tuple }
    };
    delete_tuple(in_relation: *mut sift_abi::HostRel, in_tuple: *mut HeapTupleData) => {
        (crate::host::page().cat_delete)(in_relation, &raw mut (*in_tuple).t_self)
    };
    insert_option(
        in_relation: *mut sift_abi::HostRel,
        in_str: *const core::ffi::c_char,
        in_str2: *const core::ffi::c_char,
        in_oid: u32,
    ) => {
        let mut v: [u64; 3] = [
            u64::from(in_oid),
            sift_pg_sys::pg::cstring_to_text(in_str) as u64,
            sift_pg_sys::pg::cstring_to_text(in_str2) as u64,
        ];
        let mut nl = [false; 3];
        let desc = (*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att;
        let tup = heap_form_tuple(desc.cast(), v.as_mut_ptr(), nl.as_mut_ptr());
        (crate::host::page().cat_insert)(in_relation, tup);
    };
}
pg_call!(read_trigger(
    in_fc: *mut sift_abi::HostCallInfo,
    in_bool: bool
) -> ReadTrigger {
    old_id: u32,
    new_id: u32,
    updated: bool,
    tuple: *mut HeapTupleData
} => sift_table_pg_read_trigger);
#[derive(Debug, Default)]
pub struct Publication {
    pub ok: bool,
    pub published: bool,
    pub xid: u64,
}
pg_try! {
    publication(in_relation: *mut sift_abi::HostRel) -> Publication => {
        let (ok, published, xid) = crate::am::dml_leaves::publication(in_relation);
        Publication { ok, published, xid }
    };
    slot_decodes() -> bool => crate::am::dml_leaves::slot_decodes();
    log_change(in_relation: *mut sift_abi::HostRel, minimaltuple: *mut MinimalTupleData, in_tuple: *mut HeapTupleData, in_flags: u8) => {
        crate::am::dml_leaves::log_change(in_relation, minimaltuple, in_tuple, in_flags)
    };
}
#[inline]
pub fn enqueue_change(
    logicaldecodingcontext: *mut LogicalDecodingContext,
    xlogrecordbuffer: *mut XLogRecordBuffer,
    in_number: i32,
) -> Result<(), SiftError> {
    crate::am::dml_leaves::enqueue_change(logicaldecodingcontext, xlogrecordbuffer, in_number)
}
#[inline]
pub fn damaged_change(xlogrecordbuffer: *mut XLogRecordBuffer, in_number: u32) -> Result<(), SiftError> {
    crate::am::dml_leaves::damaged_change(xlogrecordbuffer, in_number)
}
pg_try! {
    text_datum(in_str: *const core::ffi::c_char) -> usize => sift_pg_sys::pg::cstring_to_text(in_str) as usize;
    option_text(in_str: *const core::ffi::c_char) -> *mut c_void => sift_pg_sys::pg::cstring_to_text(in_str).cast();
}
#[derive(Debug, Default)]
pub struct ParseInteger {
    pub ok: bool,
    pub value: i32,
    pub hint: *mut core::ffi::c_char,
}
#[derive(Debug, Default)]
pub struct PrimaryKey {
    pub attnum: i16,
    pub natts: i32,
}
#[derive(Debug, Default)]
pub struct OptionNames {
    pub names: *mut u64,
    pub count: i32,
}
#[derive(Debug, Default)]
pub struct OptionName {
    pub datum: usize,
    pub name: *mut core::ffi::c_char,
}
pg_try! {
    parse_integer(in_str: *const core::ffi::c_char, in_number: i32) -> ParseInteger => {
        let mut x = 0i32;
        let mut hm: *const core::ffi::c_char = core::ptr::null();
        let fl = match in_number {
            1 => sift_pg_sys::pg::GUC_UNIT_KB as i32,
            2 => sift_pg_sys::pg::GUC_UNIT_MB as i32,
            _ => 0,
        };
        let ok = sift_pg_sys::pg::parse_int(in_str, &raw mut x, fl, &raw mut hm);
        ParseInteger { ok, value: x, hint: hm.cast_mut() }
    };
    primary_key(in_relation: *mut sift_abi::HostRel) -> PrimaryKey => {
        let rel = in_relation.cast::<sift_pg_sys::pg::RelationData>();
        sift_pg_sys::pg::list_free(sift_pg_sys::pg::RelationGetIndexList(rel));
        let mut attnum = 0i16;
        if (*rel).rd_pkindex != 0 {
            let idx = sift_pg_sys::pg::index_open((*rel).rd_pkindex, sift_pg_sys::pg::AccessShareLock as i32);
            attnum = *(*(*idx).rd_index).indkey.values.as_ptr();
            sift_pg_sys::pg::index_close(idx, sift_pg_sys::pg::AccessShareLock as i32);
        }
        PrimaryKey { attnum, natts: (*(*rel).rd_att).natts }
    };
    option_names(in_fc: *mut sift_abi::HostCallInfo, in_relation: *mut sift_abi::HostRel) -> OptionNames => {
        let mut ns: *mut usize = core::ptr::null_mut();
        let mut n = 0i32;
        sift_pg_base::pg::server::InitMaterializedSRF(in_fc, 0);
        let ops = super::catalog::sift_tbl_ops(in_relation);
        let arr_datum = if !ops.is_null() && let Some(f) = (*ops).option_names { f() } else { 0 };
        let arr = sift_pg_sys::pg::pg_detoast_datum(arr_datum as *mut sift_pg_sys::pg::varlena).cast();
        sift_pg_sys::pg::deconstruct_array_builtin(arr, sift_abi::pg::TEXTOID, &raw mut ns, core::ptr::null_mut(), &raw mut n);
        OptionNames { names: ns.cast(), count: n }
    };
    option_name(in_values: *mut u64, in_number: i32) -> OptionName => {
        let d = *in_values.add(in_number as usize) as usize;
        let name = sift_pg_sys::pg::text_to_cstring(sift_pg_sys::pg::pg_detoast_datum_packed(
            d as *mut sift_pg_sys::pg::varlena,
        ));
        OptionName { datum: d, name }
    };
}
pg_call!(removable(globalvisstate: *mut GlobalVisState, in_xid: u32) -> bool => sift_table_pg_removable);
pg_call!(pack_context() -> *mut sift_abi::HostMemCtx => sift_table_pg_pack_context);
#[derive(Debug, Default)]
pub struct IndexDeleteInfo {
    pub visibility: *mut GlobalVisState,
    pub count: i32,
    pub bottomup: bool,
    pub space: i32,
}
#[inline]
pub fn index_delete_info(
    in_relation: &sift_abi::HostRel,
    state: &mut TmIndexDeleteOp,
) -> Result<IndexDeleteInfo, SiftError> {
    let mut output = IndexDeleteInfo::default();
    unsafe {
        sift_table_pg_index_delete_info(in_relation.as_ptr(), state, &mut output.visibility, &mut output.count);
        let layout = sift_pg_base::sys::pg_layout();
        output.bottomup = crate::types::rd_at(core::ptr::from_ref(state), layout.del_bottomup);
        output.space = crate::types::rd_at(core::ptr::from_ref(state), layout.del_space);
    }
    Ok(output)
}
pg_call!(reindex_ready(in_oid: u32, in_xid: u32) -> bool => sift_table_pg_reindex_ready);
#[derive(Debug, Default)]
pub struct ValidationBuild {
    pub build: *mut BuildSnapshot,
    pub context: *mut sift_abi::HostMemCtx,
}
pg_try! {
    validation_build() -> ValidationBuild => {
        let (build, context) = crate::am::dml_leaves::validation_build();
        ValidationBuild { build, context }
    };
    validation_begin(in_relation: *mut sift_abi::HostRel) => crate::am::dml_leaves::validation_begin(in_relation);
    validation_end(in_relation: *mut sift_abi::HostRel, buildsnapshot: *mut BuildSnapshot) -> *mut sift_abi::HostSnap => {
        crate::am::dml_leaves::validation_end(in_relation, buildsnapshot)
    };
    drop_session(in_relation: *mut sift_abi::HostRel, dropindexsession: *mut DropIndexSession, in_list: *mut sift_abi::PgList, in_oid: u32) => {
        crate::am::dml_leaves::drop_session(in_relation, dropindexsession, in_list, in_oid)
    };
    utility_next(
        plannedstmt: *mut PlannedStmt,
        in_str: *const core::ffi::c_char,
        paramlistinfo: *mut ParamListInfoData,
        queryenvironment: *mut QueryEnvironment,
        destreceiver: *mut c_void,
        querycompletion: *mut QueryCompletion,
        in_bool: bool,
        processutilitycontext: i32,
    ) => {
        let cx = sift_pg_sys::pg::ProcessUtilityContext(processutilitycontext as u32);
        crate::am::dml_pg::tbl_utility_next(
            plannedstmt,
            in_str,
            in_bool,
            cx,
            paramlistinfo,
            queryenvironment,
            destreceiver.cast(),
            querycompletion,
        )
    };
}
#[inline]
pub fn collect_addresses(
    in_str: *const core::ffi::c_char,
    oidpushcb: unsafe extern "C" fn(*mut c_void, u32),
    in_arg: *mut c_void,
) -> Result<(), SiftError> {
    crate::am::dml_leaves::collect_addresses(in_str, oidpushcb, in_arg)
}
pg_call!(constraint_attr(in_str: *const core::ffi::c_char, in_oid: u32) -> i16 => sift_table_pg_constraint_attr);
