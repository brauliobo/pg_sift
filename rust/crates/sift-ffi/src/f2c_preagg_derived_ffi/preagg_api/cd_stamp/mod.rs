//! Direct Rust orchestration replacing `src/col/f2/preagg/cd_stamp.c`.

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_seg_corrupt;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
unsafe fn sift_host_preagg_cd_load_part(
    base_rel: *mut c_void,
    plan: *const c_void,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> *mut c_void {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_cd_load_part(
            base_rel,
            plan.cast(),
            part_id,
            part_gen,
            ngranules,
            att_bloom,
        )
    }
}
#[inline]
unsafe fn sift_host_preagg_cd_prior_granule(
    base_rel: *mut c_void,
    entry: *const c_void,
    tail: *const c_void,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: *mut c_void,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const c_void,
    applied: SiftPreaggCdDigestC,
) -> *mut c_void {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_cd_prior_granule(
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
            crate::f2c_preagg_derived_ffi::pod_cast(applied),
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
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_cd_part_dv_deser(
            hdr,
            len,
            src_gen,
            src_dv_gen,
            dir.cast(),
            ng,
        ))
        .cast()
    }
}
use crate::f2d_storage_ffi::trampolines_api::sift_granule_state_read;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;

#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const crate::f2_derived_compact_ffi::SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
unsafe fn sift_granule_state_serialize(
    entries: *const SiftGranuleStateC,
    count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        crate::f2d_storage_ffi::trampolines_api::sift_granule_state_serialize(
            entries.cast(),
            count,
            hdr_flags,
            len_out,
        )
    }
}
mod check;
use crate::f2_part_l0_ffi::delvec_l0_wire::sift_dv_cov_check_stream;
use crate::f2_part_l0_ffi::delvec_l0_wire::sift_dvd_check_stream;
use crate::f2c_preagg_derived_ffi::derived_host_ops::sift_host_derived_dv_gran_ndead;
use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
pub use check::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;
const SIFT_DERIVED_BATCH_CD: u32 = 4096;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2d_storage_ffi::part_granule_state_ffi::{
    sift_granule_state_find, sift_granule_state_project_digest,
};
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_gran_map;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use super::super::derived_ledger_api::{
    record_granule_span, record_is_slice, record_slice_offset, sift_derived_lower,
    sift_derived_next_record,
};
use super::super::preagg_contrib_cd_ffi::{
    SiftGranuleStateC, SiftPreaggCdDigestC, sift_rs_preagg_cd_build_entries,
    sift_rs_preagg_cd_folded_gran_matches, sift_rs_preagg_cd_folded_header_check,
    sift_rs_preagg_cd_upgrade_legacy, sift_rs_preagg_same_dictionary,
    sift_rs_preagg_sorted_u16_subset,
};
use super::super::preagg_distinct::SiftDictEnc;
use super::super::preagg_merge_ffi::{SiftCompactLineageSrcC, SiftPreaggMergeDictsC};
use super::super::preagg_ops::SiftPartDictC;
use super::delta_merge::{sift_preagg_merge_parts, sift_preagg_section_open};
use super::{CPreaggMergePart, CPreaggSectionOpener};

const SIFT_DERIVED_PART_ID: u32 = 1;
const SIFT_DERIVED_GRANULE_LINKS: u8 = 3;
const SIFT_DERIVED_BASE_DICT_REF: u32 = 1u32 << 3;
const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1u32 << 4;
const SIFT_DERIVED_SRC_PATCHED: u32 = 32;
const SIFT_DERIVED_UNSETTLED_DV: u32 = 64;
const SIFT_DERIVED_BATCH_DV: u32 = 256;
const SIFT_GSTATE_HAS_DELTA: u32 = 2;
const SIFT_GSTATE_HDR_APPLIED: u16 = 1u16 << 1;
const SIFT_DICT_KIND_STR: c_int = 0;
const SIFT_PREAGG_PART: c_int = 0;

unsafe extern "C" {

    fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void;
    fn MemoryContextDelete(cx: *mut c_void);

    fn sift_part_dict_load(
        rel: *mut c_void,
        part: *const c_void,
        leaf: c_int,
        kind: c_int,
    ) -> *const SiftPartDictC;

    fn sift_col_delta_part_map_free(map: *mut c_void);

    fn bms_next_member(a: *const c_void, prevbit: c_int) -> c_int;
    fn bms_is_member(x: c_int, a: *const c_void) -> bool;

}

#[inline]
pub(crate) fn cd_equal(a: SiftPreaggCdDigestC, b: SiftPreaggCdDigestC) -> bool {
    a.delta_cut == b.delta_cut && a.h0 == b.h0 && a.h1 == b.h1
}

/// Allocates per-granule CD digest array (`sift_preagg_cd_begin`).
///
/// # Safety
/// `cd_map` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_begin(
    cd_map: *const c_void,
    ng: u32,
) -> *mut SiftPreaggCdDigestC {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_CD_BEGIN);
    if cd_map.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates in current PG MemoryContext.
    unsafe {
        host_alloc_bytes(
            (ng.max(1) as usize) * size_of::<SiftPreaggCdDigestC>(),
            true,
        )
        .cast::<SiftPreaggCdDigestC>()
    }
}

/// Computes CD digest for one granule (`sift_preagg_cd_granule_digest`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_granule_digest(
    gm: *const c_void,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const c_void,
) -> SiftPreaggCdDigestC {
    // SAFETY: delegates to Rust `exec_read::cd_granule_digest_exec`.
    unsafe { super::exec_read::cd_granule_digest_exec(gm.cast(), att_bloom, inputs, store.cast()) }
}

/// Reads CD granule state section for `record` (`sift_preagg_cd_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_read(
    index: *mut c_void,
    record: *const SiftDerivedRecord,
    part: *const c_void,
) -> *mut c_void {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_CD_READ);
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if record.is_null() || ((*record).link.flags & SIFT_DERIVED_BATCH_CD) == 0 {
            return ptr::null_mut();
        }
        let gs = sift_granule_state_read(index, part);
        if !gs.is_null() {
            return gs;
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
        let mut upgraded: *mut c_void = ptr::null_mut();
        let mut ok = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_cd_upgrade_legacy(legacy.cast(), len, &mut upgraded, &mut ok, eb)
        });
        sift_host_free(legacy);
        if !ok {
            sift_host_derived_seg_corrupt(
                index,
                (*part.cast::<super::abi::CPart>()).hdr.part_gen,
                c"The pre-aggregate column delta stamp section is invalid.".as_ptr(),
            );
        }
        upgraded
    }
}

/// Extracts applied CD digest for `slot` (`sift_preagg_cd_slot`).
///
/// # Safety
/// `sec` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_slot(sec: *const c_void, slot: u32) -> SiftPreaggCdDigestC {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(crate::f2c_preagg_derived_ffi::F2C_PV_CD_SLOT);
    // SAFETY: `sift_granule_state_find` handles null `sec`.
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

/// Serializes CD + DV granule state section (`sift_preagg_cd_serialize`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_serialize(
    digests: *const SiftPreaggCdDigestC,
    dv: *const c_void,
    dv_gen: u64,
    dv_settled: bool,
    start: u32,
    ng: u32,
    has_delta: *mut bool,
    len: *mut u64,
) -> *mut c_void {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CD_SERIALIZE,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        *len = 0;
        if !has_delta.is_null() {
            *has_delta = false;
        }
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_cd_build_entries(
                digests, dv_ndead, dv_gen, dv_settled, ng, entries, &mut count, has_delta, eb,
            )
        });
        if !dv_ndead.is_null() {
            sift_host_free(dv_ndead.cast());
        }
        let sec = if count > 0 {
            sift_granule_state_serialize(entries, count, SIFT_GSTATE_HDR_APPLIED, len)
        } else {
            ptr::null_mut()
        };
        sift_host_free(entries.cast());
        sec
    }
}

/// Checks if all prior derived records for `s` align with `s`'s DV state (`sift_preagg_dv_source_aligned`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dv_source_aligned(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    s: *const SiftCompactLineageSrcC,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if previous.is_null()
            || s.is_null()
            || (*s).ngranules == 0
            || (*previous).header.link_mode != SIFT_DERIVED_GRANULE_LINKS
        {
            return false;
        }
        let mut covered = 0u32;
        let mut sum_ndead = 0u64;
        let mut seen_target = (*s).ndead == 0;
        let mut pos = sift_derived_lower(previous, (*s).src_gen);
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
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
                let mut slice_ndead = 0u64;
                let mut ok = false;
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
                            let mut base_len = 0u32;
                            let mut ent_off = 0u32;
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
                                    .cast::<u8>()
                                    .add(ent_off as usize)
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
                if !hdr.is_null() {
                    sift_host_free(hdr);
                }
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

/// Checks if a prior derived record matches folded compaction CD/DV state (`sift_preagg_cd_folded_matches`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_folded_matches(
    index: *mut c_void,
    r: *const SiftDerivedRecord,
    s: *const SiftCompactLineageSrcC,
    src_gran_base: u32,
    start_g: u32,
    span: u32,
    folded_gs: *const c_void,
    att_bloom: u64,
    relevant_fold: bool,
    dv_aligned: bool,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_FOLDED_MATCHES,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if r.is_null() {
            return false;
        }
        let rr = &*r;
        let rlen = record_granule_span(rr);
        let phys_start = record_slice_offset(rr);
        let mut verdict: c_int = 0;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_cd_folded_header_check(
                rr.link.derived_gen,
                rr.link.flags,
                record_is_slice(rr),
                rr.granule,
                rlen,
                start_g,
                span,
                rr.link.src_dv_gen,
                rr.link.src_ndead,
                (*s).dv_gen,
                (*s).ndead,
                relevant_fold,
                dv_aligned,
                !folded_gs.is_null(),
                &mut verdict,
                eb,
            )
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
            let mut fh0 = 0u64;
            let mut fh1 = 0u64;
            let mut f_has = false;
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
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_cd_folded_gran_matches(
                    f_has,
                    if !f.is_null() { (*f).flags as u16 } else { 0 },
                    if !f.is_null() { (*f).delta_cut } else { 0 },
                    fh0,
                    fh1,
                    a_has,
                    if !a.is_null() { (*a).flags as u16 } else { 0 },
                    if !a.is_null() { (*a).delta_cut } else { 0 },
                    if !a.is_null() { (*a).hash_lo } else { 0 },
                    if !a.is_null() { (*a).hash_hi } else { 0 },
                    &mut ok,
                    eb,
                )
            });
            if !ok {
                break;
            }
        }
        if !applied_gs.is_null() {
            sift_host_free(applied_gs);
        }
        ok
    }
}

/// Loads pruned column-delta part map (`sift_preagg_cd_load_part`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_load_part(
    base: *mut c_void,
    plan: *const c_void,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> *mut c_void {
    // SAFETY: delegates to PG leaf.
    unsafe { sift_host_preagg_cd_load_part(base, plan, part_id, part_gen, ngranules, att_bloom) }
}

/// Loads prior granule col-delta map at `applied.delta_cut` (`sift_preagg_cd_prior_granule`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_prior_granule(
    base: *mut c_void,
    entry: *const c_void,
    tail: *const c_void,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: *mut c_void,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const c_void,
    applied: SiftPreaggCdDigestC,
) -> *mut c_void {
    // SAFETY: delegates to PG leaf.
    unsafe {
        sift_host_preagg_cd_prior_granule(
            base, entry, tail, version, part_gen, ngranules, g, snap, att_bloom, inputs, store,
            applied,
        )
    }
}

/// Applies col-delta patches to `SiftRowBuf` (`sift_preagg_cd_apply_rowbuf`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_apply_rowbuf(
    rb: *mut c_void,
    store: *const c_void,
    gm: *const c_void,
    want: *const bool,
    nrows: u32,
) -> bool {
    // SAFETY: delegates to Rust `exec_read::cd_apply_rowbuf_exec`.
    unsafe {
        super::exec_read::cd_apply_rowbuf_exec(rb.cast(), store.cast(), gm.cast(), want, nrows)
    }
}

/// Opens `rec`'s derived part and reads `tag` section bytes.
pub(crate) unsafe fn read_derived_part_section(
    index: *mut c_void,
    rec: *const SiftDerivedRecord,
    tag: u16,
    len_out: &mut u64,
) -> (*mut c_void, *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let part = sift_part_open_desc(index, &(*rec).part, SIFT_DERIVED_PART_ID);
        let data = sift_part_read_section(index, part, tag, len_out);
        (part, data)
    }
}
