use super::*;
pub(crate) struct MergeLookupPartBuildExecArgs<'a0> {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) src: *const SiftDerivedSourcePart,
    pub(crate) base_part: *const CPart,
    pub(crate) lin: *const CSiftCompactLineageView,
    pub(crate) srcs: &'a0 CMergeLookupSources,
    pub(crate) gstate: *const c_int,
    pub(crate) all_base_ref: bool,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
}
pub(crate) unsafe fn merge_lookup_part_build_exec(
    MergeLookupPartBuildExecArgs {
        heap,
        index,
        base,
        spec,
        src,
        base_part,
        lin,
        srcs,
        gstate,
        all_base_ref,
        build,
    }: MergeLookupPartBuildExecArgs<'_>,
) -> bool {
    unsafe {
        let desc = &(*src).part;
        let (ng, ns) = (desc.ngranules, (*lin).hdr.nsources as usize);
        let (ncols, base_rel) = ((*spec).plan.ncols as usize, (*base).rel);
        let dir = sift_part_granule_dir(base_rel, base_part.cast());
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let remap = match (*(*(*base).store).host).build_col_remap {
            Some(f) => f(
                (*base).store.cast(),
                base_rel.cast(),
                base_part.cast(),
                outer.cast(),
            ),
            None => ptr::null(),
        };
        if !(*spec).image_leaves.is_null() || !remap.is_null() {
            return false;
        }
        let base_dicts = host_alloc_bytes(ncols.max(1) * size_of::<*const SiftDictEnc>(), true)
            .cast::<*const SiftDictEnc>();
        let src_codes = host_alloc_bytes(ns.max(1) * size_of::<*mut *const u32>(), true)
            .cast::<*mut *const u32>();
        let nsrcs = srcs.n as usize;
        let sections = host_alloc_bytes(nsrcs.max(1) * size_of::<*const c_char>(), false)
            .cast::<*const c_char>();
        if !(*spec).dict_leaves.is_null() {
            if !all_base_ref {
                return false;
            }
            for i in 0..ns {
                *src_codes.add(i) = host_alloc_bytes(ncols.max(1) * size_of::<*const u32>(), true)
                    .cast::<*const u32>();
            }
            let mut leaf = -1;
            loop {
                leaf = bms_next_member((*spec).dict_leaves.cast(), leaf);
                if leaf < 0 {
                    break;
                }
                let ul = leaf as usize;
                if !load_lineage_dict_for_leaf(
                    base_rel.cast(),
                    base_part,
                    &*lin,
                    leaf,
                    ns,
                    base_dicts.add(ul),
                    |i, cm| *(*src_codes.add(i)).add(ul) = cm,
                ) {
                    return false;
                }
                for p in 0..nsrcs {
                    let li = *srcs.lineage.add(p) as usize;
                    if !(*(*src_codes.add(li)).add(ul)).is_null()
                        && has_dict_distinct(
                            (*(*srcs.dlps.add(p))).preagg.cast(),
                            (*spec).dict_leaves,
                        )
                    {
                        return false;
                    }
                }
            }
        }
        for p in 0..nsrcs {
            if !sift_derived_list_matches_plan(
                (*srcs.dlps.add(p)).cast(),
                &(*spec).plan as *const super::super::super::plan::SiftPreaggPlan,
                (*spec).plan.ncols,
            ) {
                return false;
            }
        }
        for p in 0..nsrcs {
            let sp = (*srcs.parts.add(p)).cast::<u8>();
            let ssec = sift_part_section(
                sp.cast(),
                sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16,
            );
            let pa = (*(*srcs.dlps.add(p))).preagg.cast::<CPreaggPart>();
            *sections.add(p) = sift_part_view_section(index, sp.cast(), ssec)
                .cast::<c_char>()
                .add((*pa).sec_base as usize);
        }
        let mut any_dirty = false;
        for g in 0..(ng as usize) {
            any_dirty |= *gstate.add(g) == SIFT_MLU_DIRTY;
        }
        let lookup = sift_derived_list_begin_on_view(
            (&(*spec).lookup as *const super::super::abi::CListLookupSource).cast(),
            &(*spec).plan as *const super::super::super::plan::SiftPreaggPlan,
            ng,
            (*build).lookup_view.cast(),
            true,
            (*spec).granularity == SIFT_PREAGG_GRANULE as i32,
            (*build).budget,
        );
        if lookup.is_null() {
            return false;
        }
        let mut predicate = CDerivedPredicate::default();
        let mut input = CPreaggPartInput {
            base,
            part: base_part,
            remap,
            predicate: ptr::null(),
            dv: ptr::null(),
            cd_map: ptr::null_mut(),
            local_dicts: ptr::null_mut(),
        };
        let mut want: *mut bool = ptr::null_mut();
        let mut phys_want: *mut bool = ptr::null_mut();
        let (mut pred_want, mut pred_phys) = (ptr::null_mut(), ptr::null_mut());
        let mut gran_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        if any_dirty {
            predicate = sift_derived_predicate_begin(heap, (*spec).predicate.cast());
            input.predicate = &predicate;
            want = host_alloc_bytes(ncols.max(1), true).cast::<bool>();
            let mut leaf = -1;
            loop {
                leaf = bms_next_member((*spec).input_leaves, leaf);
                if leaf < 0 {
                    break;
                }
                *want.add(leaf as usize) = true;
            }
            phys_want = sift_preagg_physical_columns((&raw const input).cast(), want);
            if !predicate.qual.is_null() {
                super::super::build_read::compute_pred_masks(
                    (&raw const input).cast(),
                    ncols,
                    want,
                    &mut pred_want,
                    &mut pred_phys,
                );
            }
            gran_cx = sift_mem_allocset_create(outer.cast(), c"sift merge lookup granule".as_ptr())
                .cast();
        }
        let mut complete = true;
        for g in 0..ng {
            if !complete {
                break;
            }
            sift_host_preagg_check_interrupts();
            let gs = *gstate.add(g as usize);
            let gd = dir.add(g as usize);
            if gs == SIFT_MLU_DIRTY {
                let mut selected = ptr::null();
                let mut nrows = c_int::from((*gd).nrows);
                MemoryContextSwitchTo(gran_cx);
                let sncols = (*(*base).store).spec.ncols as usize;
                let cols =
                    host_alloc_bytes(sncols.max(1) * size_of::<crate::shared::CColIn>(), false);
                if sift_preagg_read_granule(SiftPreaggReadGranuleArgs {
                    input: (&raw const input).cast(),
                    spec: spec.cast(),
                    g,
                    gd,
                    want,
                    phys_want,
                    pred_want,
                    pred_phys,
                    dicts: base_dicts,
                    images: ptr::null_mut(),
                    cols: cols.cast(),
                    selection: &mut selected,
                    nrows_out: &mut nrows,
                }) {
                    complete &= sift_derived_list_add(
                        lookup,
                        g,
                        cols.cast(),
                        nrows,
                        base_dicts,
                        (*gd).data_len as u64,
                        selected,
                    );
                } else {
                    sift_derived_list_skip_granule(lookup, g);
                    complete = false;
                }
                MemoryContextSwitchTo(outer.cast());
                MemoryContextReset(gran_cx);
                (*build).granules_read += 1;
                (*build).base_rows_rescanned += u64::from((*gd).nrows);
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.base_rows_rescanned += i64::from((*gd).nrows);
                }
                (*build).scanned_bytes += u64::from((*gd).data_len);
            } else {
                let gm = &*srcs.gmap.add(g as usize);
                let p = gm.src_idx as usize;
                let pslot = record_payload_slot(&**srcs.recs.add(p), gm.src_granule);
                let li = *srcs.lineage.add(p) as usize;
                complete &= sift_derived_list_copy_granule_remap(
                    lookup,
                    *srcs.dlps.add(p),
                    *sections.add(p),
                    pslot,
                    g,
                    gd.cast(),
                    *src_codes.add(li),
                    gs == SIFT_MLU_ROUTE_ONLY,
                );
            }
        }
        if !gran_cx.is_null() {
            MemoryContextDelete(gran_cx);
        }
        if any_dirty {
            sift_derived_predicate_end((&raw mut predicate).cast());
        }
        if !complete {
            sift_derived_list_abort(lookup);
            return false;
        }
        let mut sec = [CSecInput::default(); 2];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16;
        let mut deps_refs = false;
        sift_derived_list_set_deps_out(lookup, &mut sec[1], ptr::null_mut(), &mut deps_refs);
        sift_f2c_phase_visit(60);
        sift_f2c_phase_visit(61);
        sec[0].data = sift_derived_list_finish(lookup, ng, ptr::null(), &mut sec[0].len).cast();
        if sec[0].data.is_null() {
            if sec[1].tag == sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16
                && sec[1].fill.is_some()
            {
                sift_deps_writer_close(sec[1].fill_arg.cast());
            }
            return false;
        }
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = u16::from(desc.level);
        pin.ncols = ncols as u16;
        pin.nrows = desc.nrows;
        pin.ngranules = ng;
        pin.granule_rows = (*base_part).hdr.granule_rows;
        pin.sections = sec.as_ptr();
        pin.nsections = if !sec[1].data.is_null() || sec[1].fill.is_some() {
            2
        } else {
            1
        };
        pin.inline_extent_cap = -1;
        let mut record = SiftDerivedRecord::default();
        record.link.src_gen = desc.part_gen;
        record.part.level = desc.level;
        record.link.flags = SIFT_DERIVED_BATCH_DV
            | SIFT_DERIVED_PART_PARTIALS
            | sift_derived_list_link_flags((sec[0].data).cast())
            | if deps_refs {
                SIFT_DERIVED_LOOKUP_REFS
            } else {
                0
            }
            | if all_base_ref && !(*spec).dict_leaves.is_null() {
                SIFT_DERIVED_BASE_DICT_REF
            } else {
                0
            };
        let pgen = sift_manifest_new_gen(index, 1);
        pin.part_gen = pgen;
        record.link.derived_gen = pgen;
        (*(&raw mut pin._pad3).cast::<bool>()) = true;
        let has_deps = sec[1].tag == sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16
            && (!sec[1].data.is_null() || sec[1].fill.is_some());
        let has_rdep = has_deps
            && if !sec[1].data.is_null() {
                (sec[1].data.byte_add(6).cast::<u16>().read() & SIFT_LDEP_HDR_HAS_RDEP) != 0
            } else {
                sift_deps_writer_has_rdep(sec[1].fill_arg.cast())
            };
        record.part = sift_part_write(index, &pin);
        if sec[1].tag == sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16
            && sec[1].fill.is_some()
        {
            sift_deps_writer_close(sec[1].fill_arg.cast());
        }
        if has_deps {
            sift_lookup_deps_note_written(index, has_rdep);
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.payload_bytes_written += record.part.nbytes as i64;
        }
        sift_uncommitted_guard_track_part(
            derived_build_guard_ptr(build),
            &record.part,
            SIFT_DERIVED_PART_ID,
        );
        sift_derived_append(build.cast(), &record);
        true
    }
}
