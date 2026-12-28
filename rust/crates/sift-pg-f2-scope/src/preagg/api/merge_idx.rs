use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_open_desc};
use crate::f2::preagg::pdl::preagg::{
    sift_host_preagg_check_interrupts, sift_host_preagg_mem_commit,
};
use crate::host::sift_granule_state_read;
use crate::host::sift_part_decoded_size;
use sift_abi::handles::*;
#[inline]
unsafe fn sift_compact_lineage_read_desc(
    rel: *mut sift_abi::HostRel,
    desc: *const SiftPartDesc,
    part_id: u32,
    previous: *const SiftDerivedLedger,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        crate::host::sift_compact_lineage_read_desc(rel, desc.cast(), part_id, previous.cast(), out)
    }
}
#[inline]
unsafe fn sift_transform_read_preagg_corrs(
    rel: *mut sift_abi::HostRel,
    part: *const sift_abi::handles::SiftPart,
    previous: *const SiftDerivedLedger,
    out: *mut CTransformPreaggCorrs,
) -> bool {
    unsafe {
        crate::host::sift_transform_read_preagg_corrs(
            rel.cast(),
            part.cast(),
            previous.cast(),
            out.cast(),
        )
    }
}
#[inline]
unsafe fn sift_transform_preagg_corrs_free(corrs: *mut CTransformPreaggCorrs) {
    unsafe { crate::host::sift_transform_preagg_corrs_free(corrs.cast()) }
}
use super::super::corr::SiftPreaggCorrFilterC;
use super::super::derived_ledger_api::{
    sift_derived_append, sift_derived_get, sift_derived_record,
};
use super::abi::{CDerivedBase, CPart, CPreaggIndexSpec, CTransformPreaggCorrs};
use super::cd_stamp::{SiftPreaggCdFoldedMatchesArgs, sift_preagg_cd_folded_matches};
use super::contrib_tree::sift_preagg_record_mergeable;
use super::delta_merge::sift_preagg_plan_keeps_fact_lists;
use super::merge_exec::{MergeOpenedPartsArgs, merge_opened_parts};
use super::merge_relink::{RelinkOrLookupMergeArgs, relink_or_lookup_merge};
use super::merge_runs::{
    sift_merge_sources_sliced, sift_merge_try_col_lineage_carry, sift_preagg_read_run,
};
use crate::f2::consts::{
    SIFT_CLNG_DELTA_FOLDED, SIFT_CLNG_WHOLE_PARTS, SIFT_F24_LOGICAL_LINEAGE, SIFT_PREAGG_GLOBAL,
    SIFT_PSTREAM_EXTREMA,
};
use crate::f2::preagg::api::am::sift_col_meta_read;
use crate::f2::preagg::common::{
    MemoryContextDelete, MemoryContextReset, SIFT_CLNG_GRANULE_CONCAT, SIFT_DERIVED_BASE_DICT_REF,
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS,
    SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
    SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED,
};
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use crate::host::{host_alloc_bytes, sift_part_section};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::preagg::derived::budget::sift_derived_progress_copied;
use crate::shared::{CSiftCompactLineageView, SiftPartDesc};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_rewind,
};
pub unsafe extern "C" fn sift_preagg_index_merge(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const SiftDerivedBase,
    opaque: *const c_void,
    src: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_PREAGG_INDEX_MERGE);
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
        let mut lin = CSiftCompactLineageView::default();
        if !sift_compact_lineage_read_desc(base_rel, desc, (*src).part_id, previous, &mut lin) {
            return false;
        }
        if sift_merge_try_col_lineage_carry(opaque.cast(), desc, &lin, previous, build) {
            return true;
        }
        let by_granule = (*spec).granularity == SIFT_PREAGG_GRANULE as i32;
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
        let mut corrs_buf = CTransformPreaggCorrs::default();
        let f24 = (sift_col_meta_read(base_rel).compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0;
        let have_corrs = f24
            && sift_transform_read_preagg_corrs(base_rel, part.cast(), previous, &mut corrs_buf);
        let corrs_complete = have_corrs && corrs_buf.complete;
        let corrs_max_seq = if have_corrs { corrs_buf.max_seq } else { 0 };
        let use_relink = by_granule
            || !(*spec).lookup.decl.is_null()
            || ((*spec).granularity == SIFT_PREAGG_PART as i32
                && (*previous).header.link_mode == SIFT_DERIVED_GRANULE_LINKS
                && (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
                && sift_merge_sources_sliced(&lin, previous));
        if use_relink {
            let ok = relink_or_lookup_merge(RelinkOrLookupMergeArgs {
                heap,
                index,
                base: cbase,
                spec,
                src,
                part,
                lin: &lin,
                folded_gs,
                relevant_fold,
                corrs_buf: &corrs_buf,
                have_corrs,
                previous,
                build,
            });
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
        let src_parts = host_alloc_bytes(n.max(1) * size_of::<*const c_void>(), false)
            .cast::<*const sift_pg_col::host::types::CSiftPart>();
        let src_nrows = host_alloc_bytes(n.max(1) * size_of::<u64>(), false).cast::<u64>();
        let filters = host_alloc_bytes(n.max(1) * size_of::<SiftPreaggCorrFilterC>(), true)
            .cast::<SiftPreaggCorrFilterC>();
        let rollup_tags = host_alloc_bytes(n.max(1) * size_of::<u16>(), false).cast::<u16>();
        let (mut any_corr, mut all_base_ref, mut any_base_ref) = (false, true, false);
        let mut all_global_members = (*spec).granularity == SIFT_PREAGG_GLOBAL;
        let mut any_part_partials = false;
        let mut can_rollup = (lin.hdr.flags & SIFT_CLNG_GRANULE_CONCAT as u32) != 0;
        let (mut slot_base, mut rows) = (0u32, 0u64);
        for (i, s) in sift_pg_base::guard::opt_slice(lin.sources, n)
            .iter()
            .enumerate()
        {
            let m = sift_derived_record(previous, s.src_gen);
            if m.is_null() || ((*m).link.flags & SIFT_DERIVED_HAS_WHERE_EXC) != 0 {
                sift_transform_preagg_corrs_free(&mut corrs_buf);
                return false;
            }
            if !sift_preagg_cd_folded_matches(SiftPreaggCdFoldedMatchesArgs {
                index,
                r: m,
                s: (s as *const crate::shared::CSiftCompactLineageSrc).cast(),
                src_gran_base: slot_base,
                start_g: 0,
                span: s.ngranules,
                folded_gs,
                att_bloom: (*spec).att_bloom,
                relevant_fold,
                dv_aligned: false,
            }) {
                let dv_miss = (*m).link.src_dv_gen != s.dv_gen || (*m).link.src_ndead != s.ndead;
                let cd_miss = relevant_fold
                    && !sift_preagg_cd_folded_matches(SiftPreaggCdFoldedMatchesArgs {
                        index,
                        r: m,
                        s: (s as *const crate::shared::CSiftCompactLineageSrc).cast(),
                        src_gran_base: slot_base,
                        start_g: 0,
                        span: s.ngranules,
                        folded_gs,
                        att_bloom: (*spec).att_bloom,
                        relevant_fold,
                        dv_aligned: true,
                    });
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
        let want_pp = (*spec).granularity == SIFT_PREAGG_PART as i32
            && desc.ngranules > 1
            && (((*spec).stream_caps.summary_flags & SIFT_PSTREAM_EXTREMA) != 0
                || keeps_facts
                || any_part_partials);
        let keep_pp = want_pp && can_rollup && slot_base == desc.ngranules;
        let mut record = SiftDerivedRecord::default();
        record.link.src_gen = desc.part_gen;
        record.part.level = desc.level;
        if rows != desc.nrows
            || (any_base_ref && !all_base_ref)
            || (want_pp && keeps_facts && !keep_pp)
            || !merge_opened_parts(MergeOpenedPartsArgs {
                index: index,
                base: cbase,
                base_part: part,
                lin: &lin,
                base_dict_ref: all_base_ref,
                spec: spec,
                src_parts: src_parts,
                src_nrows: src_nrows,
                n: n as c_int,
                corrs: if any_corr { &corrs_buf } else { ptr::null() },
                corr_filters: if any_corr { filters } else { ptr::null() },
                ncorr_filters: if any_corr { n as c_int } else { 0 },
                rollup_tags: if keep_pp { rollup_tags } else { ptr::null() },
                out: &mut record,
                build: build,
                runs: ptr::null_mut(),
            })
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
#[derive(Debug)]
pub struct SiftPreaggGlobalMergeArgs<'a0> {
    pub index: *mut sift_abi::HostRel,
    pub spec: *const CPreaggIndexSpec,
    pub build: *mut SiftDerivedBuildPrefix,
    pub prior: *const SiftDerivedRecord,
    pub adjusted: *const sift_pg_col::host::types::CSiftPart,
    pub count: c_int,
    pub largest: u64,
    pub record: &'a0 mut SiftDerivedRecord,
}
pub unsafe fn sift_preagg_global_merge(
    SiftPreaggGlobalMergeArgs {
        index,
        spec,
        build,
        prior,
        adjusted,
        mut count,
        mut largest,
        record,
    }: SiftPreaggGlobalMergeArgs<'_>,
) -> bool {
    unsafe {
        const RUN_CAP: c_int = 16;
        let cspec = spec;
        let ncols = (*cspec).plan.ncols;
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let batch = sift_mem_allocset_create(outer.cast(), c"sift global merge inputs".as_ptr());
        let mut runs: *mut c_void = ptr::null_mut();
        let mut cursor: c_int = 0;
        let mut ok = true;
        loop {
            let limit = (*build).budget / 8;
            let fixed = 32u64
                + size_of::<super::CPreaggMergePart>() as u64
                + size_of::<crate::shared::CPreaggPart>() as u64
                + 256
                + (ncols as u64) * size_of::<*const u32>() as u64;
            let input_est =
                fixed + largest.max(2 * BLCKSZ as u64) + if !runs.is_null() { largest } else { 0 };
            let fan = RUN_CAP.min((limit / input_est) as c_int);
            if fan < count.min(2) {
                if !runs.is_null() {
                    sift_spool_close(runs.cast());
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
                let mut parts = [ptr::null::<u8>(); RUN_CAP as usize];
                let mut rows = [0u64; RUN_CAP as usize];
                let mut charge = (n as u64) * input_est;
                sift_host_preagg_check_interrupts();
                MemoryContextSwitchTo(batch.cast());
                sift_host_preagg_mem_commit(batch.cast(), charge);
                for i in 0..(n as usize) {
                    let mut item = SiftDerivedRecord::default();
                    if !runs.is_null() {
                        parts[i] = sift_preagg_read_run(index, runs, ncols, &mut rows[i]).cast();
                    } else if !prior.is_null() && start == 0 && i == 0 {
                        parts[i] = if !adjusted.is_null() {
                            adjusted.cast()
                        } else {
                            sift_part_open_desc(index, &(*prior).part, SIFT_DERIVED_PART_ID).cast()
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
                        parts[i] =
                            sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID).cast();
                        rows[i] = item.part.nrows;
                    }
                    let sec = sift_part_section(
                        parts[i].cast(),
                        sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                    );
                    if !sec.is_null()
                        && ((*sec).flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0
                    {
                        charge += sift_part_decoded_size(index, parts[i].cast(), &*sec);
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
                    sift_host_preagg_mem_commit(batch.cast(), charge);
                    ok = merge_opened_parts(MergeOpenedPartsArgs {
                        index,
                        base: ptr::null(),
                        base_part: ptr::null(),
                        lin: ptr::null(),
                        base_dict_ref: false,
                        spec: cspec,
                        src_parts: parts.as_ptr().cast(),
                        src_nrows: rows.as_ptr(),
                        n,
                        corrs: ptr::null(),
                        corr_filters: ptr::null(),
                        ncorr_filters: 0,
                        rollup_tags: ptr::null(),
                        out: record,
                        build,
                        runs: next.cast(),
                    });
                }
                if !next.is_null() {
                    let delta = sift_spool_len(next) - before;
                    if delta > largest {
                        largest = delta;
                    }
                }
                MemoryContextSwitchTo(outer.cast());
                MemoryContextReset(batch.cast());
                if !ok {
                    break;
                }
                start += fan;
            }
            if !runs.is_null() {
                sift_spool_close(runs.cast());
            }
            if next.is_null() {
                break;
            }
            if !ok {
                sift_spool_close(next);
                break;
            }
            runs = next.cast();
            sift_spool_rewind(runs.cast());
            count = 1 + (count - 1) / fan;
        }
        MemoryContextDelete(batch.cast());
        let _ = sift_f2_wire::tags::SiftSectionTag::SecDicts as u16;
        ok
    }
}
