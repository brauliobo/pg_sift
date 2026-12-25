//! FFI bridge for full `lineage.c`, `transform_log.c` event reading, and
//! `transform_draft.c` draft-free / inline-collection operations.

use crate::f2d_storage_ffi::compact_visit;
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_f2_compact::visit::CompactVisit;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_compact::digest::{
    CompactLineageGran, CompactLineageSrc, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP,
    SIFT_CLNG_WHOLE_PARTS,
};
use sift_f2_compact::lineage_codec::{
    LineageBlobCheck, SourceGenMatch, lineage_gmap_is_concat, match_lineage_source_gens,
    validate_lineage_blob,
};
use sift_f2_compact::xform_draft_ops::build_legacy_lineage_fallback;
use sift_f2_compact::xform_wire::{
    CorrParseErr, EventParseErr, XformEvCache, parse_corr_bytes_layout, parse_event_bytes_layout,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{
    CRelFileLocator, INVALID_BLOCK_NUMBER, SEC_COMPACT_SOURCE_GENS, SEC_GRANULE_SOURCE_GENS,
    pg_alloc, pg_free, sift_f2d_mcxt_switch, sift_f2d_part_section, sift_f2d_rel_locator,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactLineageGran, CSiftCompactLineageSrc, CSiftPart, CSiftTransformEvent,
    CSiftTransformEventView,
};
use crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::{
    open_part_try, read_sec_raw_try, with_scratch_mcxt,
};
use crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft;
use crate::f2d_storage_ffi::xform_ops_ffi::{
    CSiftCompactLineageView, c_src_to_rust, opt_off_ptr, pg_dup_slice, rust_src_to_c, to_c_clng_hdr,
};
use crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftTransformDirEntry;
use crate::f2d_storage_ffi::{corrupt_err, invalid_err, oom_err};
use crate::ffi_guard;
use crate::guard::opt_slice;

const SEC_JOIN_SOURCE_GENS: u16 = SiftSectionTag::SecJoinSourceGens as u16;
const SEC_COMPACT_LINEAGE: u16 = SiftSectionTag::SecCompactLineage as u16;
const SEC_TRANSFORM_EVENT: u16 = SiftSectionTag::SecTransformEvent as u16;
const SEC_TRANSFORM_CORRECTIONS: u16 = SiftSectionTag::SecTransformCorrections as u16;

thread_local! {
    static XFORM_EV_CACHE: RefCell<XformEvCache> = const { RefCell::new(XformEvCache::new()) };
}

fn read_sec_try(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
) -> Result<(*mut c_void, u64), SiftError> {
    read_sec_raw_try(rel, part, tag)
}

fn rel_loc_key(rel: *mut c_void) -> [u32; 3] {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `rel->rd_locator`.
    unsafe { sift_f2d_rel_locator(rel, &mut loc) };
    [loc.spc_oid, loc.db_oid, loc.rel_number]
}

fn ev_cache_get_pg(
    loc: [u32; 3],
    gen_val: u64,
    header_blk: u32,
) -> Result<(*mut u8, u64), SiftError> {
    XFORM_EV_CACHE.with(|c| {
        let cache = c.borrow();
        let Some(bytes) = cache.get(loc, gen_val, header_blk) else {
            return Ok((ptr::null_mut(), 0));
        };
        // SAFETY: allocates copy in caller's PG MemoryContext.
        let p = unsafe { pg_dup_slice(bytes)? };
        Ok((p, bytes.len() as u64))
    })
}

fn parse_event_into_view(
    raw: *mut u8,
    len: u64,
    out: *mut CSiftTransformEventView,
) -> Result<(), SiftError> {
    compact_visit(CompactVisit::ParseEventBytes);
    // SAFETY: `raw` holds `len` bytes.
    let slice = unsafe { opt_slice(raw, len as usize) };
    let lay = parse_event_bytes_layout(slice).map_err(|e| {
        let msg = match e {
            EventParseErr::Truncated => "The transformation event section is truncated.",
            EventParseErr::InvalidHeader => "The transformation event header is invalid.",
            EventParseErr::InvalidV1DigestCount => {
                "The transformation event header has invalid v1 digest count."
            }
            EventParseErr::LengthMismatch => "The transformation event byte length does not match.",
            EventParseErr::ChecksumMismatch => "The transformation event checksum does not match.",
            EventParseErr::PayloadSizeMismatch => {
                "The transformation event payload size does not match counts."
            }
            EventParseErr::DictOutOfRange => {
                "The transformation event dictionary remap is out of range."
            }
            EventParseErr::ColDigestOutOfRange => {
                "The transformation event column digest slice is out of range."
            }
        };
        corrupt_err(msg)
    })?;
    // SAFETY: `slice` validated by `parse_event_bytes_layout`; offsets are in bounds.
    unsafe {
        let mut hdr: CSiftTransformEvent = core::mem::zeroed();
        ptr::copy_nonoverlapping(raw, ptr::addr_of_mut!(hdr).cast::<u8>(), 80);
        *out = CSiftTransformEventView {
            hdr,
            srcs: opt_off_ptr(raw, lay.srcs_off, lay.nsrc),
            outs: opt_off_ptr(raw, lay.outs_off, lay.nout),
            runs: opt_off_ptr(raw, lay.runs_off, lay.nruns),
            states: opt_off_ptr(raw, lay.states_off, lay.nstates),
            dicts: opt_off_ptr(raw, lay.dicts_off, lay.ndicts),
            codes: opt_off_ptr(raw, lay.codes_off, lay.ncodes),
            col_digests: opt_off_ptr(raw, lay.col_digests_off, lay.ncol_digests),
            ncol_digests: lay.ncol_digests,
            _pad0: 0,
            backing: raw.cast(),
            corrs: ptr::null(),
            corr_payload: ptr::null(),
            corr_payload_bytes: 0,
            _pad1: 0,
            corr_backing: ptr::null_mut(),
        };
    }
    Ok(())
}

fn parse_corr_into_view(
    raw: *mut u8,
    len: u64,
    out: *mut CSiftTransformEventView,
) -> Result<(), SiftError> {
    compact_visit(CompactVisit::ParseCorrBytes);
    // SAFETY: `raw` holds `len` bytes; `out` non-null.
    let slice = unsafe { opt_slice(raw, len as usize) };
    // SAFETY: `out` non-null.
    let expect_nc = unsafe { (*out).hdr.ncorrections };
    let lay = parse_corr_bytes_layout(slice, expect_nc).map_err(|e| {
        let msg = match e {
            CorrParseErr::Truncated => "The transformation corrections section is truncated.",
            CorrParseErr::InvalidHeader => "The transformation corrections header is invalid.",
            CorrParseErr::InvalidLength => {
                "The transformation corrections section length is invalid."
            }
            CorrParseErr::PayloadOutOfRange => {
                "The transformation correction payload is out of range."
            }
        };
        corrupt_err(msg)
    })?;
    // SAFETY: `out` is non-null; offsets validated in `raw`.
    unsafe {
        (*out).corrs = if lay.ncorrections > 0 {
            raw.add(lay.corrs_off).cast()
        } else {
            ptr::null()
        };
        (*out).corr_payload = if lay.payload_bytes > 0 {
            raw.add(lay.payload_off)
        } else {
            ptr::null()
        };
        (*out).corr_payload_bytes = lay.payload_bytes;
        (*out).corr_backing = raw.cast();
    }
    Ok(())
}

fn read_event_section_kept(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    name: &str,
    cx: *mut HostMemCtx,
) -> Result<(*mut u8, u64), SiftError> {
    // SAFETY: switches to `cx` so `sift_f2d_part_read_sec_try` allocates into caller context.
    let prev = unsafe { sift_f2d_mcxt_switch(cx) };
    let res = read_sec_try(rel, part, tag);
    // SAFETY: restores previous MemoryContext.
    unsafe { sift_f2d_mcxt_switch(prev) };
    let (raw, len) = res?;
    if raw.is_null() {
        return Err(corrupt_err(format!(
            "The transformation event part is missing {name}."
        )));
    }
    Ok((raw.cast(), len))
}

unsafe fn init_ev_outputs(
    out: *mut CSiftTransformEventView,
    ok_out: *mut bool,
    msg: &'static str,
) -> Result<(), SiftError> {
    if out.is_null() || ok_out.is_null() {
        return Err(invalid_err(msg));
    }
    // SAFETY: validated non-null output pointers.
    unsafe {
        *out = core::mem::zeroed();
        *ok_out = false;
    }
    Ok(())
}

/// Complete `sift_transform_read_event` (`transform_log.c`).
///
/// # Safety
/// `e` may be null; `out` and `ok_out` must be writable.
pub(crate) unsafe extern "C" fn sift_rs_xform_read_event_full(
    rel: *mut c_void,
    e: *const CSiftTransformDirEntry,
    load_corrs: bool,
    out: *mut CSiftTransformEventView,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validates and zero-initializes outputs.
        unsafe { init_ev_outputs(out, ok_out, "null read_event_full arg")? };
        if e.is_null() {
            return Ok(());
        }
        // SAFETY: `e` is non-null.
        let de = unsafe { *e };
        if de.header_blk == INVALID_BLOCK_NUMBER {
            return Ok(());
        }
        let loc = rel_loc_key(rel);
        if !load_corrs {
            let (raw, len) = ev_cache_get_pg(loc, de.event_gen, de.header_blk)?;
            if !raw.is_null() {
                parse_event_into_view(raw, len, out)?;
                // SAFETY: `ok_out` non-null.
                unsafe { *ok_out = true };
                return Ok(());
            }
        }
        with_scratch_mcxt(c"sift transform event part".as_ptr(), |view_cx| {
            let part = open_part_try(rel, de.header_blk, de.event_gen)?;
            let (raw, len) = read_event_section_kept(
                rel,
                part,
                SEC_TRANSFORM_EVENT,
                "SEC_TRANSFORM_EVENT",
                view_cx,
            )?;
            parse_event_into_view(raw, len, out)?;
            // SAFETY: `raw` holds `len` bytes.
            let raw_sl = unsafe { opt_slice(raw, len as usize) };
            XFORM_EV_CACHE.with(|c| c.borrow_mut().put(loc, de.event_gen, de.header_blk, raw_sl));
            // SAFETY: `out` is populated above.
            let ncorr = unsafe { (*out).hdr.ncorrections };
            if load_corrs && ncorr > 0 {
                let (craw, clen) = read_event_section_kept(
                    rel,
                    part,
                    SEC_TRANSFORM_CORRECTIONS,
                    "SEC_TRANSFORM_CORRECTIONS",
                    view_cx,
                )?;
                parse_corr_into_view(craw, clen, out)?;
            }
            Ok(())
        })?;
        // SAFETY: `ok_out` non-null.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Complete `sift_transform_read_cached_part_event` (`transform_log.c`).
///
/// # Safety
/// `out` and `ok_out` writable.
pub(crate) unsafe extern "C" fn sift_rs_xform_read_cached_part_ev(
    rel: *mut c_void,
    part_gen: u64,
    header_blk: u32,
    out: *mut CSiftTransformEventView,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() || ok_out.is_null() {
            return Err(invalid_err("null read_cached_part_ev arg"));
        }
        // SAFETY: zero-init outputs.
        unsafe {
            *out = core::mem::zeroed();
            *ok_out = false;
        }
        if header_blk == INVALID_BLOCK_NUMBER {
            return Ok(());
        }
        let (raw, len) = ev_cache_get_pg(rel_loc_key(rel), part_gen, header_blk)?;
        if raw.is_null() {
            return Ok(());
        }
        parse_event_into_view(raw, len, out)?;
        // SAFETY: `ok_out` non-null.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Complete `sift_transform_read_part_event` (`transform_log.c`).
///
/// # Safety
/// `part` may be null; `out` and `ok_out` writable.
pub(crate) unsafe extern "C" fn sift_rs_xform_read_part_ev(
    rel: *mut c_void,
    part: *const CSiftPart,
    out: *mut CSiftTransformEventView,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validates and zero-initializes outputs.
        unsafe { init_ev_outputs(out, ok_out, "null read_part_ev arg")? };
        if part.is_null() {
            return Ok(());
        }
        // SAFETY: checks if `SEC_TRANSFORM_EVENT` exists in `part`.
        if unsafe { sift_f2d_part_section(part.cast(), SEC_TRANSFORM_EVENT) }.is_null() {
            return Ok(());
        }
        // SAFETY: `part` is non-null.
        let (pgen, hblk) = unsafe { ((*part).hdr.part_gen, (*part).header_blk) };
        let loc = rel_loc_key(rel);
        let (mut raw, mut len) = ev_cache_get_pg(loc, pgen, hblk)?;
        if raw.is_null() {
            let (p, l) = read_sec_try(rel, part.cast(), SEC_TRANSFORM_EVENT)?;
            if p.is_null() {
                return Ok(());
            }
            raw = p.cast();
            len = l;
            // SAFETY: `raw` holds `len` bytes.
            let sl = unsafe { opt_slice(raw, len as usize) };
            XFORM_EV_CACHE.with(|c| c.borrow_mut().put(loc, pgen, hblk, sl));
        }
        parse_event_into_view(raw, len, out)?;
        // SAFETY: `ok_out` non-null.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Direct C-ABI export of `sift_transform_draft_free` (`transform_draft.c`).
///
/// # Safety
/// `d` may be null or a valid `SiftTransformDraft`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_draft_free(d: *mut CSiftTransformDraft) {
    if d.is_null() {
        return;
    }
    // SAFETY: frees each non-null PG allocation and zeroes the draft.
    unsafe {
        let dr = &mut *d;
        for p in [
            dr.srcs,
            dr.outs,
            dr.runs,
            dr.states,
            dr.dicts,
            dr.codes.cast(),
            dr.col_digests,
            dr.corrs,
            dr.corr_payload.cast(),
        ] {
            if !p.is_null() {
                pg_free(p);
            }
        }
        *dr = core::mem::zeroed();
    }
}

/// Direct C-ABI export of `sift_transform_event_free` (`transform_log.c`).
///
/// # Safety
/// `v` may be null or a valid `SiftTransformEventView`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_event_free(v: *mut CSiftTransformEventView) {
    if v.is_null() {
        return;
    }
    // SAFETY: frees non-null PG allocations and zeroes view.
    unsafe {
        let vr = &mut *v;
        if !vr.backing.is_null() {
            pg_free(vr.backing);
        }
        if !vr.corr_backing.is_null() {
            pg_free(vr.corr_backing);
        }
        *vr = core::mem::zeroed();
    }
}

/// Complete `SEC_COMPACT_LINEAGE` + legacy fallback reader (`sift_compact_lineage_read_for_ledger`).
///
/// # Safety
/// `part`, `out`, `ok_out` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_lineage_read_part_sections(
    rel: *mut c_void,
    part: *const CSiftPart,
    out: *mut CSiftCompactLineageView,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if part.is_null() || out.is_null() || ok_out.is_null() {
            return Err(invalid_err("null lineage_read_part_sections arg"));
        }
        // SAFETY: `ok_out` is non-null; `part` is non-null.
        let (part_ng, part_nrows) = unsafe {
            *ok_out = false;
            ((*part).hdr.ngranules, (*part).hdr.nrows)
        };
        let (blob, blen) = read_sec_try(rel, part.cast(), SEC_COMPACT_LINEAGE)?;
        if !blob.is_null() {
            // SAFETY: `blob` holds `blen` bytes.
            let bslice = unsafe { opt_slice(blob.cast::<u8>(), blen as usize) };
            match validate_lineage_blob(bslice) {
                LineageBlobCheck::Unrecognized => return Ok(()),
                LineageBlobCheck::Truncated => {
                    return Err(corrupt_err("The compaction lineage section is truncated."));
                }
                LineageBlobCheck::InvalidLength => {
                    return Err(corrupt_err(
                        "The compaction lineage section has invalid length.",
                    ));
                }
                LineageBlobCheck::DictOutOfRange => {
                    return Err(corrupt_err(
                        "The compaction lineage dictionary remap is out of range.",
                    ));
                }
                LineageBlobCheck::Valid {
                    hdr,
                    sources_off,
                    grans_off,
                    dicts_off,
                    codes_off,
                } => {
                    let base = blob.cast::<u8>();
                    // SAFETY: validated byte offsets inside `blob`.
                    let mut view = unsafe {
                        CSiftCompactLineageView {
                            hdr: to_c_clng_hdr(hdr),
                            sources: opt_off_ptr(base, sources_off, hdr.nsources),
                            grans: opt_off_ptr(base, grans_off, hdr.ngranules),
                            dicts: opt_off_ptr(base, dicts_off, hdr.ndicts),
                            codes: opt_off_ptr(base, codes_off, hdr.ncodes),
                            gran_att_bloom: ptr::null(),
                            event_folded_gs: ptr::null_mut(),
                            backing: blob,
                            legacy_join: false,
                            _pad: [0; 7],
                        }
                    };
                    if (view.hdr.flags & (SIFT_CLNG_GRANULE_CONCAT | SIFT_CLNG_GRANULE_MAP)) == 0
                        && (view.hdr.flags & SIFT_CLNG_WHOLE_PARTS) != 0
                    {
                        let (gptr, glen) = read_sec_try(rel, part.cast(), SEC_GRANULE_SOURCE_GENS)?;
                        if !gptr.is_null() && glen == u64::from(view.hdr.nsources) * 8 {
                            // SAFETY: `view.sources` and `gptr` hold `nsources` entries.
                            let c_srcs =
                                unsafe { opt_slice(view.sources, view.hdr.nsources as usize) };
                            // SAFETY: `gptr` holds `nsources` u64s.
                            let ggens = unsafe {
                                opt_slice(gptr.cast::<u64>(), view.hdr.nsources as usize)
                            };
                            let r_srcs: Vec<CompactLineageSrc> =
                                c_srcs.iter().map(c_src_to_rust).collect();
                            match match_lineage_source_gens(&r_srcs, ggens, part_ng) {
                                SourceGenMatch::None => {}
                                SourceGenMatch::Concat => {
                                    view.hdr.flags |= SIFT_CLNG_GRANULE_CONCAT
                                }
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
                                    // SAFETY: allocates `c_gmap` in PG MemoryContext.
                                    view.grans = unsafe { pg_dup_slice(&c_gmap)? };
                                    view.hdr.ngranules = c_gmap.len() as u32;
                                    view.hdr.flags |= SIFT_CLNG_GRANULE_MAP;
                                }
                            }
                        }
                    }
                    if (view.hdr.flags & SIFT_CLNG_GRANULE_CONCAT) == 0 && !view.grans.is_null() {
                        // SAFETY: `view.sources` and `view.grans` match header counts.
                        let c_srcs = unsafe { opt_slice(view.sources, view.hdr.nsources as usize) };
                        // SAFETY: `view.grans` holds `ngranules` entries.
                        let c_grans = unsafe { opt_slice(view.grans, view.hdr.ngranules as usize) };
                        let r_srcs: Vec<CompactLineageSrc> = c_srcs
                            .iter()
                            .map(|s| CompactLineageSrc {
                                ngranules: s.ngranules,
                                ..Default::default()
                            })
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
                    // SAFETY: writes view and `*ok_out = true`.
                    unsafe {
                        *out = view;
                        *ok_out = true;
                    }
                    return Ok(());
                }
            }
        }
        // Legacy fallback: SEC_JOIN_SOURCE_GENS / SEC_GRANULE_SOURCE_GENS / SEC_COMPACT_SOURCE_GENS
        let (mut gptr, mut glen) = read_sec_try(rel, part.cast(), SEC_JOIN_SOURCE_GENS)?;
        let joined = !gptr.is_null();
        let mut gran_concat = joined;
        if !joined {
            let (p, l) = read_sec_try(rel, part.cast(), SEC_GRANULE_SOURCE_GENS)?;
            gptr = p;
            glen = l;
            gran_concat = !gptr.is_null();
        }
        if gptr.is_null() {
            let (p, l) = read_sec_try(rel, part.cast(), SEC_COMPACT_SOURCE_GENS)?;
            gptr = p;
            glen = l;
        }
        if gptr.is_null() || glen == 0 {
            return Ok(());
        }
        if !glen.is_multiple_of(8) || glen / 8 > i32::MAX as u64 {
            return Err(corrupt_err(
                "The joined part has an invalid source generation section.",
            ));
        }
        let n = (glen / 8) as usize;
        // SAFETY: `gptr` holds `n` u64s.
        let gens = unsafe { opt_slice(gptr.cast::<u64>(), n) };
        let (hdr, srcs) = build_legacy_lineage_fallback(gens, joined, gran_concat, part_nrows);
        let c_srcs: Vec<CSiftCompactLineageSrc> = srcs.iter().map(rust_src_to_c).collect();
        // SAFETY: allocates `c_srcs` in PG MemoryContext.
        let sptr = unsafe { pg_dup_slice(&c_srcs)? };
        if !c_srcs.is_empty() && sptr.is_null() {
            return Err(oom_err());
        }
        // SAFETY: populates output view.
        unsafe {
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
        }
        Ok(())
    })
}

/// Helper for `pg_alloc` returning non-null error.
#[allow(dead_code)]
pub(crate) fn alloc_bytes_pg(n: usize) -> Result<*mut u8, SiftError> {
    // SAFETY: allocates in current PG MemoryContext.
    let p = unsafe { pg_alloc(ptr::null_mut(), n.max(1), false) }.cast::<u8>();
    if p.is_null() { Err(oom_err()) } else { Ok(p) }
}
