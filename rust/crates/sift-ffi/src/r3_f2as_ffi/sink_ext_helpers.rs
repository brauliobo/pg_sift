//! Split from `sink_ext_patch.rs` (poison_group_patches, rowbuf/dict/advance helpers).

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

use sift_abi::col::SIFT_COLTAG_UNSURE;

#[inline]
/// Pure-Rust `poison_group_patches`.
pub(crate) unsafe fn pull_poison_group_patches(p: *mut c_void) {
    let gm = unsafe { pull_field::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
    if gm.is_null() {
        return;
    }
    let n = unsafe { pull_field::<u32>(p, OFF_N) };
    let spec = unsafe { pull_spec(p) };
    let poison = unsafe { pull_field::<*mut u64>(p, OFF_POISON) };
    let mut it = cd_patch_iter_empty();
    unsafe { sift_col_delta_patches_all(&mut it, gm) };
    loop {
        let pt = unsafe { cd_patch_next(&mut it) };
        if pt.is_null() {
            break;
        }
        let de = unsafe { &*pt };
        if u32::from(de.row_ordinal) >= n {
            continue;
        }
        let mut touches = false;
        for g in 0..spec.ngroups.max(0) as usize {
            if touches {
                break;
            }
            let sg = unsafe { &*spec.group.add(g) };
            if sg.image != 0 {
                continue;
            }
            let gl = sg.leaf as i16;
            if (de.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 || (gl >= 0 && de.attnum == gl + 1) {
                touches = true;
                break;
            }
            for c in 0..sg.nchild.max(0) as usize {
                let cl = sg.child[c].leaf as i16;
                if cl >= 0 && de.attnum == cl + 1 {
                    touches = true;
                    break;
                }
            }
        }
        if touches {
            let r = usize::from(de.row_ordinal);
            unsafe { *poison.add(r >> 6) |= 1u64 << (r & 63) };
        }
    }
}

/// Pure-Rust `rowbuf_payload`.
pub(crate) unsafe fn rowbuf_payload(
    rb: *const CSiftRowBuf,
    c: c_int,
    at: u32,
    len_out: *mut u32,
) -> *const c_char {
    let r = unsafe { &*rb };
    let cu = c as usize;
    let au = at as usize;
    if r.tag.is_null()
        || unsafe { (*r.tag.add(cu)).is_null() }
        || r.xpay.is_null()
        || unsafe { (*r.xpay.add(cu)).is_null() }
    {
        return ptr::null();
    }
    let tg = unsafe { *(*r.tag.add(cu)).add(au) };
    if !(1..=4).contains(&tg) {
        return ptr::null();
    }
    unsafe {
        *len_out = *(*r.xplen.add(cu)).add(au);
        *(*r.xpay.add(cu)).add(au)
    }
}

/// Pure-Rust `rowbuf_key_present`.
pub(crate) unsafe fn rowbuf_key_present(rb: *const CSiftRowBuf, c: c_int, at: u32) -> bool {
    let r = unsafe { &*rb };
    let cu = c as usize;
    let au = at as usize;
    let isnull = unsafe { *(*r.isnull.add(cu)).add(au) };
    let tag = if !r.tag.is_null() && !unsafe { (*r.tag.add(cu)).is_null() } {
        unsafe { *(*r.tag.add(cu)).add(au) }
    } else {
        0
    };
    key_row_present(isnull, tag)
}

/// Pure-Rust check for `sift_r3_pg_sink_child_can_dict`.
pub(crate) unsafe fn child_can_dict(p: *const c_void, leaf: c_int) -> bool {
    if leaf < 0 {
        return false;
    }
    let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
    let hdr = unsafe { rd_off::<*const c_void>(gv, crate::r3_f2as_ffi::pg_leaf::OFF_GV_HDR) };
    if hdr.is_null() {
        return false;
    }
    let nchunks = unsafe { rd_off::<u16>(hdr, crate::r3_f2as_ffi::pg_leaf::OFF_GHDR_NCHUNKS) };
    if (leaf + 1) as u16 >= nchunks {
        return false;
    }
    let flags_off = crate::r3_f2as_ffi::pg_leaf::OFF_GHDR_CHUNKS
        + ((leaf + 1) as usize) * crate::r3_f2as_ffi::pg_leaf::CHUNK_REF_SIZE
        + crate::r3_f2as_ffi::pg_leaf::OFF_CREF_FLAGS;
    let flags = unsafe { rd_off::<u16>(hdr, flags_off) };
    if (flags & crate::r3_f2as_ffi::pg_leaf::SIFT_CHUNK_HAS_OVERFLOW) != 0 {
        return false;
    }
    let gm = unsafe { pull_field::<*const CSiftColDeltaGranMap>(p, OFF_GM) };
    if !gm.is_null() {
        let mut it = cd_patch_iter_empty();
        unsafe { sift_col_delta_patches_of(&mut it, gm, (leaf + 1) as i16) };
        if !unsafe { cd_patch_next(&mut it) }.is_null() {
            return false;
        }
    }
    true
}

/// Pure-Rust `sift_f2_pull_advance_part_check`.
pub(crate) unsafe fn advance_part_check(p: *const c_void) -> Option<u64> {
    let e = unsafe { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
    if e.is_null() {
        return None;
    }
    let pi = unsafe { pull_field::<c_int>(p, OFF_PI) };
    let list = unsafe { &*pull_field::<*const CSiftPlanPartList>(p, OFF_LIST) };
    if pi < list.nparts {
        Some(unsafe { (*list.parts.add(pi as usize)).part_gen })
    } else {
        None
    }
}

/// Pure-Rust `sift_f2_pull_advance_entry_check`.
pub(crate) unsafe fn advance_entry_check(p: *const c_void) -> bool {
    let ent = unsafe { pull_field::<c_int>(p, OFF_ENT) };
    let plan = unsafe { pull_field::<*const c_void>(p, OFF_PLAN) };
    let nparts = unsafe { rd_off::<c_int>(plan, OFF_PLAN_NPARTITIONS) };
    ent < nparts
}
