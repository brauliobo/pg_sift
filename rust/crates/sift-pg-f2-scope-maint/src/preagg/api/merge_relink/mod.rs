use super::super::corr::{SiftPreaggCorrFilterC, sift_preagg_apply_corrections};
use super::super::derived_ledger_api::{
    record_is_slice, sift_derived_append, sift_derived_granule_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::merge::SiftPreaggMergeDictsC;
use super::CPreaggMergePart;
use super::abi::{
    CDerivedBase, CMergeLookupSources, CPart, CPreaggIndexSpec, CTransformPreaggCorrs,
    apply_lookup_cert, derived_build_guard_ptr, preagg_batch_target, record_payload_range,
    record_payload_slot, record_range_contains,
};
use super::build_idx::{sift_dicts_section, sift_preagg_build_range};
use super::build_read::sift_preagg_index_dictionary;
use super::cd_stamp::{sift_preagg_cd_folded_matches, sift_preagg_dv_source_aligned};
use super::engine_v2::sift_preagg_part_open_section;
use super::merge_exec::{PreaggMergeInput, merge_lookup_part_build_exec, merge_remap_code};
use super::merge_parts::{sift_preagg_merge_parts, sift_preagg_union_part_dicts};
use super::merge_runs::{
    CMergeGranRun, CMergeLookupPlan, RunBuildCbCtx, sift_merge_build_gran_runs,
    sift_merge_emit_carried_run, sift_merge_gran_clean, sift_merge_lineage_gmap,
    sift_merge_lookup_check_slot, sift_merge_lookup_headers_match, sift_merge_lookup_plan_begin,
    sift_merge_lookup_plan_end,
};
use crate::f2::consts::{
    SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS,
    SIFT_DERIVED_PAYLOAD_SLICE,
};
use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_open_desc};
use crate::f2::preagg::api::build_idx::sift_part_write;
use crate::f2::preagg::api::merge_exec::sift_compact_lineage_dict_map;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_LOOKUP_REFS,
    SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_RETAINED, SIFT_MLU_CLEAN,
    SIFT_MLU_DIRTY, SIFT_MLU_UNUSABLE, SIFT_PREAGG_GRANULE,
};
use crate::f2::preagg::lookup::deps::sift_lookup_spec_sig;
use crate::f2::preagg::lookup::orch::{
    sift_derived_list_view_cache, sift_lookup_deps_note_written,
};
use crate::f2::preagg::pdl::preagg::sift_host_with_stage_guard;
use crate::host::sift_part_read_section;
use crate::host::{
    SiftDepsWriterCopySlotArgs, sift_deps_writer_begin, sift_deps_writer_close,
    sift_deps_writer_copy_slot, sift_deps_writer_finish, sift_deps_writer_has_rdep,
    sift_derived_list_assemble, sift_part_section, sift_rdep_builder_free, sift_rdep_builder_init,
};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::preagg::derived::budget::sift_derived_progress_copied;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::read_api::{
    sift_derived_list_close, sift_derived_list_matches_view, sift_derived_list_open,
};
use crate::shared::{
    CDerivedListBuildView, CDerivedListHdr, CPartIn, CPreaggPart, CSecInput,
    CSiftCompactLineageGran, CSiftCompactLineageView, SiftPartDesc,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_pg_base::zero::FromZeros;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_fail_relink_rewrite: c_int;
}
use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::api::build_idx::sift_uncommitted_guard_track_part;
use crate::f2::preagg::common::{
    MemoryContextReset, bms_is_member, sift_f2c_phase_visit, sift_manifest_new_gen,
};
use sift_f2_preagg::merge_runs_exec::{DerivedRecMeta, MergeRunHost};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
pub(super) struct RunBuildHost {
    pub cb: RunBuildCbCtx,
    pub recs: Vec<*const c_void>,
}
impl MergeRunHost for RunBuildHost {
    fn find_record(
        &mut self,
        src_gen: u64,
        sg: u32,
    ) -> Result<Option<(usize, DerivedRecMeta)>, SiftError> {
        let r =
            unsafe { pg_try_call(|| sift_derived_granule_record(self.cb.previous, src_gen, sg))? };
        if r.is_null() {
            return Ok(None);
        }
        let slot = self.recs.len();
        self.recs.push(r.cast());
        let (range, meta) = unsafe {
            let range = record_payload_range(&*r);
            (
                range,
                DerivedRecMeta {
                    flags: (*r).link.flags,
                    src_dv_gen: (*r).link.src_dv_gen,
                    src_ndead: (*r).link.src_ndead,
                    part_ngranules: (*r).part.ngranules,
                    is_slice: record_is_slice(&*r),
                    payload_id: range.payload_id,
                    logical_start: range.logical_start,
                    physical_start: range.physical_start,
                    range_len: range.len,
                },
            )
        };
        let _ = range;
        Ok(Some((slot, meta)))
    }
    fn check_dv_aligned(&mut self, si: u32) -> Result<bool, SiftError> {
        unsafe {
            pg_try_call(|| {
                sift_preagg_dv_source_aligned(
                    self.cb.index,
                    self.cb.previous,
                    (*self.cb.lin).sources.add(si as usize).cast(),
                )
            })
        }
    }
    fn check_lookup_slot(&mut self, rec_slot: usize, phys_off: u32) -> Result<i32, SiftError> {
        let rec = self.recs[rec_slot];
        unsafe { pg_try_call(|| sift_merge_lookup_check_slot(self.cb.lplan, rec.cast(), phys_off)) }
    }
    fn check_cd_folded(
        &mut self,
        rec_slot: usize,
        si: u32,
        src_base: u32,
        sg: u32,
        span: u32,
        dv_aligned: bool,
    ) -> Result<bool, SiftError> {
        let rec = self.recs[rec_slot];
        unsafe {
            pg_try_call(|| {
                let spec = self.cb.spec.cast::<CPreaggIndexSpec>();
                sift_preagg_cd_folded_matches(
                    self.cb.index,
                    rec.cast(),
                    (*self.cb.lin).sources.add(si as usize).cast(),
                    src_base,
                    sg,
                    span,
                    self.cb.folded_gs,
                    (*spec).att_bloom,
                    self.cb.relevant_fold,
                    dv_aligned,
                )
            })
        }
    }
    fn check_dict_remap(&mut self, si: u32) -> Result<Option<bool>, SiftError> {
        unsafe {
            pg_try_call(|| {
                let spec = self.cb.spec.cast::<CPreaggIndexSpec>();
                let mut needs_remap = false;
                for leaf in sift_pg_base::pg::ast::bms_iter((*spec).dict_leaves.cast()) {
                    let (mut unmapped, mut ncodes) = (false, 0u32);
                    let cm = sift_compact_lineage_dict_map(
                        self.cb.lin,
                        si,
                        leaf as u16,
                        &mut unmapped,
                        &mut ncodes,
                    );
                    if unmapped {
                        return None;
                    }
                    if !cm.is_null() {
                        needs_remap = true;
                    }
                }
                Some(needs_remap)
            })
        }
    }
}
/* ---- 2. Lookup merge & granule relink/rewrite orchestration ---- */
unsafe fn open_list_merge_payload(
    index: *mut HostRel,
    si: u32,
    r: *const SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
    srcs: *mut CMergeLookupSources,
    all_base_ref: &mut bool,
    any_base_ref: &mut bool,
) -> bool {
    unsafe {
        let r_ref = &*r;
        let srcs = &mut *srcs;
        let range = record_payload_range(&*r);
        let p = srcs.n as usize;
        if (r_ref.link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_GRANULE_PAYLOAD)) != 0 {
            return false;
        }
        *all_base_ref &= (r_ref.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
        *any_base_ref |= (r_ref.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
        *srcs.recs.add(p) = r;
        *srcs.lineage.add(p) = si;
        let sp = sift_part_open_desc(index, &r_ref.part, SIFT_DERIVED_PART_ID).cast::<CPart>();
        *srcs.parts.add(p) = sp;
        let dlp = sift_derived_list_open(index, sp.cast());
        *srcs.dlps.add(p) = dlp;
        srcs.n += 1;
        if dlp.is_null() || (*dlp).preagg.is_null() {
            return false;
        }
        let pa = (*dlp).preagg.cast::<CPreaggPart>();
        range.physical_start + range.len <= (*pa).hdr.ngranules
            && sift_derived_list_matches_view(dlp, (*build).lookup_view.cast())
            && (p == 0 || sift_merge_lookup_headers_match(*srcs.dlps, dlp))
    }
}
unsafe fn open_list_merge_sources(
    index: *mut HostRel,
    lin: *const CSiftCompactLineageView,
    lgmap: *const CSiftCompactLineageGran,
    ng: u32,
    folded_gs: *const c_void,
    att_bloom: u64,
    relevant_fold: bool,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    srcs: &mut CMergeLookupSources,
    gstate: *mut c_int,
    all_base_ref: &mut bool,
    any_base_ref: &mut bool,
) -> bool {
    unsafe {
        let lin = &*lin;
        let ns = lin.hdr.nsources as usize;
        let src_gran_base = host_alloc_array::<u32>(ns, false);
        let mut any_clean = false;
        sift_f2c_phase_visit(62);
        let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
        if lv.is_null() || (*lv).snapshot.is_null() {
            return false;
        }
        let mut at = 0u32;
        let src_gran_base_s = sift_pg_base::guard::opt_slice_mut(src_gran_base, ns);
        let sources_s = sift_pg_base::guard::opt_slice(lin.sources, ns);
        for i in 0..ns {
            src_gran_base_s[i] = at;
            at += sources_s[i].ngranules;
        }
        let ngu = ng as usize;
        let srcs_ref = &mut *srcs;
        srcs_ref.recs = host_alloc_array::<*const SiftDerivedRecord>(ngu, false);
        srcs_ref.lineage = host_alloc_array::<u32>(ngu, false);
        srcs_ref.parts = host_alloc_array::<*mut CPart>(ngu, false);
        srcs_ref.dlps = host_alloc_array::<*mut SiftDerivedListPart>(ngu, true);
        srcs_ref.gmap = host_alloc_array::<CSiftCompactLineageGran>(ngu, false);
        let gstate_s = sift_pg_base::guard::opt_slice_mut(gstate, (ng) as usize);
        for g in 0..ng {
            let gm = &*lgmap.add(g as usize);
            let (si, sg) = (gm.src_idx, gm.src_granule);
            let src = &*lin.sources.add(si as usize);
            let last = (*srcs).n - 1;
            if (gm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
                gstate_s[g as usize] = SIFT_MLU_DIRTY;
                continue;
            }
            if last < 0
                || *(*srcs).lineage.add(last as usize) != si
                || !record_range_contains(
                    record_payload_range(&**(*srcs).recs.add(last as usize)),
                    sg,
                )
            {
                let r = sift_derived_granule_record(previous, src.src_gen, sg);
                if r.is_null()
                    || !record_range_contains(record_payload_range(&*r), sg)
                    || !open_list_merge_payload(
                        index,
                        si,
                        r,
                        build,
                        srcs,
                        all_base_ref,
                        any_base_ref,
                    )
                {
                    return false;
                }
            }
            let srcs_ref = &*srcs;
            let cur_p = (srcs_ref.n - 1) as usize;
            let r = *srcs_ref.recs.add(cur_p);
            let dv_miss = (*r).link.src_dv_gen != src.dv_gen || (*r).link.src_ndead != src.ndead;
            if !sift_merge_gran_clean(
                index,
                r,
                core::ptr::from_ref(src).cast(),
                lgmap,
                g,
                *src_gran_base.add(si as usize),
                sg,
                folded_gs,
                att_bloom,
                relevant_fold,
                dv_miss,
            ) {
                gstate_s[g as usize] = SIFT_MLU_DIRTY;
                continue;
            }
            *srcs_ref.gmap.add(g as usize) = CSiftCompactLineageGran {
                src_idx: cur_p as u32,
                src_granule: sg,
                flags: gm.flags,
                reserved: 0,
            };
            gstate_s[g as usize] = SIFT_MLU_CLEAN;
            any_clean = true;
        }
        any_clean
    }
}
unsafe fn merge_lookup_parts(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    src: *const SiftDerivedSourcePart,
    base_part: *const CPart,
    lin: *const CSiftCompactLineageView,
    folded_gs: *const c_void,
    relevant_fold: bool,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    unsafe {
        sift_f2c_phase_visit(63);
        let ng = (*src).part.ngranules;
        let gmap = sift_merge_lineage_gmap(lin, previous, ng);
        if gmap.is_null() {
            return false;
        }
        let mut srcs = CMergeLookupSources::default();
        let gstate = host_alloc_array::<c_int>(ng as usize, false);
        let mut lplan = <CMergeLookupPlan as FromZeros>::new_zeroed();
        let (mut all_base_ref, mut any_base_ref, mut ok) = (true, false, false);
        sift_merge_lookup_plan_begin(&mut lplan, index, spec.cast(), previous, build);
        if open_list_merge_sources(
            index,
            lin,
            gmap,
            ng,
            folded_gs,
            (*spec).att_bloom,
            relevant_fold,
            previous,
            build,
            &mut srcs,
            gstate,
            &mut all_base_ref,
            &mut any_base_ref,
        ) && !(any_base_ref && !all_base_ref)
        {
            let mut usable = true;
            let gstate_s = sift_pg_base::guard::opt_slice_mut(gstate, ng as usize);
            let gmap_s = sift_pg_base::guard::opt_slice(srcs.gmap, ng as usize);
            for g in 0..(ng as usize) {
                if gstate_s[g] == SIFT_MLU_DIRTY {
                    continue;
                }
                let gm = &gmap_s[g];
                let r = *srcs.recs.add(gm.src_idx as usize);
                let st = sift_merge_lookup_check_slot(
                    &mut lplan,
                    r,
                    record_payload_slot(&*r, gm.src_granule),
                );
                gstate_s[g] = st;
                if st == SIFT_MLU_UNUSABLE {
                    usable = false;
                    break;
                }
            }
            if usable {
                ok = merge_lookup_part_build_exec(
                    heap,
                    index,
                    base,
                    spec,
                    src,
                    base_part,
                    lin,
                    &srcs,
                    gstate,
                    all_base_ref,
                    build,
                );
            }
        }
        sift_merge_lookup_plan_end(&mut lplan);
        for &dlp in sift_pg_base::guard::opt_slice(srcs.dlps, srcs.n.max(0) as usize) {
            if !dlp.is_null() {
                sift_derived_list_close(dlp);
            }
        }
        ok
    }
}
mod coalesce;
mod run;
pub(super) use run::*;
