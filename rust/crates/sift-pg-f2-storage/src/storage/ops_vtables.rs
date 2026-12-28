//! Format 2 storage C-ABI vtable statics (`SiftInspectOps`, `SiftF2HostOps`,
//! `SiftColJournalOps`) moved from `src/host_pg/` into Rust so their callback
//! implementations need not be `#[unsafe(no_mangle)]`.

use crate::manifest::rt::inspect::{CInspectRelation, CInspectSpace, CManifestMaintainResult};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::{PartRow, StatusRow};

#[repr(C)]
#[derive(Debug)]
pub struct F2InspectOpsC {
    pub space: unsafe extern "C" fn(*const CInspectRelation, *mut CInspectSpace),
    pub parts: unsafe extern "C" fn(*mut PartRow, *mut HostRel),
    pub status: unsafe extern "C" fn(*mut StatusRow, *const CInspectRelation, *const CInspectSpace),
    pub maintain: unsafe extern "C" fn(*const CInspectRelation, *mut CManifestMaintainResult, bool),
    pub progress_total: unsafe extern "C" fn(*mut HostRel, bool) -> i64,
    pub quarantine_mark: unsafe extern "C" fn(*mut HostRel, bool, c_int, *const c_char),
    pub quarantine_flags: Option<unsafe extern "C" fn(*mut HostRel) -> u32>,
    pub maintain_with_promote: bool,
    pub quarantine_on_write: bool,
    pub long_words: Option<unsafe extern "C" fn(*mut HostRel) -> bool>,
    pub l0_backlog_due: unsafe extern "C" fn(*mut HostRel) -> bool,
    pub format_note: [*const c_char; 6],
}
unsafe impl Sync for F2InspectOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_inspect_ops: F2InspectOpsC = F2InspectOpsC {
    space: crate::manifest::rt::inspect::sift_rs_f2_space,
    parts: crate::manifest::rt::inspect::sift_rs_f2_parts,
    status: crate::manifest::rt::inspect_ops::sift_rs_f2_fill,
    maintain: crate::manifest::rt::inspect_ops::sift_rs_f2_maintain,
    progress_total: crate::manifest::rt::inspect_ops::sift_rs_f2_progress_total,
    quarantine_mark: crate::manifest::rt::inspect_ops::sift_rs_f2_quarantine_mark,
    quarantine_flags: None,
    maintain_with_promote: true,
    quarantine_on_write: true,
    long_words: None,
    l0_backlog_due: crate::manifest::rt::inspect::sift_f2_l0_backlog_due,
    format_note: [ptr::null(); 6],
};

use crate::storage::col_delta::host_fb;
use sift_pg_table::leaf::CSiftF2HostOps;
#[unsafe(no_mangle)]
pub static sift_col_host_ops: CSiftF2HostOps = CSiftF2HostOps {
    host_kind: 0,
    am_kind: 2,
    base_compat_flags: 0,
    hot_tier: true,
    build_col_map: None,
    reclaim_dead_blobs: None,
    release_wide_ref: None,
    on_vacuum_dead_tids: None,
    filter_granule_vis: Some(host_fb::sift_rs_cd_host_filter_vis),
    needs_heap_vet: Some(host_fb::sift_rs_cd_host_needs_vet),
    read_wide_blob: None,
    spill_wide_blobs: None,
    on_stage_written: None,
    load_options: host_fb::sift_rs_cd_host_load_options,
    build_col_remap: None,
    reset_shred_keys: host_fb::sift_rs_cd_host_reset_shred,
    key_leaf: Some(host_fb::sift_rs_cd_host_key_leaf),
};

use sift_pg_col::scope::journal::SiftColJournalOps;
#[unsafe(no_mangle)]
pub static sift_f2_journal_ops: SiftColJournalOps = SiftColJournalOps {
    accepts_auto_key: true,
    ready: Some(crate::storage::root::journal::ops::sift_f2_journal_ready),
    on: crate::storage::root::journal::ops::sift_f2_journal_on,
    take: crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_take,
    vouches: crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_vouches,
    inserted_rows: crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_inserted_rows,
    changed: crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_changed,
    unchanged: Some(crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_unchanged),
    state: crate::storage::root::journal::ops::sift_f2s3_jrnl_ops_state,
    alter: crate::storage::root::plan::connect::sift_f2_connect_alter,
    fill: sift_pg_col::am::connection_api::sift_conn_fill_none,
};
