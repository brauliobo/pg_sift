//! Rust-migrated patch, prefetch, granule-offer, part/entry/unit lifecycle helpers
//! for `sink_ext_*`, eliminating `src/col/f2/agg/f2as_sink_hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_f2_agg::scan::SIFT_COLTAG_JNULL;
use sift_vec::VEC_WORDS;

use crate::common::{err_failed, host_alloc_in, sift_host_pg_mcxt_reset};
use crate::leaf::pg::CSiftPlanPartList;
use crate::leaf::pg::CSiftTidIndexEntry;
use crate::leaf::pg::OFF_PLAN_MVER;
use crate::leaf::pg::OFF_PLAN_PARTITIONS;
use crate::leaf::pg::OFF_PLAN_PARTLISTS;
use crate::leaf::pg::OFF_PLAN_TAILS;
use crate::leaf::pg::SIFT_PAR_PART_L0_SLAB;
use crate::leaf::pg::cd_patch_iter_empty;
use crate::leaf::pg::cd_patch_next;
use crate::leaf::pg::key_row_present;
use crate::leaf::pg::pdel_may_hit;
use crate::leaf::pg::rd_off;
use crate::leaf::pg::sift_f2as_pg_cache_stats_pop;
use crate::leaf::pg::sift_f2as_pg_cache_stats_push;
use crate::leaf::pg::sift_f2as_pg_call_gran_sink;
use crate::leaf::pg::sift_f2as_pg_cdi_changes;
use crate::leaf::pg::sift_f2as_pg_cdi_snapshot_map;
use crate::leaf::pg::sift_f2as_pg_col_rel;
use crate::leaf::pg::sift_f2as_pg_dv_granule;
use crate::leaf::pg::sift_f2as_pg_err_raise;
use crate::leaf::pg::sift_f2as_pg_f2_rel;
use crate::leaf::pg::sift_f2as_pg_gran_read;
use crate::leaf::pg::sift_f2as_pg_par_ref_unpack;
use crate::leaf::pg::sift_f2as_pg_pending_head;
use crate::leaf::pg::sift_f2as_pg_pin_aux;
use crate::leaf::pg::sift_f2as_pg_pin_open;
use crate::leaf::pg::sift_f2as_pg_pin_unhold;
use crate::leaf::pg::sift_f2as_pg_prefetch_cols;
use crate::leaf::pg::sift_f2as_pg_stage_plan_init;
use crate::leaf::pg::sift_f2as_pg_vec_cursor_close;
use crate::leaf::pg::sift_r3_pg_mcxt_switch;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPartDescHead};
use crate::sink::child::sift_f2_pull_ahead_reset;
use crate::sink::core::pull_unholdable_impl;
use crate::sink::slice::{
    CSiftF2PullHost, OFF_AHEAD, OFF_AHEAD_N, OFF_BOOLS, OFF_CD, OFF_CHILD_CUR, OFF_CUR, OFF_CUR_ON,
    OFF_DIR, OFF_DV, OFF_E, OFF_ECX, OFF_ENT, OFF_GCX, OFF_GM, OFF_GV, OFF_HOST, OFF_INDEX,
    OFF_KEY_LEAF, OFF_KINDS, OFF_L0_HEAD, OFF_LIST, OFF_MBITS, OFF_MCUR, OFF_MCUR_ON, OFF_N,
    OFF_NAN, OFF_NCHILD_CUR, OFF_PART, OFF_PCX, OFF_PD, OFF_PI, OFF_PIN, OFF_PLAN, OFF_PRUNE,
    OFF_PX, OFF_SLAB_PENDING, OFF_SLICE_OFF, OFF_SNAP, OFF_SPEC, OFF_STAGED_PX, OFF_STATS, OFF_TIX,
    OFF_VALID, OFF_VEC, OFF_XTAG, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL,
    SIFT_GRAN_VEC_CURSOR_SIZE, pull_field, pull_field_mut, pull_put_cell_impl, pull_spec,
};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::f2_bridge_stream::sift_f2_pull_put_nan;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_f2_storage::manifest::col_delta_idx::sift_rs_cdi_walk_group;
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_patches_all,
    sift_col_delta_patches_of,
};
use sift_pg_f2_storage::manifest::col_delta_types::CSiftCell as CdCell;
use sift_pg_f2_storage::storage::abi::base::{CColPred, CGranuleDesc, CVariantExcSummary};
use sift_pg_f2_storage::storage::abi::granule::CZone;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::part::pull_prune::{
    sift_f2_pull_prune_range, sift_rs_f2_pull_prune_all, sift_rs_f2_pull_prune_begin,
    sift_rs_f2_pull_prune_open, sift_rs_f2_pull_prune_pred_all,
};
use sift_pg_table::col::api::SiftColSchema;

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

use crate::consts::SIFT_GVIS_HEAP;
use sift_abi::col::SIFT_COLTAG_UNSURE;

static EMPTY_PLAN_SNAPSHOT: [u8; 608] = [0u8; 608];

#[inline]
pub(crate) unsafe fn pull_col_schema(
    rel: *mut HostRel,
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
    host: &CSiftF2PullHost,
    units_only: bool,
    staged_in: *const c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (index, snap, cx) = (
            pull_field::<*mut c_void>(p, OFF_INDEX),
            pull_field::<*mut sift_abi::HostSnap>(p, OFF_SNAP),
            pull_field::<*mut HostMemCtx>(p, OFF_CX_LOCAL),
        );
        let f = sift_f2as_pg_f2_rel(index.cast(), err);
        if err_failed(err) || f.is_null() {
            return;
        }
        {
            *pull_field_mut::<*const CSiftF2PullHost>(p, OFF_HOST) = host;
            *pull_field_mut::<*const u32>(p, OFF_KINDS) = (*f).kinds.cast();
            *pull_field_mut::<*const bool>(p, OFF_KEY_LEAF) = (*f).key_leaf;
            let prune = p.byte_add(OFF_PRUNE);
            let spec = p.byte_add(OFF_SPEC);
            let _ = crate::guard::run_ffi(err, || {
                sift_rs_f2_pull_prune_begin(prune, index.cast(), spec)
            });
        }
        return_on_error!(err);
        if units_only {
            {
                *pull_field_mut::<*const c_void>(p, OFF_STAGED_PX) = staged_in;
                *pull_field_mut::<*const c_void>(p, OFF_PLAN) = EMPTY_PLAN_SNAPSHOT.as_ptr().cast();
            }
        } else {
            let mut staged_px = ptr::null();
            let mut plan = ptr::null();

            sift_f2as_pg_stage_plan_init(index.cast(), snap, cx, &mut staged_px, &mut plan, err);

            return_on_error!(err);
            {
                *pull_field_mut::<*const c_void>(p, OFF_STAGED_PX) = staged_px;
                *pull_field_mut::<*const c_void>(p, OFF_PLAN) = plan;
            }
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
            return_on_error!(err, false);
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let spec = pull_spec(p);
        let cur = pull_field::<*mut u8>(p, OFF_CUR);
        let cur_on = pull_field::<*mut bool>(p, OFF_CUR_ON);
        if !close_flagged_cursors(cur, cur_on, spec.ncols.max(0) as usize, err) {
            return;
        }
        let ccur = pull_field::<*mut u8>(p, OFF_CHILD_CUR);
        let ncc = pull_field::<c_int>(p, OFF_NCHILD_CUR);
        for c in 0..ncc.max(0) as usize {
            sift_f2as_pg_vec_cursor_close(ccur.add(c * SIFT_GRAN_VEC_CURSOR_SIZE).cast(), err);

            return_on_error!(err);
        }
        *pull_field_mut::<c_int>(p, OFF_NCHILD_CUR) = 0;
        let mcur = pull_field::<*mut u8>(p, OFF_MCUR);
        let mcur_on = pull_field::<*mut bool>(p, OFF_MCUR_ON);
        let _ = close_flagged_cursors(mcur, mcur_on, spec.nmasks.max(0) as usize, err);
    }
}

/// Pure-Rust `release_pin`.
pub(crate) unsafe fn pull_release_pin(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pin = pull_field::<*mut CSiftF2PartPin>(p, OFF_PIN);
        if !pin.is_null() {
            sift_f2as_pg_pin_unhold(pin, err);
            *pull_field_mut::<*mut CSiftF2PartPin>(p, OFF_PIN) = ptr::null_mut();
        }
    }
}

/// Pure-Rust `begin_part`.
pub(crate) unsafe fn pull_begin_part(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pull_release_pin(p, err);
        let pcx = pull_field::<*mut HostMemCtx>(p, OFF_PCX);
        return_on_error!(err);
        sift_host_pg_mcxt_reset(pcx, err);
        return_on_error!(err);
        let old = sift_r3_pg_mcxt_switch(pcx);
        let stats_cache = p.byte_add(OFF_STATS + 32);
        let prev_cache = sift_f2as_pg_cache_stats_push(stats_cache);

        let ok = (|| -> bool {
            let list = { &*pull_field::<*const CSiftPlanPartList>(p, OFF_LIST) };
            let pi_ptr = pull_field_mut::<c_int>(p, OFF_PI);
            let pi = {
                let v = *pi_ptr;
                *pi_ptr = v + 1;
                v as usize
            };
            let (pd, index, e, tv) = (
                list.parts.add(pi),
                pull_field::<*mut c_void>(p, OFF_INDEX),
                pull_field::<*const CSiftPartitionEntry>(p, OFF_E),
                pull_field::<*const CSiftPartTailView>(p, OFF_TV),
            );
            let (px, mver) = (
                pull_field::<*const c_void>(p, OFF_PX),
                pull_field::<u64>(p, OFF_MANIFEST_VER),
            );
            {
                *pull_field_mut::<*const CSiftPartDesc>(p, OFF_PD) = pd
            };

            let pin = sift_f2as_pg_pin_open(index.cast(), pd, (*e).part_id as u32, true, true, err);
            if err_failed(err) || pin.is_null() {
                return false;
            }
            let (part, dir) = ((*pin).part, (*pin).gdir);
            {
                *pull_field_mut::<*mut CSiftF2PartPin>(p, OFF_PIN) = pin;
                *pull_field_mut::<*mut CSiftPart>(p, OFF_PART) = part;
                *pull_field_mut::<*const CGranuleDesc>(p, OFF_DIR) = dir;
            }
            let dv = if (*pd).dv_blk != u32::MAX {
                let d = sift_f2as_pg_pin_aux(index.cast(), pin, 0, 0, err);
                return_on_error!(err, false);
                d
            } else {
                ptr::null()
            };
            let tix = if !px.is_null() {
                let t = sift_f2as_pg_pin_aux(index.cast(), pin, 2, 0, err);
                return_on_error!(err, false);
                if t.is_null() {
                    let pgen = (*part).hdr.part_gen;

                    sift_f2as_pg_err_raise(
                        1,
                        index.cast(),
                        pgen,
                        c"The part has no usable TID index.".as_ptr(),
                        c"".as_ptr(),
                        err,
                    );

                    return false;
                }
                t
            } else {
                ptr::null()
            };
            let xc = p.byte_add(OFF_XC);
            let cd = sift_f2as_pg_cdi_snapshot_map(index.cast(), e, tv, mver, part, xc, err);
            return_on_error!(err, false);
            {
                *pull_field_mut::<*const c_void>(p, OFF_DV) = dv;
                *pull_field_mut::<*const c_void>(p, OFF_TIX) = tix;
                *pull_field_mut::<*mut CSiftColDeltaPartMap>(p, OFF_CD) = cd;
                let prune = p.byte_add(OFF_PRUNE);
                let stats = p.byte_add(OFF_STATS);
                let _ = crate::guard::run_ffi(err, || {
                    sift_rs_f2_pull_prune_open(prune, index.cast(), pin.cast(), cd.cast(), stats)
                });
            }
            !err_failed(err)
        })();

        sift_f2as_pg_cache_stats_pop(prev_cache);
        if ok {
            sift_f2_pull_ahead_reset(p);
        }
        sift_r3_pg_mcxt_switch(old);
    }
}

unsafe fn pending_head(
    p: *mut c_void,
    ecx: *mut HostMemCtx,
    part_id: u64,
    pd_head: u32,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::HostPendingIndex {
    unsafe {
        let old = sift_r3_pg_mcxt_switch(ecx);
        let index = pull_field::<*mut HostRel>(p, OFF_INDEX);
        let snap = pull_field(p, OFF_SNAP);
        let staged = pull_field(p, OFF_STAGED_PX);
        let px = sift_f2as_pg_pending_head(index, part_id, pd_head, snap, staged, err);
        sift_r3_pg_mcxt_switch(old);
        px
    }
}

/// Pure-Rust `begin_entry`.
pub(crate) unsafe fn pull_begin_entry(p: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ecx = pull_field::<*mut HostMemCtx>(p, OFF_ECX);
        sift_host_pg_mcxt_reset(ecx, err);
        return_on_error!(err);
        let plan = { pull_field::<*const c_void>(p, OFF_PLAN) };
        let ent = (pull_field::<c_int>(p, OFF_ENT)) as usize;
        let (parts_arr, tails_arr, lists_arr) = (
            rd_off::<*const CSiftPartitionEntry>(plan, OFF_PLAN_PARTITIONS),
            rd_off::<*const CSiftPartTailView>(plan, OFF_PLAN_TAILS),
            rd_off::<*const CSiftPlanPartList>(plan, OFF_PLAN_PARTLISTS),
        );
        let (mver, e, tv, list) = (
            rd_off::<u64>(plan, OFF_PLAN_MVER),
            parts_arr.add(ent),
            tails_arr.add(ent),
            lists_arr.add(ent),
        );
        let l0_head = (*tv).l0_head;
        let spec = pull_spec(p);
        let slab_pending = !spec.skip_slabs && l0_head != u32::MAX;
        {
            *pull_field_mut::<*const CSiftPartitionEntry>(p, OFF_E) = e;
            *pull_field_mut::<*const CSiftPartTailView>(p, OFF_TV) = tv;
            *pull_field_mut::<u64>(p, OFF_MANIFEST_VER) = mver;
            *pull_field_mut::<*const CSiftPlanPartList>(p, OFF_LIST) = list;
            *pull_field_mut::<c_int>(p, OFF_PI) = 0;
            *pull_field_mut::<u32>(p, OFF_L0_HEAD) = l0_head;
            *pull_field_mut::<bool>(p, OFF_SLAB_PENDING) = slab_pending;
        }
        let px = pending_head(p, ecx, (*e).part_id, (*tv).pd_head, err);
        return_on_error!(err);
        {
            *pull_field_mut::<*const sift_abi::HostPendingIndex>(p, OFF_PX) = px;
            *pull_field_mut::<c_int>(p, OFF_ENT) = (ent + 1) as c_int;
        }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (cur_e, unit_e_ptr, unit_tv_ptr) = (
            pull_field::<*const CSiftPartitionEntry>(p, OFF_E),
            p.byte_add(OFF_UNIT_E).cast::<CSiftPartitionEntry>(),
            p.byte_add(OFF_UNIT_TV).cast::<CSiftPartTailView>(),
        );
        let ref_pid = rd_off::<u64>(ref_p, OFF_PAR_PART_ID);
        let same_entry = !cur_e.is_null() && (*unit_e_ptr).part_id == ref_pid;
        sift_f2as_pg_par_ref_unpack(ref_p, unit_e_ptr, unit_tv_ptr);
        let (ref_mver, ref_l0, ref_mgen) = (
            rd_off::<u64>(ref_p, OFF_PAR_MVER),
            rd_off::<u32>(ref_p, OFF_PAR_L0_HEAD),
            rd_off::<u64>(ref_p, OFF_PAR_MGEN),
        );
        let ref_flags = u32::from(rd_off::<u16>(ref_p, OFF_PAR_HDR_FLAGS));
        let ref_gbase = rd_off::<u32>(ref_p, OFF_PAR_G_BASE);
        {
            *pull_field_mut::<*const CSiftPartitionEntry>(p, OFF_E) = unit_e_ptr;
            *pull_field_mut::<*const CSiftPartTailView>(p, OFF_TV) = unit_tv_ptr;
            *pull_field_mut::<u64>(p, OFF_MANIFEST_VER) = ref_mver;
            *pull_field_mut::<u32>(p, OFF_L0_HEAD) = ref_l0;
        }
        if !same_entry {
            let ecx = pull_field::<*mut HostMemCtx>(p, OFF_ECX);
            sift_host_pg_mcxt_reset(ecx, err);
            return_on_error!(err);
            let px = pending_head(p, ecx, (*unit_e_ptr).part_id, (*unit_tv_ptr).pd_head, err);
            return_on_error!(err);
            {
                *pull_field_mut::<*const sift_abi::HostPendingIndex>(p, OFF_PX) = px;
                *pull_field_mut::<*mut CSiftPart>(p, OFF_UNIT_PART) = ptr::null_mut();
            }
        }
        let slab_pending = (ref_flags & SIFT_PAR_PART_L0_SLAB as u32) != 0;
        let unit_pd_ptr = p.byte_add(OFF_UNIT_PD).cast::<CSiftPartDesc>();
        let unit_list_ptr = p.byte_add(OFF_UNIT_LIST).cast::<CSiftPlanPartList>();
        {
            *pull_field_mut::<*mut CSiftPart>(p, OFF_PART) = ptr::null_mut();
            *pull_field_mut::<bool>(p, OFF_SLAB_PENDING) = slab_pending;
            *unit_list_ptr = CSiftPlanPartList {
                part_id: ref_pid,
                manifest_gen: ref_mgen,
                nparts: 1,
                parts: unit_pd_ptr,
            };
            *pull_field_mut::<*const CSiftPlanPartList>(p, OFF_LIST) = unit_list_ptr;
            *pull_field_mut::<c_int>(p, OFF_PI) = 1;
        }
        if !slab_pending {
            let ref_desc = rd_off::<CSiftPartDesc>(ref_p, OFF_PAR_DESC);
            let unit_part = pull_field::<*mut CSiftPart>(p, OFF_UNIT_PART);
            if unit_part.is_null() || (*unit_pd_ptr).part_gen != ref_desc.part_gen {
                *unit_pd_ptr = ref_desc;
                *pull_field_mut::<c_int>(p, OFF_PI) = 0;

                pull_begin_part(p, err);
                return_on_error!(err);
                let part = pull_field::<*mut CSiftPart>(p, OFF_PART);
                *pull_field_mut::<*mut CSiftPart>(p, OFF_UNIT_PART) = part;
            }
            let up = pull_field::<*mut CSiftPart>(p, OFF_UNIT_PART);

            *pull_field_mut::<*mut CSiftPart>(p, OFF_PART) = up;
            let prune = p.byte_add(OFF_PRUNE);
            sift_f2_pull_prune_range(prune, ref_gbase + first, ref_gbase + first + n);
            sift_f2_pull_ahead_reset(p);
        }
    }
}

/// Pure-Rust `granule_answered`.
pub(crate) unsafe fn pull_granule_answered(p: *const c_void, g: u32, err: *mut SiftErrBuf) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let spec = pull_spec(p);
        if spec.gran_sink.is_none() {
            return false;
        }
        let dv = { pull_field::<*const c_void>(p, OFF_DV) };
        let dg = if !dv.is_null() {
            sift_f2as_pg_dv_granule(dv, g)
        } else {
            ptr::null()
        };
        let prune_ptr = p.byte_add(OFF_PRUNE);
        let (npred, pred_ptr, zones_ptr, exc_ptr) = (
            rd_off::<c_int>(prune_ptr, 8),
            rd_off::<*const CColPred>(prune_ptr, 16),
            rd_off::<*const *const CZone>(prune_ptr, 3504),
            rd_off::<*const CVariantExcSummary>(prune_ptr, 3552),
        );
        let (nexc, patch_ptr, npatch) = (
            rd_off::<c_int>(prune_ptr, 3560),
            rd_off::<*const CVariantExcSummary>(prune_ptr, 3568),
            rd_off::<c_int>(prune_ptr, 3576),
        );
        let np = npred.max(0) as usize;
        let mut zones_vec: Vec<*const SiftZone> = Vec::new();
        let mut excs_vec: Vec<bool> = Vec::new();
        if np > 0 && !zones_ptr.is_null() {
            zones_vec.resize(np, ptr::null());
            excs_vec.resize(np, false);
            for k in 0..np {
                let (col, zk) = ((*pred_ptr.add(k)).col, *zones_ptr.add(k));
                zones_vec[k] = if !zk.is_null() {
                    zk.add(g as usize).cast()
                } else {
                    ptr::null()
                };
                let has_exc = nexc > 0 && sift_f2_exc_has(exc_ptr, nexc, g, col);
                let has_pat = npatch > 0 && sift_f2_exc_has(patch_ptr, npatch, g, col);
                excs_vec[k] = has_exc || has_pat;
            }
        }
        let index = pull_field::<*mut c_void>(p, OFF_INDEX);
        let schema = pull_col_schema(index.cast(), err);
        return_on_error!(err, false);
        let (dir, cd, px) = (
            pull_field::<*const CGranuleDesc>(p, OFF_DIR),
            pull_field::<*mut CSiftColDeltaPartMap>(p, OFF_CD),
            pull_field::<*const sift_abi::HostPendingIndex>(p, OFF_PX),
        );
        let tix = { pull_field::<*const CSiftTidIndexEntry>(p, OFF_TIX) };
        let pend_hit = !px.is_null() && !tix.is_null() && pdel_may_hit(px, tix.add(g as usize));
        let mut rows_pass = false;
        let _ = crate::guard::run_ffi(err, || {
            sift_rs_f2_pull_prune_all(prune_ptr.cast_mut(), g, &mut rows_pass)
        });
        return_on_error!(err, false);
        let offer = CSiftF2GranOffer {
            rel: index.cast(),
            part: { pull_field::<*const c_void>(p, OFF_PART).cast() },
            desc: { pull_field::<*const CSiftPartDescHead>(p, OFF_PD) },
            schema,
            g,
            gd: dir.add(g as usize),
            dead: dg,
            snap: pull_field::<*mut c_void>(p, OFF_SNAP).cast(),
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
            patch: sift_f2as_pg_cdi_changes(cd, g).cast(),
            patch_attno: ptr::null(),
            px,
            vis: SIFT_GVIS_HEAP as u32,
            phys: ptr::null(),
            rows_pass,
        };
        sift_f2as_pg_call_gran_sink(spec.gran_sink, spec.gran_arg, &offer, err)
    }
}

/// Pure-Rust `read_ahead_prefetch`.
pub(crate) unsafe fn pull_read_ahead_prefetch(
    p: *mut c_void,
    spans: *const [u32; 2],
    ns: c_int,
    err: *mut SiftErrBuf,
) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let part = { pull_field::<*const CSiftPart>(p, OFF_PART) };
        let ncols = (*part).hdr.ncols.max(1) as usize;
        let mut want = vec![false; ncols];
        let prune_ptr = p.byte_add(OFF_PRUNE);
        let (npred, pred_ptr, index) = (
            rd_off::<c_int>(prune_ptr, 8),
            rd_off::<*const CColPred>(prune_ptr, 16),
            pull_field::<*mut c_void>(p, OFF_INDEX),
        );
        if npred > 0 {
            let schema = pull_col_schema(index.cast(), err);
            if err_failed(err) || schema.is_null() {
                return 0;
            }
            let cols = (*schema).cols;
            let ahead_n = (pull_field::<c_int>(p, OFF_AHEAD_N)).max(0) as usize;
            let ahead = p.byte_add(OFF_AHEAD).cast::<u32>();
            let mut have_narrow = false;
            let np = npred as usize;
            let mut all_pred = vec![true; np];
            for k in 0..np {
                let col = (*pred_ptr.add(k)).col;
                let st = (*cols.add(col as usize)).store;
                let mut all = true;
                for &g in sift_pg_base::guard::opt_slice(ahead, ahead_n) {
                    let mut ok = false;
                    let _ = sift_rs_f2_pull_prune_pred_all(prune_ptr, g, k as c_int, &mut ok, err);
                    return_on_error!(err, 0);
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
                let col = (*pred_ptr.add(k)).col;
                let st = (*cols.add(col as usize)).store;
                let is_narrow = st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8;
                if (have_narrow && !is_narrow) || all_pred[k] {
                    continue;
                }
                if col >= 0 && (col as usize) < ncols {
                    want[col as usize] = true;
                }
            }
        } else {
            let spec = pull_spec(p);
            mark_spec_col_mask_leaves(p, &mut want);
            for sg in sift_pg_base::guard::opt_slice(spec.group, spec.ngroups.max(0) as usize) {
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
        let dir = { pull_field::<*const CGranuleDesc>(p, OFF_DIR) };

        sift_f2as_pg_prefetch_cols(index.cast(), part, dir, spans, ns, want.as_ptr(), true, err)
    }
}

/* ---- Pure-Rust col-delta patch application for sink_ext_slice & sink_ext_granule ---- */

unsafe fn own_valid(p: *mut c_void, i: usize, cnt: u16) {
    let (vec_arr, valid_arr) = unsafe {
        (
            pull_field::<*mut CSiftVec>(p, OFF_VEC),
            pull_field::<*mut *mut u64>(p, OFF_VALID),
        )
    };
    let (v, pv) = unsafe { (&mut *vec_arr.add(i), *valid_arr.add(i)) };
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
    let (cs, vec_arr) = unsafe { (*spec.col.add(idx), pull_field::<*mut CSiftVec>(p, OFF_VEC)) };
    let v = unsafe { &mut *vec_arr.add(idx) };
    let ju = usize::from(j);
    if cs.jtype {
        let xtag = unsafe { pull_field::<*mut *mut u8>(p, OFF_XTAG) };
        if unsafe { (*xtag.add(idx)).is_null() } {
            let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
            let n = unsafe { pull_field::<u32>(p, OFF_N) }.max(1) as usize;
            let buf = unsafe { host_alloc_in(gcx, n, 1, false) }.cast::<u8>();
            unsafe { *xtag.add(idx) = buf };
            let gv = unsafe { p.byte_add(OFF_GV) };
            unsafe { sift_f2as_pg_gran_read(gv, cs.leaf, 2, buf.cast(), ptr::null_mut(), 0, err) };
            return_on_error!(err);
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
        return_on_error!(err);
    }
    let is_bools = unsafe { !(*pull_field::<*mut *mut i64>(p, OFF_BOOLS).add(idx)).is_null() };
    unsafe { pull_put_cell_impl(p, v.r#type, v.data, u32::from(j), cell, is_bools, err) };
    return_on_error!(err);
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
    let cl = unsafe { &*cell };
    unsafe { put_patch(c.p, c.col, c.j, cl.isnull, cl.tag, cl, c.err) };
}

unsafe fn for_each_cd_patch(
    gm: *const CSiftColDeltaGranMap,
    attno: Option<i16>,
    want_grp: bool,
    off: u16,
    end: u16,
    mut body: impl FnMut(
        *const sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch,
    ) -> bool,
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
            let _ = crate::guard::run_ffi(err, || {
                sift_rs_cdi_walk_group(pt, patch_col_grp_cb, ptr::from_mut(&mut ctx).cast())
            });
            !err_failed(err)
        });
    }
    return_on_error!(err);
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
                i: pd.val_bits as i64,
                f: f64::from_bits(pd.val_bits),
                s: pd.val_bits as usize as *const c_char,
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
    let cl = unsafe { &*cell };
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
            let _ = crate::guard::run_ffi(err, || {
                sift_rs_cdi_walk_group(pt, patch_mask_grp_cb, ptr::from_mut(&mut ctx).cast())
            });
            !err_failed(err)
        });
    }
}

pub(crate) use crate::sink::helpers::{
    advance_entry_check, advance_part_check, child_can_dict, pull_poison_group_patches,
    rowbuf_key_present, rowbuf_payload,
};
