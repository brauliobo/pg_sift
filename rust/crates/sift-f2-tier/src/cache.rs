//! Bounded local sharded file cache (`FileCache`) with LRU eviction, atomic
//! temp-file rename, per-chunk CRC32C trailers (`SFCK`), verify-before-publish
//! staged reads (`ReadStage`), 1-chunk gap coalescing batch reads, and hit/miss
//! telemetry matching `src/col/f2/tier/{cache.c,cache_io.c}`.

use crate::crypto::fmix64;

/// Telemetry matching `SiftTierCacheStats`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub fetches: u64,
    pub fetched_bytes: u64,
    pub evictions: u64,
    pub resident_bytes: u64,
    pub resident_chunks: u64,
    pub coalesced_batches: u64,
}

/// One byte range request into a cached object (`SiftTierReadReq`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TierReadReq {
    pub off: u64,
    pub len: u64,
}

/// Computes the 32-bit chunk hash (`hash_of` in `src/col/f2/tier/cache.c`).
#[inline]
pub const fn chunk_hash(hi: u64, lo: u64, idx: u32) -> u32 {
    let mixed = hi
        .wrapping_mul(31)
        .wrapping_add(lo)
        .wrapping_add(idx as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (mixed >> 24) as u32
}

/// Computes the 8-bit directory shard (`sift_tier_cache_chunk_shard` in `cache.c`).
#[inline]
pub const fn chunk_shard(hi: u64, lo: u64, idx: u32) -> u8 {
    (chunk_hash(hi, lo, idx) >> 24) as u8
}

/// Formats `<dir>/<shard:02x>/<hi:016x><lo:016x>-<idx:08x>.chk` (`sift_tier_cache_chunk_path`).
pub fn format_chunk_path(dir: &str, hi: u64, lo: u64, idx: u32) -> String {
    format!(
        "{dir}/{:02x}/{hi:016x}{lo:016x}-{idx:08x}.chk",
        chunk_shard(hi, lo, idx)
    )
}

/// Returns the byte length of chunk `idx` within an object of `byte_len` bytes (`chunk_bytes_of`).
#[inline]
pub const fn chunk_bytes_of(chunk_bytes: u32, byte_len: u64, idx: u32) -> u32 {
    let off = (idx as u64).saturating_mul(chunk_bytes as u64);
    let rem = byte_len.saturating_sub(off);
    if rem < chunk_bytes as u64 {
        rem as u32
    } else {
        chunk_bytes
    }
}

/// Finds the smallest chunk index `>= at` overlapped by any non-empty request in `reqs`
/// (`next_chunk` in `cache_io.c`), or `u64::MAX` when none remains.
pub fn next_covered_chunk(reqs: &[TierReadReq], chunk_bytes: u32, at: u64) -> u64 {
    let cb = u64::from(chunk_bytes.max(1));
    let mut next = u64::MAX;
    for r in reqs {
        if r.len > 0 && (r.off + r.len - 1) / cb >= at {
            let start = r.off / cb;
            let cand = if start > at { start } else { at };
            if cand < next {
                next = cand;
            }
        }
    }
    next
}

/// Parses a two-character lowercase hex shard directory name (`00`..`ff`).
pub fn parse_hex_shard(name: &str) -> Option<u8> {
    if name.len() != 2
        || !name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    u8::from_str_radix(name, 16).ok()
}

/// Parses `<hi:16hex><lo:16hex>-<idx:8hex>.chk` into `(hi, lo, idx)` (`adopt_shard` in `cache.c`).
pub fn parse_chk_filename(name: &str) -> Option<(u64, u64, u32)> {
    let stem = name.strip_suffix(".chk")?;
    if stem.len() != 41 || stem.as_bytes()[32] != b'-' {
        return None;
    }
    let hi = u64::from_str_radix(&stem[0..16], 16).ok()?;
    let lo = u64::from_str_radix(&stem[16..32], 16).ok()?;
    let idx = u32::from_str_radix(&stem[33..41], 16).ok()?;
    Some((hi, lo, idx))
}

/// Computes local eviction cap given shared quota `total`, local `resident_bytes`, `budget`,
/// and incoming `extra_bytes` (`sift_tier_cache_evict_for_quota` in `cache.c`).
#[inline]
pub const fn quota_evict_local_cap(
    total: u64,
    resident_bytes: u64,
    budget: u64,
    extra_bytes: u64,
) -> Option<u64> {
    if total.saturating_add(extra_bytes) <= budget {
        return None;
    }
    let peer = total.saturating_sub(resident_bytes);
    Some(budget.saturating_sub(peer.saturating_add(extra_bytes)))
}

/// Computes the 64-bit shared-memory FileCache key hash (`fc_key_hash` in `filecache.c`).
#[inline]
pub const fn fc_key_hash(dir_hash: u64, hi: u64, lo: u64, idx: u32) -> u64 {
    fmix64(dir_hash ^ hi ^ fmix64(lo.wrapping_add(idx as u64)))
}

/// Computes `(shard, home_slot)` for a 32-shard, 256-slot/shard SHM FileCache.
#[inline]
pub const fn fc_shard_and_home(h: u64) -> (u32, u32) {
    (((h >> 32) & 31) as u32, (h & 255) as u32)
}
