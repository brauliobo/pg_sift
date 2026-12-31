use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
pub(crate) use crate::f2::preagg::common::sift_part_open_desc;
use crate::f2::preagg::common::{host_alloc_array, write_pod_and_tail};
use crate::f2::preagg::pdl::derived_run::sift_host_derived_seg_corrupt;
use crate::host::{sift_granule_state_read, sift_part_read_section};
use sift_abi::handles::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
mod check;
use super::super::derived_ledger_api::{
    record_granule_span, record_is_slice, record_slice_offset, sift_derived_lower, sift_derived_next_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::merge::SiftPreaggMergeDictsC;
use super::delta_merge::{sift_preagg_merge_parts, sift_preagg_section_open};
use super::{CPreaggMergePart, CPreaggSectionOpener};
use crate::c::sift_host_free;
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_GSTATE_HAS_DELTA};
use crate::f2::preagg::api::build_read::sift_part_dict_load;
use crate::f2::preagg::common::{
    MemoryContextDelete, SIFT_DICT_KIND_STR, SIFT_PREAGG_PART, bms_is_member, sift_col_delta_part_map_free,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_ID,
    SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV,
};
use crate::f2::preagg::derived_run::sift_host_derived_dv_gran_ndead;
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use crate::host::{
    host_alloc_bytes, sift_col_delta_gran_map, sift_dv_cov_check_stream, sift_dv_granule, sift_dvd_check_stream,
    sift_granule_state_find, sift_granule_state_project_digest, sift_part_section,
};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::shared::CSecInput;
pub(crate) use check::*;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_f2_preagg::cd_stamp::{
    CdDigest, CdFoldedHeaderCheckArgs, CdGranuleDelta, SIFT_GRANULE_STATE_MAGIC, SIFT_GRANULE_STATE_VERSION,
    SIFT_GSTATE_HDR_APPLIED, cd_folded_gran_matches, cd_folded_header_check, cd_states, legacy_cd_states,
};
use sift_f2_preagg::contrib_cd_abi_types::{SiftGranuleStateC, SiftGranuleStateHeaderC};
use sift_f2_wire::abi_structs_abi_types::CSiftCompactLineageSrc;
#[inline]
pub(crate) fn cd_equal(a: CdDigest, b: CdDigest) -> bool {
    a.h0 == b.h0 && a.h1 == b.h1
}
pub(crate) unsafe fn sift_preagg_cd_begin(cd_map: *const c_void, ng: u32) -> *mut CdDigest {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_BEGIN);
    if cd_map.is_null() {
        return ptr::null_mut();
    }
    unsafe { host_alloc_bytes((ng.max(1) as usize) * size_of::<CdDigest>(), true).cast::<CdDigest>() }
}
pub unsafe extern "C" fn sift_preagg_cd_granule_digest(
    gm: *const SiftColDeltaGranMap,
    att_bloom: u64,
    inputs: *const sift_abi::PgBitmapset,
    store: *const SiftF2Store,
) -> CdDigest {
    unsafe { super::exec_read::cd_granule_digest_exec(gm.cast(), att_bloom, inputs, store.cast()) }
}
/// Rebuilds a granule state section from the stamps of an older format, or returns `None` if they are invalid.
unsafe fn upgrade_legacy_stamps(raw: &[u8]) -> Option<*mut c_void> {
    let states = legacy_cd_states(raw)?;
    let header = SiftGranuleStateHeaderC {
        magic: SIFT_GRANULE_STATE_MAGIC,
        version: SIFT_GRANULE_STATE_VERSION,
        flags: SIFT_GSTATE_HDR_APPLIED,
        count: states.len() as u32,
        col_count: 0,
    };
    unsafe {
        let len = size_of::<SiftGranuleStateHeaderC>() + states.len() * size_of::<SiftGranuleStateC>();
        let sec = host_alloc_bytes(len, true);
        let out = write_pod_and_tail::<_, SiftGranuleStateC>(sec, &header, states.len());
        for (slot, state) in out.iter_mut().zip(states) {
            *slot = state;
        }
        Some(sec.cast())
    }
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
        let gs = sift_granule_state_read(&*index, part);
        if !gs.is_null() {
            return gs.cast();
        }
        let mut len = 0u64;
        let legacy =
            sift_part_read_section(index, part, sift_f2_wire::tags::SiftSectionTag::SecPreaggCdStamps as u16, &mut len);
        if legacy.is_null() {
            return ptr::null_mut();
        }
        let upgraded = upgrade_legacy_stamps(opt_slice(legacy.cast::<u8>(), len as usize));
        sift_host_free(legacy);
        let Some(upgraded) = upgraded else {
            sift_host_derived_seg_corrupt(
                index,
                (*part.cast::<super::abi::CPart>()).hdr().part_gen,
                c"The pre-aggregate column delta stamp section is invalid.".as_ptr(),
            )
        };
        upgraded.cast()
    }
}
pub unsafe fn sift_preagg_cd_slot(sec: *const c_void, slot: u32) -> CdDigest {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_SLOT);
    unsafe {
        let st = sift_granule_state_find(sec.cast(), slot).cast::<SiftGranuleStateC>();
        if st.is_null() || ((*st).flags & SIFT_GSTATE_HAS_DELTA) == 0 {
            return CdDigest::default();
        }
        let st = &*st;
        CdDigest { delta_cut: st.delta_cut, h0: st.hash_lo, h1: st.hash_hi }
    }
}
pub(crate) unsafe fn sift_preagg_cd_serialize(
    digests: *const CdDigest,
    dv: *const c_void,
    dv_gen: u64,
    dv_settled: bool,
    start: u32,
    ng: u32,
    has_delta: &mut bool,
    len: &mut u64,
) -> *mut c_void {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_SERIALIZE);
    unsafe {
        *len = 0;
        *has_delta = false;
        if ng == 0 || (digests.is_null() && dv.is_null()) {
            return ptr::null_mut();
        }
        let dv_ndead = if !dv.is_null() {
            let arr = host_alloc_array::<u32>(ng as usize, true);
            let arr_s = sift_pg_base::guard::opt_slice_mut(arr, (ng) as usize);
            for g in 0..ng {
                arr_s[g as usize] = sift_host_derived_dv_gran_ndead(dv, start + g);
            }
            arr
        } else {
            ptr::null_mut()
        };
        let entries = host_alloc_array::<SiftGranuleStateC>(ng as usize, true);
        let states = cd_states(
            ng,
            (!digests.is_null()).then(|| opt_slice(digests, ng as usize)),
            (!dv_ndead.is_null()).then(|| opt_slice(dv_ndead.cast_const(), ng as usize)),
            dv_gen,
            dv_settled,
        );
        let mut count = 0u32;
        for (slot, state) in opt_slice_mut(entries, ng as usize).iter_mut().zip(states) {
            *has_delta |= state.flags & SIFT_GSTATE_HAS_DELTA != 0;
            *slot = state;
            count += 1;
        }
        sift_pg_base::guard::free_opt(dv_ndead);
        let sec = if count > 0 {
            crate::host::sift_granule_state_serialize(entries.cast(), count, SIFT_GSTATE_HDR_APPLIED, len)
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
    s: *const CSiftCompactLineageSrc,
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
        let s_ref = &*s;
        let mut seen_target = s_ref.ndead == 0;
        let mut pos = sift_derived_lower(previous, s_ref.src_gen);
        let mut item = SiftDerivedRecord::default();
        while sift_derived_next_record(previous, s_ref.src_gen, &mut pos, &mut item) {
            let rlen = record_granule_span(&item);
            let phys = record_slice_offset(&item);
            let bad = SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_GRANULE_PAYLOAD;
            if item.link.derived_gen == 0
                || rlen == 0
                || item.granule != covered
                || (item.link.flags & bad) != 0
                || (item.link.flags & SIFT_DERIVED_BATCH_DV) == 0
                || item.link.src_dv_gen > s_ref.dv_gen
                || item.link.src_ndead > s_ref.ndead
            {
                return false;
            }
            if item.link.src_dv_gen == s_ref.dv_gen && item.link.src_ndead == s_ref.ndead {
                seen_target = true;
            }
            let part = sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID);
            if !sift_part_section(part, sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16).is_null() {
                let mut len = 0u64;
                let hdr =
                    sift_part_read_section(index, part, sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16, &mut len);
                let (mut slice_ndead, mut ok) = (0u64, false);
                if !hdr.is_null() {
                    let h = &*hdr.cast::<super::abi::CDvHeaderData>();
                    if len >= size_of::<super::abi::CDvHeaderData>() as u64
                        && len <= u64::from(u32::MAX)
                        && h.part_gen == s_ref.src_gen
                        && h.dv_gen != 0
                        && h.dv_gen <= s_ref.dv_gen
                        && (h.flags & 2u16) != 0
                        && (h.flags & 8u16) == 0
                        && u64::from(phys) + u64::from(rlen) <= u64::from(h.ngranules)
                    {
                        if phys == 0 && rlen == h.ngranules {
                            slice_ndead = h.ndead_total;
                            ok = true;
                        } else {
                            let (mut base_len, mut ent_off) = (0u32, 0u32);
                            if sift_dvd_check_stream(hdr.cast(), len as u32, s_ref.src_gen, h.dv_gen, &mut base_len)
                                .is_null()
                                && sift_dv_cov_check_stream(hdr.cast(), base_len, &mut ent_off).is_null()
                            {
                                let ents = hdr.byte_add(ent_off as usize).cast::<super::abi::CDvGranuleEntry>();
                                let ents_s = sift_pg_base::guard::opt_slice(ents, h.ndirty_granules as usize);
                                for i in 0..(h.ndirty_granules as usize) {
                                    let e = &ents_s[i];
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
        covered == s_ref.ngranules && seen_target && sum_ndead == u64::from(s_ref.ndead)
    }
}
pub(crate) unsafe fn sift_preagg_cd_folded_matches(
    index: *mut sift_abi::HostRel,
    r: *const SiftDerivedRecord,
    s: *const CSiftCompactLineageSrc,
    src_gran_base: u32,
    start_g: u32,
    span: u32,
    folded_gs: *const c_void,
    att_bloom: u64,
    relevant_fold: bool,
    dv_aligned: bool,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_FOLDED_MATCHES);
    unsafe {
        let s = &*s;
        if r.is_null() {
            return false;
        }
        let rr = &*r;
        let phys_start = record_slice_offset(rr);
        let verdict = cd_folded_header_check(CdFoldedHeaderCheckArgs {
            payload_id: rr.link.derived_gen,
            rec_flags: rr.link.flags,
            rec_is_slice: record_is_slice(rr),
            logical_start: rr.granule,
            range_len: record_granule_span(rr),
            start_g,
            span,
            rec_dv_gen: rr.link.src_dv_gen,
            rec_ndead: rr.link.src_ndead,
            src_dv_gen: s.dv_gen,
            src_ndead: s.ndead,
            relevant_fold,
            dv_aligned,
            has_folded_gs: !folded_gs.is_null(),
        });
        if let Some(matches) = verdict {
            return matches;
        }
        let applied_gs = if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
            let part = sift_part_open_desc(index, &rr.part, SIFT_DERIVED_PART_ID);
            let gs = sift_granule_state_read(&*index, part);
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
            let f = sift_granule_state_find(folded_gs.cast(), src_gran_base + start_g + k).cast::<SiftGranuleStateC>();
            let a = if !applied_gs.is_null() {
                sift_granule_state_find(applied_gs.cast(), phys_base + k).cast::<SiftGranuleStateC>()
            } else {
                ptr::null()
            };
            let has_delta = |st: &&SiftGranuleStateC| (st.flags & SIFT_GSTATE_HAS_DELTA) != 0;
            let mut folded = None;
            if let Some(state) = f.as_ref().filter(has_delta) {
                if state.col_count == 0 {
                    ok = false;
                    break;
                }
                let mut digest = CdDigest { delta_cut: state.delta_cut, ..CdDigest::default() };
                let (h0, h1) = (&mut digest.h0, &mut digest.h1);
                if sift_granule_state_project_digest(folded_gs.cast(), f.cast(), att_bloom, h0, h1) {
                    folded = Some(CdGranuleDelta { flags: state.flags, digest });
                }
            }
            let applied = a.as_ref().filter(has_delta).map(|state| CdGranuleDelta {
                flags: state.flags,
                digest: CdDigest { delta_cut: state.delta_cut, h0: state.hash_lo, h1: state.hash_hi },
            });
            ok = cd_folded_gran_matches(folded, applied);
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
    plan: *const sift_pg_sys::pg::Plan,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> *mut c_void {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_host_preagg_cd_load_part(
            base.cast(),
            plan.cast(),
            part_id,
            part_gen,
            ngranules,
            att_bloom,
        )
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
    applied: CdDigest,
) -> *mut SiftColDeltaPartMap {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_host_preagg_cd_prior_granule(
            base.cast(),
            entry.cast(),
            tail.cast(),
            version,
            part_gen,
            ngranules,
            g,
            snap,
            att_bloom,
            inputs.cast(),
            store,
            crate::f2::preagg::common::pod_cast(applied),
        )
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
