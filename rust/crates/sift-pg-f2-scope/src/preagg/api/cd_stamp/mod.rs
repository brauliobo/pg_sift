use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::pdl::derived_run::sift_host_derived_seg_corrupt;
use sift_abi::handles::*;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
unsafe fn sift_host_preagg_cd_load_part(
    base_rel: *mut sift_abi::HostRel,
    plan: *const sift_abi::handles::Plan,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> *mut c_void {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_host_preagg_cd_load_part(
            base_rel.cast(),
            plan.cast(),
            part_id,
            part_gen,
            ngranules,
            att_bloom,
        )
    }
}
struct SiftHostPreaggCdPriorGranuleArgs {
    base_rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    tail: *const c_void,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: *mut sift_abi::HostSnap,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const sift_abi::handles::SiftF2Store,
    applied: SiftPreaggCdDigestC,
}
#[inline]
unsafe fn sift_host_preagg_cd_prior_granule(
    SiftHostPreaggCdPriorGranuleArgs {
        base_rel,
        entry,
        tail,
        version,
        part_gen,
        ngranules,
        g,
        snap,
        att_bloom,
        inputs,
        store,
        applied,
    }: SiftHostPreaggCdPriorGranuleArgs,
) -> *mut c_void {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_host_preagg_cd_prior_granule(
            base_rel.cast(),
            entry,
            tail.cast(),
            version,
            part_gen,
            ngranules,
            g,
            snap,
            att_bloom,
            inputs,
            store,
            crate::f2::preagg::common::pod_cast(applied),
        )
    }
}
#[inline]
unsafe fn sift_host_preagg_cd_part_dv_deser(
    hdr: *const c_void,
    len: u64,
    src_gen: u64,
    src_dv_gen: u64,
    dir: *const CSiftGranuleDesc,
    ng: u32,
) -> *const c_void {
    unsafe {
        (crate::f2::preagg::pdl::preagg::sift_host_preagg_cd_part_dv_deser(
            hdr.cast(),
            len,
            src_gen,
            src_dv_gen,
            dir,
            ng,
        ))
        .cast()
    }
}
use crate::host::{sift_granule_state_read, sift_part_read_section};
#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::shared::SiftPartDesc,
    part_id: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { crate::host::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
unsafe fn sift_granule_state_serialize(
    entries: *const SiftGranuleStateC,
    count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe { crate::host::sift_granule_state_serialize(entries.cast(), count, hdr_flags, len_out) }
}
mod check;
use super::super::contrib_cd::{
    SiftGranuleStateC, SiftPreaggCdDigestC, SiftRsPreaggCdBuildEntriesArgs,
    SiftRsPreaggCdFoldedGranMatchesArgs, SiftRsPreaggCdFoldedHeaderCheckArgs,
    sift_rs_preagg_cd_build_entries, sift_rs_preagg_cd_folded_gran_matches,
    sift_rs_preagg_cd_folded_header_check, sift_rs_preagg_cd_upgrade_legacy,
    sift_rs_preagg_same_dictionary, sift_rs_preagg_sorted_u16_subset,
};
use super::super::derived_ledger_api::{
    record_granule_span, record_is_slice, record_slice_offset, sift_derived_lower,
    sift_derived_next_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::merge::{SiftCompactLineageSrcC, SiftPreaggMergeDictsC};
use super::delta_merge::{sift_preagg_merge_parts, sift_preagg_section_open};
use super::{CPreaggMergePart, CPreaggSectionOpener};
use crate::c::sift_host_free;
use crate::f2::consts::{
    SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_GSTATE_HAS_DELTA,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_PART_ID, SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV,
};
use crate::f2::preagg::derived_run::sift_host_derived_dv_gran_ndead;
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::host::{
    host_alloc_bytes, sift_col_delta_gran_map, sift_dv_cov_check_stream, sift_dv_granule,
    sift_dvd_check_stream, sift_granule_state_find, sift_granule_state_project_digest,
    sift_part_section,
};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::shared::CSecInput;
pub(crate) use check::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
const SIFT_GSTATE_HDR_APPLIED: u16 = 1u16 << 1;
use crate::f2::preagg::api::build_read::sift_part_dict_load;
use crate::f2::preagg::common::{
    MemoryContextDelete, SIFT_DICT_KIND_STR, SIFT_PREAGG_PART, bms_is_member, bms_next_member,
    sift_col_delta_part_map_free,
};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
#[inline]
pub(crate) fn cd_equal(a: SiftPreaggCdDigestC, b: SiftPreaggCdDigestC) -> bool {
    a.h0 == b.h0 && a.h1 == b.h1
}
pub(crate) unsafe fn sift_preagg_cd_begin(
    cd_map: *const c_void,
    ng: u32,
) -> *mut SiftPreaggCdDigestC {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_BEGIN);
    if cd_map.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        host_alloc_bytes(
            (ng.max(1) as usize) * size_of::<SiftPreaggCdDigestC>(),
            true,
        )
        .cast::<SiftPreaggCdDigestC>()
    }
}
pub unsafe extern "C" fn sift_preagg_cd_granule_digest(
    gm: *const SiftColDeltaGranMap,
    att_bloom: u64,
    inputs: *const sift_abi::PgBitmapset,
    store: *const SiftF2Store,
) -> SiftPreaggCdDigestC {
    unsafe { super::exec_read::cd_granule_digest_exec(gm.cast(), att_bloom, inputs, store.cast()) }
}
pub unsafe extern "C" fn sift_preagg_cd_read(
    index: *mut sift_abi::HostRel,
    record: *const SiftDerivedRecord,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut SiftGranuleStateSec {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_READ);
    unsafe {
        if record.is_null() || ((*record).link.flags & SIFT_DERIVED_BATCH_CD) == 0 {
            return ptr::null_mut();
        }
        let gs = sift_granule_state_read(index, part);
        if !gs.is_null() {
            return gs.cast();
        }
        let mut len = 0u64;
        let legacy = sift_part_read_section(
            index,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreaggCdStamps as u16,
            &mut len,
        );
        if legacy.is_null() {
            return ptr::null_mut();
        }
        let (mut upgraded, mut ok) = (ptr::null_mut(), false);
        pg_global::result(|| {
            sift_rs_preagg_cd_upgrade_legacy(legacy.cast(), len, &mut upgraded, &mut ok)
        });
        sift_host_free(legacy);
        if !ok {
            sift_host_derived_seg_corrupt(
                index,
                (*part.cast::<super::abi::CPart>()).hdr.part_gen,
                c"The pre-aggregate column delta stamp section is invalid.".as_ptr(),
            );
        }
        upgraded.cast()
    }
}
pub unsafe fn sift_preagg_cd_slot(sec: *const c_void, slot: u32) -> SiftPreaggCdDigestC {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_SLOT);
    unsafe {
        let st = sift_granule_state_find(sec.cast(), slot).cast::<SiftGranuleStateC>();
        if st.is_null() || ((*st).flags & SIFT_GSTATE_HAS_DELTA) == 0 {
            return SiftPreaggCdDigestC::default();
        }
        SiftPreaggCdDigestC {
            delta_cut: (*st).delta_cut,
            h0: (*st).hash_lo,
            h1: (*st).hash_hi,
        }
    }
}
pub(crate) struct SiftPreaggCdSerializeArgs<'a0, 'a1> {
    pub(crate) digests: *const SiftPreaggCdDigestC,
    pub(crate) dv: *const c_void,
    pub(crate) dv_gen: u64,
    pub(crate) dv_settled: bool,
    pub(crate) start: u32,
    pub(crate) ng: u32,
    pub(crate) has_delta: &'a0 mut bool,
    pub(crate) len: &'a1 mut u64,
}
pub(crate) unsafe fn sift_preagg_cd_serialize(
    SiftPreaggCdSerializeArgs {
        digests,
        dv,
        dv_gen,
        dv_settled,
        start,
        ng,
        has_delta,
        len,
    }: SiftPreaggCdSerializeArgs<'_, '_>,
) -> *mut c_void {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_SERIALIZE);
    unsafe {
        *len = 0;
        *has_delta = false;
        if ng == 0 || (digests.is_null() && dv.is_null()) {
            return ptr::null_mut();
        }
        let dv_ndead = if !dv.is_null() {
            let arr = host_alloc_bytes((ng as usize) * size_of::<u32>(), true).cast::<u32>();
            for g in 0..ng {
                *arr.add(g as usize) = sift_host_derived_dv_gran_ndead(dv, start + g);
            }
            arr
        } else {
            ptr::null_mut()
        };
        let entries = host_alloc_bytes((ng as usize) * size_of::<SiftGranuleStateC>(), false)
            .cast::<SiftGranuleStateC>();
        let mut count = 0u32;
        pg_global::result(|| {
            sift_rs_preagg_cd_build_entries(SiftRsPreaggCdBuildEntriesArgs {
                digests,
                dv_ndead,
                dv_gen,
                dv_settled,
                ng,
                out_entries: entries,
                out_count: &mut count,
                out_has_delta: has_delta,
            })
        });
        sift_pg_base::guard::free_opt(dv_ndead);
        let sec = if count > 0 {
            sift_granule_state_serialize(entries, count, SIFT_GSTATE_HDR_APPLIED, len)
        } else {
            ptr::null_mut()
        };
        sift_host_free(entries);
        sec
    }
}
pub(crate) unsafe fn sift_preagg_dv_source_aligned(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    s: *const SiftCompactLineageSrcC,
) -> bool {
    unsafe {
        if previous.is_null()
            || s.is_null()
            || (*s).ngranules == 0
            || (*previous).header.link_mode != SIFT_DERIVED_GRANULE_LINKS
        {
            return false;
        }
        let (mut covered, mut sum_ndead) = (0u32, 0u64);
        let mut seen_target = (*s).ndead == 0;
        let mut pos = sift_derived_lower(previous, (*s).src_gen);
        let mut item = SiftDerivedRecord::default();
        while sift_derived_next_record(previous, (*s).src_gen, &mut pos, &mut item) {
            let rlen = record_granule_span(&item);
            let phys = record_slice_offset(&item);
            let bad =
                SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_GRANULE_PAYLOAD;
            if item.link.derived_gen == 0
                || rlen == 0
                || item.granule != covered
                || (item.link.flags & bad) != 0
                || (item.link.flags & SIFT_DERIVED_BATCH_DV) == 0
                || item.link.src_dv_gen > (*s).dv_gen
                || item.link.src_ndead > (*s).ndead
            {
                return false;
            }
            if item.link.src_dv_gen == (*s).dv_gen && item.link.src_ndead == (*s).ndead {
                seen_target = true;
            }
            let part = sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID);
            if !sift_part_section(part, sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16)
                .is_null()
            {
                let mut len = 0u64;
                let hdr = sift_part_read_section(
                    index,
                    part,
                    sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
                    &mut len,
                );
                let (mut slice_ndead, mut ok) = (0u64, false);
                if !hdr.is_null() {
                    let h = hdr.cast::<super::abi::CDvHeaderData>();
                    if len >= size_of::<super::abi::CDvHeaderData>() as u64
                        && len <= u64::from(u32::MAX)
                        && (*h).part_gen == (*s).src_gen
                        && (*h).dv_gen != 0
                        && (*h).dv_gen <= (*s).dv_gen
                        && ((*h).flags & 2u16) != 0
                        && ((*h).flags & 8u16) == 0
                        && u64::from(phys) + u64::from(rlen) <= u64::from((*h).ngranules)
                    {
                        if phys == 0 && rlen == (*h).ngranules {
                            slice_ndead = (*h).ndead_total;
                            ok = true;
                        } else {
                            let (mut base_len, mut ent_off) = (0u32, 0u32);
                            if sift_dvd_check_stream(
                                hdr.cast(),
                                len as u32,
                                (*s).src_gen,
                                (*h).dv_gen,
                                &mut base_len,
                            )
                            .is_null()
                                && sift_dv_cov_check_stream(hdr.cast(), base_len, &mut ent_off)
                                    .is_null()
                            {
                                let ents = hdr
                                    .byte_add(ent_off as usize)
                                    .cast::<super::abi::CDvGranuleEntry>();
                                for i in 0..((*h).ndirty_granules as usize) {
                                    let e = &*ents.add(i);
                                    if e.granule_id >= phys && e.granule_id < phys + rlen {
                                        slice_ndead += u64::from(e.ndead);
                                    }
                                }
                                ok = true;
                            }
                        }
                    }
                }
                sift_pg_base::guard::free_opt(hdr);
                if !ok {
                    return false;
                }
                sum_ndead += slice_ndead;
            }
            covered += rlen;
        }
        covered == (*s).ngranules && seen_target && sum_ndead == u64::from((*s).ndead)
    }
}
pub(crate) struct SiftPreaggCdFoldedMatchesArgs {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) r: *const SiftDerivedRecord,
    pub(crate) s: *const SiftCompactLineageSrcC,
    pub(crate) src_gran_base: u32,
    pub(crate) start_g: u32,
    pub(crate) span: u32,
    pub(crate) folded_gs: *const c_void,
    pub(crate) att_bloom: u64,
    pub(crate) relevant_fold: bool,
    pub(crate) dv_aligned: bool,
}
pub(crate) unsafe fn sift_preagg_cd_folded_matches(
    SiftPreaggCdFoldedMatchesArgs {
        index,
        r,
        s,
        src_gran_base,
        start_g,
        span,
        folded_gs,
        att_bloom,
        relevant_fold,
        dv_aligned,
    }: SiftPreaggCdFoldedMatchesArgs,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_FOLDED_MATCHES);
    unsafe {
        if r.is_null() {
            return false;
        }
        let rr = &*r;
        let rlen = record_granule_span(rr);
        let phys_start = record_slice_offset(rr);
        let mut verdict: c_int = 0;
        pg_global::result(|| {
            sift_rs_preagg_cd_folded_header_check(SiftRsPreaggCdFoldedHeaderCheckArgs {
                payload_id: rr.link.derived_gen,
                rec_flags: rr.link.flags,
                rec_is_slice: record_is_slice(rr),
                logical_start: rr.granule,
                range_len: rlen,
                start_g,
                span,
                rec_dv_gen: rr.link.src_dv_gen,
                rec_ndead: rr.link.src_ndead,
                src_dv_gen: (*s).dv_gen,
                src_ndead: (*s).ndead,
                relevant_fold,
                dv_aligned,
                has_folded_gs: !folded_gs.is_null(),
                out_verdict: &mut verdict,
            })
        });
        if verdict >= 0 {
            return verdict != 0;
        }
        let applied_gs = if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
            let part = sift_part_open_desc(index, &rr.part, SIFT_DERIVED_PART_ID);
            let gs = sift_granule_state_read(index, part);
            if gs.is_null() {
                return false;
            }
            gs
        } else {
            ptr::null_mut()
        };
        let phys_base = phys_start + start_g.saturating_sub(rr.granule);
        let mut ok = true;
        for k in 0..span {
            let f = sift_granule_state_find(folded_gs.cast(), src_gran_base + start_g + k)
                .cast::<SiftGranuleStateC>();
            let a = if !applied_gs.is_null() {
                sift_granule_state_find(applied_gs.cast(), phys_base + k)
                    .cast::<SiftGranuleStateC>()
            } else {
                ptr::null()
            };
            let f_raw_has = !f.is_null() && ((*f).flags & SIFT_GSTATE_HAS_DELTA) != 0;
            let a_has = !a.is_null() && ((*a).flags & SIFT_GSTATE_HAS_DELTA) != 0;
            let (mut fh0, mut fh1, mut f_has) = (0u64, 0u64, false);
            if f_raw_has {
                if (*f).col_count > 0 {
                    f_has = sift_granule_state_project_digest(
                        folded_gs.cast(),
                        f.cast(),
                        att_bloom,
                        &mut fh0,
                        &mut fh1,
                    );
                } else {
                    ok = false;
                    break;
                }
            }
            pg_global::result(|| {
                sift_rs_preagg_cd_folded_gran_matches(SiftRsPreaggCdFoldedGranMatchesArgs {
                    f_has: f_has,
                    f_flags: if !f.is_null() { (*f).flags as u16 } else { 0 },
                    f_delta_cut: if !f.is_null() { (*f).delta_cut } else { 0 },
                    fh0: fh0,
                    fh1: fh1,
                    a_has: a_has,
                    a_flags: if !a.is_null() { (*a).flags as u16 } else { 0 },
                    a_delta_cut: if !a.is_null() { (*a).delta_cut } else { 0 },
                    ah0: if !a.is_null() { (*a).hash_lo } else { 0 },
                    ah1: if !a.is_null() { (*a).hash_hi } else { 0 },
                    out_ok: &mut ok,
                })
            });
            if !ok {
                break;
            }
        }
        sift_pg_base::guard::free_opt(applied_gs);
        ok
    }
}
pub(crate) unsafe fn sift_preagg_cd_load_part(
    base: *mut u8,
    plan: *const sift_abi::handles::Plan,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> *mut c_void {
    unsafe {
        sift_host_preagg_cd_load_part(base.cast(), plan, part_id, part_gen, ngranules, att_bloom)
    }
}
pub unsafe extern "C" fn sift_preagg_cd_prior_granule(
    base: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    tail: *const SiftPartTailView,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: *mut sift_abi::HostSnap,
    att_bloom: u64,
    inputs: *const sift_abi::PgBitmapset,
    store: *const SiftF2Store,
    applied: SiftPreaggCdDigestC,
) -> *mut SiftColDeltaPartMap {
    unsafe {
        sift_host_preagg_cd_prior_granule(SiftHostPreaggCdPriorGranuleArgs {
            base_rel: base,
            entry: entry.cast(),
            tail: tail.cast(),
            version,
            part_gen,
            ngranules,
            g,
            snap,
            att_bloom,
            inputs: inputs.cast(),
            store,
            applied,
        })
        .cast()
    }
}
pub(crate) unsafe fn read_derived_part_section(
    index: *mut sift_abi::HostRel,
    rec: *const SiftDerivedRecord,
    tag: u16,
    len_out: &mut u64,
) -> (*mut sift_pg_col::host::types::CSiftPart, *mut c_void) {
    unsafe {
        let part = sift_part_open_desc(index, &(*rec).part, SIFT_DERIVED_PART_ID);
        let data = sift_part_read_section(index, part, tag, len_out);
        (part, data)
    }
}
