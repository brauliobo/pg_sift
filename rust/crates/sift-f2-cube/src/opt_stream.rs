//! Unified `OptStream` v1 (`SDS1`/`SLG1`) & Format 2.5 v2 (`SOD2`, `SEC_SCOPE_OPT_DIR`,
//! 64 KiB sub-chunks, 4-slot LRU block cache) + sub-frame dset/group codecs matching
//! `src/col/f2/cube/{opt_stream.h,opt_stream.c,opt_stream_v2.c}` and commit `7db70655d5`.

use std::sync::Arc;

use sift_host::{Host, SiftError};

use crate::le;
use crate::lz4;
use crate::pool::{
    MemSpillFactory, SIFT_SCOPE_SPILL_BLK, ScopePool, SharedPoolBudget, SpillFileFactory,
};
use crate::ring_io::ByteSection;

pub const SIFT_OPT_STREAM_MAGIC_DSET: u32 = 0x5344_5331; // "SDS1"
pub const SIFT_OPT_STREAM_MAGIC_GROUP: u32 = 0x534C_4731; // "SLG1"
pub const SIFT_OPT_DIR_MAGIC: u32 = 0x534F_4432; // "SOD2"
pub const SIFT_OPT_STREAM_VER: u16 = 1;
pub const SIFT_OPT_STREAM_VER_V2: u16 = 2;
pub const SIFT_OPT_STREAM_RESTART: u32 = 256;
pub const OPT_STREAM_FOOTER_SIZE: usize = 32;
pub const OPT_DIR_HDR_SIZE: usize = 72;
/// Format 2.5 `OptStream` v2 sub-chunk packing size (64 KiB).
pub const OPT_V2_SUBCHUNK_BYTES: usize = 64 * 1024;
/// 4-slot LRU cache for restart blocks in `OptStreamReader`.
pub const OPT_LRU_SLOTS: usize = 4;

/// Seeding threshold matching commit `7db70655d5`:
/// seed opt-stream writers when strictly fewer than 50% of keys are dirty
/// (`dirty_keys * 2 < total_keys`).
#[inline]
pub const fn should_seed_opt_writers(dirty_keys: usize, total_keys: usize) -> bool {
    total_keys > 0 && dirty_keys.saturating_mul(2) < total_keys
}

// ---------------------------------------------------------------------------
// Wire footers & v2 directory header (`record.h`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeOptStreamFooter {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nframes: u32,
    pub nrestarts: u32,
    pub restarts_off: u64,
    pub lengths_off: u64,
}

impl SiftScopeOptStreamFooter {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.nframes.to_le_bytes());
        out.extend_from_slice(&self.nrestarts.to_le_bytes());
        out.extend_from_slice(&self.restarts_off.to_le_bytes());
        out.extend_from_slice(&self.lengths_off.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let b = le::check_len(bytes, OPT_STREAM_FOOTER_SIZE, "SiftScopeOptStreamFooter")?;
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            nframes: le::u32_at(b, 8),
            nrestarts: le::u32_at(b, 12),
            restarts_off: le::u64_at(b, 16),
            lengths_off: le::u64_at(b, 24),
        })
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeOptDirHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub dset: SiftScopeOptStreamFooter,
    pub group: SiftScopeOptStreamFooter,
}

impl SiftScopeOptDirHdr {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        self.dset.encode(out);
        self.group.encode(out);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < OPT_DIR_HDR_SIZE {
            return Err(SiftError::corrupt_data("truncated SiftScopeOptDirHdr"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            version: le::u16_at(bytes, 4),
            flags: le::u16_at(bytes, 6),
            dset: SiftScopeOptStreamFooter::decode(&bytes[8..40])?,
            group: SiftScopeOptStreamFooter::decode(&bytes[40..72])?,
        })
    }
}

// ---------------------------------------------------------------------------
// OptStream v2 64 KiB Sub-Chunk Container (for SCT2 v6 / opt-split)
// ---------------------------------------------------------------------------

/// Descriptor for one ≤ 64 KiB sub-chunk of a Format 2.5 `OptStream` v2 payload.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct OptSubChunkDesc {
    pub raw_off: u64,
    pub raw_len: u32,
    pub stored_off: u64,
    pub stored_len: u32,
    pub compressed: bool,
}

/// Packs a raw v2 opt-stream payload into ≤ 64 KiB LZ4-compressed sub-chunks.
pub fn pack_v2_subchunks(
    raw_payload: &[u8],
    host: Option<&dyn Host>,
) -> (Vec<u8>, Vec<OptSubChunkDesc>) {
    let mut stored = Vec::new();
    let mut descs = Vec::new();
    let mut off = 0usize;
    while off < raw_payload.len() {
        let end = (off + OPT_V2_SUBCHUNK_BYTES).min(raw_payload.len());
        let chunk = &raw_payload[off..end];
        let stored_off = stored.len() as u64;
        if let Some(h) = host
            && let Some(comp) = lz4::try_compress(h, chunk)
        {
            stored.extend_from_slice(&comp);
            descs.push(OptSubChunkDesc {
                raw_off: off as u64,
                raw_len: chunk.len() as u32,
                stored_off,
                stored_len: comp.len() as u32,
                compressed: true,
            });
        } else {
            stored.extend_from_slice(chunk);
            descs.push(OptSubChunkDesc {
                raw_off: off as u64,
                raw_len: chunk.len() as u32,
                stored_off,
                stored_len: chunk.len() as u32,
                compressed: false,
            });
        }
        off = end;
    }
    (stored, descs)
}

/// Unpacks a range `[off..off+len)` from v2 64 KiB sub-chunks.
pub fn read_v2_subchunk_range(
    stored: &[u8],
    descs: &[OptSubChunkDesc],
    mut off: u64,
    mut dst: &mut [u8],
    host: Option<&dyn Host>,
) -> Result<(), SiftError> {
    while !dst.is_empty() {
        let idx = (off / OPT_V2_SUBCHUNK_BYTES as u64) as usize;
        let desc = descs
            .get(idx)
            .copied()
            .ok_or_else(|| SiftError::corrupt_data("OptStream v2 sub-chunk index out of range"))?;
        let rel = (off - desc.raw_off) as usize;
        let slice = &stored
            [desc.stored_off as usize..(desc.stored_off as usize + desc.stored_len as usize)];
        if desc.compressed {
            let h = host.ok_or_else(|| {
                SiftError::unsupported(
                    "LZ4 OptStream v2 sub-chunk requires Host decompression",
                    "Pass a Host supporting LZ4.",
                )
            })?;
            let mut raw = vec![0u8; desc.raw_len as usize];
            lz4::decompress_exact(h, slice, &mut raw)?;
            let take = dst.len().min(raw.len().saturating_sub(rel));
            dst[..take].copy_from_slice(&raw[rel..rel + take]);
            off += take as u64;
            dst = &mut dst[take..];
        } else {
            let take = dst.len().min(slice.len().saturating_sub(rel));
            dst[..take].copy_from_slice(&slice[rel..rel + take]);
            off += take as u64;
            dst = &mut dst[take..];
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// OptStreamWriter & OptWriters (v1 + v2 + seeding)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct SeedBase {
    payload: Vec<u8>,
    restarts: Vec<u64>,
    lengths: Vec<u32>,
}

/// Streaming writer for one optional stream (`SDS1` or `SLG1`), backed by [`ScopePool`].
#[derive(Debug)]
pub struct OptStreamWriter {
    pub magic: u32,
    pub nframes: u32,
    pub nrestarts: u32,
    base: SeedBase,
    payload: ScopePool,
    restarts: ScopePool,
    lengths: ScopePool,
}

impl OptStreamWriter {
    pub fn new(
        magic: u32,
        limit: u64,
        budget: Option<Arc<SharedPoolBudget>>,
        factory: Arc<dyn SpillFileFactory>,
    ) -> Self {
        let r_lim = (limit / 8).max(4096);
        let l_lim = (limit / 4).max(8192);
        Self {
            magic,
            nframes: 0,
            nrestarts: 0,
            base: SeedBase::default(),
            payload: ScopePool::new(
                "opt_payload",
                limit,
                SIFT_SCOPE_SPILL_BLK,
                1,
                budget.clone(),
                Arc::clone(&factory),
            ),
            restarts: ScopePool::new(
                "opt_restarts",
                r_lim,
                8192,
                1,
                budget.clone(),
                Arc::clone(&factory),
            ),
            lengths: ScopePool::new("opt_lengths", l_lim, 8192, 1, budget, factory),
        }
    }

    /// Seeds this writer from an existing v1 or v2 section without rewriting old frames.
    pub fn seed_from(&mut self, pay_sec: &[u8], opt_dir: Option<&[u8]>) -> Result<(), SiftError> {
        if pay_sec.is_empty() {
            return Ok(());
        }
        let (dir_sec, ft) = match opt_dir {
            Some(dir) if !dir.is_empty() => (dir, read_opt_dir_footer(dir, self.magic)?),
            _ => (pay_sec, read_opt_v1_footer(pay_sec, self.magic)?),
        };
        let mut restarts = Vec::with_capacity(ft.nrestarts as usize);
        for b in 0..ft.nrestarts as usize {
            restarts.push(le::u64_at(dir_sec, ft.restarts_off as usize + b * 8));
        }
        let mut lengths = Vec::with_capacity(ft.nframes as usize);
        for f in 0..ft.nframes as usize {
            lengths.push(le::u32_at(dir_sec, ft.lengths_off as usize + f * 4));
        }
        let last_block_start = restarts.last().copied().unwrap_or(0);
        let last_start_frame = (ft.nrestarts - 1) * SIFT_OPT_STREAM_RESTART;
        let tail_bytes: u64 = lengths[last_start_frame as usize..]
            .iter()
            .map(|&l| u64::from(l))
            .sum();
        let base_pay_len = (last_block_start + tail_bytes) as usize;
        if base_pay_len > pay_sec.len() {
            return Err(SiftError::corrupt_data(
                "seeded opt-stream payload truncated",
            ));
        }
        self.base = SeedBase {
            payload: pay_sec[..base_pay_len].to_vec(),
            restarts,
            lengths,
        };
        self.nframes = ft.nframes;
        self.nrestarts = ft.nrestarts;
        Ok(())
    }

    pub fn append(&mut self, data: &[u8], host: Option<&dyn Host>) -> Result<u32, SiftError> {
        let ord = self.nframes;
        if ord.is_multiple_of(SIFT_OPT_STREAM_RESTART) {
            let off = self.base.payload.len() as u64 + self.payload.len();
            self.restarts.append(&off.to_le_bytes(), host)?;
            self.nrestarts += 1;
        }
        if !data.is_empty() {
            self.payload.append(data, host)?;
        }
        self.lengths
            .append(&(data.len() as u32).to_le_bytes(), host)?;
        self.nframes += 1;
        Ok(ord)
    }

    /// Emits a self-contained Format 2.3/2.4 `OptStream` v1 section (`SDS1`/`SLG1`).
    pub fn emit_v1(&mut self, host: Option<&dyn Host>) -> Result<Vec<u8>, SiftError> {
        if self.nframes == 0 {
            return Ok(Vec::new());
        }
        self.payload.seal(host)?;
        self.restarts.seal(host)?;
        self.lengths.seal(host)?;

        let mut out = Vec::new();
        out.extend_from_slice(&self.base.payload);
        out.extend_from_slice(&self.payload.to_vec(host)?);
        let pad = (8 - (out.len() & 7)) & 7;
        out.resize(out.len() + pad, 0);

        let restarts_off = out.len() as u64;
        for &r in &self.base.restarts {
            out.extend_from_slice(&r.to_le_bytes());
        }
        out.extend_from_slice(&self.restarts.to_vec(host)?);

        let lengths_off = out.len() as u64;
        self.base
            .lengths
            .iter()
            .for_each(|l| out.extend_from_slice(&l.to_le_bytes()));
        out.extend_from_slice(&self.lengths.to_vec(host)?);

        let ft = SiftScopeOptStreamFooter {
            magic: self.magic,
            version: SIFT_OPT_STREAM_VER,
            flags: 0,
            nframes: self.nframes,
            nrestarts: self.nrestarts,
            restarts_off,
            lengths_off,
        };
        ft.encode(&mut out);
        Ok(out)
    }

    fn emit_v2_payload(&mut self, host: Option<&dyn Host>) -> Result<Vec<u8>, SiftError> {
        if self.nframes == 0 {
            return Ok(Vec::new());
        }
        self.payload.seal(host)?;
        let mut out = self.base.payload.clone();
        out.extend_from_slice(&self.payload.to_vec(host)?);
        Ok(out)
    }

    fn emit_v2_dir_entries(
        &mut self,
        out: &mut Vec<u8>,
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        if self.nframes == 0 {
            return Ok(());
        }
        self.restarts.seal(host)?;
        self.lengths.seal(host)?;
        for &r in &self.base.restarts {
            out.extend_from_slice(&r.to_le_bytes());
        }
        out.extend_from_slice(&self.restarts.to_vec(host)?);
        for &l in &self.base.lengths {
            out.extend_from_slice(&l.to_le_bytes());
        }
        out.extend_from_slice(&self.lengths.to_vec(host)?);
        Ok(())
    }
}

/// Pair of `dset` + `group` optional stream writers (`SiftOptWriters`).
#[derive(Debug)]
pub struct OptWriters {
    pub dset: OptStreamWriter,
    pub group: OptStreamWriter,
    pub v2: bool,
    pub seeded: bool,
}

/// Output of Format 2.5 `OptStream` v2 emission (`emit_v2`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OptV2Emitted {
    pub dset_payload: Vec<u8>,
    pub group_payload: Vec<u8>,
    pub opt_dir: Vec<u8>,
}

impl OptWriters {
    pub fn new(limit: u64, budget: Option<Arc<SharedPoolBudget>>, v2: bool) -> Self {
        let factory: Arc<dyn SpillFileFactory> = Arc::new(MemSpillFactory::default());
        Self {
            dset: OptStreamWriter::new(
                SIFT_OPT_STREAM_MAGIC_DSET,
                limit,
                budget.clone(),
                Arc::clone(&factory),
            ),
            group: OptStreamWriter::new(SIFT_OPT_STREAM_MAGIC_GROUP, limit, budget, factory),
            v2,
            seeded: false,
        }
    }

    /// Seeds both writers from an old object if `should_seed_opt_writers(dirty_keys, total_keys)` holds.
    pub fn maybe_seed(
        &mut self,
        dirty_keys: usize,
        total_keys: usize,
        old_dset: &[u8],
        old_group: &[u8],
        old_opt_dir: Option<&[u8]>,
    ) -> Result<bool, SiftError> {
        if !should_seed_opt_writers(dirty_keys, total_keys) {
            return Ok(false);
        }
        if old_dset.is_empty() && old_group.is_empty() {
            return Ok(false);
        }
        self.dset.seed_from(old_dset, old_opt_dir)?;
        self.group.seed_from(old_group, old_opt_dir)?;
        self.seeded = true;
        Ok(true)
    }

    /// Emits Format 2.5 separated `OptStream` v2 (`SEC_SCOPE_DSET_STREAMS`,
    /// `SEC_SCOPE_LAZY_GROUPS`, and `SEC_SCOPE_OPT_DIR` `SOD2`) matching `sift_opt_writers_emit_v2`.
    pub fn emit_v2(&mut self, host: Option<&dyn Host>) -> Result<OptV2Emitted, SiftError> {
        let dset_payload = self.dset.emit_v2_payload(host)?;
        let group_payload = self.group.emit_v2_payload(host)?;
        let have_dset = self.dset.nframes > 0;
        let have_group = self.group.nframes > 0;
        if !have_dset && !have_group {
            return Ok(OptV2Emitted::default());
        }
        let mut off = OPT_DIR_HDR_SIZE as u64;
        let plan = |w: &OptStreamWriter, off_io: &mut u64| -> SiftScopeOptStreamFooter {
            if w.nframes == 0 {
                return SiftScopeOptStreamFooter::default();
            }
            *off_io = (*off_io + 7) & !7;
            let restarts_off = *off_io;
            *off_io += u64::from(w.nrestarts) * 8;
            let lengths_off = *off_io;
            *off_io += u64::from(w.nframes) * 4;
            SiftScopeOptStreamFooter {
                magic: w.magic,
                version: SIFT_OPT_STREAM_VER_V2,
                flags: 0,
                nframes: w.nframes,
                nrestarts: w.nrestarts,
                restarts_off,
                lengths_off,
            }
        };
        let dh = SiftScopeOptDirHdr {
            magic: SIFT_OPT_DIR_MAGIC,
            version: SIFT_OPT_STREAM_VER_V2,
            flags: 0,
            dset: plan(&self.dset, &mut off),
            group: plan(&self.group, &mut off),
        };
        let mut opt_dir = Vec::new();
        dh.encode(&mut opt_dir);
        self.dset.emit_v2_dir_entries(&mut opt_dir, host)?;
        if have_dset && have_group {
            let pad = (8 - (opt_dir.len() & 7)) & 7;
            opt_dir.resize(opt_dir.len() + pad, 0);
        }
        self.group.emit_v2_dir_entries(&mut opt_dir, host)?;
        Ok(OptV2Emitted {
            dset_payload,
            group_payload,
            opt_dir,
        })
    }
}

// ---------------------------------------------------------------------------
// OptStreamReader (v1 + v2 with 4-slot LRU restart-block cache)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct OptLruSlot {
    valid: bool,
    block: u32,
    used: u64,
    block_off: u64,
    lens: Vec<u32>,
}

/// Unified v1/v2 reader for one optional stream with a 4-slot LRU block cache.
#[derive(Debug)]
pub struct OptStreamReader<'a> {
    magic: u32,
    pay_sec: &'a [u8],
    dir_sec: &'a [u8],
    is_v2: bool,
    footer: SiftScopeOptStreamFooter,
    subchunks: Option<&'a [OptSubChunkDesc]>,
    clock: u64,
    lru: [OptLruSlot; OPT_LRU_SLOTS],
    pub cache_hits: u64,
    pub cache_misses: u64,
}

impl<'a> OptStreamReader<'a> {
    pub fn open_v1(pay_sec: &'a [u8], expect_magic: u32) -> Result<Self, SiftError> {
        let footer = read_opt_v1_footer(pay_sec, expect_magic)?;
        Ok(Self {
            magic: expect_magic,
            pay_sec,
            dir_sec: pay_sec,
            is_v2: false,
            footer,
            subchunks: None,
            clock: 0,
            lru: core::array::from_fn(|_| OptLruSlot::default()),
            cache_hits: 0,
            cache_misses: 0,
        })
    }

    pub fn open_v2(
        pay_sec: &'a [u8],
        opt_dir: &'a [u8],
        expect_magic: u32,
        subchunks: Option<&'a [OptSubChunkDesc]>,
    ) -> Result<Self, SiftError> {
        let footer = read_opt_dir_footer(opt_dir, expect_magic)?;
        Ok(Self {
            magic: expect_magic,
            pay_sec,
            dir_sec: opt_dir,
            is_v2: true,
            footer,
            subchunks,
            clock: 0,
            lru: core::array::from_fn(|_| OptLruSlot::default()),
            cache_hits: 0,
            cache_misses: 0,
        })
    }

    #[inline]
    pub fn footer(&self) -> SiftScopeOptStreamFooter {
        self.footer
    }

    pub fn read_frame(
        &mut self,
        ordinal: u32,
        host: Option<&dyn Host>,
    ) -> Result<Vec<u8>, SiftError> {
        if self.footer.magic != self.magic || ordinal >= self.footer.nframes {
            return Err(SiftError::corrupt_data(
                "OptStream frame ordinal out of range",
            ));
        }
        let pay_lim = if self.is_v2 {
            if let Some(sc) = self.subchunks {
                sc.last().map_or(0, |d| d.raw_off + u64::from(d.raw_len))
            } else {
                self.pay_sec.len() as u64
            }
        } else {
            self.footer.restarts_off
        };
        let block = ordinal / SIFT_OPT_STREAM_RESTART;
        let in_block = (ordinal % SIFT_OPT_STREAM_RESTART) as usize;
        let slot_idx = self.load_block_slot(block)?;
        let slot = &self.lru[slot_idx];
        let mut off = slot.block_off;
        for &l in &slot.lens[..in_block] {
            if off > pay_lim || u64::from(l) > pay_lim - off {
                return Err(SiftError::corrupt_data(
                    "OptStream frame offset exceeds payload",
                ));
            }
            off += u64::from(l);
        }
        let flen = slot.lens[in_block] as usize;
        if off > pay_lim || (flen as u64) > pay_lim - off {
            return Err(SiftError::corrupt_data(
                "OptStream frame length exceeds payload",
            ));
        }
        let mut out = vec![0u8; flen];
        if flen > 0 {
            if let Some(descs) = self.subchunks {
                read_v2_subchunk_range(self.pay_sec, descs, off, &mut out, host)?;
            } else {
                self.pay_sec.read_at(off, &mut out)?;
            }
        }
        Ok(out)
    }

    fn load_block_slot(&mut self, block: u32) -> Result<usize, SiftError> {
        for i in 0..OPT_LRU_SLOTS {
            if self.lru[i].valid && self.lru[i].block == block {
                self.clock += 1;
                self.lru[i].used = self.clock;
                self.cache_hits += 1;
                return Ok(i);
            }
        }
        self.cache_misses += 1;
        let mut victim = 0usize;
        for i in 1..OPT_LRU_SLOTS {
            if !self.lru[i].valid
                || (self.lru[victim].valid && self.lru[i].used < self.lru[victim].used)
            {
                victim = i;
            }
        }
        let cnt = SIFT_OPT_STREAM_RESTART.min(self.footer.nframes - block * SIFT_OPT_STREAM_RESTART)
            as usize;
        let r_off = self.footer.restarts_off as usize + (block as usize) * 8;
        let l_off = self.footer.lengths_off as usize
            + (block as usize) * (SIFT_OPT_STREAM_RESTART as usize) * 4;
        if r_off + 8 > self.dir_sec.len() || l_off + cnt * 4 > self.dir_sec.len() {
            return Err(SiftError::corrupt_data(
                "OptStream directory block out of bounds",
            ));
        }
        let block_off = le::u64_at(self.dir_sec, r_off);
        let mut lens = Vec::with_capacity(cnt);
        for i in 0..cnt {
            lens.push(le::u32_at(self.dir_sec, l_off + i * 4));
        }
        self.clock += 1;
        self.lru[victim] = OptLruSlot {
            valid: true,
            block,
            used: self.clock,
            block_off,
            lens,
        };
        Ok(victim)
    }
}

/// Pair of active `OptStreamReader`s passed to `decode_cube_ext`.
#[derive(Debug)]
pub struct OptStreamSources<'a> {
    pub dset: Option<OptStreamReader<'a>>,
    pub group: Option<OptStreamReader<'a>>,
}

impl OptStreamSources<'_> {
    pub fn read_dset_frame(
        &mut self,
        ord: u32,
        host: Option<&dyn Host>,
    ) -> Result<Vec<u8>, SiftError> {
        let r = self
            .dset
            .as_mut()
            .ok_or_else(|| SiftError::corrupt_data("missing dset OptStreamReader"))?;
        r.read_frame(ord, host)
    }

    pub fn read_group_frame(
        &mut self,
        ord: u32,
        host: Option<&dyn Host>,
    ) -> Result<Vec<u8>, SiftError> {
        let r = self
            .group
            .as_mut()
            .ok_or_else(|| SiftError::corrupt_data("missing group OptStreamReader"))?;
        r.read_frame(ord, host)
    }
}

pub fn read_opt_v1_footer(
    sec: &[u8],
    expect_magic: u32,
) -> Result<SiftScopeOptStreamFooter, SiftError> {
    if sec.len() < OPT_STREAM_FOOTER_SIZE {
        return Err(SiftError::corrupt_data("truncated OptStream v1 section"));
    }
    let ft = SiftScopeOptStreamFooter::decode(&sec[sec.len() - OPT_STREAM_FOOTER_SIZE..])?;
    validate_opt_footer(
        &ft,
        expect_magic,
        SIFT_OPT_STREAM_VER,
        0,
        (sec.len() - OPT_STREAM_FOOTER_SIZE) as u64,
        true,
        "v1",
    )?;
    Ok(ft)
}

fn validate_opt_footer(
    ft: &SiftScopeOptStreamFooter,
    expect_magic: u32,
    expect_ver: u16,
    min_off: u64,
    lim: u64,
    exact_end: bool,
    tag: &str,
) -> Result<(), SiftError> {
    if ft.magic != expect_magic || ft.version != expect_ver || ft.flags != 0 || ft.nframes == 0 {
        return Err(SiftError::corrupt_data(format!(
            "invalid OptStream {tag} footer"
        )));
    }
    if ft.nrestarts != ft.nframes.div_ceil(SIFT_OPT_STREAM_RESTART) {
        return Err(SiftError::corrupt_data(format!(
            "invalid OptStream {tag} restart count"
        )));
    }
    let rbytes = u64::from(ft.nrestarts) * 8;
    let lbytes = u64::from(ft.nframes) * 4;
    let tail_bad = if exact_end {
        lbytes != lim - ft.lengths_off
    } else {
        lbytes > lim - ft.lengths_off
    };
    if ft.restarts_off < min_off
        || ft.restarts_off > lim
        || rbytes > lim - ft.restarts_off
        || ft.lengths_off != ft.restarts_off + rbytes
        || tail_bad
    {
        return Err(SiftError::corrupt_data(format!(
            "invalid OptStream {tag} directory layout"
        )));
    }
    Ok(())
}

pub fn read_opt_dir_footer(
    opt_dir: &[u8],
    expect_magic: u32,
) -> Result<SiftScopeOptStreamFooter, SiftError> {
    let dh = SiftScopeOptDirHdr::decode(opt_dir)?;
    if dh.magic != SIFT_OPT_DIR_MAGIC || dh.version != SIFT_OPT_STREAM_VER_V2 || dh.flags != 0 {
        return Err(SiftError::corrupt_data(
            "invalid OptStream v2 directory header",
        ));
    }
    let src = if expect_magic == SIFT_OPT_STREAM_MAGIC_DSET {
        dh.dset
    } else {
        dh.group
    };
    validate_opt_footer(
        &src,
        expect_magic,
        SIFT_OPT_STREAM_VER_V2,
        OPT_DIR_HDR_SIZE as u64,
        opt_dir.len() as u64,
        false,
        "v2",
    )?;
    Ok(src)
}

pub fn verify_opt_stream_v1(sec: &[u8], expect_magic: u32) -> Result<(), SiftError> {
    if sec.is_empty() {
        return Ok(());
    }
    let ft = read_opt_v1_footer(sec, expect_magic)?;
    let off = verify_opt_ranges(sec, &ft, ft.restarts_off)?;
    if off <= ft.restarts_off && ft.restarts_off - off < 8 {
        Ok(())
    } else {
        Err(SiftError::corrupt_data(
            "OptStream v1 payload padding out of bounds",
        ))
    }
}

pub fn verify_opt_stream_v2(
    pay_sec: &[u8],
    opt_dir: &[u8],
    expect_magic: u32,
) -> Result<(), SiftError> {
    if pay_sec.is_empty() {
        return Ok(());
    }
    let ft = read_opt_dir_footer(opt_dir, expect_magic)?;
    let off = verify_opt_ranges(opt_dir, &ft, pay_sec.len() as u64)?;
    if off == pay_sec.len() as u64 {
        Ok(())
    } else {
        Err(SiftError::corrupt_data(
            "OptStream v2 payload length mismatch",
        ))
    }
}

fn verify_opt_ranges(
    dir_sec: &[u8],
    ft: &SiftScopeOptStreamFooter,
    pay_end: u64,
) -> Result<u64, SiftError> {
    let mut off = 0u64;
    for b in 0..ft.nrestarts {
        let roff = le::u64_at(dir_sec, ft.restarts_off as usize + (b as usize) * 8);
        if roff != off {
            return Err(SiftError::corrupt_data("OptStream restart offset mismatch"));
        }
        let cnt = SIFT_OPT_STREAM_RESTART.min(ft.nframes - b * SIFT_OPT_STREAM_RESTART);
        let lbase = ft.lengths_off as usize + (b as usize) * (SIFT_OPT_STREAM_RESTART as usize) * 4;
        for i in 0..cnt as usize {
            let l = u64::from(le::u32_at(dir_sec, lbase + i * 4));
            if off > pay_end || l > pay_end - off {
                return Err(SiftError::corrupt_data("OptStream frame overflows payload"));
            }
            off += l;
        }
    }
    Ok(off)
}

pub use crate::opt_frames::{
    decode_dim_sparse, decode_dset_frame, decode_group_frame, decode_one_dset, dset_present_mask,
    encode_dim_sparse, encode_dset_frame, encode_group_frame, encode_one_dset, group_present_mask,
};
