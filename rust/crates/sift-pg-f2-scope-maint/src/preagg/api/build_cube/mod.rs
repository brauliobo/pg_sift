use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::pdl::derived_run::sift_derived_predicate_begin;
use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
#[inline]
unsafe fn sift_derived_list_stamps_current(
    verdict: *mut c_void,
    dlp: *const SiftDerivedListPart,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_derived_list_stamps_current(verdict.cast(), dlp, snap)
    }
}
use super::super::contrib_cd::SiftPreaggCdDigestC;
use super::super::derived_ledger_api::{
    record_granule_span, sift_derived_granule_record, sift_derived_record,
};
use super::super::distinct::SiftDictEnc;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::abi::{
    CDerivedBase, CDv, CPart, CPreaggIndexSpec, CPreaggPartInput, CPreaggRange, CPreaggRangeSink,
    DerivedRepackSet, apply_lookup_cert, part_repack_payloads, preagg_batch_target,
    record_payload_base_granule, record_payload_range, record_payload_slot, record_range_contains,
    record_range_end, record_range_slot, record_same_payload, repack_contains,
};
use super::build_idx::{emit_carried_slice, range_clean_in_plan, write_cube};
use super::build_read::{
    SiftPreaggAddGranuleArgs, SiftPreaggDvDiffExcludedArgs, sift_preagg_add_granule,
    sift_preagg_dv_diff_excluded, sift_preagg_index_dictionary, sift_preagg_part_dicts,
    sift_preagg_physical_columns,
};
use super::cd_stamp::{
    SiftPreaggImageDeletesPreservedArgs, SiftPreaggRollupPartialsArgs, cd_equal,
    sift_preagg_cd_begin, sift_preagg_cd_granule_digest, sift_preagg_cd_load_part,
    sift_preagg_cd_part_dv, sift_preagg_cd_read, sift_preagg_cd_slot, sift_preagg_dicts_match,
    sift_preagg_image_deletes_preserved, sift_preagg_rollup_partials,
};
use super::delta_merge::sift_preagg_plan_keeps_fact_lists;
use super::engine_v2::{
    SiftPreaggV2CopyGranuleArgs, sift_preagg_part_open, sift_preagg_part_open_section,
    sift_preagg_v2_copy_granule, sift_preagg_v2_finish_ng, sift_preagg_v2_grow,
    sift_preagg_v2_remap_images,
};
use super::stream_img::{
    sift_preagg_images_begin, sift_preagg_images_finish, sift_preagg_remap_prior_image_key,
    sift_preagg_stream_begin, sift_preagg_stream_cube_elems, sift_preagg_stream_finish,
    sift_preagg_stream_member_rows, sift_preagg_v2_begin,
};
use super::{CPreaggPriorImageRemap, CPreaggSectionOpener};
use crate::f2::consts::{
    SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_PAG_BUDGET_SLACK,
};
use crate::f2::preagg::api::am::sift_part_open_desc;
use crate::f2::preagg::api::build_cd::sift_dv_read;
use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::common::{
    MemoryContextDelete, MemoryContextReset, bms_next_member, sift_col_delta_part_map_free,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC,
    SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS,
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
};
use crate::f2::preagg::derived::v4_api::sift_derived_predicate_end;
use crate::f2::preagg::part::{
    derived_list_link_flags as sift_derived_list_link_flags,
    pg_memctx_switch as MemoryContextSwitchTo,
};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use crate::host::sift_maint_step_lock_waiter;
pub(crate) use crate::host::sift_part_view_section;
use crate::host::{
    host_alloc_bytes, sift_deps_writer_close, sift_derived_list_matches_plan, sift_part_section,
    sift_preagg_v2_cube_elems, sift_preagg_v2_member_rows, sift_preagg_v2_stage_granules,
};
use crate::host::{
    sift_col_delta_gran_map, sift_derived_list_abort, sift_derived_list_begin_on_view,
    sift_derived_list_build_granule_current, sift_derived_list_copy_granule_remap,
    sift_derived_list_finish, sift_derived_list_remap_granule, sift_derived_list_set_deps_out,
    sift_derived_list_used, sift_dv_granule, sift_dv_granule_equal,
};
use crate::preagg::api::am::sift_preagg_packed_dv;
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::budget::{
    sift_derived_budget_hit, sift_derived_budget_yield, sift_derived_progress_copied,
    sift_derived_progress_rows,
};
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::rdep::sift_derived_list_stale_slots;
use crate::preagg::lookup::read_api::sift_derived_list_open;
use crate::shared::{CDerivedListBuildView, CPreaggBudget, CPreaggPart, CSecInput, SiftPartDesc};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PART_FLAG_DV_SETTLED};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::pg::externs::sift_format_write_ceiling;
#[derive(Copy, Clone)]
pub(crate) struct PackedPreaggSource {
    preagg: *const CPreaggPart,
    lookup: *const SiftDerivedListPart,
    section: *const c_char,
    prior_dicts: *mut *const SiftDictEnc,
    dv: *const CDv,
    cd: *const c_void,
    part_ngranules: u32,
    batch_dv: bool,
    can_carry: bool,
    lookup_current: bool,
    lookup_stale: *const u8,
}
sift_pg_base::from_zeros!(PackedPreaggSource);
impl PackedPreaggSource {
    const fn zero() -> Self {
        Self {
            preagg: ptr::null(),
            lookup: ptr::null(),
            section: ptr::null(),
            prior_dicts: ptr::null_mut(),
            dv: ptr::null(),
            cd: ptr::null(),
            part_ngranules: 0,
            batch_dv: false,
            can_carry: false,
            lookup_current: false,
            lookup_stale: ptr::null(),
        }
    }
}
pub(crate) struct PriorSourceCache {
    cx: *mut sift_abi::HostMemCtx,
    rec: SiftDerivedRecord,
    src: PackedPreaggSource,
    valid: bool,
}
struct OpenPackedSourceArgs<'a0> {
    index: *mut sift_abi::HostRel,
    old: *const SiftDerivedRecord,
    spec: *const CPreaggIndexSpec,
    build: &'a0 mut SiftDerivedBuildPrefix,
    local: *const c_void,
    dicts: *const *const SiftDictEnc,
    remap_local: bool,
    dir: *const CSiftGranuleDesc,
    prior_dv: *const CDv,
}
unsafe fn open_packed_source(
    OpenPackedSourceArgs {
        index,
        old,
        spec,
        build,
        local,
        dicts,
        remap_local,
        dir,
        prior_dv,
    }: OpenPackedSourceArgs<'_>,
) -> PackedPreaggSource {
    unsafe {
        let mut source = PackedPreaggSource::zero();
        if old.is_null()
            || (*old).link.derived_gen == 0
            || ((*old).link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0
        {
            return source;
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.prior_payload_opens += 1;
        }
        let part = sift_part_open_desc(index, &(*old).part, SIFT_DERIVED_PART_ID).cast::<CPart>();
        if !sift_preagg_dicts_match(index, old, part.cast(), spec, local.cast(), dicts) {
            return source;
        }
        if remap_local && !local.is_null() && ((*old).link.flags & SIFT_DERIVED_BASE_DICT_REF) == 0
        {
            let ncols = (*spec).plan.ncols as usize;
            let pd = host_alloc_bytes(ncols.max(1) * size_of::<*const SiftDictEnc>(), true)
                .cast::<*const SiftDictEnc>();
            source.prior_dicts = pd;
            let mut c = -1;
            loop {
                c = bms_next_member(local.cast(), c);
                if c < 0 {
                    break;
                }
                let d = sift_preagg_index_dictionary(index, part.cast(), c);
                *pd.add(c as usize) = d;
                if d.is_null() {
                    return PackedPreaggSource::zero();
                }
            }
        }
        source.part_ngranules = (*part).hdr.ngranules;
        source.batch_dv = ((*old).link.flags & SIFT_DERIVED_BATCH_DV) != 0;
        source.can_carry = source.batch_dv
            || sift_part_section(
                part.cast(),
                sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
            )
            .is_null();
        source.dv = if source.batch_dv {
            let base_g = record_payload_base_granule(&*old);
            sift_preagg_packed_dv(
                index,
                old,
                part.cast(),
                (*part).hdr.ngranules,
                (*part).hdr.nrows,
                dir.add(base_g as usize),
            )
            .cast()
        } else {
            prior_dv
        };
        if !(*spec).lookup.decl.is_null() {
            let dlp = sift_derived_list_open(index, part.cast());
            if dlp.is_null()
                || !sift_derived_list_matches_plan(
                    dlp.cast(),
                    &(*spec).plan as *const super::super::plan::SiftPreaggPlan,
                    (*spec).plan.ncols,
                )
            {
                return PackedPreaggSource::zero();
            }
            let hdr_mut = (&raw mut (*dlp).hdr).cast::<crate::shared::CDerivedListHdr>();
            let mut s0 = crate::preagg::derived::abi::SiftConnStamp {
                lineage: (*hdr_mut).entity_stamp_lineage,
                xmin: (*hdr_mut).entity_stamp_xmin,
                reserved: 0,
            };
            let mut s1 = crate::preagg::derived::abi::SiftConnStamp {
                lineage: (*hdr_mut).lookup_stamp_lineage,
                xmin: (*hdr_mut).lookup_stamp_xmin,
                reserved: 0,
            };
            apply_lookup_cert(build.previous, old, &mut s0, &mut s1);
            (*hdr_mut).entity_stamp_lineage = s0.lineage;
            (*hdr_mut).entity_stamp_xmin = s0.xmin;
            (*hdr_mut).lookup_stamp_lineage = s1.lineage;
            (*hdr_mut).lookup_stamp_xmin = s1.xmin;
            source.lookup = dlp;
            source.preagg = (*dlp).preagg.cast();
            let lv = build.lookup_view.cast::<CDerivedListBuildView>();
            source.lookup_current =
                sift_derived_list_stamps_current((*build.previous).verdict, dlp, (*lv).snapshot);
            if !source.lookup_current {
                source.lookup_stale = sift_derived_list_stale_slots(
                    (&(*spec).lookup as *const super::abi::CListLookupSource).cast(),
                    (*spec).plan.ncols,
                    lv,
                    dlp,
                    (*build.previous).verdict,
                );
            }
        } else if (*spec).granularity != SIFT_PREAGG_GRANULE as i32 {
            source.preagg = if ((*old).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
                sift_preagg_part_open_section(
                    index,
                    part.cast(),
                    sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16,
                )
            } else if ((*old).link.flags & SIFT_DERIVED_BATCH_DV) != 0 {
                sift_preagg_part_open(index, part.cast())
            } else {
                ptr::null_mut()
            };
        } else {
            source.preagg = sift_preagg_part_open(index, part.cast());
        }
        if source.preagg.is_null() {
            return PackedPreaggSource::zero();
        }
        source.cd = (sift_preagg_cd_read(index, old, part.cast()))
            .cast_const()
            .cast();
        let sec = sift_part_section(part.cast(), (*source.preagg).sec_tag);
        source.section = sift_part_view_section(index, part.cast(), sec)
            .cast::<c_char>()
            .add((*source.preagg).sec_base as usize);
        source
    }
}
pub(crate) struct EnsurePriorSourceArgs<'a0, 'a1> {
    pub(crate) cache: &'a0 mut PriorSourceCache,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) r: *const SiftDerivedRecord,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) build: &'a1 mut SiftDerivedBuildPrefix,
    pub(crate) local: *const c_void,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) remap_local: bool,
    pub(crate) dir: *const CSiftGranuleDesc,
    pub(crate) prior_dv: *const CDv,
}
unsafe fn ensure_prior_source(
    EnsurePriorSourceArgs {
        cache,
        index,
        r,
        spec,
        build,
        local,
        dicts,
        remap_local,
        dir,
        prior_dv,
    }: EnsurePriorSourceArgs<'_, '_>,
) {
    unsafe {
        if r.is_null() {
            cache.valid = false;
            cache.src = PackedPreaggSource::zero();
            return;
        }
        if cache.valid
            && record_same_payload(&cache.rec, &*r)
            && (!remap_local
                || local.is_null()
                || ((*r).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0
                || !cache.src.prior_dicts.is_null())
        {
            cache.rec = *r;
            return;
        }
        MemoryContextReset(cache.cx);
        let old_cx = MemoryContextSwitchTo(cache.cx);
        cache.src = open_packed_source(OpenPackedSourceArgs {
            index,
            old: r,
            spec,
            build: &mut *(build),
            local,
            dicts,
            remap_local,
            dir,
            prior_dv,
        });
        MemoryContextSwitchTo(old_cx);
        cache.rec = *r;
        cache.valid = true;
    }
}
fn lookup_stale_at(prior: &PackedPreaggSource, rec: &SiftDerivedRecord, g: u32) -> bool {
    let pslot = record_range_slot(record_payload_range(rec), g);
    if prior.lookup.is_null() || prior.lookup_current {
        return false;
    }
    if prior.lookup_stale.is_null() {
        return true;
    }
    unsafe { ((*prior.lookup_stale.add((pslot >> 3) as usize)) & (1u8 << (pslot & 7))) != 0 }
}
pub(crate) struct GranuleCleanInPriorArgs {
    pub(crate) pred_want: *const bool,
    pub(crate) pred_phys: *const bool,
    pub(crate) gran_cx: *mut sift_abi::HostMemCtx,
}
impl GranuleCleanInPriorArgs {
    #[inline(always)]
    pub(crate) fn new(
        pred_want: *const bool,
        pred_phys: *const bool,
        gran_cx: *mut sift_abi::HostMemCtx,
    ) -> Self {
        Self {
            pred_want,
            pred_phys,
            gran_cx,
        }
    }
}

unsafe fn granule_clean_in_prior(
    prior: &PackedPreaggSource,
    rec: &SiftDerivedRecord,
    input: *const CPreaggPartInput,
    spec: *const CPreaggIndexSpec,
    gd: *const CSiftGranuleDesc,
    g: u32,
    GranuleCleanInPriorArgs {
        pred_want,
        pred_phys,
        gran_cx,
    }: GranuleCleanInPriorArgs,
) -> bool {
    unsafe {
        let range = record_payload_range(rec);
        let pslot = record_range_slot(range, g);
        let prior_slot = if prior.batch_dv { pslot } else { g };
        let cur_cd = if !(*input).cd_map.is_null() {
            sift_preagg_cd_granule_digest(
                sift_col_delta_gran_map((*input).cd_map.cast(), g).cast(),
                (*spec).att_bloom,
                (*spec).input_leaves,
                (*(*input).base).store.cast(),
            )
        } else {
            SiftPreaggCdDigestC::default()
        };
        if !prior.batch_dv && !prior.dv.is_null() {
            let dg = sift_dv_granule(prior.dv, g);
            if !dg.is_null() && (*dg).ndead > 0 {
                return false;
            }
        }
        if lookup_stale_at(prior, rec, g) {
            return false;
        }
        if !cd_equal(sift_preagg_cd_slot(prior.cd, pslot), cur_cd) {
            return false;
        }
        if sift_dv_granule_equal(prior.dv, prior_slot, (*input).dv, g) {
            return true;
        }
        sift_preagg_dv_diff_excluded(SiftPreaggDvDiffExcludedArgs {
            input: input.cast(),
            gd,
            g,
            prior_dv: prior.dv.cast(),
            prior_slot,
            cur_dv: (*input).dv.cast(),
            pred_want,
            pred_phys,
            gran_cx,
        })
    }
}
unsafe fn repack_rebuild_stop(
    previous: *const SiftDerivedLedger,
    part_gen: u64,
    mut stop: u32,
    end: u32,
    repack_sliced: bool,
    repack_set: &DerivedRepackSet,
) -> u32 {
    if !repack_sliced {
        return stop;
    }
    unsafe {
        if repack_set.all {
            return end;
        }
        while stop < end {
            let next = sift_derived_granule_record(previous, part_gen, stop);
            if next.is_null() || ((*next).link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
                stop += 1;
                continue;
            }
            let nr = record_payload_range(&*next);
            if nr.payload_id != 0 && !repack_contains(repack_set, nr.payload_id) {
                break;
            }
            stop = end.min(record_range_end(nr));
        }
        stop
    }
}
mod exec;
pub(super) use exec::*;
