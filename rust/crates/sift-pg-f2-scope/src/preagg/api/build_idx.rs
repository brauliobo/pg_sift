use sift_abi::handles::SiftDerivedBase;
#[inline]
unsafe fn sift_host_preagg_serialize_dv(dv: *const c_void, len_out: *mut u32) -> *mut c_char {
    unsafe { crate::f2::preagg::pdl::preagg::sift_host_preagg_serialize_dv(dv.cast(), len_out) }
}
#[inline]
unsafe fn sift_host_preagg_serialize_packed_dv(
    slice: *const c_void,
    dir_off: *const CSiftGranuleDesc,
    ndead_out: *mut u64,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_host_preagg_serialize_packed_dv(
            slice.cast(),
            dir_off.cast(),
            ndead_out,
            len_out,
        )
    }
}
use crate::host::sift_granule_state_ensure_compat;
#[inline]
pub(crate) unsafe fn sift_part_write(
    rel: *mut sift_abi::HostRel,
    part_in: *const CPartIn,
) -> SiftPartDesc {
    unsafe { crate::f2::preagg::common::pod_cast(crate::host::sift_part_write(rel, part_in)) }
}
#[inline]
pub(crate) unsafe fn sift_dicts_section(
    dicts: *const *const SiftDictEnc,
    ncols: c_int,
    alg: c_int,
    remap: *const c_void,
) -> SiftPartBuf {
    unsafe {
        crate::f2::preagg::common::pod_cast(crate::host::sift_dicts_section(
            dicts.cast(),
            ncols,
            alg,
            remap.cast(),
        ))
    }
}
use super::super::contrib_cd::SiftPreaggCdDigestC;
use super::super::derived_ledger_api::{
    CDerivedOutput, record_granule_span, record_is_slice, record_range_slice, sift_derived_append,
    sift_derived_append_carried, sift_derived_granule_record, sift_derived_lower,
    sift_derived_next_record, sift_derived_record,
};
use super::super::derived_plan_api::derived_records_unsettled_carry_ok;
use super::super::distinct::SiftDictEnc;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::abi::{
    CDerivedBase, CPreaggIndexSpec, CPreaggPartInput, CPreaggRangeSink, derived_build_guard_armed,
    derived_build_guard_ptr,
};
use super::build_cd::{sift_preagg_try_fold_cd_delta, sift_preagg_try_fold_dv_delta};
use super::build_cube::{SiftPreaggBuildCubeExecArgs, sift_preagg_build_cube_exec};
use super::cd_stamp::{SiftPreaggCdSerializeArgs, sift_preagg_cd_serialize};
use crate::c::sift_host_free;
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_PREAGG_GLOBAL};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS,
    SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV, SIFT_LDEP_HDR_HAS_RDEP,
    SIFT_PREAGG_GRANULE, sift_manifest_new_gen,
};
use crate::f2::preagg::lookup::orch::sift_lookup_deps_note_written;
use crate::host::sift_deps_writer_has_rdep;
use crate::preagg::api::am::{
    SiftPreaggF24AppendSectionsArgs, sift_preagg_dv_slice, sift_preagg_f24_append_sections,
    sift_preagg_index_source_current,
};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::preagg::derived::budget::sift_derived_progress_carried;
use crate::shared::{CDerivedListBuildView, CPartIn, CSecInput, SiftPartBuf, SiftPartDesc};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_preagg::merge_plan::{
    ComputeWriteCubePlanArgs, compute_carried_slice_flags, compute_write_cube_plan,
};
#[inline]
pub unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut sift_abi::HostBuildGuard,
    part: *const SiftPartDesc,
    pid: u32,
) {
    unsafe { crate::f2::preagg::common::sift_uncommitted_guard_track_part(guard, part.cast(), pid) }
}
pub unsafe fn sift_preagg_write_payload(
    index: *mut sift_abi::HostRel,
    part_in: &mut CPartIn,
    record: &mut SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        (*part_in).bulk_tail = true;
        let pgen = sift_manifest_new_gen(index, 1);
        (*part_in).part_gen = pgen;
        record.link.derived_gen = pgen;
        (*(&raw mut (*part_in)._pad3).cast::<bool>()) = true;
        record.part = sift_part_write(index, part_in);
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.payload_bytes_written += record.part.nbytes as i64;
        }
        let out = (*build).ledger.output.cast::<CDerivedOutput>();
        let armed = derived_build_guard_armed(build);
        if out.is_null() || ((*out).pending.is_null() && armed) {
            let guard = derived_build_guard_ptr(build);
            sift_uncommitted_guard_track_part(guard, &record.part, SIFT_DERIVED_PART_ID);
        }
    }
}
pub unsafe fn sift_preagg_serialize_dv(dv: *const c_void, len: &mut u32) -> *mut c_char {
    unsafe { sift_host_preagg_serialize_dv(dv, len) }
}
pub(super) unsafe fn range_clean_in_plan(dirty_bits: *const u64, start: u32, end: u32) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_RANGE_CLEAN_IN_PLAN);
    let words = (!dirty_bits.is_null())
        .then(|| unsafe { crate::guard::opt_slice(dirty_bits, (end as usize).div_ceil(64)) });
    sift_f2_preagg::merge_plan::range_clean_in_plan(words, start, end)
}
pub(super) unsafe fn emit_carried_slice(
    reuse: &SiftDerivedRecord,
    record: SiftDerivedRecord,
    dir: *const CSiftGranuleDesc,
    run_start: u32,
    run_end: u32,
    certify: bool,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let (rr, span) = (reuse, run_end - run_start);
        let rlen = record_granule_span(rr);
        let full = run_start == rr.granule && span == rlen;
        let mut kept = *rr;
        kept.link.flags =
            compute_carried_slice_flags(record.link.flags, kept.link.flags, kept.link.src_dv_gen);
        if certify {
            let lv = &*(*build).lookup_view.cast::<CDerivedListBuildView>();
            ptr::copy_nonoverlapping(
                lv.stamps_raw.as_ptr(),
                kept.lookup_stamp.as_mut_ptr().cast::<u8>(),
                32,
            );
            kept.link.flags |= 1u32 << 9;
        }
        if !full {
            let mut rows = 0u64;
            for k in run_start..run_end {
                rows += u64::from((*dir.add(k as usize)).nrows);
            }
            kept.part.nrows = rows;
            let _ = record_range_slice(&mut kept, run_start, span, false);
        }
        sift_derived_append_carried(build.cast(), &kept);
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.summary_granules_reused += i64::from(span);
        }
        sift_derived_progress_carried(build, kept.part.nrows);
        (*build).reused_batches += 1;
    }
}
pub(crate) struct WriteCubeArgs {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) input: *const CPreaggPartInput,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) dir: *const CSiftGranuleDesc,
    pub(crate) sec: CSecInput,
    pub(crate) partials: CSecInput,
    pub(crate) raw_sec: CSecInput,
    pub(crate) cd_digests: *const SiftPreaggCdDigestC,
    pub(crate) desc: *const SiftPartDesc,
    pub(crate) record: SiftDerivedRecord,
    pub(crate) ng: u32,
    pub(crate) rows: u64,
    pub(crate) cube_elems: *const u64,
    pub(crate) member_rows: u64,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
}
pub(super) unsafe fn write_cube(
    WriteCubeArgs {
        index,
        spec,
        input,
        dicts,
        dir,
        sec,
        partials,
        raw_sec,
        cd_digests,
        desc,
        mut record,
        ng,
        rows,
        cube_elems,
        member_rows,
        build,
    }: WriteCubeArgs,
) {
    unsafe {
        let granularity = (*spec).granularity;
        let has_lookup = !(*spec).lookup.decl.is_null();
        let has_dicts = !(*spec).dict_leaves.is_null();
        let ncols = (*spec).plan.ncols;
        let has_local = !(*input).local_dicts.is_null();
        let has_remap = !(*input).remap.is_null();
        let input_dv = (*input).dv.cast::<u8>();
        let granule_rows = (*(*input).part).hdr.granule_rows;
        let compress_alg = (*(*(*input).base).store).spec.compress_alg;
        let has_partials = !partials.data.is_null() || partials.fill.is_some();
        let cp = compute_write_cube_plan(ComputeWriteCubePlanArgs {
            granularity: granularity as u8,
            link_mode: (*build).ledger.header.link_mode,
            sec_tag: sec.tag,
            has_sec_data: !sec.data.is_null(),
            partials_tag: partials.tag,
            has_partials_data: has_partials,
            has_dict_leaves: has_dicts,
            has_local_dicts: has_local,
            has_remap,
            has_dv: !input_dv.is_null(),
            has_lookup,
            record_granule: record.granule,
            record_flags: record.link.flags,
            ng,
            desc_ngranules: (*desc).ngranules,
        });
        let mut sections = [CSecInput::default(); 9];
        sections[0] = sec;
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = u16::from((*desc).level);
        pin.ncols = ncols as u16;
        pin.nrows = rows;
        pin.ngranules = cp.out_ngranules;
        pin.sections = sections.as_ptr();
        pin.nsections = 1;
        pin.granule_rows = granule_rows;
        pin.inline_extent_cap = -1;
        record.part.ngranules = pin.ngranules;
        if !sec.data.is_null() {
            let mut slice_ndead = 0u64;
            record.link.flags |= cp.extra_flags;
            if has_partials {
                sections[pin.nsections as usize] = partials;
                pin.nsections += 1;
            }
            if !raw_sec.data.is_null() {
                sections[pin.nsections as usize] = raw_sec;
                pin.nsections += 1;
            }
            if !cd_digests.is_null() || !input_dv.is_null() {
                let (mut cd_len, mut has_cd) = (0u64, false);
                let cd_data = sift_preagg_cd_serialize(SiftPreaggCdSerializeArgs {
                    digests: cd_digests,
                    dv: input_dv.cast(),
                    dv_gen: (*desc).dv_gen,
                    dv_settled: ((*desc).flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0,
                    start: record.granule,
                    ng,
                    has_delta: &mut has_cd,
                    len: &mut cd_len,
                });
                if !cd_data.is_null() {
                    sift_granule_state_ensure_compat(index);
                    sections[pin.nsections as usize] = CSecInput {
                        tag: sift_f2_wire::tags::SiftSectionTag::SecGranuleState as u16,
                        data: cd_data.cast(),
                        len: cd_len,
                        ..CSecInput::default()
                    };
                    pin.nsections += 1;
                    if has_cd {
                        record.link.flags |= SIFT_DERIVED_BATCH_CD;
                    }
                }
            }
            if cp.need_dict_sec {
                let dict = sift_dicts_section(dicts, ncols, compress_alg, ptr::null());
                if dict.len > 0 {
                    sections[pin.nsections as usize] = CSecInput {
                        tag: sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                        data: dict.data.cast(),
                        len: dict.len,
                        ..CSecInput::default()
                    };
                    pin.nsections += 1;
                }
            }
            if cp.need_dv_sec {
                let mut dv_sec = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
                    ..CSecInput::default()
                };
                if cp.batch_dv {
                    let mut slice_buf = [0u8; 64];
                    let mut grans = ptr::null_mut();
                    if sift_preagg_dv_slice(
                        input_dv.cast(),
                        record.granule,
                        ng,
                        slice_buf.as_mut_ptr().cast(),
                        &mut grans,
                    ) {
                        dv_sec.data = (sift_host_preagg_serialize_packed_dv(
                            slice_buf.as_ptr().cast(),
                            dir.add(record.granule as usize),
                            &mut slice_ndead,
                            &mut dv_sec.len,
                        ))
                        .cast();
                        sift_host_free(grans);
                    }
                } else {
                    let mut len32 = 0u32;
                    dv_sec.data = sift_preagg_serialize_dv(input_dv.cast(), &mut len32).cast();
                    dv_sec.len = u64::from(len32);
                }
                if !dv_sec.data.is_null() {
                    sections[pin.nsections as usize] = dv_sec;
                    pin.nsections += 1;
                }
            }
            let has_deps = partials.tag == sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16
                && has_partials;
            let has_rdep = has_deps
                && if !partials.data.is_null() {
                    (partials.data.byte_add(6).cast::<u16>().read() & SIFT_LDEP_HDR_HAS_RDEP) != 0
                } else {
                    sift_deps_writer_has_rdep(partials.fill_arg.cast())
                };
            sift_preagg_f24_append_sections(SiftPreaggF24AppendSectionsArgs {
                index,
                spec: spec.cast(),
                input: input.cast(),
                dicts,
                dir,
                pag_sec: &sec,
                link_flags: record.link.flags,
                first_gran: record.granule,
                ng,
                cube_elems,
                member_rows,
                sections: sections.as_mut_ptr(),
                nsections: &mut pin.nsections,
                max_sections: 9,
            });
            sift_preagg_write_payload(index, &mut pin, &mut record, build);
            if (record.link.flags & SIFT_DERIVED_BATCH_DV) != 0
                && (record.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
            {
                record.part.ndead = slice_ndead;
            }
            if has_deps {
                sift_lookup_deps_note_written(index, has_rdep);
            }
        }
        sift_derived_append(build.cast(), &record);
    }
}
pub unsafe extern "C" fn sift_preagg_index_part(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const SiftDerivedBase,
    opaque: *const c_void,
    source: *const SiftDerivedSourcePart,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let part = &(*source).part;
        let spec = opaque.cast::<CPreaggIndexSpec>();
        let cbase = base.cast::<CDerivedBase>();
        let granularity = (*spec).granularity;
        let has_lookup = !(*spec).lookup.decl.is_null();
        let old = if !(*build).previous.is_null() {
            sift_derived_record((*build).previous, part.part_gen)
        } else {
            ptr::null()
        };
        let has_dv = part.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && (part.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0;
        let by_granule = granularity == SIFT_PREAGG_GRANULE as i32;
        let gran_links =
            by_granule || (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let first = if gran_links && (*build).resume_granule < part.ngranules {
            (*build).resume_granule
        } else {
            0
        };
        let mut record = init_source_record(part, has_dv, unsettled);
        (*build).resume_granule = 0;
        if (*source).patched && (*cbase).rel == heap && granularity == SIFT_PREAGG_GLOBAL {
            record.link.flags |= SIFT_DERIVED_SRC_PATCHED;
            sift_derived_append(build.cast(), &record);
            return;
        }
        if first == 0
            && unsettled
            && !(*source).patched
            && !old.is_null()
            && derived_records_unsettled_carry_ok((*build).previous, part.part_gen, gran_links)
            && sift_preagg_index_source_current(
                index,
                base,
                old,
                (*(*build).previous).verdict.cast(),
            )
        {
            let mut pos = sift_derived_lower((*build).previous, part.part_gen);
            let mut item = SiftDerivedRecord::default();
            while sift_derived_next_record((*build).previous, part.part_gen, &mut pos, &mut item) {
                item.link.src_dv_gen = record.link.src_dv_gen;
                item.link.src_ndead = 0;
                item.link.flags =
                    SIFT_DERIVED_UNSETTLED_DV | (item.link.flags & !SIFT_DERIVED_GLOBAL_MEMBER);
                sift_derived_append_carried(build.cast(), &item);
                if !gran_links {
                    break;
                }
            }
            sift_derived_progress_carried(build, part.nrows);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.summary_granules_reused += i64::from(part.ngranules);
            }
            return;
        }
        let old_has_bcd = !old.is_null() && ((*old).link.flags & SIFT_DERIVED_BATCH_CD) != 0;
        let old_sliced = !old.is_null()
            && (record_is_slice(&*old)
                || (gran_links && record_granule_span(&*old) != part.ngranules));
        let old_has_pp = !old.is_null() && ((*old).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0;
        if first == 0 && !by_granule && !has_lookup && !old_has_bcd && !old_sliced {
            let folded = if (*source).patched {
                (part.ngranules == 1 || old_has_pp)
                    && sift_preagg_try_fold_cd_delta(
                        heap,
                        index,
                        base.cast(),
                        opaque.cast(),
                        part,
                        (*source).part_id,
                        build,
                    )
            } else {
                !old_has_pp
                    && sift_preagg_try_fold_dv_delta(
                        heap,
                        index,
                        base.cast(),
                        opaque.cast(),
                        part,
                        (*source).part_id,
                        build,
                    )
            };
            if folded {
                return;
            }
        }
        let _ = (sift_derived_granule_record, SIFT_DERIVED_HAS_WHERE_EXC);
        sift_preagg_build_cube_exec(SiftPreaggBuildCubeExecArgs {
            heap,
            index,
            base: cbase,
            desc: part,
            part_id: (*source).part_id,
            spec,
            record,
            first,
            end: part.ngranules,
            build,
            sink: ptr::null(),
        });
    }
}
fn init_source_record(part: &SiftPartDesc, has_dv: bool, unsettled: bool) -> SiftDerivedRecord {
    let mut record = SiftDerivedRecord::default();
    record.link.src_gen = part.part_gen;
    record.link.src_ndead = if unsettled || !has_dv {
        0
    } else {
        part.ndead as u32
    };
    record.link.src_dv_gen = if has_dv { part.dv_gen } else { 0 };
    record.link.flags = if unsettled {
        SIFT_DERIVED_UNSETTLED_DV
    } else {
        0
    };
    record
}
pub(crate) struct SiftPreaggBuildRangeArgs {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) source: *const SiftDerivedSourcePart,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) first: u32,
    pub(crate) end: u32,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
    pub(crate) sink: *const CPreaggRangeSink,
}
pub(crate) unsafe fn sift_preagg_build_range(
    SiftPreaggBuildRangeArgs {
        heap,
        index,
        base,
        source,
        spec,
        first,
        end,
        build,
        sink,
    }: SiftPreaggBuildRangeArgs,
) {
    unsafe {
        let part = &(*source).part;
        let has_dv = part.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && (part.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0;
        let record = init_source_record(part, has_dv, unsettled);
        sift_preagg_build_cube_exec(SiftPreaggBuildCubeExecArgs {
            heap,
            index,
            base,
            desc: part,
            part_id: (*source).part_id,
            spec,
            record,
            first,
            end,
            build,
            sink,
        });
    }
}
