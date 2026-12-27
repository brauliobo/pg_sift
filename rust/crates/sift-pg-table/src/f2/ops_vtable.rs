//! Format 2 table `SiftTableFormatOps` vtable static moved from
//! `src/host_pg/table_f2_pg.c` into Rust so its 11 Rust callbacks need not be
//! `#[unsafe(no_mangle)]`.

use core::ffi::{c_char, c_void};

unsafe extern "C" {
    static sift_tbl_v2_methods: c_void;
    fn sift_tbl_f2_fetch_filter_page_in_scope(
        fetch: *mut c_void,
        snap: *mut c_void,
        vblock: u32,
        bits: *mut u64,
    ) -> i32;
    fn sift_tbl_f2_fetch_order_in_scope(fetch: *mut c_void, tid: *const c_void) -> u64;
    fn sift_tbl_v2_check_diagnostic_c(ck: *mut c_void, rel: *mut c_void);
}

#[repr(C)]
#[derive(Debug)]
pub struct F2TableFormatOpsC {
    pub format_major: u16,
    pub name: *const c_char,
    pub tam: *const c_void,
    pub stages_rows: bool,
    pub fns: [*const c_void; 16],
}
unsafe impl Sync for F2TableFormatOpsC {}

#[unsafe(no_mangle)]
pub static sift_tbl_v2_ops: F2TableFormatOpsC = F2TableFormatOpsC {
    format_major: 2,
    name: c"v2".as_ptr(),
    tam: (&raw const sift_tbl_v2_methods).cast(),
    stages_rows: true,
    fns: [
        crate::f2::api_slot_vac::sift_f2_slot_getattr_single as *const c_void,
        crate::am::opts_orch::sift_tbl_f2_option_check_set as *const c_void,
        crate::f2::api_aux::sift_tbl_f2_options_unapplied_c as *const c_void,
        crate::row::cost_opts::sift_tbl_f2_option_known as *const c_void,
        crate::am::opts_leaf::sift_tbl_f2_option_names_array as *const c_void,
        crate::am::opts_orch::sift_tbl_f2_option_default as *const c_void,
        crate::f2::api_aux::sift_tbl_f2_ddl_before as *const c_void,
        crate::f2::api_aux::sift_tbl_f2_ddl_after as *const c_void,
        crate::f2::api_aux::sift_tbl_f2_paths_changed as *const c_void,
        crate::f2::api_aux::sift_tbl_f2_paths_check as *const c_void,
        sift_tbl_f2_fetch_filter_page_in_scope as *const c_void,
        sift_tbl_f2_fetch_order_in_scope as *const c_void,
        crate::f2::api_aux::sift_tbl_f2_nvblocks as *const c_void,
        crate::f2::api_aux::sift_tbl_f2_row_ends_c as *const c_void,
        sift_tbl_v2_check_diagnostic_c as *const c_void,
        crate::am::vm_clear_orphan::sift_tbl_vm_orphan_dropping as *const c_void,
    ],
};
