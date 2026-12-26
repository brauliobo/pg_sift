//! Direct Rust orchestration replacing `src/host_pg/f2_preagg_pg_exec2.c` (`build_cube` loop).

use crate::f2::preagg::pdl_pg::derived_ops::sift_derived_predicate_begin;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_check_interrupts;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
#[inline]
unsafe fn sift_derived_list_stamps_current(
    verdict: *mut c_void,
    dlp: *const SiftDerivedListPart,
    snap: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::preagg_core::sift_derived_list_stamps_current(
            verdict.cast(),
            dlp,
            snap,
        )
    }
}
use crate::maint_pg_ffi::step_drain::sift_maint_step_lock_waiter;

#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
unsafe fn sift_part_view_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> *const c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_view_section(rel, part, sec.cast()) }
}
#[inline]
unsafe fn sift_dv_read(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
    grows: *const u16,
) -> *mut c_void {
    unsafe {
        (crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read(rel, desc.cast(), part_id, grows))
            .cast()
    }
}
use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map;
use crate::f2::preagg::derived_v4_api::sift_derived_predicate_end;
use crate::f2::preagg::inline_compat::derived_list_link_flags as sift_derived_list_link_flags;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule_equal;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_abort;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_finish;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_set_deps_out;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_begin_on_view;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_build_granule_current;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_copy_granule_remap;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_remap_granule;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_used;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PART_FLAG_DV_SETTLED};
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput;
use crate::r3_f2_pc_ffi::lookup_deps_writer_ffi::sift_deps_writer_close;
use crate::r3_f2_pc_ffi::lookup_raw_map::sift_derived_list_matches_plan;
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
use crate::r3_f2_pc_ffi::preagg_v2_add::{sift_preagg_v2_cube_elems, sift_preagg_v2_member_rows};
use crate::r3_f2_pc_ffi::preagg_v2_stage::{CPreaggBudget, sift_preagg_v2_stage_granules};
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart;

use super::super::contrib_cd::SiftPreaggCdDigestC;
use super::super::derived_abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use super::super::derived_budget::{
    sift_derived_budget_hit, sift_derived_budget_yield, sift_derived_progress_copied,
    sift_derived_progress_rows,
};
use super::super::derived_ledger_api::{
    record_granule_span, sift_derived_granule_record, sift_derived_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::lookup_deps::SiftDerivedListPart;
use super::super::lookup_rdep::sift_derived_list_stale_slots;
use super::super::lookup_read_api::sift_derived_list_open;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::abi::{
    CDerivedBase, CDv, CPart, CPreaggIndexSpec, CPreaggPartInput, CPreaggRange, CPreaggRangeSink,
    DerivedRepackSet, apply_lookup_cert, part_repack_payloads, preagg_batch_target,
    record_payload_base_granule, record_payload_range, record_payload_slot, record_range_contains,
    record_range_end, record_range_slot, record_same_payload, repack_contains,
};
use super::am_bridge::sift_preagg_packed_dv;
use super::build_idx::{emit_carried_slice, range_clean_in_plan, write_cube};
use super::build_read::{
    sift_preagg_add_granule, sift_preagg_dv_diff_excluded, sift_preagg_index_dictionary,
    sift_preagg_part_dicts, sift_preagg_physical_columns,
};
use super::cd_stamp::{
    cd_equal, sift_preagg_cd_begin, sift_preagg_cd_granule_digest, sift_preagg_cd_load_part,
    sift_preagg_cd_part_dv, sift_preagg_cd_read, sift_preagg_cd_slot, sift_preagg_dicts_match,
    sift_preagg_image_deletes_preserved, sift_preagg_rollup_partials,
};
use super::delta_merge::sift_preagg_plan_keeps_fact_lists;
use super::engine_v2::{
    sift_preagg_part_open, sift_preagg_part_open_section, sift_preagg_v2_copy_granule,
    sift_preagg_v2_finish_ng, sift_preagg_v2_grow, sift_preagg_v2_remap_images,
};
use super::stream_img::{
    sift_preagg_images_begin, sift_preagg_images_finish, sift_preagg_remap_prior_image_key,
    sift_preagg_stream_begin, sift_preagg_stream_cube_elems, sift_preagg_stream_finish,
    sift_preagg_stream_member_rows, sift_preagg_v2_begin,
};
use super::{CPreaggPriorImageRemap, CPreaggSectionOpener};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_GRANULE_PAYLOAD;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PAG_BUDGET_SLACK;
use crate::f2::preagg::common::SIFT_DERIVED_BASE_DICT_REF;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
use crate::f2::preagg::common::SIFT_DERIVED_HAS_WHERE_EXC;
use crate::f2::preagg::common::SIFT_DERIVED_LOOKUP_REFS;
use crate::f2::preagg::common::SIFT_DERIVED_PART_ID;
use crate::f2::preagg::common::SIFT_DERIVED_PART_PARTIALS;
use crate::f2::preagg::common::SIFT_PREAGG_GRANULE;
use crate::f2::preagg::common::SIFT_PREAGG_PART;

unsafe extern "C" {
    static sift_format_write_ceiling: c_int;

}

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::MemoryContextReset;
use crate::f2::preagg::common::bms_next_member;
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const c_void) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut().cast()) }.cast()
}
use crate::f2::preagg::common::sift_col_delta_part_map_free;

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

#[derive(Copy, Clone)]
struct PackedPreaggSource {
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

impl PackedPreaggSource {
    const fn zeroed() -> Self {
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

struct PriorSourceCache {
    cx: *mut c_void,
    rec: SiftDerivedRecord,
    src: PackedPreaggSource,
    valid: bool,
}

#[allow(clippy::too_many_arguments)]
unsafe fn open_packed_source(
    index: *mut c_void,
    old: *const SiftDerivedRecord,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
    local: *const c_void,
    dicts: *const *const SiftDictEnc,
    remap_local: bool,
    dir: *const CSiftGranuleDesc,
    prior_dv: *const CDv,
) -> PackedPreaggSource {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut source = PackedPreaggSource::zeroed();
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
        if !sift_preagg_dicts_match(index, old, part.cast(), spec.cast(), local, dicts) {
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
                c = bms_next_member(local, c);
                if c < 0 {
                    break;
                }
                let d = sift_preagg_index_dictionary(index, part.cast(), c);
                *pd.add(c as usize) = d;
                if d.is_null() {
                    return PackedPreaggSource::zeroed();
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
                    (&(*spec).plan as *const super::super::plan::SiftPreaggPlan).cast(),
                    (*spec).plan.ncols,
                )
            {
                return PackedPreaggSource::zeroed();
            }
            let hdr_mut = (&raw mut (*dlp).hdr)
                .cast::<crate::r3_f2_pc_ffi::lookup_raw_map::CDerivedListHdr>();
            let mut s0 = super::super::derived_abi::SiftConnStamp {
                lineage: (*hdr_mut).entity_stamp_lineage,
                xmin: (*hdr_mut).entity_stamp_xmin,
                reserved: 0,
            };
            let mut s1 = super::super::derived_abi::SiftConnStamp {
                lineage: (*hdr_mut).lookup_stamp_lineage,
                xmin: (*hdr_mut).lookup_stamp_xmin,
                reserved: 0,
            };
            apply_lookup_cert((*build).previous, old, &mut s0, &mut s1);
            (*hdr_mut).entity_stamp_lineage = s0.lineage;
            (*hdr_mut).entity_stamp_xmin = s0.xmin;
            (*hdr_mut).lookup_stamp_lineage = s1.lineage;
            (*hdr_mut).lookup_stamp_xmin = s1.xmin;
            source.lookup = dlp;
            source.preagg = (*dlp).preagg.cast();
            let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
            source.lookup_current =
                sift_derived_list_stamps_current((*(*build).previous).verdict, dlp, (*lv).snapshot);
            if !source.lookup_current {
                source.lookup_stale = sift_derived_list_stale_slots(
                    (&(*spec).lookup as *const super::abi::CListLookupSource).cast(),
                    (*spec).plan.ncols,
                    lv,
                    dlp,
                    (*(*build).previous).verdict,
                );
            }
        } else if (*spec).granularity != SIFT_PREAGG_GRANULE {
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
            return PackedPreaggSource::zeroed();
        }
        source.cd = sift_preagg_cd_read(index, old, part.cast());
        let sec = sift_part_section(part.cast(), (*source.preagg).sec_tag);
        source.section = sift_part_view_section(index, part.cast(), sec)
            .cast::<c_char>()
            .add((*source.preagg).sec_base as usize);
        source
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn ensure_prior_source(
    cache: &mut PriorSourceCache,
    index: *mut c_void,
    r: *const SiftDerivedRecord,
    spec: *const CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
    local: *const c_void,
    dicts: *const *const SiftDictEnc,
    remap_local: bool,
    dir: *const CSiftGranuleDesc,
    prior_dv: *const CDv,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if r.is_null() {
            cache.valid = false;
            cache.src = PackedPreaggSource::zeroed();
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
        cache.src = open_packed_source(
            index,
            r,
            spec,
            build,
            local,
            dicts,
            remap_local,
            dir,
            prior_dv,
        );
        MemoryContextSwitchTo(old_cx);
        cache.rec = *r;
        cache.valid = true;
    }
}

unsafe fn lookup_stale_at(prior: &PackedPreaggSource, rec: &SiftDerivedRecord, g: u32) -> bool {
    let pslot = record_range_slot(record_payload_range(rec), g);
    if prior.lookup.is_null() || prior.lookup_current {
        return false;
    }
    if prior.lookup_stale.is_null() {
        return true;
    }
    // SAFETY: `lookup_stale` bitmap covers all payload slots.
    unsafe { ((*prior.lookup_stale.add((pslot >> 3) as usize)) & (1u8 << (pslot & 7))) != 0 }
}

#[allow(clippy::too_many_arguments)]
unsafe fn granule_clean_in_prior(
    prior: &PackedPreaggSource,
    rec: &SiftDerivedRecord,
    input: *const CPreaggPartInput,
    spec: *const CPreaggIndexSpec,
    gd: *const CSiftGranuleDesc,
    g: u32,
    pred_want: *const bool,
    pred_phys: *const bool,
    gran_cx: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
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
            let dg = sift_dv_granule(prior.dv.cast(), g);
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
        if sift_dv_granule_equal(prior.dv.cast(), prior_slot, (*input).dv.cast(), g) {
            return true;
        }
        sift_preagg_dv_diff_excluded(
            input.cast(),
            gd,
            g,
            prior.dv.cast(),
            prior_slot,
            (*input).dv.cast(),
            pred_want,
            pred_phys,
            gran_cx,
        )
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
    // SAFETY: valid pointers when `repack_sliced` is true.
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
