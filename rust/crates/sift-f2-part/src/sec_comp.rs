//! Whole-section and 64 KiB blocked section compression (`SFBS` v1) matching
//! `src/col/f2/part/sec_comp.c`.

use sift_abi::SiftStatus;
use sift_f2_wire::caps::{
    SIFT_F21_GRANULE_SOURCES, SIFT_F24_MERGEABLE_STATS, SIFT_F24_PAG2_COMPACT,
    SIFT_F24_PREAGG_CELL_COUNTS, SIFT_F24_SOA_PAG2, SIFT_F25_PAG2_SEEK,
};
use sift_f2_wire::page::{Crc32cHasher, crc32c};
use sift_f2_wire::tags::{
    SIFT_PART_F21_SEC_COMP, SIFT_PART_F24_BLOCKED_SEC, SIFT_PARTHDR_VERSION_2_1,
    SIFT_PARTHDR_VERSION_2_3, SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_BLK_MAGIC, SIFT_SEC_BLK_VER,
    SIFT_SEC_BLOCK_SIZE, SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_NO_CRC,
    SiftSecBlockDesc, SiftSecBlockHdr, SiftSecDirEntry, SiftSectionTag, section_allows_blocked,
    section_allows_compress, section_codec_valid, section_flags_allowed, section_known,
};
use sift_host::SiftError;

use crate::container::SecInput;
use crate::{PartHost, corrupt, invalid, le, range_within, unsupported};

/// Maximum decompressed section size (matches `SIFT_SEC_DECOMP_MAX` in `src/core/limits.h`).
pub const SIFT_SEC_DECOMP_MAX: u64 = 135_266_304;

/// Number of LRU-cached decoded 64 KiB blocks inside [`SecBlockDir`].
pub const SIFT_SEC_BLK_CACHE_SLOTS: usize = 16;

/// Maximum byte budget for the process-local decoded `SFBS` block LRU cache
/// (16 MiB = up to 256 × 64 KiB blocks).
pub const SIFT_SFBS_BLK_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Computes the process-local decoded `SFBS` block cache byte budget from
/// `sift.backend_cache_kb * 1024`: 0 when disabled, otherwise
/// `min(limit_bytes / 2, 16 MiB)`.
#[inline]
pub const fn sfbs_blk_cache_budget(limit_bytes: usize) -> usize {
    if limit_bytes == 0 {
        0
    } else {
        let half = limit_bytes / 2;
        if half < SIFT_SFBS_BLK_CACHE_MAX_BYTES {
            half
        } else {
            SIFT_SFBS_BLK_CACHE_MAX_BYTES
        }
    }
}

/// Process-local key uniquely identifying an immutable `SFBS` 64 KiB block on disk.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SfbsBlockKey {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub header_blk: u32,
    pub part_id: u32,
    pub part_gen: u64,
    pub sec_off: u64,
    pub sec_tag: u16,
    pub blk_idx: u32,
}

const SFBS_LRU_NONE: u32 = u32::MAX;

#[derive(Debug)]
struct SfbsLruEntry {
    key: SfbsBlockKey,
    rel_hash: u32,
    prev: u32,
    next: u32,
    data: Box<[u8]>,
}

/// Bounded process-local LRU cache for decoded, CRC32C-verified `SFBS` blocks.
#[derive(Debug)]
pub struct SfbsBlockCache {
    index: std::collections::HashMap<SfbsBlockKey, u32>,
    slots: Vec<Option<SfbsLruEntry>>,
    free: Vec<u32>,
    head: u32,
    tail: u32,
    total_bytes: usize,
}

impl Default for SfbsBlockCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SfbsBlockCache {
    pub fn new() -> Self {
        Self {
            index: std::collections::HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            head: SFBS_LRU_NONE,
            tail: SFBS_LRU_NONE,
            total_bytes: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn clear(&mut self) {
        if self.index.is_empty() {
            return;
        }
        self.index.clear();
        self.slots.clear();
        self.free.clear();
        self.head = SFBS_LRU_NONE;
        self.tail = SFBS_LRU_NONE;
        self.total_bytes = 0;
    }

    pub fn enforce_budget(&mut self, max_bytes: usize) {
        if max_bytes == 0 {
            self.clear();
            return;
        }
        while self.total_bytes > max_bytes && self.evict_lru() {}
    }

    pub fn get_slice(
        &mut self,
        key: &SfbsBlockKey,
        in_blk: usize,
        dst: &mut [u8],
        max_bytes: usize,
    ) -> bool {
        if max_bytes == 0 {
            self.clear();
            return false;
        }
        if self.total_bytes > max_bytes {
            self.enforce_budget(max_bytes);
        }
        let Some(&slot) = self.index.get(key) else {
            return false;
        };
        let Some(entry) = self.slots.get(slot as usize).and_then(|s| s.as_ref()) else {
            return false;
        };
        let Some(end) = in_blk.checked_add(dst.len()) else {
            return false;
        };
        if end > entry.data.len() {
            return false;
        }
        dst.copy_from_slice(&entry.data[in_blk..end]);
        if self.head != slot {
            self.unlink(slot);
            self.push_front(slot);
        }
        true
    }

    pub fn insert(
        &mut self,
        key: SfbsBlockKey,
        rel_hash: u32,
        data: Box<[u8]>,
        max_bytes: usize,
    ) {
        if max_bytes == 0 {
            self.clear();
            return;
        }
        let entry_bytes = data.len();
        if entry_bytes == 0 || entry_bytes > max_bytes {
            self.enforce_budget(max_bytes);
            return;
        }
        if let Some(&existing) = self.index.get(&key) {
            self.remove_slot(existing);
        }
        while self.total_bytes.saturating_add(entry_bytes) > max_bytes && self.evict_lru() {}
        let slot = self.free.pop().unwrap_or_else(|| {
            let idx = self.slots.len() as u32;
            self.slots.push(None);
            idx
        });
        self.slots[slot as usize] = Some(SfbsLruEntry {
            key,
            rel_hash,
            prev: SFBS_LRU_NONE,
            next: SFBS_LRU_NONE,
            data,
        });
        self.push_front(slot);
        self.index.insert(key, slot);
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
    }

    pub fn invalidate_rel(&mut self, hashvalue: u32, mut matches: impl FnMut(u32, u32) -> bool) {
        if hashvalue == 0 {
            self.clear();
            return;
        }
        let mut cur = self.head;
        while cur != SFBS_LRU_NONE {
            let Some((next, rel_hash)) = self
                .slots
                .get(cur as usize)
                .and_then(|s| s.as_ref())
                .map(|e| (e.next, e.rel_hash))
            else {
                break;
            };
            if matches(rel_hash, hashvalue) {
                self.remove_slot(cur);
            }
            cur = next;
        }
    }

    fn slot_mut(&mut self, slot: u32) -> Option<&mut SfbsLruEntry> {
        self.slots.get_mut(slot as usize).and_then(|s| s.as_mut())
    }

    fn unlink(&mut self, slot: u32) {
        let Some((prev, next)) = self
            .slots
            .get(slot as usize)
            .and_then(|s| s.as_ref())
            .map(|e| (e.prev, e.next))
        else {
            return;
        };
        if prev != SFBS_LRU_NONE {
            if let Some(p) = self.slot_mut(prev) {
                p.next = next;
            }
        } else {
            self.head = next;
        }
        if next != SFBS_LRU_NONE {
            if let Some(n) = self.slot_mut(next) {
                n.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        if let Some(e) = self.slot_mut(slot) {
            e.prev = SFBS_LRU_NONE;
            e.next = SFBS_LRU_NONE;
        }
    }

    fn push_front(&mut self, slot: u32) {
        let old_head = self.head;
        if let Some(e) = self.slot_mut(slot) {
            e.prev = SFBS_LRU_NONE;
            e.next = old_head;
        }
        if old_head != SFBS_LRU_NONE {
            if let Some(h) = self.slot_mut(old_head) {
                h.prev = slot;
            }
        } else {
            self.tail = slot;
        }
        self.head = slot;
    }

    fn remove_slot(&mut self, slot: u32) -> bool {
        self.unlink(slot);
        let Some(entry) = self.slots.get_mut(slot as usize).and_then(Option::take) else {
            return false;
        };
        self.index.remove(&entry.key);
        self.total_bytes = self.total_bytes.saturating_sub(entry.data.len());
        self.free.push(slot);
        true
    }

    fn evict_lru(&mut self) -> bool {
        self.tail != SFBS_LRU_NONE && self.remove_slot(self.tail)
    }
}

/// Section compression codec identifier (`SIFT_CC_ALG_*` wire values).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) enum SecCompAlg {
    None = 0,
    Lz4 = 1,
    Zstd = 2,
}

impl SecCompAlg {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::Lz4),
            2 => Some(Self::Zstd),
            _ => None,
        }
    }

    #[inline]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::Lz4),
            2 => Some(Self::Zstd),
            _ => None,
        }
    }
}

/// 16-byte whole-section compression header (`SiftSecCompression`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftSecCompression {
    pub raw_len: u64,
    pub alg: u8,
    pub reserved: [u8; 7],
}

const _: () = assert!(core::mem::size_of::<SiftSecCompression>() == 16);

impl SiftSecCompression {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftSecCompression header truncated"));
        }
        let mut reserved = [0u8; 7];
        reserved.copy_from_slice(&bytes[9..16]);
        Ok(Self {
            raw_len: le::u64_at(bytes, 0),
            alg: bytes[8],
            reserved,
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::WIRE_SIZE {
            return Err(invalid("SiftSecCompression output buffer too short"));
        }
        le::put_u64_at(dst, 0, self.raw_len);
        dst[8] = self.alg;
        dst[9..16].copy_from_slice(&self.reserved);
        Ok(())
    }
}

/// Instrumentation counters for `SFBS` blocked section reads.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct BlockedSecStats {
    pub blocks_decoded: u64,
    pub bytes_decoded: u64,
    pub comp_bytes_read: u64,
    pub cache_hits: u64,
}

#[derive(Clone, Debug)]
struct CachedBlock {
    blk: u32,
    age: u32,
    data: Vec<u8>,
}

/// Opened `SFBS` v1 blocked section directory with an LRU block cache.
#[derive(Clone, Debug)]
pub struct SecBlockDir {
    hdr: SiftSecBlockHdr,
    descs: Vec<SiftSecBlockDesc>,
    cache: [Option<CachedBlock>; SIFT_SEC_BLK_CACHE_SLOTS],
    tick: u32,
    stats: BlockedSecStats,
}

impl SecBlockDir {
    /// Opens and validates an `SFBS` v1 directory using a raw-section reader
    /// callback `read_raw(off, dst)`.
    pub fn open(
        sec: &SiftSecDirEntry,
        mut read_raw: impl FnMut(u64, &mut [u8]) -> Result<(), SiftError>,
    ) -> Result<Self, SiftError> {
        if (sec.len as usize) < SiftSecBlockHdr::WIRE_SIZE {
            return Err(corrupt(format!(
                "section 0x{:04x} has a truncated blocked header",
                sec.tag
            )));
        }
        let mut hbuf = [0u8; SiftSecBlockHdr::WIRE_SIZE];
        read_raw(0, &mut hbuf)?;
        let hdr = SiftSecBlockHdr::decode(&hbuf)?;
        validate_blocked_hdr(sec, &hdr)?;

        let descs_bytes = (hdr.nblocks as usize) * SiftSecBlockDesc::WIRE_SIZE;
        let dir_bytes = (SiftSecBlockHdr::WIRE_SIZE + descs_bytes) as u64;
        let mut dbuf = vec![0u8; descs_bytes];
        read_raw(SiftSecBlockHdr::WIRE_SIZE as u64, &mut dbuf)?;

        // Verify directory CRC32C over header (with dir_crc32c = 0) + descriptors.
        let mut hcheck = hdr;
        hcheck.dir_crc32c = 0;
        let mut hcheck_buf = [0u8; SiftSecBlockHdr::WIRE_SIZE];
        hcheck.encode(&mut hcheck_buf)?;
        let mut hasher = Crc32cHasher::new();
        hasher.update(&hcheck_buf);
        hasher.update(&dbuf);
        if hasher.finalize() != hdr.dir_crc32c {
            return Err(corrupt(format!(
                "section 0x{:04x} blocked directory checksum mismatch",
                sec.tag
            )));
        }

        let mut descs = Vec::with_capacity(hdr.nblocks as usize);
        for b in 0..hdr.nblocks {
            let off = (b as usize) * SiftSecBlockDesc::WIRE_SIZE;
            let bd = SiftSecBlockDesc::decode(&dbuf[off..off + SiftSecBlockDesc::WIRE_SIZE])?;
            let expect_raw = if b + 1 < hdr.nblocks {
                hdr.block_size
            } else {
                (hdr.raw_len - u64::from(b) * u64::from(hdr.block_size)) as u32
            };
            let alg = SecCompAlg::from_u16(bd.alg);
            let len_ok = match alg {
                Some(SecCompAlg::None) => bd.comp_len == bd.raw_len,
                Some(SecCompAlg::Lz4 | SecCompAlg::Zstd) => bd.comp_len > 0,
                None => false,
            };
            if bd.flags != 0
                || bd.raw_len != expect_raw
                || !len_ok
                || bd.off < dir_bytes
                || !range_within(bd.off, u64::from(bd.comp_len), sec.len)
            {
                return Err(corrupt(format!(
                    "section 0x{:04x} block {b} descriptor is invalid",
                    sec.tag
                )));
            }
            descs.push(bd);
        }

        Ok(Self {
            hdr,
            descs,
            cache: core::array::from_fn(|_| None),
            tick: 0,
            stats: BlockedSecStats::default(),
        })
    }

    /// Reads logical bytes `[off, off + dst.len())` from the blocked section,
    /// decompressing only the 64 KiB blocks that overlap the requested slice.
    pub fn read_slice<H: PartHost>(
        &mut self,
        host: &H,
        sec: &SiftSecDirEntry,
        mut off: u64,
        dst: &mut [u8],
        mut read_raw: impl FnMut(u64, &mut [u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let mut len = dst.len() as u64;
        if !range_within(off, len, self.hdr.raw_len) {
            return Err(corrupt(format!(
                "blocked read [{off}, +{len}) past {} bytes of section 0x{:04x}",
                self.hdr.raw_len, sec.tag
            )));
        }
        let blk_sz = u64::from(self.hdr.block_size);
        let mut out_pos = 0usize;
        while len > 0 {
            let blk = (off / blk_sz) as u32;
            let in_blk = (off % blk_sz) as usize;
            let blk_raw = self.descs[blk as usize].raw_len as usize;
            let take = (len as usize).min(blk_raw - in_blk);
            let slot = self.load_cached_block(host, sec, blk, &mut read_raw)?;
            if let Some(entry) = &self.cache[slot] {
                dst[out_pos..out_pos + take].copy_from_slice(&entry.data[in_blk..in_blk + take]);
            }
            out_pos += take;
            off += take as u64;
            len -= take as u64;
        }
        Ok(())
    }

    /// Decompresses all blocks of the section into a single `Vec<u8>`.
    pub(crate) fn decompress_all<H: PartHost>(
        &mut self,
        host: &H,
        sec: &SiftSecDirEntry,
        mut read_raw: impl FnMut(u64, &mut [u8]) -> Result<(), SiftError>,
    ) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; self.hdr.raw_len as usize];
        let blk_sz = self.hdr.block_size as usize;
        for b in 0..self.hdr.nblocks {
            let start = (b as usize) * blk_sz;
            let raw_len = self.descs[b as usize].raw_len as usize;
            if let Some(slot) = self.find_cached(b) {
                if let Some(entry) = &self.cache[slot] {
                    out[start..start + raw_len].copy_from_slice(&entry.data[..raw_len]);
                }
                self.stats.cache_hits += 1;
            } else {
                decode_one_block(
                    host,
                    sec,
                    b,
                    &self.descs[b as usize],
                    &mut out[start..start + raw_len],
                    &mut read_raw,
                )?;
                self.stats.blocks_decoded += 1;
                self.stats.bytes_decoded += u64::from(self.descs[b as usize].raw_len);
                self.stats.comp_bytes_read += u64::from(self.descs[b as usize].comp_len);
            }
        }
        Ok(out)
    }

    fn find_cached(&self, blk: u32) -> Option<usize> {
        self.cache
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|e| e.blk == blk))
    }

    fn load_cached_block<H: PartHost>(
        &mut self,
        host: &H,
        sec: &SiftSecDirEntry,
        blk: u32,
        read_raw: &mut impl FnMut(u64, &mut [u8]) -> Result<(), SiftError>,
    ) -> Result<usize, SiftError> {
        if let Some(slot) = self.find_cached(blk) {
            self.tick = self.tick.wrapping_add(1);
            if let Some(entry) = &mut self.cache[slot] {
                entry.age = self.tick;
            }
            self.stats.cache_hits += 1;
            return Ok(slot);
        }
        let mut victim = 0usize;
        for s in 0..SIFT_SEC_BLK_CACHE_SLOTS {
            let Some(cur) = &self.cache[s] else {
                victim = s;
                break;
            };
            if let Some(best) = &self.cache[victim]
                && cur.age < best.age
            {
                victim = s;
            }
        }
        let bd = self.descs[blk as usize];
        let mut data = vec![0u8; bd.raw_len as usize];
        decode_one_block(host, sec, blk, &bd, &mut data, read_raw)?;
        self.stats.blocks_decoded += 1;
        self.stats.bytes_decoded += u64::from(bd.raw_len);
        self.stats.comp_bytes_read += u64::from(bd.comp_len);
        self.tick = self.tick.wrapping_add(1);
        self.cache[victim] = Some(CachedBlock {
            blk,
            age: self.tick,
            data,
        });
        Ok(victim)
    }
}

/// Validates a blocked section header against its directory entry `(tag, sec_len)`.
pub fn validate_blocked_hdr_fields(
    tag: u16,
    sec_len: u64,
    hdr: &SiftSecBlockHdr,
) -> Result<(), SiftError> {
    if hdr.magic != SIFT_SEC_BLK_MAGIC
        || hdr.version != SIFT_SEC_BLK_VER
        || hdr.block_size != SIFT_SEC_BLOCK_SIZE
        || hdr.reserved != 0
        || hdr.raw_len == 0
        || hdr.raw_len > SIFT_SEC_DECOMP_MAX
        || hdr.nblocks == 0
    {
        return Err(corrupt(format!(
            "section 0x{tag:04x} has an invalid blocked header",
        )));
    }
    let expect_blocks = hdr.raw_len.div_ceil(u64::from(hdr.block_size));
    let dir_bytes = (SiftSecBlockHdr::WIRE_SIZE as u64)
        .checked_add(u64::from(hdr.nblocks) * (SiftSecBlockDesc::WIRE_SIZE as u64))
        .ok_or_else(|| corrupt("blocked directory size overflow"))?;
    if expect_blocks != u64::from(hdr.nblocks) || dir_bytes > sec_len {
        return Err(corrupt(format!(
            "section 0x{tag:04x} blocked directory bounds are invalid",
        )));
    }
    Ok(())
}

pub(crate) fn validate_blocked_hdr(
    sec: &SiftSecDirEntry,
    hdr: &SiftSecBlockHdr,
) -> Result<(), SiftError> {
    validate_blocked_hdr_fields(sec.tag, sec.len, hdr)
}

fn decode_one_block<H: PartHost>(
    host: &H,
    sec: &SiftSecDirEntry,
    blk: u32,
    bd: &SiftSecBlockDesc,
    dst: &mut [u8],
    read_raw: &mut impl FnMut(u64, &mut [u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    match SecCompAlg::from_u16(bd.alg) {
        Some(SecCompAlg::None) => {
            read_raw(bd.off, dst)?;
            if crc32c(dst) != bd.crc32c {
                return Err(corrupt(format!(
                    "section 0x{:04x} block {blk} checksum mismatch",
                    sec.tag
                )));
            }
            Ok(())
        }
        Some(alg @ (SecCompAlg::Lz4 | SecCompAlg::Zstd)) => {
            let mut comp = vec![0u8; bd.comp_len as usize];
            read_raw(bd.off, &mut comp)?;
            if crc32c(&comp) != bd.crc32c {
                return Err(corrupt(format!(
                    "section 0x{:04x} block {blk} checksum mismatch",
                    sec.tag
                )));
            }
            host_decompress(host, alg, &comp, dst, sec.tag, Some(blk))
        }
        None => Err(corrupt(format!(
            "section 0x{:04x} block {blk} has unknown compression alg {}",
            sec.tag, bd.alg
        ))),
    }
}

/// Compresses `raw` into a `SiftSecCompression`-prefixed whole-section payload.
/// Returns `Ok(None)` when compression does not shrink the section or the codec
/// is unavailable on `host`.
pub(crate) fn compress_section_whole<H: PartHost>(
    host: &H,
    alg: SecCompAlg,
    raw: &[u8],
) -> Result<Option<Vec<u8>>, SiftError> {
    if alg == SecCompAlg::None
        || raw.len() <= SiftSecCompression::WIRE_SIZE
        || (raw.len() as u64) > SIFT_SEC_DECOMP_MAX
    {
        return Ok(None);
    }
    let Some(comp) = host_compress(host, alg, raw) else {
        return Ok(None);
    };
    if comp.len() + SiftSecCompression::WIRE_SIZE >= raw.len() {
        return Ok(None);
    }
    let hdr = SiftSecCompression {
        raw_len: raw.len() as u64,
        alg: alg as u8,
        reserved: [0u8; 7],
    };
    let mut out = vec![0u8; SiftSecCompression::WIRE_SIZE + comp.len()];
    hdr.encode(&mut out[..SiftSecCompression::WIRE_SIZE])?;
    out[SiftSecCompression::WIRE_SIZE..].copy_from_slice(&comp);
    Ok(Some(out))
}

/// Validates and decompresses a whole-section compressed payload (`SIFT_SEC_FLAG_COMPRESSED`).
pub(crate) fn decompress_section_whole<H: PartHost>(
    host: &H,
    sec: &SiftSecDirEntry,
    stored: &[u8],
) -> Result<Vec<u8>, SiftError> {
    if (sec.flags & SIFT_SEC_FLAG_NO_CRC) != 0 || stored.len() <= SiftSecCompression::WIRE_SIZE {
        return Err(corrupt(format!(
            "section 0x{:04x} has an invalid compression header",
            sec.tag
        )));
    }
    let hdr = SiftSecCompression::decode(stored)?;
    if hdr.raw_len > SIFT_SEC_DECOMP_MAX
        || hdr.raw_len <= stored.len() as u64
        || !section_codec_valid(sec.tag, hdr.alg)
        || hdr.reserved != [0u8; 7]
    {
        return Err(corrupt(format!(
            "section 0x{:04x} has an invalid compression header",
            sec.tag
        )));
    }
    let Some(alg) = SecCompAlg::from_u8(hdr.alg) else {
        return Err(corrupt(format!(
            "section 0x{:04x} has unknown compression alg {}",
            sec.tag, hdr.alg
        )));
    };
    let mut out = vec![0u8; hdr.raw_len as usize];
    host_decompress(
        host,
        alg,
        &stored[SiftSecCompression::WIRE_SIZE..],
        &mut out,
        sec.tag,
        None,
    )?;
    Ok(out)
}

/// Compresses `raw` into an `SFBS` v1 64 KiB blocked section.
pub(crate) fn compress_section_blocked<H: PartHost>(
    host: &H,
    alg: SecCompAlg,
    raw: &[u8],
) -> Result<Vec<u8>, SiftError> {
    if raw.is_empty() || (raw.len() as u64) > SIFT_SEC_DECOMP_MAX {
        return Err(invalid("blocked section raw length out of range"));
    }
    let blk_sz = SIFT_SEC_BLOCK_SIZE as usize;
    let nblocks = raw.len().div_ceil(blk_sz) as u32;
    let dir_bytes = SiftSecBlockHdr::WIRE_SIZE + (nblocks as usize) * SiftSecBlockDesc::WIRE_SIZE;
    let mut out = vec![0u8; dir_bytes];
    let mut descs = Vec::with_capacity(nblocks as usize);

    for b in 0..nblocks {
        let start = (b as usize) * blk_sz;
        let end = (start + blk_sz).min(raw.len());
        let src = &raw[start..end];
        let pos = out.len() as u64;
        let (store_alg, store_len) = match host_compress(host, alg, src) {
            Some(comp) if !comp.is_empty() && comp.len() < src.len() => {
                out.extend_from_slice(&comp);
                (alg as u16, comp.len() as u32)
            }
            _ => {
                out.extend_from_slice(src);
                (SecCompAlg::None as u16, src.len() as u32)
            }
        };
        let stored_slice = &out[pos as usize..pos as usize + store_len as usize];
        descs.push(SiftSecBlockDesc {
            off: pos,
            comp_len: store_len,
            raw_len: src.len() as u32,
            crc32c: crc32c(stored_slice),
            alg: store_alg,
            flags: 0,
        });
    }

    for (i, d) in descs.iter().enumerate() {
        let off = SiftSecBlockHdr::WIRE_SIZE + i * SiftSecBlockDesc::WIRE_SIZE;
        d.encode(&mut out[off..off + SiftSecBlockDesc::WIRE_SIZE])?;
    }
    let mut hdr = SiftSecBlockHdr {
        magic: SIFT_SEC_BLK_MAGIC,
        version: SIFT_SEC_BLK_VER,
        alg: alg as u16,
        block_size: SIFT_SEC_BLOCK_SIZE,
        nblocks,
        raw_len: raw.len() as u64,
        dir_crc32c: 0,
        reserved: 0,
    };
    hdr.encode(&mut out[..SiftSecBlockHdr::WIRE_SIZE])?;
    hdr.dir_crc32c = crc32c(&out[..dir_bytes]);
    hdr.encode(&mut out[..SiftSecBlockHdr::WIRE_SIZE])?;
    Ok(out)
}

/// Canonicalizes, validates, derives required capability bits, and optionally
/// compresses eligible sections before part assembly (`sift_part_prepare_sections`).
pub(crate) fn prepare_sections<H: PartHost>(
    host: &H,
    secs: &mut [SecInput],
    hdr_ver: u16,
    compress: bool,
    force_blocked: bool,
    fmt21_flags: &mut u32,
) -> Result<u64, SiftError> {
    for s in secs.iter_mut() {
        if hdr_ver < SIFT_PARTHDR_VERSION_2_1
            && s.tag == SiftSectionTag::SecGranuleSourceGens as u16
        {
            s.tag = SiftSectionTag::SecCompactSourceGens as u16;
        }
    }
    sift_host::sort::sort_by_key(&mut secs[..], |s| s.tag);
    let mut req_compat = 0u64;
    for i in 0..secs.len() {
        let s = &secs[i];
        if i > 0 && s.tag == secs[i - 1].tag {
            return Err(invalid(format!("section 0x{:04x} given twice", s.tag)));
        }
        if !section_known(s.tag) {
            return Err(invalid(format!("unknown section tag 0x{:04x}", s.tag)));
        }
        if !section_flags_allowed(s.tag, s.flags) {
            return Err(invalid(format!(
                "section 0x{:04x} has invalid flags 0x{:x}",
                s.tag, s.flags
            )));
        }
        if s.tag == SiftSectionTag::SecGranuleSourceGens as u16 {
            req_compat |= SIFT_F21_GRANULE_SOURCES;
        } else if s.tag == SiftSectionTag::SecPreagg as u16
            || s.tag == SiftSectionTag::SecPreaggRollup as u16
        {
            req_compat |= preagg_compat_from_raw(s);
        } else if s.tag == SiftSectionTag::SecMergeableStats as u16 {
            req_compat |= SIFT_F24_MERGEABLE_STATS;
        } else if s.tag == SiftSectionTag::SecPreaggCellCounts as u16 {
            req_compat |= SIFT_F24_PREAGG_CELL_COUNTS;
        }
    }

    if compress && hdr_ver >= SIFT_PARTHDR_VERSION_2_1 {
        let alg = pick_host_alg(host);
        let allow_blocked = hdr_ver >= SIFT_PARTHDR_VERSION_2_3;
        let allow_f24_comp = hdr_ver >= SIFT_PARTHDR_VERSION_2_4;
        if let Some(alg) = alg {
            for s in secs.iter_mut() {
                if !section_allows_compress(s.tag)
                    || (!allow_f24_comp && s.tag == SiftSectionTag::SecLookupDeps as u16)
                    || (s.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0
                    || s.data.len() <= SiftSecCompression::WIRE_SIZE
                    || (s.data.len() as u64) > SIFT_SEC_DECOMP_MAX
                {
                    continue;
                }
                if allow_blocked
                    && section_allows_blocked(s.tag)
                    && (force_blocked || s.data.len() > SIFT_SEC_BLOCK_SIZE as usize)
                {
                    s.data = compress_section_blocked(host, alg, &s.data)?;
                    s.flags = (s.flags & !(SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_COMPRESSED))
                        | SIFT_SEC_FLAG_BLOCKED;
                    *fmt21_flags |= SIFT_PART_F24_BLOCKED_SEC;
                    continue;
                }
                if let Some(comp) = compress_section_whole(host, alg, &s.data)? {
                    s.data = comp;
                    s.flags = (s.flags & !SIFT_SEC_FLAG_NO_CRC) | SIFT_SEC_FLAG_COMPRESSED;
                    *fmt21_flags |= SIFT_PART_F21_SEC_COMP;
                }
            }
        }
    }

    for s in secs.iter() {
        if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            *fmt21_flags |= SIFT_PART_F21_SEC_COMP;
        }
        if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            *fmt21_flags |= SIFT_PART_F24_BLOCKED_SEC;
        }
    }
    Ok(req_compat)
}

fn preagg_compat_from_raw(s: &SecInput) -> u64 {
    const PAG2_MAGIC: u32 = 0x3247_4150;
    if (s.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0 || s.data.len() < 8 {
        return 0;
    }
    if le::u32_at(&s.data, 0) != PAG2_MAGIC {
        return 0;
    }
    let ver = le::u16_at(&s.data, 4);
    if ver >= 9 {
        SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2 | SIFT_F25_PAG2_SEEK
    } else if ver >= 8 {
        SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2
    } else if ver >= 5 {
        SIFT_F24_PAG2_COMPACT
    } else {
        0
    }
}

pub(crate) fn host_alg_available<H: PartHost>(host: &H, alg: SecCompAlg) -> bool {
    let probe = [0u8; 16];
    let mut dst = [0u8; 96];
    let res = match alg {
        SecCompAlg::Lz4 => host.lz4_compress(&probe, &mut dst),
        SecCompAlg::Zstd => host.zstd_compress(&probe, 0, &mut dst),
        SecCompAlg::None => return true,
    };
    !matches!(res, Err(e) if e.status() == SiftStatus::ErrUnsupported)
}

pub(crate) fn pick_host_alg<H: PartHost>(host: &H) -> Option<SecCompAlg> {
    if host_alg_available(host, SecCompAlg::Zstd) {
        Some(SecCompAlg::Zstd)
    } else if host_alg_available(host, SecCompAlg::Lz4) {
        Some(SecCompAlg::Lz4)
    } else {
        None
    }
}

pub(crate) fn compress_bound(alg: SecCompAlg, n: usize) -> usize {
    match alg {
        SecCompAlg::Lz4 => n.saturating_add(n / 255).saturating_add(16),
        SecCompAlg::Zstd => {
            let margin = if n < 128 * 1024 {
                (128 * 1024 - n) >> 11
            } else {
                0
            };
            n.saturating_add(n >> 8)
                .saturating_add(margin)
                .saturating_add(64)
        }
        SecCompAlg::None => 0,
    }
}

pub(crate) fn host_compress<H: PartHost>(host: &H, alg: SecCompAlg, src: &[u8]) -> Option<Vec<u8>> {
    let cap = compress_bound(alg, src.len());
    if cap == 0 {
        return None;
    }
    let mut dst = vec![0u8; cap];
    let res = match alg {
        SecCompAlg::Lz4 => host.lz4_compress(src, &mut dst),
        SecCompAlg::Zstd => host.zstd_compress(src, 0, &mut dst),
        SecCompAlg::None => return None,
    };
    match res {
        Ok(len) if len > 0 && len <= dst.len() => {
            dst.truncate(len);
            Some(dst)
        }
        _ => None,
    }
}

pub(crate) fn host_decompress<H: PartHost>(
    host: &H,
    alg: SecCompAlg,
    src: &[u8],
    dst: &mut [u8],
    tag: u16,
    blk: Option<u32>,
) -> Result<(), SiftError> {
    let res = match alg {
        SecCompAlg::Lz4 => host.lz4_decompress(src, dst),
        SecCompAlg::Zstd => host.zstd_decompress(src, dst),
        SecCompAlg::None => return Err(corrupt("cannot decompress SecCompAlg::None")),
    };
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.status() == SiftStatus::ErrUnsupported => Err(unsupported(
            format!("section 0x{tag:04x} uses unavailable compression algorithm {alg:?}"),
            "Build pg_sift with support for the compression library that wrote the section.",
        )),
        Err(_) => match blk {
            Some(b) => Err(corrupt(format!(
                "section 0x{tag:04x} block {b} could not be decompressed"
            ))),
            None => Err(corrupt(format!(
                "section 0x{tag:04x} could not be decompressed"
            ))),
        },
    }
}
