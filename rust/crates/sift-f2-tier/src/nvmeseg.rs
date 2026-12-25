//! Persistent local NVMe multi-64 KiB segment cache (`SNVM`/`SNVF`) with
//! CRC32C-protected segment indexes, bounded byte budget, LRU segment eviction,
//! and crash-safe restart recovery matching `src/col/f2/tier/nvmeseg.{h,c}`.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::crypto::crc32c_extend;
use crate::{TierError, TierResult, le};

/// Magic for per-chunk trailer (`CHUNK_MAGIC = "SFCK"`).
pub const CHUNK_MAGIC: u32 = 0x4B43_4653;
/// Magic for NVMe segment header (`"SNVM"`).
pub const NVME_SEG_MAGIC: u32 = 0x534E_564D;
/// Magic for NVMe segment footer (`"SNVF"`).
pub const NVME_FTR_MAGIC: u32 = 0x534E_5646;
/// NVMe segment wire format version.
pub const NVME_SEG_VERSION: u16 = 1;
/// 64 KiB alignment unit (`SIFT_NVME_SEG_UNIT`).
pub const NVME_SEG_UNIT: u32 = 65_536;
/// Maximum entries per segment (`NVME_SEG_MAX_ENTRIES`).
pub const NVME_SEG_MAX_ENTRIES: u32 = 4096;
/// Minimum target segment size (128 KiB).
pub const NVME_SEG_MIN_BYTES: u32 = 2 * NVME_SEG_UNIT;
/// Maximum target segment size (16 MiB).
pub const NVME_SEG_MAX_BYTES: u32 = 16 << 20;

/// 8-byte per-chunk trailer (`ChunkTrailer` in `cache_int.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkTrailer {
    pub crc32c: u32,
    pub magic: u32,
}

impl ChunkTrailer {
    pub const WIRE_SIZE: usize = 8;

    pub fn new(payload: &[u8]) -> Self {
        Self {
            crc32c: crc32c_extend(0, payload),
            magic: CHUNK_MAGIC,
        }
    }

    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        le::put_u32_at(&mut out, 0, self.crc32c);
        le::put_u32_at(&mut out, 4, self.magic);
        out
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("ChunkTrailer truncated"));
        }
        Ok(Self {
            crc32c: le::u32_at(src, 0),
            magic: le::u32_at(src, 4),
        })
    }
}

/// 64-byte NVMe segment header (`SiftNvmeSegHeader`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NvmeSegHeader {
    pub magic: u32,
    pub version: u16,
    pub hdr_size: u16,
    pub seg_id: u32,
    pub flags: u32,
    pub data_end: u64,
    pub index_off: u64,
    pub index_count: u32,
    pub index_crc32c: u32,
    pub created_ns: u64,
    pub total_payload_bytes: u32,
    pub pad: [u32; 2],
    pub hdr_crc32c: u32,
}

impl NvmeSegHeader {
    pub const WIRE_SIZE: usize = 64;

    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        le::put_u32_at(&mut out, 0, self.magic);
        le::put_u16_at(&mut out, 4, self.version);
        le::put_u16_at(&mut out, 6, self.hdr_size);
        le::put_u32_at(&mut out, 8, self.seg_id);
        le::put_u32_at(&mut out, 12, self.flags);
        le::put_u64_at(&mut out, 16, self.data_end);
        le::put_u64_at(&mut out, 24, self.index_off);
        le::put_u32_at(&mut out, 32, self.index_count);
        le::put_u32_at(&mut out, 36, self.index_crc32c);
        le::put_u64_at(&mut out, 40, self.created_ns);
        le::put_u32_at(&mut out, 48, self.total_payload_bytes);
        le::put_u32_at(&mut out, 52, self.pad[0]);
        le::put_u32_at(&mut out, 56, self.pad[1]);
        le::put_u32_at(&mut out, 60, self.hdr_crc32c);
        out
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("NvmeSegHeader truncated"));
        }
        Ok(Self {
            magic: le::u32_at(src, 0),
            version: le::u16_at(src, 4),
            hdr_size: le::u16_at(src, 6),
            seg_id: le::u32_at(src, 8),
            flags: le::u32_at(src, 12),
            data_end: le::u64_at(src, 16),
            index_off: le::u64_at(src, 24),
            index_count: le::u32_at(src, 32),
            index_crc32c: le::u32_at(src, 36),
            created_ns: le::u64_at(src, 40),
            total_payload_bytes: le::u32_at(src, 48),
            pad: [le::u32_at(src, 52), le::u32_at(src, 56)],
            hdr_crc32c: le::u32_at(src, 60),
        })
    }

    pub fn compute_crc(&self) -> u32 {
        let mut copy = *self;
        copy.hdr_crc32c = 0;
        crc32c_extend(0, &copy.encode())
    }

    /// Updates header offsets/counts/CRCs for a newly appended chunk and returns
    /// `(encoded_entries_bytes, signed_footer)`.
    pub fn finalize_segment(
        &mut self,
        rec_off: u32,
        payload_bytes: u32,
        entries: &[NvmeSegEntry],
    ) -> (Vec<u8>, NvmeSegFooter) {
        let (raw_entries, index_crc32c) = encode_entries(entries);
        self.data_end =
            u64::from(rec_off) + u64::from(payload_bytes) + ChunkTrailer::WIRE_SIZE as u64;
        self.index_off = self.data_end;
        self.index_count = entries.len() as u32;
        self.index_crc32c = index_crc32c;
        self.total_payload_bytes = self.total_payload_bytes.wrapping_add(payload_bytes);
        self.hdr_crc32c = self.compute_crc();
        let mut ftr = NvmeSegFooter {
            magic: NVME_FTR_MAGIC,
            seg_id: self.seg_id,
            index_off: self.index_off,
            index_count: self.index_count,
            index_crc32c: self.index_crc32c,
            pad: 0,
            footer_crc32c: 0,
        };
        ftr.footer_crc32c = ftr.compute_crc();
        (raw_entries, ftr)
    }
}

/// 40-byte NVMe segment index entry (`SiftNvmeSegEntry`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NvmeSegEntry {
    pub hash_hi: u64,
    pub hash_lo: u64,
    pub idx: u32,
    pub off: u32,
    pub bytes: u32,
    pub payload_crc32c: u32,
    pub pad: u64,
}

impl NvmeSegEntry {
    pub const WIRE_SIZE: usize = 40;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.hash_hi);
        le::put_u64_at(dst, 8, self.hash_lo);
        le::put_u32_at(dst, 16, self.idx);
        le::put_u32_at(dst, 20, self.off);
        le::put_u32_at(dst, 24, self.bytes);
        le::put_u32_at(dst, 28, self.payload_crc32c);
        le::put_u64_at(dst, 32, self.pad);
    }

    pub fn decode(src: &[u8]) -> Self {
        Self {
            hash_hi: le::u64_at(src, 0),
            hash_lo: le::u64_at(src, 8),
            idx: le::u32_at(src, 16),
            off: le::u32_at(src, 20),
            bytes: le::u32_at(src, 24),
            payload_crc32c: le::u32_at(src, 28),
            pad: le::u64_at(src, 32),
        }
    }
}

/// 32-byte NVMe segment footer (`SiftNvmeSegFooter`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NvmeSegFooter {
    pub magic: u32,
    pub seg_id: u32,
    pub index_off: u64,
    pub index_count: u32,
    pub index_crc32c: u32,
    pub pad: u32,
    pub footer_crc32c: u32,
}

impl NvmeSegFooter {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        le::put_u32_at(&mut out, 0, self.magic);
        le::put_u32_at(&mut out, 4, self.seg_id);
        le::put_u64_at(&mut out, 8, self.index_off);
        le::put_u32_at(&mut out, 16, self.index_count);
        le::put_u32_at(&mut out, 20, self.index_crc32c);
        le::put_u32_at(&mut out, 24, self.pad);
        le::put_u32_at(&mut out, 28, self.footer_crc32c);
        out
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("NvmeSegFooter truncated"));
        }
        Ok(Self {
            magic: le::u32_at(src, 0),
            seg_id: le::u32_at(src, 4),
            index_off: le::u64_at(src, 8),
            index_count: le::u32_at(src, 16),
            index_crc32c: le::u32_at(src, 20),
            pad: le::u32_at(src, 24),
            footer_crc32c: le::u32_at(src, 28),
        })
    }

    pub fn compute_crc(&self) -> u32 {
        let mut copy = *self;
        copy.footer_crc32c = 0;
        crc32c_extend(0, &copy.encode())
    }
}

/// Location of a chunk inside a persistent NVMe segment (`SiftFcLoc`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NvmeChunkLoc {
    pub bytes: u32,
    pub seg_id: u32,
    pub seg_off: u32,
    pub payload_crc: u32,
}

/// Hit/miss/eviction/recovery telemetry for `NvmeSegCache`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NvmeSegStats {
    pub hits: u64,
    pub misses: u64,
    pub stores: u64,
    pub evictions: u64,
    pub recovered_segments: u64,
    pub recovered_chunks: u64,
    pub corrupt_segments_unlinked: u64,
    pub resident_bytes: u64,
    pub resident_chunks: u64,
}

type ChunkKey = (u64, u64, u32);

#[derive(Clone, Debug)]
struct SegMeta {
    file_bytes: u64,
    last_used: u64,
    keys: Vec<ChunkKey>,
}

/// Crash-safe persistent multi-64 KiB NVMe segment cache with LRU segment eviction.
#[derive(Debug)]
pub struct NvmeSegCache {
    dir: PathBuf,
    budget_bytes: u64,
    target_seg_bytes: u32,
    active_seg: u32,
    next_seg: u32,
    clock: u64,
    chunks: HashMap<ChunkKey, NvmeChunkLoc>,
    segments: BTreeMap<u32, SegMeta>,
    stats: NvmeSegStats,
}

impl NvmeSegCache {
    /// Opens or recovers a persistent NVMe segment cache in `dir`.
    pub fn open(dir: impl AsRef<Path>, budget_bytes: u64) -> TierResult<Self> {
        Self::open_with_target(dir, budget_bytes, Self::default_target_bytes(budget_bytes))
    }

    /// Opens with an explicit target segment size (aligned down to 64 KiB,
    /// useful for deterministic eviction testing).
    pub fn open_with_target(
        dir: impl AsRef<Path>,
        budget_bytes: u64,
        target_seg_bytes: u32,
    ) -> TierResult<Self> {
        if budget_bytes < u64::from(NVME_SEG_UNIT) {
            return Err(TierError::arg(
                "NVMe segment cache budget must be at least 64 KiB",
            ));
        }
        let dir_path = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir_path)?;
        let aligned_target = (target_seg_bytes.max(NVME_SEG_UNIT) / NVME_SEG_UNIT) * NVME_SEG_UNIT;
        let mut cache = Self {
            dir: dir_path,
            budget_bytes,
            target_seg_bytes: aligned_target,
            active_seg: 0,
            next_seg: 1,
            clock: 0,
            chunks: HashMap::new(),
            segments: BTreeMap::new(),
            stats: NvmeSegStats::default(),
        };
        cache.recover()?;
        Ok(cache)
    }

    pub fn default_target_bytes(budget: u64) -> u32 {
        let raw = budget / 64;
        let clamped =
            raw.clamp(u64::from(NVME_SEG_MIN_BYTES), u64::from(NVME_SEG_MAX_BYTES)) as u32;
        (clamped / NVME_SEG_UNIT) * NVME_SEG_UNIT
    }

    pub fn seg_path(&self, seg_id: u32) -> PathBuf {
        self.dir.join(format!("seg-{seg_id:08x}.nvme"))
    }

    pub fn stats(&self) -> NvmeSegStats {
        self.stats
    }

    pub fn segment_ids(&self) -> Vec<u32> {
        self.segments.keys().copied().collect()
    }

    pub fn contains(&self, hi: u64, lo: u64, idx: u32) -> bool {
        self.chunks.contains_key(&(hi, lo, idx))
    }

    pub fn parse_seg_name(name: &str) -> Option<u32> {
        let body = name.strip_prefix("seg-")?.strip_suffix(".nvme")?;
        if body.len() != 8 {
            return None;
        }
        let id = u32::from_str_radix(body, 16).ok()?;
        (id > 0).then_some(id)
    }

    pub fn load_seg_index(
        path: &Path,
        expect_seg_id: u32,
    ) -> Option<(NvmeSegHeader, Vec<NvmeSegEntry>, u64)> {
        let mut file = File::open(path).ok()?;
        let file_len = file.metadata().ok()?.len();
        if file_len < (NvmeSegHeader::WIRE_SIZE + NvmeSegFooter::WIRE_SIZE) as u64 {
            return None;
        }
        let mut hdr_buf = [0u8; NvmeSegHeader::WIRE_SIZE];
        file.read_exact(&mut hdr_buf).ok()?;
        let hdr = NvmeSegHeader::decode(&hdr_buf).ok()?;
        if hdr.magic != NVME_SEG_MAGIC
            || hdr.version != NVME_SEG_VERSION
            || usize::from(hdr.hdr_size) != NvmeSegHeader::WIRE_SIZE
            || hdr.seg_id != expect_seg_id
            || hdr.hdr_crc32c != hdr.compute_crc()
        {
            return None;
        }
        if hdr.data_end < NvmeSegHeader::WIRE_SIZE as u64
            || hdr.index_off != hdr.data_end
            || hdr.index_count > NVME_SEG_MAX_ENTRIES
        {
            return None;
        }
        let idx_bytes = hdr.index_count as usize * NvmeSegEntry::WIRE_SIZE;
        let needed = hdr
            .index_off
            .checked_add(idx_bytes as u64)?
            .checked_add(NvmeSegFooter::WIRE_SIZE as u64)?;
        if file_len < needed {
            return None;
        }
        file.seek(SeekFrom::Start(hdr.index_off + idx_bytes as u64))
            .ok()?;
        let mut ftr_buf = [0u8; NvmeSegFooter::WIRE_SIZE];
        file.read_exact(&mut ftr_buf).ok()?;
        let ftr = NvmeSegFooter::decode(&ftr_buf).ok()?;
        if ftr.magic != NVME_FTR_MAGIC
            || ftr.seg_id != hdr.seg_id
            || ftr.index_off != hdr.index_off
            || ftr.index_count != hdr.index_count
            || ftr.index_crc32c != hdr.index_crc32c
            || ftr.footer_crc32c != ftr.compute_crc()
        {
            return None;
        }
        let mut entries = Vec::with_capacity(hdr.index_count as usize);
        if idx_bytes > 0 {
            let mut raw = vec![0u8; idx_bytes];
            file.seek(SeekFrom::Start(hdr.index_off)).ok()?;
            file.read_exact(&mut raw).ok()?;
            if crc32c_extend(0, &raw) != hdr.index_crc32c {
                return None;
            }
            for chunk in raw.chunks_exact(NvmeSegEntry::WIRE_SIZE) {
                entries.push(NvmeSegEntry::decode(chunk));
            }
        }
        Some((hdr, entries, file_len))
    }

    /// Crash-safe recovery scanning existing `seg-*.nvme` files.
    fn recover(&mut self) -> TierResult<()> {
        let mut seg_ids = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.contains(".tmp.") {
                let _ = fs::remove_file(&path);
                continue;
            }
            if let Some(id) = Self::parse_seg_name(&name)
                && entry.file_type()?.is_file()
            {
                seg_ids.push(id);
            }
        }
        seg_ids.sort_unstable();
        let mut max_seg = 0u32;
        for seg_id in seg_ids {
            max_seg = max_seg.max(seg_id);
            let path = self.seg_path(seg_id);
            let Some((_hdr, entries, file_bytes)) = Self::load_seg_index(&path, seg_id) else {
                let _ = fs::remove_file(&path);
                self.stats.corrupt_segments_unlinked += 1;
                continue;
            };
            self.clock += 1;
            let mut keys = Vec::with_capacity(entries.len());
            for e in entries {
                let k = (e.hash_hi, e.hash_lo, e.idx);
                self.chunks.insert(
                    k,
                    NvmeChunkLoc {
                        bytes: e.bytes,
                        seg_id,
                        seg_off: e.off,
                        payload_crc: e.payload_crc32c,
                    },
                );
                keys.push(k);
                self.stats.recovered_chunks += 1;
            }
            self.segments.insert(
                seg_id,
                SegMeta {
                    file_bytes,
                    last_used: self.clock,
                    keys,
                },
            );
            self.stats.recovered_segments += 1;
        }
        self.next_seg = max_seg + 1;
        self.recompute_resident();
        self.evict_for_budget(0);
        Ok(())
    }

    fn recompute_resident(&mut self) {
        self.stats.resident_bytes = self.segments.values().map(|s| s.file_bytes).sum();
        self.stats.resident_chunks = self.chunks.len() as u64;
    }

    fn evict_for_budget(&mut self, keep_seg_id: u32) {
        while self.stats.resident_bytes > self.budget_bytes {
            let victim = self
                .segments
                .iter()
                .filter(|&(&id, _)| id != keep_seg_id)
                .min_by_key(|&(&id, meta)| (meta.last_used, id))
                .map(|(&id, _)| id);
            let Some(vic_id) = victim else {
                break;
            };
            self.drop_segment(vic_id);
            self.stats.evictions += 1;
        }
    }

    fn drop_segment(&mut self, seg_id: u32) {
        if let Some(meta) = self.segments.remove(&seg_id) {
            for k in meta.keys {
                if let Some(loc) = self.chunks.get(&k)
                    && loc.seg_id == seg_id
                {
                    self.chunks.remove(&k);
                }
            }
            let _ = fs::remove_file(self.seg_path(seg_id));
            if self.active_seg == seg_id {
                self.active_seg = 0;
            }
            self.recompute_resident();
        }
    }

    /// Stores a chunk into the active NVMe segment (rolling segments as needed).
    pub fn store_chunk(
        &mut self,
        hi: u64,
        lo: u64,
        idx: u32,
        payload: &[u8],
    ) -> TierResult<NvmeChunkLoc> {
        let bytes = u32::try_from(payload.len())
            .map_err(|_| TierError::too_large("NVMe chunk payload exceeds u32"))?;
        let crc = crc32c_extend(0, payload);
        let trailer = ChunkTrailer {
            crc32c: crc,
            magic: CHUNK_MAGIC,
        };

        let mut seg_id = self.active_seg;
        let mut loaded: Option<(NvmeSegHeader, Vec<NvmeSegEntry>)> = None;
        if seg_id > 0 {
            let path = self.seg_path(seg_id);
            if let Some((hdr, entries, _)) = Self::load_seg_index(&path, seg_id) {
                let need = hdr.data_end
                    + u64::from(bytes)
                    + ChunkTrailer::WIRE_SIZE as u64
                    + (u64::from(hdr.index_count) + 1) * NvmeSegEntry::WIRE_SIZE as u64
                    + NvmeSegFooter::WIRE_SIZE as u64;
                if hdr.index_count < NVME_SEG_MAX_ENTRIES
                    && (need <= u64::from(self.target_seg_bytes) || hdr.index_count == 0)
                {
                    loaded = Some((hdr, entries));
                } else {
                    seg_id = 0;
                }
            } else {
                self.drop_segment(seg_id);
                seg_id = 0;
            }
        }

        let (mut hdr, mut entries, mut file) = if let Some((h, e)) = loaded {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.seg_path(seg_id))?;
            (h, e, f)
        } else {
            seg_id = self.next_seg;
            self.next_seg = self.next_seg.wrapping_add(1).max(1);
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(self.seg_path(seg_id))?;
            let h = NvmeSegHeader {
                magic: NVME_SEG_MAGIC,
                version: NVME_SEG_VERSION,
                hdr_size: NvmeSegHeader::WIRE_SIZE as u16,
                seg_id,
                flags: 0,
                data_end: NvmeSegHeader::WIRE_SIZE as u64,
                index_off: NvmeSegHeader::WIRE_SIZE as u64,
                index_count: 0,
                index_crc32c: 0,
                created_ns: 0,
                total_payload_bytes: 0,
                pad: [0, 0],
                hdr_crc32c: 0,
            };
            (h, Vec::new(), f)
        };

        let rec_off = hdr.data_end as u32;
        entries.push(NvmeSegEntry {
            hash_hi: hi,
            hash_lo: lo,
            idx,
            off: rec_off,
            bytes,
            payload_crc32c: crc,
            pad: 0,
        });

        let (raw_entries, ftr) = hdr.finalize_segment(rec_off, bytes, &entries);

        file.seek(SeekFrom::Start(u64::from(rec_off)))?;
        file.write_all(payload)?;
        file.write_all(&trailer.encode())?;
        file.write_all(&raw_entries)?;
        file.write_all(&ftr.encode())?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&hdr.encode())?;
        file.sync_data()?;
        let file_bytes = file.metadata()?.len();

        let loc = NvmeChunkLoc {
            bytes,
            seg_id,
            seg_off: rec_off,
            payload_crc: crc,
        };
        let key = (hi, lo, idx);
        self.chunks.insert(key, loc);
        self.clock += 1;
        let meta = self.segments.entry(seg_id).or_insert_with(|| SegMeta {
            file_bytes: 0,
            last_used: self.clock,
            keys: Vec::new(),
        });
        meta.file_bytes = file_bytes;
        meta.last_used = self.clock;
        if !meta.keys.contains(&key) {
            meta.keys.push(key);
        }
        self.active_seg = seg_id;
        self.stats.stores += 1;
        self.recompute_resident();
        self.evict_for_budget(seg_id);
        Ok(loc)
    }

    /// Reads `[from .. from + len)` from a cached chunk, verifying its trailer
    /// magic and full payload CRC32C. Returns `Ok(None)` on cache miss or
    /// corrupted on-disk segment (evicting the corrupt chunk).
    pub fn read_chunk(
        &mut self,
        hi: u64,
        lo: u64,
        idx: u32,
        from: u32,
        len: u32,
    ) -> TierResult<Option<Vec<u8>>> {
        let key = (hi, lo, idx);
        let Some(&loc) = self.chunks.get(&key) else {
            self.stats.misses += 1;
            return Ok(None);
        };
        if u64::from(from) + u64::from(len) > u64::from(loc.bytes) {
            return Err(TierError::arg("read slice exceeds NVMe chunk length"));
        }
        let path = self.seg_path(loc.seg_id);
        let Ok(mut file) = File::open(&path) else {
            self.chunks.remove(&key);
            self.recompute_resident();
            self.stats.misses += 1;
            return Ok(None);
        };
        let mut full = vec![0u8; loc.bytes as usize];
        let mut tr_buf = [0u8; ChunkTrailer::WIRE_SIZE];
        let read_ok = file
            .seek(SeekFrom::Start(u64::from(loc.seg_off)))
            .and_then(|_| file.read_exact(&mut full))
            .and_then(|()| file.read_exact(&mut tr_buf))
            .is_ok();
        let valid = read_ok
            && ChunkTrailer::decode(&tr_buf).is_ok_and(|t| {
                t.magic == CHUNK_MAGIC
                    && t.crc32c == loc.payload_crc
                    && crc32c_extend(0, &full) == loc.payload_crc
            });
        if !valid {
            self.chunks.remove(&key);
            self.recompute_resident();
            self.stats.misses += 1;
            return Ok(None);
        }
        self.clock += 1;
        if let Some(meta) = self.segments.get_mut(&loc.seg_id) {
            meta.last_used = self.clock;
        }
        self.stats.hits += 1;
        let s = from as usize;
        let e = s + len as usize;
        Ok(Some(full[s..e].to_vec()))
    }

    /// Removes a chunk from the in-memory index (`forget`).
    pub fn remove_chunk(&mut self, hi: u64, lo: u64, idx: u32) -> bool {
        let removed = self.chunks.remove(&(hi, lo, idx)).is_some();
        if removed {
            self.recompute_resident();
        }
        removed
    }
}

/// Encodes `entries` into wire bytes and returns `(raw_bytes, crc32c)`.
pub fn encode_entries(entries: &[NvmeSegEntry]) -> (Vec<u8>, u32) {
    let mut raw = vec![0u8; entries.len() * NvmeSegEntry::WIRE_SIZE];
    for (i, e) in entries.iter().enumerate() {
        let off = i * NvmeSegEntry::WIRE_SIZE;
        e.encode(&mut raw[off..off + NvmeSegEntry::WIRE_SIZE]);
    }
    let crc = if raw.is_empty() {
        0
    } else {
        crc32c_extend(0, &raw)
    };
    (raw, crc)
}

/// Extracts the owning PID from a temporary file name containing `.tmp.<pid>`.
pub fn parse_tmp_pid(name: &str) -> Option<i64> {
    let at = name.find(".tmp.")?;
    let tail = &name[(at + 5)..];
    let digits_len = tail
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'-')
        .count();
    Some(tail[..digits_len].parse().unwrap_or(0))
}
