use core::ffi::c_char;
use sift_abi::handles::{AlterTableStmt, IndexFetchTableData, SiftCheck, TableAmRoutine};
use sift_abi::{HostRel, HostSlot, HostSnap, PgNode};
use sift_pg_core::sys::root::col::abi::ItemPointerData;

unsafe extern "C" {
    static sift_tbl_v2_methods: TableAmRoutine;
    fn sift_tbl_f2_fetch_filter_page_in_scope(
        fetch: *mut IndexFetchTableData,
        snap: *mut HostSnap,
        vblock: u32,
        bits: *mut u64,
    ) -> i32;
    fn sift_tbl_f2_fetch_order_in_scope(
        fetch: *mut IndexFetchTableData,
        tid: *const ItemPointerData,
    ) -> u64;
    fn sift_tbl_v2_check_diagnostic_c(ck: *mut SiftCheck, rel: *mut HostRel);
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftTableFormatOps {
    pub format_major: u16,
    pub name: *const c_char,
    pub tam: *const TableAmRoutine,
    pub stages_rows: bool,
    pub slot_getattr_single: Option<unsafe extern "C" fn(*mut HostSlot, i32, *mut bool) -> usize>,
    pub option_check_set: Option<
        unsafe extern "C" fn(
            *mut HostRel,
            *const c_char,
            *const c_char,
            *mut *const c_char,
        ) -> bool,
    >,
    pub options_unapplied: Option<unsafe extern "C" fn(*mut HostRel) -> bool>,
    pub option_known: Option<unsafe extern "C" fn(*const c_char) -> bool>,
    pub option_names: Option<unsafe extern "C" fn() -> usize>,
    pub option_default:
        Option<unsafe extern "C" fn(*const c_char, *mut *const c_char) -> *mut c_char>,
    pub ddl_before: Option<unsafe extern "C" fn(*mut HostRel, *mut AlterTableStmt)>,
    pub ddl_after: Option<unsafe extern "C" fn(*mut HostRel, *mut PgNode)>,
    pub paths_changed: Option<unsafe extern "C" fn(*mut HostRel)>,
    pub paths_check: Option<unsafe extern "C" fn(*mut HostRel, i16, *const c_char)>,
    pub filter_page:
        Option<unsafe extern "C" fn(*mut IndexFetchTableData, *mut HostSnap, u32, *mut u64) -> i32>,
    pub fetch_order:
        Option<unsafe extern "C" fn(*mut IndexFetchTableData, *const ItemPointerData) -> u64>,
    pub nvblocks: Option<unsafe extern "C" fn(*mut HostRel) -> u64>,
    pub row_ends: Option<
        unsafe extern "C" fn(*mut HostRel, u64, *mut u32, *mut u32, *mut u32, *mut u32) -> bool,
    >,
    pub check: Option<unsafe extern "C" fn(*mut SiftCheck, *mut HostRel)>,
    pub dropping: Option<unsafe extern "C" fn(u32)>,
}
unsafe impl Sync for SiftTableFormatOps {}

#[unsafe(no_mangle)]
pub static sift_tbl_v2_ops: SiftTableFormatOps = SiftTableFormatOps {
    format_major: 2,
    name: c"v2".as_ptr(),
    tam: (&raw const sift_tbl_v2_methods),
    stages_rows: true,
    slot_getattr_single: Some(crate::f2::api_slot_vac::sift_f2_slot_getattr_single),
    option_check_set: Some(crate::am::opts_orch::sift_tbl_f2_option_check_set),
    options_unapplied: Some(crate::f2::api_ddl::sift_tbl_f2_options_unapplied_c),
    option_known: Some(crate::row::cost_opts::sift_tbl_f2_option_known),
    option_names: Some(crate::am::opts::sift_tbl_f2_option_names_array),
    option_default: Some(crate::am::opts_orch::sift_tbl_f2_option_default),
    ddl_before: Some(crate::f2::api_ddl::sift_tbl_f2_ddl_before),
    ddl_after: Some(crate::f2::api_ddl::sift_tbl_f2_ddl_after),
    paths_changed: Some(crate::f2::api_ddl::sift_tbl_f2_paths_changed),
    paths_check: Some(crate::f2::api_ddl::sift_tbl_f2_paths_check),
    filter_page: Some(sift_tbl_f2_fetch_filter_page_in_scope),
    fetch_order: Some(sift_tbl_f2_fetch_order_in_scope),
    nvblocks: Some(crate::f2::api_ddl::sift_tbl_f2_nvblocks),
    row_ends: Some(crate::f2::api_ddl::sift_tbl_f2_row_ends_c),
    check: Some(sift_tbl_v2_check_diagnostic_c),
    dropping: Some(crate::am::vm_clear_orphan::sift_tbl_vm_orphan_dropping),
};
