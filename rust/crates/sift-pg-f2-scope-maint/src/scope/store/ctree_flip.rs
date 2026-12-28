use super::host_palloc;
use super::impact_members::CScopeKeyRangeChunk;
use super::state::{CSiftScopePartMapEntry, alloc_copy_host};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeChunkTreeHdr, CScopePackedRange,
};
use crate::scope::store::lineage::remap::CSiftScopeGenSwap;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::ctree_flip_exec::{
    CtreeChunkWire, CtreeHdrWire, FastFlipBuildRewritePrefixArgs, FastFlipInplaceSpanArgs,
    KEY_RANGE_CHUNK_BYTES, PLANE_SPAN_BYTES, PackedRangeWire, fast_flip_build_rewrite_prefix,
    fast_flip_find_meta_hdr_in_hraw, fast_flip_inplace_span, handoff_gen_stays,
    mpost_extract_v3_partmap, parse_ctree_directory, validate_ctree_hdr_prefix,
};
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
pub(crate) fn sift_rs_f2b_ctree_validate_hdr(
    first: &[u8],
    packed_len: u64,
    has_cow: bool,
    nextents: u32,
    hdr_out: &mut CScopeChunkTreeHdr,
    nspans_out: &mut u32,
) -> bool {
    let raw = first;
    let Some((h, nspans)) = validate_ctree_hdr_prefix(raw, packed_len, has_cow, nextents) else {
        return false;
    };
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
    true
}
pub(crate) unsafe fn sift_rs_f2b_ctree_populate_reader(
    r: *mut CScopeChunkReader,
    hbuf: *const u8,
    nspans: u32,
    packed_len: u64,
    has_cow: bool,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let reader = &mut *r;
            let hdr_wire = to_hdr_wire(&reader.hdr);
            let buf = opt_slice(hbuf, reader.hdr.hot_hdr_off as usize);
            let Some(meta) = parse_ctree_directory(buf, &hdr_wire, packed_len, has_cow) else {
                *ok_out = false;
                return Ok(());
            };
            let nc = usize::from(reader.hdr.nchunks);
            let chunks_ptr = host_palloc(nc * size_of::<CScopeKeyRangeChunk>(), false)?
                .cast::<CScopeKeyRangeChunk>();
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
            *ok_out = true;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub(crate) struct SiftRsF2bFastFlipInplaceCheckArgs<'a0, 'a1> {
    pub(crate) r: &'a0 CScopeChunkReader,
    pub(crate) sec_off: u64,
    pub(crate) sec_len: u64,
    pub(crate) sec_inline: bool,
    pub(crate) part_inline: bool,
    pub(crate) total_extents: u32,
    pub(crate) stream_bytes: u64,
    pub(crate) new_len: u32,
    pub(crate) hsp_out: &'a1 mut u64,
}
pub(crate) unsafe fn sift_rs_f2b_fast_flip_inplace_check(
    SiftRsF2bFastFlipInplaceCheckArgs {
        r,
        sec_off,
        sec_len,
        sec_inline,
        part_inline,
        total_extents,
        stream_bytes,
        new_len,
        hsp_out,
    }: SiftRsF2bFastFlipInplaceCheckArgs<'_, '_>,
) -> bool {
    unsafe {
        let reader = r;
        let hdr = to_hdr_wire(&reader.hdr);
        let c_chunks = opt_slice(reader.chunks, usize::from(reader.hdr.nchunks));
        let chunks: Vec<CtreeChunkWire> = c_chunks.iter().map(to_chunk_wire).collect();
        let Some(hsp) = fast_flip_inplace_span(FastFlipInplaceSpanArgs {
            hdr: &hdr,
            chunks: &chunks,
            em_off: reader.em_off,
            em_len: reader.em_len,
            dict_off: reader.dict_off,
            dict_len: reader.dict_len,
            dset: to_pr_wire(&reader.dset_stream),
            lazy: to_pr_wire(&reader.lazy_groups),
            opt_dir: to_pr_wire(&reader.opt_dir),
            sec_off,
            sec_len,
            sec_inline,
            part_inline,
            total_extents,
            stream_bytes,
            new_len,
        }) else {
            return false;
        };
        *hsp_out = hsp;
        true
    }
}
pub(crate) fn sift_rs_f2b_fast_flip_find_hdr(
    hraw: &[u8],
    hot_hdr_start: u64,
    dict_start: u64,
    tail_start: u64,
    rawlen: u64,
    min_hdr_len: u64,
    off_out: &mut u64,
) -> bool {
    let Some(off) = fast_flip_find_meta_hdr_in_hraw(
        hraw,
        hot_hdr_start,
        dict_start,
        tail_start,
        rawlen,
        min_hdr_len,
    ) else {
        return false;
    };
    *off_out = off as u64;
    true
}
pub(crate) struct SiftRsF2bFastFlipBuildPlanArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) r: *const CScopeChunkReader,
    pub(crate) hlz4_len: u32,
    pub(crate) new_hot_hdr_crc: u32,
    pub(crate) pfx_out: &'a0 mut *mut u8,
    pub(crate) pfx_len_out: &'a1 mut u64,
    pub(crate) spans_out: *mut CF2bFlipSpan,
    pub(crate) nspans_out: &'a2 mut i32,
    pub(crate) total_pos_out: &'a3 mut u64,
    pub(crate) ok_out: &'a4 mut bool,
}
pub(crate) unsafe fn sift_rs_f2b_fast_flip_build_plan(
    SiftRsF2bFastFlipBuildPlanArgs {
        r,
        hlz4_len,
        new_hot_hdr_crc,
        pfx_out,
        pfx_len_out,
        spans_out,
        nspans_out,
        total_pos_out,
        ok_out,
    }: SiftRsF2bFastFlipBuildPlanArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let reader = &*r;
        let hdr = to_hdr_wire(&reader.hdr);
        let nsp = reader.nspans as usize;
        let (raw_spans, c_chunks) = (
            opt_slice(reader.spans.as_ptr().cast::<u8>(), nsp * PLANE_SPAN_BYTES),
            opt_slice(reader.chunks, usize::from(reader.hdr.nchunks)),
        );
        let chunks: Vec<CtreeChunkWire> = c_chunks.iter().map(to_chunk_wire).collect();
        let (dr, lr, orng) = (
            to_pr_wire(&reader.dset_stream),
            to_pr_wire(&reader.lazy_groups),
            to_pr_wire(&reader.opt_dir),
        );
        let Some(plan) = fast_flip_build_rewrite_prefix(
            &hdr,
            raw_spans,
            reader.nspans as i32,
            &chunks,
            reader.cold_end,
            reader.hot_hdr_start,
            FastFlipBuildRewritePrefixArgs {
                route_start: reader.route_start,
                tail_start: reader.tail_start,
                em_start: reader.em_start,
                em_off: reader.em_off,
                em_len: reader.em_len,
                dict_start: reader.dict_start,
                dict_off: reader.dict_off,
                dict_len: reader.dict_len,
                dr,
                lr,
                orng,
                hlz4_len,
                new_hot_hdr_crc,
            },
        ) else {
            *ok_out = false;
            return Ok(());
        };
        let pfx_ptr = alloc_copy_host(&plan.pfx)?;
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
        Ok(())
    }
}
pub(crate) fn sift_rs_f2b_mpost_extract_v3(
    v3_data: &[u8],

    new_nparts: u32,
    parts_out: &mut [CSiftScopePartMapEntry],
    owners_out: &mut [u64],
) -> bool {
    let (raw, pout, oout) = (v3_data, parts_out, owners_out);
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
pub(crate) fn sift_rs_f2b_handoff_gen_stays(swaps: &[CSiftScopeGenSwap], gen_id: u64) -> bool {
    let raw = swaps;
    let pairs: Vec<(u64, u64)> = raw.iter().map(|s| (s.old_gen, s.new_gen)).collect();
    handoff_gen_stays(&pairs, gen_id)
}
