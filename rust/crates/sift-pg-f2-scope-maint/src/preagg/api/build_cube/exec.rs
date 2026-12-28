use super::*;
struct RollupPartialsIntoArgs<'a0, 'a1> {
    index: *mut sift_abi::HostRel,
    spec: *const CPreaggIndexSpec,
    dicts: *const *const SiftDictEnc,
    ng: u32,
    rows: u64,
    granule_rows: u32,
    level: u8,
    partials: &'a0 mut CSecInput,
    sec: &'a1 mut CSecInput,
}
unsafe fn rollup_partials_into(
    RollupPartialsIntoArgs {
        index,
        spec,
        dicts,
        ng,
        rows,
        granule_rows,
        level,
        partials,
        sec,
    }: RollupPartialsIntoArgs<'_, '_>,
) {
    unsafe {
        sec.data = (sift_preagg_rollup_partials(SiftPreaggRollupPartialsArgs {
            index,
            spec: spec.cast(),
            dicts,
            ng,
            rows,
            granule_rows,
            level,
            partials: *partials,
            out_len: &mut sec.len,
        }))
        .cast_const()
        .cast();
        if sec.data.is_null() {
            *partials = CSecInput::default();
        }
    }
}
pub(crate) struct SiftPreaggBuildCubeExecArgs {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) desc: *const SiftPartDesc,
    pub(crate) part_id: u32,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) record: SiftDerivedRecord,
    pub(crate) first: u32,
    pub(crate) end: u32,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
    pub(crate) sink: *const CPreaggRangeSink,
}
pub(crate) unsafe fn sift_preagg_build_cube_exec(
    SiftPreaggBuildCubeExecArgs {
        heap,
        index,
        base,
        desc,
        part_id,
        spec,
        record,
        first,
        end,
        build,
        sink,
    }: SiftPreaggBuildCubeExecArgs,
) {
    unsafe {
        let base_rel = (*base).rel;
        let part = sift_part_open_desc(base_rel, desc, part_id).cast::<CPart>();
        let dir = sift_part_granule_dir(base_rel, part.cast());
        let outer = sift_f2c_current_mem_ctx().cast::<c_void>();
        let remap = match (*(*(*base).store).host).build_col_remap {
            Some(f) => f(
                (*base).store.cast_const().cast(),
                base_rel.cast(),
                part.cast_const().cast(),
                outer.cast(),
            ),
            None => ptr::null_mut(),
        };
        let has_lookup = !(*spec).lookup.decl.is_null();
        let by_granule = (*spec).granularity == SIFT_PREAGG_GRANULE as i32;
        let granule_links = (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let batch = by_granule || has_lookup;
        let target = preagg_batch_target((*build).budget);
        let previous = (*build).previous;
        let mut old = if !previous.is_null() {
            sift_derived_record(previous, (*desc).part_gen)
        } else {
            ptr::null()
        };
        let mut predicate = sift_derived_predicate_begin(heap, (*spec).predicate);
        let gran_cx = sift_mem_allocset_create(outer.cast(), c"sift preagg base granule".as_ptr());
        let prior_cx =
            sift_mem_allocset_create(outer.cast(), c"sift preagg previous payload".as_ptr());
        let batch_cx = sift_mem_allocset_create(outer.cast(), c"sift preagg payload".as_ptr());
        let ncols = (*spec).plan.ncols as usize;
        let dicts = host_alloc_bytes(ncols.max(1) * size_of::<*const SiftDictEnc>(), true)
            .cast::<*const SiftDictEnc>();
        let want = host_alloc_bytes(ncols.max(1), true).cast::<bool>();
        let mut pred_want: *mut bool = ptr::null_mut();
        let mut pred_phys: *mut bool = ptr::null_mut();
        let mut input = CPreaggPartInput {
            base,
            part,
            remap,
            predicate: &predicate,
            dv: ptr::null(),
            cd_map: ptr::null_mut(),
            local_dicts: ptr::null_mut(),
        };
        let mut prior = PriorSourceCache {
            cx: prior_cx.cast(),
            rec: SiftDerivedRecord::default(),
            src: PackedPreaggSource::zero(),
            valid: false,
        };
        let runs = CPreaggSectionOpener {
            index,
            ncols: (*spec).plan.ncols,
            level: (*desc).level,
            _pad0: [0; 3],
            granule_rows: (*part).hdr.granule_rows,
            _pad1: 0,
        };
        let mut prior_dv: *const CDv = ptr::null();
        input.cd_map = sift_preagg_cd_load_part(
            base_rel.cast(),
            (*build).plan.cast(),
            part_id,
            (*desc).part_gen,
            (*part).hdr.ngranules,
            (*spec).att_bloom,
        );
        let span_ng = if !sink.is_null() {
            (*desc).ngranules
        } else {
            end - first
        };
        let mut part_partials = !by_granule
            && (has_lookup
                || (span_ng > 1
                    && (((*spec).stream_caps.summary_flags & (1u32 << 1)) != 0
                        || sift_preagg_plan_keeps_fact_lists(&(*spec).plan)
                        || !input.cd_map.is_null()
                        || ((*spec).granularity == SIFT_PREAGG_PART as i32 && base_rel == heap)
                        || (!old.is_null()
                            && ((*old).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0))));
        if !by_granule && !part_partials {
            old = ptr::null();
        }
        if ((*desc).flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
            && (*desc).dv_blk != INVALID_BLOCK_NUMBER
        {
            let ngp = (*part).hdr.ngranules as usize;
            let grows = host_alloc_bytes(ngp.max(1) * size_of::<u16>(), false).cast::<u16>();
            for g in 0..ngp {
                *grows.add(g) = (*dir.add(g)).nrows;
            }
            input.dv = sift_dv_read(base_rel, desc, part_id, grows).cast();
        }
        if !old.is_null()
            && !by_granule
            && ((*old).link.flags & SIFT_DERIVED_PART_PARTIALS) == 0
            && !(has_lookup && (*old).part.ngranules == (*part).hdr.ngranules)
            && !(granule_links && ((*old).link.flags & SIFT_DERIVED_BATCH_DV) != 0)
        {
            old = ptr::null();
        }
        if !old.is_null()
            && (*old).link.derived_gen != 0
            && ((*old).link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV)) == 0
        {
            if by_granule {
                let prior_part = sift_part_open_desc(index, &(*old).part, SIFT_DERIVED_PART_ID);
                prior_dv = sift_preagg_packed_dv(
                    index,
                    old,
                    prior_part,
                    (*part).hdr.ngranules,
                    (*part).hdr.nrows,
                    dir,
                )
                .cast();
            } else {
                prior_dv = sift_preagg_cd_part_dv(index, old, dir, (*part).hdr.ngranules).cast();
                if (*old).link.src_dv_gen != 0 && prior_dv.is_null() {
                    old = ptr::null();
                }
            }
        }
        input.local_dicts =
            sift_preagg_part_dicts(base_rel, part.cast(), remap.cast(), spec, dicts);
        let has_local_dicts = !input.local_dicts.is_null();
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*spec).input_leaves, leaf);
            if leaf < 0 {
                break;
            }
            *want.add(leaf as usize) = true;
        }
        let phys_want = sift_preagg_physical_columns((&raw const input).cast(), want);
        if !predicate.qual.is_null() {
            super::super::build_read::compute_pred_masks(
                (&raw const input).cast(),
                ncols,
                want,
                &mut pred_want,
                &mut pred_phys,
            );
        }
        let slice_partials = !by_granule
            && !has_lookup
            && sink.is_null()
            && part_partials
            && granule_links
            && !previous.is_null()
            && (*previous).header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let mut repack_set = DerivedRepackSet::default();
        let repack_sliced = first == 0
            && end == (*desc).ngranules
            && !old.is_null()
            && (by_granule || slice_partials)
            && part_repack_payloads(previous, (*desc).part_gen, &mut repack_set);
        if repack_sliced && slice_partials {
            repack_set.all = true;
        }
        let mut g = first;
        while g < end {
            let (start, mut batch_record) = (g, record);
            let mut sec = CSecInput {
                tag: sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                ..CSecInput::default()
            };
            let mut partials = CSecInput {
                tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16,
                ..CSecInput::default()
            };
            let mut raw_sec = CSecInput::default();
            let mut budget = CPreaggBudget {
                data: 0,
                elem_data: 0,
                used: [0; 2],
                used_exempt: 0,
                unfolded: 0,
                slack: SIFT_PAG_BUDGET_SLACK,
                cap: if has_lookup {
                    (*build).budget
                } else if batch {
                    0
                } else {
                    (*build).budget / 2
                },
            };
            let mut images: *mut c_void = ptr::null_mut();
            let mut stop = end;
            let (mut rows, mut decoded_rows, mut copied_rows) = (0u64, 0u64, 0u64);
            let mut complete = true;
            MemoryContextSwitchTo(batch_cx.cast());
            if sink.is_null()
                && !old.is_null()
                && (by_granule
                    || ((has_lookup || part_partials)
                        && (*previous).header.link_mode == SIFT_DERIVED_GRANULE_LINKS))
            {
                let reuse = if prior.valid
                    && record_range_contains(record_payload_range(&prior.rec), start)
                {
                    &prior.rec as *const SiftDerivedRecord
                } else {
                    sift_derived_granule_record(previous, (*desc).part_gen, start)
                };
                if !reuse.is_null() && ((*reuse).link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0 {
                    let range = record_payload_range(&*reuse);
                    let r_end = record_range_end(range);
                    let r_stop = end.min(r_end);
                    let repack_rec =
                        repack_sliced && repack_contains(&repack_set, range.payload_id);
                    if !repack_rec
                        && range.payload_id != 0
                        && start == range.logical_start
                        && r_stop == r_end
                        && (*spec).lookup.decl.is_null()
                        && ((*reuse).link.flags & SIFT_DERIVED_BATCH_DV) != 0
                        && range_clean_in_plan((*build).plan_dirty_bits, start, r_end)
                    {
                        emit_carried_slice(&*reuse, record, dir, start, r_end, false, build);
                        g = r_end;
                        MemoryContextSwitchTo(outer.cast());
                        MemoryContextReset(batch_cx.cast());
                        continue;
                    }
                    if range.payload_id != 0 && record_range_contains(range, start) {
                        ensure_prior_source(
                            crate::preagg::api::build_cube::EnsurePriorSourceArgs {
                                cache: &mut prior,
                                index,
                                r: reuse,
                                spec,
                                build: &mut *build,
                                local: input.local_dicts.cast_const().cast(),
                                dicts,
                                remap_local: false,
                                dir,
                                prior_dv,
                            },
                        );
                        if !prior.src.preagg.is_null() && prior.src.can_carry {
                            let can_slice = !repack_rec
                                && sift_format_write_ceiling >= i32::from(SIFT_F2_FMT_2_4)
                                && prior.src.batch_dv
                                && prior.src.part_ngranules <= u32::from(u16::MAX);
                            let certify = !prior.src.lookup.is_null() && !prior.src.lookup_current;
                            let mut clean_end = start;
                            let pw = if !pred_want.is_null() {
                                pred_want
                            } else {
                                want
                            };
                            let pp = if !pred_phys.is_null() {
                                pred_phys
                            } else {
                                phys_want
                            };
                            while clean_end < r_stop
                                && granule_clean_in_prior(
                                    &prior.src,
                                    &prior.rec,
                                    &input,
                                    spec,
                                    dir.add(clean_end as usize),
                                    clean_end,
                                    crate::preagg::api::build_cube::GranuleCleanInPriorArgs::new(
                                        pw,
                                        pp,
                                        gran_cx.cast(),
                                    ),
                                )
                            {
                                clean_end += 1;
                            }
                            if !repack_rec
                                && clean_end == r_stop
                                && start == range.logical_start
                                && r_stop == r_end
                            {
                                emit_carried_slice(
                                    &prior.rec, record, dir, start, r_stop, certify, build,
                                );
                                g = r_stop;
                                MemoryContextSwitchTo(outer.cast());
                                MemoryContextReset(batch_cx.cast());
                                continue;
                            }
                            if can_slice {
                                if clean_end > start {
                                    emit_carried_slice(
                                        &prior.rec, record, dir, start, clean_end, certify, build,
                                    );
                                    g = clean_end;
                                    MemoryContextSwitchTo(outer.cast());
                                    MemoryContextReset(batch_cx.cast());
                                    continue;
                                }
                                stop = start + 1;
                                while stop < r_stop
                                    && !granule_clean_in_prior(
                                        &prior.src,
                                        &prior.rec,
                                        &input,
                                        spec,
                                        dir.add(stop as usize),
                                        stop,
                                        crate::preagg::api::build_cube::GranuleCleanInPriorArgs::new(pw, pp, gran_cx.cast()),
                                    )
                                {
                                    stop += 1;
                                }
                                if stop == r_stop {
                                    stop = repack_rebuild_stop(
                                        previous,
                                        (*desc).part_gen,
                                        r_stop,
                                        end,
                                        repack_sliced,
                                        &repack_set,
                                    );
                                }
                            } else if !repack_rec || !repack_set.all {
                                stop = 0;
                            }
                        } else if !repack_rec || !repack_set.all {
                            stop = 0;
                        }
                        if stop == 0 {
                            stop = repack_rebuild_stop(
                                previous,
                                (*desc).part_gen,
                                r_stop,
                                end,
                                repack_sliced,
                                &repack_set,
                            );
                        }
                    }
                }
            }
            if has_local_dicts {
                let img_reuse = if !old.is_null() {
                    sift_derived_granule_record(previous, (*desc).part_gen, start)
                } else {
                    ptr::null()
                };
                let mut img_ok = false;
                if !img_reuse.is_null()
                    && (*img_reuse).granule <= start
                    && (*img_reuse).link.derived_gen != 0
                    && ((*img_reuse).link.flags
                        & (SIFT_DERIVED_GRANULE_PAYLOAD
                            | SIFT_DERIVED_BASE_DICT_REF
                            | SIFT_DERIVED_HAS_WHERE_EXC))
                        == 0
                {
                    let img_stop =
                        stop.min((*img_reuse).granule + record_granule_span(&*img_reuse));
                    if !repack_sliced || img_stop == stop {
                        let p =
                            sift_part_open_desc(index, &(*img_reuse).part, SIFT_DERIVED_PART_ID)
                                .cast::<CPart>();
                        let img_batch_dv = ((*img_reuse).link.flags & SIFT_DERIVED_BATCH_DV) != 0;
                        let base_g = if img_batch_dv {
                            record_payload_base_granule(&*img_reuse)
                        } else {
                            0
                        };
                        let img_dv = if img_batch_dv {
                            sift_preagg_packed_dv(
                                index,
                                img_reuse,
                                p.cast(),
                                (*p).hdr.ngranules,
                                (*p).hdr.nrows,
                                dir.add(base_g as usize),
                            )
                            .cast()
                        } else {
                            prior_dv
                        };
                        if sift_preagg_image_deletes_preserved(
                            SiftPreaggImageDeletesPreservedArgs {
                                index,
                                old_rec: img_reuse,
                                part: p.cast(),
                                old: img_dv.cast(),
                                base_g,
                                dv: input.dv.cast(),
                                base: base.cast(),
                                spec: spec.cast(),
                                cd_map: input.cd_map,
                                local_dicts: input.local_dicts,
                                pred_attrs: predicate.attrs,
                                start,
                                stop: img_stop,
                            },
                        ) {
                            img_ok = true;
                            let mut c = -1;
                            loop {
                                c = bms_next_member(input.local_dicts.cast(), c);
                                if c < 0 {
                                    break;
                                }
                                let d = sift_preagg_index_dictionary(index, p.cast(), c);
                                *dicts.add(c as usize) = d;
                                if d.is_null() {
                                    img_ok = false;
                                    break;
                                }
                            }
                            if img_ok {
                                stop = img_stop;
                            }
                        }
                    }
                }
                if !img_ok {
                    images = sift_preagg_images_begin(input.local_dicts, (*spec).plan.ncols, dicts)
                        .cast();
                }
            }
            let lookup = if has_lookup {
                sift_derived_list_begin_on_view(
                    (&(*spec).lookup as *const super::super::abi::CListLookupSource).cast(),
                    &(*spec).plan as *const super::super::super::plan::SiftPreaggPlan,
                    stop - start,
                    (*build).lookup_view.cast(),
                    by_granule || part_partials,
                    by_granule || part_partials,
                    budget.cap,
                )
            } else {
                ptr::null_mut()
            };
            let stream = if !by_granule && !has_lookup && !part_partials {
                sift_preagg_stream_begin(
                    &(*spec).plan,
                    &mut budget,
                    if images.is_null() { &runs } else { ptr::null() },
                )
            } else {
                ptr::null_mut()
            };
            let pa = if has_lookup || !stream.is_null() {
                ptr::null_mut()
            } else {
                sift_preagg_v2_begin(
                    &(*spec).plan,
                    if batch {
                        (stop - start).min(16)
                    } else {
                        stop - start
                    },
                    &mut budget,
                )
            };
            if batch && !pa.is_null() {
                sift_preagg_v2_stage_granules(pa);
            }
            let batch_cd = sift_preagg_cd_begin(input.cd_map, stop - start);
            if has_lookup && lookup.is_null() {
                g = end;
            }
            while g < stop {
                let slot = g - start;
                let cur_cd = if !input.cd_map.is_null() {
                    sift_preagg_cd_granule_digest(
                        sift_col_delta_gran_map(input.cd_map.cast(), g).cast(),
                        (*spec).att_bloom,
                        (*spec).input_leaves,
                        (*base).store.cast(),
                    )
                } else {
                    SiftPreaggCdDigestC::default()
                };
                sift_host_preagg_check_interrupts();
                if sift_maint_step_lock_waiter() {
                    complete = false;
                    break;
                }
                if batch && !pa.is_null() {
                    sift_preagg_v2_grow(pa, slot + 1);
                }
                if !old.is_null() && (by_granule || part_partials) {
                    let r = if (*previous).header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
                        old
                    } else if prior.valid
                        && prior.rec.granule <= g
                        && g < prior.rec.granule + record_granule_span(&prior.rec)
                    {
                        &prior.rec as *const SiftDerivedRecord
                    } else {
                        sift_derived_granule_record(previous, (*desc).part_gen, g)
                    };
                    ensure_prior_source(crate::preagg::api::build_cube::EnsurePriorSourceArgs {
                        cache: &mut prior,
                        index,
                        r,
                        spec,
                        build: &mut *build,
                        local: input.local_dicts.cast_const().cast(),
                        dicts,
                        remap_local: !images.is_null(),
                        dir,
                        prior_dv,
                    });
                }
                if !batch_cd.is_null() {
                    *batch_cd.add(slot as usize) = cur_cd;
                }
                let gd = dir.add(g as usize);
                let mut reused = false;
                if prior.valid && !prior.src.preagg.is_null() && (images.is_null() || !pa.is_null())
                {
                    let pslot = record_payload_slot(&prior.rec, g);
                    let pslot_dv = if prior.src.batch_dv { pslot } else { g };
                    let prior_clean = cd_equal(sift_preagg_cd_slot(prior.src.cd, pslot), cur_cd)
                        && (sift_dv_granule_equal(prior.src.dv, pslot_dv, input.dv, g)
                            || sift_preagg_dv_diff_excluded(SiftPreaggDvDiffExcludedArgs {
                                input: (&raw const input).cast(),
                                gd,
                                g,
                                prior_dv: prior.src.dv.cast(),
                                prior_slot: pslot_dv,
                                cur_dv: input.dv.cast(),
                                pred_want,
                                pred_phys,
                                gran_cx: gran_cx.cast(),
                            }));
                    MemoryContextSwitchTo(gran_cx.cast());
                    if prior_clean
                        && (prior.src.lookup.is_null()
                            || prior.src.lookup_current
                            || sift_derived_list_build_granule_current(
                                lookup,
                                prior.src.lookup,
                                pslot,
                            ))
                    {
                        let mut remap_ctx = CPreaggPriorImageRemap {
                            images,
                            prior_dicts: prior.src.prior_dicts,
                            local: input.local_dicts.cast_const().cast(),
                            ncols: (*spec).plan.ncols,
                            _pad0: 0,
                        };
                        batch_record.link.flags |=
                            prior.rec.link.flags & SIFT_DERIVED_HAS_WHERE_EXC;
                        #[cfg(feature = "testing")]
                        {
                            sift_preagg_refresh_stats.summary_granules_reused += 1;
                        }
                        complete &= if !lookup.is_null() {
                            sift_derived_list_copy_granule_remap(
                                lookup,
                                prior.src.lookup,
                                prior.src.section,
                                pslot,
                                slot,
                                gd.cast(),
                                ptr::null(),
                                !prior.src.lookup_current,
                            )
                        } else {
                            sift_preagg_v2_copy_granule(SiftPreaggV2CopyGranuleArgs {
                                b: pa,
                                rel: index,
                                src: prior.src.preagg,
                                sec: prior.src.section,
                                from: pslot,
                                to: slot,
                                gd,
                                map_key: if !images.is_null() {
                                    Some(sift_preagg_remap_prior_image_key)
                                } else {
                                    None
                                },
                                arg: if !images.is_null() {
                                    (&raw mut remap_ctx).cast()
                                } else {
                                    ptr::null_mut()
                                },
                            })
                        };
                        copied_rows += u64::from((*gd).nrows);
                        reused = true;
                    } else if prior_clean
                        && !lookup.is_null()
                        && !prior.src.lookup.is_null()
                        && (*prior.src.lookup).has_raw_cube
                        && sift_derived_list_remap_granule(
                            lookup,
                            prior.src.lookup,
                            pslot,
                            slot,
                            gd.cast(),
                        )
                    {
                        batch_record.link.flags |=
                            prior.rec.link.flags & SIFT_DERIVED_HAS_WHERE_EXC;
                        #[cfg(feature = "testing")]
                        {
                            sift_preagg_refresh_stats.summary_granules_reused += 1;
                        }
                        (*build).scanned_bytes += u64::from((*gd).data_len);
                        copied_rows += u64::from((*gd).nrows);
                        reused = true;
                    }
                }
                if !reused {
                    MemoryContextSwitchTo(gran_cx.cast());
                    complete &= sift_preagg_add_granule(SiftPreaggAddGranuleArgs {
                        pa,
                        stream,
                        lookup: lookup.cast(),
                        g,
                        slot,
                        gd,
                        input: (&raw const input).cast(),
                        spec: spec.cast(),
                        want,
                        phys_want,
                        pred_want,
                        pred_phys,
                        dicts,
                        images: images.cast(),
                    });
                    (*build).granules_read += 1;
                    (*build).base_rows_rescanned += u64::from((*gd).nrows);
                    #[cfg(feature = "testing")]
                    {
                        sift_preagg_refresh_stats.base_rows_rescanned += i64::from((*gd).nrows);
                    }
                    (*build).scanned_bytes += u64::from((*gd).data_len);
                    decoded_rows += u64::from((*gd).nrows);
                }
                rows += u64::from((*gd).nrows);
                g += 1;
                MemoryContextSwitchTo(batch_cx.cast());
                MemoryContextReset(gran_cx.cast());
                let used = if !lookup.is_null() {
                    sift_derived_list_used(&*lookup)
                } else {
                    budget.used_exempt + budget.used[0] + budget.used[1]
                };
                if (!complete && !stream.is_null())
                    || (batch
                        && (used >= target || (sink.is_null() && sift_derived_budget_hit(build))))
                {
                    break;
                }
            }
            if sift_maint_step_lock_waiter() {
                if !lookup.is_null() {
                    sift_derived_list_abort(lookup);
                }
                MemoryContextSwitchTo(outer.cast());
                MemoryContextReset(batch_cx.cast());
                break;
            }
            let images_ok = images.is_null()
                || sift_preagg_images_finish(images.cast(), input.local_dicts, dicts);
            let remap_images = if !images.is_null() {
                dicts as *const *const SiftDictEnc
            } else {
                ptr::null()
            };
            if !lookup.is_null() {
                let mut deps_refs = false;
                sec.tag = sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16;
                if images_ok {
                    sift_derived_list_set_deps_out(
                        lookup,
                        &mut partials,
                        &mut raw_sec,
                        &mut deps_refs,
                    );
                    sec.data =
                        (sift_derived_list_finish(lookup, g - start, remap_images, &mut sec.len))
                            .cast_const()
                            .cast();
                } else {
                    sift_derived_list_abort(lookup);
                }
                batch_record.link.flags |= sift_derived_list_link_flags(sec.data.cast())
                    | if deps_refs {
                        SIFT_DERIVED_LOOKUP_REFS
                    } else {
                        0
                    };
            } else if !stream.is_null() && complete && images_ok {
                sec.data = (sift_preagg_stream_finish(stream, remap_images, &mut sec.len))
                    .cast_const()
                    .cast();
            } else if !pa.is_null()
                && (complete || by_granule)
                && images_ok
                && (images.is_null()
                    || sift_preagg_v2_remap_images(&mut *pa, g - start, dicts, (*spec).plan.ncols))
            {
                let emit_part_partials = part_partials
                    && (!sink.is_null() || (start == 0 && g == (*desc).ngranules && g - start > 1));
                if emit_part_partials {
                    partials.data = (sift_preagg_v2_finish_ng(pa, g - start, &mut partials.len))
                        .cast_const()
                        .cast();
                    if sink.is_null() {
                        rollup_partials_into(RollupPartialsIntoArgs {
                            index,
                            spec,
                            dicts,
                            ng: g - start,
                            rows,
                            granule_rows: (*part).hdr.granule_rows,
                            level: (*desc).level,
                            partials: &mut partials,
                            sec: &mut sec,
                        });
                    }
                } else {
                    sec.data = (sift_preagg_v2_finish_ng(pa, g - start, &mut sec.len))
                        .cast_const()
                        .cast();
                }
            } else if part_partials && !complete {
                part_partials = false;
                g = start;
                MemoryContextSwitchTo(outer.cast());
                MemoryContextReset(batch_cx.cast());
                continue;
            }
            if !complete || (has_local_dicts && sec.data.is_null() && partials.data.is_null()) {
                batch_record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
            }
            batch_record.granule = start;
            let use_partials_for_sink = part_partials && !partials.data.is_null();
            let staged = if let Some(stage_fn) = sink.as_ref().and_then(|s| s.stage) {
                stage_fn(
                    (*sink).arg,
                    if use_partials_for_sink {
                        partials.data.cast()
                    } else {
                        sec.data.cast()
                    },
                    CPreaggRange {
                        first: start,
                        ngranules: if by_granule || part_partials {
                            g - start
                        } else {
                            1
                        },
                        granule_rows: (*part).hdr.granule_rows,
                        flags: batch_record.link.flags
                            | if use_partials_for_sink {
                                SIFT_DERIVED_PART_PARTIALS
                            } else {
                                0
                            },
                        format_flags: 0,
                        _pad0: 0,
                        rows,
                        len: if use_partials_for_sink {
                            partials.len
                        } else {
                            sec.len
                        },
                        buffer_offset: 0,
                    },
                )
            } else {
                false
            };
            if !staged {
                if part_partials && !partials.data.is_null() && sec.data.is_null() {
                    rollup_partials_into(RollupPartialsIntoArgs {
                        index,
                        spec,
                        dicts,
                        ng: g - start,
                        rows,
                        granule_rows: (*part).hdr.granule_rows,
                        level: (*desc).level,
                        partials: &mut partials,
                        sec: &mut sec,
                    });
                }
                let cube_elems = if !pa.is_null() {
                    sift_preagg_v2_cube_elems(pa)
                } else if !stream.is_null() {
                    sift_preagg_stream_cube_elems(stream)
                } else {
                    ptr::null()
                };
                let member_rows = if !pa.is_null() {
                    sift_preagg_v2_member_rows(pa)
                } else if !stream.is_null() {
                    sift_preagg_stream_member_rows(stream)
                } else {
                    rows
                };
                write_cube(crate::preagg::api::build_idx::WriteCubeArgs {
                    index,
                    spec,
                    input: &input,
                    dicts,
                    dir,
                    sec,
                    partials,
                    raw_sec,
                    cd_digests: batch_cd,
                    desc,
                    record: batch_record,
                    ng: g - start,
                    rows,
                    cube_elems,
                    member_rows,
                    build,
                });
            }
            if partials.tag == sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16
                && partials.fill.is_some()
            {
                sift_deps_writer_close(partials.fill_arg.cast());
            }
            sift_derived_progress_rows(build, decoded_rows);
            sift_derived_progress_copied(build, copied_rows);
            MemoryContextSwitchTo(outer.cast());
            MemoryContextReset(batch_cx.cast());
            if (!batch && !slice_partials)
                || (sink.is_null() && g < end && sift_derived_budget_yield(build, g))
            {
                break;
            }
        }
        if !input.cd_map.is_null() {
            sift_col_delta_part_map_free(input.cd_map.cast());
        }
        MemoryContextDelete(batch_cx.cast());
        MemoryContextDelete(prior_cx.cast());
        MemoryContextDelete(gran_cx.cast());
        sift_derived_predicate_end((&raw mut predicate).cast());
    }
}
