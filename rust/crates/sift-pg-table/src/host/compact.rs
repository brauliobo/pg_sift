//! Calls from the table code into the compact layer.

use crate::types::{
    CSiftCompactBatch, CSiftCompactCut, CSiftCompactGroup, CSiftCompactPolicy, CSiftCompactResult,
    CSiftMaintWindow, CSiftPartitionEntry,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, HostRel};

host_table! {
compact CompactHost;
rs_unsafe fn sift_col_meta_note_ok(rel: *mut HostRel, job: c_int, start: i64, is_flush: bool);
rs_unsafe fn sift_compact_batch_begin(b: *mut CSiftCompactBatch, version: u64);
rs_unsafe fn sift_compact_batch_end(b: *mut CSiftCompactBatch);
rs_unsafe fn sift_compact_batch_publish(b: *mut CSiftCompactBatch) -> Result<bool, sift_host::SiftError>;
c_unsafe fn sift_compact_plan_rewrites_cut(
    parts: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    nparts: c_int,
    before: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    nbefore: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup;
c_unsafe fn sift_epoch_parse(
    spec: *const c_char,
    kind: *mut u32,
    mult: *mut u32,
) -> *const c_char;
c_unsafe fn sift_f2_compact_policy(rel: *mut HostRel) -> CSiftCompactPolicy;
c_unsafe fn sift_f2_fold_due(
    rel: *mut HostRel,
    anchor: crate::cd::xlog::CSiftColDeltaAnchor,
    bytes: u64,
) -> bool;
c_unsafe fn sift_f2_maint_request_tier(
    rel: *mut HostRel,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool;
rs_unsafe fn sift_f2_scope_refresh(rel: *mut HostRel) -> c_int;
c_unsafe fn sift_f2_vac_can_rewrite(output: u64, nparts: c_int) -> bool;
c_unsafe fn sift_f2_vac_compact_group(
    rel: *mut HostRel,
    spec: *const sift_pg_base::abi::sift_types::CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    gens: *const u64,
    ngens: c_int,
    action: c_int,
    keep_level: bool,
    keep_dead: bool,
    scoped: bool,
    horizon: u64,
    cut: CSiftCompactCut,
    cx: *mut HostMemCtx,
    res: *mut CSiftCompactResult,
    progress: *mut bool,
) -> bool;
c_unsafe fn sift_f2_vac_output_budget() -> u64;
rs_unsafe fn sift_f2_vac_settle_or_seal_parts(
    rel: *mut HostRel,
    cand: *const CSiftPartitionEntry,
    all: bool,
    gens: *const u64,
    ngens: c_int,
    settle_dv: bool,
    dv_horizon: u64,
    seal_hc: *mut c_void,
    prechecked: *const c_void,
    nprechecked: c_int,
);
rs_unsafe fn sift_f2_vac_stage_chunk(
    batch: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
) -> Result<u64, sift_host::SiftError>;
rs_unsafe fn sift_f2s_bridge_needed(rel: *mut HostRel) -> bool;
rs_unsafe fn sift_f2s_bridge_prune(rel: *mut HostRel);
c_unsafe fn sift_maint_window(rel: *mut HostRel, window: *mut CSiftMaintWindow) -> bool;
rs_unsafe fn sift_manifest_read_parts(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
) -> *mut sift_pg_base::abi::sift_types::CSiftPartDesc;
}
