//! `SCT2` v4..v6 chunk tree packer (`chunk_pack.c` parity): raw `SCM6` layout
//! inspection, hot/cold key-range chunk packing, compact single-blob fast path,
//! verbatim chunk/opt-dir/opt-subchunk reuse, and `ScopeEmSpan` packing.

use sift_f2_cube::opt_stream::{SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP};
use sift_f2_wire::page::{SIFT_PAGE_PAYLOAD, crc32c};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::chunk_planes::{
    ScopePlaneSpan, chunk_planes, extract_plane_spans, l1_exact_delta, parse_raw_scope_sections,
    spans_match_relative,
};
use crate::chunk_tree::{ChunkPackStats, ChunkTree, ChunkTreePackOptions};
use crate::chunk_wire::{
    SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_COMPACT_BYTES,
    SIFT_SCOPE_COW_VERSION, SIFT_SCOPE_CTREE_MAGIC, SIFT_SCOPE_CTREE_MAX_CHUNKS,
    SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SCOPE_CTREE_VER_V4,
    SIFT_SCOPE_PACK_LEVEL, SIFT_SCOPE_PREBUILT_HDR_PAD, SIFT_SCOPE_SUB_L1_DELTA,
    SIFT_SCOPE_SUB_PLANES, ScopeChunkTreeHdr, ScopeCowDir, ScopeKeyRangeChunk, ScopePackedRange,
    ScopeSubChunk, pack_em_section, pack_raw_subchunks,
};
use crate::hot_cache::RelLocatorKey;
use crate::opt_dir::{OptDirBlob, OptSubChunkBlob};
use crate::{compress, le};

struct RawScopeLayout {
    cold_end: u64,
    hot_hdr_start: u64,
    dict_start: u64,
    em_start: u64,
    em_sec_len: u64,
    route_start: u64,
    opt_start: u64,
    tail_start: u64,
    dset_rng: ScopePackedRange,
    lazy_rng: ScopePackedRange,
    opt_dir_rng: ScopePackedRange,
}

/// Packs a flat `SCM6` scope object into an `SCT2` v4..v6 [`ChunkTree`].
pub(crate) fn pack_chunk_tree(
    raw_obj: &[u8],
    opts: &ChunkTreePackOptions,
    old_tree: Option<&ChunkTree>,
    host: Option<&dyn ScopeCodec>,
) -> Result<ChunkTree, SiftError> {
    let layout = inspect_raw_scope_object(raw_obj)?;
    let mut version = opts.version;
    if version != SIFT_SCOPE_CTREE_VER_V4
        && version != SIFT_SCOPE_CTREE_VER
        && version != SIFT_SCOPE_CTREE_VER_OPT_SPLIT
    {
        return Err(SiftError::InvalidParam {
            msg: format!("unsupported SCT2 version {version}"),
        });
    }
    if layout.opt_dir_rng.raw_len > 0 {
        version = SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
    }
    let spans = extract_plane_spans(raw_obj)?;
    let nchunks = opts
        .target_chunks
        .clamp(1, SIFT_SCOPE_CTREE_MAX_CHUNKS as u16);

    let cold_data_len = layout.cold_end;
    let hot_data_len = layout.hot_hdr_start - layout.cold_end;
    let hot_hdr_raw_len =
        (layout.dict_start - layout.hot_hdr_start) + (raw_obj.len() as u64 - layout.tail_start);
    let dict_raw_len = layout.em_start - layout.dict_start;
    let em_raw_len = layout.route_start - layout.em_start;
    let route_raw_len = layout.opt_start - layout.route_start;

    let mut chunks = vec![ScopeKeyRangeChunk::default(); usize::from(nchunks)];
    let hot_segs = split_even_ranges(layout.cold_end, hot_data_len, nchunks);
    let cold_segs = split_even_ranges(0, cold_data_len, nchunks);
    for (i, ch) in chunks.iter_mut().enumerate() {
        ch.hot_raw_len = hot_segs[i].1 as u32;
        ch.cold_raw_len = cold_segs[i].1 as u32;
        if let Some(&(klo, khi, kfirst, kcnt)) = opts.key_ranges.get(i) {
            ch.key_lo = klo;
            ch.key_hi = khi;
            ch.key_first = kfirst;
            ch.key_count = kcnt;
        }
    }

    let mut cth = ScopeChunkTreeHdr {
        magic: SIFT_SCOPE_CTREE_MAGIC,
        version,
        nchunks,
        hot_hdr_off: 0,
        hot_hdr_len: 0,
        hot_hdr_raw_len: hot_hdr_raw_len as u32,
        hot_hdr_crc: 0,
        cold_stream_off: 0,
        raw_total_len: raw_obj.len() as u64,
        chunks_off: 0,
        reserved: [0; 2],
    };

    let mut out = Vec::new();
    cth.encode(&mut out);
    for &sp in &spans {
        sp.encode(&mut out);
    }
    let chunks_off = out.len() as u64;
    cth.chunks_off = chunks_off;
    for ch in &chunks {
        ch.encode(&mut out);
    }
    out.extend_from_slice(&layout.cold_end.to_le_bytes());
    out.extend_from_slice(&layout.hot_hdr_start.to_le_bytes());
    out.extend_from_slice(&layout.route_start.to_le_bytes());
    out.extend_from_slice(&layout.tail_start.to_le_bytes());
    out.extend_from_slice(&(spans.len() as i32).to_le_bytes());
    out.extend_from_slice(&layout.em_start.to_le_bytes());
    let em_meta_off = out.len();
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&layout.dict_start.to_le_bytes());
    let dict_meta_off = out.len();
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    let monthmap_meta_off =
        reserve_packed_range(&mut out, opts.enable_cow, ScopePackedRange::default());
    let dset_meta_off =
        reserve_packed_range(&mut out, version >= SIFT_SCOPE_CTREE_VER, layout.dset_rng);
    let lazy_meta_off =
        reserve_packed_range(&mut out, version >= SIFT_SCOPE_CTREE_VER, layout.lazy_rng);
    let opt_dir_meta_off = reserve_packed_range(
        &mut out,
        version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
        layout.opt_dir_rng,
    );

    // 1. Pack hot_hdr (LZ4 or raw fallback) with CRC32C.
    let mut hot_hdr_raw = Vec::with_capacity(hot_hdr_raw_len as usize);
    hot_hdr_raw
        .extend_from_slice(&raw_obj[layout.hot_hdr_start as usize..layout.dict_start as usize]);
    hot_hdr_raw.extend_from_slice(&raw_obj[layout.tail_start as usize..]);
    cth.hot_hdr_crc = crc32c(&hot_hdr_raw);
    cth.hot_hdr_off = out.len() as u32;
    if let Some(comp) = compress::try_lz4_compress(host, &hot_hdr_raw) {
        cth.hot_hdr_len = comp.len() as u32;
        out.extend_from_slice(&comp);
        if opts.prebuilt_hdr_pad && hot_hdr_raw.len() > comp.len() {
            let pad = (hot_hdr_raw.len() - comp.len()).min(SIFT_SCOPE_PREBUILT_HDR_PAD);
            out.resize(out.len() + pad, 0);
        }
    } else {
        cth.hot_hdr_len = hot_hdr_raw.len() as u32;
        out.extend_from_slice(&hot_hdr_raw);
    }

    // 2 & 3. Pack Hot & Cold chunks (or single compact blob for tiny objects).
    let mut stats = ChunkPackStats {
        version,
        total_chunks: nchunks,
        ..ChunkPackStats::default()
    };
    let inline_cap = SIFT_PAGE_PAYLOAD - 104 - 24;
    let can_compact = nchunks == 1
        && !opts.enable_cow
        && cold_data_len > 0
        && hot_data_len > 0
        && (cold_data_len + hot_data_len) as usize <= SIFT_SCOPE_COMPACT_BYTES
        && em_raw_len == 0
        && route_raw_len as usize <= SIFT_SCOPE_CHUNK_BYTES
        && layout.dset_rng.raw_len as usize <= SIFT_SCOPE_CHUNK_BYTES
        && layout.lazy_rng.raw_len as usize <= SIFT_SCOPE_CHUNK_BYTES
        && layout.opt_dir_rng.raw_len as usize <= SIFT_SCOPE_CHUNK_BYTES
        && dict_raw_len as usize <= SIFT_SCOPE_CHUNK_BYTES;

    let mut packed_compact = false;
    if can_compact {
        let total_body = (cold_data_len + hot_data_len) as usize;
        let (blob, whole_crc) = pack_single_chunk_blob(
            &raw_obj[..total_body],
            0,
            layout.cold_end,
            &spans,
            SIFT_SCOPE_PACK_LEVEL,
            host,
        );
        let dict_bound = if dict_raw_len > 0 {
            dict_raw_len as usize + 4 + ScopeSubChunk::WIRE_SIZE
        } else {
            0
        };
        if out.len() + blob.len() + dict_bound <= inline_cap {
            chunks[0].hot_off = out.len() as u64;
            chunks[0].hot_len = blob.len() as u32;
            chunks[0].hot_crc = whole_crc;
            chunks[0].cold_off = 0;
            chunks[0].cold_len = 0;
            chunks[0].cold_crc = 0;
            out.extend_from_slice(&blob);
            cth.cold_stream_off = out.len() as u64;
            packed_compact = true;
            stats.compact_single_blob = true;
            stats.rewritten_chunks = 1;
        }
    }

    if !packed_compact {
        pack_stream_chunks(
            raw_obj,
            &hot_segs,
            true,
            layout.cold_end,
            &spans,
            opts.chunk_dirty.as_deref(),
            old_tree,
            host,
            &mut chunks,
            &mut out,
            &mut stats,
        );
        cth.cold_stream_off = out.len() as u64;
        pack_stream_chunks(
            raw_obj,
            &cold_segs,
            false,
            layout.cold_end,
            &spans,
            opts.chunk_dirty.as_deref(),
            old_tree,
            host,
            &mut chunks,
            &mut out,
            &mut stats,
        );
    }

    // 4. Auxiliary streams: route, dset, lazy_groups, opt_dir, entity_month, dict.
    if route_raw_len > 0 {
        let rslice =
            &raw_obj[layout.route_start as usize..(layout.route_start + route_raw_len) as usize];
        let (blob, _) = pack_chunk_subchunks(
            rslice,
            layout.route_start,
            layout.cold_end,
            &spans,
            SIFT_SCOPE_BULK_LEVEL,
            host,
        );
        cth.reserved[0] = out.len() as u64;
        cth.reserved[1] = blob.len() as u64;
        out.extend_from_slice(&blob);
    }

    let mut dset_rng = layout.dset_rng;
    let mut lazy_rng = layout.lazy_rng;
    let mut opt_dir_rng = layout.opt_dir_rng;
    let opt_dir_slice = if opt_dir_rng.raw_len > 0 {
        Some(
            &raw_obj[opt_dir_rng.raw_off as usize
                ..(opt_dir_rng.raw_off + opt_dir_rng.raw_len) as usize],
        )
    } else {
        None
    };

    if version >= SIFT_SCOPE_CTREE_VER {
        pack_opt_sub_stream(
            raw_obj,
            opt_dir_slice,
            SIFT_OPT_STREAM_MAGIC_DSET,
            old_tree.and_then(|o| o.open_opt_sub_blob(o.dset_stream).ok()),
            host,
            &mut dset_rng,
            &mut out,
            &mut stats,
        )?;
        pack_opt_sub_stream(
            raw_obj,
            opt_dir_slice,
            SIFT_OPT_STREAM_MAGIC_GROUP,
            old_tree.and_then(|o| o.open_opt_sub_blob(o.lazy_groups).ok()),
            host,
            &mut lazy_rng,
            &mut out,
            &mut stats,
        )?;
    }

    if let Some(raw_od) = opt_dir_slice
        && version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT
    {
        let old_od = old_tree.and_then(|o| o.open_opt_dir_blob().ok());
        let od_blob = OptDirBlob::pack(raw_od, old_od.as_ref(), host);
        stats.opt_dir_blocks_reused = od_blob.blocks_reused;
        opt_dir_rng.blob_off = out.len() as u64;
        opt_dir_rng.blob_len = od_blob.bytes.len() as u64;
        out.extend_from_slice(&od_blob.bytes);
    }

    let mut em_off = 0u64;
    let mut em_len = 0u64;
    if em_raw_len > 0 {
        let em_slice = &raw_obj[layout.em_start as usize..(layout.em_start + em_raw_len) as usize];
        em_off = out.len() as u64;
        if opts.enable_cow && em_raw_len == layout.em_sec_len {
            let (packed_em, _) = pack_em_section(em_slice, host)?;
            em_len = packed_em.len() as u64;
            out.extend_from_slice(&packed_em);
        } else {
            let packed_em = pack_raw_subchunks(em_slice, SIFT_SCOPE_BULK_LEVEL, host);
            em_len = packed_em.len() as u64;
            out.extend_from_slice(&packed_em);
        }
    }

    let mut dict_off = 0u64;
    let mut dict_len = 0u64;
    if dict_raw_len > 0 {
        let dslice =
            &raw_obj[layout.dict_start as usize..(layout.dict_start + dict_raw_len) as usize];
        dict_off = out.len() as u64;
        let packed_dict = pack_raw_subchunks(dslice, SIFT_SCOPE_BULK_LEVEL, host);
        dict_len = packed_dict.len() as u64;
        out.extend_from_slice(&packed_dict);
    }

    // Back-patch header, chunk descriptors, and auxiliary offsets.
    let mut hdr_bytes = Vec::with_capacity(ScopeChunkTreeHdr::WIRE_SIZE);
    cth.encode(&mut hdr_bytes);
    out[..ScopeChunkTreeHdr::WIRE_SIZE].copy_from_slice(&hdr_bytes);

    let mut chunk_bytes = Vec::with_capacity(chunks.len() * ScopeKeyRangeChunk::WIRE_SIZE);
    for ch in &chunks {
        ch.encode(&mut chunk_bytes);
    }
    out[chunks_off as usize..chunks_off as usize + chunk_bytes.len()].copy_from_slice(&chunk_bytes);

    le::put_u64_at(&mut out, em_meta_off, em_off);
    le::put_u64_at(&mut out, em_meta_off + 8, em_len);
    le::put_u64_at(&mut out, dict_meta_off, dict_off);
    le::put_u64_at(&mut out, dict_meta_off + 8, dict_len);
    backpatch_packed_range(&mut out, monthmap_meta_off, ScopePackedRange::default());
    backpatch_packed_range(&mut out, dset_meta_off, dset_rng);
    backpatch_packed_range(&mut out, lazy_meta_off, lazy_rng);
    backpatch_packed_range(&mut out, opt_dir_meta_off, opt_dir_rng);

    let cow_dir = if opts.enable_cow {
        Some(ScopeCowDir {
            len: out.len() as u64,
            version: SIFT_SCOPE_COW_VERSION,
            spans: Vec::new(),
        })
    } else {
        None
    };

    let mut tree = ChunkTree::open(out, cow_dir, RelLocatorKey::default(), 1)?;
    tree.pack_stats = stats;
    Ok(tree)
}

#[allow(clippy::too_many_arguments)]
fn pack_stream_chunks(
    raw_obj: &[u8],
    segs: &[(u64, u64)],
    is_hot: bool,
    cold_end: u64,
    spans: &[ScopePlaneSpan],
    chunk_dirty: Option<&[bool]>,
    old_tree: Option<&ChunkTree>,
    host: Option<&dyn ScopeCodec>,
    chunks: &mut [ScopeKeyRangeChunk],
    out: &mut Vec<u8>,
    stats: &mut ChunkPackStats,
) {
    let total_stream: u64 = segs.iter().map(|&(_, l)| l).sum();
    let level = if (total_stream as usize) <= SIFT_SCOPE_COMPACT_BYTES {
        SIFT_SCOPE_PACK_LEVEL
    } else {
        SIFT_SCOPE_BULK_LEVEL
    };
    for (i, &(seg_off, seg_len)) in segs.iter().enumerate() {
        if seg_len == 0 {
            if is_hot {
                chunks[i].hot_off = out.len() as u64;
            } else {
                chunks[i].cold_off = out.len() as u64;
            }
            continue;
        }
        let dirty = chunk_dirty.and_then(|d| d.get(i).copied()).unwrap_or(true);
        let slice = &raw_obj[seg_off as usize..(seg_off + seg_len) as usize];
        let crc = crc32c(slice);
        if !dirty
            && let Some(old) = old_tree
            && let Some(och) = old.chunks.get(i)
        {
            let (o_off, o_len, o_raw_len, o_crc, o_raw_base) = if is_hot {
                (
                    och.hot_off,
                    och.hot_len,
                    och.hot_raw_len,
                    och.hot_crc,
                    old.cold_end + old.hot_start[i],
                )
            } else {
                (
                    och.cold_off,
                    och.cold_len,
                    och.cold_raw_len,
                    och.cold_crc,
                    old.cold_start[i],
                )
            };
            if o_raw_len == seg_len as u32
                && o_crc == crc
                && o_len > 0
                && spans_match_relative(o_raw_base, seg_off, seg_len as u32, &old.spans, spans)
            {
                let boff = o_off as usize;
                let blen = o_len as usize;
                if boff + blen <= old.packed.len() {
                    if is_hot {
                        chunks[i].hot_off = out.len() as u64;
                        chunks[i].hot_len = o_len;
                        chunks[i].hot_crc = crc;
                        stats.reused_chunks += 1;
                    } else {
                        chunks[i].cold_off = out.len() as u64;
                        chunks[i].cold_len = o_len;
                        chunks[i].cold_crc = crc;
                    }
                    out.extend_from_slice(&old.packed[boff..boff + blen]);
                    continue;
                }
            }
        }
        let (blob, _) = pack_chunk_subchunks(slice, seg_off, cold_end, spans, level, host);
        if is_hot {
            chunks[i].hot_off = out.len() as u64;
            chunks[i].hot_len = blob.len() as u32;
            chunks[i].hot_crc = crc;
            stats.rewritten_chunks += 1;
        } else {
            chunks[i].cold_off = out.len() as u64;
            chunks[i].cold_len = blob.len() as u32;
            chunks[i].cold_crc = crc;
        }
        out.extend_from_slice(&blob);
    }
}

fn reserve_packed_range(out: &mut Vec<u8>, enabled: bool, rng: ScopePackedRange) -> Option<usize> {
    if !enabled {
        return None;
    }
    let off = out.len();
    rng.encode(out);
    Some(off)
}

fn backpatch_packed_range(out: &mut [u8], meta_off: Option<usize>, rng: ScopePackedRange) {
    if let Some(off) = meta_off {
        let mut b = Vec::with_capacity(ScopePackedRange::WIRE_SIZE);
        rng.encode(&mut b);
        out[off..off + b.len()].copy_from_slice(&b);
    }
}

#[allow(clippy::too_many_arguments)]
fn pack_opt_sub_stream(
    raw_obj: &[u8],
    opt_dir_slice: Option<&[u8]>,
    magic: u32,
    old_sub: Option<OptSubChunkBlob>,
    host: Option<&dyn ScopeCodec>,
    rng: &mut ScopePackedRange,
    out: &mut Vec<u8>,
    stats: &mut ChunkPackStats,
) -> Result<(), SiftError> {
    if rng.raw_len == 0 {
        return Ok(());
    }
    let raw_pay = &raw_obj[rng.raw_off as usize..(rng.raw_off + rng.raw_len) as usize];
    let blob = OptSubChunkBlob::pack(
        raw_pay,
        opt_dir_slice,
        magic,
        SIFT_SCOPE_BULK_LEVEL,
        old_sub.as_ref(),
        host,
    )?;
    stats.opt_subchunks_reused += blob.subchunks_reused;
    rng.blob_off = out.len() as u64;
    rng.blob_len = blob.bytes.len() as u64;
    out.extend_from_slice(&blob.bytes);
    Ok(())
}

fn inspect_raw_scope_object(raw_obj: &[u8]) -> Result<RawScopeLayout, SiftError> {
    let (tr, dir) = parse_raw_scope_sections(raw_obj)?;
    let mut cold_end = None;
    let mut hot_hdr_start = None;
    let mut dict_start = None;
    let mut em_start = None;
    let mut em_sec_len = 0u64;
    let mut route_start = None;
    let mut tail_start = tr.dir_off;
    let mut dset_rng = ScopePackedRange::default();
    let mut lazy_rng = ScopePackedRange::default();
    let mut opt_dir_rng = ScopePackedRange::default();

    let raw_range = |off, len| ScopePackedRange {
        raw_off: off,
        raw_len: len,
        blob_off: 0,
        blob_len: 0,
    };
    for e in dir {
        match SiftSectionTag::from_u16(e.tag) {
            Some(SiftSectionTag::SecScopeL2) => {
                cold_end.get_or_insert(e.off);
            }
            Some(SiftSectionTag::SecScopeKeydir) => {
                hot_hdr_start.get_or_insert(e.off);
            }
            Some(SiftSectionTag::SecScopeHdr) => {
                tail_start = tail_start.min(e.off);
            }
            Some(SiftSectionTag::SecScopeDict) => {
                dict_start.get_or_insert(e.off);
            }
            Some(SiftSectionTag::SecScopeEntRoute | SiftSectionTag::SecScopeMemberKeys) => {
                route_start.get_or_insert(e.off);
            }
            Some(SiftSectionTag::SecScopeDsetStreams) => dset_rng = raw_range(e.off, e.len),
            Some(SiftSectionTag::SecScopeLazyGroups) => lazy_rng = raw_range(e.off, e.len),
            Some(SiftSectionTag::SecScopeOptDir) => opt_dir_rng = raw_range(e.off, e.len),
            _ => {
                if e.tag == 0x040F && em_start.is_none() {
                    em_start = Some(e.off);
                    em_sec_len = e.len;
                }
            }
        }
    }

    let opt_start_any = if dset_rng.raw_len > 0 {
        dset_rng.raw_off
    } else if lazy_rng.raw_len > 0 {
        lazy_rng.raw_off
    } else if opt_dir_rng.raw_len > 0 {
        opt_dir_rng.raw_off
    } else {
        tail_start
    };
    let em_end = em_start.map(|s| s + em_sec_len);
    let route_start = match (route_start, em_end) {
        (Some(rs), _) => rs.min(tail_start),
        (None, Some(ee)) if ee <= tail_start => ee,
        _ => opt_start_any.min(tail_start),
    };
    let mut opt_start = tail_start;
    for r in [dset_rng, lazy_rng, opt_dir_rng] {
        if r.raw_len > 0 && r.raw_off >= route_start {
            opt_start = opt_start.min(r.raw_off);
        }
    }
    let em_start = em_start.unwrap_or(route_start).min(route_start);
    let dict_start = dict_start.unwrap_or(em_start).min(em_start);
    let hot_hdr_start = hot_hdr_start.unwrap_or(dict_start).min(dict_start);
    let cold_end = cold_end.unwrap_or(hot_hdr_start).min(hot_hdr_start);

    Ok(RawScopeLayout {
        cold_end,
        hot_hdr_start,
        dict_start,
        em_start,
        em_sec_len,
        route_start,
        opt_start,
        tail_start,
        dset_rng,
        lazy_rng,
        opt_dir_rng,
    })
}

fn split_even_ranges(start: u64, len: u64, nchunks: u16) -> Vec<(u64, u64)> {
    let n = usize::from(nchunks.max(1));
    let mut out = Vec::with_capacity(n);
    let mut cur = start;
    let base = len / (n as u64);
    let rem = (len % (n as u64)) as usize;
    for i in 0..n {
        let take = base + u64::from(i < rem);
        out.push((cur, take));
        cur += take;
    }
    out
}

fn compress_subchunk_slice(
    slice: &[u8],
    raw_off: u64,
    cold_end: u64,
    spans: &[ScopePlaneSpan],
    level: i32,
    prefer_cold_pack_level: bool,
    host: Option<&dyn ScopeCodec>,
) -> (Vec<u8>, u32, u32) {
    let crc = crc32c(slice);
    let mut work = vec![0u8; slice.len()];
    let mut planes = vec![0u8; slice.len()];
    let l1_delta = !spans.is_empty()
        && l1_exact_delta(
            &mut work,
            slice,
            raw_off,
            slice.len() as u32,
            cold_end,
            spans,
            true,
        );
    let zsrc = if l1_delta { work.as_slice() } else { slice };
    let transposed = !spans.is_empty()
        && chunk_planes(&mut planes, zsrc, raw_off, slice.len() as u32, spans, true);
    let final_src = if transposed { planes.as_slice() } else { zsrc };
    let zlevel = if prefer_cold_pack_level && transposed && raw_off < cold_end {
        SIFT_SCOPE_PACK_LEVEL
    } else {
        level
    };
    if let Some(comp) = compress::try_zstd_compress(host, zlevel, final_src) {
        let flags = (if transposed { SIFT_SCOPE_SUB_PLANES } else { 0 })
            | (if l1_delta { SIFT_SCOPE_SUB_L1_DELTA } else { 0 });
        (comp, flags, crc)
    } else {
        (slice.to_vec(), 0u32, crc)
    }
}

fn pack_single_chunk_blob(
    raw: &[u8],
    raw_base_off: u64,
    cold_end: u64,
    spans: &[ScopePlaneSpan],
    level: i32,
    host: Option<&dyn ScopeCodec>,
) -> (Vec<u8>, u32) {
    let (body, flags, crc) =
        compress_subchunk_slice(raw, raw_base_off, cold_end, spans, level, true, host);
    let sub = ScopeSubChunk {
        off: (4 + ScopeSubChunk::WIRE_SIZE) as u64,
        len: (body.len() as u32) | flags,
        crc,
    };
    let mut out = Vec::with_capacity(4 + ScopeSubChunk::WIRE_SIZE + body.len());
    out.extend_from_slice(&1u32.to_le_bytes());
    sub.encode(&mut out);
    out.extend_from_slice(&body);
    (out, crc)
}

fn pack_chunk_subchunks(
    raw: &[u8],
    raw_base_off: u64,
    cold_end: u64,
    spans: &[ScopePlaneSpan],
    level: i32,
    host: Option<&dyn ScopeCodec>,
) -> (Vec<u8>, u32) {
    let whole_crc = crc32c(raw);
    if raw.len() <= SIFT_SCOPE_CHUNK_BYTES {
        return pack_single_chunk_blob(raw, raw_base_off, cold_end, spans, level, host);
    }
    let nsub = raw.len().div_ceil(SIFT_SCOPE_CHUNK_BYTES);
    let hdr_bytes = 4 + nsub * ScopeSubChunk::WIRE_SIZE;
    let mut index = Vec::with_capacity(nsub);
    let mut payload = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let end = (pos + SIFT_SCOPE_CHUNK_BYTES).min(raw.len());
        let slice = &raw[pos..end];
        let (body, flags, sub_crc) = compress_subchunk_slice(
            slice,
            raw_base_off + pos as u64,
            cold_end,
            spans,
            level,
            false,
            host,
        );
        let blob_off = (hdr_bytes + payload.len()) as u64;
        payload.extend_from_slice(&body);
        index.push(ScopeSubChunk {
            off: blob_off,
            len: (body.len() as u32) | flags,
            crc: sub_crc,
        });
        pos = end;
    }
    let mut out = Vec::with_capacity(hdr_bytes + payload.len());
    out.extend_from_slice(&(nsub as u32).to_le_bytes());
    for sc in index {
        sc.encode(&mut out);
    }
    out.extend_from_slice(&payload);
    (out, whole_crc)
}
