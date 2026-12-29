use super::*;
use sift_f2_preagg::merge_plan::CoalesceGroup;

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
        guard,
        out_rec,
    }: CoalesceCarriedRunsArgs<'_, '_, '_, '_>,
) -> bool {
    unsafe {
        let slice = &runs[group.start..group.end];
        let n = slice.len();
        if n < 2 || (*spec).ncond_streams > 0 || !(*spec).lookup.decl.is_null() {
            return false;
        }
        let ncols = (*spec).plan.ncols as usize;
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
            let sp = sift_part_open_desc(index, &r.rec.part, SIFT_DERIVED_PART_ID).cast::<CPart>();
            let tag = if (r.rec.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
                sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16
            } else {
                sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
            };
            let pp = sift_preagg_part_open_section(index, sp.cast(), tag);
            if pp.is_null()
                || u64::from(r.slot_off) + u64::from(r.span) > u64::from((*pp).hdr.ngranules)
            {
                return false;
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
                    return false;
                }
                let bd = sift_preagg_index_dictionary(base.rel, base_part.cast(), leaf);
                *base_dicts.add(ul) = bd;
                if bd.is_null() {
                    return false;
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
                        return false;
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
                    return false;
                }
                if !(*base_dicts.add(ul)).is_null() {
                    for i in 0..n {
                        *(*inputs.add(i)).codes.add(ul) = *part_codes.add(i);
                    }
                }
            }
        }
        let dicts = SiftPreaggMergeDictsC {
            base: base_dicts.cast(),
            derived: ptr::null(),
            ncols: (*spec).plan.ncols,
            nderived: 0,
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
            return false;
        }
        let first_out_gran = slice[0].out_gran;
        let mut rows = 0u64;
        for k in 0..group.total_span {
            rows += u64::from((*dir.add((first_out_gran + k) as usize)).nrows);
        }
        let mut sec = [CSecInput::default(); 2];
        sec[0] = CSecInput {
            tag: sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
            data: pa.cast(),
            len: pa_len,
            ..CSecInput::default()
        };
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = u16::from(desc.level);
        pin.ncols = ncols as u16;
        pin.nrows = rows;
        pin.ngranules = group.total_span;
        pin.granule_rows = (*base_part).hdr.granule_rows;
        pin.nsections = 1;
        pin.inline_extent_cap = -1;
        if !group.base_dict_ref {
            let dictsec = sift_dicts_section(dicts.base, (*spec).plan.ncols, 0, ptr::null());
            if dictsec.len > 0 {
                sec[1] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                    data: dictsec.data.cast(),
                    len: dictsec.len,
                    ..CSecInput::default()
                };
                pin.nsections = 2;
            }
        }
        pin.sections = sec.as_ptr();
        let pgen = sift_manifest_new_gen(index, 1);
        pin.part_gen = pgen;
        *(&raw mut pin._pad3).cast::<bool>() = true;
        let mut out = slice[0].rec;
        out.link.src_gen = desc.part_gen;
        out.link.src_dv_gen = 0;
        out.link.src_ndead = 0;
        out.link.derived_gen = pgen;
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
            };
        out.granule = first_out_gran;
        out.payload_slice = 0;
        out.part = sift_part_write(index, &pin);
        sift_uncommitted_guard_track_part(guard, &out.part, SIFT_DERIVED_PART_ID);
        *out_rec = out;
        true
    }
}
