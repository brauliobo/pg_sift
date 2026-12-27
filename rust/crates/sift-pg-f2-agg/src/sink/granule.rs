//! Granule/slab iteration and slice framing for `src/col/f2/sink/ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::HostMemCtx;
use sift_f2_agg::scan::{
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_UNKNOWN, init_live_mask,
    live_any, live_slice_any, pull_array_unheld, pull_gen_skipped,
};
use sift_vec::VEC_LEN;

use crate::common::{err_failed, finish_out, host_alloc_in, sift_f2e_pg_pdel_idx_has};
use crate::leaf::pg::CSiftLazyGranule;
use crate::leaf::pg::CSiftPlanPartList;
use crate::leaf::pg::CSiftTidIndexEntry;
use crate::leaf::pg::OFF_PLAN_PARTITIONS;
use crate::leaf::pg::cdi_gran_remaps;
use crate::leaf::pg::pdel_may_hit;
use crate::leaf::pg::rd_off;
use crate::leaf::pg::sift_f2as_pg_array_layout_valid;
use crate::leaf::pg::sift_f2as_pg_cdi_changes;
use crate::leaf::pg::sift_f2as_pg_cdi_remap_tids;
use crate::leaf::pg::sift_f2as_pg_dv_granule;
use crate::leaf::pg::sift_f2as_pg_dv_mask64;
use crate::leaf::pg::sift_f2as_pg_f2_rel;
use crate::leaf::pg::sift_f2as_pg_gran_read;
use crate::leaf::pg::sift_f2as_pg_l0_slab_read;
use crate::leaf::pg::sift_f2as_pg_lazy_gran_load;
use crate::leaf::pg::sift_f2as_pg_lazy_gran_open;
use crate::leaf::pg::sift_r3_pg_mcxt_switch;
use crate::sink::child::{pull_decode_groups_impl, pull_next_granule_impl, pull_read_slab_impl};
use crate::sink::core::{pull_no_layout_impl, pull_reset_granule_impl, zero_layout};
use crate::sink::image::sift_f2_pull_image_group;
use crate::sink::patch::{
    advance_entry_check, advance_part_check, pull_begin_entry, pull_begin_part,
    pull_poison_group_patches,
};
use crate::sink::slice::{
    CPullGroup, CSiftArrayLayout, CSiftF2ElemStream, CSiftF2PullHost, OFF_CD, OFF_CHUNKS, OFF_DIR,
    OFF_DV, OFF_E, OFF_ENT, OFF_ES, OFF_G, OFF_GCX, OFF_GCX_GEN, OFF_GM, OFF_GRP, OFF_GV, OFF_HOST,
    OFF_INDEX, OFF_IS_SLAB, OFF_KEY_LEAF, OFF_LG, OFF_LIST, OFF_LIVE, OFF_MASKS, OFF_N, OFF_OFF,
    OFF_OUT, OFF_PART, OFF_PD, OFF_PI, OFF_PLAN, OFF_POISON, OFF_PRUNE, OFF_PX, OFF_RB,
    OFF_SLAB_PENDING, OFF_SLAB_VISIBLE, OFF_SLICE_OFF, OFF_SNAP, OFF_STAGED_PX, OFF_STATS, OFF_TBL,
    OFF_TIDS, OFF_TIX, OFF_VEC, STAT_DIRTY_ROWS, STAT_ELEM_DICT_SKIPPED, STAT_ELEM_ELIDED,
    STAT_ELEM_SKIPPED, STAT_GRANULES_READ, STAT_PARTITIONS_SKIPPED, STAT_PARTS_SKIPPED, pull_field,
    pull_field_mut, pull_index_fill_slice_impl, pull_index_payload_impl, pull_spec, pull_stat_add,
};
use crate::sink::table::{
    pull_table_advance_impl, pull_table_fill_slice_impl, pull_table_payload_impl,
};
use crate::source::small::{CSiftF2ExtBatch, CSiftVexprMaskIn};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::c::sift_host_check_interrupts;
use sift_pg_f2_storage::manifest::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap};
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{CSiftPart, CSiftPartitionEntry, CSiftRowBuf};
use sift_pg_f2_storage::storage::part::pull_prune::{
    sift_f2_pull_elem_runs, sift_rs_f2_pull_prune_elems, sift_rs_f2_pull_prune_entry,
    sift_rs_f2_pull_prune_part, sift_rs_f2_pull_prune_rows,
};

// 512 words (4 KiB) provides headroom for `sift_rs_f2_pull_prune_rows` (`f2d_storage_ffi`).
const PULL_LIVE_MIN_WORDS: usize = 512;

use sift_pg_f2_storage::consts::SIFT_F2_ELEMS_MAYBE;

use sift_pg_f2_storage::consts::SIFT_F2_ELEMS_NONE_DICT;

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
    let gv = unsafe { p.byte_add(OFF_GV) };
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

unsafe fn init_live_in_gcx(p: *mut c_void, dead: Option<&[u64]>) -> *mut u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = pull_field::<u32>(p, OFF_N);
        let words = (n as usize).div_ceil(64);
        let alloc_words = words.max(PULL_LIVE_MIN_WORDS) + 1;
        let p_live =
            host_alloc_in(ptr::null_mut(), alloc_words * size_of::<u64>(), 8, true).cast::<u64>();
        if !p_live.is_null() {
            let sl = slice::from_raw_parts_mut(p_live, alloc_words);
            init_live_mask(dead, n, sl);
        }
        *pull_field_mut::<*mut u64>(p, OFF_LIVE) = p_live;
        p_live
    }
}

unsafe fn apply_pending_deletes(p: *mut c_void, any_tid: bool) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let px = { pull_field::<*const sift_abi::HostPendingIndex>(p, OFF_PX) };
        if px.is_null() || !any_tid {
            return;
        }
        let n = (pull_field::<u32>(p, OFF_N)) as usize;
        let (p_live, tids) = (
            pull_field::<*mut u64>(p, OFF_LIVE),
            pull_field::<*const u64>(p, OFF_TIDS),
        );
        let words = n.div_ceil(64);
        for w in 0..words {
            let mut bits = *p_live.add(w);
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + b;
                if sift_f2e_pg_pdel_idx_has(px, *tids.add(r)) {
                    *p_live.add(w) &= !(1u64 << b);
                }
            }
        }
    }
}

unsafe fn begin_granule(p: *mut c_void, err: *mut SiftErrBuf) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pull_reset_granule_impl(p, err);
        return_on_error!(err, false);
        let gcx = pull_field::<*mut HostMemCtx>(p, OFF_GCX);
        let old = sift_r3_pg_mcxt_switch(gcx);

        *pull_field_mut::<bool>(p, OFF_IS_SLAB) = false;
        *pull_field_mut::<bool>(p, OFF_SLAB_VISIBLE) = false;

        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let index = pull_field::<*mut c_void>(p, OFF_INDEX);
        let part = { pull_field::<*const CSiftPart>(p, OFF_PART) };
        let g = pull_field::<u32>(p, OFF_G);
        let dir = { pull_field::<*const CGranuleDesc>(p, OFF_DIR) };
        let dv = { pull_field::<*const c_void>(p, OFF_DV) };
        let snap = pull_field::<*mut sift_abi::HostSnap>(p, OFF_SNAP);
        let lg = p.byte_add(OFF_LG).cast::<CSiftLazyGranule>();
        let gv = p.byte_add(OFF_GV);
        let dg = if !dv.is_null() {
            sift_f2as_pg_dv_granule(dv, g)
        } else {
            ptr::null()
        };

        sift_f2as_pg_lazy_gran_open(index.cast(), part, g, dir.add(g as usize), lg, gv, err);

        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return false;
        }
        let nrows = u32::from((*lg).gd.nrows);
        let any_dead =
            !dg.is_null() && sift_f2as_pg_dv_mask64(dg, snap, dead.as_mut_ptr(), err) > 0;
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return false;
        }

        *pull_field_mut::<u32>(p, OFF_N) = nrows;
        *pull_field_mut::<u32>(p, OFF_OFF) = 0;

        if any_dead {
            pull_stat_add(p, STAT_DIRTY_ROWS, i64::from(nrows));
        }
        let p_live = init_live_in_gcx(p, if any_dead { Some(&dead) } else { None });
        let words = (nrows as usize).div_ceil(64);
        let alive = !p_live.is_null() && live_any(slice::from_raw_parts(p_live, words), nrows);
        if !alive {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            sift_r3_pg_mcxt_switch(old);

            return false;
        }
        let prune = p.byte_add(OFF_PRUNE);
        let _ = crate::guard::run_ffi(err, || {
            sift_rs_f2_pull_prune_rows(prune, lg.cast(), gv, g, p_live)
        });
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return false;
        }
        if !live_any(slice::from_raw_parts(p_live, words), nrows) {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            sift_r3_pg_mcxt_switch(old);

            return false;
        }

        // Load head chunks: `_tid` (0) + group length leaves.
        let spec = pull_spec(p);
        let chunks = pull_field::<*mut c_int>(p, OFF_CHUNKS);
        let mut nc = 0i32;
        *chunks.add(nc as usize) = 0;
        nc += 1;
        for g in 0..spec.ngroups.max(0) as usize {
            let gl = (*spec.group.add(g)).leaf;
            if gl >= 0 {
                *chunks.add(nc as usize) = gl + 1;
                nc += 1;
            }
        }
        sift_f2as_pg_lazy_gran_load(index.cast(), lg, chunks, nc, err);
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return false;
        }

        // Load TIDs + apply col-delta TID remapping & pending deletes.
        let tids = host_alloc_in(
            ptr::null_mut(),
            (nrows as usize).max(1) * size_of::<u64>(),
            8,
            false,
        )
        .cast::<u64>();
        sift_f2as_pg_gran_read(gv, 0, 0, tids.cast(), ptr::null_mut(), 0, err);
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return false;
        }
        let cd = pull_field::<*mut CSiftColDeltaPartMap>(p, OFF_CD);
        let gm = sift_f2as_pg_cdi_changes(cd, g);
        {
            *pull_field_mut::<*const CSiftColDeltaGranMap>(p, OFF_GM) = gm
        };
        if !gm.is_null() {
            sift_f2as_pg_cdi_remap_tids(gm, tids, nrows as c_int, err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return false;
            }
        }
        let px = { pull_field::<*const sift_abi::HostPendingIndex>(p, OFF_PX) };
        let tix = { pull_field::<*const CSiftTidIndexEntry>(p, OFF_TIX) };
        let any_pdel = cdi_gran_remaps(gm)
            || (!px.is_null() && !tix.is_null() && pdel_may_hit(px, tix.add(g as usize)));
        {
            *pull_field_mut::<*const u64>(p, OFF_TIDS) = tids;
            apply_pending_deletes(p, any_pdel);
        }
        if !live_any(slice::from_raw_parts(p_live, words), nrows) {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            sift_r3_pg_mcxt_switch(old);

            return false;
        }

        if spec.ngroups > 0 {
            // `begin_layout(p)`
            let p_poison = host_alloc_in(ptr::null_mut(), (words + 1) * size_of::<u64>(), 8, true)
                .cast::<u64>();
            *pull_field_mut::<*mut u64>(p, OFF_POISON) = p_poison;
            let grp_arr = pull_field::<*mut CPullGroup>(p, OFF_GRP);
            for g in 0..spec.ngroups {
                let gu = g as usize;
                let sg = &*spec.group.add(gu);
                if sg.image != 0 {
                    sift_f2_pull_image_group(p, g);
                } else {
                    let gr = &mut *grp_arr.add(gu);
                    gr.doc_valid =
                        host_alloc_in(ptr::null_mut(), (words + 1) * size_of::<u64>(), 8, true)
                            .cast::<u64>();
                    let has_lay = sg.leaf >= 0
                        && sift_f2as_pg_array_layout_valid(
                            gv,
                            sg.leaf,
                            &mut gr.lay,
                            gr.doc_valid,
                            err,
                        );
                    if err_failed(err) {
                        sift_r3_pg_mcxt_switch(old);
                        return false;
                    }
                    gr.has_layout = has_lay;
                    if !has_lay {
                        pull_no_layout_impl(p, g);
                    } else {
                        let tag = host_alloc_in(ptr::null_mut(), (nrows as usize).max(1), 1, false)
                            .cast::<u8>();
                        if !poison_live_by_tag(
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
                        ) {
                            return false;
                        }
                        gr.n_elems = gr.lay.n_elems;
                    }
                }
            }
            for w in 0..words {
                *p_poison.add(w) &= *p_live.add(w);
            }
            pull_poison_group_patches(p);
        }

        // Element-level predicate pruning.
        let mut elems = SIFT_F2_ELEMS_MAYBE;
        if spec.nelem_pred > 0 {
            let gr0 = &*pull_field::<*mut CPullGroup>(p, OFF_GRP);
            if gr0.has_layout {
                let mut out_e = 0i32;
                let _ = crate::guard::run_ffi(err, || {
                    sift_rs_f2_pull_prune_elems(prune, gv, g, gr0.n_elems, &mut out_e)
                });
                elems = out_e as u32;
            }
        }
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return false;
        }
        if elems != SIFT_F2_ELEMS_MAYBE {
            let p_poison = pull_field::<*mut u64>(p, OFF_POISON);
            let mut any_lp = false;
            if !p_poison.is_null() {
                for w in 0..words {
                    if (*p_live.add(w) & *p_poison.add(w)) != 0 {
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

                pull_stat_add(p, stat_off, 1);
                sift_r3_pg_mcxt_switch(old);

                return false;
            }
            // `empty_layout(p)`
            let zero = zero_layout(p);
            let grp_arr = pull_field::<*mut CPullGroup>(p, OFF_GRP);
            for g in 0..spec.ngroups.max(0) as usize {
                let gr = &mut *grp_arr.add(g);
                gr.lay = zero;
                gr.n_elems = 0;
            }
            pull_stat_add(p, STAT_ELEM_ELIDED, 1);
        }

        // Load body chunks (columns + masks).
        let mut bnc = 0i32;
        for i in 0..spec.ncols.max(0) as usize {
            *chunks.add(bnc as usize) = (*spec.col.add(i)).leaf + 1;
            bnc += 1;
        }
        for m in 0..spec.nmasks.max(0) as usize {
            *chunks.add(bnc as usize) = (*spec.mask.add(m)).leaf + 1;
            bnc += 1;
        }
        sift_f2as_pg_lazy_gran_load(index.cast(), lg, chunks, bnc, err);
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return false;
        }

        if spec.ngroups > 0 {
            // `elem_rows(p)`: poison key rows + compute surviving element runs.
            let (key_leaf, p_poison) = (
                pull_field::<*const bool>(p, OFF_KEY_LEAF),
                pull_field::<*mut u64>(p, OFF_POISON),
            );
            let tag =
                host_alloc_in(ptr::null_mut(), (nrows as usize).max(1), 1, false).cast::<u8>();
            for i in 0..spec.ncols.max(0) as usize {
                let leaf = (*spec.col.add(i)).leaf;
                if leaf < 0 || !*key_leaf.add(leaf as usize) {
                    continue;
                }
                if !poison_live_by_tag(p, leaf, tag, words, p_live, p_poison, old, err, |tg| {
                    tg != 0 && tg != SIFT_COLTAG_JNULL
                }) {
                    return false;
                }
            }
            let grp_arr = pull_field::<*mut CPullGroup>(p, OFF_GRP);
            for g in 0..spec.ngroups {
                let gu = g as usize;
                let (gr, sg) = (&mut *grp_arr.add(gu), &*spec.group.add(gu));
                if gr.has_layout && sg.image == 0 {
                    gr.every_elem = sift_f2_pull_elem_runs(
                        ptr::from_ref(&gr.lay).cast(),
                        p_live,
                        nrows,
                        &mut gr.runs,
                        &mut gr.nruns,
                    );
                }
            }
            pull_decode_groups_impl(p, err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return false;
            }
        }

        pull_stat_add(p, STAT_GRANULES_READ, 1);
        sift_r3_pg_mcxt_switch(old);

        true
    }
}

unsafe fn begin_slab(p: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { pull_reset_granule_impl(p, err) };
    return_on_error!(err);
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    let old = unsafe { sift_r3_pg_mcxt_switch(gcx) };
    unsafe { *pull_field_mut::<bool>(p, OFF_SLAB_PENDING) = false };

    let index = unsafe { pull_field::<*mut c_void>(p, OFF_INDEX) };
    let f_ptr = unsafe { sift_f2as_pg_f2_rel(index.cast(), err) };
    if err_failed(err) || f_ptr.is_null() {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    let rb_ptr = unsafe { pull_field_mut::<*mut CSiftRowBuf>(p, OFF_RB) };
    unsafe { *rb_ptr = ptr::null_mut() };
    let _ = unsafe {
        sift_f2as_pg_l0_slab_read(
            index.cast(),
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (prune, stats) = (p.byte_add(OFF_PRUNE), p.byte_add(OFF_STATS));
        loop {
            let part = pull_field::<*mut c_void>(p, OFF_PART);
            let spec = pull_spec(p);
            let has_next = !part.is_null() && pull_next_granule_impl(p, err);
            if has_next {
                return_on_error!(err, false);
                if begin_granule(p, err) {
                    return true;
                }
                return_on_error!(err, false);
                continue;
            }
            return_on_error!(err, false);
            if !spec.gran_bail.is_null() && *spec.gran_bail {
                return false;
            }
            *pull_field_mut::<*mut c_void>(p, OFF_PART) = ptr::null_mut();
            if pull_field::<bool>(p, OFF_SLAB_PENDING) {
                begin_slab(p, err);
                return_on_error!(err, false);
                if pull_field::<u32>(p, OFF_N) > 0 {
                    return true;
                }
                continue;
            }
            if let Some(part_gen) = advance_part_check(p) {
                let skipped = if !spec.skip_gens.is_null() && spec.nskip_gens > 0 {
                    let gens = slice::from_raw_parts(spec.skip_gens, spec.nskip_gens as usize);
                    pull_gen_skipped(gens, part_gen)
                } else {
                    false
                };
                let pruned = if skipped {
                    true
                } else {
                    let e = { pull_field::<*const CSiftPartitionEntry>(p, OFF_E) };
                    let list = { &*pull_field::<*const CSiftPlanPartList>(p, OFF_LIST) };
                    let pi = (pull_field::<c_int>(p, OFF_PI)) as usize;
                    let mut pr = false;
                    let _ = crate::guard::run_ffi(err, || {
                        sift_rs_f2_pull_prune_part(
                            prune,
                            e.cast(),
                            list.parts.add(pi).cast(),
                            stats,
                            &mut pr,
                        )
                    });
                    pr
                };
                return_on_error!(err, false);
                if pruned {
                    *pull_field_mut::<c_int>(p, OFF_PI) += 1;
                    pull_stat_add(p, STAT_PARTS_SKIPPED, 1);
                } else {
                    pull_begin_part(p, err);
                    return_on_error!(err, false);
                }
                continue;
            }
            if !advance_entry_check(p) {
                return false;
            }
            let plan = { pull_field::<*const c_void>(p, OFF_PLAN) };
            let ent = (pull_field::<c_int>(p, OFF_ENT)) as usize;
            let parts_arr = { rd_off::<*const CSiftPartitionEntry>(plan, OFF_PLAN_PARTITIONS) };
            let mut pruned_ent = false;
            let _ = crate::guard::run_ffi(err, || {
                sift_rs_f2_pull_prune_entry(prune, parts_arr.add(ent).cast(), &mut pruned_ent)
            });
            return_on_error!(err, false);
            if pruned_ent {
                *pull_field_mut::<c_int>(p, OFF_ENT) += 1;
                pull_stat_add(p, STAT_PARTITIONS_SKIPPED, 1);

                continue;
            }
            pull_begin_entry(p, err);
            return_on_error!(err, false);
        }
    }
}

unsafe fn fill_elems(p: *mut c_void, g: usize, off: u16, cnt: u16) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let grp_arr = pull_field::<*mut CPullGroup>(p, OFF_GRP);
        let (gr, es_arr) = (
            &*grp_arr.add(g),
            pull_field::<*mut CSiftF2ElemStream>(p, OFF_ES),
        );
        let (es, gcx_gen, poison) = (
            &mut *es_arr.add(g),
            pull_field::<u64>(p, OFF_GCX_GEN),
            pull_field::<*const u64>(p, OFF_POISON),
        );
        let spec = pull_spec(p);
        let sg = &*spec.group.add(g);
        let off_u = usize::from(off);
        let word_off = off_u / 64;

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
pub unsafe fn sift_r3_rs_pull_payload(
    p: *mut c_void,
    i: c_int,
    row: u16,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _res: *const c_char = (|| -> *const c_char {
            let vec_arr = { pull_field::<*const CSiftVec>(p, OFF_VEC) };
            let v = &*vec_arr.add(i as usize);
            let r = usize::from(row);
            if v.valid.is_null() || ((*v.valid.add(r >> 6) >> (r & 63)) & 1) != 0 {
                return ptr::null();
            }
            let slice_off = pull_field::<u16>(p, OFF_SLICE_OFF);
            let at = u32::from(slice_off) + u32::from(row);
            if !pull_field::<*mut c_void>(p, OFF_TBL).is_null() {
                pull_table_payload_impl(p, i, at, len)
            } else {
                pull_index_payload_impl(p, i, at, len, err)
            }
        })();
        finish_out(out, err, _res)
    }
}

/// Rust worker behind `sift_f2_pull_next` (`ext.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub unsafe fn sift_r3_rs_pull_next(
    p: *mut c_void,
    out: *mut *const CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _res: *const CSiftF2ExtBatch = (|| -> *const CSiftF2ExtBatch {
            let off: u16;
            let cnt: u16;
            loop {
                while pull_field::<u32>(p, OFF_OFF) >= pull_field::<u32>(p, OFF_N) {
                    sift_host_check_interrupts(err);
                    return_on_error!(err, ptr::null());
                    let is_table = !pull_field::<*mut c_void>(p, OFF_TBL).is_null();
                    let ok = if is_table {
                        pull_table_advance_impl(p, err)
                    } else {
                        pull_index_advance_impl(p, err)
                    };
                    if err_failed(err) || !ok {
                        return ptr::null();
                    }
                }
                let (cur_off, cur_n) = (pull_field::<u32>(p, OFF_OFF), pull_field::<u32>(p, OFF_N));
                let take = (cur_n - cur_off).min(VEC_LEN as u32) as u16;
                *pull_field_mut::<u32>(p, OFF_OFF) = cur_off + u32::from(take);
                let p_live = { pull_field::<*const u64>(p, OFF_LIVE) };
                let words = (cur_n as usize).div_ceil(64);
                let live_sl = slice::from_raw_parts(p_live, words);
                if live_slice_any(live_sl, cur_off as u16, take) {
                    off = cur_off as u16;
                    cnt = take;
                    break;
                }
            }
            let is_table = !pull_field::<*mut c_void>(p, OFF_TBL).is_null();

            *pull_field_mut::<u16>(p, OFF_SLICE_OFF) = off;
            if is_table {
                pull_table_fill_slice_impl(p, off, cnt, err);
            } else {
                pull_index_fill_slice_impl(p, off, cnt, err);
            }

            return_on_error!(err, ptr::null());
            {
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
                    part: if !part.is_null() {
                        pd.cast()
                    } else {
                        ptr::null()
                    },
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
        finish_out(out, err, _res)
    }
}
