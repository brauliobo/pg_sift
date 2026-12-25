//! Granule/slab iteration and slice framing for `src/col/f2/sink/ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_f2_agg::scan::{
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_UNKNOWN, init_live_mask,
    live_any, live_slice_any, pull_array_unheld, pull_gen_skipped,
};
use sift_vec::VEC_LEN;

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartitionEntry, CSiftRowBuf};
use crate::f2d_storage_ffi::pull_prune_ffi::{
    sift_f2_pull_elem_runs, sift_rs_f2_pull_prune_elems, sift_rs_f2_pull_prune_entry,
    sift_rs_f2_pull_prune_part, sift_rs_f2_pull_prune_rows,
};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::sink_ext_image::sift_f2_pull_image_group;
use crate::r3_f2_fm_ffi::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap};
use crate::r3_f2as_ffi::agg_small::{CSiftF2ExtBatch, CSiftVexprMaskIn};
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftLazyGranule, CSiftPlanPartList, CSiftTidIndexEntry, OFF_PLAN_PARTITIONS, cdi_gran_remaps,
    pdel_may_hit, rd_off, sift_f2as_pg_array_layout_valid, sift_f2as_pg_cdi_changes,
    sift_f2as_pg_cdi_remap_tids, sift_f2as_pg_dv_granule, sift_f2as_pg_dv_mask64,
    sift_f2as_pg_f2_rel, sift_f2as_pg_gran_read, sift_f2as_pg_l0_slab_read,
    sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open, sift_r3_pg_mcxt_switch,
};
use crate::r3_f2as_ffi::sink_ext_child::{
    pull_decode_groups_impl, pull_next_granule_impl, pull_read_slab_impl,
};
use crate::r3_f2as_ffi::sink_ext_core::{
    pull_no_layout_impl, pull_reset_granule_impl, zero_layout,
};
use crate::r3_f2as_ffi::sink_ext_patch::{
    advance_entry_check, advance_part_check, pull_begin_entry, pull_begin_part,
    pull_poison_group_patches,
};
use crate::r3_f2as_ffi::sink_ext_slice::{
    CPullGroup, CSiftArrayLayout, CSiftF2ElemStream, CSiftF2PullHost, OFF_CD, OFF_CHUNKS, OFF_DIR,
    OFF_DV, OFF_E, OFF_ENT, OFF_ES, OFF_G, OFF_GCX, OFF_GCX_GEN, OFF_GM, OFF_GRP, OFF_GV, OFF_HOST,
    OFF_INDEX, OFF_IS_SLAB, OFF_KEY_LEAF, OFF_LG, OFF_LIST, OFF_LIVE, OFF_MASKS, OFF_N, OFF_OFF,
    OFF_OUT, OFF_PART, OFF_PD, OFF_PI, OFF_PLAN, OFF_POISON, OFF_PRUNE, OFF_PX, OFF_RB,
    OFF_SLAB_PENDING, OFF_SLAB_VISIBLE, OFF_SLICE_OFF, OFF_SNAP, OFF_STAGED_PX, OFF_STATS, OFF_TBL,
    OFF_TIDS, OFF_TIX, OFF_VEC, STAT_DIRTY_ROWS, STAT_ELEM_DICT_SKIPPED, STAT_ELEM_ELIDED,
    STAT_ELEM_SKIPPED, STAT_GRANULES_READ, STAT_PARTITIONS_SKIPPED, STAT_PARTS_SKIPPED, pull_field,
    pull_field_mut, pull_index_fill_slice_impl, pull_index_payload_impl, pull_spec, pull_stat_add,
};
use crate::r3_f2as_ffi::sink_ext_table::{
    pull_table_advance_impl, pull_table_fill_slice_impl, pull_table_payload_impl,
};
use crate::r3_f2as_ffi::{err_failed, finish_out};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};

// 512 words (4 KiB) provides headroom for `sift_rs_f2_pull_prune_rows` (`f2d_storage_ffi`).
const PULL_LIVE_MIN_WORDS: usize = 512;
const SIFT_F2_ELEMS_MAYBE: u32 = 0;
const SIFT_F2_ELEMS_NONE_DICT: u32 = 2;

#[allow(clippy::too_many_arguments)]
unsafe fn poison_live_by_tag(
    p: *mut c_void,
    leaf: c_int,
    tag: *mut u8,
    words: usize,
    p_live: *const u64,
    p_poison: *mut u64,
    old_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
    pred: impl Fn(u8) -> bool,
) -> bool {
    let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
    unsafe { sift_f2as_pg_gran_read(gv, leaf, 2, tag.cast(), ptr::null_mut(), 0, err) };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old_cx) };
        return false;
    }
    for w in 0..words {
        let mut bits = unsafe { *p_live.add(w) };
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + b;
            let tg = unsafe { *tag.add(r) };
            if pred(tg) {
                unsafe { *p_poison.add(w) |= 1u64 << b };
            }
        }
    }
    true
}

unsafe extern "C" {
    fn sift_f2e_pg_pdel_idx_has(px: *const c_void, tid: u64) -> bool;
}

unsafe fn init_live_in_gcx(p: *mut c_void, dead: Option<&[u64]>) -> *mut u64 {
    // SAFETY: reads `p->n`.
    let n = unsafe { pull_field::<u32>(p, OFF_N) };
    let words = (n as usize).div_ceil(64);
    let alloc_words = words.max(PULL_LIVE_MIN_WORDS) + 1;
    // SAFETY: allocates zeroed live bitmap in current context (`gcx`).
    let p_live = unsafe { host_alloc_in(ptr::null_mut(), alloc_words * size_of::<u64>(), 8, true) }
        .cast::<u64>();
    if !p_live.is_null() {
        // SAFETY: `p_live` has `alloc_words` elements.
        let sl = unsafe { slice::from_raw_parts_mut(p_live, alloc_words) };
        init_live_mask(dead, n, sl);
    }
    // SAFETY: stores `p->live`.
    unsafe { *pull_field_mut::<*mut u64>(p, OFF_LIVE) = p_live };
    p_live
}

unsafe fn apply_pending_deletes(p: *mut c_void, any_tid: bool) {
    // SAFETY: reads `p->px`, `p->n`, `p->live`, `p->tids`.
    let px = unsafe { pull_field::<*const c_void>(p, OFF_PX) };
    if px.is_null() || !any_tid {
        return;
    }
    // SAFETY: reads `p->n`.
    let n = unsafe { pull_field::<u32>(p, OFF_N) } as usize;
    // SAFETY: reads `p->live`.
    let p_live = unsafe { pull_field::<*mut u64>(p, OFF_LIVE) };
    // SAFETY: reads `p->tids`.
    let tids = unsafe { pull_field::<*const u64>(p, OFF_TIDS) };
    let words = n.div_ceil(64);
    for w in 0..words {
        // SAFETY: `w < words`.
        let mut bits = unsafe { *p_live.add(w) };
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + b;
            // SAFETY: `r < n` within `tids`, pure pending-delete check.
            if unsafe { sift_f2e_pg_pdel_idx_has(px, *tids.add(r)) } {
                // SAFETY: clears bit `b` in word `w`.
                unsafe { *p_live.add(w) &= !(1u64 << b) };
            }
        }
    }
}

unsafe fn begin_granule(p: *mut c_void, err: *mut SiftErrBuf) -> bool {
    unsafe { pull_reset_granule_impl(p, err) };
    if err_failed(err) {
        return false;
    }
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    let old = unsafe { sift_r3_pg_mcxt_switch(gcx) };
    unsafe {
        *pull_field_mut::<bool>(p, OFF_IS_SLAB) = false;
        *pull_field_mut::<bool>(p, OFF_SLAB_VISIBLE) = false;
    }

    let mut dead = [0u64; SIFT_DV_MASK_WORDS];
    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let part = unsafe { pull_field::<*const CSiftPart>(p, OFF_PART) };
    let g = unsafe { pull_field::<u32>(p, OFF_G) };
    let dir = unsafe { pull_field::<*const CGranuleDesc>(p, OFF_DIR) };
    let dv = unsafe { pull_field::<*const c_void>(p, OFF_DV) };
    let snap = unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) };
    let lg = unsafe { p.cast::<u8>().add(OFF_LG).cast::<CSiftLazyGranule>() };
    let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
    let dg = if !dv.is_null() {
        unsafe { sift_f2as_pg_dv_granule(dv, g) }
    } else {
        ptr::null()
    };
    unsafe {
        sift_f2as_pg_lazy_gran_open(index, part, g, dir.add(g as usize), lg, gv, err);
    }
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return false;
    }
    let nrows = u32::from(unsafe { (*lg).gd.nrows });
    let any_dead =
        !dg.is_null() && unsafe { sift_f2as_pg_dv_mask64(dg, snap, dead.as_mut_ptr(), err) } > 0;
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return false;
    }
    // SAFETY: writes `p->n` and `p->off`.
    unsafe {
        *pull_field_mut::<u32>(p, OFF_N) = nrows;
        *pull_field_mut::<u32>(p, OFF_OFF) = 0;
    }
    if any_dead {
        // SAFETY: updates dirty row stats.
        unsafe { pull_stat_add(p, STAT_DIRTY_ROWS, i64::from(nrows)) };
    }
    // SAFETY: initializes `p->live` from optional `dead`.
    let p_live = unsafe { init_live_in_gcx(p, if any_dead { Some(&dead) } else { None }) };
    let words = (nrows as usize).div_ceil(64);
    // SAFETY: checks if any live row survives DV.
    let alive =
        !p_live.is_null() && live_any(unsafe { slice::from_raw_parts(p_live, words) }, nrows);
    if !alive {
        // SAFETY: increments `granules_read` and restores context.
        unsafe {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            sift_r3_pg_mcxt_switch(old);
        }
        return false;
    }
    let prune = unsafe { p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>() };
    let _ = unsafe { sift_rs_f2_pull_prune_rows(prune, lg.cast(), gv, g, p_live, err) };
    if err_failed(err) {
        // SAFETY: restores context.
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return false;
    }
    // SAFETY: checks if any live row survives row pruning.
    if !live_any(unsafe { slice::from_raw_parts(p_live, words) }, nrows) {
        // SAFETY: increments `granules_read` and restores context.
        unsafe {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            sift_r3_pg_mcxt_switch(old);
        }
        return false;
    }

    // Load head chunks: `_tid` (0) + group length leaves.
    // SAFETY: reads `p->spec` and `p->chunks`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: reads `p->chunks`.
    let chunks = unsafe { pull_field::<*mut c_int>(p, OFF_CHUNKS) };
    let mut nc = 0i32;
    // SAFETY: writes chunk 0 (`SIFT_COL_TID_IDX`).
    unsafe { *chunks.add(nc as usize) = 0 };
    nc += 1;
    for g in 0..spec.ngroups.max(0) as usize {
        // SAFETY: `g < spec.ngroups`.
        let gl = unsafe { (*spec.group.add(g)).leaf };
        if gl >= 0 {
            // SAFETY: writes group leaf chunk.
            unsafe { *chunks.add(nc as usize) = gl + 1 };
            nc += 1;
        }
    }
    // SAFETY: loads head chunks.
    unsafe { sift_f2as_pg_lazy_gran_load(index, lg, chunks, nc, err) };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return false;
    }

    // Load TIDs + apply col-delta TID remapping & pending deletes.
    let tids = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (nrows as usize).max(1) * size_of::<u64>(),
            8,
            false,
        )
    }
    .cast::<u64>();
    unsafe { sift_f2as_pg_gran_read(gv, 0, 0, tids.cast(), ptr::null_mut(), 0, err) };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return false;
    }
    let cd = unsafe { pull_field::<*mut CSiftColDeltaPartMap>(p, OFF_CD) };
    let gm = unsafe { sift_f2as_pg_cdi_changes(cd, g) };
    unsafe { *pull_field_mut::<*const CSiftColDeltaGranMap>(p, OFF_GM) = gm };
    if !gm.is_null() {
        unsafe { sift_f2as_pg_cdi_remap_tids(gm, tids, nrows as c_int, err) };
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return false;
        }
    }
    let px = unsafe { pull_field::<*const c_void>(p, OFF_PX) };
    let tix = unsafe { pull_field::<*const CSiftTidIndexEntry>(p, OFF_TIX) };
    let any_pdel = unsafe { cdi_gran_remaps(gm) }
        || (!px.is_null() && !tix.is_null() && unsafe { pdel_may_hit(px, tix.add(g as usize)) });
    // SAFETY: stores `p->tids` and applies pending deletes.
    unsafe {
        *pull_field_mut::<*const u64>(p, OFF_TIDS) = tids;
        apply_pending_deletes(p, any_pdel);
    }
    // SAFETY: checks if any live row survives pending deletes.
    if !live_any(unsafe { slice::from_raw_parts(p_live, words) }, nrows) {
        // SAFETY: increments `granules_read` and restores context.
        unsafe {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            sift_r3_pg_mcxt_switch(old);
        }
        return false;
    }

    if spec.ngroups > 0 {
        // `begin_layout(p)`
        // SAFETY: allocates zeroed `p->poison`.
        let p_poison =
            unsafe { host_alloc_in(ptr::null_mut(), (words + 1) * size_of::<u64>(), 8, true) }
                .cast::<u64>();
        // SAFETY: stores `p->poison`.
        unsafe { *pull_field_mut::<*mut u64>(p, OFF_POISON) = p_poison };
        // SAFETY: reads `p->grp`.
        let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
        for g in 0..spec.ngroups {
            let gu = g as usize;
            // SAFETY: `gu < spec.ngroups`.
            let sg = unsafe { &*spec.group.add(gu) };
            if sg.image != 0 {
                // SAFETY: decodes image group via `f2e_f2agg_ffi::sink_ext_image`.
                unsafe { sift_f2_pull_image_group(p, g) };
            } else {
                // SAFETY: `gu < spec.ngroups`.
                let gr = unsafe { &mut *grp_arr.add(gu) };
                // SAFETY: allocates zeroed `doc_valid`.
                gr.doc_valid = unsafe {
                    host_alloc_in(ptr::null_mut(), (words + 1) * size_of::<u64>(), 8, true)
                }
                .cast::<u64>();
                let has_lay = sg.leaf >= 0
                    && unsafe {
                        sift_f2as_pg_array_layout_valid(gv, sg.leaf, &mut gr.lay, gr.doc_valid, err)
                    };
                if err_failed(err) {
                    unsafe { sift_r3_pg_mcxt_switch(old) };
                    return false;
                }
                gr.has_layout = has_lay;
                if !has_lay {
                    unsafe { pull_no_layout_impl(p, g) };
                } else {
                    // SAFETY: reads tags for array length leaf and poisons unheld live rows.
                    let tag = unsafe {
                        host_alloc_in(ptr::null_mut(), (nrows as usize).max(1), 1, false)
                    }
                    .cast::<u8>();
                    // SAFETY: reads tags and poisons matching live rows.
                    if !unsafe {
                        poison_live_by_tag(
                            p,
                            sg.leaf,
                            tag,
                            words,
                            p_live,
                            p_poison,
                            old,
                            err,
                            |tg| {
                                pull_array_unheld(
                                    tg,
                                    sg.absent_empty,
                                    SIFT_COLTAG_UNKNOWN,
                                    SIFT_COLTAG_NONE,
                                    SIFT_COLTAG_ROOTKEY,
                                )
                            },
                        )
                    } {
                        return false;
                    }
                    gr.n_elems = gr.lay.n_elems;
                }
            }
        }
        for w in 0..words {
            // SAFETY: intersects `poison` with `live`.
            unsafe { *p_poison.add(w) &= *p_live.add(w) };
        }
        // SAFETY: poisons rows touched by col-delta array patches.
        unsafe { pull_poison_group_patches(p) };
    }

    // Element-level predicate pruning.
    let mut elems = SIFT_F2_ELEMS_MAYBE;
    if spec.nelem_pred > 0 {
        let gr0 = unsafe { &*pull_field::<*mut CPullGroup>(p, OFF_GRP) };
        if gr0.has_layout {
            let mut out_e = 0i32;
            let _ =
                unsafe { sift_rs_f2_pull_prune_elems(prune, gv, g, gr0.n_elems, &mut out_e, err) };
            elems = out_e as u32;
        }
    }
    if err_failed(err) {
        // SAFETY: restores context.
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return false;
    }
    if elems != SIFT_F2_ELEMS_MAYBE {
        // SAFETY: checks if any live row is poisoned.
        let p_poison = unsafe { pull_field::<*mut u64>(p, OFF_POISON) };
        let mut any_lp = false;
        if !p_poison.is_null() {
            for w in 0..words {
                // SAFETY: `w < words`.
                if unsafe { (*p_live.add(w) & *p_poison.add(w)) != 0 } {
                    any_lp = true;
                    break;
                }
            }
        }
        if !any_lp {
            let stat_off = if elems == SIFT_F2_ELEMS_NONE_DICT {
                STAT_ELEM_DICT_SKIPPED
            } else {
                STAT_ELEM_SKIPPED
            };
            // SAFETY: updates skip counter and restores context.
            unsafe {
                pull_stat_add(p, stat_off, 1);
                sift_r3_pg_mcxt_switch(old);
            }
            return false;
        }
        // `empty_layout(p)`
        // SAFETY: allocates shared zero layout for all groups.
        let zero = unsafe { zero_layout(p) };
        // SAFETY: reads `p->grp`.
        let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
        for g in 0..spec.ngroups.max(0) as usize {
            // SAFETY: `g < spec.ngroups`.
            let gr = unsafe { &mut *grp_arr.add(g) };
            gr.lay = zero;
            gr.n_elems = 0;
        }
        // SAFETY: updates elided stat.
        unsafe { pull_stat_add(p, STAT_ELEM_ELIDED, 1) };
    }

    // Load body chunks (columns + masks).
    let mut bnc = 0i32;
    for i in 0..spec.ncols.max(0) as usize {
        // SAFETY: `i < spec.ncols`.
        unsafe { *chunks.add(bnc as usize) = (*spec.col.add(i)).leaf + 1 };
        bnc += 1;
    }
    for m in 0..spec.nmasks.max(0) as usize {
        // SAFETY: `m < spec.nmasks`.
        unsafe { *chunks.add(bnc as usize) = (*spec.mask.add(m)).leaf + 1 };
        bnc += 1;
    }
    // SAFETY: guarded body chunk load.
    unsafe { sift_f2as_pg_lazy_gran_load(index, lg, chunks, bnc, err) };
    if err_failed(err) {
        // SAFETY: restores context.
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return false;
    }

    if spec.ngroups > 0 {
        // `elem_rows(p)`: poison key rows + compute surviving element runs.
        // SAFETY: reads `p->key_leaf` and `p->poison`.
        let key_leaf = unsafe { pull_field::<*const bool>(p, OFF_KEY_LEAF) };
        // SAFETY: reads `p->poison`.
        let p_poison = unsafe { pull_field::<*mut u64>(p, OFF_POISON) };
        // SAFETY: allocates temporary tag buffer.
        let tag = unsafe { host_alloc_in(ptr::null_mut(), (nrows as usize).max(1), 1, false) }
            .cast::<u8>();
        for i in 0..spec.ncols.max(0) as usize {
            // SAFETY: `i < spec.ncols`.
            let leaf = unsafe { (*spec.col.add(i)).leaf };
            // SAFETY: `leaf` indexes `key_leaf`.
            if leaf < 0 || unsafe { !*key_leaf.add(leaf as usize) } {
                continue;
            }
            // SAFETY: reads tags and poisons matching live rows.
            if !unsafe {
                poison_live_by_tag(p, leaf, tag, words, p_live, p_poison, old, err, |tg| {
                    tg != 0 && tg != SIFT_COLTAG_JNULL
                })
            } {
                return false;
            }
        }
        let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
        for g in 0..spec.ngroups {
            let gu = g as usize;
            let gr = unsafe { &mut *grp_arr.add(gu) };
            let sg = unsafe { &*spec.group.add(gu) };
            if gr.has_layout && sg.image == 0 {
                gr.every_elem = unsafe {
                    sift_f2_pull_elem_runs(
                        ptr::from_ref(&gr.lay).cast(),
                        p_live,
                        nrows,
                        &mut gr.runs,
                        &mut gr.nruns,
                    )
                };
            }
        }
        unsafe { pull_decode_groups_impl(p, err) };
        if err_failed(err) {
            // SAFETY: restores context.
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return false;
        }
    }

    // SAFETY: updates `granules_read` and restores caller context.
    unsafe {
        pull_stat_add(p, STAT_GRANULES_READ, 1);
        sift_r3_pg_mcxt_switch(old);
    }
    true
}

unsafe fn begin_slab(p: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { pull_reset_granule_impl(p, err) };
    if err_failed(err) {
        return;
    }
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    let old = unsafe { sift_r3_pg_mcxt_switch(gcx) };
    unsafe { *pull_field_mut::<bool>(p, OFF_SLAB_PENDING) = false };

    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let f_ptr = unsafe { sift_f2as_pg_f2_rel(index, err) };
    if err_failed(err) || f_ptr.is_null() {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    let rb_ptr = unsafe { pull_field_mut::<*mut CSiftRowBuf>(p, OFF_RB) };
    unsafe { *rb_ptr = ptr::null_mut() };
    let _ = unsafe {
        sift_f2as_pg_l0_slab_read(
            index,
            0,
            ptr::null(),
            u32::MAX,
            rb_ptr,
            &(*f_ptr).spec,
            ptr::null_mut(),
            ptr::null(),
            false,
            err,
        )
    };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    let href = unsafe { pull_read_slab_impl(p, f_ptr, err) };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    let snap = unsafe { pull_field::<*mut c_void>(p, OFF_SNAP) };
    let rb = unsafe { &*pull_field::<*const CSiftRowBuf>(p, OFF_RB) };
    let n = rb.n.max(0) as u32;
    let tids = rb.tid.cast_const();

    unsafe {
        *pull_field_mut::<bool>(p, OFF_IS_SLAB) = true;
        *pull_field_mut::<bool>(p, OFF_SLAB_VISIBLE) = !snap.is_null() && href;
        *pull_field_mut::<*const c_void>(p, OFF_GM) = ptr::null();
        *pull_field_mut::<u32>(p, OFF_N) = n;
        *pull_field_mut::<u32>(p, OFF_OFF) = 0;
        *pull_field_mut::<*const u64>(p, OFF_TIDS) = tids;
        init_live_in_gcx(p, None);
        apply_pending_deletes(p, true);
    }
    let words = (n as usize).div_ceil(64) + 1;
    let p_poison =
        unsafe { host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false) }.cast::<u64>();
    if !p_poison.is_null() {
        unsafe { ptr::write_bytes(p_poison.cast::<u8>(), 0xff, words * size_of::<u64>()) };
    }
    unsafe { *pull_field_mut::<*mut u64>(p, OFF_POISON) = p_poison };
    let ngroups = unsafe { pull_spec(p) }.ngroups;
    for g in 0..ngroups.max(0) {
        unsafe { pull_no_layout_impl(p, g) };
    }
    unsafe { sift_r3_pg_mcxt_switch(old) };
}

/// Internal Rust helper replacing `index_host.advance` (`ext.c`).
unsafe fn pull_index_advance_impl(p: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let prune = unsafe { p.cast::<u8>().add(OFF_PRUNE).cast::<c_void>() };
    let stats = unsafe { p.cast::<u8>().add(OFF_STATS).cast::<c_void>() };
    loop {
        let part = unsafe { pull_field::<*mut c_void>(p, OFF_PART) };
        let spec = unsafe { pull_spec(p) };
        let has_next = !part.is_null() && unsafe { pull_next_granule_impl(p, err) };
        if has_next {
            if err_failed(err) {
                return false;
            }
            if unsafe { begin_granule(p, err) } {
                return true;
            }
            if err_failed(err) {
                return false;
            }
            continue;
        }
        if err_failed(err) {
            return false;
        }
        if !spec.gran_bail.is_null() && unsafe { *spec.gran_bail } {
            return false;
        }
        unsafe { *pull_field_mut::<*mut c_void>(p, OFF_PART) = ptr::null_mut() };
        if unsafe { pull_field::<bool>(p, OFF_SLAB_PENDING) } {
            unsafe { begin_slab(p, err) };
            if err_failed(err) {
                return false;
            }
            if unsafe { pull_field::<u32>(p, OFF_N) > 0 } {
                return true;
            }
            continue;
        }
        if let Some(part_gen) = unsafe { advance_part_check(p) } {
            let skipped = if !spec.skip_gens.is_null() && spec.nskip_gens > 0 {
                let gens =
                    unsafe { slice::from_raw_parts(spec.skip_gens, spec.nskip_gens as usize) };
                pull_gen_skipped(gens, part_gen)
            } else {
                false
            };
            let pruned = if skipped {
                true
            } else {
                let e = unsafe { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
                let list = unsafe { &*pull_field::<*const CSiftPlanPartList>(p, OFF_LIST) };
                let pi = unsafe { pull_field::<c_int>(p, OFF_PI) } as usize;
                let mut pr = false;
                let _ = unsafe {
                    sift_rs_f2_pull_prune_part(
                        prune,
                        e.cast(),
                        list.parts.add(pi).cast(),
                        stats,
                        &mut pr,
                        err,
                    )
                };
                pr
            };
            if err_failed(err) {
                return false;
            }
            if pruned {
                unsafe {
                    *pull_field_mut::<c_int>(p, OFF_PI) += 1;
                    pull_stat_add(p, STAT_PARTS_SKIPPED, 1);
                }
            } else {
                unsafe { pull_begin_part(p, err) };
                if err_failed(err) {
                    return false;
                }
            }
            continue;
        }
        if !unsafe { advance_entry_check(p) } {
            return false;
        }
        let plan = unsafe { pull_field::<*const c_void>(p, OFF_PLAN) };
        let ent = unsafe { pull_field::<c_int>(p, OFF_ENT) } as usize;
        let parts_arr = unsafe { rd_off::<*const CSiftPartitionEntry>(plan, OFF_PLAN_PARTITIONS) };
        let mut pruned_ent = false;
        let _ = unsafe {
            sift_rs_f2_pull_prune_entry(prune, parts_arr.add(ent).cast(), &mut pruned_ent, err)
        };
        if err_failed(err) {
            return false;
        }
        if pruned_ent {
            unsafe {
                *pull_field_mut::<c_int>(p, OFF_ENT) += 1;
                pull_stat_add(p, STAT_PARTITIONS_SKIPPED, 1);
            }
            continue;
        }
        unsafe { pull_begin_entry(p, err) };
        if err_failed(err) {
            return false;
        }
    }
}

unsafe fn fill_elems(p: *mut c_void, g: usize, off: u16, cnt: u16) {
    // SAFETY: reads `p->grp[g]`, `p->es[g]`, `p->gcx_gen`, `p->spec.group[g]`, `p->poison`.
    let grp_arr = unsafe { pull_field::<*mut CPullGroup>(p, OFF_GRP) };
    // SAFETY: `g` indexes `grp_arr`.
    let gr = unsafe { &*grp_arr.add(g) };
    // SAFETY: reads `p->es[g]`.
    let es_arr = unsafe { pull_field::<*mut CSiftF2ElemStream>(p, OFF_ES) };
    // SAFETY: `g` indexes `es_arr`.
    let es = unsafe { &mut *es_arr.add(g) };
    // SAFETY: reads `p->gcx_gen`, `p->poison`, `p->spec.group[g]`.
    let gcx_gen = unsafe { pull_field::<u64>(p, OFF_GCX_GEN) };
    // SAFETY: reads `p->poison`.
    let poison = unsafe { pull_field::<*const u64>(p, OFF_POISON) };
    // SAFETY: reads `p->spec`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `g` indexes `spec.group`.
    let sg = unsafe { &*spec.group.add(g) };
    let off_u = usize::from(off);
    let word_off = off_u / 64;

    // SAFETY: offsets into `gr.lay` arrays are within `gr.lay.n_parents`.
    unsafe {
        es.layout = CSiftArrayLayout {
            n_parents: u32::from(cnt),
            n_elems: gr.lay.n_elems,
            block_elem_off: gr.lay.block_elem_off.add(word_off),
            lengths: gr.lay.lengths.add(off_u),
            offsets: gr.lay.offsets.add(off_u),
        };
        es.n_elems = gr.n_elems;
        es.elem_lo = if gr.has_layout {
            *gr.lay.offsets.add(off_u)
        } else {
            0
        };
        es.elem_hi = if gr.has_layout {
            *gr.lay.offsets.add(off_u + usize::from(cnt))
        } else {
            0
        };
        es.gcx_gen = gcx_gen;
        for c in 0..sg.nchild.max(0) as usize {
            es.child_data[c] = gr.child_data[c].cast_const();
            es.child_valid[c] = gr.child_valid[c].cast_const();
            es.child_type[c] = gr.child_type[c];
            es.child_dict[c] = gr.child_dict[c].cast_const();
        }
        es.poison = poison.add(word_off);
        es.doc_valid = gr.doc_valid.add(word_off);
    }
}

/// Rust worker behind `sift_f2_pull_payload` (`ext.c`).
///
/// # Safety
/// `p` and `len` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pull_payload(
    p: *mut c_void,
    i: c_int,
    row: u16,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *const c_char = (|| -> *const c_char {
        // SAFETY: reads `p->vec[i]` and `p->slice_off`.
        let vec_arr = unsafe { pull_field::<*const CSiftVec>(p, OFF_VEC) };
        // SAFETY: `i` indexes `vec_arr`.
        let v = unsafe { &*vec_arr.add(i as usize) };
        let r = usize::from(row);
        // SAFETY: `v.valid.add` is valid and within bounds per caller contract.
        if v.valid.is_null() || unsafe { ((*v.valid.add(r >> 6) >> (r & 63)) & 1) != 0 } {
            return ptr::null();
        }
        let slice_off = unsafe { pull_field::<u16>(p, OFF_SLICE_OFF) };
        let at = u32::from(slice_off) + u32::from(row);
        if unsafe { !pull_field::<*mut c_void>(p, OFF_TBL).is_null() } {
            unsafe { pull_table_payload_impl(p, i, at, len) }
        } else {
            unsafe { pull_index_payload_impl(p, i, at, len, err) }
        }
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_f2_pull_next` (`ext.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_pull_next(
    p: *mut c_void,
    out: *mut *const CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *const CSiftF2ExtBatch = (|| -> *const CSiftF2ExtBatch {
        let off: u16;
        let cnt: u16;
        loop {
            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
            while unsafe { pull_field::<u32>(p, OFF_OFF) >= pull_field::<u32>(p, OFF_N) } {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(err) };
                if err_failed(err) {
                    return ptr::null();
                }
                // SAFETY: direct Rust host advance dispatch (no C callback bounce).
                let is_table = unsafe { !pull_field::<*mut c_void>(p, OFF_TBL).is_null() };
                let ok = if is_table {
                    unsafe { pull_table_advance_impl(p, err) }
                } else {
                    unsafe { pull_index_advance_impl(p, err) }
                };
                if err_failed(err) || !ok {
                    return ptr::null();
                }
            }
            // SAFETY: reads `p->off`, `p->n`, `p->live`.
            let cur_off = unsafe { pull_field::<u32>(p, OFF_OFF) };
            // SAFETY: reads `p->n`.
            let cur_n = unsafe { pull_field::<u32>(p, OFF_N) };
            let take = (cur_n - cur_off).min(VEC_LEN as u32) as u16;
            // SAFETY: advances `p->off`.
            unsafe { *pull_field_mut::<u32>(p, OFF_OFF) = cur_off + u32::from(take) };
            // SAFETY: reads `p->live` and checks if slice has any live row.
            let p_live = unsafe { pull_field::<*const u64>(p, OFF_LIVE) };
            let words = (cur_n as usize).div_ceil(64);
            // SAFETY: `p_live` has at least `words` u64s.
            let live_sl = unsafe { slice::from_raw_parts(p_live, words) };
            if live_slice_any(live_sl, cur_off as u16, take) {
                off = cur_off as u16;
                cnt = take;
                break;
            }
        }
        // SAFETY: records `slice_off` and invokes direct Rust host `fill_slice`.
        let is_table = unsafe { !pull_field::<*mut c_void>(p, OFF_TBL).is_null() };
        unsafe {
            *pull_field_mut::<u16>(p, OFF_SLICE_OFF) = off;
            if is_table {
                pull_table_fill_slice_impl(p, off, cnt, err);
            } else {
                pull_index_fill_slice_impl(p, off, cnt, err);
            }
        }
        if err_failed(err) {
            return ptr::null();
        }
        // SAFETY: populates `p->out` and returns `&p->out`.
        unsafe {
            let host = &*pull_field::<*const CSiftF2PullHost>(p, OFF_HOST);
            let is_slab = pull_field::<bool>(p, OFF_IS_SLAB);
            let slab_vis = pull_field::<bool>(p, OFF_SLAB_VISIBLE);
            let part = pull_field::<*const c_void>(p, OFF_PART);
            let pd = pull_field::<*const c_void>(p, OFF_PD);
            let g = pull_field::<u32>(p, OFF_G);
            let spec = pull_spec(p);
            let out_ptr = pull_field_mut::<CSiftF2ExtBatch>(p, OFF_OUT);
            *out_ptr = CSiftF2ExtBatch {
                n: cnt,
                col: pull_field::<*const CSiftVec>(p, OFF_VEC),
                masks: pull_field::<*const CSiftVexprMaskIn>(p, OFF_MASKS),
                tid: pull_field::<*const u64>(p, OFF_TIDS).add(usize::from(off)),
                live: pull_field::<*const u64>(p, OFF_LIVE).add(usize::from(off) / 64),
                elem: ptr::null(),
                visible: host.visible || (is_slab && slab_vis),
                part: if !part.is_null() { pd } else { ptr::null() },
                granule: g,
            };
            if spec.ngroups > 0 {
                for grp_i in 0..spec.ngroups as usize {
                    fill_elems(p, grp_i, off, cnt);
                }
                (*out_ptr).elem = pull_field::<*const c_void>(p, OFF_ES);
            }
            let _ = (OFF_PLAN, OFF_STAGED_PX, OFF_E, OFF_LIST);
            out_ptr.cast_const()
        }
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}
