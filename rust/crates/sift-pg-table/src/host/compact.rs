//! Calls from the table code into the compact layer.

#[cfg(feature = "host-pg")]
use crate::types::{
    CGranuleDesc, CSiftCompactBatch, CSiftCompactCut, CSiftCompactGroup, CSiftCompactPolicy,
    CSiftCompactResult, CSiftMaintWindow, CSiftPart, CSiftPartitionEntry,
};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;

use super::host;

host_table! {
compact CompactHost;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_meta_note_ok(
    rel: *mut c_void,
    job: c_int,
    start: i64,
    is_flush: bool,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_compact_batch_begin(b: *mut CSiftCompactBatch, version: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_compact_batch_end(b: *mut CSiftCompactBatch);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_compact_batch_publish(b: *mut CSiftCompactBatch) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_compact_plan_rewrites_cut(
    parts: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    nparts: c_int,
    before: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    nbefore: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_epoch_parse(
    spec: *const c_char,
    kind: *mut u32,
    mult: *mut u32,
) -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_compact_policy(rel: *mut c_void) -> CSiftCompactPolicy;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_fold_due(
    rel: *mut c_void,
    anchor: crate::cd::xlog::CSiftColDeltaAnchor,
    bytes: u64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_maint_request_tier(
    rel: *mut c_void,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_scope_refresh(rel: *mut c_void) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_vac_can_rewrite(output: u64, nparts: c_int) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_vac_compact_group(
    rel: *mut c_void,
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
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_vac_output_budget() -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_vac_settle_or_seal_parts(
    rel: *mut c_void,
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
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_vac_stage_chunk(
    batch: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2s_bridge_needed(rel: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2s_bridge_prune(rel: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_window(
    rel: *mut c_void,
    window: *mut CSiftMaintWindow,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_manifest_new_gen(rel: *mut c_void, n: u32) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
) -> *mut sift_pg_base::abi::sift_types::CSiftPartDesc;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_part_granule_dir(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> *mut CGranuleDesc;
}
