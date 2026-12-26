//! Direct Rust orchestration replacing `src/col/f2/preagg/merge_index.c`.

use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_check_interrupts;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_mem_commit;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
use crate::f2d_storage_ffi::trampolines_api::sift_granule_state_read;

#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
unsafe fn sift_part_decoded_size(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> u64 {
    unsafe {
        crate::f2d_storage_ffi::trampolines_api::sift_part_decoded_size(rel, part, sec.cast())
    }
}
#[inline]
unsafe fn sift_compact_lineage_read_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
    previous: *const SiftDerivedLedger,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_compact_lineage_read_desc(
            rel,
            desc.cast(),
            part_id,
            previous.cast(),
            out.cast(),
        )
    }
}
#[inline]
unsafe fn sift_transform_read_preagg_corrs(
    rel: *mut c_void,
    part: *const c_void,
    previous: *const SiftDerivedLedger,
    out: *mut CTransformPreaggCorrs,
) -> bool {
    unsafe {
        crate::f2d_storage_ffi::xform_resolve_api::sift_transform_read_preagg_corrs(
            rel,
            part.cast(),
            previous.cast(),
            out.cast(),
        )
    }
}
#[inline]
unsafe fn sift_transform_preagg_corrs_free(corrs: *mut CTransformPreaggCorrs) {
    unsafe {
        crate::f2d_storage_ffi::xform_resolve_api::sift_transform_preagg_corrs_free(corrs.cast())
    }
}
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::f2::preagg::common::SIFT_DERIVED_BATCH_CD;
use crate::f2::preagg::common::SIFT_DERIVED_HAS_WHERE_EXC;
use crate::f2::preagg::common::SIFT_DERIVED_PART_PARTIALS;
use sift_abi::HostMemCtx;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageView;

use super::super::corr::SiftPreaggCorrFilterC;
use super::super::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use super::super::derived_budget::sift_derived_progress_copied;
use super::super::derived_ledger_api::{
    sift_derived_append, sift_derived_get, sift_derived_record,
};
use super::abi::{CDerivedBase, CPart, CPreaggIndexSpec, CTransformPreaggCorrs};
use super::cd_stamp::sift_preagg_cd_folded_matches;
use super::contrib_tree::sift_preagg_record_mergeable;
use super::delta_merge::sift_preagg_plan_keeps_fact_lists;
use super::merge_exec::merge_opened_parts;
use super::merge_relink::relink_or_lookup_merge;
use super::merge_runs::{
    sift_merge_sources_sliced, sift_merge_try_col_lineage_carry, sift_preagg_read_run,
};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_CLNG_DELTA_FOLDED;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_CLNG_WHOLE_PARTS;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_F24_LOGICAL_LINEAGE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_GLOBAL;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PSTREAM_EXTREMA;
use crate::f2::preagg::common::SIFT_CLNG_GRANULE_CONCAT;
use crate::f2::preagg::common::SIFT_DERIVED_BASE_DICT_REF;
use crate::f2::preagg::common::SIFT_DERIVED_GLOBAL_MEMBER;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
use crate::f2::preagg::common::SIFT_DERIVED_PART_ID;
use crate::f2::preagg::common::SIFT_DERIVED_SRC_PATCHED;
use crate::f2::preagg::common::SIFT_DERIVED_UNSETTLED_DV;
use crate::f2::preagg::common::SIFT_PREAGG_GRANULE;
use crate::f2::preagg::common::SIFT_PREAGG_PART;
use crate::f2::preagg::common::SIFT_SEC_FLAG_BLOCKED;
use crate::f2::preagg::common::SIFT_SEC_FLAG_COMPRESSED;

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::MemoryContextReset;

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> super::abi::CColMetaPageData {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::preagg::pod_cast(
            crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::sift_col_meta_read(rel),
        )
    }
}

use crate::core_runtime::spool_ffi::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_rewind,
};

/// Attempts lineage-based compaction merge for a preagg index (`sift_preagg_index_merge`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_index_merge(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    opaque: *const c_void,
    src: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_PREAGG_INDEX_MERGE);
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let desc = &(*src).part;
        if (*src).patched
            || desc.dv_blk != INVALID_BLOCK_NUMBER
            || desc.ndead != 0
            || desc.col_delta_nblocks != 0
        {
            return false;
        }
        let cbase = base.cast::<CDerivedBase>();
        let spec = opaque.cast::<CPreaggIndexSpec>();
        let base_rel = (*cbase).rel;
        let mut lin = MaybeUninit::<CSiftCompactLineageView>::zeroed().assume_init();
        if !sift_compact_lineage_read_desc(base_rel, desc, (*src).part_id, previous, &mut lin) {
            return false;
        }
        if sift_merge_try_col_lineage_carry(opaque, desc, &lin, previous, build) {
            return true;
        }
        let by_granule = (*spec).granularity == SIFT_PREAGG_GRANULE;
        let part = sift_part_open_desc(base_rel, desc, (*src).part_id).cast::<CPart>();
        let relevant_fold = (lin.hdr.flags & SIFT_CLNG_DELTA_FOLDED) != 0
            && (lin.hdr.folded_att_bloom & (*spec).att_bloom) != 0;
        let folded_gs = if relevant_fold {
            if !lin.event_folded_gs.is_null() {
                lin.event_folded_gs
            } else {
                sift_granule_state_read(base_rel, part.cast())
            }
        } else {
            ptr::null_mut()
        };
        if relevant_fold && folded_gs.is_null() {
            return false;
        }
        let mut corrs_buf = MaybeUninit::<CTransformPreaggCorrs>::zeroed().assume_init();
        let f24 = (sift_col_meta_read(base_rel).compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0;
        let have_corrs = f24
            && sift_transform_read_preagg_corrs(base_rel, part.cast(), previous, &mut corrs_buf);
        let corrs_complete = have_corrs && corrs_buf.complete;
        let corrs_max_seq = if have_corrs { corrs_buf.max_seq } else { 0 };

        let use_relink = by_granule
            || !(*spec).lookup.decl.is_null()
            || ((*spec).granularity == SIFT_PREAGG_PART
                && (*previous).header.link_mode == SIFT_DERIVED_GRANULE_LINKS
                && (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
                && sift_merge_sources_sliced(&lin, previous));
        if use_relink {
            let ok = relink_or_lookup_merge(
                heap,
                index,
                cbase,
                spec,
                src,
                part,
                &lin,
                folded_gs,
                relevant_fold,
                &corrs_buf,
                have_corrs,
                previous,
                build,
            );
            if ok && have_corrs && corrs_max_seq > (*build).ledger.corr_ack_seq {
                (*build).ledger.corr_ack_seq = corrs_max_seq;
            }
            sift_transform_preagg_corrs_free(&mut corrs_buf);
            return ok;
        }
        if (*spec).ncond_streams > 0
            || (lin.hdr.flags & SIFT_CLNG_WHOLE_PARTS) == 0
            || lin.hdr.out_nrows != desc.nrows
        {
            sift_transform_preagg_corrs_free(&mut corrs_buf);
            return false;
        }

        let n = lin.hdr.nsources as usize;
        let src_parts =
            host_alloc_bytes(n.max(1) * size_of::<*const c_void>(), false).cast::<*const c_void>();
        let src_nrows = host_alloc_bytes(n.max(1) * size_of::<u64>(), false).cast::<u64>();
        let filters = host_alloc_bytes(n.max(1) * size_of::<SiftPreaggCorrFilterC>(), true)
            .cast::<SiftPreaggCorrFilterC>();
        let rollup_tags = host_alloc_bytes(n.max(1) * size_of::<u16>(), false).cast::<u16>();
        let mut any_corr = false;
        let mut all_base_ref = true;
        let mut any_base_ref = false;
        let mut all_global_members = (*spec).granularity == SIFT_PREAGG_GLOBAL;
        let mut any_part_partials = false;
        let mut can_rollup = (lin.hdr.flags & SIFT_CLNG_GRANULE_CONCAT) != 0;
        let mut slot_base = 0u32;
        let mut rows = 0u64;

        for i in 0..n {
            let s = &*lin.sources.add(i);
            let m = sift_derived_record(previous, s.src_gen);
            if m.is_null() || ((*m).link.flags & SIFT_DERIVED_HAS_WHERE_EXC) != 0 {
                sift_transform_preagg_corrs_free(&mut corrs_buf);
                return false;
            }
            if !sift_preagg_cd_folded_matches(
                index,
                m,
                (s as *const crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageSrc).cast(),
                slot_base,
                0,
                s.ngranules,
                folded_gs,
                (*spec).att_bloom,
                relevant_fold,
                false,
            ) {
                let dv_miss = (*m).link.src_dv_gen != s.dv_gen || (*m).link.src_ndead != s.ndead;
                let cd_miss = relevant_fold
                    && !sift_preagg_cd_folded_matches(
                        index,
                        m,
                        (s as *const crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageSrc)
                            .cast(),
                        slot_base,
                        0,
                        s.ngranules,
                        folded_gs,
                        (*spec).att_bloom,
                        relevant_fold,
                        true,
                    );
                if !have_corrs
                    || !corrs_complete
                    || ((*m).link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV))
                        != 0
                    || (dv_miss && ((*m).link.src_dv_gen != 0 || (*m).link.src_ndead != 0))
                    || (cd_miss && ((*m).link.flags & SIFT_DERIVED_BATCH_CD) != 0)
                    || (!dv_miss && !cd_miss)
                {
                    sift_transform_preagg_corrs_free(&mut corrs_buf);
                    return false;
                }
                filters.add(i).write(SiftPreaggCorrFilterC {
                    src_gen: s.src_gen,
                    gran_lo: 0,
                    gran_hi: s.ngranules,
                    out_base: slot_base,
                    apply_dv: dv_miss,
                    apply_cd: cd_miss,
                    reject_dv: dv_miss && ((*m).link.flags & SIFT_DERIVED_BATCH_CD) != 0,
                    _pad0: 0,
                });
                any_corr = true;
            }
            let has_pp = ((*m).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0;
            any_part_partials |= has_pp;
            can_rollup &= has_pp || s.ngranules == 1;
            *rollup_tags.add(i) = if has_pp {
                sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16
            } else {
                sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
            };
            all_base_ref &= ((*m).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
            any_base_ref |= ((*m).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
            all_global_members &= ((*m).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
            slot_base += s.ngranules;
            *src_parts.add(i) = sift_part_open_desc(index, &(*m).part, SIFT_DERIVED_PART_ID);
            let sr = if s.live_rows != 0 || s.ndead != 0 {
                s.live_rows
            } else {
                (*m).part.nrows
            };
            *src_nrows.add(i) = sr;
            rows += sr;
        }
        let keeps_facts = sift_preagg_plan_keeps_fact_lists(&(*spec).plan);
        let want_pp = (*spec).granularity == SIFT_PREAGG_PART
            && desc.ngranules > 1
            && (((*spec).stream_caps.summary_flags & SIFT_PSTREAM_EXTREMA) != 0
                || keeps_facts
                || any_part_partials);
        let keep_pp = want_pp && can_rollup && slot_base == desc.ngranules;
        let mut record = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        record.link.src_gen = desc.part_gen;
        record.part.level = desc.level;

        if rows != desc.nrows
            || (any_base_ref && !all_base_ref)
            || (want_pp && keeps_facts && !keep_pp)
            || !merge_opened_parts(
                index,
                cbase,
                part,
                &lin,
                all_base_ref,
                spec,
                src_parts,
                src_nrows,
                n as c_int,
                if any_corr { &corrs_buf } else { ptr::null() },
                if any_corr { filters } else { ptr::null() },
                if any_corr { n as c_int } else { 0 },
                if keep_pp { rollup_tags } else { ptr::null() },
                &mut record,
                build,
                ptr::null_mut(),
            )
        {
            sift_transform_preagg_corrs_free(&mut corrs_buf);
            return false;
        }
        if !any_corr && all_global_members && n > 0 {
            record.link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
            (*build).repacked_global_delta += (n as c_int) - 1;
        }
        if have_corrs && corrs_max_seq > (*build).ledger.corr_ack_seq {
            (*build).ledger.corr_ack_seq = corrs_max_seq;
        }
        sift_transform_preagg_corrs_free(&mut corrs_buf);
        sift_derived_append(build.cast(), &record);
        sift_derived_progress_copied(build, desc.nrows);
        true
    }
}

/// Multi-pass bounded-fan-in global rollup merge (`sift_preagg_global_merge`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_preagg_global_merge(
    index: *mut c_void,
    spec: *const c_void,
    build: *mut SiftDerivedBuildPrefix,
    prior: *const SiftDerivedRecord,
    adjusted: *const c_void,
    mut count: c_int,
    mut largest: u64,
    record: *mut SiftDerivedRecord,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        const RUN_CAP: c_int = 16;
        let cspec = spec.cast::<CPreaggIndexSpec>();
        let ncols = (*cspec).plan.ncols;
        let outer = sift_f2c_current_mem_ctx().cast::<c_void>();
        let batch = sift_mem_allocset_create(outer, c"sift global merge inputs".as_ptr());
        let mut runs: *mut c_void = ptr::null_mut();
        let mut cursor: c_int = 0;
        let mut ok = true;

        loop {
            let limit = (*build).budget / 8;
            let fixed = 32u64
                + size_of::<super::CPreaggMergePart>() as u64
                + size_of::<crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart>() as u64
                + 256
                + (ncols as u64) * size_of::<*const u32>() as u64;
            let input_est =
                fixed + largest.max(2 * BLCKSZ as u64) + if !runs.is_null() { largest } else { 0 };
            let fan = RUN_CAP.min((limit / input_est) as c_int);
            if fan < count.min(2) {
                if !runs.is_null() {
                    sift_spool_close(runs);
                }
                ok = false;
                break;
            }
            let next = if count > fan {
                sift_spool_budget(((*build).budget / 16) as usize)
            } else {
                ptr::null_mut()
            };
            largest = 0;
            let mut start: c_int = 0;
            while start < count {
                let n = fan.min(count - start);
                let mut parts = [ptr::null::<c_void>(); RUN_CAP as usize];
                let mut rows = [0u64; RUN_CAP as usize];
                let mut charge = (n as u64) * input_est;
                sift_host_preagg_check_interrupts();
                MemoryContextSwitchTo(batch);
                sift_host_preagg_mem_commit(batch, charge);
                for i in 0..(n as usize) {
                    let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
                    if !runs.is_null() {
                        parts[i] = sift_preagg_read_run(index, runs, ncols, &mut rows[i]);
                    } else if !prior.is_null() && start == 0 && i == 0 {
                        parts[i] = if !adjusted.is_null() {
                            adjusted
                        } else {
                            sift_part_open_desc(index, &(*prior).part, SIFT_DERIVED_PART_ID)
                        };
                        rows[i] = (*prior).part.nrows;
                    } else {
                        loop {
                            sift_derived_get(&(*build).ledger, cursor, &mut item);
                            cursor += 1;
                            let skip = !sift_preagg_record_mergeable(&item)
                                || (!prior.is_null()
                                    && (item.link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0);
                            if !skip {
                                break;
                            }
                        }
                        parts[i] = sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID);
                        rows[i] = item.part.nrows;
                    }
                    let sec = sift_part_section(
                        parts[i],
                        sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                    );
                    if !sec.is_null()
                        && ((*sec).flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0
                    {
                        charge += sift_part_decoded_size(index, parts[i], sec);
                        if charge > limit {
                            ok = false;
                            break;
                        }
                    }
                }
                let before = if !next.is_null() {
                    sift_spool_len(next)
                } else {
                    0
                };
                if ok {
                    sift_host_preagg_mem_commit(batch, charge);
                    ok = merge_opened_parts(
                        index,
                        ptr::null(),
                        ptr::null(),
                        ptr::null(),
                        false,
                        cspec,
                        parts.as_ptr(),
                        rows.as_ptr(),
                        n,
                        ptr::null(),
                        ptr::null(),
                        0,
                        ptr::null(),
                        record,
                        build,
                        next,
                    );
                }
                if !next.is_null() {
                    let delta = sift_spool_len(next) - before;
                    if delta > largest {
                        largest = delta;
                    }
                }
                MemoryContextSwitchTo(outer);
                MemoryContextReset(batch);
                if !ok {
                    break;
                }
                start += fan;
            }
            if !runs.is_null() {
                sift_spool_close(runs);
            }
            if next.is_null() {
                break;
            }
            if !ok {
                sift_spool_close(next);
                break;
            }
            runs = next;
            sift_spool_rewind(runs);
            count = 1 + (count - 1) / fan;
        }
        MemoryContextDelete(batch);
        let _ = sift_f2_wire::tags::SiftSectionTag::SecDicts as u16;
        ok
    }
}
