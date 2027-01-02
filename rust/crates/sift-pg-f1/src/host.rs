#[cfg(feature = "host-pg")]
use crate::{
    root::{SiftClusterZoneC, SiftLeafClustC},
    seg::points_read::CachedPoints,
    store::types::CSiftExtent,
};
use core::ffi::CStr;
#[cfg(feature = "host-pg")]
use core::{cell::Cell, ffi::c_void, mem::MaybeUninit};
#[cfg(feature = "host-pg")]
use sift_abi::handles::{SiftAggBq, SiftCheck, SiftTextQual};
#[cfg(feature = "host-pg")]
use sift_f1_store::abi_bm_abi_types::SiftMemTrackerC;
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::{
    pg::borrow::{PgListRef, PgRef},
    sys::pg::{FormData_pg_attribute, OpExpr},
};
use std::sync::OnceLock;
#[cfg(feature = "host-pg")]
use {
    sift_abi::{HostMaintOps, HostMemCtx, HostRel, HostSnap, HostWriteTarget, PgTupleDesc},
    sift_pg_agg_exec::abi::spec::{CSiftAggExt, CSiftAggSpec, CSiftAggXElem},
    sift_pg_base::abi::{
        engine::*,
        sift_types::{CSiftCatalog, SiftColDef},
    },
    sift_pg_col::host::types::*,
    sift_pg_core::sys::common::CFullTransactionId,
};
/// One row of the table of reasons why a query is not accelerated.
#[derive(Copy, Clone, Debug)]
pub struct RefusalRow {
    pub slug: &'static CStr,
    pub text: &'static CStr,
    pub action: &'static CStr,
    pub limit: bool,
}
static HOST: OnceLock<&'static F1Host> = OnceLock::new();
pub fn register_host(table: &'static F1Host) {
    HOST.get_or_init(|| table);
}
#[inline]
fn host() -> &'static F1Host {
    match HOST.get() {
        Some(table) => table,
        None => sift_pg_base::host_unregistered("F1Host"),
    }
}
sift_pg_base::host_table! {
F1Host;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_class(typid: u32) -> i32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_scope_key_code(typid: u32, d: usize) -> i64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_scope_key_datum(typid: u32, code: i64) -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_spec_cubeable(spec: &CSiftAggSpec) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_bq_text<'a>(bq: Option<&'a SiftAggBq>, next: &mut i32, attno: &mut i16) -> Option<&'a SiftTextQual>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_elem_leaf_pred(el: &CSiftAggXElem, eq: PgRef<'_, OpExpr>, p: &mut SiftColPredC, v: &mut SiftColValueC) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_ext_required_elems<'a>(x: &'a CSiftAggExt, calls: &mut bool) -> PgListRef<'a, OpExpr>;
#[cfg(feature = "host-pg")]
c_safe fn sift_col_key_numeric(scale: i32, key: i64) -> usize;
rs_safe fn sift_agg_refusal_row(i: i32) -> Option<RefusalRow>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_rs_mops_promote_locked(ops: &sift_abi::HostMaintOps, index: &HostRel, seal_active: bool, propagate: bool) -> Result<i32, SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_quarantined(index: *mut HostRel) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_maint_inputs(index: &HostRel, segs: &[CSiftSegEntry]) -> CSiftMaintInputs;
#[cfg(feature = "host-pg")]
rs_safe fn sift_mops_of(index: &HostRel) -> Option<&'static HostMaintOps>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_mops_rewrite_ex(ops: &HostMaintOps, index: &HostRel, promoted: &mut i32) -> i32;
#[cfg(feature = "host-pg")]
rs_safe fn sift_mops_make_room(ops: &HostMaintOps, index: &HostRel) -> Result<bool, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_json_float_int(ty: u32, f: f64) -> (u32, usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_known_out(index: *mut HostRel) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_keymap_type(typid: u32) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn scope_upper_paths(
    scope: &'static sift_abi::handles::SiftScopeOps,
    query: sift_pg_base::pg::planning::Planning<'_>,
    input: Option<PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>>,
    output: Option<PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>>,
    extra: Option<PgRef<'_, sift_abi::PgGroupPathExtra>>,
) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_member_hash_bytes(s: &[u8]) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_keymap_column_refusal(typid: u32, collation: u32) -> Option<&'static CStr>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_keymap_batch_codes(m: &mut CSiftKeyMap, dict: &SiftCDictC, codes: &[i64], nulls: Option<&[u64]>, output: &mut [i64]) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_keymap_hold(m: &mut CSiftKeyMap);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_keymap_member_hash(m: &CSiftKeyMap, code: i64) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_keymap_release(m: &mut CSiftKeyMap);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_member_hash(typid: u32, d: usize) -> u64;
#[cfg(feature = "host-pg")]
rs_safe fn sift_unnest_float_int(bits: i32, f: f64) -> Option<i64>;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_limit_bytes() -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cache_register(kind: &'static CCacheKind);
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_scan_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_tick() -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_used_in_xact(tick: u64) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_rs_r3_cache_commit() -> Result<bool, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_rs_r3_cache_room(need: usize) -> Result<bool, SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_subxact_callback(fn_ptr: Option<unsafe extern "C" fn(i32, u32, u32, *mut c_void)>);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_xact_callback(fn_ptr: Option<unsafe extern "C" fn(i32, *mut c_void)>) -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_xact_touch();
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_catalog() -> CSiftCatalog;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mem_delete_release(cx: *mut HostMemCtx);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_inspect_lock_busy(tag: *const u8, mode: i32) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_in_backoff(meta: *const u8) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_stats_share(s: i32, n: i64);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_scope_specs_present(idx: &HostRel) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_errctx_pop(ctx: &mut CErrCtx);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_errctx_push(ctx: &mut CErrCtx, relid: u32);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_errctx_push_diagnostic(ctx: &mut CErrCtx, relid: u32);
#[cfg(feature = "host-pg")]
c_safe fn sift_extension_any_held() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_extension_unlock(rel: *mut HostRel);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_check_step(ck: Option<&mut SiftCheck>, segment: u64, step: unsafe extern "C" fn(*mut c_void), arg: *mut c_void) -> Result<bool, SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_extension_lock(rel: &HostRel) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_adopt(cx: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
rs_safe fn sift_cache_free(buf: UnitBuffer);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_room(need: usize) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_wt_abort(wt: &HostWriteTarget);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_horizon_removable(index: &sift_abi::HostRel, xid: CFullTransactionId) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_shm_register_before_exit(func: unsafe extern "C" fn(i32, usize), arg: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mem_init_sub(t: &mut MaybeUninit<SiftMemTrackerC>, name: &'static CStr, cx: *mut HostMemCtx, owns_cx: bool, slice_bytes: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_maint_kb() -> i32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mem_pressure(t: &mut SiftMemTrackerC, exact: bool) -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_trim_os();
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mem_used(t: &mut SiftMemTrackerC) -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_meta_resolve_major(rel: &HostRel) -> Result<u16, SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_log_maint(index: &HostRel, what: &CStr, start: i64, docs: i64, bytes: i64);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_warn_due(index: &sift_abi::HostRel, kind: i32) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sr_get(sr: &mut CStreamReader, off: u64, dst: &mut [MaybeUninit<u8>]) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sr_init(sr: &mut CStreamReader, index: &HostRel, extents: &[CSiftExtent], gen_id: u64) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sr_read_ranges(sr: &mut CStreamReader, r: &[CSrRange]) -> Result<u64, SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sr_ahead(sr: &mut CStreamReader, next: sift_pg_base::abi::engine::CSrAheadFn, arg: core::ptr::NonNull<c_void>, upto: u64);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sr_point(sr: &mut CStreamReader);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sr_release(sr: &mut CStreamReader);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sr_unlock(sr: &mut CStreamReader);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_marks_note(index: &sift_abi::HostRel, loggen: u64, instr: u64);
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_marks_take() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cwbuf_decoded_note(index: *mut HostRel, gen_id: u64, rows: u64);
#[cfg(feature = "host-pg")]
rs_safe fn sift_reads_pending(index: u32) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_scans_paid(index: &HostRel, meta: &[u8; SIFT_META_SIZE]) -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_wait_event(w: u32) -> u32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_store_immutable_extents(index: &HostRel, s: &CSiftSegEntry) -> Result<Vec<CSiftExtent>, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_rs_r3_store_orphans(index: &HostRel) -> Result<Option<crate::store::inspect::OrphanBlocks>, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_rs_r3_store_segment_blocks_since(index: &HostRel, snap: &crate::store::ops::Directory, before: &std::collections::HashSet<u64>) -> Result<Vec<u64>, SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sw_finish<'a>(sw: &'a mut CStreamWriter) -> Result<&'a mut [CSiftExtent], SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_r3_sw_write(sw: &mut CStreamWriter, data: &[u8]) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_dsm_unmap(name: &CStr, size: usize);
#[cfg(feature = "host-pg")]
rs_safe fn sift_dsm_why() -> String;
#[cfg(feature = "host-pg")]
rs_safe fn sift_api_shrink_blocked_by(shrink_blocked: u16) -> Option<&'static CStr>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_inspect_set_busy(space: &mut CApiSpace, busy: bool);
#[cfg(feature = "host-pg")]
rs_unsafe fn vis_begin(v: &mut CSiftVis, heap: &HostRel, snapshot: Option<&HostSnap>, index: Option<&HostRel>, dir_version: u32) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn vis_visible_blocks(v: &mut CSiftVis, blocks: &[u32], bits: &mut [u64]) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn vis_range_visible(v: &mut CSiftVis, lo: u32, hi: u32) -> Result<bool, SiftError>;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_unlock(index: Option<&HostRel>);
#[cfg(feature = "host-pg")]
rs_safe fn sift_maint_standby_info() -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_pacer_note_lock_yield(rel: u32);
#[cfg(feature = "host-pg")]
c_safe fn sift_vacuum_rewrite_cap() -> u64;
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_leaf_clustering(za: &mut [SiftClusterZoneC], nbad: i64, width: f64) -> SiftLeafClustC;
#[cfg(feature = "host-pg")]
c_safe fn sift_cdict_cache_budget() -> usize;
#[cfg(feature = "host-pg")]
c_safe fn sift_cdict_parsed_bytes(nbytes: usize, n: u32) -> usize;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cdict_retire(index: &HostRel, snap: &CSiftDirSnapshot);
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_bisect<'a>(seg: &'a SiftColSegmentC, col: i32) -> Option<&'a SiftCBisectC>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_bisect_find<'a>(seg: &'a SiftColSegmentC, col: i32) -> Option<&'a SiftCBisectC>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_bisect_slots<'a>(seg: &'a SiftColSegmentC, col: i32, n: u32) -> Option<&'a [Cell<BisectSlotC>]>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_dict_asked(seg: &SiftColSegmentC, col: i32) -> u32;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_dict_heavy(seg: &SiftColSegmentC, col: i32, spent: u64);
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_dict_nokeep(seg: &SiftColSegmentC, col: i32) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_dict_peek<'a>(seg: &'a SiftColSegmentC, col: i32) -> Option<&'a Cell<SiftCDictC>>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_dict_spent(seg: &SiftColSegmentC, col: i32, add: u64) -> u64;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_gordh_find<'a>(seg: &'a SiftColSegmentC, col: i32) -> Option<&'a Cell<SegGOrdHeadC>>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_gordh_grew(seg: &SiftColSegmentC, col: i32, bytes: usize);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_gordh_keep(seg: &SiftColSegmentC, col: i32, cx: *mut HostMemCtx, h: &Cell<SegGOrdHeadC>);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_head_find<'a>(index: &HostRel, entry: &CSiftSegEntry, h: &'a SiftSegHeaderDataC, mcxt: *mut HostMemCtx) -> Option<&'a SegHeadC>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_head_keep(index: &HostRel, entry: &CSiftSegEntry, cx: *mut HostMemCtx, hd: &SegHeadC, mcxt: *mut HostMemCtx);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_lens_find<'a>(seg: &'a SiftColSegmentC, unit: u32, col: i32, arena: *mut HostMemCtx) -> Option<&'a SiftCLensC>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_lens_keep(seg: &SiftColSegmentC, unit: u32, col: i32, counts: &[u32], nelems: u32);
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_pts_find<'a>(seg: &'a SiftColSegmentC) -> Option<&'a CachedPoints>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_pts_keep(seg: &SiftColSegmentC, cx: *mut HostMemCtx, p: &CachedPoints);
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_sets_find<'a>(seg: &'a SiftColSegmentC, col: i32) -> Option<&'a OpenSets<'a>>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_sets_keep(seg: &SiftColSegmentC, col: i32, cx: *mut HostMemCtx, sets: &OpenSets<'_>);
#[cfg(feature = "host-pg")]
rs_safe fn sift_cseg_zones_find<'a>(seg: &'a SiftColSegmentC, col: i32) -> Option<&'a Zones<'a>>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cseg_zones_keep(seg: &SiftColSegmentC, col: i32, cx: *mut HostMemCtx, z: &Zones<'_>);
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
rs_safe fn sift_stream_dict_count(delta: i32);
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_shred_leaf(a: &SiftColShredAdapter, attno: i32, i: i32, def: &mut SiftColDef);
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_def_typid(desc: &PgTupleDesc, def: &SiftColDef) -> u32;
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_int_datum(typid: u32, d: usize) -> Option<i64>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_leaf_store(typid: u32) -> Option<i32>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_col_numeric_scale(att: &FormData_pg_attribute) -> Option<u8>;
#[cfg(feature = "host-pg")]
c_safe fn sift_col_type_of_oid(typid: u32) -> u8;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_interrupts(a: &mut crate::store::host::StoreInterrupts, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_blocks(a: &mut crate::store::host::StoreBlocks, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_buffer(a: &mut crate::store::host::StoreBuffer, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_wal(a: &mut crate::store::host::StoreWal, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_lock(a: &mut crate::store::host::StoreLock, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_tomb(a: &mut crate::store::host::StoreTomb, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_transaction(a: &mut crate::store::host::StoreTransaction, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_callback(a: &mut crate::store::host::StoreCallback, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_report(a: &mut crate::store::host::StoreReport, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_gate(a: &mut crate::store::host::StoreGate, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_bitmap(a: &mut crate::store::host::StoreBitmap, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_catalog(a: &mut crate::store::host::StoreCatalog, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn store_pg_column(a: &mut crate::store::host::StoreColumn, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_commit() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_resync_context(cx: *mut HostMemCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_create_context_in(parent: *mut HostMemCtx, name: *const core::ffi::c_char) -> *mut HostMemCtx;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_allocset_create(parent: *mut HostMemCtx, name: *const core::ffi::c_char) -> *mut HostMemCtx;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_extension_lock(rel: *mut HostRel);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sr_init(sr: *mut CStreamReader, index: *mut HostRel, extents: *const CSiftExtent, nextents: i32, gen_id: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_get(sr: *mut CStreamReader, off: u64, len: usize, scratch: *mut c_void) -> *const c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_store_init_meta_ex(wt: *mut HostWriteTarget, k1: f32, b: f32, hash: u32, flags: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_expect(wt: *mut HostWriteTarget, bytes: u64);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sw_begin(wt: *mut HostWriteTarget, gen_id: u64) -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sw_write(sw: *mut c_void, data: *const u8, len: usize);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sw_finish(sw: *mut c_void, nextents: *mut i32) -> *mut CSiftExtent;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_wt_write_seghdr(wt: *mut HostWriteTarget, h: *const c_void, ext: *const c_void, n: u32, extra: *const c_void, extralen: u32) -> u32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_drop_object(obj: *const c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_depend(depender: *const c_void, referenced: *const c_void, dep_type: i32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_undepend(class_id: u32, object_id: u32, dep_type: i32, ref_class_id: u32, ref_object_id: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_worker_register(kind: i32, subject: *const core::ffi::c_char, main_arg: usize) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_worker_subject_db() -> *mut core::ffi::c_char;
#[cfg(feature = "host-pg")]
c_safe fn sift_worker_nap(ms: i64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_skips(index: *mut HostRel, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_maint_worker_options(rel: *mut HostRel) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_meta_peek_format_major(rel: *mut HostRel) -> u16;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_count(heap: *mut HostRel, nblocks: u32, visible: *mut u32, clean: *mut u32);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_list_lookup_format1(index: *mut HostRel);
#[cfg(feature = "host-pg")]
rs_unsafe fn agg_rel_security_ok(root: Option<PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>>, rel: Option<PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>>) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn agg_unplanned_node_may_raise(node: Option<PgRef<'_, sift_pg_base::sys::pg::Node>>) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_default_btree_opclass(type_oid: u32) -> u32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mem_assert_within(t_ptr: *mut sift_abi::HostMemTracker);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_meta_peek_format(rel: *mut HostRel) -> sift_host::engine_abi_types::CMetaPeek;
#[cfg(feature = "host-pg")]
rs_safe fn sift_scope_specs(ix: &HostRel) -> *mut sift_abi::handles::SiftScopeSpecs;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_wt_release(wt: *mut HostWriteTarget, ext: *mut c_void, n: i32);
c_unsafe fn sift_wal_snapshot_conflict(index: *mut HostRel, blk: u32, horizon: u64) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_promote_n(
    index: *mut HostRel,
    sealed: u64,
    records: u32,
    neu: *const CSiftSegEntry,
    nneu: i32,
    release: *mut CSiftExtent,
    nrelease: i32,
    what: *const core::ffi::c_char,
    start: i64,
    docs: i64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_replace_partitions(
    index: *mut HostRel,
    old: *const u64,
    nold: i32,
    neu: *const CSiftSegEntry,
    nneu: i32,
    release: *mut CSiftExtent,
    nrelease: i32,
    what: *const core::ffi::c_char,
    start: i64,
    docs: i64,
    part_first: i32,
    part_n: i32,
    part_lo: *const c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_request_worker(index: *mut HostRel, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_register_worker(index: Option<&HostRel>, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_worker_connect(
    main_arg: usize,
    errctx: Option<&mut core::mem::MaybeUninit<sift_pg_sys::pg::ErrorContextCallback>>,
) -> u32;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_stay_begin(indexoid: u32, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_worker_stay(indexoid: u32, start: i64, step: *const c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_worker_ok(index: *mut HostRel, job: i32, start: i64);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_maint_enqueue_here(req: *const c_void) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mops_open(ops: Option<&HostMaintOps>, indexoid: u32, lock: i32) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mops_open_maintain(ops: Option<&HostMaintOps>, indexoid: u32) -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_safe fn sift_mops_after_seal(ops: &HostMaintOps, index: &HostRel, allow_self_promote: bool) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mops_register(ops: Option<&'static HostMaintOps>);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mops_bulkdelete(
    ops: *const c_void,
    info: Option<&mut sift_pg_sys::pg::IndexVacuumInfo>,
    stats: *mut sift_pg_sys::pg::IndexBulkDeleteResult,
    callback: *const c_void,
    callback_state: *mut c_void,
) -> *mut sift_pg_sys::pg::IndexBulkDeleteResult;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mops_vacuumcleanup(
    ops: Option<&HostMaintOps>,
    info: Option<&mut sift_pg_sys::pg::IndexVacuumInfo>,
    stats: *mut sift_pg_sys::pg::IndexBulkDeleteResult,
) -> *mut sift_pg_sys::pg::IndexBulkDeleteResult;
#[cfg(feature = "host-pg")]
rs_safe fn sift_mops_promote(ops: &HostMaintOps, index: &HostRel, wait: bool, limit: i32) -> Result<i32, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_mops_merge_step(ops: &HostMaintOps, index: &HostRel, wait: bool) -> Result<bool, SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mops_cut_free_end(ops: Option<&HostMaintOps>, index: Option<&HostRel>);
#[cfg(feature = "host-pg")]
rs_safe fn sift_mops_rewrite(ops: &HostMaintOps, index: &HostRel) -> Result<i32, SiftError>;
#[cfg(feature = "host-pg")]
c_safe fn sift_try_open_index(indexoid: u32, lock: i32) -> *mut HostRel;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_publish(wt: *mut HostWriteTarget, chg: *const c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_pace_worker(wt: *mut HostWriteTarget);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_extent_map(
    index: *mut HostRel,
    visit: Option<unsafe extern "C" fn(*mut c_void, *const core::ffi::c_char, u64, u32, u64, bool)>,
    arg: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_leaf_path(desc: Option<&PgTupleDesc>, def: Option<&SiftColDef>) -> *mut core::ffi::c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_leaf_type(desc: Option<&PgTupleDesc>, def: Option<&SiftColDef>) -> *mut core::ffi::c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_inspect_expect(relid: u32, want: *const core::ffi::c_char, use_fn: *const core::ffi::c_char);
#[cfg(feature = "host-pg")]
c_safe fn sift_check_inspect(relid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_require_writable(fn_name: *const core::ffi::c_char);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_merge_pick(index: *mut HostRel, pol: *const c_void, snap: *const c_void, force: bool, sel: *mut c_void) -> i32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_merge_pick_dead(index: *mut HostRel, pol: *const c_void, snap: *const c_void, sel: *mut c_void) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_scans_note(index: Option<&HostRel>, meta: Option<&sift_abi::handles::SiftMetaPageData>);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_reads_flush(
    index: Option<&HostRel>,
    wbuf_met: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    marks_met: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_maint_worker_failed_err(kind: &CStr, oid: u32, name: &CStr, cx: *mut HostMemCtx, err: &SiftError);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dsm_try(
    name: *const core::ffi::c_char,
    size: usize,
    init: unsafe extern "C" fn(*mut c_void, *mut c_void),
) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_xact_keep_for_statement(fn_ptr: Option<unsafe extern "C" fn(i32, *mut c_void)>);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_syscache_register(cacheid: i32, fn_ptr: Option<unsafe extern "C" fn(usize, i32, u32)>, arg: usize);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_datum_values(def: *const c_void, d: usize, name: bool, v: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn bm25_run_step(
    index: &HostRel,
    propagate: bool,
    callback: unsafe extern "C" fn(*mut HostRel, *mut HostWriteTarget, *mut c_void),
    arg: *mut c_void,
) -> i32;
}
