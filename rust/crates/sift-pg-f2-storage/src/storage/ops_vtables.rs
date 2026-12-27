//! Format 2 storage C-ABI vtable statics (`SiftInspectOps`, `SiftF2HostOps`,
//! `SiftColJournalOps`) moved from `src/host_pg/` into Rust so their callback
//! implementations need not be `#[unsafe(no_mangle)]`.

use core::ffi::{c_char, c_void};
use core::ptr;

#[repr(C)]
#[derive(Debug)]
pub struct F2InspectOpsC {
    pub space: *const c_void,
    pub parts: *const c_void,
    pub status: *const c_void,
    pub maintain: *const c_void,
    pub progress_total: *const c_void,
    pub quarantine_mark: *const c_void,
    pub quarantine_flags: *const c_void,
    pub maintain_with_promote: bool,
    pub quarantine_on_write: bool,
    pub long_words: *const c_void,
    pub l0_backlog_due: *const c_void,
    pub format_note: [*const c_char; 6],
}
unsafe impl Sync for F2InspectOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_inspect_ops: F2InspectOpsC = F2InspectOpsC {
    space: crate::manifest::rt::inspect::sift_rs_f2_space as *const c_void,
    parts: crate::manifest::rt::inspect::sift_rs_f2_parts as *const c_void,
    status: crate::manifest::rt::inspect_ops::sift_rs_f2_fill as *const c_void,
    maintain: crate::manifest::rt::inspect_ops::sift_rs_f2_maintain as *const c_void,
    progress_total: crate::manifest::rt::inspect_ops::sift_rs_f2_progress_total as *const c_void,
    quarantine_mark: crate::manifest::rt::inspect_ops::sift_rs_f2_quarantine_mark as *const c_void,
    quarantine_flags: ptr::null(),
    maintain_with_promote: true,
    quarantine_on_write: true,
    long_words: ptr::null(),
    l0_backlog_due: crate::manifest::rt::inspect::sift_f2_l0_backlog_due as *const c_void,
    format_note: [ptr::null(); 6],
};

#[repr(C)]
#[derive(Debug)]
pub struct F2HostOpsC {
    pub host_kind: u32,
    pub am_kind: u32,
    pub base_compat_flags: u64,
    pub hot_tier: bool,
    pub fns: [*const c_void; 13],
}
unsafe impl Sync for F2HostOpsC {}

#[unsafe(no_mangle)]
pub static sift_col_host_ops: F2HostOpsC = F2HostOpsC {
    host_kind: 0, // SIFT_F2_HOST_INDEX
    am_kind: 2,   // SIFT_AM_COL
    base_compat_flags: 0,
    hot_tier: true,
    fns: [
        ptr::null(), // build_col_map
        ptr::null(), // reclaim_dead_blobs
        ptr::null(), // release_wide_ref
        ptr::null(), // on_vacuum_dead_tids
        crate::storage::col_delta::host_fb::sift_rs_cd_host_filter_vis as *const c_void,
        crate::storage::col_delta::host_fb::sift_rs_cd_host_needs_vet as *const c_void,
        ptr::null(), // read_wide_blob
        ptr::null(), // spill_wide_blobs
        ptr::null(), // on_stage_written
        crate::storage::col_delta::host_fb::sift_rs_cd_host_load_options as *const c_void,
        ptr::null(), // build_col_remap
        crate::storage::col_delta::host_fb::sift_rs_cd_host_reset_shred as *const c_void,
        crate::storage::col_delta::host_fb::sift_rs_cd_host_key_leaf as *const c_void,
    ],
};

#[repr(C)]
#[derive(Debug)]
pub struct F2ColJournalOpsC {
    pub accepts_auto_key: bool,
    pub fns: [*const c_void; 10],
}
unsafe impl Sync for F2ColJournalOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_journal_ops: F2ColJournalOpsC = F2ColJournalOpsC {
    accepts_auto_key: true,
    fns: [
        crate::storage::root::journal::ops::sift_f2_journal_ready as *const c_void,
        crate::storage::root::journal::ops::sift_f2_journal_on as *const c_void,
        crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_take as *const c_void,
        crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_vouches as *const c_void,
        crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_inserted_rows as *const c_void,
        crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_changed as *const c_void,
        crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_unchanged as *const c_void,
        crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_state as *const c_void,
        crate::storage::root::plan::connect::sift_f2_connect_alter as *const c_void,
        sift_pg_col::am::connection_api::sift_conn_fill_none as *const c_void,
    ],
};
