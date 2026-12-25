//! Thin C-ABI FFI adapter for chunk-tree header/directory parsing, fast-flip
//! in-place bounds + rewrite prefix assembly, mpost V3 extraction, and Phase-1
//! dimension candidate selection (`f2b_pg_hooks3.c`, `f2b_pg_hooks10.c`, `f2b_pg_hooks12_ext.c`).

use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::ctree_flip_exec::{
    CtreeChunkWire, CtreeHdrWire, KEY_RANGE_CHUNK_BYTES, PLANE_SPAN_BYTES, PackedRangeWire,
    fast_flip_build_rewrite_prefix, fast_flip_find_meta_hdr_in_hraw, fast_flip_inplace_span,
    handoff_gen_stays, mpost_extract_v3_partmap, parse_ctree_directory, validate_ctree_hdr_prefix,
};

use super::chunk_tree_types::{CScopeChunkReader, CScopeChunkTreeHdr, CScopePackedRange};
use super::host_palloc;
use super::impact_members::CScopeKeyRangeChunk;
use super::lineage_remap_ffi::CSiftScopeGenSwap;
use super::scope_state_ffi::{CSiftScopePartMapEntry, alloc_copy_host};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Exact C ABI mirror of `F2bFlipSpan` (24 bytes) in `f2b_pg_hooks12_ext.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF2bFlipSpan {
    pub dst: u64,
    pub src: u64,
    pub len: u64,
}

fn to_hdr_wire(h: &CScopeChunkTreeHdr) -> CtreeHdrWire {
    CtreeHdrWire {
        magic: h.magic,
        version: h.version,
        nchunks: h.nchunks,
        hot_hdr_off: h.hot_hdr_off,
        hot_hdr_len: h.hot_hdr_len,
        hot_hdr_raw_len: h.hot_hdr_raw_len,
        hot_hdr_crc: h.hot_hdr_crc,
        cold_stream_off: h.cold_stream_off,
        raw_total_len: h.raw_total_len,
        chunks_off: h.chunks_off,
        reserved: h.reserved,
    }
}

fn to_chunk_wire(c: &CScopeKeyRangeChunk) -> CtreeChunkWire {
    CtreeChunkWire {
        key_lo: c.key_lo,
        key_hi: c.key_hi,
        hot_off: c.hot_off,
        cold_off: c.cold_off,
        key_first: c.key_first,
        key_count: c.key_count,
        l1_first: c.l1_first,
        l1_count: c.l1_count,
        l0_first: c.l0_first,
        l0_count: c.l0_count,
        hot_len: c.hot_len,
        hot_raw_len: c.hot_raw_len,
        hot_crc: c.hot_crc,
        cold_len: c.cold_len,
        cold_raw_len: c.cold_raw_len,
        cold_crc: c.cold_crc,
    }
}

fn to_pr_wire(p: &CScopePackedRange) -> PackedRangeWire {
    PackedRangeWire {
        raw_off: p.raw_off,
        raw_len: p.raw_len,
        blob_off: p.blob_off,
        blob_len: p.blob_len,
    }
}

fn from_pr_wire(p: PackedRangeWire) -> CScopePackedRange {
    CScopePackedRange {
        raw_off: p.raw_off,
        raw_len: p.raw_len,
        blob_off: p.blob_off,
        blob_len: p.blob_len,
    }
}

/// Validates the first 64 bytes of a chunk-tree header (`sift_f2b_hook_ctree_open_run`).
///
/// # Safety
/// `first` covers at least 64 bytes; `hdr_out` and `nspans_out` are writable.
pub(crate) unsafe fn sift_rs_f2b_ctree_validate_hdr(
    first: *const u8,
    packed_len: u64,
    has_cow: bool,
    nextents: u32,
    hdr_out: *mut CScopeChunkTreeHdr,
    nspans_out: *mut u32,
) -> bool {
    // SAFETY: `first` covers 64 bytes of `ScopeChunkTreeHdr`.
    let raw = unsafe { opt_slice(first, 64) };
    let Some((h, nspans)) = validate_ctree_hdr_prefix(raw, packed_len, has_cow, nextents) else {
        return false;
    };
    // SAFETY: output pointers are writable.
    unsafe {
        *hdr_out = CScopeChunkTreeHdr {
            magic: h.magic,
            version: h.version,
            nchunks: h.nchunks,
            hot_hdr_off: h.hot_hdr_off,
            hot_hdr_len: h.hot_hdr_len,
            hot_hdr_raw_len: h.hot_hdr_raw_len,
            hot_hdr_crc: h.hot_hdr_crc,
            cold_stream_off: h.cold_stream_off,
            raw_total_len: h.raw_total_len,
            chunks_off: h.chunks_off,
            reserved: h.reserved,
        };
        *nspans_out = nspans;
    }
    true
}

/// Parses `hbuf[..hot_hdr_off]` and populates `ScopeChunkReader` directory/index
/// fields allocated in the current PG memory context (`sift_f2b_hook_ctree_open_run`).
///
/// # Safety
/// `r` is a valid `ScopeChunkReader`; `hbuf` covers `r->hdr.hot_hdr_off` bytes.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_ctree_populate_reader(
    r: *mut CScopeChunkReader,
    hbuf: *const u8,
    nspans: u32,
    packed_len: u64,
    has_cow: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r` is valid; `hbuf` covers `r.hdr.hot_hdr_off` bytes.
        let reader = unsafe { &mut *r };
        let hdr_wire = to_hdr_wire(&reader.hdr);
        // SAFETY: `hbuf` covers `hdr.hot_hdr_off` bytes.
        let buf = unsafe { opt_slice(hbuf, reader.hdr.hot_hdr_off as usize) };
        let Some(meta) = parse_ctree_directory(buf, &hdr_wire, packed_len, has_cow) else {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        };
        let nc = usize::from(reader.hdr.nchunks);
        let chunks_ptr = host_palloc(nc * size_of::<CScopeKeyRangeChunk>(), false)?
            .cast::<CScopeKeyRangeChunk>();
        // SAFETY: copies raw `ScopePlaneSpan` and `ScopeKeyRangeChunk` slices out of `hbuf`.
        unsafe {
            reader.rawlen = reader.hdr.raw_total_len;
            reader.nspans = nspans;
            if nspans > 0 {
                ptr::copy_nonoverlapping(
                    hbuf.add(size_of::<CScopeChunkTreeHdr>()),
                    reader.spans.as_mut_ptr().cast::<u8>(),
                    (nspans as usize) * PLANE_SPAN_BYTES,
                );
            }
            ptr::copy_nonoverlapping(
                hbuf.add(reader.hdr.chunks_off as usize),
                chunks_ptr.cast::<u8>(),
                nc * KEY_RANGE_CHUNK_BYTES,
            );
        }
        reader.chunks = chunks_ptr;
        reader.cold_end = meta.cold_end;
        reader.hot_hdr_start = meta.hot_hdr_start;
        reader.route_start = meta.route_start;
        reader.tail_start = meta.tail_start;
        reader.em_start = meta.em_start;
        reader.em_off = meta.em_off;
        reader.em_len = meta.em_len;
        reader.dict_start = meta.dict_start;
        reader.dict_off = meta.dict_off;
        reader.dict_len = meta.dict_len;
        reader.monthmap = from_pr_wire(meta.monthmap);
        reader.dset_stream = from_pr_wire(meta.dset_stream);
        reader.lazy_groups = from_pr_wire(meta.lazy_groups);
        reader.opt_dir = from_pr_wire(meta.opt_dir);
        reader.hot_start = alloc_copy_host(&meta.hot_start)?;
        reader.cold_start = alloc_copy_host(&meta.cold_start)?;
        reader.nkey_chunks = meta.key_chunks.len() as u16;
        reader.key_chunks = if meta.key_chunks.is_empty() {
            host_palloc(nc.max(1) * size_of::<u16>(), true)?.cast()
        } else {
            alloc_copy_host(&meta.key_chunks)?
        };
        reader.key_chunk_max_hi = if meta.key_chunk_max_hi.is_empty() {
            host_palloc(nc.max(1) * size_of::<i64>(), true)?.cast()
        } else {
            alloc_copy_host(&meta.key_chunk_max_hi)?
        };
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Checks in-place fast-flip section bounds & WAL page budget (`f2b_fast_flip_inplace`).
///
/// # Safety
/// `r` and `hsp_out` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_fast_flip_inplace_check(
    r: *const CScopeChunkReader,
    sec_off: u64,
    sec_len: u64,
    sec_inline: bool,
    part_inline: bool,
    total_extents: u32,
    stream_bytes: u64,
    new_len: u32,
    hsp_out: *mut u64,
) -> bool {
    // SAFETY: `r` is a valid `ScopeChunkReader`.
    let reader = unsafe { &*r };
    let hdr = to_hdr_wire(&reader.hdr);
    // SAFETY: `reader.chunks` covers `reader.hdr.nchunks` entries.
    let c_chunks = unsafe { opt_slice(reader.chunks, usize::from(reader.hdr.nchunks)) };
    let chunks: Vec<CtreeChunkWire> = c_chunks.iter().map(to_chunk_wire).collect();
    let Some(hsp) = fast_flip_inplace_span(
        &hdr,
        &chunks,
        reader.em_off,
        reader.em_len,
        reader.dict_off,
        reader.dict_len,
        to_pr_wire(&reader.dset_stream),
        to_pr_wire(&reader.lazy_groups),
        to_pr_wire(&reader.opt_dir),
        sec_off,
        sec_len,
        sec_inline,
        part_inline,
        total_extents,
        stream_bytes,
        new_len,
    ) else {
        return false;
    };
    // SAFETY: `hsp_out` is writable.
    unsafe { *hsp_out = hsp };
    true
}

/// Finds the `SEC_SCOPE_HDR` offset inside `hraw` (`f2b_fast_flip_write`).
///
/// # Safety
/// `hraw` covers `hraw_len` bytes; `off_out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_fast_flip_find_hdr(
    hraw: *const u8,
    hraw_len: u32,
    hot_hdr_start: u64,
    dict_start: u64,
    tail_start: u64,
    rawlen: u64,
    min_hdr_len: u64,
    off_out: *mut u64,
) -> bool {
    // SAFETY: `hraw` covers `hraw_len` bytes.
    let buf = unsafe { opt_slice(hraw, hraw_len as usize) };
    let Some(off) = fast_flip_find_meta_hdr_in_hraw(
        buf,
        hot_hdr_start,
        dict_start,
        tail_start,
        rawlen,
        min_hdr_len,
    ) else {
        return false;
    };
    // SAFETY: `off_out` is writable.
    unsafe { *off_out = off as u64 };
    true
}

/// Builds the fast-flip rewrite prefix buffer and verbatim copy spans
/// (`f2b_fast_flip_write` non-in-place path).
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_fast_flip_build_plan(
    r: *const CScopeChunkReader,
    hlz4_len: u32,
    new_hot_hdr_crc: u32,
    pfx_out: *mut *mut u8,
    pfx_len_out: *mut u64,
    spans_out: *mut CF2bFlipSpan,
    nspans_out: *mut i32,
    total_pos_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r` is a valid `ScopeChunkReader`.
        let reader = unsafe { &*r };
        let hdr = to_hdr_wire(&reader.hdr);
        let nsp = reader.nspans as usize;
        // SAFETY: `reader.spans` holds up to `SIFT_SCOPE_SECTIONS_CAP` entries; `reader.chunks` covers `nchunks`.
        let (raw_spans, c_chunks) = unsafe {
            (
                opt_slice(reader.spans.as_ptr().cast::<u8>(), nsp * PLANE_SPAN_BYTES),
                opt_slice(reader.chunks, usize::from(reader.hdr.nchunks)),
            )
        };
        let chunks: Vec<CtreeChunkWire> = c_chunks.iter().map(to_chunk_wire).collect();
        let Some(plan) = fast_flip_build_rewrite_prefix(
            &hdr,
            raw_spans,
            reader.nspans as i32,
            &chunks,
            reader.cold_end,
            reader.hot_hdr_start,
            reader.route_start,
            reader.tail_start,
            reader.em_start,
            reader.em_off,
            reader.em_len,
            reader.dict_start,
            reader.dict_off,
            reader.dict_len,
            to_pr_wire(&reader.dset_stream),
            to_pr_wire(&reader.lazy_groups),
            to_pr_wire(&reader.opt_dir),
            hlz4_len,
            new_hot_hdr_crc,
        ) else {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        };
        let pfx_ptr = alloc_copy_host(&plan.pfx)?;
        // SAFETY: `spans_out` has room for `2 * nchunks + 5` entries; out pointers are writable.
        unsafe {
            let dst_sp = opt_slice_mut(spans_out, plan.spans.len());
            for (d, s) in dst_sp.iter_mut().zip(plan.spans.iter()) {
                *d = CF2bFlipSpan {
                    dst: s.dst_off,
                    src: s.old_off,
                    len: s.len,
                };
            }
            *pfx_out = pfx_ptr;
            *pfx_len_out = plan.pfx.len() as u64;
            *nspans_out = plan.spans.len() as i32;
            *total_pos_out = plan.total_pos;
            *ok_out = true;
        }
        Ok(())
    })
}

/// Extracts flat `(partmap, owners)` arrays from `v3_part_dir` for mpost rewrite
/// (`sift_f2b_hook_handoff_rewrite_mpost_run` in `f2b_pg_hooks10.c`).
///
/// # Safety
/// `v3_data` covers `v3_len` bytes; `parts_out` and `owners_out` cover `new_nparts` entries.
pub(crate) unsafe fn sift_rs_f2b_mpost_extract_v3(
    v3_data: *const u8,
    v3_len: u32,
    new_nparts: u32,
    parts_out: *mut CSiftScopePartMapEntry,
    owners_out: *mut u64,
) -> bool {
    // SAFETY: slices bounded by caller-supplied lengths.
    let (raw, pout, oout) = unsafe {
        (
            opt_slice(v3_data, v3_len as usize),
            opt_slice_mut(parts_out, new_nparts as usize),
            opt_slice_mut(owners_out, new_nparts as usize),
        )
    };
    let Some((parts, owners)) = mpost_extract_v3_partmap(raw, new_nparts as usize) else {
        return false;
    };
    for (dst, src) in pout.iter_mut().zip(parts.iter()) {
        *dst = CSiftScopePartMapEntry {
            part_gen: src.part_gen,
            base_granule_idx: src.base_granule_idx,
            ngranules: src.ngranules,
        };
    }
    oout.copy_from_slice(&owners);
    true
}

/// Checks whether `gen_id` stays unchanged through `swaps` (`f2b_gen_stays` in `f2b_pg_hooks10.c`).
///
/// # Safety
/// `swaps` covers `nswaps` entries.
pub(crate) unsafe fn sift_rs_f2b_handoff_gen_stays(
    swaps: *const CSiftScopeGenSwap,
    nswaps: u32,
    gen_id: u64,
) -> bool {
    // SAFETY: `swaps` covers `nswaps` entries.
    let raw = unsafe { opt_slice(swaps, nswaps as usize) };
    let pairs: Vec<(u64, u64)> = raw.iter().map(|s| (s.old_gen, s.new_gen)).collect();
    handoff_gen_stays(&pairs, gen_id)
}
