use crate::common::{
    call_eb, finish_out, host_alloc_in, result_to_status, sift_f2e_pg_pdel_idx_has,
};
use crate::leaf::pg::{
    CSiftLazyGranule, CSiftPlanPartList, CSiftTidIndexEntry, cdi_gran_remaps, pdel_may_hit,
    sift_f2as_pg_array_layout_valid, sift_f2as_pg_cdi_changes, sift_f2as_pg_cdi_remap_tids,
    sift_f2as_pg_dv_granule, sift_f2as_pg_dv_mask64, sift_f2as_pg_f2_rel, sift_f2as_pg_gran_read,
    sift_f2as_pg_l0_slab_read, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open,
};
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
    STAT_ELEM_SKIPPED, STAT_GRANULES_READ, STAT_PARTITIONS_SKIPPED, STAT_PARTS_SKIPPED, pf, pf_mut,
    pspec, pull_field, pull_index_fill_slice_impl, pull_index_payload_impl, pull_index_tag_impl,
    pull_stat_add,
};
use crate::sink::table::{
    pull_table_advance_impl, pull_table_fill_slice_impl, pull_table_payload_impl,
    pull_table_tag_impl,
};
use crate::source::small::{CSiftF2ExtBatch, CSiftVexprMaskIn};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostMemCtx, HostPendingIndex, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_UNKNOWN, init_live_mask,
    live_any, live_slice_any, pull_array_unheld, pull_gen_skipped,
};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::f2_bridge_stream::CSiftF2Pull;
use sift_pg_base::c::sift_host_check_interrupts;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::consts::{SIFT_F2_ELEMS_MAYBE, SIFT_F2_ELEMS_NONE_DICT};
use sift_pg_f2_storage::manifest::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap};
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftPart, CSiftPartDesc, CSiftPartitionEntry, CSiftRowBuf,
};
use sift_pg_f2_storage::storage::part::pull_prune::{
    sift_f2_pull_elem_runs, sift_rs_f2_pull_prune_elems, sift_rs_f2_pull_prune_entry,
    sift_rs_f2_pull_prune_part, sift_rs_f2_pull_prune_rows,
};
use sift_pg_table::types::CSiftPlanSnapshot;
use sift_vec::VEC_LEN;
const PULL_LIVE_MIN_WORDS: usize = 512;
unsafe fn poison_live_by_tag(
    p: *mut CSiftF2Pull,
    leaf: c_int,
    tag: *mut u8,
    nrows: usize,
    p_live: *const u64,
    p_poison: *mut u64,
    pred: impl Fn(u8) -> bool,
) -> Result<(), SiftError> {
    unsafe {
        let gv = p.byte_add(OFF_GV).cast();
        call_eb(|eb| sift_f2as_pg_gran_read(gv, leaf, 2, tag.cast(), ptr::null_mut(), 0, eb))?;
        let words = nrows.div_ceil(64);
        let tag_sl = opt_slice(tag, nrows);
        let poison_sl = opt_slice_mut(p_poison, words);
        for (w, &orig) in opt_slice(p_live, words).iter().enumerate() {
            let mut bits = orig;
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if pred(tag_sl[w * 64 + b]) {
                    poison_sl[w] |= 1u64 << b;
                }
            }
        }
        Ok(())
    }
}
unsafe fn init_live_in_gcx(p: *mut CSiftF2Pull, dead: Option<&[u64]>) -> *mut u64 {
    unsafe {
        let n = pf::<u32>(p, OFF_N);
        let words = (n as usize).div_ceil(64);
        let alloc_words = words.max(PULL_LIVE_MIN_WORDS) + 1;
        let p_live =
            host_alloc_in(ptr::null_mut(), alloc_words * size_of::<u64>(), 8, true).cast::<u64>();
        if !p_live.is_null() {
            let sl = opt_slice_mut(p_live, alloc_words);
            init_live_mask(dead, n, sl);
        }
        *pf_mut::<*mut u64>(p, OFF_LIVE) = p_live;
        p_live
    }
}
unsafe fn apply_pending_deletes(p: *mut CSiftF2Pull, any_tid: bool) {
    unsafe {
        let px = pf::<*const HostPendingIndex>(p, OFF_PX);
        if px.is_null() || !any_tid {
            return;
        }
        let n = pf::<u32>(p, OFF_N) as usize;
        let words = n.div_ceil(64);
        let live_sl = opt_slice_mut(pf::<*mut u64>(p, OFF_LIVE), words);
        let tids_sl = opt_slice(pf::<*const u64>(p, OFF_TIDS), n);
        for (w, word) in live_sl.iter_mut().enumerate() {
            let mut bits = *word;
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if sift_f2e_pg_pdel_idx_has(px, tids_sl[w * 64 + b]) {
                    *word &= !(1u64 << b);
                }
            }
        }
    }
}
unsafe fn begin_granule(p: *mut CSiftF2Pull) -> Result<bool, SiftError> {
    unsafe {
        pull_reset_granule_impl(p.cast())?;
        let gcx = pf::<*mut HostMemCtx>(p, OFF_GCX);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        *pf_mut::<bool>(p, OFF_IS_SLAB) = false;
        *pf_mut::<bool>(p, OFF_SLAB_VISIBLE) = false;
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let (index, part, g, dir, dv, snap) = (
            pf::<*mut HostRel>(p, OFF_INDEX),
            pf::<*const CSiftPart>(p, OFF_PART),
            pf::<u32>(p, OFF_G),
            pf::<*const CGranuleDesc>(p, OFF_DIR),
            pf::<*const u8>(p, OFF_DV),
            pf::<*mut HostSnap>(p, OFF_SNAP),
        );
        let (lg, gv) = (p.byte_add(OFF_LG).cast::<CSiftLazyGranule>(), p.byte_add(OFF_GV).cast());
        let dg = if !dv.is_null() { sift_f2as_pg_dv_granule(dv.cast(), g) } else { ptr::null() };
        call_eb(|eb| sift_f2as_pg_lazy_gran_open(index, part, g, dir.add(g as usize), lg, gv, eb))?;
        let nrows = { let lg_ref = &*lg; u32::from(lg_ref.gd.nrows) };
        let any_dead = !dg.is_null()
            && call_eb(|eb| sift_f2as_pg_dv_mask64(dg, snap, dead.as_mut_ptr(), eb))? > 0;
        *pf_mut::<u32>(p, OFF_N) = nrows;
        *pf_mut::<u32>(p, OFF_OFF) = 0;
        if any_dead {
            pull_stat_add(p, STAT_DIRTY_ROWS, i64::from(nrows));
        }
        let p_live = init_live_in_gcx(p, if any_dead { Some(&dead) } else { None });
        let words = (nrows as usize).div_ceil(64);
        let alive = !p_live.is_null() && live_any(opt_slice(p_live, words), nrows);
        if !alive {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            return Ok(false);
        }
        let prune = p.byte_add(OFF_PRUNE);
        sift_rs_f2_pull_prune_rows(prune.cast(), lg.cast(), gv.cast(), g, p_live)?;
        if !live_any(opt_slice(p_live, words), nrows) {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            return Ok(false);
        }
        let spec = pspec(p);
        let ngroups = spec.ngroups.max(0) as usize;
        let groups = opt_slice(spec.group, ngroups);
        let chunks = pf::<*mut c_int>(p, OFF_CHUNKS);
        let mut nc = 1i32;
        {
            let chunks_mu: *mut MaybeUninit<c_int> = chunks.cast();
            let chunks_sl = opt_slice_mut(chunks_mu, 1 + ngroups);
            chunks_sl[0].write(0);
            for sg in groups {
                if sg.leaf >= 0 {
                    chunks_sl[nc as usize].write(sg.leaf + 1);
                    nc += 1;
                }
            }
        }
        call_eb(|eb| sift_f2as_pg_lazy_gran_load(index, lg, chunks, nc, eb))?;
        let tids = host_alloc_in(
            ptr::null_mut(),
            (nrows as usize).max(1) * size_of::<u64>(),
            8,
            false,
        )
        .cast::<u64>();
        call_eb(|eb| sift_f2as_pg_gran_read(gv, 0, 0, tids.cast(), ptr::null_mut(), 0, eb))?;
        let cd = pf::<*mut CSiftColDeltaPartMap>(p, OFF_CD);
        let gm = sift_f2as_pg_cdi_changes(cd, g);
        *pf_mut::<*const CSiftColDeltaGranMap>(p, OFF_GM) = gm;
        if !gm.is_null() {
            call_eb(|eb| sift_f2as_pg_cdi_remap_tids(gm, tids, nrows as i32, eb))?;
        }
        let px = pf::<*const HostPendingIndex>(p, OFF_PX);
        let tix = pf::<*const CSiftTidIndexEntry>(p, OFF_TIX);
        let any_pdel = cdi_gran_remaps(gm)
            || (!px.is_null() && !tix.is_null() && pdel_may_hit(px, tix.add(g as usize)));
        *pf_mut::<*const u64>(p, OFF_TIDS) = tids;
        apply_pending_deletes(p, any_pdel);
        if !live_any(opt_slice(p_live, words), nrows) {
            pull_stat_add(p, STAT_GRANULES_READ, 1);
            return Ok(false);
        }
        if spec.ngroups > 0 {
            let p_poison = host_alloc_in(ptr::null_mut(), (words + 1) * size_of::<u64>(), 8, true)
                .cast::<u64>();
            *pf_mut::<*mut u64>(p, OFF_POISON) = p_poison;
            let grp_arr = pf::<*mut CPullGroup>(p, OFF_GRP);
            for (gu, sg) in groups.iter().enumerate() {
                let g = gu as c_int;
                if sg.image != 0 {
                    sift_f2_pull_image_group(p.cast(), g);
                } else {
                    let has_lay = {
                        let gr = &mut opt_slice_mut(grp_arr, ngroups)[gu];
                        gr.doc_valid = host_alloc_in(
                            ptr::null_mut(),
                            (words + 1) * size_of::<u64>(),
                            8,
                            true,
                        )
                        .cast::<u64>();
                        let ok = sg.leaf >= 0
                            && call_eb(|eb| {
                                sift_f2as_pg_array_layout_valid(
                                    gv,
                                    sg.leaf,
                                    &mut gr.lay,
                                    gr.doc_valid,
                                    eb,
                                )
                            })?;
                        gr.has_layout = ok;
                        ok
                    };
                    if !has_lay {
                        pull_no_layout_impl(p.cast(), g);
                    } else {
                        let tag = host_alloc_in(ptr::null_mut(), (nrows as usize).max(1), 1, false);
                        poison_live_by_tag(p, sg.leaf, tag, nrows as usize, p_live, p_poison, |tg| {
                            pull_array_unheld(
                                tg, sg.absent_empty, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_NONE,
                                SIFT_COLTAG_ROOTKEY,
                            )
                        })?;
                        let gr = &mut opt_slice_mut(grp_arr, ngroups)[gu];
                        gr.n_elems = gr.lay.n_elems;
                    }
                }
            }
            for (pw, &lw) in opt_slice_mut(p_poison, words).iter_mut().zip(opt_slice(p_live, words)) {
                *pw &= lw;
            }
            pull_poison_group_patches(p);
        }
        let mut elems = SIFT_F2_ELEMS_MAYBE;
        if spec.nelem_pred > 0 {
            let gr0 = &*pf::<*mut CPullGroup>(p, OFF_GRP);
            if gr0.has_layout {
                let mut out_e = 0i32;
                sift_rs_f2_pull_prune_elems(prune.cast(), gv.cast(), g, gr0.n_elems, &mut out_e)?;
                elems = out_e as u32;
            }
        }
        if elems != SIFT_F2_ELEMS_MAYBE {
            let p_poison = pf::<*mut u64>(p, OFF_POISON);
            let any_lp = opt_slice(p_poison, words)
                .iter()
                .zip(opt_slice(p_live, words))
                .any(|(&pw, &lw)| (pw & lw) != 0);
            if !any_lp {
                let stat_off = if elems == SIFT_F2_ELEMS_NONE_DICT {
                    STAT_ELEM_DICT_SKIPPED
                } else {
                    STAT_ELEM_SKIPPED
                };
                pull_stat_add(p, stat_off, 1);
                return Ok(false);
            }
            let zero = zero_layout(p.cast());
            for gr in opt_slice_mut(pf::<*mut CPullGroup>(p, OFF_GRP), ngroups) {
                gr.lay = zero;
                gr.n_elems = 0;
            }
            pull_stat_add(p, STAT_ELEM_ELIDED, 1);
        }
        let (ncols, nmasks) = (spec.ncols.max(0) as usize, spec.nmasks.max(0) as usize);
        let cols = opt_slice(spec.col, ncols);
        let mut bnc = 0i32;
        {
            let chunks_mu: *mut MaybeUninit<c_int> = chunks.cast();
            let chunks_sl = opt_slice_mut(chunks_mu, ncols + nmasks);
            for cs in cols {
                chunks_sl[bnc as usize].write(cs.leaf + 1);
                bnc += 1;
            }
            for ms in opt_slice(spec.mask, nmasks) {
                chunks_sl[bnc as usize].write(ms.leaf + 1);
                bnc += 1;
            }
        }
        call_eb(|eb| sift_f2as_pg_lazy_gran_load(index, lg, chunks, bnc, eb))?;
        if spec.ngroups > 0 {
            let (key_leaf, p_poison) = (
                pf::<*const bool>(p, OFF_KEY_LEAF),
                pf::<*mut u64>(p, OFF_POISON),
            );
            let tag = host_alloc_in(ptr::null_mut(), (nrows as usize).max(1), 1, false);
            for cs in cols {
                if cs.leaf < 0 || !opt_slice(key_leaf, (cs.leaf as usize) + 1)[cs.leaf as usize] {
                    continue;
                }
                poison_live_by_tag(p, cs.leaf, tag, nrows as usize, p_live, p_poison, |tg| {
                    tg != 0 && tg != SIFT_COLTAG_JNULL
                })?;
            }
            let grp_arr = pf::<*mut CPullGroup>(p, OFF_GRP);
            for (gr, sg) in opt_slice_mut(grp_arr, ngroups).iter_mut().zip(groups) {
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
            pull_decode_groups_impl(p)?;
        }
        pull_stat_add(p, STAT_GRANULES_READ, 1);
        Ok(true)
    }
}
unsafe fn begin_slab(p: *mut CSiftF2Pull) -> Result<(), SiftError> {
    unsafe {
        pull_reset_granule_impl(p.cast())?;
        let gcx = pf::<*mut HostMemCtx>(p, OFF_GCX);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
        *pf_mut::<bool>(p, OFF_SLAB_PENDING) = false;
        let index = pf::<*mut HostRel>(p, OFF_INDEX);
        let f_ptr = call_eb(|eb| sift_f2as_pg_f2_rel(index, eb))?;
        if f_ptr.is_null() {
            return Ok(());
        }
        let f = &*f_ptr;
        let rb_ptr = pf_mut::<*mut CSiftRowBuf>(p, OFF_RB);
        *rb_ptr = ptr::null_mut();
        call_eb(|eb| {
            sift_f2as_pg_l0_slab_read(
                index,
                0,
                ptr::null(),
                u32::MAX,
                rb_ptr,
                &f.spec,
                ptr::null_mut(),
                ptr::null(),
                false,
                eb,
            );
        })?;
        let href = pull_read_slab_impl(p, f)?;
        let snap = pf::<*mut HostSnap>(p, OFF_SNAP);
        let rb = &*pf::<*const CSiftRowBuf>(p, OFF_RB);
        let n = rb.n.max(0) as u32;
        let tids = rb.tid.cast_const();
        *pf_mut::<bool>(p, OFF_IS_SLAB) = true;
        *pf_mut::<bool>(p, OFF_SLAB_VISIBLE) = !snap.is_null() && href;
        *pf_mut::<*const CSiftColDeltaGranMap>(p, OFF_GM) = ptr::null();
        *pf_mut::<u32>(p, OFF_N) = n;
        *pf_mut::<u32>(p, OFF_OFF) = 0;
        *pf_mut::<*const u64>(p, OFF_TIDS) = tids;
        init_live_in_gcx(p, None);
        apply_pending_deletes(p, true);
        let words = (n as usize).div_ceil(64) + 1;
        let p_poison =
            host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false).cast::<u64>();
        if !p_poison.is_null() {
            opt_slice_mut(p_poison.cast::<u8>(), words * size_of::<u64>()).fill(0xff);
        }
        *pf_mut::<*mut u64>(p, OFF_POISON) = p_poison;
        let ngroups = pspec(p).ngroups;
        for g in 0..ngroups.max(0) {
            pull_no_layout_impl(p.cast(), g);
        }
        Ok(())
    }
}
unsafe fn pull_index_advance_impl(p: *mut CSiftF2Pull) -> Result<bool, SiftError> {
    unsafe {
        let (prune, stats) = (p.byte_add(OFF_PRUNE), p.byte_add(OFF_STATS));
        loop {
            let part = pf::<*mut CSiftPart>(p, OFF_PART);
            let spec = pspec(p);
            if !part.is_null() && pull_next_granule_impl(p)? {
                if begin_granule(p)? {
                    return Ok(true);
                }
                continue;
            }
            if !spec.gran_bail.is_null() && *spec.gran_bail {
                return Ok(false);
            }
            *pf_mut::<*mut CSiftPart>(p, OFF_PART) = ptr::null_mut();
            if pf::<bool>(p, OFF_SLAB_PENDING) {
                begin_slab(p)?;
                if pf::<u32>(p, OFF_N) > 0 {
                    return Ok(true);
                }
                continue;
            }
            if let Some(part_gen) = advance_part_check(p) {
                let skipped = if !spec.skip_gens.is_null() && spec.nskip_gens > 0 {
                    let gens = opt_slice(spec.skip_gens, spec.nskip_gens as usize);
                    pull_gen_skipped(gens, part_gen)
                } else {
                    false
                };
                let pruned = if skipped {
                    true
                } else {
                    let e = pf::<*const CSiftPartitionEntry>(p, OFF_E);
                    let list = &*pf::<*const CSiftPlanPartList>(p, OFF_LIST);
                    let pi = pf::<c_int>(p, OFF_PI) as usize;
                    let mut pr = false;
                    sift_rs_f2_pull_prune_part(
                        prune.cast(),
                        e.cast(),
                        list.parts.add(pi).cast(),
                        stats.cast(),
                        &mut pr,
                    )?;
                    pr
                };
                if pruned {
                    *pf_mut::<c_int>(p, OFF_PI) += 1;
                    pull_stat_add(p, STAT_PARTS_SKIPPED, 1);
                } else {
                    pull_begin_part(p)?;
                }
                continue;
            }
            if !advance_entry_check(p) {
                return Ok(false);
            }
            let plan = &*pf::<*const CSiftPlanSnapshot>(p, OFF_PLAN);
            let ent = pf::<c_int>(p, OFF_ENT) as usize;
            let parts_arr = plan.partitions.cast::<CSiftPartitionEntry>();
            let mut pruned_ent = false;
            sift_rs_f2_pull_prune_entry(prune.cast(), parts_arr.add(ent).cast(), &mut pruned_ent)?;
            if pruned_ent {
                *pf_mut::<c_int>(p, OFF_ENT) += 1;
                pull_stat_add(p, STAT_PARTITIONS_SKIPPED, 1);
                continue;
            }
            pull_begin_entry(p)?;
        }
    }
}
unsafe fn fill_elems(p: *mut CSiftF2Pull, g: usize, off: u16, cnt: u16) {
    unsafe {
        let gr = &opt_slice(pf::<*const CPullGroup>(p, OFF_GRP), g + 1)[g];
        let es = &mut opt_slice_mut(pf::<*mut CSiftF2ElemStream>(p, OFF_ES), g + 1)[g];
        let (gcx_gen, poison) = (pf::<u64>(p, OFF_GCX_GEN), pf::<*const u64>(p, OFF_POISON));
        let sg = &opt_slice(pspec(p).group, g + 1)[g];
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
        let offs = if gr.has_layout {
            opt_slice(gr.lay.offsets, off_u + usize::from(cnt) + 1)
        } else {
            &[]
        };
        es.elem_lo = offs.get(off_u).copied().unwrap_or(0);
        es.elem_hi = offs.get(off_u + usize::from(cnt)).copied().unwrap_or(0);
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
pub unsafe fn sift_r3_rs_pull_payload(
    p: *mut c_void,
    i: c_int,
    row: u16,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pull: *mut CSiftF2Pull = p.cast();
        let _res: *const c_char = (|| -> *const c_char {
            let idx = i as usize;
            let v = &opt_slice(pf::<*const CSiftVec>(pull, OFF_VEC), idx + 1)[idx];
            let r = usize::from(row);
            if v.valid.is_null()
                || ((opt_slice(v.valid.cast_const(), (r >> 6) + 1)[r >> 6] >> (r & 63)) & 1) != 0
            {
                return ptr::null();
            }
            let slice_off = pf::<u16>(pull, OFF_SLICE_OFF);
            let at = u32::from(slice_off) + u32::from(row);
            if !pf::<*mut u8>(pull, OFF_TBL).is_null() {
                pull_table_payload_impl(pull, i, at, len)
            } else {
                match pull_index_payload_impl(pull, i, at, len) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = result_to_status(err, Err(e));
                        ptr::null()
                    }
                }
            }
        })();
        finish_out(out, err, _res)
    }
}
pub unsafe fn sift_r3_rs_pull_tag(
    p: *mut u8,
    i: c_int,
    row: u16,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let slice_off = pull_field::<u16>(p.cast(), OFF_SLICE_OFF);
        let at = u32::from(slice_off) + u32::from(row);
        let tag = if !pull_field::<*mut u8>(p.cast(), OFF_TBL).is_null() {
            pull_table_tag_impl(p, i, at)
        } else {
            match pull_index_tag_impl(p, i, at) {
                Ok(v) => v,
                Err(e) => {
                    let _ = result_to_status(err, Err(e));
                    0
                }
            }
        };
        finish_out(out, err, tag)
    }
}
pub unsafe fn sift_r3_rs_pull_next(
    p: *mut c_void,
    out: *mut *const CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pull: *mut CSiftF2Pull = p.cast();
        let res = (|| -> Result<*const CSiftF2ExtBatch, SiftError> {
            let off: u16;
            let cnt: u16;
            loop {
                while pf::<u32>(pull, OFF_OFF) >= pf::<u32>(pull, OFF_N) {
                    sift_pg_base::pg::error::pg_try(|eb| sift_host_check_interrupts(eb))?;
                    let is_table = !pf::<*mut u8>(pull, OFF_TBL).is_null();
                    let ok = if is_table {
                        pull_table_advance_impl(pull)?
                    } else {
                        pull_index_advance_impl(pull)?
                    };
                    if !ok {
                        return Ok(ptr::null());
                    }
                }
                let (cur_off, cur_n) = (pf::<u32>(pull, OFF_OFF), pf::<u32>(pull, OFF_N));
                let take = (cur_n - cur_off).min(VEC_LEN as u32) as u16;
                *pf_mut::<u32>(pull, OFF_OFF) = cur_off + u32::from(take);
                let p_live = pf::<*const u64>(pull, OFF_LIVE);
                let words = (cur_n as usize).div_ceil(64);
                let live_sl = opt_slice(p_live, words);
                if live_slice_any(live_sl, cur_off as u16, take) {
                    off = cur_off as u16;
                    cnt = take;
                    break;
                }
            }
            let is_table = !pf::<*mut u8>(pull, OFF_TBL).is_null();
            *pf_mut::<u16>(pull, OFF_SLICE_OFF) = off;
            if is_table {
                pull_table_fill_slice_impl(pull, off, cnt)?;
            } else {
                pull_index_fill_slice_impl(pull, off, cnt)?;
            }
            let (host, is_slab, slab_vis, part, pd, g) = (
                &*pf::<*const CSiftF2PullHost>(pull, OFF_HOST),
                pf::<bool>(pull, OFF_IS_SLAB),
                pf::<bool>(pull, OFF_SLAB_VISIBLE),
                pf::<*const CSiftPart>(pull, OFF_PART),
                pf::<*const CSiftPartDesc>(pull, OFF_PD),
                pf::<u32>(pull, OFF_G),
            );
            let (spec, out_ptr) = (pspec(pull), pf_mut::<CSiftF2ExtBatch>(pull, OFF_OUT));
            let (tids_p, live_p) = (pf::<*const u64>(pull, OFF_TIDS), pf::<*const u64>(pull, OFF_LIVE));
            *out_ptr = CSiftF2ExtBatch {
                n: cnt,
                col: pf::<*const CSiftVec>(pull, OFF_VEC),
                masks: pf::<*const CSiftVexprMaskIn>(pull, OFF_MASKS),
                tid: tids_p.add(usize::from(off)),
                live: live_p.add(usize::from(off) / 64),
                elem: ptr::null(),
                visible: host.visible || (is_slab && slab_vis),
                part: if !part.is_null() { pd.cast() } else { ptr::null() },
                granule: g,
            };
            if spec.ngroups > 0 {
                for grp_i in 0..spec.ngroups as usize {
                    fill_elems(pull, grp_i, off, cnt);
                }
                let out_ref = &mut *out_ptr;
                out_ref.elem = pf::<*const CSiftF2ElemStream>(pull, OFF_ES).cast();
            }
            let _ = (OFF_PLAN, OFF_STAGED_PX, OFF_E, OFF_LIST);
            Ok(out_ptr.cast_const())
        })();
        match res {
            Ok(v) => finish_out(out, err, v),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}
