//! Rust-migrated patch, prefetch, granule-offer, part/entry/unit lifecycle helpers
//! for `sink_ext_*`, eliminating `src/col/f2/agg/f2as_sink_hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::SiftErrBuf;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT};
use sift_f2_agg::scan::SIFT_COLTAG_JNULL;
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_exec_f2_ffi::f2_proj::CSiftCell;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftCell as CdCell;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone};
use crate::f2d_storage_ffi::abi::{CColPred, CGranuleDesc, CVariantExcSummary};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2d_storage_ffi::granule_abi::CZone;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::pull_prune_ffi::{
    sift_f2_pull_prune_range, sift_rs_f2_pull_prune_all, sift_rs_f2_pull_prune_begin,
    sift_rs_f2_pull_prune_open, sift_rs_f2_pull_prune_pred_all,
};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPartDescHead};
use crate::flip5_agg_exec::f2_bridge_stream::sift_f2_pull_put_nan;
use crate::r3_f2_fm_ffi::col_delta_idx::sift_rs_cdi_walk_group;
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_patches_all,
    sift_col_delta_patches_of,
};
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftPlanPartList, CSiftTidIndexEntry, OFF_PLAN_MVER, OFF_PLAN_NPARTITIONS,
    OFF_PLAN_PARTITIONS, OFF_PLAN_PARTLISTS, OFF_PLAN_TAILS, SIFT_PAR_PART_L0_SLAB,
    cd_patch_iter_empty, cd_patch_next, key_row_present, pdel_may_hit, rd_off,
    sift_f2as_pg_cache_stats_pop, sift_f2as_pg_cache_stats_push, sift_f2as_pg_call_gran_sink,
    sift_f2as_pg_cdi_changes, sift_f2as_pg_cdi_snapshot_map, sift_f2as_pg_col_rel,
    sift_f2as_pg_dv_granule, sift_f2as_pg_err_raise, sift_f2as_pg_f2_rel, sift_f2as_pg_gran_read,
    sift_f2as_pg_par_ref_unpack, sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux,
    sift_f2as_pg_pin_open, sift_f2as_pg_pin_unhold, sift_f2as_pg_prefetch_cols,
    sift_f2as_pg_stage_plan_init, sift_f2as_pg_vec_cursor_close, sift_r3_pg_mcxt_switch,
};
use crate::r3_f2as_ffi::sink_ext_child::sift_f2_pull_ahead_reset;
use crate::r3_f2as_ffi::sink_ext_core::pull_unholdable_impl;
use crate::r3_f2as_ffi::sink_ext_slice::{
    CSiftF2PullHost, OFF_AHEAD, OFF_AHEAD_N, OFF_BOOLS, OFF_CD, OFF_CHILD_CUR, OFF_CUR, OFF_CUR_ON,
    OFF_DIR, OFF_DV, OFF_E, OFF_ECX, OFF_ENT, OFF_GCX, OFF_GM, OFF_GV, OFF_HOST, OFF_INDEX,
    OFF_KEY_LEAF, OFF_KINDS, OFF_L0_HEAD, OFF_LIST, OFF_MBITS, OFF_MCUR, OFF_MCUR_ON, OFF_N,
    OFF_NAN, OFF_NCHILD_CUR, OFF_PART, OFF_PCX, OFF_PD, OFF_PI, OFF_PIN, OFF_PLAN, OFF_POISON,
    OFF_PRUNE, OFF_PX, OFF_SLAB_PENDING, OFF_SLICE_OFF, OFF_SNAP, OFF_SPEC, OFF_STAGED_PX,
    OFF_STATS, OFF_TIX, OFF_VALID, OFF_VEC, OFF_XTAG, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG,
    SIFT_CDCOL_IS_NULL, SIFT_GRAN_VEC_CURSOR_SIZE, pull_field, pull_field_mut, pull_put_cell_impl,
    pull_spec,
};
use crate::r3_f2as_ffi::{err_failed, sift_host_pg_mcxt_reset};

const OFF_TV: usize = 5032;
const OFF_MANIFEST_VER: usize = 5040;
const OFF_UNIT_E: usize = 4576;
const OFF_UNIT_TV: usize = 4768;
const OFF_UNIT_PD: usize = 5080;
const OFF_UNIT_LIST: usize = 5048;
const OFF_UNIT_PART: usize = 5392;
const OFF_XC: usize = 48;

const OFF_PAR_HDR_FLAGS: usize = 4;
const OFF_PAR_DESC: usize = 16;
const OFF_PAR_PART_ID: usize = 328;
const OFF_PAR_MGEN: usize = 336;
const OFF_PAR_MVER: usize = 344;
const OFF_PAR_G_BASE: usize = 392;
const OFF_PAR_L0_HEAD: usize = 404;

use sift_abi::col::SIFT_COLTAG_UNSURE;
const SIFT_GVIS_HEAP: u32 = 0;

static EMPTY_PLAN_SNAPSHOT: [u8; 608] = [0u8; 608];

#[inline]
pub(crate) unsafe fn pull_col_schema(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> *const SiftColSchema {
    // SAFETY: `SiftColRel.schema` is at offset 8 of `SiftColRel`.
    let cr = unsafe { sift_f2as_pg_col_rel(rel, false, ptr::null_mut(), err) };
    if err_failed(err) || cr.is_null() {
        return ptr::null();
    }
    // SAFETY: `SiftColRel.schema` is at offset 8.
    unsafe { rd_off::<*const SiftColSchema>(cr, 8) }
}

/// Pure-Rust `sift_f2_pull_index_begin`.
pub(crate) unsafe fn pull_index_begin(
    p: *mut c_void,
    host: *const CSiftF2PullHost,
    units_only: bool,
    staged_in: *const c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: reads `p->index`, `p->snap`, `p->cx`.
    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let snap = unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) };
    let cx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_CX_LOCAL) };
    let f = unsafe { sift_f2as_pg_f2_rel(index, err) };
    if err_failed(err) || f.is_null() {
        return;
    }
    // SAFETY: stores `host`, `kinds`, `key_leaf`.
    unsafe {
        *pull_field_mut::<*const CSiftF2PullHost>(p, OFF_HOST) = host;
        *pull_field_mut::<*const u32>(p, OFF_KINDS) = (*f).kinds.cast();
        *pull_field_mut::<*const bool>(p, OFF_KEY_LEAF) = (*f).key_leaf;
        let prune = p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>();
        let spec = p.cast::<u8>().add(OFF_SPEC).cast::<c_void>();
        let _ = sift_rs_f2_pull_prune_begin(prune, index, spec, err);
    }
    if err_failed(err) {
        return;
    }
    if units_only {
        // SAFETY: stores `staged_px` and empty plan snapshot.
        unsafe {
            *pull_field_mut::<*const c_void>(p, OFF_STAGED_PX) = staged_in;
            *pull_field_mut::<*const c_void>(p, OFF_PLAN) = EMPTY_PLAN_SNAPSHOT.as_ptr().cast();
        }
    } else {
        let mut staged_px = ptr::null();
        let mut plan = ptr::null();
        // SAFETY: guarded stage flush + staged dead + hydrated plan fetch.
        unsafe {
            sift_f2as_pg_stage_plan_init(index, snap, cx, &mut staged_px, &mut plan, err);
        }
        if err_failed(err) {
            return;
        }
        // SAFETY: writes `staged_px` and `plan`.
        unsafe {
            *pull_field_mut::<*const c_void>(p, OFF_STAGED_PX) = staged_px;
            *pull_field_mut::<*const c_void>(p, OFF_PLAN) = plan;
        }
    }
}

const OFF_CX_LOCAL: usize = 760;

unsafe fn close_flagged_cursors(
    cur: *mut u8,
    on: *mut bool,
    count: usize,
    err: *mut SiftErrBuf,
) -> bool {
    for i in 0..count {
        if unsafe { *on.add(i) } {
            unsafe {
                sift_f2as_pg_vec_cursor_close(cur.add(i * SIFT_GRAN_VEC_CURSOR_SIZE).cast(), err);
                *on.add(i) = false;
            }
            if err_failed(err) {
                return false;
            }
        }
    }
    true
}

/// Shared helper marking all column & mask leaves in `want`.
pub(crate) unsafe fn mark_spec_col_mask_leaves(p: *const c_void, want: &mut [bool]) {
    let spec = unsafe { pull_spec(p) };
    let ncols = want.len();
    for i in 0..spec.ncols.max(0) as usize {
        let lf = unsafe { (*spec.col.add(i)).leaf };
        if lf >= 0 && (lf as usize) < ncols {
            want[lf as usize] = true;
        }
    }
    for m in 0..spec.nmasks.max(0) as usize {
        let lf = unsafe { (*spec.mask.add(m)).leaf };
        if lf >= 0 && (lf as usize) < ncols {
            want[lf as usize] = true;
        }
    }
}

/// Pure-Rust `close_cursors`.
pub(crate) unsafe fn pull_close_cursors(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: reads `spec`, `cur`, `cur_on`, `child_cur`, `nchild_cur`, `mcur`, `mcur_on`.
    let spec = unsafe { pull_spec(p) };
    let cur = unsafe { pull_field::<*mut u8>(p, OFF_CUR) };
    let cur_on = unsafe { pull_field::<*mut bool>(p, OFF_CUR_ON) };
    if !unsafe { close_flagged_cursors(cur, cur_on, spec.ncols.max(0) as usize, err) } {
        return;
    }
    let ccur = unsafe { pull_field::<*mut u8>(p, OFF_CHILD_CUR) };
    let ncc = unsafe { pull_field::<c_int>(p, OFF_NCHILD_CUR) };
    for c in 0..ncc.max(0) as usize {
        // SAFETY: closes active child cursor.
        unsafe {
            sift_f2as_pg_vec_cursor_close(ccur.add(c * SIFT_GRAN_VEC_CURSOR_SIZE).cast(), err);
        }
        if err_failed(err) {
            return;
        }
    }
    unsafe { *pull_field_mut::<c_int>(p, OFF_NCHILD_CUR) = 0 };
    let mcur = unsafe { pull_field::<*mut u8>(p, OFF_MCUR) };
    let mcur_on = unsafe { pull_field::<*mut bool>(p, OFF_MCUR_ON) };
    let _ = unsafe { close_flagged_cursors(mcur, mcur_on, spec.nmasks.max(0) as usize, err) };
}

/// Pure-Rust `release_pin`.
pub(crate) unsafe fn pull_release_pin(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: reads `p->pin`.
    let pin = unsafe { pull_field::<*mut CSiftF2PartPin>(p, OFF_PIN) };
    if !pin.is_null() {
        // SAFETY: unholds pin and clears pointer.
        unsafe {
            sift_f2as_pg_pin_unhold(pin, err);
            *pull_field_mut::<*mut CSiftF2PartPin>(p, OFF_PIN) = ptr::null_mut();
        }
    }
}

/// Pure-Rust `begin_part`.
pub(crate) unsafe fn pull_begin_part(p: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { pull_release_pin(p, err) };
    let pcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_PCX) };
    if err_failed(err) {
        return;
    }
    unsafe { sift_host_pg_mcxt_reset(pcx, err) };
    if err_failed(err) {
        return;
    }
    let old = unsafe { sift_r3_pg_mcxt_switch(pcx) };
    let stats_cache = unsafe { p.cast::<u8>().add(OFF_STATS + 32).cast::<c_void>() };
    let prev_cache = unsafe { sift_f2as_pg_cache_stats_push(stats_cache) };

    let ok = (|| -> bool {
        // SAFETY: advances `p->pi` and reads `p->list->parts[pi]`.
        let list = unsafe { &*pull_field::<*const CSiftPlanPartList>(p, OFF_LIST) };
        let pi_ptr = unsafe { pull_field_mut::<c_int>(p, OFF_PI) };
        let pi = unsafe {
            let v = *pi_ptr;
            *pi_ptr = v + 1;
            v as usize
        };
        let pd = unsafe { list.parts.add(pi) };
        let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
        let e = unsafe { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
        let tv = unsafe { pull_field::<*const CSiftPartTailView>(p, OFF_TV) };
        let px = unsafe { pull_field::<*const c_void>(p, OFF_PX) };
        let mver = unsafe { pull_field::<u64>(p, OFF_MANIFEST_VER) };
        unsafe { *pull_field_mut::<*const CSiftPartDesc>(p, OFF_PD) = pd };

        let pin = unsafe { sift_f2as_pg_pin_open(index, pd, (*e).part_id as u32, true, true, err) };
        if err_failed(err) || pin.is_null() {
            return false;
        }
        let part = unsafe { (*pin).part };
        let dir = unsafe { (*pin).gdir };
        unsafe {
            *pull_field_mut::<*mut CSiftF2PartPin>(p, OFF_PIN) = pin;
            *pull_field_mut::<*mut CSiftPart>(p, OFF_PART) = part;
            *pull_field_mut::<*const CGranuleDesc>(p, OFF_DIR) = dir;
        }
        let dv = if unsafe { (*pd).dv_blk } != u32::MAX {
            let d = unsafe { sift_f2as_pg_pin_aux(index, pin, 0, 0, err) };
            if err_failed(err) {
                return false;
            }
            d
        } else {
            ptr::null()
        };
        let tix = if !px.is_null() {
            let t = unsafe { sift_f2as_pg_pin_aux(index, pin, 2, 0, err) };
            if err_failed(err) {
                return false;
            }
            if t.is_null() {
                let pgen = unsafe { (*part).hdr.part_gen };
                unsafe {
                    sift_f2as_pg_err_raise(
                        1,
                        index,
                        pgen,
                        c"The part has no usable TID index.".as_ptr(),
                        c"".as_ptr(),
                        err,
                    );
                }
                return false;
            }
            t
        } else {
            ptr::null()
        };
        let xc = unsafe { p.cast::<u8>().add(OFF_XC).cast::<c_void>() };
        let cd = unsafe { sift_f2as_pg_cdi_snapshot_map(index, e, tv, mver, part, xc, err) };
        if err_failed(err) {
            return false;
        }
        unsafe {
            *pull_field_mut::<*const c_void>(p, OFF_DV) = dv;
            *pull_field_mut::<*const c_void>(p, OFF_TIX) = tix;
            *pull_field_mut::<*mut CSiftColDeltaPartMap>(p, OFF_CD) = cd;
            let prune = p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>();
            let stats = p.cast::<u8>().add(OFF_STATS).cast::<c_void>();
            let _ = sift_rs_f2_pull_prune_open(prune, index, pin.cast(), cd.cast(), stats, err);
        }
        !err_failed(err)
    })();

    unsafe {
        sift_f2as_pg_cache_stats_pop(prev_cache);
        if ok {
            sift_f2_pull_ahead_reset(p);
        }
        sift_r3_pg_mcxt_switch(old);
    }
}

/// Pure-Rust `begin_entry`.
pub(crate) unsafe fn pull_begin_entry(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: resets `p->ecx` and advances to `p->plan->partitions[p->ent]`.
    let ecx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_ECX) };
    unsafe { sift_host_pg_mcxt_reset(ecx, err) };
    if err_failed(err) {
        return;
    }
    let plan = unsafe { pull_field::<*const c_void>(p, OFF_PLAN) };
    let ent = unsafe { pull_field::<c_int>(p, OFF_ENT) } as usize;
    let parts_arr = unsafe { rd_off::<*const CSiftPartitionEntry>(plan, OFF_PLAN_PARTITIONS) };
    let tails_arr = unsafe { rd_off::<*const CSiftPartTailView>(plan, OFF_PLAN_TAILS) };
    let lists_arr = unsafe { rd_off::<*const CSiftPlanPartList>(plan, OFF_PLAN_PARTLISTS) };
    let mver = unsafe { rd_off::<u64>(plan, OFF_PLAN_MVER) };
    let e = unsafe { parts_arr.add(ent) };
    let tv = unsafe { tails_arr.add(ent) };
    let list = unsafe { lists_arr.add(ent) };
    let l0_head = unsafe { (*tv).l0_head };
    let spec = unsafe { pull_spec(p) };
    let slab_pending = !spec.skip_slabs && l0_head != u32::MAX;
    unsafe {
        *pull_field_mut::<*const CSiftPartitionEntry>(p, OFF_E) = e;
        *pull_field_mut::<*const CSiftPartTailView>(p, OFF_TV) = tv;
        *pull_field_mut::<u64>(p, OFF_MANIFEST_VER) = mver;
        *pull_field_mut::<*const CSiftPlanPartList>(p, OFF_LIST) = list;
        *pull_field_mut::<c_int>(p, OFF_PI) = 0;
        *pull_field_mut::<u32>(p, OFF_L0_HEAD) = l0_head;
        *pull_field_mut::<bool>(p, OFF_SLAB_PENDING) = slab_pending;
    }
    let old = unsafe { sift_r3_pg_mcxt_switch(ecx) };
    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let snap = unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) };
    let staged_px = unsafe { pull_field::<*const c_void>(p, OFF_STAGED_PX) };
    let px = unsafe {
        sift_f2as_pg_pending_head(index, (*e).part_id, (*tv).pd_head, snap, staged_px, err)
    };
    unsafe { sift_r3_pg_mcxt_switch(old) };
    if err_failed(err) {
        return;
    }
    unsafe {
        *pull_field_mut::<*const c_void>(p, OFF_PX) = px;
        *pull_field_mut::<c_int>(p, OFF_ENT) = (ent + 1) as c_int;
    }
}

/// Pure-Rust `pull_unit`.
pub(crate) unsafe fn pull_unit_impl(
    p: *mut c_void,
    ref_p: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) {
    let cur_e = unsafe { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
    let unit_e_ptr = unsafe { p.cast::<u8>().add(OFF_UNIT_E).cast::<CSiftPartitionEntry>() };
    let unit_tv_ptr = unsafe { p.cast::<u8>().add(OFF_UNIT_TV).cast::<CSiftPartTailView>() };
    let ref_pid = unsafe { rd_off::<u64>(ref_p, OFF_PAR_PART_ID) };
    let same_entry = !cur_e.is_null() && unsafe { (*unit_e_ptr).part_id == ref_pid };
    unsafe { sift_f2as_pg_par_ref_unpack(ref_p, unit_e_ptr, unit_tv_ptr) };
    let ref_mver = unsafe { rd_off::<u64>(ref_p, OFF_PAR_MVER) };
    let ref_l0 = unsafe { rd_off::<u32>(ref_p, OFF_PAR_L0_HEAD) };
    let ref_mgen = unsafe { rd_off::<u64>(ref_p, OFF_PAR_MGEN) };
    let ref_flags = u32::from(unsafe { rd_off::<u16>(ref_p, OFF_PAR_HDR_FLAGS) });
    let ref_gbase = unsafe { rd_off::<u32>(ref_p, OFF_PAR_G_BASE) };
    unsafe {
        *pull_field_mut::<*const CSiftPartitionEntry>(p, OFF_E) = unit_e_ptr;
        *pull_field_mut::<*const CSiftPartTailView>(p, OFF_TV) = unit_tv_ptr;
        *pull_field_mut::<u64>(p, OFF_MANIFEST_VER) = ref_mver;
        *pull_field_mut::<u32>(p, OFF_L0_HEAD) = ref_l0;
    }
    if !same_entry {
        let ecx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_ECX) };
        unsafe { sift_host_pg_mcxt_reset(ecx, err) };
        if err_failed(err) {
            return;
        }
        let old = unsafe { sift_r3_pg_mcxt_switch(ecx) };
        let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
        let snap = unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) };
        let staged_px = unsafe { pull_field::<*const c_void>(p, OFF_STAGED_PX) };
        let px = unsafe {
            sift_f2as_pg_pending_head(
                index,
                (*unit_e_ptr).part_id,
                (*unit_tv_ptr).pd_head,
                snap,
                staged_px,
                err,
            )
        };
        unsafe { sift_r3_pg_mcxt_switch(old) };
        if err_failed(err) {
            return;
        }
        unsafe {
            *pull_field_mut::<*const c_void>(p, OFF_PX) = px;
            *pull_field_mut::<*mut CSiftPart>(p, OFF_UNIT_PART) = ptr::null_mut();
        }
    }
    let slab_pending = (ref_flags & SIFT_PAR_PART_L0_SLAB) != 0;
    let unit_pd_ptr = unsafe { p.cast::<u8>().add(OFF_UNIT_PD).cast::<CSiftPartDesc>() };
    let unit_list_ptr = unsafe {
        p.cast::<u8>()
            .add(OFF_UNIT_LIST)
            .cast::<CSiftPlanPartList>()
    };
    unsafe {
        *pull_field_mut::<*mut CSiftPart>(p, OFF_PART) = ptr::null_mut();
        *pull_field_mut::<bool>(p, OFF_SLAB_PENDING) = slab_pending;
        *unit_list_ptr = CSiftPlanPartList {
            part_id: ref_pid,
            manifest_gen: ref_mgen,
            nparts: 1,
            _pad0: 0,
            parts: unit_pd_ptr,
        };
        *pull_field_mut::<*const CSiftPlanPartList>(p, OFF_LIST) = unit_list_ptr;
        *pull_field_mut::<c_int>(p, OFF_PI) = 1;
    }
    if !slab_pending {
        let ref_desc = unsafe { rd_off::<CSiftPartDesc>(ref_p, OFF_PAR_DESC) };
        let unit_part = unsafe { pull_field::<*mut CSiftPart>(p, OFF_UNIT_PART) };
        if unit_part.is_null() || unsafe { (*unit_pd_ptr).part_gen } != ref_desc.part_gen {
            unsafe {
                *unit_pd_ptr = ref_desc;
                *pull_field_mut::<c_int>(p, OFF_PI) = 0;
            }
            unsafe { pull_begin_part(p, err) };
            if err_failed(err) {
                return;
            }
            let part = unsafe { pull_field::<*mut CSiftPart>(p, OFF_PART) };
            unsafe { *pull_field_mut::<*mut CSiftPart>(p, OFF_UNIT_PART) = part };
        }
        let up = unsafe { pull_field::<*mut CSiftPart>(p, OFF_UNIT_PART) };
        unsafe {
            *pull_field_mut::<*mut CSiftPart>(p, OFF_PART) = up;
            let prune = p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>();
            sift_f2_pull_prune_range(prune, ref_gbase + first, ref_gbase + first + n);
            sift_f2_pull_ahead_reset(p);
        }
    }
}

/// Pure-Rust `granule_answered`.
pub(crate) unsafe fn pull_granule_answered(p: *const c_void, g: u32, err: *mut SiftErrBuf) -> bool {
    let spec = unsafe { pull_spec(p) };
    if spec.gran_sink.is_none() {
        return false;
    }
    let dv = unsafe { pull_field::<*const c_void>(p, OFF_DV) };
    let dg = if !dv.is_null() {
        unsafe { sift_f2as_pg_dv_granule(dv, g) }
    } else {
        ptr::null()
    };
    let prune_ptr = unsafe { p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>() };
    let npred = unsafe { rd_off::<c_int>(prune_ptr, 8) };
    let pred_ptr = unsafe { rd_off::<*const CColPred>(prune_ptr, 16) };
    let zones_ptr = unsafe { rd_off::<*const *const CZone>(prune_ptr, 3504) };
    let exc_ptr = unsafe { rd_off::<*const CVariantExcSummary>(prune_ptr, 3552) };
    let nexc = unsafe { rd_off::<c_int>(prune_ptr, 3560) };
    let patch_ptr = unsafe { rd_off::<*const CVariantExcSummary>(prune_ptr, 3568) };
    let npatch = unsafe { rd_off::<c_int>(prune_ptr, 3576) };
    let np = npred.max(0) as usize;
    let mut zones_vec: Vec<*const SiftZone> = Vec::new();
    let mut excs_vec: Vec<bool> = Vec::new();
    if np > 0 && !zones_ptr.is_null() {
        zones_vec.resize(np, ptr::null());
        excs_vec.resize(np, false);
        for k in 0..np {
            let col = unsafe { (*pred_ptr.add(k)).col };
            let zk = unsafe { *zones_ptr.add(k) };
            zones_vec[k] = if !zk.is_null() {
                unsafe { zk.add(g as usize).cast() }
            } else {
                ptr::null()
            };
            let has_exc = nexc > 0 && unsafe { sift_f2_exc_has(exc_ptr, nexc, g, col) };
            let has_pat = npatch > 0 && unsafe { sift_f2_exc_has(patch_ptr, npatch, g, col) };
            excs_vec[k] = has_exc || has_pat;
        }
    }
    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let schema = unsafe { pull_col_schema(index, err) };
    if err_failed(err) {
        return false;
    }
    let dir = unsafe { pull_field::<*const CGranuleDesc>(p, OFF_DIR) };
    let cd = unsafe { pull_field::<*mut CSiftColDeltaPartMap>(p, OFF_CD) };
    let px = unsafe { pull_field::<*const c_void>(p, OFF_PX) };
    let tix = unsafe { pull_field::<*const CSiftTidIndexEntry>(p, OFF_TIX) };
    let pend_hit =
        !px.is_null() && !tix.is_null() && unsafe { pdel_may_hit(px, tix.add(g as usize)) };
    let mut rows_pass = false;
    let _ = unsafe { sift_rs_f2_pull_prune_all(prune_ptr.cast_mut(), g, &mut rows_pass, err) };
    if err_failed(err) {
        return false;
    }
    let offer = CSiftF2GranOffer {
        rel: index,
        part: unsafe { pull_field::<*const c_void>(p, OFF_PART) },
        desc: unsafe { pull_field::<*const CSiftPartDescHead>(p, OFF_PD) },
        schema,
        g,
        gd: unsafe { dir.add(g as usize) },
        dead: dg,
        snap: unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) },
        preds: pred_ptr.cast::<SiftColPred>(),
        psets: ptr::null_mut(),
        npreds: npred,
        decided: ptr::null(),
        zones: if zones_vec.is_empty() {
            ptr::null()
        } else {
            zones_vec.as_ptr()
        },
        exceptions: if excs_vec.is_empty() {
            ptr::null()
        } else {
            excs_vec.as_ptr()
        },
        pend_hit,
        patch: unsafe { sift_f2as_pg_cdi_changes(cd, g).cast() },
        patch_attno: ptr::null(),
        px,
        vis: SIFT_GVIS_HEAP,
        phys: ptr::null(),
        rows_pass,
    };
    unsafe { sift_f2as_pg_call_gran_sink(spec.gran_sink, spec.gran_arg, &offer, err) }
}

/// Pure-Rust `read_ahead_prefetch`.
pub(crate) unsafe fn pull_read_ahead_prefetch(
    p: *mut c_void,
    spans: *const [u32; 2],
    ns: c_int,
    err: *mut SiftErrBuf,
) -> u64 {
    let part = unsafe { pull_field::<*const CSiftPart>(p, OFF_PART) };
    let ncols = unsafe { (*part).hdr.ncols }.max(1) as usize;
    let mut want = vec![false; ncols];
    let prune_ptr = unsafe { p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>() };
    let npred = unsafe { rd_off::<c_int>(prune_ptr, 8) };
    let pred_ptr = unsafe { rd_off::<*const CColPred>(prune_ptr, 16) };
    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    if npred > 0 {
        let schema = unsafe { pull_col_schema(index, err) };
        if err_failed(err) || schema.is_null() {
            return 0;
        }
        let cols = unsafe { (*schema).cols.cast::<SiftColDef>() };
        let ahead_n = unsafe { pull_field::<c_int>(p, OFF_AHEAD_N) }.max(0) as usize;
        let ahead = unsafe { p.cast::<u8>().add(OFF_AHEAD).cast::<u32>() };
        let mut have_narrow = false;
        let np = npred as usize;
        let mut all_pred = vec![true; np];
        for k in 0..np {
            let col = unsafe { (*pred_ptr.add(k)).col };
            let st = unsafe { (*cols.add(col as usize)).store };
            let mut all = true;
            for i in 0..ahead_n {
                let g = unsafe { *ahead.add(i) };
                let mut ok = false;
                let _ = unsafe {
                    sift_rs_f2_pull_prune_pred_all(prune_ptr, g, k as c_int, &mut ok, err)
                };
                if err_failed(err) {
                    return 0;
                }
                if !ok {
                    all = false;
                    break;
                }
            }
            all_pred[k] = all;
            if (st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8) && !all {
                have_narrow = true;
            }
        }
        for k in 0..np {
            let col = unsafe { (*pred_ptr.add(k)).col };
            let st = unsafe { (*cols.add(col as usize)).store };
            let is_narrow = st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8;
            if (have_narrow && !is_narrow) || all_pred[k] {
                continue;
            }
            if col >= 0 && (col as usize) < ncols {
                want[col as usize] = true;
            }
        }
    } else {
        let spec = unsafe { pull_spec(p) };
        unsafe { mark_spec_col_mask_leaves(p, &mut want) };
        for g in 0..spec.ngroups.max(0) as usize {
            let sg = unsafe { &*spec.group.add(g) };
            if sg.leaf >= 0 && (sg.leaf as usize) < ncols {
                want[sg.leaf as usize] = true;
            }
            if sg.image == 0 {
                for c in 0..sg.nchild.max(0) as usize {
                    let lf = sg.child[c].leaf;
                    if lf >= 0 && (lf as usize) < ncols {
                        want[lf as usize] = true;
                    }
                }
            }
        }
    }
    let dir = unsafe { pull_field::<*const CGranuleDesc>(p, OFF_DIR) };
    unsafe { sift_f2as_pg_prefetch_cols(index, part, dir, spans, ns, want.as_ptr(), true, err) }
}

/* ---- Pure-Rust col-delta patch application for sink_ext_slice & sink_ext_granule ---- */

unsafe fn own_valid(p: *mut c_void, i: usize, cnt: u16) {
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_VALID) };
    let v = unsafe { &mut *vec_arr.add(i) };
    let pv = unsafe { *valid_arr.add(i) };
    if v.all_valid {
        unsafe { ptr::write_bytes(pv.cast::<u8>(), 0xff, VEC_WORDS * size_of::<u64>()) };
    } else {
        let words = usize::from(cnt).div_ceil(64);
        unsafe { ptr::copy_nonoverlapping(v.valid, pv, words) };
    }
    v.valid = pv;
    v.all_valid = false;
}

unsafe fn put_patch(
    p: *mut c_void,
    col: c_int,
    j: u16,
    isnull: bool,
    tag: u8,
    cell: &CSiftCell,
    err: *mut SiftErrBuf,
) {
    let idx = col as usize;
    let spec = unsafe { pull_spec(p) };
    let cs = unsafe { *spec.col.add(idx) };
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    let v = unsafe { &mut *vec_arr.add(idx) };
    let ju = usize::from(j);
    if cs.jtype {
        let xtag = unsafe { pull_field::<*mut *mut u8>(p, OFF_XTAG) };
        if unsafe { (*xtag.add(idx)).is_null() } {
            let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
            let n = unsafe { pull_field::<u32>(p, OFF_N) }.max(1) as usize;
            let buf = unsafe { host_alloc_in(gcx, n, 1, false) }.cast::<u8>();
            unsafe { *xtag.add(idx) = buf };
            let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
            unsafe { sift_f2as_pg_gran_read(gv, cs.leaf, 2, buf.cast(), ptr::null_mut(), 0, err) };
            if err_failed(err) {
                return;
            }
        }
        let slice_off = unsafe { pull_field::<u16>(p, OFF_SLICE_OFF) };
        unsafe { *(*xtag.add(idx)).add(usize::from(slice_off) + ju) = tag };
        if isnull {
            unsafe { *v.valid.add(ju >> 6) &= !(1u64 << (ju & 63)) };
        } else {
            unsafe { *v.valid.add(ju >> 6) |= 1u64 << (ju & 63) };
        }
        return;
    }
    unsafe { sift_f2_pull_put_nan(p, col, u32::from(j), isnull, tag) };
    let nan_ptr = unsafe { *pull_field::<*mut *mut u64>(p, OFF_NAN).add(idx) };
    if tag != 0 && tag != SIFT_COLTAG_JNULL && !(!nan_ptr.is_null() && tag == SIFT_COLTAG_UNSURE) {
        unsafe { pull_unholdable_impl(p, err) };
        if err_failed(err) {
            return;
        }
    }
    let is_bools = unsafe { !(*pull_field::<*mut *mut i64>(p, OFF_BOOLS).add(idx)).is_null() };
    unsafe { pull_put_cell_impl(p, v.r#type, v.data, u32::from(j), cell, is_bools, err) };
    if err_failed(err) {
        return;
    }
    if isnull {
        unsafe { *v.valid.add(ju >> 6) &= !(1u64 << (ju & 63)) };
    } else {
        unsafe { *v.valid.add(ju >> 6) |= 1u64 << (ju & 63) };
    }
}

struct PatchColGrpCtx {
    p: *mut c_void,
    col: c_int,
    leaf: u16,
    j: u16,
    cnt: u16,
    err: *mut SiftErrBuf,
}

unsafe extern "C" fn patch_col_grp_cb(
    leaf_idx: u16,
    _kind: u32,
    is_elem: bool,
    elem_idx: u32,
    _elem_count: u32,
    cell: *const CdCell,
    arg: *mut c_void,
) {
    let c = unsafe { &*(arg.cast::<PatchColGrpCtx>()) };
    if is_elem || elem_idx != 0 || leaf_idx != c.leaf || err_failed(c.err) {
        return;
    }
    let idx = c.col as usize;
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(c.p, OFF_VEC) };
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(c.p, OFF_VALID) };
    let v = unsafe { &*vec_arr.add(idx) };
    if v.all_valid || v.valid != unsafe { *valid_arr.add(idx) } {
        unsafe { own_valid(c.p, idx, c.cnt) };
    }
    let cl = unsafe { &*cell.cast::<CSiftCell>() };
    unsafe { put_patch(c.p, c.col, c.j, cl.isnull, cl.tag, cl, c.err) };
}

unsafe fn for_each_cd_patch(
    gm: *const CSiftColDeltaGranMap,
    attno: Option<i16>,
    want_grp: bool,
    off: u16,
    end: u16,
    mut body: impl FnMut(*const crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaPatch) -> bool,
) {
    let mut it = cd_patch_iter_empty();
    unsafe {
        if let Some(a) = attno {
            sift_col_delta_patches_of(&mut it, gm, a);
        } else {
            sift_col_delta_patches_all(&mut it, gm);
        }
    }
    loop {
        let pt = unsafe { cd_patch_next(&mut it) };
        if pt.is_null() {
            break;
        }
        let pd = unsafe { &*pt };
        let is_grp = (pd.flags & SIFT_CDCOL_GROUP_REPLACE) != 0;
        if is_grp != want_grp || pd.row_ordinal < off || pd.row_ordinal >= end {
            continue;
        }
        if !body(pt) {
            break;
        }
    }
}

/// Pure-Rust `patch_col`.
pub(crate) unsafe fn pull_patch_col(
    p: *mut c_void,
    i: c_int,
    off: u16,
    cnt: u16,
    err: *mut SiftErrBuf,
) {
    let gm = unsafe { pull_field::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
    if gm.is_null() {
        return;
    }
    let idx = i as usize;
    let spec = unsafe { pull_spec(p) };
    let leaf = unsafe { (*spec.col.add(idx)).leaf };
    let end = off.saturating_add(cnt);
    unsafe {
        for_each_cd_patch(gm, None, true, off, end, |pt| {
            let pd = &*pt;
            let mut ctx = PatchColGrpCtx {
                p,
                col: i,
                leaf: leaf as u16,
                j: pd.row_ordinal - off,
                cnt,
                err,
            };
            let _ =
                sift_rs_cdi_walk_group(pt, patch_col_grp_cb, ptr::from_mut(&mut ctx).cast(), err);
            !err_failed(err)
        });
    }
    if err_failed(err) {
        return;
    }
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_VALID) };
    unsafe {
        for_each_cd_patch(gm, Some((leaf + 1) as i16), false, off, end, |pt| {
            let pd = &*pt;
            let v = &*vec_arr.add(idx);
            if v.all_valid || v.valid != *valid_arr.add(idx) {
                own_valid(p, idx, cnt);
            }
            let isnull = (pd.flags & SIFT_CDCOL_IS_NULL) != 0;
            let tag = if (pd.flags & SIFT_CDCOL_HAS_TAG) != 0 {
                pd.tag
            } else {
                0
            };
            let cell = CSiftCell {
                isnull,
                tag,
                i: pd.val as i64,
                f: f64::from_bits(pd.val),
                s: pd.val as usize as *const c_char,
                slen: u32::from(pd.vlen),
                xp: ptr::null(),
                xplen: 0,
            };
            put_patch(p, i, pd.row_ordinal - off, isnull, tag, &cell, err);
            !err_failed(err)
        });
    }
}

struct PatchMaskGrpCtx {
    leaf: c_int,
    bits: *mut u64,
    bit: u64,
}

unsafe extern "C" fn patch_mask_grp_cb(
    leaf_idx: u16,
    _kind: u32,
    is_elem: bool,
    elem_idx: u32,
    _elem_count: u32,
    cell: *const CdCell,
    arg: *mut c_void,
) {
    let c = unsafe { &*(arg.cast::<PatchMaskGrpCtx>()) };
    if is_elem || elem_idx != 0 || c_int::from(leaf_idx) != c.leaf {
        return;
    }
    let cl = unsafe { &*cell.cast::<CSiftCell>() };
    if key_row_present(cl.isnull, cl.tag) {
        unsafe { *c.bits |= c.bit };
    } else {
        unsafe { *c.bits &= !c.bit };
    }
}

/// Pure-Rust `patch_mask`.
pub(crate) unsafe fn pull_patch_mask(
    p: *mut c_void,
    m: c_int,
    off: u16,
    cnt: u16,
    err: *mut SiftErrBuf,
) {
    let gm = unsafe { pull_field::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
    if gm.is_null() {
        return;
    }
    let midx = m as usize;
    let spec = unsafe { pull_spec(p) };
    let leaf = unsafe { (*spec.mask.add(midx)).leaf };
    let mb = unsafe { *pull_field::<*mut *mut u64>(p, OFF_MBITS).add(midx) };
    let end = off.saturating_add(cnt);
    unsafe {
        for_each_cd_patch(gm, Some((leaf + 1) as i16), false, off, end, |pt| {
            let pd = &*pt;
            let j = usize::from(pd.row_ordinal - off);
            let bit = 1u64 << (j & 63);
            let isnull = (pd.flags & SIFT_CDCOL_IS_NULL) != 0;
            let tag = if (pd.flags & SIFT_CDCOL_HAS_TAG) != 0 {
                pd.tag
            } else {
                0
            };
            if key_row_present(isnull, tag) {
                *mb.add(j >> 6) |= bit;
            } else {
                *mb.add(j >> 6) &= !bit;
            }
            true
        });
        for_each_cd_patch(gm, None, true, off, end, |pt| {
            let pd = &*pt;
            let j = usize::from(pd.row_ordinal - off);
            let mut ctx = PatchMaskGrpCtx {
                leaf,
                bits: mb.add(j >> 6),
                bit: 1u64 << (j & 63),
            };
            let _ =
                sift_rs_cdi_walk_group(pt, patch_mask_grp_cb, ptr::from_mut(&mut ctx).cast(), err);
            !err_failed(err)
        });
    }
}

pub(crate) use crate::r3_f2as_ffi::sink_ext_helpers::{
    advance_entry_check, advance_part_check, child_can_dict, pull_poison_group_patches,
    rowbuf_key_present, rowbuf_payload,
};
