use super::coalesce::{CoalesceCarriedRunsArgs, coalesce_carried_runs};
use super::*;
use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use sift_f2_preagg::merge_plan::{
    COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES, CarriedRunCandidate, carried_run_est_bytes,
    plan_carried_run_coalesce,
};
use sift_pg_base::zero::FromZeros;
struct RewriteGranuleRunArgs<'a0, 'a1, 'a2> {
    index: *mut sift_abi::HostRel,
    base: &'a0 CDerivedBase,
    spec: *const CPreaggIndexSpec,
    desc: &'a1 SiftPartDesc,
    base_part: *const CPart,
    dir: *const CSiftGranuleDesc,
    lin: *const CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
    corrs: *const CTransformPreaggCorrs,
    run: *const CMergeGranRun,
    build: *mut SiftDerivedBuildPrefix,
    guard: *mut sift_abi::HostBuildGuard,
    out_rec: &'a2 mut SiftDerivedRecord,
}
unsafe fn rewrite_granule_run(
    RewriteGranuleRunArgs {
        index,
        base,
        spec,
        desc,
        base_part,
        dir,
        lin,
        previous,
        corrs,
        run,
        build,
        guard,
        out_rec,
    }: RewriteGranuleRunArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        sift_f2c_phase_visit(64);
        if (*spec).ncond_streams > 0 {
            return false;
        }
        let ncols = (*spec).plan.ncols as usize;
        let base_ref = ((*run).rec.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
        let sp = sift_part_open_desc(index, &(*run).rec.part, SIFT_DERIVED_PART_ID).cast::<CPart>();
        let dlp = if !(*spec).lookup.decl.is_null() {
            sift_derived_list_open(index, sp.cast())
        } else {
            ptr::null_mut()
        };
        let pp: *const CPreaggPart = if !dlp.is_null() {
            (*dlp).preagg.cast()
        } else {
            let tag = if ((*run).rec.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
                sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16
            } else {
                sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
            };
            sift_preagg_part_open_section(index, sp.cast(), tag)
        };
        let mut dw: *mut crate::shared::SiftLookupDepsWriter = ptr::null_mut();
        let mut ok = false;
        'work: {
            if pp.is_null()
                || u64::from((*run).slot_off) + u64::from((*run).span)
                    > u64::from((*pp).hdr.ngranules)
            {
                break 'work;
            }
            #[cfg(feature = "testing")]
            if sift_test_fail_relink_rewrite > 0
                && (*run).out_gran + 1 >= (sift_test_fail_relink_rewrite as u32)
            {
                break 'work;
            }
            let base_dicts = host_alloc_bytes(ncols.max(1) * size_of::<*mut SiftDictEnc>(), true)
                .cast::<*mut SiftDictEnc>();
            let mut derived_dicts: [*mut SiftDictEnc; 2] = [ptr::null_mut(); 2];
            let codes =
                host_alloc_bytes(ncols.max(1) * size_of::<*const u32>(), true).cast::<*const u32>();
            let input = PreaggMergeInput {
                part: sp,
                codes,
                derived_codes: [ptr::null(); 2],
            };
            let mp = CPreaggMergePart {
                rel: index,
                part: pp,
                cube: 0,
                first_gran: (*run).slot_off,
                ngrans: (*run).span,
                _pad0: 0,
                remap: Some(merge_remap_code),
                remap_arg: (&raw const input).cast(),
            };
            let mut dicts = SiftPreaggMergeDictsC {
                base: base_dicts.cast(),
                derived: derived_dicts.as_ptr().cast(),
                ncols: (*spec).plan.ncols,
                nderived: 0,
            };
            let mut rows = 0u64;
            for k in 0..(*run).span {
                rows += u64::from((*dir.add(((*run).out_gran + k) as usize)).nrows);
            }
            let mut leaf = -1;
            loop {
                leaf = bms_next_member((*spec).dict_leaves.cast(), leaf);
                if leaf < 0 {
                    break;
                }
                let ul = leaf as usize;
                if base_ref {
                    let mut unmapped = false;
                    let mut ncodes = 0u32;
                    let bd = sift_preagg_index_dictionary(base.rel, base_part.cast(), leaf);
                    *base_dicts.add(ul) = bd;
                    if bd.is_null() {
                        break 'work;
                    }
                    let cm = sift_compact_lineage_dict_map(
                        lin,
                        (*run).src_idx,
                        leaf as u16,
                        &mut unmapped,
                        &mut ncodes,
                    );
                    *input.codes.add(ul) = cm;
                    if unmapped {
                        break 'work;
                    }
                } else {
                    let bd = sift_preagg_index_dictionary(index, sp.cast(), leaf);
                    *base_dicts.add(ul) = bd;
                    if bd.is_null() && !bms_is_member(leaf, (*spec).image_leaves.cast()) {
                        break 'work;
                    }
                }
            }
            if !dlp.is_null() {
                let hdr_ref = &*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
                dicts.nderived = c_int::from(hdr_ref.n_out);
                for d in 0..(hdr_ref.n_out as usize) {
                    let vd = &(*dlp).dict[d];
                    let de = host_alloc_bytes(size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
                    (*de).n = vd.n;
                    if vd.n > 0 {
                        let vn = vd.n as usize;
                        let dp = host_alloc_bytes(vn * size_of::<*const c_char>(), false)
                            .cast::<*const c_char>();
                        let dl = host_alloc_bytes(vn * size_of::<u32>(), false).cast::<u32>();
                        for c in 0..vn {
                            let o0 = *vd.off.add(c);
                            let o1 = *vd.off.add(c + 1);
                            *dp.add(c) = vd.bytes.add(o0 as usize);
                            *dl.add(c) = o1 - o0;
                        }
                        (*de).p = dp;
                        (*de).len = dl;
                    }
                    derived_dicts[d] = de;
                }
                dicts.derived = derived_dicts.as_ptr().cast();
            }
            let mut pa_len = 0u64;
            let mut pa =
                sift_preagg_merge_parts(&mp, 1, SIFT_PREAGG_GRANULE as i32, &dicts, &mut pa_len);
            if pa.is_null() {
                break 'work;
            }
            if (*run).needs_corr {
                let flt = SiftPreaggCorrFilterC {
                    src_gen: (*run).src_gen,
                    gran_lo: (*run).src_gran,
                    gran_hi: (*run).src_gran + (*run).span,
                    out_base: 0,
                    apply_dv: (*run).apply_dv,
                    apply_cd: (*run).apply_cd,
                    reject_dv: (*run).apply_dv
                        && ((*run).rec.link.flags & SIFT_DERIVED_BATCH_CD) != 0,
                    _pad0: 0,
                };
                let mut corr_pa = ptr::null_mut();
                let mut corr_len = 0u64;
                if !dlp.is_null()
                    || !sift_preagg_apply_corrections(SiftPreaggApplyCorrectionsArgs {
                        _index: index.cast(),
                        spec: spec.cast(),
                        pa_data: pa,
                        pa_len,
                        dicts: dicts.base,
                        ncols: (*spec).plan.ncols,
                        ngranules: (*run).span,
                        by_granule: true,
                        corrs: corrs.cast(),
                        filters: &flt,
                        nfilters: 1,
                        out_data: &mut corr_pa,
                        out_len: &mut corr_len,
                    })
                {
                    break 'work;
                }
                pa = corr_pa;
                pa_len = corr_len;
            }
            let mut sec = [CSecInput::default(); 3];
            sec[0].tag = if !dlp.is_null() {
                sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16
            } else {
                sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
            };
            let mut pin = CPartIn::default();
            pin.part_id = SIFT_DERIVED_PART_ID;
            pin.level = u16::from(desc.level);
            pin.ncols = ncols as u16;
            pin.nrows = rows;
            pin.ngranules = (*run).span;
            pin.granule_rows = (*base_part).hdr.granule_rows;
            pin.sections = sec.as_ptr();
            pin.nsections = 1;
            pin.inline_extent_cap = -1;
            let mut deps_refs = false;
            if !dlp.is_null() {
                let mut hdr = *(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
                let mut deps_sec = CSecInput::default();
                let cache = if (*run).route_changed {
                    sift_derived_list_view_cache(
                        (&(*spec).lookup as *const super::super::abi::CListLookupSource).cast(),
                        (*spec).plan.ncols,
                        (*build).lookup_view.cast(),
                    )
                } else {
                    ptr::null_mut()
                };
                let spec_sig = sift_lookup_spec_sig(
                    hdr.lk_attr_attnum,
                    hdr.lk_key_attnum[0],
                    hdr.lk_key_attnum[1],
                );
                if (*run).route_changed && cache.is_null() {
                    break 'work;
                }
                hdr.flags &= !(2u16 | 1u16);
                let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
                if !lv.is_null() {
                    let st = (&(*lv).stamps_raw)
                        .as_ptr()
                        .cast::<crate::preagg::derived::abi::SiftConnStamp>();
                    let s0 = *st;
                    let s1 = *st.add(1);
                    hdr.entity_stamp_lineage = s0.lineage;
                    hdr.entity_stamp_xmin = s0.xmin;
                    hdr.lookup_stamp_lineage = s1.lineage;
                    hdr.lookup_stamp_xmin = s1.xmin;
                } else {
                    let mut s0 = crate::preagg::derived::abi::SiftConnStamp {
                        lineage: hdr.entity_stamp_lineage,
                        xmin: hdr.entity_stamp_xmin,
                        reserved: 0,
                    };
                    let mut s1 = crate::preagg::derived::abi::SiftConnStamp {
                        lineage: hdr.lookup_stamp_lineage,
                        xmin: hdr.lookup_stamp_xmin,
                        reserved: 0,
                    };
                    apply_lookup_cert(previous, &(*run).rec, &mut s0, &mut s1);
                    hdr.entity_stamp_lineage = s0.lineage;
                    hdr.entity_stamp_xmin = s0.xmin;
                    hdr.lookup_stamp_lineage = s1.lineage;
                    hdr.lookup_stamp_xmin = s1.xmin;
                }
                let hdr_raw = *(&raw const hdr).cast::<crate::shared::CSiftDerivedListHdr>();
                if !sift_derived_list_assemble(
                    hdr_raw,
                    (*dlp).where_str,
                    derived_dicts.as_ptr().cast(),
                    pa,
                    pa_len,
                    (&raw mut sec[0]).cast(),
                ) {
                    break 'work;
                }
                let mut rdep_buf = [0u8; 64];
                let rdep_budget = ((8u64 << 20).min((*build).budget / 4)) * 2;
                sift_rdep_builder_init(
                    rdep_buf.as_mut_ptr().cast(),
                    sift_f2c_current_mem_ctx(),
                    rdep_budget,
                );
                dw = sift_deps_writer_begin((*run).span, &hdr, (*build).budget);
                for k in 0..(*run).span {
                    sift_deps_writer_copy_slot(SiftDepsWriterCopySlotArgs {
                        w: dw,
                        dst_g: k,
                        src: dlp,
                        src_g: (*run).slot_off + k,
                        cache,
                        spec_sig,
                        rdep: rdep_buf.as_mut_ptr().cast(),
                        recompute_routes: (*run).route_changed,
                    });
                    if !cache.is_null() {
                        let scratch = *cache.byte_add(72).cast::<*mut c_void>();
                        MemoryContextReset(scratch.cast());
                    }
                }
                sift_deps_writer_finish(
                    dw,
                    (*run).span,
                    rdep_buf.as_mut_ptr().cast(),
                    &mut deps_sec,
                    &mut deps_refs,
                );
                sift_rdep_builder_free(rdep_buf.as_mut_ptr().cast());
                if !deps_sec.data.is_null() || deps_sec.fill.is_some() {
                    sec[pin.nsections as usize] = deps_sec;
                    pin.nsections += 1;
                }
            } else {
                sec[0] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                    data: pa.cast(),
                    len: pa_len,
                    ..CSecInput::default()
                };
            }
            if !base_ref
                && !sift_part_section(
                    sp.cast(),
                    sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                )
                .is_null()
            {
                let mut dlen = 0u64;
                let ddata = sift_part_read_section(
                    index,
                    sp.cast(),
                    sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                    &mut dlen,
                );
                if !ddata.is_null() && dlen > 0 {
                    sec[pin.nsections as usize] = CSecInput {
                        tag: sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                        data: ddata.cast(),
                        len: dlen,
                        ..CSecInput::default()
                    };
                    pin.nsections += 1;
                }
            }
            pin.sections = sec.as_ptr();
            let mut out = (*run).rec;
            out.link.src_gen = desc.part_gen;
            out.link.src_dv_gen = 0;
            out.link.src_ndead = 0;
            out.link.flags &= !(SIFT_DERIVED_RETAINED
                | SIFT_DERIVED_LOOKUP_REFS
                | SIFT_DERIVED_LOOKUP_STAMPS
                | SIFT_DERIVED_BATCH_CD
                | SIFT_DERIVED_PAYLOAD_SLICE
                | SIFT_DERIVED_GRANULE_PAYLOAD
                | SIFT_DERIVED_PART_PARTIALS);
            out.link.flags |= SIFT_DERIVED_BATCH_DV
                | if deps_refs {
                    SIFT_DERIVED_LOOKUP_REFS
                } else {
                    0
                };
            out.granule = (*run).out_gran;
            out.payload_slice = 0;
            let pgen = sift_manifest_new_gen(index, 1);
            pin.part_gen = pgen;
            out.link.derived_gen = pgen;
            (*(&raw mut pin._pad3).cast::<bool>()) = true;
            out.part = sift_part_write(index, &pin);
            if !dw.is_null() {
                sift_lookup_deps_note_written(index, sift_deps_writer_has_rdep(dw));
            }
            sift_uncommitted_guard_track_part(guard, &out.part, SIFT_DERIVED_PART_ID);
            *out_rec = out;
            ok = true;
        }
        if !dw.is_null() {
            sift_deps_writer_close(dw);
        }
        if !dlp.is_null() {
            sift_derived_list_close(dlp);
        }
        ok
    }
}
struct FallbackCorrRunArgs {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    src_part: *const SiftDerivedSourcePart,
    base_part: *const CPart,
    dir: *const CSiftGranuleDesc,
    lin: *const CSiftCompactLineageView,
    gmap: *const CSiftCompactLineageGran,
    folded_gs: *const c_void,
    relevant_fold: bool,
    previous: *const SiftDerivedLedger,
    run: *const CMergeGranRun,
    build: *mut SiftDerivedBuildPrefix,
}
unsafe fn fallback_corr_run(
    FallbackCorrRunArgs {
        heap,
        index,
        base,
        spec,
        src_part,
        base_part,
        dir,
        lin,
        gmap,
        folded_gs,
        relevant_fold,
        previous,
        run,
        build,
    }: FallbackCorrRunArgs,
) {
    unsafe {
        let gm0 = &*gmap.add((*run).out_gran as usize);
        let (si, sg) = (gm0.src_idx, gm0.src_granule);
        let src = (*lin).sources.add(si as usize);
        if (*run).span <= 1 || (!relevant_fold && !(*run).apply_dv) {
            sift_preagg_build_range(SiftPreaggBuildRangeArgs {
                heap,
                index,
                base: base.cast(),
                source: src_part,
                spec: spec.cast(),
                first: (*run).out_gran,
                end: (*run).out_gran + (*run).span,
                build,
                sink: ptr::null(),
            });
            return;
        }
        let mut src_base = 0u32;
        for s in 0..(si as usize) {
            src_base += (*(*lin).sources.add(s)).ngranules;
        }
        let mut k = 0u32;
        while k < (*run).span {
            let clean = sift_merge_gran_clean(SiftMergeGranCleanArgs {
                index,
                r: &(*run).rec,
                src: src.cast(),
                gmap,
                out_gran: (*run).out_gran + k,
                src_base,
                src_gran: sg + k,
                folded_gs,
                att_bloom: (*spec).att_bloom,
                relevant_fold,
                dv_miss: (*run).apply_dv,
            });
            let mut len = 1u32;
            while k + len < (*run).span
                && sift_merge_gran_clean(SiftMergeGranCleanArgs {
                    index,
                    r: &(*run).rec,
                    src: src.cast(),
                    gmap,
                    out_gran: (*run).out_gran + k + len,
                    src_base,
                    src_gran: sg + k + len,
                    folded_gs,
                    att_bloom: (*spec).att_bloom,
                    relevant_fold,
                    dv_miss: (*run).apply_dv,
                }) == clean
            {
                len += 1;
            }
            let mut sub = *run;
            sub.out_gran = (*run).out_gran + k;
            sub.slot_off = (*run).slot_off + k;
            sub.span = len;
            sub.needs_corr = false;
            sub.apply_dv = false;
            sub.apply_cd = false;
            let mut sub_rec = SiftDerivedRecord::default();
            if clean
                && rewrite_granule_run(RewriteGranuleRunArgs {
                    index,
                    base: &*(base),
                    spec,
                    desc: &(*src_part).part,
                    base_part,
                    dir,
                    lin,
                    previous,
                    corrs: ptr::null(),
                    run: &sub,
                    build,
                    guard: derived_build_guard_ptr(build),
                    out_rec: &mut sub_rec,
                })
            {
                sift_derived_append(build.cast(), &sub_rec);
                sift_derived_progress_copied(build, sub_rec.part.nrows);
            } else {
                sift_preagg_build_range(SiftPreaggBuildRangeArgs {
                    heap,
                    index,
                    base: base.cast(),
                    source: src_part,
                    spec: spec.cast(),
                    first: sub.out_gran,
                    end: sub.out_gran + len,
                    build,
                    sink: ptr::null(),
                });
            }
            k += len;
        }
    }
}
struct RewriteStageCtx {
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    desc: *const SiftPartDesc,
    base_part: *const CPart,
    dir: *const CSiftGranuleDesc,
    lin: *const CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
    corrs: *const CTransformPreaggCorrs,
    build: *mut SiftDerivedBuildPrefix,
    runs: *mut CMergeGranRun,
    nruns: c_int,
}
unsafe extern "C" fn rewrite_stage_cb(
    stage_guard: *mut sift_abi::HostBuildGuard,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let ctx = &mut *arg.cast::<RewriteStageCtx>();
        let outer = sift_f2c_current_mem_ctx();
        let scratch = sift_mem_allocset_create(outer.cast(), c"sift preagg relink rewrite".as_ptr());
        let mut ok = true;
        for i in 0..(ctx.nruns as usize) {
            let r = ctx.runs.add(i);
            if !(*r).dirty && (*r).needs_rewrite {
                sift_host_preagg_check_interrupts();
                MemoryContextSwitchTo(scratch.cast());
                let mut out_rec = (*r).out_rec;
                let rw_ok = rewrite_granule_run(RewriteGranuleRunArgs {
                    index: ctx.index,
                    base: &*(ctx.base),
                    spec: ctx.spec,
                    desc: &*(ctx.desc),
                    base_part: ctx.base_part,
                    dir: ctx.dir,
                    lin: ctx.lin,
                    previous: ctx.previous,
                    corrs: ctx.corrs,
                    run: r,
                    build: ctx.build,
                    guard: stage_guard,
                    out_rec: &mut out_rec,
                });
                MemoryContextSwitchTo(outer.cast());
                MemoryContextReset(scratch.cast());
                if !rw_ok {
                    if !(*r).needs_corr {
                        ok = false;
                        break;
                    }
                    (*r).dirty = true;
                } else {
                    (*r).out_rec = out_rec;
                }
            }
        }
        MemoryContextDelete(scratch.cast());
        ok
    }
}
struct RelinkGranulesArgs {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    src_part: *const SiftDerivedSourcePart,
    base_part: *const CPart,
    lin: *const CSiftCompactLineageView,
    folded_gs: *const c_void,
    relevant_fold: bool,
    corrs: *const CTransformPreaggCorrs,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
}
unsafe fn relink_granules(
    RelinkGranulesArgs {
        heap,
        index,
        base,
        spec,
        src_part,
        base_part,
        lin,
        folded_gs,
        relevant_fold,
        corrs,
        previous,
        build,
    }: RelinkGranulesArgs,
) -> bool {
    unsafe {
        sift_f2c_phase_visit(65);
        let desc = &(*src_part).part;
        let (ng, ns) = (desc.ngranules, (*lin).hdr.nsources);
        let gmap = sift_merge_lineage_gmap(lin, previous, ng);
        if gmap.is_null() {
            return false;
        }
        let mut lplan = <CMergeLookupPlan as FromZeros>::new_zeroed();
        if !(*spec).lookup.decl.is_null() {
            sift_merge_lookup_plan_begin(&mut lplan, index, spec.cast(), previous, build);
        }
        let runs = host_alloc_bytes((ng as usize) * size_of::<CMergeGranRun>(), false)
            .cast::<CMergeGranRun>();
        let mut any_rewrite = false;
        let nruns = sift_merge_build_gran_runs(SiftMergeBuildGranRunsArgs {
            index,
            spec: spec.cast(),
            lin,
            gmap,
            ng,
            ns,
            folded_gs: folded_gs.cast(),
            relevant_fold,
            corrs: corrs.cast(),
            previous,
            lplan: &mut lplan,
            runs,
            any_rewrite_out: &mut any_rewrite,
        });
        sift_merge_lookup_plan_end(&mut lplan);
        if nruns < 0 {
            return false;
        }
        let mut dir: *const CSiftGranuleDesc = ptr::null();
        if any_rewrite {
            dir = sift_part_granule_dir((*base).rel, base_part.cast());
            let mut sctx = RewriteStageCtx {
                index,
                base,
                spec,
                desc,
                base_part,
                dir,
                lin,
                previous,
                corrs,
                build,
                runs,
                nruns,
            };
            if !sift_host_with_stage_guard(
                index,
                derived_build_guard_ptr(build),
                rewrite_stage_cb,
                (&raw mut sctx).cast(),
            ) {
                return false;
            }
        }
        let run_slice = sift_pg_base::guard::opt_slice(runs, nruns as usize);
        let coalesce_groups = if (*spec).ncond_streams == 0
            && (*spec).lookup.decl.is_null()
            && run_slice.len() >= COALESCE_MIN_GROUP_RUNS
        {
            let candidates: Vec<CarriedRunCandidate> = run_slice
                .iter()
                .map(|r| CarriedRunCandidate {
                    eligible: !r.dirty
                        && !r.needs_rewrite
                        && r.rec.link.derived_gen != 0
                        && (r.rec.link.flags
                            & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_HAS_WHERE_EXC))
                            == 0,
                    base_dict_ref: (r.rec.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0,
                    span: r.span,
                    est_bytes: carried_run_est_bytes(
                        r.rec.part.nbytes,
                        r.rec.part.ngranules,
                        r.span,
                    ),
                })
                .collect();
            plan_carried_run_coalesce(
                &candidates,
                preagg_batch_target((*build).budget),
                COALESCE_MIN_GROUP_RUNS,
                COALESCE_RUN_MAX_BYTES,
            )
        } else {
            Vec::new()
        };
        let outer = sift_f2c_current_mem_ctx();
        let coalesce_cx = if !coalesce_groups.is_empty() {
            if dir.is_null() {
                dir = sift_part_granule_dir((*base).rel, base_part.cast());
            }
            sift_mem_allocset_create(outer.cast(), c"sift preagg relink coalesce".as_ptr())
        } else {
            ptr::null_mut()
        };
        let mut next_group = 0usize;
        let mut idx = 0usize;
        while idx < run_slice.len() {
            if let Some(&grp) = coalesce_groups.get(next_group)
                && idx == grp.start
            {
                next_group += 1;
                sift_host_preagg_check_interrupts();
                let mut out_rec = SiftDerivedRecord::default();
                MemoryContextSwitchTo(coalesce_cx.cast());
                let coalesced = coalesce_carried_runs(CoalesceCarriedRunsArgs {
                    index,
                    base: &*base,
                    spec,
                    desc,
                    base_part,
                    dir,
                    lin,
                    runs: run_slice,
                    group: grp,
                    guard: derived_build_guard_ptr(build),
                    out_rec: &mut out_rec,
                });
                MemoryContextSwitchTo(outer.cast());
                MemoryContextReset(coalesce_cx.cast());
                if coalesced {
                    sift_derived_append(build.cast(), &out_rec);
                    sift_derived_progress_copied(build, out_rec.part.nrows);
                    idx = grp.end;
                    continue;
                }
            }
            let r = &run_slice[idx];
            if r.dirty {
                let (saved_cap, saved_no_yield) = ((*build).scan_cap, (*build).no_yield);
                (*build).scan_cap = 0;
                (*build).no_yield = true;
                if r.needs_corr {
                    fallback_corr_run(FallbackCorrRunArgs {
                        heap,
                        index,
                        base,
                        spec,
                        src_part,
                        base_part,
                        dir,
                        lin,
                        gmap,
                        folded_gs,
                        relevant_fold,
                        previous,
                        run: r,
                        build,
                    });
                } else {
                    sift_preagg_build_range(SiftPreaggBuildRangeArgs {
                        heap,
                        index,
                        base: base.cast(),
                        source: src_part,
                        spec: spec.cast(),
                        first: r.out_gran,
                        end: r.out_gran + r.span,
                        build,
                        sink: ptr::null(),
                    });
                }
                (*build).scan_cap = saved_cap;
                (*build).no_yield = saved_no_yield;
            } else if r.needs_rewrite {
                sift_derived_append(build.cast(), &r.out_rec);
                sift_derived_progress_copied(build, r.out_rec.part.nrows);
            } else {
                sift_merge_emit_carried_run(
                    (*base).rel.cast(),
                    base_part.cast(),
                    desc,
                    &mut dir,
                    r,
                    build,
                );
            }
            idx += 1;
        }
        if !coalesce_cx.is_null() {
            MemoryContextDelete(coalesce_cx.cast());
        }
        true
    }
}
pub(crate) struct RelinkOrLookupMergeArgs<'a0, 'a1> {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) src: *const SiftDerivedSourcePart,
    pub(crate) part: *const CPart,
    pub(crate) lin: &'a0 CSiftCompactLineageView,
    pub(crate) folded_gs: *const c_void,
    pub(crate) relevant_fold: bool,
    pub(crate) corrs_buf: &'a1 CTransformPreaggCorrs,
    pub(crate) have_corrs: bool,
    pub(crate) previous: *const SiftDerivedLedger,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
}
pub(crate) unsafe fn relink_or_lookup_merge(
    RelinkOrLookupMergeArgs {
        heap,
        index,
        base,
        spec,
        src,
        part,
        lin,
        folded_gs,
        relevant_fold,
        corrs_buf,
        have_corrs,
        previous,
        build,
    }: RelinkOrLookupMergeArgs<'_, '_>,
) -> bool {
    unsafe {
        let by_granule = (*spec).granularity == SIFT_PREAGG_GRANULE as i32;
        let mut ok = false;
        if by_granule || (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
            ok = relink_granules(RelinkGranulesArgs {
                heap,
                index,
                base,
                spec,
                src_part: src,
                base_part: part,
                lin,
                folded_gs,
                relevant_fold,
                corrs: if have_corrs { corrs_buf } else { ptr::null() },
                previous,
                build,
            });
        }
        if !ok && !by_granule && !(*spec).lookup.decl.is_null() {
            ok = merge_lookup_parts(crate::preagg::api::merge_relink::MergeLookupPartsArgs {
                heap,
                index,
                base,
                spec,
                src,
                base_part: part,
                lin,
                folded_gs,
                relevant_fold,
                previous,
                build,
            });
            if ok {
                sift_derived_progress_copied(build, (*src).part.nrows);
            }
        }
        ok
    }
}
