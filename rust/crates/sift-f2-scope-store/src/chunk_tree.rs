//! Format 2.0–2.5 `SCT2` v4..v6 Chunked Hot/Cold CoW Tree (`ChunkTree`)
//! opener, random-access reader, verifier, and cursor navigation (`ScopeChunkCursor`).

use std::sync::Arc;

use sift_f2_cube::ent_month::{EM_ENTRY_SIZE, SiftScopeEntityMonthEntry};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::chunk_pack::pack_chunk_tree;
use crate::chunk_planes::{
    SIFT_SCOPE_SECTIONS_CAP, ScopePlaneSpan, chunk_planes, l1_exact_delta, spans_valid,
};
use crate::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_CTREE_MAGIC, SIFT_SCOPE_CTREE_MAX_CHUNKS,
    SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SCOPE_CTREE_VER_V4,
    SIFT_SCOPE_STREAM_COLD_BASE, SIFT_SCOPE_STREAM_COMPACT, SIFT_SCOPE_STREAM_DICT,
    SIFT_SCOPE_STREAM_EM, SIFT_SCOPE_STREAM_EM_RANGE, SIFT_SCOPE_STREAM_HOT_BASE,
    SIFT_SCOPE_STREAM_HOT_HDR, SIFT_SCOPE_STREAM_MONTHMAP, SIFT_SCOPE_STREAM_ROUTE,
    ScopeChunkTreeHdr, ScopeCowDir, ScopeEmSpan, ScopeKeyRangeChunk, ScopePackedRange,
    ScopeSubChunk, decode_em_span, extent_slots_for_version,
};
use crate::hot_cache::{HotCache, HotSubKey, RelLocatorKey};
use crate::opt_dir::{OptDirBlob, OptDirReader, OptSubChunkBlob, OptSubChunkReader};
use crate::{compress, corrupt, le, range_within};

/// Options controlling `SCT2` v4..v6 chunk-tree packing.
#[derive(Clone, Debug)]
pub struct ChunkTreePackOptions {
    /// Target `SCT2` version (`4`, `5`, or `6`; auto-upgraded to `6` if `SEC_SCOPE_OPT_DIR` present).
    pub version: u16,
    /// Desired number of key-range chunks (`1..=1024`).
    pub target_chunks: u16,
    /// Optional per-chunk dirty mask when reusing chunks from an old `ChunkTree`.
    pub chunk_dirty: Option<Vec<bool>>,
    /// Reserve zero-pad headroom after `hot_hdr` for CIC in-place flip (`SIFT_SCOPE_PREBUILT_HDR_PAD`).
    pub prebuilt_hdr_pad: bool,
    /// Enable CoW span directory metadata slot (`monthmap` range + EM span packing).
    pub enable_cow: bool,
    /// Optional `(key_lo, key_hi, key_first, key_count)` ranges per chunk.
    pub key_ranges: Vec<(i64, i64, u32, u32)>,
}

impl Default for ChunkTreePackOptions {
    fn default() -> Self {
        Self {
            version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
            target_chunks: 1,
            chunk_dirty: None,
            prebuilt_hdr_pad: false,
            enable_cow: false,
            key_ranges: Vec::new(),
        }
    }
}

/// Statistics captured during a `ChunkTree::pack` operation.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkPackStats {
    pub version: u16,
    pub total_chunks: u16,
    pub reused_chunks: u16,
    pub rewritten_chunks: u16,
    pub opt_dir_blocks_reused: u32,
    pub opt_subchunks_reused: u32,
    pub compact_single_blob: bool,
}

/// Decoded & opened `SCT2` v4..v6 chunk tree supporting random-access reads,
/// full CRC32C verification, hot-cache acceleration, and entity-month lookups.
#[derive(Clone, Debug)]
pub struct ChunkTree {
    pub hdr: ScopeChunkTreeHdr,
    pub packed: Vec<u8>,
    pub cow_dir: Option<ScopeCowDir>,
    pub spans: Vec<ScopePlaneSpan>,
    pub chunks: Vec<ScopeKeyRangeChunk>,
    pub hot_start: Vec<u64>,
    pub cold_start: Vec<u64>,
    pub key_chunks: Vec<u16>,
    pub key_chunk_max_hi: Vec<i64>,
    pub cold_end: u64,
    pub hot_hdr_start: u64,
    pub dict_start: u64,
    pub dict_off: u64,
    pub dict_len: u64,
    pub em_start: u64,
    pub em_off: u64,
    pub em_len: u64,
    pub em_spans: Vec<ScopeEmSpan>,
    pub route_start: u64,
    pub tail_start: u64,
    pub monthmap: ScopePackedRange,
    pub dset_stream: ScopePackedRange,
    pub lazy_groups: ScopePackedRange,
    pub opt_dir: ScopePackedRange,
    pub locator: RelLocatorKey,
    pub part_gen: u64,
    pub pack_stats: ChunkPackStats,
}

impl ChunkTree {
    /// Packs a flat `SCM6` scope object into an `SCT2` v4..v6 chunk tree matching
    /// `sift_scope_ctree_pack_ex`.
    pub fn pack(
        raw_obj: &[u8],
        opts: &ChunkTreePackOptions,
        old_tree: Option<&Self>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Self, SiftError> {
        pack_chunk_tree(raw_obj, opts, old_tree, host)
    }

    /// Opens and validates an `SCT2` v4..v6 packed chunk tree (`sift_scope_ctree_open`).
    pub fn open(
        packed: Vec<u8>,
        cow_dir: Option<ScopeCowDir>,
        locator: RelLocatorKey,
        part_gen: u64,
    ) -> Result<Self, SiftError> {
        let packed_len = packed.len() as u64;
        if packed.len() < ScopeChunkTreeHdr::WIRE_SIZE {
            return Err(corrupt("truncated SCT2 header"));
        }
        let hdr = ScopeChunkTreeHdr::decode(&packed)?;
        if hdr.magic != SIFT_SCOPE_CTREE_MAGIC
            || (hdr.version != SIFT_SCOPE_CTREE_VER_V4
                && hdr.version != SIFT_SCOPE_CTREE_VER
                && hdr.version != SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
            || hdr.nchunks == 0
            || usize::from(hdr.nchunks) > SIFT_SCOPE_CTREE_MAX_CHUNKS
        {
            return Err(corrupt("invalid SCT2 header magic/version/nchunks"));
        }
        let hdr_sz = ScopeChunkTreeHdr::WIRE_SIZE as u64;
        if hdr.chunks_off < hdr_sz
            || hdr.chunks_off > u64::from(hdr.hot_hdr_off)
            || !(hdr.chunks_off - hdr_sz).is_multiple_of(ScopePlaneSpan::WIRE_SIZE as u64)
        {
            return Err(corrupt("invalid SCT2 chunks_off alignment"));
        }
        let nspans = ((hdr.chunks_off - hdr_sz) / (ScopePlaneSpan::WIRE_SIZE as u64)) as usize;
        if nspans > SIFT_SCOPE_SECTIONS_CAP {
            return Err(corrupt("SCT2 plane span count exceeds cap"));
        }
        let mut need = hdr.chunks_off
            + u64::from(hdr.nchunks) * (ScopeKeyRangeChunk::WIRE_SIZE as u64)
            + 4 * 8
            + 4
            + 6 * 8;
        if cow_dir.is_some() {
            need += ScopePackedRange::WIRE_SIZE as u64;
        }
        if hdr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            need += 3 * (ScopePackedRange::WIRE_SIZE as u64);
        } else if hdr.version >= SIFT_SCOPE_CTREE_VER {
            need += 2 * (ScopePackedRange::WIRE_SIZE as u64);
        }
        if u64::from(hdr.hot_hdr_off) < need || u64::from(hdr.hot_hdr_off) > packed_len {
            return Err(corrupt("SCT2 hot_hdr_off out of bounds"));
        }

        let mut spans = Vec::with_capacity(nspans);
        for i in 0..nspans {
            let at = ScopeChunkTreeHdr::WIRE_SIZE + i * ScopePlaneSpan::WIRE_SIZE;
            spans.push(ScopePlaneSpan::decode(
                &packed[at..at + ScopePlaneSpan::WIRE_SIZE],
            )?);
        }
        let mut chunks = Vec::with_capacity(usize::from(hdr.nchunks));
        for i in 0..usize::from(hdr.nchunks) {
            let at = hdr.chunks_off as usize + i * ScopeKeyRangeChunk::WIRE_SIZE;
            chunks.push(ScopeKeyRangeChunk::decode(
                &packed[at..at + ScopeKeyRangeChunk::WIRE_SIZE],
            )?);
        }
        let mut at =
            hdr.chunks_off as usize + usize::from(hdr.nchunks) * ScopeKeyRangeChunk::WIRE_SIZE;
        let cold_end = le::u64_at(&packed, at);
        at += 8;
        let hot_hdr_start = le::u64_at(&packed, at);
        at += 8;
        let route_start = le::u64_at(&packed, at);
        at += 8;
        let tail_start = le::u64_at(&packed, at);
        at += 8;
        at += 4; // nspans i32
        let em_start = le::u64_at(&packed, at);
        at += 8;
        let em_off = le::u64_at(&packed, at);
        at += 8;
        let em_len = le::u64_at(&packed, at);
        at += 8;
        let dict_start = le::u64_at(&packed, at);
        at += 8;
        let dict_off = le::u64_at(&packed, at);
        at += 8;
        let dict_len = le::u64_at(&packed, at);
        at += 8;

        let monthmap = if cow_dir.is_some() {
            let r = ScopePackedRange::decode(&packed[at..at + ScopePackedRange::WIRE_SIZE])?;
            at += ScopePackedRange::WIRE_SIZE;
            r
        } else {
            ScopePackedRange::default()
        };
        let (dset_stream, lazy_groups, opt_dir) = if hdr.version >= SIFT_SCOPE_CTREE_VER {
            let ds = ScopePackedRange::decode(&packed[at..at + ScopePackedRange::WIRE_SIZE])?;
            at += ScopePackedRange::WIRE_SIZE;
            let lg = ScopePackedRange::decode(&packed[at..at + ScopePackedRange::WIRE_SIZE])?;
            at += ScopePackedRange::WIRE_SIZE;
            let od = if hdr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
                ScopePackedRange::decode(&packed[at..at + ScopePackedRange::WIRE_SIZE])?
            } else {
                ScopePackedRange::default()
            };
            (ds, lg, od)
        } else {
            (
                ScopePackedRange::default(),
                ScopePackedRange::default(),
                ScopePackedRange::default(),
            )
        };

        if cold_end > hot_hdr_start
            || hot_hdr_start > dict_start
            || dict_start > em_start
            || em_start > route_start
            || route_start > tail_start
            || tail_start > hdr.raw_total_len
        {
            return Err(corrupt("SCT2 section boundary ordering invalid"));
        }

        let mut hot_start = vec![0u64; usize::from(hdr.nchunks) + 1];
        let mut cold_start = vec![0u64; usize::from(hdr.nchunks) + 1];
        let mut key_chunks: Vec<u16> = Vec::new();
        for (c, ch) in chunks.iter().enumerate() {
            hot_start[c + 1] = hot_start[c] + u64::from(ch.hot_raw_len);
            cold_start[c + 1] = cold_start[c] + u64::from(ch.cold_raw_len);
            if ch.key_count > 0 {
                key_chunks.push(c as u16);
            }
        }
        key_chunks.sort_by_key(|&c| chunks[usize::from(c)].key_lo);
        let mut key_chunk_max_hi: Vec<i64> = Vec::with_capacity(key_chunks.len());
        for (i, &c) in key_chunks.iter().enumerate() {
            let hi = chunks[usize::from(c)].key_hi;
            let prev = if i == 0 {
                hi
            } else {
                key_chunk_max_hi[i - 1].max(hi)
            };
            key_chunk_max_hi.push(prev);
        }

        if hot_start[usize::from(hdr.nchunks)] != hot_hdr_start - cold_end
            || cold_start[usize::from(hdr.nchunks)] != cold_end
        {
            return Err(corrupt(
                "SCT2 hot/cold raw lengths do not sum to stream bounds",
            ));
        }
        if !range_within(
            u64::from(hdr.hot_hdr_off),
            u64::from(hdr.hot_hdr_len),
            packed_len,
        ) || (dict_start - hot_hdr_start) + (hdr.raw_total_len - tail_start)
            != u64::from(hdr.hot_hdr_raw_len)
            || !spans_valid(&spans, hdr.raw_total_len)
        {
            return Err(corrupt("SCT2 hot_hdr or plane spans out of bounds"));
        }

        for r in [monthmap, dset_stream, lazy_groups, opt_dir] {
            if r.raw_len > 0
                && (!range_within(r.raw_off, r.raw_len, hdr.raw_total_len)
                    || !range_within(r.blob_off, r.blob_len, packed_len))
            {
                return Err(corrupt("SCT2 packed auxiliary range out of bounds"));
            }
        }

        let em_spans = if cow_dir.is_some() && em_start < route_start {
            parse_em_span_directory(&packed, em_off, em_len, route_start - em_start)?
        } else {
            Vec::new()
        };

        Ok(Self {
            hdr,
            packed,
            cow_dir,
            spans,
            chunks,
            hot_start,
            cold_start,
            key_chunks,
            key_chunk_max_hi,
            cold_end,
            hot_hdr_start,
            dict_start,
            dict_off,
            dict_len,
            em_start,
            em_off,
            em_len,
            em_spans,
            route_start,
            tail_start,
            monthmap,
            dset_stream,
            lazy_groups,
            opt_dir,
            locator,
            part_gen,
            pack_stats: ChunkPackStats::default(),
        })
    }

    #[inline]
    pub const fn extent_slots(&self) -> u32 {
        extent_slots_for_version(self.hdr.version, self.hdr.nchunks)
    }

    #[inline]
    pub const fn raw_len(&self) -> u64 {
        self.hdr.raw_total_len
    }

    /// Returns indices of key-range chunks whose `[key_lo, key_hi]` may contain `scope_key`.
    pub fn find_chunks_for_key(&self, scope_key: i64) -> Vec<u16> {
        let mut out = Vec::new();
        for &c in &self.key_chunks {
            let ch = &self.chunks[usize::from(c)];
            if ch.key_lo > scope_key {
                break;
            }
            if scope_key <= ch.key_hi {
                out.push(c);
            }
        }
        out
    }

    pub fn open_opt_dir_blob(&self) -> Result<OptDirBlob, SiftError> {
        if self.opt_dir.raw_len == 0 {
            return Err(corrupt("SCT2 tree has no SEC_SCOPE_OPT_DIR"));
        }
        let s = self.opt_dir.blob_off as usize;
        let e = s + self.opt_dir.blob_len as usize;
        OptDirBlob::parse(self.packed[s..e].to_vec(), self.opt_dir.raw_len)
    }

    pub fn open_opt_sub_blob(&self, rng: ScopePackedRange) -> Result<OptSubChunkBlob, SiftError> {
        if rng.raw_len == 0 {
            return Err(corrupt("SCT2 tree has no opt sub-chunk range"));
        }
        let s = rng.blob_off as usize;
        let e = s + rng.blob_len as usize;
        OptSubChunkBlob::parse(self.packed[s..e].to_vec(), rng.raw_len)
    }

    /// Reads an arbitrary byte range `[off, off + dst.len())` from the virtual
    /// uncompressed `SCM6` scope object (`sift_ctree_read`), optionally consulting
    /// and populating [`HotCache`].
    pub fn read_at(
        &self,
        mut off: u64,
        mut dst: &mut [u8],
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
        verify: bool,
    ) -> Result<(), SiftError> {
        if !range_within(off, dst.len() as u64, self.hdr.raw_total_len) {
            return Err(corrupt("SCT2 read out of range"));
        }
        while !dst.is_empty() {
            let take: usize;
            if off >= self.tail_start {
                let local = (self.dict_start - self.hot_hdr_start) + (off - self.tail_start);
                take = dst.len().min((self.hdr.raw_total_len - off) as usize);
                self.read_hot_hdr(local, &mut dst[..take], hot_cache, host, verify)?;
            } else if self.opt_dir.contains(off) {
                take = dst
                    .len()
                    .min((self.opt_dir.raw_off + self.opt_dir.raw_len - off) as usize);
                let blob = self.open_opt_dir_blob()?;
                let mut reader = OptDirReader::new(&blob);
                reader.read_at(off - self.opt_dir.raw_off, &mut dst[..take], host, verify)?;
            } else if self.lazy_groups.contains(off) {
                take = self.read_opt_sub_range(self.lazy_groups, off, dst, host, verify)?;
            } else if self.dset_stream.contains(off) {
                take = self.read_opt_sub_range(self.dset_stream, off, dst, host, verify)?;
            } else if off >= self.route_start {
                let mut route_end = self.tail_start;
                for r in [self.dset_stream, self.lazy_groups, self.opt_dir] {
                    if r.raw_len > 0 && r.raw_off >= self.route_start {
                        route_end = route_end.min(r.raw_off);
                    }
                }
                if off >= route_end {
                    let mut next = self.tail_start;
                    for r in [self.dset_stream, self.lazy_groups, self.opt_dir] {
                        if r.raw_len > 0 && r.raw_off > off {
                            next = next.min(r.raw_off);
                        }
                    }
                    take = dst.len().min((next - off) as usize);
                    dst[..take].fill(0);
                } else {
                    take = dst.len().min((route_end - off) as usize);
                    self.read_sub_stream(
                        SIFT_SCOPE_STREAM_ROUTE,
                        self.hdr.reserved[0],
                        self.hdr.reserved[1],
                        route_end - self.route_start,
                        self.route_start,
                        true,
                        off - self.route_start,
                        &mut dst[..take],
                        hot_cache,
                        host,
                        verify,
                    )?;
                }
            } else if off >= self.em_start {
                take = dst.len().min((self.route_start - off) as usize);
                if !self.em_spans.is_empty() {
                    self.read_em_ranges(
                        off - self.em_start,
                        &mut dst[..take],
                        hot_cache,
                        host,
                        verify,
                    )?;
                } else {
                    self.read_sub_stream(
                        SIFT_SCOPE_STREAM_EM,
                        self.em_off,
                        self.em_len,
                        self.route_start - self.em_start,
                        0,
                        false,
                        off - self.em_start,
                        &mut dst[..take],
                        hot_cache,
                        host,
                        verify,
                    )?;
                }
            } else if off >= self.dict_start {
                take = dst.len().min((self.em_start - off) as usize);
                self.read_sub_stream(
                    SIFT_SCOPE_STREAM_DICT,
                    self.dict_off,
                    self.dict_len,
                    self.em_start - self.dict_start,
                    0,
                    false,
                    off - self.dict_start,
                    &mut dst[..take],
                    hot_cache,
                    host,
                    verify,
                )?;
            } else if off >= self.hot_hdr_start {
                take = dst.len().min((self.dict_start - off) as usize);
                self.read_hot_hdr(
                    off - self.hot_hdr_start,
                    &mut dst[..take],
                    hot_cache,
                    host,
                    verify,
                )?;
            } else if self.monthmap.contains(off) {
                take = dst
                    .len()
                    .min((self.monthmap.raw_off + self.monthmap.raw_len - off) as usize);
                self.read_sub_stream(
                    SIFT_SCOPE_STREAM_MONTHMAP,
                    self.monthmap.blob_off,
                    self.monthmap.blob_len,
                    self.monthmap.raw_len,
                    0,
                    false,
                    off - self.monthmap.raw_off,
                    &mut dst[..take],
                    hot_cache,
                    host,
                    verify,
                )?;
            } else if self.hdr.nchunks == 1
                && self.chunks[0].cold_raw_len > 0
                && self.chunks[0].cold_len == 0
                && self.chunks[0].hot_len > 0
            {
                take = dst.len().min((self.hot_hdr_start - off) as usize);
                self.read_sub_stream(
                    SIFT_SCOPE_STREAM_COMPACT,
                    self.chunks[0].hot_off,
                    u64::from(self.chunks[0].hot_len),
                    self.hot_hdr_start,
                    0,
                    true,
                    off,
                    &mut dst[..take],
                    hot_cache,
                    host,
                    verify,
                )?;
            } else if off >= self.cold_end {
                take = self.read_key_range_stream(true, off, dst, hot_cache, host, verify)?;
            } else {
                take = self.read_key_range_stream(false, off, dst, hot_cache, host, verify)?;
            }
            off += take as u64;
            dst = &mut dst[take..];
        }
        Ok(())
    }

    pub fn read_all(
        &self,
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; self.hdr.raw_total_len as usize];
        self.read_at(0, &mut out, hot_cache, host, false)?;
        Ok(out)
    }

    /// Reads and verifies every byte and CRC32C of the `SCT2` tree directly from
    /// backing bytes, bypassing all caches (`sift_scope_ctree_verify`).
    pub fn verify(&self, host: Option<&dyn ScopeCodec>) -> Result<(), SiftError> {
        let mut out = vec![0u8; self.hdr.raw_total_len as usize];
        self.read_at(0, &mut out, None, host, true)?;
        if self.opt_dir.raw_len > 0 {
            let blob = self.open_opt_dir_blob()?;
            OptDirReader::new(&blob).verify_all(host)?;
        }
        for rng in [self.dset_stream, self.lazy_groups] {
            if rng.raw_len > 0 {
                let blob = self.open_opt_sub_blob(rng)?;
                OptSubChunkReader::new(&blob).verify_all(host)?;
            }
        }
        Ok(())
    }

    fn read_opt_sub_range(
        &self,
        rng: ScopePackedRange,
        off: u64,
        dst: &mut [u8],
        host: Option<&dyn ScopeCodec>,
        verify: bool,
    ) -> Result<usize, SiftError> {
        let take = dst.len().min((rng.raw_off + rng.raw_len - off) as usize);
        let blob = self.open_opt_sub_blob(rng)?;
        OptSubChunkReader::new(&blob).read_at(off - rng.raw_off, &mut dst[..take], host, verify)?;
        Ok(take)
    }

    fn read_key_range_stream(
        &self,
        is_hot: bool,
        off: u64,
        dst: &mut [u8],
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
        verify: bool,
    ) -> Result<usize, SiftError> {
        let (rel, starts, base_id, raw_origin) = if is_hot {
            (
                off - self.cold_end,
                &self.hot_start,
                SIFT_SCOPE_STREAM_HOT_BASE,
                self.cold_end,
            )
        } else {
            (off, &self.cold_start, SIFT_SCOPE_STREAM_COLD_BASE, 0)
        };
        let c = chunk_idx_for_off(starts, rel);
        let s0 = starts[c];
        let s1 = starts[c + 1];
        let ch = &self.chunks[c];
        let (blob_off, blob_len, raw_len) = if is_hot {
            (ch.hot_off, u64::from(ch.hot_len), u64::from(ch.hot_raw_len))
        } else {
            (
                ch.cold_off,
                u64::from(ch.cold_len),
                u64::from(ch.cold_raw_len),
            )
        };
        let take = dst.len().min((s1 - rel) as usize);
        self.read_sub_stream(
            base_id + c as u32,
            blob_off,
            blob_len,
            raw_len,
            raw_origin + s0,
            true,
            rel - s0,
            &mut dst[..take],
            hot_cache,
            host,
            verify,
        )?;
        Ok(take)
    }

    pub fn cursor(&self) -> ScopeChunkCursor<'_> {
        ScopeChunkCursor { tree: self, pos: 0 }
    }

    fn read_hot_hdr(
        &self,
        local: u64,
        dst: &mut [u8],
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
        verify: bool,
    ) -> Result<(), SiftError> {
        let raw_len = self.hdr.hot_hdr_raw_len as usize;
        if !range_within(local, dst.len() as u64, raw_len as u64) {
            return Err(corrupt("SCT2 hot_hdr read out of range"));
        }
        let key = HotSubKey {
            locator: self.locator,
            chunk_gen: self.part_gen,
            stream_id: SIFT_SCOPE_STREAM_HOT_HDR,
            sub_idx: self.hdr.hot_hdr_crc,
        };
        if !verify
            && let Some(hc) = hot_cache
            && let Some(cached) = hc.get_sub(key, Some(raw_len))
        {
            dst.copy_from_slice(&cached[local as usize..local as usize + dst.len()]);
            return Ok(());
        }
        let off = self.hdr.hot_hdr_off as usize;
        let clen = self.hdr.hot_hdr_len as usize;
        let src = self
            .packed
            .get(off..off + clen)
            .ok_or_else(|| corrupt("truncated SCT2 hot_hdr"))?;
        let mut raw = vec![0u8; raw_len];
        if clen == raw_len {
            raw.copy_from_slice(src);
        } else {
            compress::lz4_decompress_exact(host, src, &mut raw)?;
        }
        if crc32c(&raw) != self.hdr.hot_hdr_crc {
            return Err(corrupt("SCT2 hot_hdr CRC32C mismatch"));
        }
        dst.copy_from_slice(&raw[local as usize..local as usize + dst.len()]);
        if !verify && let Some(hc) = hot_cache {
            let _ = hc.put_sub(key, Arc::from(raw));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn read_sub_stream(
        &self,
        stream_id: u32,
        blob_off: u64,
        blob_len: u64,
        stream_raw_len: u64,
        plane_base_off: u64,
        use_planes: bool,
        mut local: u64,
        mut dst: &mut [u8],
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
        verify: bool,
    ) -> Result<(), SiftError> {
        if dst.is_empty() || stream_raw_len == 0 {
            return Ok(());
        }
        let blob_end = blob_off
            .checked_add(blob_len)
            .ok_or_else(|| corrupt("SCT2 blob offset overflow"))?;
        let blob = self
            .packed
            .get(blob_off as usize..blob_end as usize)
            .ok_or_else(|| corrupt("SCT2 sub-chunk blob out of bounds"))?;
        if blob.len() < 4 {
            return Err(corrupt("truncated SCT2 sub-chunk count"));
        }
        let nsub = le::u32_at(blob, 0) as u64;
        let want_nsub = stream_raw_len.div_ceil(SIFT_SCOPE_CHUNK_BYTES as u64);
        if nsub != want_nsub || 4 + nsub * (ScopeSubChunk::WIRE_SIZE as u64) > blob_len {
            return Err(corrupt("invalid SCT2 sub-chunk directory"));
        }

        while !dst.is_empty() {
            let sub_idx = (local / SIFT_SCOPE_CHUNK_BYTES as u64) as u32;
            let in_sub = (local % SIFT_SCOPE_CHUNK_BYTES as u64) as usize;
            let sub_raw_len = (SIFT_SCOPE_CHUNK_BYTES as u64)
                .min(stream_raw_len - u64::from(sub_idx) * (SIFT_SCOPE_CHUNK_BYTES as u64))
                as usize;
            let take = dst.len().min(sub_raw_len - in_sub);

            let key = HotSubKey {
                locator: self.locator,
                chunk_gen: self.part_gen,
                stream_id,
                sub_idx,
            };
            if !verify
                && let Some(hc) = hot_cache
                && let Some(cached) = hc.get_sub(key, Some(sub_raw_len))
            {
                dst[..take].copy_from_slice(&cached[in_sub..in_sub + take]);
                local += take as u64;
                dst = &mut dst[take..];
                continue;
            }

            let e_at = 4 + (sub_idx as usize) * ScopeSubChunk::WIRE_SIZE;
            let sub = ScopeSubChunk::decode(&blob[e_at..e_at + ScopeSubChunk::WIRE_SIZE])?;
            let packed_len = sub.packed_len() as usize;
            let transposed = sub.has_planes();
            let l1_delta = sub.has_l1_delta();
            if packed_len == 0
                || packed_len > sub_raw_len
                || !range_within(sub.off, packed_len as u64, blob_len)
                || ((transposed || l1_delta) && (packed_len == sub_raw_len || !use_planes))
            {
                return Err(corrupt("invalid SCT2 ScopeSubChunk descriptor"));
            }
            let src = &blob[sub.off as usize..sub.off as usize + packed_len];
            let mut raw = vec![0u8; sub_raw_len];
            if packed_len == sub_raw_len {
                raw.copy_from_slice(src);
            } else {
                compress::zstd_decompress_exact(host, src, &mut raw)?;
                let sub_plane_off =
                    plane_base_off + u64::from(sub_idx) * (SIFT_SCOPE_CHUNK_BYTES as u64);
                if transposed {
                    let prev = raw.clone();
                    if !chunk_planes(
                        &mut raw,
                        &prev,
                        sub_plane_off,
                        sub_raw_len as u32,
                        &self.spans,
                        false,
                    ) {
                        return Err(corrupt("SCT2 sub-chunk inverse plane transposition failed"));
                    }
                }
                if l1_delta {
                    let prev = raw.clone();
                    if !l1_exact_delta(
                        &mut raw,
                        &prev,
                        sub_plane_off,
                        sub_raw_len as u32,
                        self.cold_end,
                        &self.spans,
                        false,
                    ) {
                        return Err(corrupt("SCT2 sub-chunk inverse L1 delta failed"));
                    }
                }
            }
            if crc32c(&raw) != sub.crc {
                return Err(corrupt("SCT2 sub-chunk CRC32C mismatch"));
            }
            dst[..take].copy_from_slice(&raw[in_sub..in_sub + take]);
            if !verify && let Some(hc) = hot_cache {
                let _ = hc.put_sub(key, Arc::from(raw));
            }
            local += take as u64;
            dst = &mut dst[take..];
        }
        Ok(())
    }

    fn read_em_ranges(
        &self,
        mut off: u64,
        mut dst: &mut [u8],
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
        verify: bool,
    ) -> Result<(), SiftError> {
        let mut idx = self
            .em_spans
            .partition_point(|s| s.raw_off + u64::from(s.raw_len) <= off);
        while !dst.is_empty() {
            let s = self
                .em_spans
                .get(idx)
                .copied()
                .ok_or_else(|| corrupt("SCT2 EM span index out of range"))?;
            let local = (off - s.raw_off) as usize;
            let take = dst.len().min(s.raw_len as usize - local);
            if s.entries != 0 {
                let mut encoded = vec![0u8; s.encoded_len as usize];
                self.read_sub_stream(
                    SIFT_SCOPE_STREAM_EM_RANGE + idx as u32,
                    self.em_off + s.blob_off,
                    u64::from(s.blob_len),
                    u64::from(s.encoded_len),
                    0,
                    false,
                    0,
                    &mut encoded,
                    hot_cache,
                    host,
                    verify,
                )?;
                let entries: Vec<SiftScopeEntityMonthEntry> = decode_em_span(&s, &encoded)?;
                let mut raw_entries = Vec::with_capacity(entries.len() * EM_ENTRY_SIZE);
                for e in entries {
                    e.encode(&mut raw_entries);
                }
                dst[..take].copy_from_slice(&raw_entries[local..local + take]);
            } else {
                self.read_sub_stream(
                    SIFT_SCOPE_STREAM_EM_RANGE + idx as u32,
                    self.em_off + s.blob_off,
                    u64::from(s.blob_len),
                    u64::from(s.raw_len),
                    0,
                    false,
                    local as u64,
                    &mut dst[..take],
                    hot_cache,
                    host,
                    verify,
                )?;
            }
            off += take as u64;
            dst = &mut dst[take..];
            idx += 1;
        }
        Ok(())
    }
}

/// Cursor navigation over an opened [`ChunkTree`] (`cur.c` helper).
#[derive(Debug)]
pub struct ScopeChunkCursor<'a> {
    tree: &'a ChunkTree,
    pos: u64,
}

impl<'a> ScopeChunkCursor<'a> {
    #[inline]
    pub fn pos(&self) -> u64 {
        self.pos
    }

    #[inline]
    pub fn remaining(&self) -> u64 {
        self.tree.raw_len().saturating_sub(self.pos)
    }

    pub fn seek(&mut self, off: u64) -> Result<(), SiftError> {
        if off > self.tree.raw_len() {
            return Err(corrupt("ScopeChunkCursor seek past EOF"));
        }
        self.pos = off;
        Ok(())
    }

    pub fn read(
        &mut self,
        dst: &mut [u8],
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<(), SiftError> {
        self.tree.read_at(self.pos, dst, hot_cache, host, false)?;
        self.pos += dst.len() as u64;
        Ok(())
    }
}

fn chunk_idx_for_off(starts: &[u64], off: u64) -> usize {
    let idx = starts.partition_point(|&s| s <= off);
    idx.saturating_sub(1).min(starts.len().saturating_sub(2))
}

fn parse_em_span_directory(
    packed: &[u8],
    em_off: u64,
    em_len: u64,
    expected_raw: u64,
) -> Result<Vec<ScopeEmSpan>, SiftError> {
    if em_len < 4 || !range_within(em_off, em_len, packed.len() as u64) {
        return Err(corrupt("SCT2 EM directory out of bounds"));
    }
    let em_end = (em_off + em_len) as usize;
    let n = le::u32_at(packed, em_end - 4) as usize;
    let dir_bytes = n
        .checked_mul(ScopeEmSpan::WIRE_SIZE)
        .ok_or_else(|| corrupt("SCT2 EM span directory overflow"))?;
    if n == 0 || (dir_bytes as u64) + 4 > em_len {
        return Err(corrupt("SCT2 EM span directory truncated"));
    }
    let dir_start = em_end - 4 - dir_bytes;
    let mut spans = Vec::with_capacity(n);
    let mut cubes = 0u64;
    let mut blob = 0u64;
    for i in 0..n {
        let at = dir_start + i * ScopeEmSpan::WIRE_SIZE;
        let s = ScopeEmSpan::decode(&packed[at..at + ScopeEmSpan::WIRE_SIZE])?;
        let entry_ok = if s.entries != 0 {
            (s.raw_len as usize) <= SIFT_SCOPE_CHUNK_BYTES
                && (s.raw_len as usize).is_multiple_of(EM_ENTRY_SIZE)
                && (s.encoded_len as usize) <= SIFT_SCOPE_CHUNK_BYTES * 2
        } else {
            s.raw_len == s.encoded_len
        };
        if s.raw_off != cubes
            || s.blob_off != blob
            || s.raw_len == 0
            || s.blob_len == 0
            || s.encoded_len == 0
            || !entry_ok
        {
            return Err(corrupt("invalid ScopeEmSpan entry in SCT2 directory"));
        }
        cubes += u64::from(s.raw_len);
        blob += u64::from(s.blob_len);
        spans.push(s);
    }
    if cubes != expected_raw || blob != em_len - 4 - (dir_bytes as u64) {
        return Err(corrupt("SCT2 EM span coverage mismatch"));
    }
    Ok(spans)
}
