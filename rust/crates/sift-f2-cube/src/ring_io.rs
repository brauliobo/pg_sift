//! Type-safe `TopKSection` (`Flat` vs `KeyBlocked(TopKBlocks)`) and `SecCursor`
//! matching `src/col/f2/cube/{ring_io.c,topk.c,assemble.c}` and commit `820e929caa`.
//!
//! **Compile-time safety guarantee (`rc18-2` / `820e929caa`):**
//! `TopKBlocks` deliberately does **NOT** implement [`ByteSection`].
//! Therefore [`SecCursor<S: ByteSection>`] cannot accept a [`TopKBlocks`] or
//! [`TopKSection`] at compile time, and [`topk_append_blocks`] streams key-blocked
//! sections strictly via [`TopKBlocks::for_each_block_bytes`] — making cross-fence
//! reads (`XX001: scope ring crosses its key block`) structurally impossible!

use std::cmp::Ordering;

use sift_host::{Host, SiftError};

use crate::le;
use crate::lz4;
use crate::shape::{
    SIFT_GRANULE_ROW_BITS, SIFT_GRANULE_ROW_MASK, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_TOPK_CAP,
};

pub const SIFT_SEC_LZ4: u16 = 1 << 0;
pub const SIFT_SEC_TOPK_BLOCKS: u16 = 1 << 1;
pub const SIFT_SEC_TOPK_BLOCKS64: u16 = 1 << 2;
pub const SIFT_SCOPE_TOPK_LZ4_MIN_PCT: u64 = 10;

pub const TOPK_ENTRY_COMPACT_SIZE: usize = 12;
pub const TOPK_ENTRY_WIDE_SIZE: usize = 16;
pub const TOPK_BLOCK32_SIZE: usize = 8;
pub const TOPK_BLOCK64_SIZE: usize = 16;
const TOPK_CACHE_SLOTS: usize = 8;
const SEC_CURSOR_SLOTS: usize = 2;

// ---------------------------------------------------------------------------
// ByteSection + FlatSection + SecCursor (flat sections ONLY)
// ---------------------------------------------------------------------------

/// Random-access flat byte section.
///
/// **Invariant:** [`TopKBlocks`] intentionally does **NOT** implement this trait.
pub trait ByteSection {
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
}

/// Owned flat in-memory section implementing [`ByteSection`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FlatSection {
    bytes: Vec<u8>,
}

impl FlatSection {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.bytes
    }
}

impl ByteSection for FlatSection {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let end = off
            .checked_add(dst.len() as u64)
            .ok_or_else(|| SiftError::corrupt_data("flat section read offset overflow"))?;
        if end as usize > self.bytes.len() {
            return Err(SiftError::corrupt_data("flat section read outside bounds"));
        }
        dst.copy_from_slice(&self.bytes[off as usize..end as usize]);
        Ok(())
    }
}

impl ByteSection for [u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let end = off
            .checked_add(dst.len() as u64)
            .ok_or_else(|| SiftError::corrupt_data("slice section read offset overflow"))?;
        if end as usize > <[u8]>::len(self) {
            return Err(SiftError::corrupt_data("slice section read outside bounds"));
        }
        dst.copy_from_slice(&self[off as usize..end as usize]);
        Ok(())
    }
}

/// 2-slot buffered LRU read cursor strictly over [`ByteSection`] implementors.
///
/// Passing a [`TopKBlocks`] or [`TopKSection`] here is a compile-time type error.
#[derive(Debug)]
pub struct SecCursor<S: ByteSection> {
    base: S,
    buf: [Vec<u8>; SEC_CURSOR_SLOTS],
    buf_off: [u64; SEC_CURSOR_SLOTS],
    buf_len: [usize; SEC_CURSOR_SLOTS],
    lru: [u64; SEC_CURSOR_SLOTS],
    clock: u64,
    buf_cap: usize,
}

impl<S: ByteSection> SecCursor<S> {
    pub fn wrap(base: S, buf_cap: usize) -> Self {
        let cap = buf_cap.min(base.len() as usize).max(1);
        Self {
            base,
            buf: [vec![0u8; cap], vec![0u8; cap]],
            buf_off: [0; SEC_CURSOR_SLOTS],
            buf_len: [0; SEC_CURSOR_SLOTS],
            lru: [0; SEC_CURSOR_SLOTS],
            clock: 0,
            buf_cap: cap,
        }
    }

    pub fn read_at(&mut self, mut off: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            let mut hit = None;
            let mut victim = 0usize;
            for i in 0..SEC_CURSOR_SLOTS {
                if self.buf_len[i] > 0
                    && off >= self.buf_off[i]
                    && off < self.buf_off[i] + self.buf_len[i] as u64
                {
                    hit = Some(i);
                    break;
                }
                if self.buf_len[i] == 0
                    || (self.buf_len[victim] > 0 && self.lru[i] < self.lru[victim])
                {
                    victim = i;
                }
            }
            let slot = match hit {
                Some(i) => i,
                None => {
                    let avail = self.base.len().saturating_sub(off);
                    let take = (self.buf_cap as u64).min(avail) as usize;
                    if take == 0 {
                        return Err(SiftError::corrupt_data(
                            "SecCursor read past end of section",
                        ));
                    }
                    self.base.read_at(off, &mut self.buf[victim][..take])?;
                    self.buf_off[victim] = off;
                    self.buf_len[victim] = take;
                    victim
                }
            };
            self.clock += 1;
            self.lru[slot] = self.clock;
            let rel = (off - self.buf_off[slot]) as usize;
            let avail = self.buf_len[slot] - rel;
            let take = dst.len().min(avail);
            dst[..take].copy_from_slice(&self.buf[slot][rel..rel + take]);
            off += take as u64;
            dst = &mut dst[take..];
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// TopK ring entries & delta codec (`topk.c`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeNewest {
    pub time: i64,
    pub gidx: u32,
    pub row_ord: u32,
}

impl ScopeNewest {
    /// Newest-first comparison (`sift_newest_cmp`).
    #[inline]
    pub fn cmp_newest(&self, other: &Self) -> Ordering {
        other
            .time
            .cmp(&self.time)
            .then_with(|| other.gidx.cmp(&self.gidx))
            .then_with(|| other.row_ord.cmp(&self.row_ord))
    }
}

/// Key-level TopK ring accumulator (keeps newest `depth` rows).
#[derive(Clone, Debug)]
pub struct TopKHeap {
    pub depth: usize,
    pub entries: Vec<ScopeNewest>,
    pub dropped: bool,
}

impl TopKHeap {
    pub fn new(depth: usize) -> Self {
        let cap = if depth == 0 {
            SIFT_SCOPE_TOPK_CAP
        } else {
            depth.min(SIFT_SCOPE_TOPK_CAP)
        };
        Self {
            depth: cap,
            entries: Vec::new(),
            dropped: false,
        }
    }

    pub fn offer(&mut self, item: ScopeNewest) {
        if self.entries.len() < self.depth {
            self.entries.push(item);
            return;
        }
        self.entries.sort_by(|a, b| a.cmp_newest(b));
        if let Some(last) = self.entries.last_mut()
            && item.cmp_newest(last) == Ordering::Less
        {
            *last = item;
            self.dropped = true;
        } else {
            self.dropped = true;
        }
    }

    pub fn sorted_newest(&self) -> Vec<ScopeNewest> {
        let mut out = self.entries.clone();
        out.sort_by(|a, b| a.cmp_newest(b));
        out
    }
}

#[inline]
pub const fn topk_entry_size(wide: bool) -> usize {
    if wide {
        TOPK_ENTRY_WIDE_SIZE
    } else {
        TOPK_ENTRY_COMPACT_SIZE
    }
}

/// Encodes newest-first ring entries with `SIFT_SMETA_TOPK_DELTA` time deltas.
pub fn encode_topk_ring(entries: &[ScopeNewest], wide: bool, out: &mut Vec<u8>) {
    let mut prev_time = 0i64;
    for (i, e) in entries.iter().enumerate() {
        let wire_time = if i == 0 {
            e.time
        } else {
            (prev_time as u64).wrapping_sub(e.time as u64) as i64
        };
        prev_time = e.time;
        out.extend_from_slice(&wire_time.to_le_bytes());
        if wide {
            out.extend_from_slice(&e.gidx.to_le_bytes());
            out.extend_from_slice(&(e.row_ord as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        } else {
            let loc = (e.gidx << SIFT_GRANULE_ROW_BITS) | (e.row_ord & SIFT_GRANULE_ROW_MASK);
            out.extend_from_slice(&loc.to_le_bytes());
        }
    }
}

/// Decodes delta-encoded newest-first ring entries matching `sift_topk_read`.
pub fn decode_topk_ring(
    bytes: &[u8],
    count: usize,
    wide: bool,
) -> Result<Vec<ScopeNewest>, SiftError> {
    let esize = topk_entry_size(wide);
    if bytes.len() < count * esize {
        return Err(SiftError::corrupt_data("truncated TopK ring slot"));
    }
    let mut out: Vec<ScopeNewest> = Vec::with_capacity(count);
    for i in 0..count {
        let off = i * esize;
        let raw_time = le::i64_at(bytes, off);
        let (gidx, row_ord) = if wide {
            (
                le::u32_at(bytes, off + 8),
                u32::from(le::u16_at(bytes, off + 12)),
            )
        } else {
            let loc = le::u32_at(bytes, off + 8);
            (loc >> SIFT_GRANULE_ROW_BITS, loc & SIFT_GRANULE_ROW_MASK)
        };
        let time = if i == 0 {
            raw_time
        } else {
            (out[i - 1].time as u64).wrapping_sub(raw_time as u64) as i64
        };
        out.push(ScopeNewest {
            time,
            gidx,
            row_ord,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// TopKBlocks & closed TopKSection enum (`ring_io.c`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TopKBlockFence {
    pub raw_off: u64,
    pub stored_off: u64,
}

#[derive(Clone, Debug, Default)]
struct TopKCacheSlot {
    block: usize,
    used: u64,
    raw: Vec<u8>,
}

/// Key-blocked `SEC_SCOPE_TOPK` reader (256 keys per independently LZ4-compressed block).
///
/// Intentionally does **NOT** implement [`ByteSection`] so flat cursors cannot wrap it.
#[derive(Clone, Debug)]
pub struct TopKBlocks {
    disk: Vec<u8>,
    wide_fences: bool,
    block_cap: usize,
    fences: Vec<TopKBlockFence>,
    clock: u64,
    cache: [TopKCacheSlot; TOPK_CACHE_SLOTS],
}

/// Closed `SEC_SCOPE_TOPK` representation eliminating cross-fence bugs at compile time.
#[derive(Clone, Debug)]
pub enum TopKSection {
    Flat(FlatSection),
    KeyBlocked(Box<TopKBlocks>),
}

impl TopKBlocks {
    pub fn open(
        disk: Vec<u8>,
        nkeys: usize,
        ntopk_rings: usize,
        wide_fences: bool,
    ) -> Result<Self, SiftError> {
        let nblocks = nkeys.div_ceil(SIFT_SCOPE_KEY_BLOCK);
        let entry_sz = if wide_fences {
            TOPK_BLOCK64_SIZE
        } else {
            TOPK_BLOCK32_SIZE
        };
        let dir_bytes = (nblocks + 1) * entry_sz;
        if nblocks < 2 || disk.len() < dir_bytes {
            return Err(SiftError::corrupt_data(
                "invalid TopKBlocks section length or block count",
            ));
        }
        let dir_off = disk.len() - dir_bytes;
        let block_cap =
            SIFT_SCOPE_KEY_BLOCK * ntopk_rings.max(1) * SIFT_SCOPE_TOPK_CAP * TOPK_ENTRY_WIDE_SIZE;
        let mut fences = Vec::with_capacity(nblocks + 1);
        for i in 0..=nblocks {
            let at = dir_off + i * entry_sz;
            let (raw_off, stored_off) = if wide_fences {
                (le::u64_at(&disk, at), le::u64_at(&disk, at + 8))
            } else {
                (
                    u64::from(le::u32_at(&disk, at)),
                    u64::from(le::u32_at(&disk, at + 4)),
                )
            };
            fences.push(TopKBlockFence {
                raw_off,
                stored_off,
            });
        }
        if fences[0].raw_off != 0
            || fences[0].stored_off != 0
            || fences[nblocks].stored_off != dir_off as u64
        {
            return Err(SiftError::corrupt_data(
                "invalid TopKBlocks fence boundaries",
            ));
        }
        for i in 0..nblocks {
            if fences[i + 1].raw_off < fences[i].raw_off
                || fences[i + 1].stored_off < fences[i].stored_off
            {
                return Err(SiftError::corrupt_data("non-monotonic TopKBlocks fences"));
            }
            let raw = fences[i + 1].raw_off - fences[i].raw_off;
            let stored = fences[i + 1].stored_off - fences[i].stored_off;
            if raw > block_cap as u64 || stored > raw || raw > stored.saturating_mul(255) {
                return Err(SiftError::corrupt_data(
                    "TopKBlocks fence violates LZ4 or capacity bounds",
                ));
            }
        }
        Ok(Self {
            disk,
            wide_fences,
            block_cap,
            fences,
            clock: 0,
            cache: core::array::from_fn(|_| TopKCacheSlot::default()),
        })
    }

    #[inline]
    pub fn block_count(&self) -> usize {
        self.fences.len().saturating_sub(1)
    }

    #[inline]
    pub fn total_raw_len(&self) -> u64 {
        self.fences.last().map_or(0, |f| f.raw_off)
    }

    #[inline]
    pub fn block_cap(&self) -> usize {
        self.block_cap
    }

    #[inline]
    pub fn wide_fences(&self) -> bool {
        self.wide_fences
    }

    #[inline]
    pub fn fences(&self) -> &[TopKBlockFence] {
        &self.fences
    }

    fn load_block(
        &mut self,
        block_idx: usize,
        host: Option<&dyn Host>,
    ) -> Result<&[u8], SiftError> {
        if block_idx >= self.block_count() {
            return Err(SiftError::corrupt_data(
                "TopKBlocks block index out of range",
            ));
        }
        let a = self.fences[block_idx];
        let z = self.fences[block_idx + 1];
        let raw_len = (z.raw_off - a.raw_off) as usize;
        let stored_len = (z.stored_off - a.stored_off) as usize;
        if stored_len == raw_len {
            return Ok(&self.disk[a.stored_off as usize..z.stored_off as usize]);
        }
        for s in 0..TOPK_CACHE_SLOTS {
            if self.cache[s].used != 0 && self.cache[s].block == block_idx {
                self.clock += 1;
                self.cache[s].used = self.clock;
                return Ok(&self.cache[s].raw);
            }
        }
        let mut victim = 0usize;
        for s in 1..TOPK_CACHE_SLOTS {
            if self.cache[s].used < self.cache[victim].used {
                victim = s;
            }
        }
        let h = host.ok_or_else(|| {
            SiftError::unsupported(
                "LZ4-compressed TopK block requires Host decompression",
                "Pass a Host supporting LZ4.",
            )
        })?;
        let packed = &self.disk[a.stored_off as usize..z.stored_off as usize];
        self.cache[victim].raw.resize(raw_len, 0);
        lz4::decompress_exact(h, packed, &mut self.cache[victim].raw)?;
        self.cache[victim].block = block_idx;
        self.clock += 1;
        self.cache[victim].used = self.clock;
        Ok(&self.cache[victim].raw)
    }

    /// The ONLY random-access read by `(block_idx, rel_off)`: strictly fence-checked.
    pub fn read_within_block(
        &mut self,
        block_idx: usize,
        rel_off: usize,
        dst: &mut [u8],
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        let block = self.load_block(block_idx, host)?;
        let end = rel_off
            .checked_add(dst.len())
            .ok_or_else(|| SiftError::corrupt_data("topk ring overflow"))?;
        if end > block.len() {
            return Err(SiftError::corrupt_data("scope ring crosses its key block"));
        }
        dst.copy_from_slice(&block[rel_off..end]);
        Ok(())
    }

    /// Reads one key's ring at logical `raw_off`, enforcing single-block containment.
    pub fn read_ring_at(
        &mut self,
        raw_off: u64,
        dst: &mut [u8],
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        let mut lo = 0usize;
        let mut hi = self.block_count();
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if self.fences[mid].raw_off <= raw_off {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let rel = (raw_off - self.fences[lo].raw_off) as usize;
        self.read_within_block(lo, rel, dst, host)
    }

    /// The ONLY bulk iteration API: yields strictly one key block at a time.
    pub fn for_each_block_bytes(
        &mut self,
        host: Option<&dyn Host>,
        mut f: impl FnMut(&[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        for idx in 0..self.block_count() {
            let bytes = self.load_block(idx, host)?;
            f(bytes)?;
        }
        Ok(())
    }
}

impl TopKSection {
    pub fn total_raw_len(&self) -> u64 {
        match self {
            Self::Flat(f) => f.len(),
            Self::KeyBlocked(b) => b.total_raw_len(),
        }
    }

    pub fn read_ring_at(
        &mut self,
        raw_off: u64,
        dst: &mut [u8],
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        match self {
            Self::Flat(f) => f.read_at(raw_off, dst),
            Self::KeyBlocked(b) => b.read_ring_at(raw_off, dst, host),
        }
    }

    pub fn for_each_block_bytes(
        &mut self,
        host: Option<&dyn Host>,
        mut f: impl FnMut(&[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        match self {
            Self::Flat(flat) => {
                if !flat.is_empty() {
                    f(flat.as_slice())?;
                }
                Ok(())
            }
            Self::KeyBlocked(blocks) => blocks.for_each_block_bytes(host, f),
        }
    }
}

/// Output of writing `SEC_SCOPE_TOPK` (`write_topk_section`).
#[derive(Clone, Debug)]
pub struct EncodedTopK {
    pub bytes: Vec<u8>,
    pub flags: u16,
    /// Per-key logical byte offsets into the raw ring stream.
    pub key_offsets: Vec<u64>,
}

fn try_pack_topk_block(raw: &[u8], legacy: bool, host: Option<&dyn Host>) -> Option<Vec<u8>> {
    let h = host?;
    if raw.is_empty() || (legacy && raw.len() > 64 * 1024) {
        return None;
    }
    let comp = lz4::try_compress(h, raw)?;
    let overhead = if legacy { 4 } else { 0 };
    if ((comp.len() + overhead) as u64) * 100
        <= (raw.len() as u64) * (100 - SIFT_SCOPE_TOPK_LZ4_MIN_PCT)
    {
        let mut out = Vec::with_capacity(overhead + comp.len());
        if legacy {
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        }
        out.extend_from_slice(&comp);
        Some(out)
    } else {
        None
    }
}

/// Serializes per-key ring payloads into `SEC_SCOPE_TOPK` matching `sift_scope_topk_write`.
pub fn write_topk_section(key_rings: &[Vec<u8>], host: Option<&dyn Host>) -> EncodedTopK {
    let nkeys = key_rings.len();
    let nblocks = nkeys.div_ceil(SIFT_SCOPE_KEY_BLOCK);
    let mut key_offsets = Vec::with_capacity(nkeys);

    if nblocks <= 1 {
        let mut raw = Vec::new();
        for ring in key_rings {
            key_offsets.push(raw.len() as u64);
            raw.extend_from_slice(ring);
        }
        if let Some(packed) = try_pack_topk_block(&raw, true, host) {
            return EncodedTopK {
                bytes: packed,
                flags: SIFT_SEC_LZ4,
                key_offsets,
            };
        }
        return EncodedTopK {
            bytes: raw,
            flags: 0,
            key_offsets,
        };
    }

    let mut out = Vec::new();
    let mut fences = Vec::with_capacity(nblocks + 1);
    let mut raw_total = 0u64;
    for bi in 0..nblocks {
        let first = bi * SIFT_SCOPE_KEY_BLOCK;
        let last = (first + SIFT_SCOPE_KEY_BLOCK).min(nkeys);
        fences.push(TopKBlockFence {
            raw_off: raw_total,
            stored_off: out.len() as u64,
        });
        let mut blk = Vec::new();
        for ring in &key_rings[first..last] {
            key_offsets.push(raw_total + blk.len() as u64);
            blk.extend_from_slice(ring);
        }
        raw_total += blk.len() as u64;
        if let Some(packed) = try_pack_topk_block(&blk, false, host) {
            out.extend_from_slice(&packed);
        } else {
            out.extend_from_slice(&blk);
        }
    }
    fences.push(TopKBlockFence {
        raw_off: raw_total,
        stored_off: out.len() as u64,
    });
    let flags = append_fences(&mut out, &fences);
    EncodedTopK {
        bytes: out,
        flags,
        key_offsets,
    }
}

fn append_fences(out: &mut Vec<u8>, fences: &[TopKBlockFence]) -> u16 {
    let last = fences.last().copied().unwrap_or_default();
    if last.raw_off <= u64::from(u32::MAX) && last.stored_off <= u64::from(u32::MAX) {
        for f in fences {
            out.extend_from_slice(&(f.raw_off as u32).to_le_bytes());
            out.extend_from_slice(&(f.stored_off as u32).to_le_bytes());
        }
        SIFT_SEC_TOPK_BLOCKS
    } else {
        for f in fences {
            out.extend_from_slice(&f.raw_off.to_le_bytes());
            out.extend_from_slice(&f.stored_off.to_le_bytes());
        }
        SIFT_SEC_TOPK_BLOCKS64
    }
}

/// Opens a serialized `SEC_SCOPE_TOPK` section into the closed [`TopKSection`] enum.
pub fn open_topk_section(
    bytes: Vec<u8>,
    flags: u16,
    nkeys: usize,
    ntopk_rings: usize,
    host: Option<&dyn Host>,
) -> Result<TopKSection, SiftError> {
    if flags == SIFT_SEC_TOPK_BLOCKS || flags == SIFT_SEC_TOPK_BLOCKS64 {
        let blocks = TopKBlocks::open(bytes, nkeys, ntopk_rings, flags == SIFT_SEC_TOPK_BLOCKS64)?;
        return Ok(TopKSection::KeyBlocked(Box::new(blocks)));
    }
    if flags == 0 {
        return Ok(TopKSection::Flat(FlatSection::new(bytes)));
    }
    if flags == SIFT_SEC_LZ4 {
        if bytes.len() <= 4 {
            return Err(SiftError::corrupt_data(
                "truncated LZ4 legacy SEC_SCOPE_TOPK",
            ));
        }
        let raw_len = le::u32_at(&bytes, 0) as usize;
        let clen = bytes.len() - 4;
        if raw_len <= clen || raw_len / 255 > clen {
            return Err(SiftError::corrupt_data(
                "invalid LZ4 legacy SEC_SCOPE_TOPK length",
            ));
        }
        let h = host.ok_or_else(|| {
            SiftError::unsupported(
                "LZ4 SEC_SCOPE_TOPK requires Host decompression",
                "Pass a Host supporting LZ4.",
            )
        })?;
        let mut raw = vec![0u8; raw_len];
        lz4::decompress_exact(h, &bytes[4..], &mut raw)?;
        return Ok(TopKSection::Flat(FlatSection::new(raw)));
    }
    Err(SiftError::corrupt_data(
        "unknown SEC_SCOPE_TOPK section flags",
    ))
}

/// Returns whether `add_len` patch ring bytes fit into `old`'s last block (`sift_scope_topk_can_append`).
pub fn can_append_topk(old: &TopKSection, add_len: u64) -> bool {
    match old {
        TopKSection::Flat(_) => true,
        TopKSection::KeyBlocked(b) => {
            let n = b.block_count();
            if n == 0 {
                return false;
            }
            let last_raw = b.fences[n].raw_off - b.fences[n - 1].raw_off;
            last_raw.saturating_add(add_len) <= b.block_cap as u64
        }
    }
}

/// Appends `patch` ring bytes onto `old` matching `sift_scope_topk_append_blocks` (`820e929caa`),
/// safely iterating `patch` one key-block at a time so multi-block (`> 256` keys) patches
/// never cross key-block fences.
pub fn topk_append_blocks(
    old: &mut TopKSection,
    patch: &mut TopKSection,
    host: Option<&dyn Host>,
) -> Result<(Vec<u8>, u16, u64), SiftError> {
    let pat_len = patch.total_raw_len();
    match old {
        TopKSection::Flat(flat) => {
            let delta = flat.len();
            let mut out = flat.as_slice().to_vec();
            patch.for_each_block_bytes(host, |blk| {
                out.extend_from_slice(blk);
                Ok(())
            })?;
            Ok((out, 0, delta))
        }
        TopKSection::KeyBlocked(b) => {
            let n = b.block_count();
            let la = b.fences[n - 1];
            let lz = b.fences[n];
            let delta = lz.raw_off;
            if pat_len == 0 {
                let flags = if b.wide_fences {
                    SIFT_SEC_TOPK_BLOCKS64
                } else {
                    SIFT_SEC_TOPK_BLOCKS
                };
                return Ok((b.disk.clone(), flags, delta));
            }
            let last_raw = (lz.raw_off - la.raw_off) as usize;
            let last_stored = (lz.stored_off - la.stored_off) as usize;
            let mut out = b.disk[..la.stored_off as usize].to_vec();
            let mut combined = Vec::with_capacity(last_raw + pat_len as usize);
            if last_raw > 0 {
                let prev_blk = b.load_block(n - 1, host)?;
                combined.extend_from_slice(prev_blk);
            }
            patch.for_each_block_bytes(host, |blk| {
                combined.extend_from_slice(blk);
                Ok(())
            })?;
            let new_stored = if last_stored < last_raw
                && !combined.is_empty()
                && let Some(h) = host
                && let Some(comp) = lz4::try_compress(h, &combined)
                && (combined.len() as u64) <= (comp.len() as u64).saturating_mul(255)
            {
                out.extend_from_slice(&comp);
                comp.len() as u64
            } else {
                out.extend_from_slice(&combined);
                combined.len() as u64
            };
            let mut new_fences = b.fences.clone();
            new_fences[n] = TopKBlockFence {
                raw_off: lz.raw_off + pat_len,
                stored_off: la.stored_off + new_stored,
            };
            let flags = append_fences(&mut out, &new_fences);
            Ok((out, flags, delta))
        }
    }
}
