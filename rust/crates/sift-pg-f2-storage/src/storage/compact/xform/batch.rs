use crate::f2::consts::{SEC_COMPACT_LINEAGE, SEC_JOIN_SOURCE_GENS, SEC_TRANSFORM_CORRECTIONS, SEC_TRANSFORM_EVENT};
use crate::f2::storage::abi::base::{INVALID_BLOCK_NUMBER, SEC_COMPACT_SOURCE_GENS, SEC_GRANULE_SOURCE_GENS, pg_free};
use crate::f2::storage::abi::structs::{
    CSiftCompactLineageGran, CSiftCompactLineageSrc, CSiftTransformEvent, CSiftTransformEventView,
};
use crate::f2::storage::common::compact_visit;
use crate::f2::storage::common::{corrupt_err, oom_err};
use crate::f2::storage::compact::runner::xform_log_api::{with_open_part, with_scratch_mcxt};
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::compact::xform::ops::{
    CSiftCompactLineageView, c_src_to_rust, pg_dup_slice, rust_src_to_c, section_start, to_c_clng_hdr,
};
use crate::f2::storage::compact::xform::root_cache::CSiftTransformDirEntry;
use crate::guard::opt_slice;
use crate::host::HostBytes;
use core::cell::RefCell;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::digest::{
    CompactLineageGran, CompactLineageSrc, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_WHOLE_PARTS,
};
use sift_f2_compact::lineage_codec::{
    LineageBlobCheck, SourceGenMatch, lineage_gmap_is_concat, match_lineage_source_gens, validate_lineage_blob,
};
use sift_f2_compact::visit::CompactVisit;
use sift_f2_compact::xform_draft::build_legacy_lineage_fallback;
use sift_f2_compact::xform_wire::{
    CorrParseErr, EventParseErr, XformEvCache, parse_corr_bytes_layout, parse_event_bytes_layout,
};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static XFORM_EV_CACHE: RefCell<XformEvCache> = const { RefCell::new(XformEvCache::new()) };
}
use crate::f2::storage::abi::PartViewRef;
fn rel_loc_key(rel: &HostRel) -> [u32; 3] {
    let loc = rel.locator();
    [loc.spc_oid, loc.db_oid, loc.rel_number]
}
fn ev_cache_get_pg(loc: [u32; 3], gen_val: u64, header_blk: u32) -> Result<Option<CSiftTransformEventView>, SiftError> {
    XFORM_EV_CACHE.with(|c| {
        let cache = c.borrow();
        let Some(bytes) = cache.get(loc, gen_val, header_blk) else {
            return Ok(None);
        };
        let Some(mut copy) = pg_dup_slice(bytes)? else { return Ok(None) };
        let ev = parse_event(&mut copy)?;
        copy.leak();
        Ok(Some(ev))
    })
}
fn parse_event(slice: &mut [u8]) -> Result<CSiftTransformEventView, SiftError> {
    unsafe {
        compact_visit(CompactVisit::ParseEventBytes);
        let raw = slice.as_mut_ptr();
        let lay = parse_event_bytes_layout(slice).map_err(|e| {
            let msg = match e {
                EventParseErr::Truncated => "The transformation event section is truncated.",
                EventParseErr::InvalidHeader => "The transformation event header is invalid.",
                EventParseErr::InvalidV1DigestCount => "The transformation event header has invalid v1 digest count.",
                EventParseErr::LengthMismatch => "The transformation event byte length does not match.",
                EventParseErr::ChecksumMismatch => "The transformation event checksum does not match.",
                EventParseErr::PayloadSizeMismatch => "The transformation event payload size does not match counts.",
                EventParseErr::DictOutOfRange => "The transformation event dictionary remap is out of range.",
                EventParseErr::ColDigestOutOfRange => "The transformation event column digest slice is out of range.",
            };
            corrupt_err(msg)
        })?;
        {
            let mut hdr = CSiftTransformEvent::default();
            sift_pg_base::guard::copy_opt(raw, ptr::addr_of_mut!(hdr).cast::<u8>(), 80);
            Ok(CSiftTransformEventView {
                hdr,
                srcs: section_start(slice, lay.srcs_off, lay.nsrc).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                outs: section_start(slice, lay.outs_off, lay.nout).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                runs: section_start(slice, lay.runs_off, lay.nruns).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                states: section_start(slice, lay.states_off, lay.nstates)
                    .map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                dicts: section_start(slice, lay.dicts_off, lay.ndicts).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                codes: section_start(slice, lay.codes_off, lay.ncodes).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                col_digests: section_start(slice, lay.col_digests_off, lay.ncol_digests)
                    .map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                ncol_digests: lay.ncol_digests,
                _pad0: 0,
                backing: raw.cast(),
                corrs: ptr::null(),
                corr_payload: ptr::null(),
                corr_payload_bytes: 0,
                _pad1: 0,
                corr_backing: ptr::null_mut(),
            })
        }
    }
}
fn parse_corr_into_view(slice: &mut [u8], out: &mut CSiftTransformEventView) -> Result<(), SiftError> {
    compact_visit(CompactVisit::ParseCorrBytes);
    let raw = slice.as_mut_ptr();
    let expect_nc = out.hdr.ncorrections;
    let lay = parse_corr_bytes_layout(slice, expect_nc).map_err(|e| {
        let msg = match e {
            CorrParseErr::Truncated => "The transformation corrections section is truncated.",
            CorrParseErr::InvalidHeader => "The transformation corrections header is invalid.",
            CorrParseErr::InvalidLength => "The transformation corrections section length is invalid.",
            CorrParseErr::PayloadOutOfRange => "The transformation correction payload is out of range.",
        };
        corrupt_err(msg)
    })?;
    out.corrs = if lay.ncorrections > 0 { slice[lay.corrs_off..].as_ptr().cast() } else { ptr::null() };
    out.corr_payload = if lay.payload_bytes > 0 { slice[lay.payload_off..].as_ptr() } else { ptr::null() };
    out.corr_payload_bytes = lay.payload_bytes;
    out.corr_backing = raw.cast();
    Ok(())
}
pub(crate) fn sift_rs_xform_read_event_full(
    rel: &HostRel,
    de: &CSiftTransformDirEntry,
    load_corrs: bool,
) -> Result<Option<CSiftTransformEventView>, SiftError> {
    if de.header_blk == INVALID_BLOCK_NUMBER {
        return Ok(None);
    }
    let loc = rel_loc_key(rel);
    if !load_corrs && let Some(view) = ev_cache_get_pg(loc, de.event_gen, de.header_blk)? {
        return Ok(Some(view));
    }
    with_scratch_mcxt(c"sift transform event part", |caller| {
        with_open_part(rel, de.header_blk, de.event_gen, |part| {
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(caller.as_ptr()) };
            let read = |tag, name: &str| {
                part.section(tag)
                    .ok_or_else(|| corrupt_err(format!("The transformation event part is missing {name}.")))?
                    .read(rel)
                    .map(HostBytes::into_raw)
            };
            let bytes = unsafe { &mut *read(SEC_TRANSFORM_EVENT, "SEC_TRANSFORM_EVENT")? };
            let mut view = parse_event(bytes)?;
            XFORM_EV_CACHE.with(|c| c.borrow_mut().put(loc, de.event_gen, de.header_blk, bytes));
            if load_corrs && view.hdr.ncorrections > 0 {
                let corrections = unsafe { &mut *read(SEC_TRANSFORM_CORRECTIONS, "SEC_TRANSFORM_CORRECTIONS")? };
                parse_corr_into_view(corrections, &mut view)?;
            }
            Ok(Some(view))
        })
    })
}
pub(crate) fn sift_rs_xform_read_cached_part_ev(
    rel: &HostRel,
    part_gen: u64,
    header_blk: u32,
) -> Result<Option<CSiftTransformEventView>, SiftError> {
    if header_blk == INVALID_BLOCK_NUMBER {
        return Ok(None);
    }
    ev_cache_get_pg(rel_loc_key(rel), part_gen, header_blk)
}
pub(crate) fn sift_rs_xform_read_part_ev(
    rel: &HostRel,
    part: PartViewRef<'_>,
) -> Result<Option<CSiftTransformEventView>, SiftError> {
    let Some(section) = part.section(SEC_TRANSFORM_EVENT) else { return Ok(None) };
    let (pgen, hblk) = (part.part_gen(), part.header_blk());
    let loc = rel_loc_key(rel);
    if let Some(view) = ev_cache_get_pg(loc, pgen, hblk)? {
        return Ok(Some(view));
    }
    let bytes = unsafe { &mut *section.read(rel)?.into_raw() };
    let view = parse_event(bytes)?;
    XFORM_EV_CACHE.with(|c| c.borrow_mut().put(loc, pgen, hblk, bytes));
    Ok(Some(view))
}
pub unsafe fn sift_transform_draft_free(dr: &mut CSiftTransformDraft) {
    unsafe {
        for p in [
            dr.srcs.cast::<core::ffi::c_void>(),
            dr.outs.cast(),
            dr.runs.cast(),
            dr.states.cast(),
            dr.dicts.cast(),
            dr.codes.cast(),
            dr.col_digests.cast(),
            dr.corrs.cast(),
            dr.corr_payload.cast(),
        ] {
            if !p.is_null() {
                pg_free(p);
            }
        }
        *dr = FromZeros::new_zeroed();
    }
}
pub unsafe fn sift_transform_event_free(vr: &mut CSiftTransformEventView) {
    unsafe {
        if !vr.backing.is_null() {
            pg_free(vr.backing);
        }
        if !vr.corr_backing.is_null() {
            pg_free(vr.corr_backing);
        }
        *vr = FromZeros::new_zeroed();
    }
}
fn source_generations(bytes: &[u8]) -> Result<&[u64], SiftError> {
    // Every bit pattern is a valid u64. The section must contain only whole, aligned values.
    match unsafe { bytes.align_to::<u64>() } {
        ([], generations, []) if generations.len() <= i32::MAX as usize => Ok(generations),
        _ => Err(corrupt_err("The joined part has an invalid source generation section.")),
    }
}
pub(crate) unsafe fn sift_rs_lineage_read_part_sections(
    rel: &HostRel,
    part: PartViewRef<'_>,
    out: &mut CSiftCompactLineageView,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *ok_out = false;
        let (part_ng, part_nrows) = (part.ngranules(), part.nrows());
        if let Some(section) = part.section(SEC_COMPACT_LINEAGE) {
            let blob = section.read(rel)?.into_raw();
            let bslice = &*blob;
            match validate_lineage_blob(bslice) {
                LineageBlobCheck::Unrecognized => return Ok(()),
                LineageBlobCheck::Truncated => {
                    return Err(corrupt_err("The compaction lineage section is truncated."));
                }
                LineageBlobCheck::InvalidLength => {
                    return Err(corrupt_err("The compaction lineage section has invalid length."));
                }
                LineageBlobCheck::DictOutOfRange => {
                    return Err(corrupt_err("The compaction lineage dictionary remap is out of range."));
                }
                LineageBlobCheck::Valid { hdr, sources_off, grans_off, dicts_off, codes_off } => {
                    let mut view = CSiftCompactLineageView {
                        hdr: to_c_clng_hdr(hdr),
                        sources: section_start(bslice, sources_off, hdr.nsources)
                            .map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                        grans: section_start(bslice, grans_off, hdr.ngranules)
                            .map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                        dicts: section_start(bslice, dicts_off, hdr.ndicts)
                            .map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                        codes: section_start(bslice, codes_off, hdr.ncodes)
                            .map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
                        gran_att_bloom: ptr::null(),
                        event_folded_gs: ptr::null_mut(),
                        backing: blob.cast(),
                        legacy_join: false,
                        _pad: [0; 7],
                    };
                    if (view.hdr.flags & (SIFT_CLNG_GRANULE_CONCAT | SIFT_CLNG_GRANULE_MAP)) == 0
                        && (view.hdr.flags & SIFT_CLNG_WHOLE_PARTS) != 0
                    {
                        if let Some(gptr) = part.section(SEC_GRANULE_SOURCE_GENS).map(|s| s.read(rel)).transpose()?
                            && gptr.len() == view.hdr.nsources as usize * 8
                        {
                            let c_srcs = opt_slice(view.sources, view.hdr.nsources as usize);
                            let ggens = source_generations(&*gptr)?;
                            let r_srcs: Vec<CompactLineageSrc> = c_srcs.iter().map(c_src_to_rust).collect();
                            match match_lineage_source_gens(&r_srcs, ggens, part_ng) {
                                SourceGenMatch::None => {}
                                SourceGenMatch::Concat => view.hdr.flags |= SIFT_CLNG_GRANULE_CONCAT,
                                SourceGenMatch::GranuleMap(gmap) => {
                                    let c_gmap: Vec<CSiftCompactLineageGran> = gmap
                                        .iter()
                                        .map(|g| CSiftCompactLineageGran {
                                            src_idx: g.src_idx,
                                            src_granule: g.src_granule,
                                            flags: g.flags,
                                            reserved: g.reserved,
                                        })
                                        .collect();
                                    view.grans = pg_dup_slice(&c_gmap)?
                                        .map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
                                    view.hdr.ngranules = c_gmap.len() as u32;
                                    view.hdr.flags |= SIFT_CLNG_GRANULE_MAP;
                                }
                            }
                        }
                    }
                    if (view.hdr.flags & SIFT_CLNG_GRANULE_CONCAT) == 0 && !view.grans.is_null() {
                        let (c_srcs, c_grans) = (
                            opt_slice(view.sources, view.hdr.nsources as usize),
                            opt_slice(view.grans, view.hdr.ngranules as usize),
                        );
                        let r_srcs: Vec<CompactLineageSrc> = c_srcs
                            .iter()
                            .map(|s| CompactLineageSrc { ngranules: s.ngranules, ..Default::default() })
                            .collect();
                        let r_grans: Vec<CompactLineageGran> = c_grans
                            .iter()
                            .map(|g| CompactLineageGran {
                                src_idx: g.src_idx,
                                src_granule: g.src_granule,
                                flags: g.flags,
                                reserved: g.reserved,
                            })
                            .collect();
                        if lineage_gmap_is_concat(view.hdr.flags, &r_srcs, &r_grans) {
                            view.hdr.flags |= SIFT_CLNG_GRANULE_CONCAT;
                        }
                    }
                    *out = view;
                    *ok_out = true;
                    return Ok(());
                }
            }
        }
        let Some((tag, section)) = [SEC_JOIN_SOURCE_GENS, SEC_GRANULE_SOURCE_GENS, SEC_COMPACT_SOURCE_GENS]
            .into_iter()
            .find_map(|tag| part.section(tag).map(|s| (tag, s)))
        else {
            return Ok(());
        };
        let joined = tag == SEC_JOIN_SOURCE_GENS;
        let gran_concat = tag != SEC_COMPACT_SOURCE_GENS;
        let gptr = section.read(rel)?;
        let gens = source_generations(&*gptr)?;
        if gens.is_empty() {
            return Ok(());
        }
        let (hdr, srcs) = build_legacy_lineage_fallback(gens, joined, gran_concat, part_nrows);
        let c_srcs: Vec<CSiftCompactLineageSrc> = srcs.iter().map(rust_src_to_c).collect();
        let sptr = pg_dup_slice(&c_srcs)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
        if !c_srcs.is_empty() && sptr.is_null() {
            return Err(oom_err());
        }
        *out = CSiftCompactLineageView {
            hdr: to_c_clng_hdr(hdr),
            sources: sptr,
            grans: ptr::null(),
            dicts: ptr::null(),
            codes: ptr::null(),
            gran_att_bloom: ptr::null(),
            event_folded_gs: ptr::null_mut(),
            backing: sptr.cast(),
            legacy_join: joined,
            _pad: [0; 7],
        };
        *ok_out = true;
        Ok(())
    }
}
