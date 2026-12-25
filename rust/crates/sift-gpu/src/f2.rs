//! Format 2.0–2.5 GPU bridge: chunk cache keys (`SiftVkKey`), part/granule
//! snapshot eligibility, 8192-row dead-row bitmaps, zstd-to-raw host unwrapper,
//! and VRAM-bounded LRU chunk cache (`src/col/f2/gpu/{chunk,dead,plan,unwrap}.*`).

use sift_abi::bytes::u32_at;
use std::collections::HashMap;
use std::sync::Arc;

use sift_f2_wire::page::crc32c;
use sift_granule::{
    CENC_ALL_NULL, CENC_ALP, CENC_ALP_RD, CENC_BOOL_BITS, CENC_DICT_CODE, CENC_FLOAT_RAW,
    CENC_INT_CONST, CENC_INT_DELTA, CENC_INT_FOR, CENC_NUM64, CENC_RLE, ColHint, ColKind,
};
use sift_host::{Host, SiftError};

use crate::vk_types::{
    SIFT_VK_ENC_ALL_NULL, SIFT_VK_ENC_ALP, SIFT_VK_ENC_ALP_RD, SIFT_VK_ENC_BOOL_BITS,
    SIFT_VK_ENC_DICT_CODE, SIFT_VK_ENC_FLOAT_RAW, SIFT_VK_ENC_INT_CONST, SIFT_VK_ENC_INT_DELTA,
    SIFT_VK_ENC_INT_FOR, SIFT_VK_ENC_NUM64, SIFT_VK_ENC_RLE, SIFT_VK_GRANULE_ROWS,
    SIFT_VK_RETRY_WORDS, SiftVkKey, SiftVkTabKey,
};

/// Chunk wrapper magic tag matching `sift-codec` zstd/lz4 stream headers.
pub const GPU_WRAP_NONE: u8 = 0;
pub const GPU_WRAP_LZ4: u8 = 1;
pub const GPU_WRAP_ZSTD: u8 = 2;

/// Constructs an immutable [`SiftVkKey`] (`sift_gpu_chunk_key`).
///
/// A part is immutable, a rewrite bumps `part_gen`, and TRUNCATE allocates a new
/// `rel` filenode — so a cached chunk keyed by `SiftVkKey` is never stale.
#[inline]
pub const fn sift_gpu_chunk_key(
    spc: u32,
    db: u32,
    rel: u64,
    part_id: u32,
    part_gen: u64,
    phys_col: u32,
    granule_id: u32,
) -> SiftVkKey {
    SiftVkKey {
        spc,
        db,
        rel,
        part_id,
        col_id: phys_col,
        part_gen,
        granule_id,
        flags: 0,
    }
}

/// Returns `true` if `(kind, hint)` is decodable on the GPU (`sift_gpu_leaf_ok`).
#[inline]
pub const fn sift_gpu_leaf_ok(kind: ColKind, hint: ColHint) -> bool {
    match kind {
        ColKind::Int => matches!(
            hint,
            ColHint::Auto
                | ColHint::Num64
                | ColHint::Bool
                | ColHint::KeyPresent
                | ColHint::DocPresent
        ),
        ColKind::F8 => matches!(hint, ColHint::Auto | ColHint::F4),
        ColKind::Str => matches!(hint, ColHint::Auto | ColHint::View),
    }
}

/// Computes a deterministic CRC32C signature for a granule/column list (`SiftVkTabKey.granules`).
pub fn tab_granules_sig(keys: &[SiftVkKey]) -> u64 {
    let mut buf = Vec::with_capacity(keys.len() * 16);
    for k in keys {
        buf.extend_from_slice(&k.part_gen.to_le_bytes());
        buf.extend_from_slice(&k.col_id.to_le_bytes());
        buf.extend_from_slice(&k.granule_id.to_le_bytes());
    }
    let lo = u64::from(crc32c(&buf));
    buf.reverse();
    let hi = u64::from(crc32c(&buf));
    (hi << 32) | lo
}

/// Maps a `sift-granule` chunk encoding tag to a GPU decoder tag (`SIFT_VK_ENC_*`).
#[inline]
pub const fn gpu_enc_from_granule(cenc: u16) -> Option<u32> {
    match cenc {
        CENC_INT_FOR => Some(SIFT_VK_ENC_INT_FOR),
        CENC_INT_DELTA => Some(SIFT_VK_ENC_INT_DELTA),
        CENC_INT_CONST => Some(SIFT_VK_ENC_INT_CONST),
        CENC_DICT_CODE => Some(SIFT_VK_ENC_DICT_CODE),
        CENC_FLOAT_RAW => Some(SIFT_VK_ENC_FLOAT_RAW),
        CENC_ALL_NULL => Some(SIFT_VK_ENC_ALL_NULL),
        CENC_BOOL_BITS => Some(SIFT_VK_ENC_BOOL_BITS),
        CENC_NUM64 => Some(SIFT_VK_ENC_NUM64),
        CENC_RLE => Some(SIFT_VK_ENC_RLE),
        CENC_ALP => Some(SIFT_VK_ENC_ALP),
        CENC_ALP_RD => Some(SIFT_VK_ENC_ALP_RD),
        _ => None,
    }
}

/// Snapshot visibility classification for Format 2 GPU part/granule eligibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum GpuVisClass {
    AllVisible,
    PerRow,
    Invisible,
}

/// Checks whether an immutable Format 2 part is eligible for GPU scan under `snap_xmin`
/// (`sift_gpu_part_eligible`). Level-0 parts are rejected.
pub fn sift_gpu_part_eligible(
    level: u8,
    min_xid: u64,
    max_xid: u64,
    snap_xmin: u64,
) -> Result<GpuVisClass, &'static str> {
    if level == 0 {
        return Err("level-0 part is not eligible for GPU scan");
    }
    if max_xid != 0 && max_xid < snap_xmin {
        Ok(GpuVisClass::AllVisible)
    } else if min_xid >= snap_xmin && min_xid != 0 {
        Ok(GpuVisClass::Invisible)
    } else {
        Ok(GpuVisClass::PerRow)
    }
}

/// Checks whether an individual granule in a `PerRow` part has settled inserters for `snap_xmin`
/// (`sift_gpu_granule_eligible`).
#[inline]
pub const fn sift_gpu_granule_eligible(
    granule_all_frozen: bool,
    granule_max_xid: u64,
    snap_xmin: u64,
) -> bool {
    granule_all_frozen || (granule_max_xid != 0 && granule_max_xid < snap_xmin)
}

/// 1024-byte (`128 * u64`) dead-row bitmap for one 8192-row Format 2 granule
/// combining deletion vectors and pending deletes (`col/f2/gpu/dead.{h,c}`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeadRowMask {
    pub words: [u64; SIFT_VK_RETRY_WORDS],
}

impl Default for DeadRowMask {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl DeadRowMask {
    pub const EMPTY: Self = Self {
        words: [0u64; SIFT_VK_RETRY_WORDS],
    };

    #[inline]
    pub fn set_dead(&mut self, row: usize) {
        if row < SIFT_VK_GRANULE_ROWS {
            self.words[row >> 6] |= 1u64 << (row & 63);
        }
    }

    #[inline]
    pub const fn is_dead(&self, row: usize) -> bool {
        if row >= SIFT_VK_GRANULE_ROWS {
            return false;
        }
        ((self.words[row >> 6] >> (row & 63)) & 1) != 0
    }

    /// Merges a deletion-vector bitmap into this dead-row mask.
    pub fn merge_dv_words(&mut self, dv_words: &[u64]) {
        for (dst, &src) in self.words.iter_mut().zip(dv_words.iter()) {
            *dst |= src;
        }
    }

    /// Sets bits for every row whose TID appears in the sorted `pending_dead_tids` slice
    /// (`sift_gpu_dead_add_tids`), returning the total number of dead bits set.
    pub fn add_pending_tids(&mut self, granule_tids: &[u64], pending_dead_tids: &[u64]) -> u32 {
        if !pending_dead_tids.is_empty() {
            let lim = granule_tids.len().min(SIFT_VK_GRANULE_ROWS);
            for (r, &tid) in granule_tids.iter().enumerate().take(lim) {
                if pending_dead_tids.binary_search(&tid).is_ok() {
                    self.set_dead(r);
                }
            }
        }
        self.count_dead()
    }

    /// Returns total dead rows set (`sift_gpu_dead_count`).
    pub fn count_dead(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }
}

/// Unwraps a Format 2 chunk payload for GPU consumption (`sift_gpu_blob_unwrap`).
///
/// Format of `wrapped`: `[alg: u8, raw_len: u32 LE, payload...]`.
/// - `GPU_WRAP_NONE` / `GPU_WRAP_LZ4`: returned as-is (device handles raw and LZ4 directly).
/// - `GPU_WRAP_ZSTD`: decompressed on host via `host.zstd_decompress` and returned as
///   `GPU_WRAP_NONE` + raw payload.
pub fn unwrap_gpu_chunk_blob<H: Host>(host: &H, wrapped: &[u8]) -> Result<Vec<u8>, SiftError> {
    unwrap_gpu_chunk_blob_with(wrapped, |src, dst| host.zstd_decompress(src, dst))
}

/// Unwraps a Format 2 chunk payload for GPU consumption using a caller-supplied
/// ZSTD decompressor closure (`sift_gpu_blob_unwrap`).
pub fn unwrap_gpu_chunk_blob_with<F>(
    wrapped: &[u8],
    zstd_decompress: F,
) -> Result<Vec<u8>, SiftError>
where
    F: FnOnce(&[u8], &mut [u8]) -> Result<(), SiftError>,
{
    if wrapped.len() < 5 {
        return Err(SiftError::CorruptData {
            msg: "GPU chunk wrapper shorter than 5 bytes".to_owned(),
            detail: String::new(),
        });
    }
    let alg = wrapped[0];
    let raw_len = u32_at(wrapped, 1) as usize;
    let payload = &wrapped[5..];
    match alg {
        GPU_WRAP_NONE | GPU_WRAP_LZ4 => Ok(wrapped.to_vec()),
        GPU_WRAP_ZSTD => {
            let mut out = vec![0u8; 5 + raw_len];
            out[0] = GPU_WRAP_NONE;
            out[1..5].copy_from_slice(&(raw_len as u32).to_le_bytes());
            zstd_decompress(payload, &mut out[5..])?;
            Ok(out)
        }
        other => Err(SiftError::unsupported(
            format!("unsupported GPU chunk compression algorithm {other}"),
            "GPU chunks support raw, LZ4, or host-unwrapped ZSTD.",
        )),
    }
}

#[derive(Clone, Debug)]
struct CachedChunkEntry {
    bytes: Arc<[u8]>,
    size_bytes: u64,
    last_touch: u64,
}

/// Byte-budgeted LRU chunk cache keyed by [`SiftVkKey`] + descriptor table cache
/// keyed by [`SiftVkTabKey`] (`agg/vk/cache.c`, `agg/vk/tab.c`).
#[derive(Clone, Debug)]
pub struct GpuChunkCache {
    cap_bytes: u64,
    used_bytes: u64,
    clock: u64,
    chunks: HashMap<SiftVkKey, CachedChunkEntry>,
    tabs: HashMap<SiftVkTabKey, u64>,
}

impl GpuChunkCache {
    pub fn new(cap_bytes: u64) -> Self {
        Self {
            cap_bytes,
            used_bytes: 0,
            clock: 0,
            chunks: HashMap::new(),
            tabs: HashMap::new(),
        }
    }

    #[inline]
    pub const fn cap_bytes(&self) -> u64 {
        self.cap_bytes
    }

    #[inline]
    pub const fn used_bytes(&self) -> u64 {
        self.used_bytes
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Resizes cache ceiling, evicting LRU entries if needed (`sift_vk_fit_cache`).
    pub fn resize_cap(&mut self, new_cap: u64) {
        self.cap_bytes = new_cap;
        self.evict_to_fit(0);
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.tabs.clear();
        self.used_bytes = 0;
    }

    pub fn contains(&self, key: &SiftVkKey) -> bool {
        self.chunks.contains_key(key)
    }

    pub fn get(&mut self, key: &SiftVkKey) -> Option<Arc<[u8]>> {
        self.clock = self.clock.wrapping_add(1);
        let entry = self.chunks.get_mut(key)?;
        entry.last_touch = self.clock;
        Some(Arc::clone(&entry.bytes))
    }

    /// Inserts a chunk if its size fits within `cap_bytes`, evicting oldest entries first.
    pub fn insert(&mut self, key: SiftVkKey, bytes: Arc<[u8]>) -> bool {
        let sz = bytes.len() as u64;
        if sz > self.cap_bytes {
            return false;
        }
        if let Some(old) = self.chunks.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.size_bytes);
        }
        self.evict_to_fit(sz);
        self.clock = self.clock.wrapping_add(1);
        self.chunks.insert(
            key,
            CachedChunkEntry {
                bytes,
                size_bytes: sz,
                last_touch: self.clock,
            },
        );
        self.used_bytes = self.used_bytes.saturating_add(sz);
        true
    }

    /// Reports residency for a batch of chunk keys (`sift_vk_resident_batch`), returning count resident.
    pub fn resident_batch(&self, keys: &[SiftVkKey], out: &mut [bool]) -> u32 {
        let mut hits = 0u32;
        for (k, slot) in keys.iter().zip(out.iter_mut()) {
            let hit = self.chunks.contains_key(k);
            *slot = hit;
            if hit {
                hits += 1;
            }
        }
        hits
    }

    /// Fraction of `keys` currently resident in the cache (`sift_vk_resident_share`).
    pub fn resident_share(&self, keys: &[SiftVkKey]) -> f64 {
        if keys.is_empty() {
            return 0.0;
        }
        let hits = keys.iter().filter(|k| self.chunks.contains_key(k)).count();
        hits as f64 / keys.len() as f64
    }

    /// Checks or registers a descriptor table key (`SiftVkTabKey`).
    pub fn touch_tab(&mut self, tab: SiftVkTabKey) -> bool {
        if tab.rel == 0 {
            return false;
        }
        self.clock = self.clock.wrapping_add(1);
        let existed = self.tabs.contains_key(&tab);
        self.tabs.insert(tab, self.clock);
        existed
    }

    fn evict_to_fit(&mut self, incoming: u64) {
        while self.used_bytes.saturating_add(incoming) > self.cap_bytes {
            let oldest = self
                .chunks
                .iter()
                .min_by_key(|(_, v)| v.last_touch)
                .map(|(k, _)| *k);
            let Some(k) = oldest else {
                break;
            };
            if let Some(removed) = self.chunks.remove(&k) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.size_bytes);
            }
            // Descriptor tables may reference evicted chunks; invalidate them cleanly.
            self.tabs.clear();
        }
    }
}
