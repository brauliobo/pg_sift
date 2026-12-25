//! Format 2.5 `SEC_SCOPE_OPT_DIR` (8 KiB LZ4-9 blocks) and 64 KiB ZSTD opt
//! sub-chunks (`DSET_STREAMS` / `LAZY_GROUPS`) with per-block CRC32C,
//! verbatim block reuse, and 4-slot LRU caching matching
//! `src/col/f2/scope/{chunk_part_pack.c,chunk_tree.c}` and bridging directly
//! to `sift_f2_cube::opt_stream`.

use sift_f2_cube::opt_stream::{
    OptStreamReader, SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP,
    SiftScopeOptStreamFooter, read_opt_dir_footer,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_DIR_BLK, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT,
    ScopeOptSubEntry,
};
use crate::{compress, corrupt, le, range_within};

const OPT_LRU_SLOTS: usize = 4;

// ---------------------------------------------------------------------------
// SEC_SCOPE_OPT_DIR 8 KiB LZ4-9 Packed Blob (`sift_scope_pack_opt_dir`)
// ---------------------------------------------------------------------------

/// Packed `SEC_SCOPE_OPT_DIR` blob (`SIFT_SCOPE_OPT_VAR_BIT` marker + 8 KiB
/// LZ4-9 blocks + `ScopeOptSubEntry[]` + `nblk: u32`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OptDirBlob {
    pub bytes: Vec<u8>,
    pub raw_len: u64,
    pub entries: Vec<ScopeOptSubEntry>,
    pub blocks_reused: u32,
}

impl OptDirBlob {
    /// Packs raw `SOD2` opt-dir bytes into 8 KiB LZ4-9 blocks, reusing any
    /// identical block from `old` when `(raw_len, crc)` match.
    pub fn pack(raw: &[u8], old: Option<&Self>, host: Option<&dyn ScopeCodec>) -> Self {
        if raw.is_empty() {
            return Self::default();
        }
        let nblk = raw.len().div_ceil(SIFT_SCOPE_OPT_DIR_BLK);
        let mut out = Vec::new();
        let mut entries = Vec::with_capacity(nblk);
        let mut blocks_reused = 0u32;

        out.extend_from_slice(&SIFT_SCOPE_OPT_VAR_BIT.to_le_bytes());

        for i in 0..nblk {
            let roff = i * SIFT_SCOPE_OPT_DIR_BLK;
            let rlen = SIFT_SCOPE_OPT_DIR_BLK.min(raw.len() - roff);
            let slice = &raw[roff..roff + rlen];
            let crc = crc32c(slice);
            let blob_off = out.len() as u64;

            let mut reused = false;
            if let Some(prev) = old
                && let Some(oe) = prev.entries.get(i)
                && oe.raw_len == rlen as u32
                && oe.crc == crc
            {
                let clen = oe.stored_len() as usize;
                let boff = oe.blob_off as usize;
                if clen > 0 && boff + clen <= prev.bytes.len() {
                    out.extend_from_slice(&prev.bytes[boff..boff + clen]);
                    entries.push(ScopeOptSubEntry {
                        raw_off: roff as u64,
                        blob_off,
                        raw_len: rlen as u32,
                        comp_len: oe.comp_len,
                        crc,
                        pad: 0,
                    });
                    blocks_reused += 1;
                    reused = true;
                }
            }
            if !reused {
                if let Some(comp) = compress::try_lz4_compress(host, slice) {
                    out.extend_from_slice(&comp);
                    entries.push(ScopeOptSubEntry {
                        raw_off: roff as u64,
                        blob_off,
                        raw_len: rlen as u32,
                        comp_len: comp.len() as u32,
                        crc,
                        pad: 0,
                    });
                } else {
                    out.extend_from_slice(slice);
                    entries.push(ScopeOptSubEntry {
                        raw_off: roff as u64,
                        blob_off,
                        raw_len: rlen as u32,
                        comp_len: (rlen as u32) | SIFT_SCOPE_OPT_RAW_BIT,
                        crc,
                        pad: 0,
                    });
                }
            }
        }
        for e in &entries {
            e.encode(&mut out);
        }
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        Self {
            bytes: out,
            raw_len: raw.len() as u64,
            entries,
            blocks_reused,
        }
    }

    /// Parses and validates the trailing `ScopeOptSubEntry` directory of an
    /// 8 KiB LZ4-9 `SEC_SCOPE_OPT_DIR` blob.
    pub fn parse(bytes: Vec<u8>, raw_len: u64) -> Result<Self, SiftError> {
        let entries = parse_opt_var_entries(&bytes, SIFT_SCOPE_OPT_DIR_BLK as u32, raw_len)?;
        Ok(Self {
            bytes,
            raw_len,
            entries,
            blocks_reused: 0,
        })
    }
}

#[derive(Clone, Debug, Default)]
struct OptBlockSlot {
    valid: bool,
    idx: usize,
    used: u64,
    data: Vec<u8>,
}

#[derive(Debug)]
struct OptLru {
    clock: u64,
    slots: [OptBlockSlot; OPT_LRU_SLOTS],
}

impl Default for OptLru {
    fn default() -> Self {
        Self {
            clock: 0,
            slots: core::array::from_fn(|_| OptBlockSlot::default()),
        }
    }
}

/// Random-access reader over an 8 KiB LZ4-9 `OptDirBlob` with a 4-slot LRU cache.
#[derive(Debug)]
pub struct OptDirReader<'a> {
    blob: &'a OptDirBlob,
    lru: OptLru,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

impl<'a> OptDirReader<'a> {
    pub fn new(blob: &'a OptDirBlob) -> Self {
        Self {
            blob,
            lru: OptLru::default(),
            cache_hits: 0,
            cache_misses: 0,
        }
    }

    pub fn read_at(
        &mut self,
        off: u64,
        dst: &mut [u8],
        host: Option<&dyn ScopeCodec>,
        verify_bypass_cache: bool,
    ) -> Result<(), SiftError> {
        read_opt_blob(
            self.blob,
            &mut self.lru,
            &mut self.cache_hits,
            &mut self.cache_misses,
            off,
            dst,
            verify_bypass_cache,
            |bytes, e, raw| decode_opt_entry_lz4(bytes, e, host, raw),
        )
    }

    /// Reads and verifies the entire `SOD2` directory bytes.
    pub fn read_all(&mut self, host: Option<&dyn ScopeCodec>) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; self.blob.raw_len as usize];
        self.read_at(0, &mut out, host, false)?;
        Ok(out)
    }

    /// Verifies every 8 KiB block CRC32C bypassing the LRU cache.
    pub fn verify_all(&mut self, host: Option<&dyn ScopeCodec>) -> Result<(), SiftError> {
        let mut scratch = vec![0u8; SIFT_SCOPE_OPT_DIR_BLK];
        for (idx, &e) in self.blob.entries.iter().enumerate() {
            let slice = &mut scratch[..e.raw_len as usize];
            decode_opt_entry_lz4(&self.blob.bytes, e, host, slice)?;
            let _ = idx;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 64 KiB ZSTD Opt Sub-Chunk Blob (`sift_scope_pack_opt_subs`)
// ---------------------------------------------------------------------------

/// Packed `DSET_STREAMS` / `LAZY_GROUPS` variable-boundary `<= 64 KiB` ZSTD
/// sub-chunk blob matching `sift_scope_pack_opt_subs`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OptSubChunkBlob {
    pub bytes: Vec<u8>,
    pub raw_len: u64,
    pub entries: Vec<ScopeOptSubEntry>,
    pub subchunks_reused: u32,
}

impl OptSubChunkBlob {
    /// Packs an `OptStream` v2 payload into `<= 64 KiB` restart-aligned ZSTD
    /// sub-chunks (falling back to fixed 64 KiB windows when no `opt_dir` is given),
    /// reusing unchanged sub-chunks from `old` by `(raw_len, crc)`.
    pub fn pack(
        raw_payload: &[u8],
        opt_dir_raw: Option<&[u8]>,
        expect_magic: u32,
        level: i32,
        old: Option<&Self>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Self, SiftError> {
        if raw_payload.is_empty() {
            return Ok(Self::default());
        }
        let boundaries =
            plan_opt_sub_boundaries(raw_payload.len() as u64, opt_dir_raw, expect_magic)?;
        let mut out = Vec::new();
        let mut entries = Vec::with_capacity(boundaries.len());
        let mut subchunks_reused = 0u32;

        out.extend_from_slice(&SIFT_SCOPE_OPT_VAR_BIT.to_le_bytes());

        for &(roff, rlen) in &boundaries {
            let slice = &raw_payload[roff as usize..(roff as usize + rlen as usize)];
            let crc = crc32c(slice);
            let blob_off = out.len() as u64;

            let mut reused = false;
            if let Some(prev) = old
                && let Some(oe) = prev
                    .entries
                    .iter()
                    .find(|oe| oe.raw_len == rlen && oe.crc == crc)
            {
                let clen = oe.stored_len() as usize;
                let boff = oe.blob_off as usize;
                if clen > 0 && boff + clen <= prev.bytes.len() {
                    out.extend_from_slice(&prev.bytes[boff..boff + clen]);
                    entries.push(ScopeOptSubEntry {
                        raw_off: roff,
                        blob_off,
                        raw_len: rlen,
                        comp_len: oe.comp_len,
                        crc,
                        pad: 0,
                    });
                    subchunks_reused += 1;
                    reused = true;
                }
            }
            if !reused {
                if let Some(comp) = compress::try_zstd_compress(host, level, slice) {
                    out.extend_from_slice(&comp);
                    entries.push(ScopeOptSubEntry {
                        raw_off: roff,
                        blob_off,
                        raw_len: rlen,
                        comp_len: comp.len() as u32,
                        crc,
                        pad: 0,
                    });
                } else {
                    out.extend_from_slice(slice);
                    entries.push(ScopeOptSubEntry {
                        raw_off: roff,
                        blob_off,
                        raw_len: rlen,
                        comp_len: rlen | SIFT_SCOPE_OPT_RAW_BIT,
                        crc,
                        pad: 0,
                    });
                }
            }
        }
        for e in &entries {
            e.encode(&mut out);
        }
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        Ok(Self {
            bytes: out,
            raw_len: raw_payload.len() as u64,
            entries,
            subchunks_reused,
        })
    }

    pub fn parse(bytes: Vec<u8>, raw_len: u64) -> Result<Self, SiftError> {
        let entries = parse_opt_var_entries(&bytes, SIFT_SCOPE_CHUNK_BYTES as u32, raw_len)?;
        Ok(Self {
            bytes,
            raw_len,
            entries,
            subchunks_reused: 0,
        })
    }
}

/// Random-access reader over an `OptSubChunkBlob` with a 4-slot LRU cache.
#[derive(Debug)]
pub struct OptSubChunkReader<'a> {
    blob: &'a OptSubChunkBlob,
    lru: OptLru,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

impl<'a> OptSubChunkReader<'a> {
    pub fn new(blob: &'a OptSubChunkBlob) -> Self {
        Self {
            blob,
            lru: OptLru::default(),
            cache_hits: 0,
            cache_misses: 0,
        }
    }

    pub fn read_at(
        &mut self,
        off: u64,
        dst: &mut [u8],
        host: Option<&dyn ScopeCodec>,
        verify_bypass_cache: bool,
    ) -> Result<(), SiftError> {
        read_opt_blob(
            self.blob,
            &mut self.lru,
            &mut self.cache_hits,
            &mut self.cache_misses,
            off,
            dst,
            verify_bypass_cache,
            |bytes, e, raw| decode_opt_entry_zstd(bytes, e, host, raw),
        )
    }

    /// Reads an `OptStream` v2 frame by ordinal using `opt_dir` (`SOD2`) and this
    /// 64 KiB sub-chunk reader, seamlessly reusing `sift_f2_cube::opt_stream`.
    pub fn read_v2_frame(
        &mut self,
        opt_dir_reader: &mut OptDirReader<'_>,
        expect_magic: u32,
        ordinal: u32,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Vec<u8>, SiftError> {
        let dir_raw = opt_dir_reader.read_all(host)?;
        let pay_raw = self.read_all(host)?;
        let mut reader = OptStreamReader::open_v2(&pay_raw, &dir_raw, expect_magic, None)?;
        reader.read_frame(ordinal, host.and_then(ScopeCodec::as_host))
    }

    pub fn read_all(&mut self, host: Option<&dyn ScopeCodec>) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; self.blob.raw_len as usize];
        self.read_at(0, &mut out, host, false)?;
        Ok(out)
    }

    pub fn verify_all(&mut self, host: Option<&dyn ScopeCodec>) -> Result<(), SiftError> {
        for &e in &self.blob.entries {
            let mut raw = vec![0u8; e.raw_len as usize];
            decode_opt_entry_zstd(&self.blob.bytes, e, host, &mut raw)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

trait OptBlob {
    fn bytes(&self) -> &[u8];
    fn raw_len(&self) -> u64;
    fn oob_err(&self) -> &'static str;
    fn locate(&self, cur_off: u64) -> Result<(usize, usize, ScopeOptSubEntry), SiftError>;
}

impl OptBlob for OptDirBlob {
    fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    fn raw_len(&self) -> u64 {
        self.raw_len
    }
    fn oob_err(&self) -> &'static str {
        "opt_dir read out of range"
    }
    fn locate(&self, cur_off: u64) -> Result<(usize, usize, ScopeOptSubEntry), SiftError> {
        let idx = (cur_off / SIFT_SCOPE_OPT_DIR_BLK as u64) as usize;
        let in_off = (cur_off % SIFT_SCOPE_OPT_DIR_BLK as u64) as usize;
        let e = self
            .entries
            .get(idx)
            .copied()
            .ok_or_else(|| corrupt("opt_dir block index out of range"))?;
        if e.raw_len == 0
            || in_off >= e.raw_len as usize
            || e.raw_len as usize > SIFT_SCOPE_OPT_DIR_BLK
        {
            return Err(corrupt("invalid opt_dir block entry"));
        }
        Ok((idx, in_off, e))
    }
}

impl OptBlob for OptSubChunkBlob {
    fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    fn raw_len(&self) -> u64 {
        self.raw_len
    }
    fn oob_err(&self) -> &'static str {
        "opt sub-chunk read out of range"
    }
    fn locate(&self, cur_off: u64) -> Result<(usize, usize, ScopeOptSubEntry), SiftError> {
        let idx = self
            .entries
            .partition_point(|e| e.raw_off + u64::from(e.raw_len) <= cur_off);
        let e = self
            .entries
            .get(idx)
            .copied()
            .ok_or_else(|| corrupt("opt sub-chunk lookup out of range"))?;
        if cur_off < e.raw_off || cur_off >= e.raw_off + u64::from(e.raw_len) {
            return Err(corrupt("opt sub-chunk offset gap"));
        }
        Ok((idx, (cur_off - e.raw_off) as usize, e))
    }
}

#[allow(clippy::too_many_arguments)]
fn read_opt_blob<B: OptBlob>(
    blob: &B,
    lru: &mut OptLru,
    hits: &mut u64,
    misses: &mut u64,
    mut off: u64,
    mut dst: &mut [u8],
    bypass: bool,
    decode: impl Fn(&[u8], ScopeOptSubEntry, &mut [u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if !range_within(off, dst.len() as u64, blob.raw_len()) {
        return Err(corrupt(blob.oob_err()));
    }
    while !dst.is_empty() {
        let (idx, in_off, e) = blob.locate(off)?;
        let take = dst.len().min(e.raw_len as usize - in_off);
        let block = load_lru_block(
            &mut lru.slots,
            &mut lru.clock,
            hits,
            misses,
            idx,
            e.raw_len as usize,
            bypass,
            |raw| decode(blob.bytes(), e, raw),
        )?;
        dst[..take].copy_from_slice(&block[in_off..in_off + take]);
        off += take as u64;
        dst = &mut dst[take..];
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn load_lru_block<'a>(
    lru: &'a mut [OptBlockSlot; OPT_LRU_SLOTS],
    clock: &mut u64,
    cache_hits: &mut u64,
    cache_misses: &mut u64,
    idx: usize,
    raw_len: usize,
    bypass: bool,
    decode: impl FnOnce(&mut [u8]) -> Result<(), SiftError>,
) -> Result<&'a [u8], SiftError> {
    if !bypass && let Some(pos) = lru.iter().position(|s| s.valid && s.idx == idx) {
        *clock += 1;
        lru[pos].used = *clock;
        *cache_hits += 1;
        return Ok(&lru[pos].data);
    }
    *cache_misses += 1;
    let victim = pick_lru_victim(lru);
    let mut raw = vec![0u8; raw_len];
    decode(&mut raw)?;
    *clock += 1;
    lru[victim] = OptBlockSlot {
        valid: !bypass,
        idx,
        used: *clock,
        data: raw,
    };
    Ok(&lru[victim].data)
}

fn pick_lru_victim(lru: &[OptBlockSlot; OPT_LRU_SLOTS]) -> usize {
    let mut victim = 0usize;
    for i in 1..OPT_LRU_SLOTS {
        if !lru[i].valid || (lru[victim].valid && lru[i].used < lru[victim].used) {
            victim = i;
        }
    }
    victim
}

fn plan_opt_sub_boundaries(
    raw_len: u64,
    opt_dir_raw: Option<&[u8]>,
    expect_magic: u32,
) -> Result<Vec<(u64, u32)>, SiftError> {
    let mut out = Vec::new();
    let max_sub = SIFT_SCOPE_CHUNK_BYTES as u64;
    if let Some(dir) = opt_dir_raw
        && !dir.is_empty()
        && (expect_magic == SIFT_OPT_STREAM_MAGIC_DSET
            || expect_magic == SIFT_OPT_STREAM_MAGIC_GROUP)
    {
        let ft: SiftScopeOptStreamFooter = read_opt_dir_footer(dir, expect_magic)?;
        let mut restarts = Vec::with_capacity(ft.nrestarts as usize);
        for b in 0..ft.nrestarts as usize {
            restarts.push(le::u64_at(dir, ft.restarts_off as usize + b * 8));
        }
        let mut cur_start = 0u64;
        for b in 0..restarts.len() {
            let block_end = restarts.get(b + 1).copied().unwrap_or(raw_len).min(raw_len);
            if block_end <= cur_start {
                continue;
            }
            if block_end - cur_start > max_sub {
                if restarts[b] > cur_start {
                    push_chunked_span(&mut out, cur_start, restarts[b], max_sub);
                    cur_start = restarts[b];
                }
                if block_end - cur_start > max_sub {
                    push_chunked_span(&mut out, cur_start, block_end, max_sub);
                    cur_start = block_end;
                }
            }
        }
        if cur_start < raw_len {
            push_chunked_span(&mut out, cur_start, raw_len, max_sub);
        }
        return Ok(out);
    }
    push_chunked_span(&mut out, 0, raw_len, max_sub);
    Ok(out)
}

fn push_chunked_span(out: &mut Vec<(u64, u32)>, mut lo: u64, hi: u64, max_sub: u64) {
    while lo < hi {
        let take = (hi - lo).min(max_sub) as u32;
        out.push((lo, take));
        lo += u64::from(take);
    }
}

fn parse_opt_var_entries(
    bytes: &[u8],
    max_blk: u32,
    expected_raw_len: u64,
) -> Result<Vec<ScopeOptSubEntry>, SiftError> {
    if bytes.len() < 8 {
        return Err(corrupt("truncated opt var sub-chunk blob"));
    }
    let marker = le::u32_at(bytes, 0);
    if marker != SIFT_SCOPE_OPT_VAR_BIT {
        return Err(corrupt("missing SIFT_SCOPE_OPT_VAR_BIT marker"));
    }
    let cnt = le::u32_at(bytes, bytes.len() - 4) as usize;
    let idx_bytes = cnt
        .checked_mul(ScopeOptSubEntry::WIRE_SIZE)
        .ok_or_else(|| corrupt("opt entry table size overflow"))?;
    if cnt == 0 || idx_bytes + 8 > bytes.len() {
        return Err(corrupt("truncated opt sub-chunk entry table"));
    }
    let idx_off = bytes.len() - 4 - idx_bytes;
    let mut entries = Vec::with_capacity(cnt);
    let mut raw_pos = 0u64;
    for i in 0..cnt {
        let at = idx_off + i * ScopeOptSubEntry::WIRE_SIZE;
        let e = ScopeOptSubEntry::decode(&bytes[at..at + ScopeOptSubEntry::WIRE_SIZE])?;
        let clen = e.stored_len();
        if e.raw_len == 0
            || e.raw_len > max_blk
            || e.raw_off != raw_pos
            || clen == 0
            || !range_within(e.blob_off, u64::from(clen), idx_off as u64)
        {
            return Err(corrupt("invalid ScopeOptSubEntry bounds"));
        }
        raw_pos += u64::from(e.raw_len);
        entries.push(e);
    }
    if raw_pos != expected_raw_len {
        return Err(corrupt("opt sub-chunk total raw_len mismatch"));
    }
    Ok(entries)
}

fn decode_opt_entry_with(
    blob: &[u8],
    e: ScopeOptSubEntry,
    dst: &mut [u8],
    what: &str,
    decompress: impl FnOnce(&[u8], &mut [u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let clen = e.stored_len() as usize;
    let boff = e.blob_off as usize;
    let src = blob
        .get(boff..boff + clen)
        .ok_or_else(|| corrupt(format!("truncated {what} payload")))?;
    if e.is_raw() {
        if clen != dst.len() {
            return Err(corrupt(format!("raw {what} length mismatch")));
        }
        dst.copy_from_slice(src);
    } else {
        decompress(src, dst)?;
    }
    if crc32c(dst) != e.crc {
        return Err(corrupt(format!("{what} CRC32C mismatch")));
    }
    Ok(())
}

fn decode_opt_entry_lz4(
    blob: &[u8],
    e: ScopeOptSubEntry,
    host: Option<&dyn ScopeCodec>,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    decode_opt_entry_with(blob, e, dst, "opt_dir block", |src, out| {
        compress::lz4_decompress_exact(host, src, out)
    })
}

fn decode_opt_entry_zstd(
    blob: &[u8],
    e: ScopeOptSubEntry,
    host: Option<&dyn ScopeCodec>,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    decode_opt_entry_with(blob, e, dst, "opt sub-chunk", |src, out| {
        compress::zstd_decompress_exact(host, src, out)
    })
}
