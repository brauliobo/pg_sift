//! Direct Rust host state for `sift-f2-compact::{sink,write_outputs}`
//! (`CompactJobState`, `CompactOnlineState`, `PgCompact`).
#![allow(unused_imports)]

pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_objects;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_active;
pub(crate) use crate::r3_core_ffi::crt::misc_host::sift_wal_snapshot_conflict;
pub(crate) use crate::r3_core_ffi::crt::runtime::sift_part_lock_acquire;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::format::{SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_UNFROZEN};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_compact::compact_exec::{compute_granule_ends, plan_write_outputs};
use sift_f2_compact::sink::{
    FlushAt, GranuleHost, InputSpan, OutStat, RowsStat, SettledRows, SinkHost, SinkParams,
};
use sift_f2_compact::write_outputs::{
    Deletes, OnlineHost, OnlinePlan, ParOutcome, WriteHost, WriteInputs,
};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::compact::{
    SiftCompactMerge, sift_compact_key_order, sift_compact_merge_begin, sift_compact_merge_next,
    sift_compact_merge_read, sift_compact_merge_under,
};
use crate::f2_derived_compact_ffi::compact_epoch::{
    sift_epoch_bounds_hold, sift_epoch_cut_splits, sift_epoch_of_row, sift_epoch_part_flag,
    sift_epoch_sink_ensure, sift_epoch_sink_init, sift_epoch_sink_preagg,
};
use crate::f2_part_l0_ffi::rowbuf_reorder::sift_rowbuf_drop_if;
use crate::f2_part_l0_ffi::rowbuf_sort::sift_rowbuf_sort;
use crate::f2b_scope_ffi::prebuilt_lineage_ffi::CSiftLineageFoldBuf;
use crate::f2d_storage_ffi::abi::{
    CExtent, CGranuleDesc, pg_alloc, pg_free, sift_f2d_alloc_huge, sift_f2d_current_mcxt,
    sift_f2d_mcxt_delete, sift_f2d_mcxt_reset, sift_f2d_mcxt_switch, sift_f2d_repalloc_huge,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColIn, CSiftColRemap, CSiftCompactCut, CSiftEpochSink, CSiftF2Store, CSiftPart,
    CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry, CSiftRowBuf, CSiftRows,
};
use crate::f2d_storage_ffi::compact_core_ffi::adopt_api::{
    sift_compact_adopt_deletes, sift_compact_collect_meanwhile, sift_compact_collect_settled_dead,
    sift_compact_collect_unsettled_dead,
};
use crate::f2d_storage_ffi::compact_core_ffi::ext::{
    sift_compact_adopt_part_dicts, sift_compact_drop_dead_outputs, sift_compact_open_input,
    sift_compact_output_row_cap, sift_compact_preagg_slack, sift_compact_release_outputs,
    sift_compact_release_part,
};
use crate::f2d_storage_ffi::compact_core_ffi::par_api::sift_compact_par_run;
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{
    CSiftCompactIn, PG_EXCLUSIVE_LOCK, SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_F2_SPLIT_LOCK_BLKNO,
    SIFT_MAX_PART_LEVEL, SIFT_PART_CHANGE, pg_try, pg_try_void, sift_f2c_compact_visit,
    sift_f2c_gate, sift_f2c_holdoff_count, sift_f2c_page_lock, sift_maint_par_commit_lock,
};
use crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::{
    sift_compact_granule_state_build, sift_compact_lineage_build_full,
    sift_transform_capture_inline_full, sift_transform_draft_capture_full,
    sift_transform_inline_ok,
};
use crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::{
    sift_transform_commit, sift_transform_dep_hint_begin, sift_transform_needed,
};
use crate::f2d_storage_ffi::compact_core_ffi::{
    sift_compact_any_packed_slot, sift_compact_drop_cols_wide, sift_compact_read_inputs,
};
use crate::f2d_storage_ffi::compact_corr_row_ffi::{
    CCorrRowBuf, sift_corr_row_attach_draft, sift_corr_row_capture_dead,
    sift_corr_row_diff_after_fold, sift_corr_row_init, sift_corr_row_snapshot_before_fold,
};
use crate::f2d_storage_ffi::compact_dict_ffi::{
    CDictMerge, sift_dict_merge_finish, sift_dict_merge_plan_from,
};
use crate::f2d_storage_ffi::compact_exec_ffi::{CSiftCompactDeletes, CSiftCompactResult};
use crate::f2d_storage_ffi::compact_walk_api::{
    sift_compact_filter_row, sift_compact_row_bytes_of, sift_compact_rows_stat,
};
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::hybrid_ops_ffi::sift_compact_hybrid_parts_disjoint;
use crate::f2d_storage_ffi::pg_prims::{pace_pay, vac_delay_point};
use crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft;
use crate::f2d_storage_ffi::xform_ops_ffi::pg_dup_slice;
use crate::flip7_core_root::extent::{SiftExtVec, sift_ext_vec_drain};
use crate::guard::opt_slice;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::memtrack::{
    CMemTracker, sift_mem_delete_release, sift_mem_release_os, sift_mem_used,
};
use crate::r3_core_ffi::xid_cache::{CXidHorizonCache, sift_xid_horizon_init};
use crate::r3_f2_gp_ffi::delvec_ffi::api::{
    sift_dv_extents_push, sift_dv_read, sift_dv_stream_len,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::api::{
    sift_rowbuf_add_granule_mapped, sift_rowbuf_cluster_compact, sift_rowbuf_copy_row,
    sift_rowbuf_new,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::{sift_rowbuf_free, sift_rowbuf_rows};

pub(crate) const SIFT_COMPACT_DICT_SHARE: usize = 8;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COMPACT_JOIN_ONLY;
pub(crate) use crate::f2::storage::abi::consts::SIFT_MEM_INIT_BLOCK;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::consts::SIFT_TIER_COLD_L2;
use crate::f2::storage::abi::consts::SIFT_TIER_WARM_L1;

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftGranuleSource {
    pub part_gen: u64,
    pub ngranules: u32,
    pub _pad: u32,
    pub grows: *const u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftGranuleView {
    _head: [u8; 16],
    pub(crate) hdr: *const CSiftGranuleHdrPrefix,
    _mid: [u8; 8],
    pub(crate) dicts: *const c_void,
    _tail: [u8; 24],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftGranuleHdrPrefix {
    _pad0: u32,
    pub(crate) nrows: u16,
    _pad1: [u8; 10],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftCompactRowFilter {
    pub(crate) dead: *mut *mut u64,
    pub(crate) settled: *mut u64,
    pub(crate) part_gen: u64,
    pub(crate) granule: u32,
    pub(crate) row0: u32,
    pub(crate) hc: *mut c_void,
    pub(crate) res: *mut CSiftCompactResult,
    pub(crate) rel: *mut c_void,
    pub(crate) wide: *mut SiftExtVec,
    pub(crate) fold_buf: *mut CSiftLineageFoldBuf,
    pub(crate) keep_dead: bool,
    pub(crate) _pad: [u8; 7],
}

const _: () = assert!(size_of::<CSiftGranuleSource>() == 24);
const _: () = assert!(size_of::<CSiftGranuleView>() == 64);
const _: () = assert!(size_of::<CSiftCompactRowFilter>() == 80);

/// Pure Rust state for one compaction job (`write_outputs` / `compact_online`).
pub(crate) struct CompactJobState {
    pub rel: *mut c_void,
    pub part_id: u64,
    pub ins: *mut CSiftCompactIn,
    pub ngens: c_int,
    pub spec: *const CSiftPartSpec,
    pub cut: *const CSiftCompactCut,
    pub bounds_hold: bool,
    pub keep_level: bool,
    pub keep_dead: bool,
    pub slice: bool,
    pub action: c_int,
    pub hc: *mut c_void,
    pub slack: u64,
    pub fold: *mut c_void,
    pub derived: *mut c_void,
    pub res: *mut CSiftCompactResult,
    pub rel_ext: *mut *mut CExtent,
    pub nrel: *mut c_int,
    pub mem: *mut CMemTracker,
    pub out: *mut *mut CSiftPartDesc,
    pub nout: *mut c_int,
    pub fold_buf: *mut CSiftLineageFoldBuf,
    pub draft: *mut CSiftTransformDraft,
    pub corr_buf: CCorrRowBuf,
    // Derived sink/walk fields:
    pub at: Vec<*const CSiftPartDesc>,
    pub remap: Vec<*const CSiftColRemap>,
    pub opened: Vec<*mut CSiftPart>,
    pub dominant: c_int,
    pub total_rows: u64,
    pub input_bytes: u64,
    pub out_level: u16,
    pub mapped: bool,
    pub any_unsettled: bool,
    pub any_dead: bool,
    pub all_l2: bool,
    pub defer_preagg: bool,
    pub folding: bool,
    pub did_fold: bool,
    pub split: bool,
    pub granules_preserved: bool,
    pub adopt: *const c_void,
    pub adopt_cx: *mut HostMemCtx,
    pub dm: *mut CDictMerge,
    pub mspec: CSiftPartSpec,
    pub cx: *mut HostMemCtx,
    pub granule_cx: *mut HostMemCtx,
    pub outer_cx: *mut HostMemCtx,
    pub es: CSiftEpochSink,
    pub merge: *mut SiftCompactMerge,
    pub sources: Vec<CSiftGranuleSource>,
    pub src_ngranules: Vec<u32>,
    pub view: CSiftGranuleView,
    pub vers: *mut c_void,
    pub pending: CSiftPartDesc,
    pub cap: c_int,
}

/// Online compaction state wrapping `CompactJobState`.
pub(crate) struct CompactOnlineState {
    pub job: CompactJobState,
    pub key_lo: *const u8,
    pub gens: *const u64,
    pub horizon: u64,
    pub entry: CSiftPartitionEntry,
    pub edit: [u8; 384],
    pub out: *mut CSiftPartDesc,
    pub nout: c_int,
    pub parts: *mut CSiftPartDesc,
    pub nparts: c_int,
    #[allow(dead_code)]
    pub by_gen: [u8; 32],
    pub rel_ext: *mut CExtent,
    pub nrel: c_int,
    pub unsettled: CSiftCompactDeletes,
    pub delta: CSiftCompactDeletes,
    pub hc: CXidHorizonCache,
    pub bridge_slot: c_int,
    pub committed: bool,
    pub need_bridge: bool,
    pub need_lineage: bool,
    pub split_locked: bool,
    pub lineage_locked: bool,
    pub part_locked: bool,
    pub commit_locked: bool,
    pub dep_hint: bool,
    pub commit_holdoff: u32,
    pub fold_buf: CSiftLineageFoldBuf,
    pub draft: CSiftTransformDraft,
    pub lineage: [u8; 80],
    pub derived: [u8; 280],
}

pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::rust_deps::{
    sift_col_meta_maybe_upgrade_24, sift_compact_join_outputs, sift_compact_join_parts_at_level,
    sift_dict_merge_spec, sift_f2_store_open, sift_f2_unnamed_path_ids, sift_fsm_meta_pool_drain,
    sift_manifest_commit, sift_manifest_find_entry, sift_manifest_require_owners,
};

pub(crate) use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_granule_rows;

#[inline]
pub(crate) unsafe fn sift_manifest_new_gen(rel: *mut c_void, n: u32) -> u64 {
    unsafe { crate::f2::storage::compact::exec_core::adopt_api::sift_manifest_new_gen(rel, n) }
}

#[inline]
pub(crate) unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    n_out: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_parts(rel, e, n_out)
    }
}

#[inline]
pub(crate) unsafe fn sift_part_granule_dir(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> *mut CGranuleDesc {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_granule_dir(rel, part.cast()) }).cast()
}

#[inline]
pub(crate) unsafe fn sift_part_codec_dicts(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> *const c_void {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_codec_dicts(rel, part.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_part_read_granule_into(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd: *const CGranuleDesc,
    dst: *mut c_char,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_granule_into(
            rel,
            part.cast(),
            g,
            want,
            gd.cast(),
            dst,
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_granule_open_part(
    rel: *mut c_void,
    part: *const CSiftPart,
    rec: *const c_char,
    len: u32,
    gd: *const CGranuleDesc,
) -> CSiftGranuleView {
    let r = unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_granule_open_part(
            rel,
            part.cast(),
            rec,
            len,
            gd.cast(),
        )
    };
    unsafe { core::ptr::read((&raw const r).cast()) }
}

#[inline]
pub(crate) unsafe fn sift_part_read_vers(
    rel: *mut c_void,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
) -> *mut c_void {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_vers(rel, part.cast(), dir.cast(), g)
    }
}

#[inline]
pub(crate) unsafe fn sift_part_write_rows(
    rel: *mut c_void,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    rows: *const CSiftRows,
) -> CSiftPartDesc {
    {
        let _r = unsafe {
            crate::r3_col_ffi::gran_tramps_b::sift_part_write_rows(
                rel,
                part_id,
                part_gen,
                level,
                tier,
                rows.cast(),
            )
        };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

#[inline]
pub(crate) unsafe fn sift_derived_list_prepare(
    rel: *mut c_void,
) -> crate::f2d_storage_ffi::compact_core_ffi::pg_try::CDerivedBuildViewBuf {
    {
        let _r = unsafe { crate::f2::preagg::lookup_host_rs::sift_derived_list_prepare(rel) };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

#[inline]
pub(crate) unsafe fn sift_derived_list_view_end(view: *mut c_void) {
    unsafe { crate::f2::preagg::lookup_host_rs::sift_derived_list_view_end(view.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_f2s_bridge_needed(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_needed(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2s_bridge_begin(
    rel: *mut c_void,
    part_id: u64,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    outputs: *const CSiftPartDesc,
    nnew: c_int,
) -> c_int {
    unsafe {
        crate::f2::scope::store::bridge_rt::sift_f2s_bridge_begin(
            rel,
            part_id,
            inputs.cast(),
            stride,
            nold,
            outputs.cast(),
            nnew,
        )
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_f2s_lineage_attach_run(
    rel: *mut c_void,
    part_id: u64,
    draft: *mut CSiftTransformDraft,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    outputs: *const CSiftPartDesc,
    nnew: c_int,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    fold_buf: *const CSiftLineageFoldBuf,
    lineage: *mut c_void,
    edit: *mut c_void,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
) {
    unsafe {
        crate::f2::scope::store::lineage_api::sift_f2s_lineage_attach_run(
            rel,
            part_id,
            draft.cast(),
            inputs.cast(),
            stride,
            nold,
            outputs.cast(),
            nnew,
            pure_granule_order,
            dead_dropped,
            aborted_dropped,
            folded_deltas,
            fold_buf,
            lineage,
            edit,
            rel_ext.cast(),
            nrel.cast(),
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_f2s_lineage_abort(rel: *mut c_void, lineage: *mut c_void) {
    unsafe { crate::f2::scope::store::lineage_api::sift_f2s_lineage_abort(rel, lineage) };
}
pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::sift_f2c_mem_cx_allocated;
#[cfg(feature = "testing")]
pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::sift_f2c_test_compact_delete_pending;

pub(crate) use crate::f2::storage::compat::f2d_storage_ffi::compact_core_ffi::pg_leaves::{
    sift_f2c_col_delta_anchor_flags, sift_f2c_edit_init_online, sift_f2c_edit_set_publish,
    sift_f2c_fold_apply, sift_f2c_fold_commit, sift_f2c_fold_finish, sift_f2c_fold_folds_part,
    sift_f2c_fold_leaves, sift_f2c_fold_open, sift_f2c_fold_prepare, sift_f2c_fold_row_tids_fn,
};

impl CompactJobState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        rel: *mut c_void,
        part_id: u64,
        ins: *mut CSiftCompactIn,
        ngens: c_int,
        spec: *const CSiftPartSpec,
        cut: *const CSiftCompactCut,
        bounds_hold: bool,
        keep_level: bool,
        keep_dead: bool,
        slice: bool,
        action: c_int,
        hc: *mut c_void,
        slack: u64,
        derived: *mut c_void,
        res: *mut CSiftCompactResult,
        rel_ext: *mut *mut CExtent,
        nrel: *mut c_int,
        mem: *mut CMemTracker,
        out: *mut *mut CSiftPartDesc,
        nout: *mut c_int,
        fold_buf: *mut CSiftLineageFoldBuf,
        draft: *mut CSiftTransformDraft,
    ) -> Self {
        // SAFETY: POD zero-init for C mirror fields.
        unsafe {
            Self {
                rel,
                part_id,
                ins,
                ngens,
                spec,
                cut,
                bounds_hold,
                keep_level,
                keep_dead,
                slice,
                action,
                hc,
                slack,
                fold: ptr::null_mut(),
                derived,
                res,
                rel_ext,
                nrel,
                mem,
                out,
                nout,
                fold_buf,
                draft,
                corr_buf: zeroed(),
                at: Vec::new(),
                remap: Vec::new(),
                opened: Vec::new(),
                dominant: -1,
                total_rows: 0,
                input_bytes: 0,
                out_level: 0,
                mapped: false,
                any_unsettled: false,
                any_dead: false,
                all_l2: false,
                defer_preagg: false,
                folding: false,
                did_fold: false,
                split: false,
                granules_preserved: false,
                adopt: ptr::null(),
                adopt_cx: ptr::null_mut(),
                dm: ptr::null_mut(),
                mspec: zeroed(),
                cx: ptr::null_mut(),
                granule_cx: ptr::null_mut(),
                outer_cx: ptr::null_mut(),
                es: zeroed(),
                merge: ptr::null_mut(),
                sources: Vec::new(),
                src_ngranules: Vec::new(),
                view: zeroed(),
                vers: ptr::null_mut(),
                pending: zeroed(),
                cap: 0,
            }
        }
    }

    pub(crate) fn open_part_of(&mut self, i: usize) -> Result<(), SiftError> {
        let rel = self.rel;
        let part_id = self.part_id as u32;
        let d = self.at[i];
        // SAFETY: `i < ngens`.
        let c = unsafe { self.ins.add(i) };
        // SAFETY: lazily opens input part under `pg_try`.
        unsafe {
            if (*c).part.is_null() {
                pg_try_void(move || {
                    let mut cx_raw: *mut c_void = ptr::null_mut();
                    (*c).part = sift_compact_open_input(rel, d.cast(), part_id, &mut cx_raw).cast();
                    (*c).cx = cx_raw.cast();
                })?;
            }
        }
        Ok(())
    }

    pub(crate) fn derived_has_snap(&self) -> bool {
        if self.derived.is_null() {
            return false;
        }
        // SAFETY: `SiftDerivedListBuildView.snapshot` is at offset 8.
        let snap = unsafe { *self.derived.cast::<u8>().add(8).cast::<*mut c_void>() };
        !snap.is_null()
    }

    pub(crate) fn write_side(
        &mut self,
        rb: *mut CSiftRowBuf,
        preagg: *mut c_void,
        out_level: u16,
        flags: u32,
        single_out: bool,
        reordered: bool,
    ) -> Result<CSiftPartDesc, SiftError> {
        // SAFETY: encodes sorted/clustered `rb` into one output part under `pg_try`.
        unsafe {
            sift_f2c_compact_visit(35);
            let rel = self.rel;
            let part_id = self.part_id as u32;
            let nc = (*self.spec).ncols.max(1) as usize;
            let out_tier = if out_level >= u16::from(SIFT_MAX_PART_LEVEL) {
                SIFT_TIER_COLD_L2
            } else {
                SIFT_TIER_WARM_L1
            };
            let mspec_ptr = &raw const self.mspec;
            let dm = self.dm;
            let res = self.res;
            let spec_kinds = (*self.spec).kinds;
            let adopt = self.adopt;
            let derived = self.derived;
            let defer_preagg = self.defer_preagg;
            let total_rows = self.total_rows;
            let sources_ptr = self.sources.as_ptr();
            let nsources = self.sources.len() as c_int;
            let at_ptr = self.at.as_ptr();
            let src_ng_ptr = self.src_ngranules.as_ptr();
            let ngens = self.ngens;
            let any_unsettled = self.any_unsettled;
            let mapped = self.mapped;
            let nout_cur = *self.nout;
            let draft = self.draft;
            let cx = self.cx;
            let fold = self.fold;
            let corr_ptr = &raw mut self.corr_buf;
            let gp_ptr = &raw mut self.granules_preserved;
            let rb_n = (*rb).n as u64;
            let ends_ptr = if rb_n == total_rows && !reordered && ngens > 1 {
                let mut nrows = Vec::with_capacity(ngens as usize);
                for &p in &self.at {
                    nrows.push((*p).nrows);
                }
                let ends = compute_granule_ends(&nrows, rb_n);
                pg_dup_slice(&ends)?
            } else {
                ptr::null_mut()
            };
            pg_try(move || {
                let cols = pg_alloc(ptr::null_mut(), nc * size_of::<CSiftColIn>(), false)
                    .cast::<CSiftColIn>();
                let gen_val = sift_manifest_new_gen(rel, 1);
                let mut moved = sift_rowbuf_sort(rb.cast(), mspec_ptr.cast());
                moved |= sift_rowbuf_cluster_compact(
                    rb.cast(),
                    mspec_ptr.cast(),
                    out_tier,
                    spec_kinds,
                    ptr::null_mut(),
                );
                let mut r: CSiftRows = zeroed();
                let r_tmp = sift_rowbuf_rows(rb.cast(), cols.cast(), mspec_ptr.cast());
                ptr::copy_nonoverlapping(
                    (&raw const r_tmp).cast::<u8>(),
                    (&raw mut r).cast::<u8>(),
                    size_of::<CSiftRows>(),
                );
                sift_dict_merge_finish(dm, rb.cast(), cols.cast(), res.cast());
                r.part_flags = flags;
                r.adopt_dicts = adopt;
                r.adopt_str_dicts = !single_out;
                r.preagg_share = preagg;
                r.derived = derived;
                r.defer_preagg = defer_preagg;
                r.bulk_tail = true;
                if rb_n == total_rows {
                    r.sources = sources_ptr.cast();
                    r.nsource_gens = nsources;
                    let preserved = !reordered && !moved;
                    *gp_ptr = preserved;
                    r.source_order = preserved;
                    if preserved && ngens > 1 {
                        r.granule_ends = ends_ptr;
                        r.ngranule_ends = ngens;
                    }
                }
                let elig = !any_unsettled
                    && (single_out || (total_rows > 0 && rb_n == total_rows))
                    && !mapped
                    && nout_cur == 0
                    && ngens > 0;
                if elig {
                    if draft.is_null() {
                        r.compact_lineage = sift_compact_lineage_build_full(
                            rel,
                            mspec_ptr,
                            at_ptr,
                            src_ng_ptr,
                            ngens,
                            dm.cast(),
                            fold,
                            (*res).aborted_dropped == 0,
                            false,
                            rb_n,
                            &mut r.compact_lineage_len,
                        );
                    } else if (*draft).inline_ok {
                        r.transform_event = sift_transform_capture_inline_full(
                            draft,
                            cx,
                            rel,
                            mspec_ptr,
                            at_ptr,
                            src_ng_ptr,
                            ngens,
                            dm.cast(),
                            fold,
                            (*res).aborted_dropped == 0,
                            *gp_ptr,
                            gen_val,
                            rb_n,
                            &mut r.transform_event_len,
                        );
                    }
                    if !draft.is_null() || !r.compact_lineage.is_null() {
                        r.granule_state = sift_compact_granule_state_build(
                            rel,
                            at_ptr,
                            src_ng_ptr,
                            ptr::null(),
                            ngens,
                            fold,
                            &mut r.granule_state_len,
                        );
                    }
                }
                let d = sift_part_write_rows(rel, part_id, gen_val, out_level, out_tier, &r);
                if elig && !draft.is_null() && !(*draft).populated {
                    let prev = sift_f2d_mcxt_switch(cx);
                    sift_transform_draft_capture_full(
                        draft,
                        rel,
                        mspec_ptr,
                        at_ptr,
                        src_ng_ptr,
                        ngens,
                        dm.cast(),
                        fold,
                        (*res).aborted_dropped == 0,
                        *gp_ptr,
                        &d,
                        rb_n,
                    );
                    sift_corr_row_attach_draft(draft.cast(), corr_ptr);
                    sift_f2d_mcxt_switch(prev);
                }
                if (*res).new_gen == 0 {
                    (*res).new_gen = gen_val;
                }
                (*res).granules_written += u64::from(d.ngranules);
                (*res).bytes_out += d.nbytes;
                sift_maint_objects(d.nbytes);
                d
            })
        }
    }
}

/// Host wrapper passed into `sift_f2_compact::write_outputs::{write_outputs,compact_online}`.
pub(crate) struct PgCompact<'a> {
    pub job: &'a mut CompactJobState,
    pub online: Option<*mut CompactOnlineState>,
    pub asked: OnlinePlan,
    pub ninputs: usize,
}

impl<'a> PgCompact<'a> {
    pub(crate) fn for_job(job: &'a mut CompactJobState) -> Self {
        Self {
            job,
            online: None,
            asked: OnlinePlan::default(),
            ninputs: 0,
        }
    }

    pub(crate) fn for_online(
        online: &'a mut CompactOnlineState,
        ngens: usize,
        asked: OnlinePlan,
    ) -> Self {
        let ptr: *mut CompactOnlineState = online;
        Self {
            job: &mut online.job,
            online: Some(ptr),
            asked,
            ninputs: ngens,
        }
    }

    pub(crate) fn seeds(&self, i: usize) -> Vec<*const u64> {
        // SAFETY: `i < ngens`.
        let ins = unsafe { &*self.job.ins.add(i) };
        let n = ins.ngranules as usize;
        if ins.dead.settled.is_null() {
            return vec![ptr::null(); n];
        }
        // SAFETY: `ins.dead.settled` holds `n` pointers.
        unsafe { opt_slice(ins.dead.settled.cast::<*const u64>(), n) }.to_vec()
    }

    pub(crate) fn settled_table(&self, i: usize, settled: &SettledRows) -> Vec<*const u64> {
        let mut table = self.seeds(i);
        for (g, words) in settled.granules(i) {
            table[g as usize] = words.as_ptr();
        }
        table
    }
}

#[inline]
pub(crate) unsafe fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent.cast(), name).cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_mem_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_exact_create(parent.cast(), name)
            .cast()
    }
}
