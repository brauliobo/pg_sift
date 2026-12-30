//! Format 2.5 persistent O(delta) journal (`SEC_SCOPE_DELTA_JOURNAL`, `0x0426`,
//! `SDJ1` v1) and Format 2.4 settled delete / column-delta absorption
//! (`SEC_SCOPE_ABSORBED`, `0x0423`, `SABS` + `SABD` trailer) matching
//! `src/col/f2/scope/{delta_journal.c,delta.c,absorb.c,absorb_delta.c}` and
//! `src/col/f2/cube/absorbed.h`.

use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;

pub const SIFT_SCOPE_DELTA_MAGIC: u32 = 0x5344_4A31; // "SDJ1"
pub const SIFT_SCOPE_DELTA_VER: u16 = 1;
pub const SIFT_SCOPE_DJ_LZ4: u16 = 1u16 << 0;
pub const SIFT_SCOPE_DJ_ZSTD: u16 = 1u16 << 1;
/// Out-of-line multi-page delta journal and/or 64-bit `base_nbytes` in `reserved[0]`.
pub const SIFT_SCOPE_DJ_OUT_OF_LINE: u16 = 1u16 << 2;
pub const SIFT_SCOPE_DJ_KNOWN_FLAGS: u16 =
    SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD | SIFT_SCOPE_DJ_OUT_OF_LINE;

/// Maximum inline section size for a single-page delta journal part (`delta_journal.c`).
pub const SIFT_SCOPE_DJ_INLINE_CAP: usize = SIFT_PAGE_PAYLOAD - 104 - 24 - 64;

/// Maximum out-of-line multi-page delta journal section size (64 MiB).
pub const SIFT_SCOPE_DJ_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Maximum uncompressed raw delta journal payload size (256 MiB, well below PG's 1 GiB `MaxAllocSize`).
pub const SIFT_SCOPE_DJ_MAX_RAW_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum inline buffer limit for a `SiftScopePoolC` (`PG_MAX_ALLOC_SIZE / 2 - 1`),
/// keeping `StringInfoDataC` growth below PostgreSQL's 1 GiB `MaxAllocSize`.
pub const SIFT_SCOPE_POOL_MAX_INLINE: u64 = (sift_abi::pg::PG_MAX_ALLOC_SIZE as u64 / 2) - 1;

/// Wire size of `ScopeDeltaJournalHdr` in bytes.
pub const SIFT_SCOPE_DJ_HDR_LEN: usize = 64;

/// Clamps a scope pool inline byte limit to `SIFT_SCOPE_POOL_MAX_INLINE`.
#[inline]
pub const fn scpool_clamp_inline_limit(limit: u64) -> u64 {
    if limit > SIFT_SCOPE_POOL_MAX_INLINE {
        SIFT_SCOPE_POOL_MAX_INLINE
    } else {
        limit
    }
}

/// Maximum journal section size permitted for a base scope of `base_nbytes`:
/// `15%` of `base_nbytes`, capped at `SIFT_SCOPE_DJ_MAX_BYTES` (64 MiB) and
/// floored at `SIFT_SCOPE_DJ_INLINE_CAP`.
#[inline]
pub const fn dj_max_journal_bytes(base_nbytes: u64) -> usize {
    let pct15 = base_nbytes.saturating_mul(15) / 100;
    let max_b = SIFT_SCOPE_DJ_MAX_BYTES as u64;
    let inline_cap = SIFT_SCOPE_DJ_INLINE_CAP as u64;
    let capped = if pct15 > max_b { max_b } else { pct15 };
    if capped < inline_cap {
        inline_cap as usize
    } else {
        capped as usize
    }
}

/// Maximum uncompressed raw delta journal byte budget for a base scope of `base_nbytes`:
/// `8x` the compressed journal budget, capped at `SIFT_SCOPE_DJ_MAX_RAW_BYTES` (256 MiB)
/// and floored at `SIFT_SCOPE_DJ_INLINE_CAP * 8`.
#[inline]
pub const fn dj_max_raw_bytes(base_nbytes: u64) -> u64 {
    let scaled = (dj_max_journal_bytes(base_nbytes) as u64).saturating_mul(8);
    let floor = (SIFT_SCOPE_DJ_INLINE_CAP as u64) * 8;
    let capped = if scaled > SIFT_SCOPE_DJ_MAX_RAW_BYTES {
        SIFT_SCOPE_DJ_MAX_RAW_BYTES
    } else {
        scaled
    };
    if capped < floor { floor } else { capped }
}

/// Bounded in-memory accumulator for uncompressed delta journal output.
/// Once a write would exceed `cap`, marks `exceeded` and rejects further writes
/// without allocating past `cap`.
#[derive(Debug, Default)]
pub struct BoundedDeltaBuf {
    buf: Vec<u8>,
    cap: u64,
    exceeded: bool,
}

impl BoundedDeltaBuf {
    #[inline]
    pub fn new(cap: u64) -> Self {
        Self {
            buf: Vec::new(),
            cap,
            exceeded: false,
        }
    }

    #[inline]
    pub fn append(&mut self, bytes: &[u8]) -> bool {
        if self.exceeded {
            return false;
        }
        if bytes.is_empty() {
            return true;
        }
        if (self.buf.len() as u64).saturating_add(bytes.len() as u64) > self.cap {
            self.exceeded = true;
            return false;
        }
        self.buf.extend_from_slice(bytes);
        true
    }

    #[inline]
    pub const fn exceeded(&self) -> bool {
        self.exceeded
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }
}

/// Resolves the effective 64-bit base scope byte size from a `ScopeDeltaJournalHdr`.
/// Legacy v1 headers (`SIFT_SCOPE_DJ_OUT_OF_LINE == 0`) use `base_nbytes32`;
/// out-of-line headers carry the full 64-bit size in `reserved[0]`.
#[inline]
pub const fn dj_effective_base_nbytes(base_nbytes32: u32, reserved0: u64, flags: u16) -> u64 {
    if (flags & SIFT_SCOPE_DJ_OUT_OF_LINE) != 0 && reserved0 != 0 {
        reserved0
    } else {
        base_nbytes32 as u64
    }
}

/// Returns whether a delta journal requires `SIFT_SCOPE_DJ_OUT_OF_LINE`
/// (either multi-page section length or 64-bit `base_nbytes64`).
#[inline]
pub const fn dj_needs_out_of_line(sec_len: u64, base_nbytes64: u64) -> bool {
    sec_len > SIFT_SCOPE_DJ_INLINE_CAP as u64 || base_nbytes64 > u32::MAX as u64
}

/// Returns whether writing a delta journal of `sec_len` bytes exceeds the
/// budget for `base_nbytes64` and should fall back to full compaction.
#[inline]
pub const fn dj_write_exceeds_budget(sec_len: u64, base_nbytes64: u64) -> bool {
    sec_len > dj_max_journal_bytes(base_nbytes64) as u64
        || (base_nbytes64 > 0
            && sec_len > 2048
            && sec_len.saturating_mul(100) > base_nbytes64.saturating_mul(15))
}

/// Returns whether an existing delta journal has reached the auto-compaction
/// threshold (`>= 15%` of `base_nbytes64` or `>= SIFT_SCOPE_DJ_MAX_BYTES`).
#[inline]
pub const fn dj_should_compact(journal_bytes: u64, base_nbytes64: u64) -> bool {
    journal_bytes >= SIFT_SCOPE_DJ_MAX_BYTES as u64
        || (base_nbytes64 > 0
            && journal_bytes.saturating_mul(100) >= base_nbytes64.saturating_mul(15))
}

// ---------------------------------------------------------------------------
// SEC_SCOPE_DELTA_JOURNAL (`SDJ1` v1 / out-of-line, 64-byte header)
// ---------------------------------------------------------------------------

/// Pure-Rust wire representation of the 64-byte `ScopeDeltaJournalHdr`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeDeltaJournalHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub base_part_gen: u64,
    pub base_header_blk: u32,
    pub base_nbytes: u32,
    pub nkeys: u32,
    pub raw_len: u32,
    pub comp_len: u32,
    pub crc32c: u32,
    pub total_delta_bytes: u64,
    pub reserved: [u64; 2],
}

impl ScopeDeltaJournalHeader {
    /// Builds a validated `SDJ1` header, returning `None` if `sec_len` exceeds
    /// the write budget for `base_nbytes64` or inputs are invalid.
    #[allow(clippy::too_many_arguments)]
    pub const fn build(
        base_part_gen: u64,
        base_header_blk: u32,
        base_nbytes64: u64,
        nkeys: u32,
        raw_len: u32,
        comp_len: u32,
        comp_flag: u16,
        crc32c: u32,
    ) -> Option<Self> {
        if base_part_gen == 0
            || raw_len == 0
            || (comp_flag & !(SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD)) != 0
        {
            return None;
        }
        let sec_len = (SIFT_SCOPE_DJ_HDR_LEN as u64) + (comp_len as u64);
        if dj_write_exceeds_budget(sec_len, base_nbytes64) {
            return None;
        }
        let out_of_line = dj_needs_out_of_line(sec_len, base_nbytes64);
        let flags = if out_of_line {
            comp_flag | SIFT_SCOPE_DJ_OUT_OF_LINE
        } else {
            comp_flag
        };
        let base_nbytes32 = if base_nbytes64 > u32::MAX as u64 {
            u32::MAX
        } else {
            base_nbytes64 as u32
        };
        let reserved0 = if out_of_line { base_nbytes64 } else { 0 };
        Some(Self {
            magic: SIFT_SCOPE_DELTA_MAGIC,
            version: SIFT_SCOPE_DELTA_VER,
            flags,
            base_part_gen,
            base_header_blk,
            base_nbytes: base_nbytes32,
            nkeys,
            raw_len,
            comp_len,
            crc32c,
            total_delta_bytes: sec_len,
            reserved: [reserved0, 0],
        })
    }

    #[inline]
    pub const fn effective_base_nbytes(&self) -> u64 {
        dj_effective_base_nbytes(self.base_nbytes, self.reserved[0], self.flags)
    }

    pub fn encode(&self) -> [u8; SIFT_SCOPE_DJ_HDR_LEN] {
        let mut out = [0u8; SIFT_SCOPE_DJ_HDR_LEN];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..6].copy_from_slice(&self.version.to_le_bytes());
        out[6..8].copy_from_slice(&self.flags.to_le_bytes());
        out[8..16].copy_from_slice(&self.base_part_gen.to_le_bytes());
        out[16..20].copy_from_slice(&self.base_header_blk.to_le_bytes());
        out[20..24].copy_from_slice(&self.base_nbytes.to_le_bytes());
        out[24..28].copy_from_slice(&self.nkeys.to_le_bytes());
        out[28..32].copy_from_slice(&self.raw_len.to_le_bytes());
        out[32..36].copy_from_slice(&self.comp_len.to_le_bytes());
        out[36..40].copy_from_slice(&self.crc32c.to_le_bytes());
        out[40..48].copy_from_slice(&self.total_delta_bytes.to_le_bytes());
        out[48..56].copy_from_slice(&self.reserved[0].to_le_bytes());
        out[56..64].copy_from_slice(&self.reserved[1].to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8], sec_len: u64) -> Option<Self> {
        if bytes.len() < SIFT_SCOPE_DJ_HDR_LEN || sec_len < SIFT_SCOPE_DJ_HDR_LEN as u64 {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
        let u32_at =
            |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
        let u64_at = |o: usize| {
            u64::from_le_bytes([
                bytes[o],
                bytes[o + 1],
                bytes[o + 2],
                bytes[o + 3],
                bytes[o + 4],
                bytes[o + 5],
                bytes[o + 6],
                bytes[o + 7],
            ])
        };
        let hdr = Self {
            magic: u32_at(0),
            version: u16_at(4),
            flags: u16_at(6),
            base_part_gen: u64_at(8),
            base_header_blk: u32_at(16),
            base_nbytes: u32_at(20),
            nkeys: u32_at(24),
            raw_len: u32_at(28),
            comp_len: u32_at(32),
            crc32c: u32_at(36),
            total_delta_bytes: u64_at(40),
            reserved: [u64_at(48), u64_at(56)],
        };
        if hdr.magic != SIFT_SCOPE_DELTA_MAGIC
            || hdr.version != SIFT_SCOPE_DELTA_VER
            || (hdr.flags & !SIFT_SCOPE_DJ_KNOWN_FLAGS) != 0
            || hdr.base_header_blk == u32::MAX
            || hdr.base_part_gen == 0
            || hdr.raw_len == 0
            || (SIFT_SCOPE_DJ_HDR_LEN as u64) + u64::from(hdr.comp_len) != sec_len
        {
            return None;
        }
        Some(hdr)
    }
}

// ---------------------------------------------------------------------------
// SEC_SCOPE_ABSORBED (`0x0423`, `SABS` + `SABD` trailer)
// ---------------------------------------------------------------------------
