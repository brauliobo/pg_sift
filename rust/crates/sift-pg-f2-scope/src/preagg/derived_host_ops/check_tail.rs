//! Split submodule of `derived_host_ops`.

use super::*;

/* ---- 3. Tail & check helpers ---- */

pub(crate) unsafe fn sift_host_derived_part_blocks(
    index: *mut sift_abi::HostRel,
    desc: &SiftPartDesc,
    n_out: &mut c_int,
) -> *mut SiftExtentC {
    // SAFETY: opens part and returns block extents.
    unsafe {
        let p = sift_part_open_desc(index, desc, sift_derived_part_id(index));
        sift_part_blocks(p, n_out)
    }
}

pub(crate) unsafe fn sift_host_derived_part_extents_cost(
    index: *mut sift_abi::HostRel,
    desc: &SiftPartDesc,
) -> u64 {
    // SAFETY: opens part and computes page cost.
    unsafe {
        let p = sift_part_open_desc(index, desc, sift_derived_part_id(index)).cast::<CPart>();
        1 + ((*p).nextlist_pages as u64) + u64::from((*p).hdr.total_extents)
    }
}

pub(crate) unsafe fn sift_host_derived_part_tail_info(part: *const CPart, out: &mut CPartTailInfo) {
    // SAFETY: reads `CPart` fields.
    unsafe {
        let p = &*part;
        let tail = CDerivedTailPart {
            stream: p.extents.cast(),
            nstream: p.hdr.total_extents,
            _pad: [0; 4],
        };
        *out = CPartTailInfo {
            part_gen: p.hdr.part_gen,
            header_blk: p.header_blk,
            total_extents: p.hdr.total_extents,
            extents_off: p.hdr.extents_off,
            inline_meta_len: p.hdr.inline_meta_len,
            stream_hi: sift_tail_stream_hi(tail.stream, tail.nstream),
            nextlist_pages: p.nextlist_pages,
            extlist_pages: p.extlist_pages,
            extents: p.extents.cast(),
            is_packed: p.is_packed,
            is_remote: !p.remote.is_null(),
            _pad: [0; 6],
        };
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_tail_blocks_from(
    extents: *const SiftExtentC,
    n: u32,
    cut: u32,
) -> u64 {
    // SAFETY: direct call.
    unsafe { sift_tail_blocks_from(extents, n, cut) }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_open_part_rec(
    index: *mut sift_abi::HostRel,
    rec: *const SiftDerivedRecord,
) -> *const sift_pg_col::host::types::CSiftPart {
    // SAFETY: opens derived part.
    unsafe { sift_part_open_desc(index, &(*rec).part, sift_derived_part_id(index)) }
}

pub(crate) unsafe fn sift_host_derived_reclaimable_blocks(
    index: *mut sift_abi::HostRel,
    hw: u32,
    top: u32,
    reusable_out: &mut u64,
    has_pending_out: &mut bool,
) -> u64 {
    // SAFETY: direct calls.
    unsafe {
        let mut meta = sift_col_meta_read(index);
        let space = sift_f2_inspect_free(index);
        meta.high_water = hw;
        *reusable_out = space.reusable_blocks;
        *has_pending_out = space.quarantine_blocks != 0 || space.struct_pending_blocks != 0;
        sift_f2_reclaimable_blocks(index, &meta, top)
    }
}

pub(crate) unsafe fn sift_host_derived_tail_coarse(
    index: *mut sift_abi::HostRel,
    use_blocks_as_hw: bool,
    blocks: u32,
    meta_out: *mut CColMetaPageData,
    hw_out: &mut u32,
    nblocks_out: &mut u32,
    coarse_out: &mut CTailCoarse,
) {
    // SAFETY: direct calls.
    unsafe {
        let mut meta = MaybeUninit::<CColMetaPageData>::zeroed().assume_init();
        let nblocks = if use_blocks_as_hw {
            blocks
        } else {
            sift_host_derived_rel_nblocks(index)
        };
        let hw = if !use_blocks_as_hw {
            meta = sift_col_meta_read(index);
            meta.high_water
        } else {
            blocks
        };
        if !meta_out.is_null() {
            *meta_out = meta;
        }
        *hw_out = hw;
        *nblocks_out = nblocks;
        *coarse_out = sift_fsm_tail_coarse(index, hw, nblocks);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_host_derived_relocate_batch_exec(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    next: *mut SiftDerivedLedger,
    parts: *const *const sift_pg_col::host::types::CSiftPart,
    nparts: c_int,
    cut: u32,
    to: *const SiftExtentC,
    nto: c_int,
    guard: *mut sift_abi::HostBuildGuard,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let np = nparts.max(0) as usize;
        let moves = if np > 0 {
            host_alloc_bytes(np * size_of::<CPartMove>(), true).cast::<CPartMove>()
        } else {
            ptr::null_mut()
        };
        let mut to_at = 0;
        let mut to_used = 0u32;
        for i in 0..np {
            let p = (*parts.add(i)).cast::<CPart>();
            let pwant = sift_tail_blocks_from((*p).extents.cast(), (*p).hdr.total_extents, cut);
            let mut pnto = 0;
            let pto = super::super::derived_maint_api::tail::sift_derived_tail_take_extents(
                to,
                nto,
                &mut to_at,
                &mut to_used,
                pwant,
                &mut pnto,
            );
            let mv = sift_part_move_tail_guarded(index, p.cast(), cut, pto, pnto, guard);
            *moves.add(i) = mv;
            for j in 0..((*next).n as usize) {
                let rec = (*next).records.add(j);
                if (*rec).link.derived_gen == (*p).hdr.part_gen {
                    (*rec).part.header_blk = mv.header_blk;
                }
            }
        }
        super::super::derived_ledger_api::dir::sift_derived_ledger_write_below(
            index, next, previous, guard, cut,
        );
        sift_host_derived_crash_tail_move_post_p2();
        let hz = ReadNextFullTransactionId();
        for mv in sift_pg_base::guard::opt_slice(moves, np) {
            sift_fsm_release(index, mv.freed.cast(), mv.nfreed, hz);
        }
    }
}

pub(crate) unsafe fn sift_host_derived_reclaim_pacer_defer(
    index: *mut sift_abi::HostRel,
    claim: *const c_void,
) -> bool {
    // SAFETY: `claim.tier` is c_int at offset 20.
    unsafe {
        let tier = claim.byte_add(20).cast::<c_int>().read();
        if sift_worker_paced() && sift_pacer_defer(tier, sift_host_derived_rel_oid(index)) {
            sift_maint_skip(SKIP_OLTP_PRESSURE);
            return true;
        }
        false
    }
}

pub(crate) unsafe fn sift_host_derived_tail_shrink(
    index: *mut sift_abi::HostRel,
    aggressive: bool,
    standby_skipped_out: &mut bool,
    lock_skipped_out: &mut bool,
) -> u64 {
    // SAFETY: direct call.
    unsafe {
        let s = sift_fsm_tail_shrink(index, aggressive);
        *standby_skipped_out = s.standby_skipped;
        *lock_skipped_out = s.lock_skipped;
        s.blocks_truncated
    }
}

pub(crate) unsafe fn sift_host_derived_check_read_meta(
    index: *mut sift_abi::HostRel,
    guarded_out: &mut bool,
    meta_buf: *mut CColMetaPageData,
    totals_out: &mut CCheckMetaTotals,
) {
    // SAFETY: reads meta under horizon guard.
    unsafe {
        *guarded_out = sift_horizon_read_guard(index);
        let m = sift_col_meta_read(index);
        *meta_buf = m;
        *totals_out = CCheckMetaTotals {
            total_rows: m.total_rows,
            total_bytes: m.total_bytes,
            ro_compat_flags: m.ro_compat_flags,
            manifest_version: m.manifest_version,
        };
    }
}

pub(crate) unsafe fn sift_host_derived_check_close_base(
    heap: *mut sift_abi::HostRel,
    base_buf: *mut c_void,
    base_guarded: bool,
) {
    // SAFETY: unguards and closes base.
    unsafe {
        let b = &*base_buf.cast::<CDerivedBase>();
        sift_horizon_read_unguard(b.rel, base_guarded);
        sift_derived_base_close(base_buf, heap);
    }
}

pub(crate) unsafe fn sift_host_derived_check_part_open(
    index: *mut sift_abi::HostRel,
    desc: &SiftPartDesc,
    ng_out: &mut u32,
    nrows_out: &mut u64,
    has_dv_out: &mut bool,
) -> *mut sift_pg_col::host::types::CSiftPart {
    // SAFETY: opens derived part.
    unsafe {
        let p = sift_part_open_desc(index, desc, sift_derived_part_id(index)).cast::<CPart>();
        *ng_out = (*p).hdr.ngranules;
        *nrows_out = (*p).hdr.nrows;
        *has_dv_out = !sift_part_section(
            p.cast(),
            sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
        )
        .is_null();
        p.cast()
    }
}

pub(crate) unsafe fn sift_host_derived_check_route_sec(
    index: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    data_out: &mut *const c_void,
    len_out: &mut u64,
) {
    // SAFETY: verifies routing section presence.
    unsafe {
        let rsec = sift_part_section(
            part,
            sift_f2_wire::tags::SiftSectionTag::SecLookupRoute as u16,
        );
        if rsec.is_null() {
            sift_host_derived_corrupt(
                index,
                c"A lookup routing directory part has no routing section.".as_ptr(),
            );
        }
        *data_out = sift_part_view_section(index, part, rsec);
        *len_out = sift_part_section_length(index, part, rsec);
    }
}

pub(crate) unsafe fn sift_host_derived_check_preagg_part(
    index: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) {
    // SAFETY: verifies preagg granules and dicts.
    unsafe {
        let mut pa = sift_preagg_part_open(index, part);
        let lookup = sift_derived_list_open(index, part);
        if !lookup.is_null() {
            pa = (*lookup).preagg.cast();
        }
        if pa.is_null() {
            sift_host_derived_corrupt(
                index,
                c"A derived preaggregate part has no aggregate section.".as_ptr(),
            );
        }
        for c in 0..(c_int::from((*pa).hdr.ncubes)) {
            for g in 0..(*pa).hdr.ngranules {
                let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
                sift_preagg_gran_read(index, pa, c, g, &mut gran);
                if !gran.cells.is_null() {
                    sift_host_free(gran.cells);
                }
            }
        }
        if !lookup.is_null() {
            sift_derived_list_close(lookup);
        }
        sift_part_dicts_verify(index, part);
    }
}

pub(crate) unsafe fn sift_host_derived_check_proj_part(
    index: *mut sift_abi::HostRel,
    proj_layout: *const c_void,
    desc: &SiftPartDesc,
) {
    // SAFETY: `SiftProjPartSpec.spec` is at offset 0.
    unsafe {
        let mut e = MaybeUninit::<CPartEntry>::zeroed().assume_init();
        e.part_id = u64::from(sift_derived_part_id(index));
        let mut granules = 0u64;
        let mut part_rows = 0u64;
        sift_f2_check_part(index, proj_layout, &e, desc, &mut granules, &mut part_rows);
    }
}

pub(crate) unsafe fn sift_host_derived_check_scope_cow_part(
    index: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) {
    // SAFETY: checks presence of at least one scope CoW section.
    unsafe {
        if sift_part_section(
            part,
            sift_f2_wire::tags::SiftSectionTag::SecScopeCowChunk as u16,
        )
        .is_null()
            && sift_part_section(
                part,
                sift_f2_wire::tags::SiftSectionTag::SecScopeCowEm as u16,
            )
            .is_null()
            && sift_part_section(
                part,
                sift_f2_wire::tags::SiftSectionTag::SecScopeCowMm as u16,
            )
            .is_null()
        {
            sift_host_derived_corrupt(
                index,
                c"A derived scope part has no scope summary or chunk.".as_ptr(),
            );
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_check_part_blocks(
    part: *mut sift_pg_col::host::types::CSiftPart,
) {
    let mut n = 0;
    // SAFETY: validates part block list.
    unsafe {
        let _ = sift_part_blocks(part, &mut n);
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_check_packed_dv(
    index: *mut sift_abi::HostRel,
    rec: *const SiftDerivedRecord,
    part: *mut sift_pg_col::host::types::CSiftPart,
    ngranules: u32,
    nrows: u64,
    dir: *const c_void,
) {
    // SAFETY: validates packed DV section.
    unsafe {
        let _ = sift_preagg_packed_dv(index, rec, part, ngranules, nrows, dir.cast());
    }
}

unsafe extern "C" fn collect_base_part_cb(
    base: *mut c_void,
    entry: *const CPartEntry,
    arg: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let c = &*arg.cast::<CollectBaseCtx>();
        let mut np = 0;
        let parts = sift_manifest_read_parts(base, entry, &mut np);
        for pd in sift_pg_base::guard::opt_slice(parts, np as usize) {
            for i in 0..(c.ngens as usize) {
                if !*c.found.add(i) && *c.gens.add(i) == pd.part_gen {
                    *c.found.add(i) = true;
                    *c.descs.add(i) = *pd;
                    *c.pids.add(i) = (*entry).part_id as u32;
                    break;
                }
            }
        }
        if !parts.is_null() {
            sift_host_free(parts);
        }
        false
    }
}

pub(crate) unsafe fn sift_host_derived_check_collect_base_parts(
    base_rel: *mut c_void,
    gens: *const u64,
    ngens: c_int,
    found: *mut bool,
    descs: *mut SiftPartDesc,
    pids: *mut u32,
) {
    // SAFETY: walks manifest partitions.
    unsafe {
        let mut ctx = CollectBaseCtx {
            gens,
            ngens,
            found,
            descs,
            pids,
        };
        let _ = sift_manifest_any_partition(base_rel, collect_base_part_cb, (&raw mut ctx).cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_check_base_manifest_ver(base_rel: *mut c_void) -> u64 {
    // SAFETY: reads base meta page.
    unsafe { sift_col_meta_read(base_rel.cast()).manifest_version }
}

pub(crate) unsafe fn sift_host_derived_check_open_base_dir(
    base_rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
    ng_out: &mut u32,
    dir_out: &mut *const c_void,
) {
    // SAFETY: opens base part and reads granule dir.
    unsafe {
        let bpart = sift_part_open_desc(base_rel.cast(), desc, part_id).cast::<CPart>();
        *ng_out = (*bpart).hdr.ngranules;
        *dir_out = sift_part_granule_dir(base_rel.cast(), bpart.cast()).cast();
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_dir_offset(
    dir: *const CSiftGranuleDesc,
    off: u32,
) -> *const c_void {
    // SAFETY: pointer arithmetic on `CSiftGranuleDesc` array.
    unsafe { dir.add(off as usize).cast() }
}

/* ---- 4. DV-diff helpers for `derived_plan_api::dv_bits` ---- */

#[inline]
pub(crate) unsafe fn sift_host_derived_dv_gran_ndead(dv: *const c_void, g: u32) -> u32 {
    if dv.is_null() {
        return 0;
    }
    // SAFETY: `dv` is a valid `CDv`.
    unsafe {
        let dg = sift_dv_granule(dv.cast(), g);
        if !dg.is_null() { (*dg).ndead as u32 } else { 0 }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_host_derived_dv_diff_prep(
    base: *const CDerivedBase,
    bpart: *mut sift_pg_col::host::types::CSiftPart,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    remap_out: &mut *const c_void,
    dicts_out: &mut *const c_void,
    local_out: &mut *const c_void,
    has_pred_out: &mut bool,
    bpart_ng_out: &mut u32,
    bpart_nrows_out: &mut u64,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let b = base;
        let bp = bpart.cast::<CPart>();
        let sp = spec;
        let remap = match (*(*(*b).store).host).build_col_remap {
            Some(f) => f(
                (*b).store,
                (*b).rel.cast(),
                bp,
                sift_f2c_current_mem_ctx().cast(),
            ),
            None => ptr::null_mut(),
        };
        let ncols = (*sp).plan.ncols.max(1) as usize;
        let dicts = host_alloc_bytes(ncols * size_of::<*const SiftDictEnc>(), true)
            .cast::<*const SiftDictEnc>();
        let local = sift_preagg_part_dicts((*b).rel, bpart, remap.cast(), spec, dicts);
        *remap_out = remap.cast();
        *dicts_out = dicts.cast();
        *local_out = local;
        *has_pred_out = !(*sp).predicate.is_null();
        *bpart_ng_out = (*bp).hdr.ngranules;
        *bpart_nrows_out = (*bp).hdr.nrows;
    }
}

pub(crate) unsafe fn sift_host_derived_dv_dicts_need_dpart(
    r: &SiftDerivedRecord,
    spec: *const CPreaggIndexSpec,
    local: *const c_void,
) -> bool {
    // SAFETY: checks dict_leaves against local bitmapset.
    unsafe {
        if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
            return false;
        }
        let dl = (*spec).dict_leaves;
        let mut leaf = -1;
        loop {
            leaf = bms_next_member(dl.cast(), leaf);
            if leaf < 0 {
                return false;
            }
            if !bms_is_member(leaf, local.cast()) {
                return true;
            }
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_dv_dicts_match(
    index: *mut sift_abi::HostRel,
    r: &SiftDerivedRecord,
    dpart: *mut sift_pg_col::host::types::CSiftPart,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    local: *const c_void,
    dicts: *const c_void,
) -> bool {
    // SAFETY: direct call to Rust `sift_preagg_dicts_match`.
    unsafe { sift_preagg_dicts_match(index, r, dpart, spec, local, dicts.cast()) }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_host_derived_dv_open_packed(
    index: *mut sift_abi::HostRel,
    r: *const SiftDerivedRecord,
    dpart: *mut sift_pg_col::host::types::CSiftPart,
    use_dpart_hdr: bool,
    bpart_ng: u32,
    bpart_nrows: u64,
    dir: *const CSiftGranuleDesc,
    base_gran: u32,
) -> *const c_void {
    // SAFETY: direct call to Rust `sift_preagg_packed_dv`.
    unsafe {
        let dp = dpart.cast::<CPart>();
        let ng = if use_dpart_hdr {
            (*dp).hdr.ngranules
        } else {
            bpart_ng
        };
        let nr = if use_dpart_hdr {
            (*dp).hdr.nrows
        } else {
            bpart_nrows
        };
        sift_preagg_packed_dv(index, r, dpart, ng, nr, dir.add(base_gran as usize))
    }
}

#[inline]
pub(crate) unsafe fn sift_host_derived_dv_open_cd_part(
    index: *mut sift_abi::HostRel,
    r: *const SiftDerivedRecord,
    dir: *const CSiftGranuleDesc,
    ng: u32,
) -> *const c_void {
    // SAFETY: direct call to Rust `sift_preagg_cd_part_dv`.
    unsafe { sift_preagg_cd_part_dv(index, r, dir, ng) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_host_derived_dv_pred_excluded(
    heap: *mut sift_abi::HostRel,
    base: *const c_void,
    bpart: *mut sift_pg_col::host::types::CSiftPart,
    remap: *const c_void,
    spec: *const CPreaggIndexSpec,
    pred_state: &mut *mut c_void,
    gdesc: *const CSiftGranuleDesc,
    g: u32,
    reuse_dv: *const c_void,
    reuse_g: u32,
    cur_dv: *const c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut st = (*pred_state).cast::<DvPredState>();
        if st.is_null() {
            let sp = spec;
            st = host_alloc_bytes(size_of::<DvPredState>(), true).cast();
            (*st).predicate = sift_derived_predicate_begin(heap, (*sp).predicate);
            (*st).input = CPreaggPartInput {
                base: base.cast(),
                part: bpart.cast(),
                remap: remap.cast(),
                predicate: &raw const (*st).predicate,
                dv: ptr::null(),
                cd_map: ptr::null_mut(),
                local_dicts: ptr::null_mut(),
            };
            (*st).want = host_alloc_bytes((*sp).plan.ncols.max(1) as usize, true).cast();
            sift_preagg_want_predicate((&raw const (*st).input).cast(), (*st).want);
            (*st).phys = sift_preagg_physical_columns((&raw const (*st).input).cast(), (*st).want);
            (*st).gran_cx = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx(),
                c"sift derived plan dv predicate".as_ptr(),
            )
            .cast();
            *pred_state = st.cast();
        }
        sift_preagg_dv_diff_excluded(
            (&raw const (*st).input).cast(),
            gdesc,
            g,
            reuse_dv,
            reuse_g,
            cur_dv,
            (*st).want,
            (*st).phys,
            (*st).gran_cx,
        )
    }
}

pub(crate) unsafe fn sift_host_derived_dv_pred_end(pred_state: *mut DvPredState) {
    if pred_state.is_null() {
        return;
    }
    // SAFETY: releases predicate state.
    unsafe {
        let st = pred_state;
        if !(*st).gran_cx.is_null() {
            MemoryContextDelete((*st).gran_cx);
        }
        sift_derived_predicate_end((&raw mut (*st).predicate).cast());
    }
}
