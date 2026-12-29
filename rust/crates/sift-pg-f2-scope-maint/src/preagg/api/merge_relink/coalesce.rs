use super::super::build_idx::push_dicts_section;
use super::super::merge_parts::sift_preagg_merge_dictionary;
use super::*;
use crate::preagg::ops::SiftPartDictC;
use sift_f2_preagg::merge_plan::{CoalesceGroup, carried_run_coalesce_allowed};

pub(super) unsafe fn stamp_lookup_hdr_from_view(
    hdr: &mut CDerivedListHdr,
    lv: *const CDerivedListBuildView,
) {
    unsafe {
        let st = (&(*lv).stamps_raw)
            .as_ptr()
            .cast::<crate::preagg::derived::abi::SiftConnStamp>();
        let (s0, s1) = (*st, *st.add(1));
        hdr.entity_stamp_lineage = s0.lineage;
        hdr.entity_stamp_xmin = s0.xmin;
        hdr.lookup_stamp_lineage = s1.lineage;
        hdr.lookup_stamp_xmin = s1.xmin;
    }
}

pub(super) unsafe fn copy_lookup_deps_section(
    ngranules: u32,
    hdr: &CDerivedListHdr,
    budget: u64,
    sections: &mut [CSecInput],
    nsections: &mut c_int,
    deps_refs: &mut bool,
    copy_slots: impl FnOnce(
        *mut crate::shared::SiftLookupDepsWriter,
        *mut sift_pg_f2_storage::storage::l0::rdep::SiftRdepBuilder,
    ),
) -> *mut crate::shared::SiftLookupDepsWriter {
    unsafe {
        let mut deps_sec = CSecInput::default();
        let mut rdep_buf = [0u8; 64];
        let rdep_budget = ((8u64 << 20).min(budget / 4)) * 2;
        sift_rdep_builder_init(
            rdep_buf.as_mut_ptr().cast(),
            sift_f2c_current_mem_ctx(),
            rdep_budget,
        );
        let dw = sift_deps_writer_begin(ngranules, hdr, budget);
        copy_slots(dw, rdep_buf.as_mut_ptr().cast());
        sift_deps_writer_finish(
            dw,
            ngranules,
            rdep_buf.as_mut_ptr().cast(),
            &mut deps_sec,
            deps_refs,
        );
        sift_rdep_builder_free(rdep_buf.as_mut_ptr().cast());
        if !deps_sec.data.is_null() || deps_sec.fill.is_some() {
            sections[*nsections as usize] = deps_sec;
            *nsections += 1;
        }
        dw
    }
}

pub(super) unsafe fn write_relinked_part(
    index: *mut sift_abi::HostRel,
    guard: *mut sift_abi::HostBuildGuard,
    pin: &mut CPartIn,
    out: &mut SiftDerivedRecord,
    dw: *mut crate::shared::SiftLookupDepsWriter,
) {
    unsafe {
        let pgen = sift_manifest_new_gen(index, 1);
        pin.part_gen = pgen;
        out.link.derived_gen = pgen;
        *(&raw mut pin._pad3).cast::<bool>() = true;
        out.part = sift_part_write(index, pin);
        if !dw.is_null() {
            sift_lookup_deps_note_written(index, sift_deps_writer_has_rdep(dw));
        }
        sift_uncommitted_guard_track_part(guard, &out.part, SIFT_DERIVED_PART_ID);
    }
}

pub(super) struct CoalesceCarriedRunsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) base: &'a0 CDerivedBase,
    pub(super) spec: *const CPreaggIndexSpec,
    pub(super) desc: &'a1 SiftPartDesc,
    pub(super) base_part: *const CPart,
    pub(super) dir: *const CSiftGranuleDesc,
    pub(super) lin: *const CSiftCompactLineageView,
    pub(super) runs: &'a3 [CMergeGranRun],
    pub(super) group: CoalesceGroup,
    pub(super) build: *mut SiftDerivedBuildPrefix,
    pub(super) guard: *mut sift_abi::HostBuildGuard,
    pub(super) out_rec: &'a2 mut SiftDerivedRecord,
}

pub(super) unsafe fn coalesce_carried_runs(
    CoalesceCarriedRunsArgs {
        index,
        base,
        spec,
        desc,
        base_part,
        dir,
        lin,
        runs,
        group,
        build,
        guard,
        out_rec,
    }: CoalesceCarriedRunsArgs<'_, '_, '_, '_>,
) -> bool {
    unsafe {
        let slice = &runs[group.start..group.end];
        let n = slice.len();
        let has_lookup = !(*spec).lookup.decl.is_null();
        if n < 2
            || !carried_run_coalesce_allowed(
                (*spec).ncond_streams.max(0) as usize,
                has_lookup,
                !(*build).lookup_view.is_null(),
            )
        {
            return false;
        }
        let ncols = (*spec).plan.ncols as usize;
        let mut dlps: Vec<*mut SiftDerivedListPart> = if has_lookup {
            vec![ptr::null_mut(); n]
        } else {
            Vec::new()
        };
        let mut dw: *mut crate::shared::SiftLookupDepsWriter = ptr::null_mut();
        let mut ok = false;
        'work: {
            let base_dicts = host_alloc_bytes(ncols.max(1) * size_of::<*mut SiftDictEnc>(), true)
                .cast::<*mut SiftDictEnc>();
            let inputs = host_alloc_bytes(n * size_of::<PreaggMergeInput>(), false)
                .cast::<PreaggMergeInput>();
            let mps = host_alloc_bytes(n * size_of::<CPreaggMergePart>(), false)
                .cast::<CPreaggMergePart>();
            let src_parts = host_alloc_bytes(
                n * size_of::<*const sift_pg_col::host::types::CSiftPart>(),
                false,
            )
            .cast::<*const sift_pg_col::host::types::CSiftPart>();
            for (i, r) in slice.iter().enumerate() {
                let sp = sift_part_open_desc(index, &r.rec.part, SIFT_DERIVED_PART_ID)
                    .cast::<CPart>();
                let pp: *const CPreaggPart = if has_lookup {
                    let dlp = sift_derived_list_open(index, sp.cast());
                    dlps[i] = dlp;
                    if dlp.is_null()
                        || (*dlp).preagg.is_null()
                        || (i > 0 && !sift_merge_lookup_headers_match(dlps[0], dlp))
                    {
                        break 'work;
                    }
                    (*dlp).preagg.cast()
                } else {
                    let tag = if (r.rec.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
                        sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16
                    } else {
                        sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
                    };
                    sift_preagg_part_open_section(index, sp.cast(), tag)
                };
                if pp.is_null()
                    || u64::from(r.slot_off) + u64::from(r.span) > u64::from((*pp).hdr.ngranules)
                {
                    break 'work;
                }
                let codes = host_alloc_bytes(ncols.max(1) * size_of::<*const u32>(), true)
                    .cast::<*const u32>();
                *src_parts.add(i) = sp.cast();
                inputs.add(i).write(PreaggMergeInput {
                    part: sp,
                    codes,
                    derived_codes: [ptr::null(); 2],
                });
                mps.add(i).write(CPreaggMergePart {
                    rel: index,
                    part: pp,
                    cube: 0,
                    first_gran: r.slot_off,
                    ngrans: r.span,
                    _pad0: 0,
                    remap: Some(merge_remap_code),
                    remap_arg: inputs.add(i).cast(),
                });
            }
            let mut leaf = -1;
            loop {
                leaf = bms_next_member((*spec).dict_leaves.cast(), leaf);
                if leaf < 0 {
                    break;
                }
                let ul = leaf as usize;
                if group.base_dict_ref {
                    if bms_is_member(leaf, (*spec).image_leaves.cast()) {
                        break 'work;
                    }
                    let bd = sift_preagg_index_dictionary(base.rel, base_part.cast(), leaf);
                    *base_dicts.add(ul) = bd;
                    if bd.is_null() {
                        break 'work;
                    }
                    for (i, r) in slice.iter().enumerate() {
                        let (mut unmapped, mut ncodes) = (false, 0u32);
                        let cm = sift_compact_lineage_dict_map(
                            lin,
                            r.src_idx,
                            leaf as u16,
                            &mut unmapped,
                            &mut ncodes,
                        );
                        if unmapped {
                            break 'work;
                        }
                        *(*inputs.add(i)).codes.add(ul) = cm;
                    }
                } else {
                    let part_codes = host_alloc_bytes(n * size_of::<*const u32>(), true)
                        .cast::<*const u32>();
                    if !sift_preagg_union_part_dicts(
                        index,
                        leaf,
                        src_parts,
                        n as c_int,
                        bms_is_member(leaf, (*spec).image_leaves.cast()),
                        base_dicts.add(ul),
                        part_codes,
                    ) {
                        break 'work;
                    }
                    if !(*base_dicts.add(ul)).is_null() {
                        for i in 0..n {
                            *(*inputs.add(i)).codes.add(ul) = *part_codes.add(i);
                        }
                    }
                }
            }
            let mut derived_dicts: [*mut SiftDictEnc; 2] = [ptr::null_mut(); 2];
            let mut nderived = 0 as c_int;
            if has_lookup {
                let hdr_ref = &*(&raw const (*dlps[0]).hdr).cast::<CDerivedListHdr>();
                let n_out = usize::from(hdr_ref.n_out).min(2);
                nderived = n_out as c_int;
                if n_out > 0 {
                    let src_dicts = host_alloc_bytes(n * size_of::<*const SiftPartDictC>(), false)
                        .cast::<*const SiftPartDictC>();
                    for d in 0..n_out {
                        for (i, &dlp) in dlps.iter().enumerate() {
                            *src_dicts.add(i) = &raw const (*dlp).dict[d];
                        }
                        let mut merged: *mut SiftDictEnc = ptr::null_mut();
                        if !sift_preagg_merge_dictionary(src_dicts, n as c_int, &mut merged) {
                            break 'work;
                        }
                        derived_dicts[d] = merged;
                        if !merged.is_null() {
                            let mut at = 0usize;
                            for (i, &dlp) in dlps.iter().enumerate() {
                                (*inputs.add(i)).derived_codes[d] = (*merged).row_codes.add(at);
                                at += (*dlp).dict[d].n as usize;
                            }
                        }
                    }
                }
            }
            let dicts = SiftPreaggMergeDictsC {
                base: base_dicts.cast(),
                derived: if has_lookup {
                    derived_dicts.as_ptr().cast()
                } else {
                    ptr::null()
                },
                ncols: (*spec).plan.ncols,
                nderived,
            };
            let mut pa_len = 0u64;
            let pa = sift_preagg_merge_parts(
                mps,
                n as c_int,
                SIFT_PREAGG_GRANULE as i32,
                &dicts,
                &mut pa_len,
            );
            if pa.is_null() {
                break 'work;
            }
            let first_out_gran = slice[0].out_gran;
            let mut rows = 0u64;
            for k in 0..group.total_span {
                rows += u64::from((*dir.add((first_out_gran + k) as usize)).nrows);
            }
            let mut sec = [CSecInput::default(); 3];
            let mut pin = CPartIn::default();
            pin.part_id = SIFT_DERIVED_PART_ID;
            pin.level = u16::from(desc.level);
            pin.ncols = ncols as u16;
            pin.nrows = rows;
            pin.ngranules = group.total_span;
            pin.granule_rows = (*base_part).hdr.granule_rows;
            pin.nsections = 1;
            pin.inline_extent_cap = -1;
            let mut deps_refs = false;
            if has_lookup {
                sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16;
                let mut hdr = *(&raw const (*dlps[0]).hdr).cast::<CDerivedListHdr>();
                hdr.flags &= !(2u16 | 1u16);
                let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
                stamp_lookup_hdr_from_view(&mut hdr, lv);
                let hdr_raw = *(&raw const hdr).cast::<crate::shared::CSiftDerivedListHdr>();
                if !sift_derived_list_assemble(
                    hdr_raw,
                    (*dlps[0]).where_str,
                    derived_dicts.as_ptr().cast(),
                    pa,
                    pa_len,
                    (&raw mut sec[0]).cast(),
                ) {
                    break 'work;
                }
                let spec_sig = sift_lookup_spec_sig(
                    hdr.lk_attr_attnum,
                    hdr.lk_key_attnum[0],
                    hdr.lk_key_attnum[1],
                );
                dw = copy_lookup_deps_section(
                    group.total_span,
                    &hdr,
                    (*build).budget,
                    &mut sec,
                    &mut pin.nsections,
                    &mut deps_refs,
                    |dw, rdep| {
                        let mut dst_g = 0u32;
                        for (i, r) in slice.iter().enumerate() {
                            for k in 0..r.span {
                                sift_deps_writer_copy_slot(SiftDepsWriterCopySlotArgs {
                                    w: dw,
                                    dst_g,
                                    src: dlps[i],
                                    src_g: r.slot_off + k,
                                    cache: ptr::null_mut(),
                                    spec_sig,
                                    rdep,
                                    recompute_routes: false,
                                });
                                dst_g += 1;
                            }
                        }
                    },
                );
            } else {
                sec[0] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                    data: pa.cast(),
                    len: pa_len,
                    ..CSecInput::default()
                };
            }
            if !group.base_dict_ref {
                push_dicts_section(
                    sift_dicts_section(dicts.base, (*spec).plan.ncols, 0, ptr::null()),
                    &mut sec,
                    &mut pin.nsections,
                );
            }
            pin.sections = sec.as_ptr();
            let mut out = slice[0].rec;
            out.link.src_gen = desc.part_gen;
            out.link.src_dv_gen = 0;
            out.link.src_ndead = 0;
            out.link.flags &= !(SIFT_DERIVED_RETAINED
                | SIFT_DERIVED_LOOKUP_REFS
                | SIFT_DERIVED_LOOKUP_STAMPS
                | SIFT_DERIVED_BATCH_CD
                | SIFT_DERIVED_PAYLOAD_SLICE
                | SIFT_DERIVED_GRANULE_PAYLOAD
                | SIFT_DERIVED_PART_PARTIALS
                | SIFT_DERIVED_BASE_DICT_REF);
            out.link.flags |= SIFT_DERIVED_BATCH_DV
                | if group.base_dict_ref {
                    SIFT_DERIVED_BASE_DICT_REF
                } else {
                    0
                }
                | if deps_refs {
                    SIFT_DERIVED_LOOKUP_REFS
                } else {
                    0
                };
            out.granule = first_out_gran;
            out.payload_slice = 0;
            write_relinked_part(index, guard, &mut pin, &mut out, dw);
            *out_rec = out;
            ok = true;
        }
        if !dw.is_null() {
            sift_deps_writer_close(dw);
        }
        for dlp in dlps {
            if !dlp.is_null() {
                sift_derived_list_close(dlp);
            }
        }
        ok
    }
}
