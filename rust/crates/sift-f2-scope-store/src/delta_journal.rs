//! Format 2.5 persistent O(delta) journal (`SEC_SCOPE_DELTA_JOURNAL`, `0x0426`,
//! `SDJ1` v1) and Format 2.4 settled delete / column-delta absorption
//! (`SEC_SCOPE_ABSORBED`, `0x0423`, `SABS` + `SABD` trailer) matching
//! `src/col/f2/scope/{delta_journal.c,delta.c,absorb.c,absorb_delta.c}` and
//! `src/col/f2/cube/absorbed.h`.

use std::collections::BTreeMap;

use sift_f2_cube::assemble::ScopeObject;
use sift_f2_cube::shape::SiftScopeCubeAcc;
use sift_f2_cube::wire::{decode_cube, encode_cube};
use sift_f2_wire::page::{SIFT_PAGE_PAYLOAD, crc32c};
use sift_f2_wire::synopses::SiftScopeStampImage;
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::lineage::PartMapEntry;
use crate::{compress, corrupt, le, range_within};

pub const SIFT_SCOPE_DELTA_MAGIC: u32 = 0x5344_4A31; // "SDJ1"
pub const SIFT_SCOPE_DELTA_VER: u16 = 1;
pub const SIFT_SCOPE_DJ_LZ4: u16 = 1u16 << 0;
pub const SIFT_SCOPE_DJ_ZSTD: u16 = 1u16 << 1;

/// Maximum inline section size for a single-page delta journal part (`delta_journal.c`).
pub const SIFT_SCOPE_DJ_INLINE_CAP: usize = SIFT_PAGE_PAYLOAD - 104 - 24 - 64;

pub const SIFT_SCOPE_ABSORBED_MAGIC: u32 = 0x5341_4253; // "SABS"
pub const SIFT_SCOPE_ABSORBED_DELTAS_MAGIC: u32 = 0x5341_4244; // "SABD"

// ---------------------------------------------------------------------------
// SEC_SCOPE_DELTA_JOURNAL (`SDJ1` v1, 64-byte header)
// ---------------------------------------------------------------------------

/// 64-byte wire header matching `ScopeDeltaJournalHdr` (`src/col/f2/cube/record.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeDeltaJournalHdr {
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

impl ScopeDeltaJournalHdr {
    pub const WIRE_SIZE: usize = 64;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.base_part_gen.to_le_bytes());
        out.extend_from_slice(&self.base_header_blk.to_le_bytes());
        out.extend_from_slice(&self.base_nbytes.to_le_bytes());
        out.extend_from_slice(&self.nkeys.to_le_bytes());
        out.extend_from_slice(&self.raw_len.to_le_bytes());
        out.extend_from_slice(&self.comp_len.to_le_bytes());
        out.extend_from_slice(&self.crc32c.to_le_bytes());
        out.extend_from_slice(&self.total_delta_bytes.to_le_bytes());
        out.extend_from_slice(&self.reserved[0].to_le_bytes());
        out.extend_from_slice(&self.reserved[1].to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeDeltaJournalHdr"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            version: le::u16_at(bytes, 4),
            flags: le::u16_at(bytes, 6),
            base_part_gen: le::u64_at(bytes, 8),
            base_header_blk: le::u32_at(bytes, 16),
            base_nbytes: le::u32_at(bytes, 20),
            nkeys: le::u32_at(bytes, 24),
            raw_len: le::u32_at(bytes, 28),
            comp_len: le::u32_at(bytes, 32),
            crc32c: le::u32_at(bytes, 36),
            total_delta_bytes: le::u64_at(bytes, 40),
            reserved: [le::u64_at(bytes, 48), le::u64_at(bytes, 56)],
        })
    }

    pub fn validate(&self, total_section_len: usize) -> Result<(), SiftError> {
        if self.magic != SIFT_SCOPE_DELTA_MAGIC
            || self.version != SIFT_SCOPE_DELTA_VER
            || (self.flags & !(SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD)) != 0
            || self.base_header_blk == u32::MAX
            || self.base_part_gen == 0
            || self.raw_len == 0
            || Self::WIRE_SIZE + (self.comp_len as usize) != total_section_len
        {
            return Err(corrupt("invalid ScopeDeltaJournalHdr"));
        }
        Ok(())
    }
}

/// Decoded delta overlay payload carried inside an `SDJ1` section:
/// updated scope keys (`scope_key -> SiftScopeCubeAcc`, `None` = key deleted),
/// current part map, absorbed tombstones/deltas, metadata counters, and stamps.
#[derive(Clone, Debug, Default)]
pub struct DeltaJournalPayload {
    pub meta_epoch: u64,
    pub max_part_gen: u64,
    pub total_granules: u64,
    pub stamps: [SiftScopeStampImage; 3],
    pub parts: Vec<PartMapEntry>,
    pub absorbed: ScopeAbsorbed,
    /// `Some(cube)` replaces/inserts the key's full cube; `None` removes the key.
    pub updated_keys: BTreeMap<i64, Option<SiftScopeCubeAcc>>,
}

const DJ_PAYLOAD_MAGIC: u32 = 0x5344_5031; // "SDP1"

impl DeltaJournalPayload {
    /// Appends or overwrites a key delta (latest wins for O(delta) chaining).
    pub fn upsert_key(&mut self, scope_key: i64, cube: Option<SiftScopeCubeAcc>) {
        self.updated_keys.insert(scope_key, cube);
    }

    /// Merges a newer delta payload onto `self` (last-writer-wins per key + latest metadata).
    pub fn merge_newer(&mut self, newer: Self) {
        self.meta_epoch = newer.meta_epoch.max(self.meta_epoch);
        self.max_part_gen = newer.max_part_gen.max(self.max_part_gen);
        self.total_granules = newer.total_granules;
        self.stamps = newer.stamps;
        if !newer.parts.is_empty() {
            self.parts = newer.parts;
        }
        self.absorbed = newer.absorbed;
        for (k, v) in newer.updated_keys {
            self.updated_keys.insert(k, v);
        }
    }

    /// Serializes the structured delta payload into raw bytes for `SDJ1` framing.
    pub fn encode_raw(&self, host: Option<&dyn ScopeCodec>) -> Result<Vec<u8>, SiftError> {
        let mut out = Vec::new();
        out.extend_from_slice(&DJ_PAYLOAD_MAGIC.to_le_bytes());
        out.extend_from_slice(&(self.parts.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.meta_epoch.to_le_bytes());
        out.extend_from_slice(&self.max_part_gen.to_le_bytes());
        out.extend_from_slice(&self.total_granules.to_le_bytes());
        for st in &self.stamps {
            out.extend_from_slice(&st.raw);
        }
        for p in &self.parts {
            p.encode(&mut out);
        }
        let abs_bytes = self.absorbed.encode();
        out.extend_from_slice(&(abs_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&abs_bytes);

        out.extend_from_slice(&(self.updated_keys.len() as u32).to_le_bytes());
        for (&key, cube_opt) in &self.updated_keys {
            out.extend_from_slice(&key.to_le_bytes());
            match cube_opt {
                None => {
                    out.push(0);
                    out.extend_from_slice(&0u32.to_le_bytes());
                }
                Some(cube) => {
                    let mut cb = Vec::new();
                    encode_cube(cube, host.and_then(ScopeCodec::as_host), &mut cb)?;
                    out.push(1);
                    out.extend_from_slice(&(cb.len() as u32).to_le_bytes());
                    out.extend_from_slice(&cb);
                }
            }
        }
        Ok(out)
    }

    /// Decodes a structured delta payload produced by [`Self::encode_raw`].
    pub fn decode_raw(raw: &[u8], host: Option<&dyn ScopeCodec>) -> Result<Self, SiftError> {
        if raw.len() < 32 + 72 + 8 {
            return Err(corrupt("truncated DeltaJournalPayload"));
        }
        if le::u32_at(raw, 0) != DJ_PAYLOAD_MAGIC {
            return Err(corrupt("invalid DeltaJournalPayload magic"));
        }
        let nparts = le::u32_at(raw, 4) as usize;
        let meta_epoch = le::u64_at(raw, 8);
        let max_part_gen = le::u64_at(raw, 16);
        let total_granules = le::u64_at(raw, 24);
        let mut at = 32usize;
        let mut stamps = [SiftScopeStampImage::default(); 3];
        for st in &mut stamps {
            st.raw.copy_from_slice(&raw[at..at + 24]);
            at += 24;
        }
        let parts_bytes = nparts
            .checked_mul(PartMapEntry::WIRE_SIZE)
            .ok_or_else(|| corrupt("delta journal partmap overflow"))?;
        if at + parts_bytes + 4 > raw.len() {
            return Err(corrupt("truncated delta journal partmap"));
        }
        let mut parts = Vec::with_capacity(nparts);
        for _ in 0..nparts {
            parts.push(PartMapEntry::decode(
                &raw[at..at + PartMapEntry::WIRE_SIZE],
            )?);
            at += PartMapEntry::WIRE_SIZE;
        }
        let abs_len = le::u32_at(raw, at) as usize;
        at += 4;
        if at + abs_len + 4 > raw.len() {
            return Err(corrupt("truncated delta journal absorbed section"));
        }
        let absorbed = if abs_len == 0 {
            ScopeAbsorbed::default()
        } else {
            ScopeAbsorbed::decode(&raw[at..at + abs_len])?
        };
        at += abs_len;

        let nkeys = le::u32_at(raw, at) as usize;
        at += 4;
        let mut updated_keys = BTreeMap::new();
        for _ in 0..nkeys {
            if at + 13 > raw.len() {
                return Err(corrupt("truncated delta journal key entry"));
            }
            let key = le::i64_at(raw, at);
            let present = raw[at + 8];
            let clen = le::u32_at(raw, at + 9) as usize;
            at += 13;
            if at + clen > raw.len() {
                return Err(corrupt("truncated delta journal cube payload"));
            }
            let val = match present {
                0 => {
                    if clen != 0 {
                        return Err(corrupt(
                            "deleted key in delta journal has non-zero cube len",
                        ));
                    }
                    None
                }
                1 => Some(decode_cube(
                    &raw[at..at + clen],
                    host.and_then(ScopeCodec::as_host),
                )?),
                _ => return Err(corrupt("invalid key presence tag in delta journal")),
            };
            at += clen;
            updated_keys.insert(key, val);
        }
        if at != raw.len() {
            return Err(corrupt("trailing bytes in DeltaJournalPayload"));
        }
        Ok(Self {
            meta_epoch,
            max_part_gen,
            total_granules,
            stamps,
            parts,
            absorbed,
            updated_keys,
        })
    }
}

/// Complete `SDJ1` v1 delta journal section (`SEC_SCOPE_DELTA_JOURNAL`).
#[derive(Clone, Debug)]
pub struct DeltaJournal {
    pub hdr: ScopeDeltaJournalHdr,
    pub payload: DeltaJournalPayload,
}

impl DeltaJournal {
    /// Checks whether a packed delta journal of `sec_len` bytes fits the Format 2.5
    /// O(delta) admission bounds (`sec_len <= inline_cap` and `<= 15%` of `base_nbytes`
    /// when `sec_len > 2048`, matching `sift_scope_dj_write`).
    #[inline]
    pub const fn fits_delta_budget(sec_len: usize, base_nbytes: u32) -> bool {
        if sec_len > SIFT_SCOPE_DJ_INLINE_CAP {
            return false;
        }
        if base_nbytes > 0 && sec_len > 2048 && (sec_len as u64) * 100 > (base_nbytes as u64) * 15 {
            return false;
        }
        true
    }

    fn frame_raw(
        base_part_gen: u64,
        base_header_blk: u32,
        base_nbytes: u32,
        nkeys: u32,
        raw: Vec<u8>,
        enforce_budget: bool,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Option<(ScopeDeltaJournalHdr, Vec<u8>)>, SiftError> {
        if base_part_gen == 0 || base_header_blk == u32::MAX {
            return Err(SiftError::InvalidParam {
                msg: "delta journal requires valid base_part_gen and base_header_blk".to_owned(),
            });
        }
        let raw_len = u32::try_from(raw.len()).map_err(|_| {
            SiftError::limit(
                "delta journal raw payload exceeds u32",
                "Compact scope delta journal into full SCT2 tree.",
            )
        })?;
        let crc = crc32c(&raw);
        let (comp_flag, body) = if let Some(z) = compress::try_zstd_compress(host, 3, &raw) {
            (SIFT_SCOPE_DJ_ZSTD, z)
        } else if let Some(l) = compress::try_lz4_compress(host, &raw) {
            (SIFT_SCOPE_DJ_LZ4, l)
        } else {
            (0u16, raw)
        };
        let sec_len = ScopeDeltaJournalHdr::WIRE_SIZE + body.len();
        if enforce_budget && !Self::fits_delta_budget(sec_len, base_nbytes) {
            return Ok(None);
        }
        let hdr = ScopeDeltaJournalHdr {
            magic: SIFT_SCOPE_DELTA_MAGIC,
            version: SIFT_SCOPE_DELTA_VER,
            flags: comp_flag,
            base_part_gen,
            base_header_blk,
            base_nbytes,
            nkeys,
            raw_len,
            comp_len: body.len() as u32,
            crc32c: crc,
            total_delta_bytes: sec_len as u64,
            reserved: [0; 2],
        };
        let mut out = Vec::with_capacity(sec_len);
        hdr.encode(&mut out);
        out.extend_from_slice(&body);
        Ok(Some((hdr, out)))
    }

    fn unframe_raw(
        bytes: &[u8],
        host: Option<&dyn ScopeCodec>,
    ) -> Result<(ScopeDeltaJournalHdr, Vec<u8>), SiftError> {
        let hdr = ScopeDeltaJournalHdr::decode(bytes)?;
        hdr.validate(bytes.len())?;
        let body = &bytes[ScopeDeltaJournalHdr::WIRE_SIZE..];
        let mut raw = vec![0u8; hdr.raw_len as usize];
        if (hdr.flags & SIFT_SCOPE_DJ_ZSTD) != 0 {
            compress::zstd_decompress_exact(host, body, &mut raw)?;
        } else if (hdr.flags & SIFT_SCOPE_DJ_LZ4) != 0 {
            compress::lz4_decompress_exact(host, body, &mut raw)?;
        } else {
            if hdr.comp_len != hdr.raw_len {
                return Err(corrupt("raw SDJ1 comp_len != raw_len"));
            }
            raw.copy_from_slice(body);
        }
        if crc32c(&raw) != hdr.crc32c {
            return Err(corrupt("SDJ1 payload CRC32C mismatch"));
        }
        Ok((hdr, raw))
    }

    /// Encodes `SDJ1` v1 section bytes (ZSTD -> LZ4 -> raw fallback + CRC32C of raw bytes).
    /// Returns `Ok(None)` if `enforce_budget` is true and the encoded section exceeds
    /// [`Self::fits_delta_budget`] (signaling caller to rewrite the `SCT2` chunk tree).
    pub fn encode_section(
        base_part_gen: u64,
        base_header_blk: u32,
        base_nbytes: u32,
        payload: &DeltaJournalPayload,
        enforce_budget: bool,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Option<(ScopeDeltaJournalHdr, Vec<u8>)>, SiftError> {
        let raw = payload.encode_raw(host)?;
        Self::frame_raw(
            base_part_gen,
            base_header_blk,
            base_nbytes,
            payload.updated_keys.len() as u32,
            raw,
            enforce_budget,
            host,
        )
    }

    /// Encodes a native v3 `ScopeObject` (`SCM6` carrying `SEC_SCOPE_KEY_PART_ROUTE`
    /// and `SEC_SCOPE_PART_CUBES`) inside an `SDJ1` section (`sift_scope_dj_write`).
    pub fn encode_v3_object_section(
        base_part_gen: u64,
        base_header_blk: u32,
        base_nbytes: u32,
        nkeys: u32,
        raw_v3_object: Vec<u8>,
        enforce_budget: bool,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Option<(ScopeDeltaJournalHdr, Vec<u8>)>, SiftError> {
        Self::frame_raw(
            base_part_gen,
            base_header_blk,
            base_nbytes,
            nkeys,
            raw_v3_object,
            enforce_budget,
            host,
        )
    }

    /// Decodes and CRC-verifies an `SDJ1` section (`sift_scope_dj_open` / `sift_scope_dj_verify`).
    pub fn decode_section(bytes: &[u8], host: Option<&dyn ScopeCodec>) -> Result<Self, SiftError> {
        let (hdr, raw) = Self::unframe_raw(bytes, host)?;
        let payload = DeltaJournalPayload::decode_raw(&raw, host)?;
        Ok(Self { hdr, payload })
    }

    /// Opens a native v3 `SDJ1` delta journal overlay attached to `base`, inheriting
    /// `base`'s L0 slices when the overlay carries none (`sift_scope_dj_open` in
    /// `src/col/f2/scope/delta_journal.c`).
    pub fn open_v3_overlay(
        bytes: &[u8],
        base: &ScopeObject,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<(ScopeDeltaJournalHdr, ScopeObject), SiftError> {
        let (hdr, raw) = Self::unframe_raw(bytes, host)?;
        let mut overlay = ScopeObject::open(raw, host.and_then(ScopeCodec::as_host))?;
        overlay.inherit_l0_from_base(base);
        Ok((hdr, overlay))
    }

    /// Verifies an `SDJ1` section end-to-end without retaining decoded state.
    pub fn verify_section(
        bytes: &[u8],
        host: Option<&dyn ScopeCodec>,
    ) -> Result<ScopeDeltaJournalHdr, SiftError> {
        let dj = Self::decode_section(bytes, host)?;
        Ok(dj.hdr)
    }
}

// ---------------------------------------------------------------------------
// SEC_SCOPE_ABSORBED (`0x0423`, `SABS` + `SABD` trailer)
// ---------------------------------------------------------------------------

/// 24-byte `SiftScopeAbsorbedEnt` (`absorbed.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AbsorbedGranuleEntry {
    pub part_gen: u64,
    pub granule: u32,
    pub count: u32,
    pub off: u64,
}

/// 32-byte `SiftScopeAbsorbedDelta` (`absorbed.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AbsorbedDeltaPart {
    pub part_gen: u64,
    pub digest: u64,
    pub off: u64,
    pub count: u64,
}

/// 24-byte `SiftScopeAbsorbedCell` (`absorbed.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct AbsorbedCell {
    pub granule: u32,
    pub attnum: i16,
    pub row: u16,
    pub flags: u8,
    pub val: i64,
}

impl AbsorbedCell {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.granule.to_le_bytes());
        out.extend_from_slice(&self.row.to_le_bytes());
        out.extend_from_slice(&self.attnum.to_le_bytes());
        out.push(self.flags);
        out.extend_from_slice(&[0u8; 7]);
        out.extend_from_slice(&self.val.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftScopeAbsorbedCell"));
        }
        Ok(Self {
            granule: le::u32_at(bytes, 0),
            row: le::u16_at(bytes, 4),
            attnum: le::i16_at(bytes, 6),
            flags: bytes[8],
            val: le::i64_at(bytes, 16),
        })
    }

    /// Deterministic per-cell digest matching `sift_scope_absorbed_cell_digest`.
    pub fn digest(self) -> u64 {
        let mut h = (u64::from(self.granule) << 32)
            ^ (u64::from(self.row) << 16)
            ^ u64::from(self.attnum as u16)
            ^ (u64::from(self.flags) << 56)
            ^ (self.val as u64);
        h ^= h >> 33;
        h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 33;
        h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        h ^ (h >> 33)
    }
}

/// Settled delete input for [`ScopeAbsorbed::absorb_settled_deletes`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SettledDeleteInput {
    pub part_gen: u64,
    pub granule: u32,
    pub row: u16,
    pub xmax: u64,
}

/// Settled column-delta measure patch input for [`ScopeAbsorbed::absorb_settled_deltas`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SettledDeltaInput {
    pub part_gen: u64,
    pub cell: AbsorbedCell,
    pub xmax: u64,
}

/// In-memory & wire-codec model of `SEC_SCOPE_ABSORBED` (`SABS` + `SABD`).
///
/// Tracks:
/// 1. Settled deleted rows per `(part_gen, granule)` (sorted deduplicated `u16` row ordinals).
/// 2. Settled column-delta measure cells per `part_gen` with rolling part digest.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeAbsorbed {
    pub rows_by_granule: BTreeMap<(u64, u32), Vec<u16>>,
    pub cells_by_part: BTreeMap<u64, Vec<AbsorbedCell>>,
    pub seen_horizon: u64,
}

impl ScopeAbsorbed {
    pub fn is_empty(&self) -> bool {
        self.rows_by_granule.is_empty() && self.cells_by_part.is_empty()
    }

    pub fn is_row_absorbed(&self, part_gen: u64, granule: u32, row: u16) -> bool {
        self.rows_by_granule
            .get(&(part_gen, granule))
            .is_some_and(|rows| rows.binary_search(&row).is_ok())
    }

    pub fn absorbed_rows(&self, part_gen: u64, granule: u32) -> &[u16] {
        self.rows_by_granule
            .get(&(part_gen, granule))
            .map_or(&[], Vec::as_slice)
    }

    pub fn absorbed_span_rows(&self, part_gen: u64, first_granule: u32, count: u32) -> u64 {
        let end = first_granule.saturating_add(count);
        self.rows_by_granule
            .range((part_gen, first_granule)..(part_gen, end))
            .map(|(_, v)| v.len() as u64)
            .sum()
    }

    pub fn add_rows(&mut self, part_gen: u64, granule: u32, rows: &[u16]) {
        if rows.is_empty() {
            return;
        }
        let entry = self.rows_by_granule.entry((part_gen, granule)).or_default();
        entry.extend_from_slice(rows);
        entry.sort_unstable();
        entry.dedup();
    }

    pub fn set_part_cells(&mut self, part_gen: u64, mut cells: Vec<AbsorbedCell>) {
        if cells.is_empty() {
            self.cells_by_part.remove(&part_gen);
            return;
        }
        cells.sort_unstable();
        cells.dedup_by(|a, b| a.granule == b.granule && a.attnum == b.attnum && a.row == b.row);
        self.cells_by_part.insert(part_gen, cells);
    }

    pub fn part_digest(&self, part_gen: u64) -> u64 {
        self.cells_by_part.get(&part_gen).map_or(0, |cells| {
            cells
                .iter()
                .fold(0u64, |acc, &c| acc.wrapping_add(c.digest()))
        })
    }

    pub fn cell_for(
        &self,
        part_gen: u64,
        granule: u32,
        row: u16,
        attnum: i16,
    ) -> Option<AbsorbedCell> {
        let cells = self.cells_by_part.get(&part_gen)?;
        cells
            .iter()
            .copied()
            .find(|c| c.granule == granule && c.row == row && c.attnum == attnum)
    }

    /// Retains only entries whose `part_gen` satisfies `keep(part_gen)`.
    pub fn retain_parts(&mut self, mut keep: impl FnMut(u64) -> bool) {
        self.rows_by_granule.retain(|&(pg, _), _| keep(pg));
        self.cells_by_part.retain(|&pg, _| keep(pg));
    }

    /// Absorbs deletes settled strictly before `horizon_xid` that are not already
    /// absorbed, returning the newly absorbed deletes so callers subtract them once.
    pub fn absorb_settled_deletes(
        &mut self,
        candidates: &[SettledDeleteInput],
        horizon_xid: u64,
    ) -> Vec<SettledDeleteInput> {
        let mut newly_absorbed = Vec::new();
        for &cand in candidates {
            if cand.xmax != 0 && cand.xmax >= horizon_xid {
                continue;
            }
            if !self.is_row_absorbed(cand.part_gen, cand.granule, cand.row) {
                self.add_rows(cand.part_gen, cand.granule, &[cand.row]);
                newly_absorbed.push(cand);
            }
        }
        newly_absorbed
    }

    /// Absorbs column-delta measure patches settled strictly before `horizon_xid`,
    /// returning the newly absorbed patches (differing from any previously absorbed value).
    pub fn absorb_settled_deltas(
        &mut self,
        candidates: &[SettledDeltaInput],
        horizon_xid: u64,
    ) -> Vec<SettledDeltaInput> {
        let mut newly_absorbed = Vec::new();
        for &cand in candidates {
            if cand.xmax != 0 && cand.xmax >= horizon_xid {
                continue;
            }
            let prev = self.cell_for(
                cand.part_gen,
                cand.cell.granule,
                cand.cell.row,
                cand.cell.attnum,
            );
            if prev == Some(cand.cell) {
                continue;
            }
            let cells = self.cells_by_part.entry(cand.part_gen).or_default();
            if let Some(slot) = cells.iter_mut().find(|c| {
                c.granule == cand.cell.granule
                    && c.row == cand.cell.row
                    && c.attnum == cand.cell.attnum
            }) {
                *slot = cand.cell;
            } else {
                cells.push(cand.cell);
                cells.sort_unstable();
            }
            newly_absorbed.push(cand);
        }
        if horizon_xid > self.seen_horizon {
            self.seen_horizon = horizon_xid;
        }
        newly_absorbed
    }

    /// Encodes `SEC_SCOPE_ABSORBED` (`SABS` header + entries + `u16[]` rows +
    /// 8-byte-aligned optional `SABD` trailer).
    pub fn encode(&self) -> Vec<u8> {
        if self.is_empty() && self.seen_horizon == 0 {
            return Vec::new();
        }
        let mut entries = Vec::with_capacity(self.rows_by_granule.len());
        let mut all_rows = Vec::<u16>::new();
        for (&(part_gen, granule), rows) in &self.rows_by_granule {
            if rows.is_empty() {
                continue;
            }
            entries.push(AbsorbedGranuleEntry {
                part_gen,
                granule,
                count: rows.len() as u32,
                off: all_rows.len() as u64,
            });
            all_rows.extend_from_slice(rows);
        }
        let mut out = Vec::new();
        // SiftScopeAbsorbedHdr (16 B)
        out.extend_from_slice(&SIFT_SCOPE_ABSORBED_MAGIC.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&(all_rows.len() as u64).to_le_bytes());
        for e in &entries {
            out.extend_from_slice(&e.part_gen.to_le_bytes());
            out.extend_from_slice(&e.granule.to_le_bytes());
            out.extend_from_slice(&e.count.to_le_bytes());
            out.extend_from_slice(&e.off.to_le_bytes());
        }
        for &r in &all_rows {
            out.extend_from_slice(&r.to_le_bytes());
        }
        if !self.cells_by_part.is_empty() || self.seen_horizon != 0 {
            let pad = (8 - (out.len() & 7)) & 7;
            out.resize(out.len() + pad, 0);
            let mut deltas = Vec::with_capacity(self.cells_by_part.len());
            let mut all_cells = Vec::new();
            for (&part_gen, cells) in &self.cells_by_part {
                if cells.is_empty() {
                    continue;
                }
                let digest = cells
                    .iter()
                    .fold(0u64, |acc, &c| acc.wrapping_add(c.digest()));
                deltas.push(AbsorbedDeltaPart {
                    part_gen,
                    digest,
                    off: all_cells.len() as u64,
                    count: cells.len() as u64,
                });
                all_cells.extend_from_slice(cells);
            }
            // SiftScopeAbsorbedDeltasHdr (24 B)
            out.extend_from_slice(&SIFT_SCOPE_ABSORBED_DELTAS_MAGIC.to_le_bytes());
            out.extend_from_slice(&(deltas.len() as u32).to_le_bytes());
            out.extend_from_slice(&self.seen_horizon.to_le_bytes());
            out.extend_from_slice(&(all_cells.len() as u64).to_le_bytes());
            for d in &deltas {
                out.extend_from_slice(&d.part_gen.to_le_bytes());
                out.extend_from_slice(&d.digest.to_le_bytes());
                out.extend_from_slice(&d.off.to_le_bytes());
                out.extend_from_slice(&d.count.to_le_bytes());
            }
            for &c in &all_cells {
                c.encode(&mut out);
            }
        }
        out
    }

    /// Decodes `SEC_SCOPE_ABSORBED` (`SABS` + optional `SABD` trailer).
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.is_empty() {
            return Ok(Self::default());
        }
        if bytes.len() < 16 {
            return Err(corrupt("truncated SEC_SCOPE_ABSORBED header"));
        }
        if le::u32_at(bytes, 0) != SIFT_SCOPE_ABSORBED_MAGIC {
            return Err(corrupt("invalid SABS magic in SEC_SCOPE_ABSORBED"));
        }
        let nentries = le::u32_at(bytes, 4) as usize;
        let nrows = le::u64_at(bytes, 8) as usize;
        let ent_bytes = nentries
            .checked_mul(24)
            .ok_or_else(|| corrupt("SABS entry table overflow"))?;
        let row_bytes = nrows
            .checked_mul(2)
            .ok_or_else(|| corrupt("SABS row table overflow"))?;
        let rows_start = 16 + ent_bytes;
        let sabs_end = rows_start
            .checked_add(row_bytes)
            .ok_or_else(|| corrupt("SABS length overflow"))?;
        if sabs_end > bytes.len() {
            return Err(corrupt("truncated SABS payload"));
        }
        let mut rows_by_granule = BTreeMap::new();
        for i in 0..nentries {
            let at = 16 + i * 24;
            let part_gen = le::u64_at(bytes, at);
            let granule = le::u32_at(bytes, at + 8);
            let count = le::u32_at(bytes, at + 12) as usize;
            let off = le::u64_at(bytes, at + 16) as usize;
            if !range_within(off as u64, count as u64, nrows as u64) {
                return Err(corrupt("SABS entry row slice out of range"));
            }
            let mut v = Vec::with_capacity(count);
            for j in 0..count {
                v.push(le::u16_at(bytes, rows_start + (off + j) * 2));
            }
            rows_by_granule.insert((part_gen, granule), v);
        }

        let mut cells_by_part = BTreeMap::new();
        let mut seen_horizon = 0u64;
        let sabd_off = (sabs_end + 7) & !7;
        if sabd_off < bytes.len() {
            if sabd_off + 24 > bytes.len() {
                return Err(corrupt("truncated SABD trailer header"));
            }
            if le::u32_at(bytes, sabd_off) != SIFT_SCOPE_ABSORBED_DELTAS_MAGIC {
                return Err(corrupt("invalid SABD magic in SEC_SCOPE_ABSORBED"));
            }
            let nparts = le::u32_at(bytes, sabd_off + 4) as usize;
            seen_horizon = le::u64_at(bytes, sabd_off + 8);
            let ncells = le::u64_at(bytes, sabd_off + 16) as usize;
            let parts_off = sabd_off + 24;
            let cells_off = parts_off
                .checked_add(
                    nparts
                        .checked_mul(32)
                        .ok_or_else(|| corrupt("SABD parts overflow"))?,
                )
                .ok_or_else(|| corrupt("SABD offset overflow"))?;
            let sabd_end = cells_off
                .checked_add(
                    ncells
                        .checked_mul(AbsorbedCell::WIRE_SIZE)
                        .ok_or_else(|| corrupt("SABD cells overflow"))?,
                )
                .ok_or_else(|| corrupt("SABD end overflow"))?;
            if sabd_end != bytes.len() {
                return Err(corrupt("SABD trailing size mismatch"));
            }
            for i in 0..nparts {
                let at = parts_off + i * 32;
                let part_gen = le::u64_at(bytes, at);
                let _digest = le::u64_at(bytes, at + 8);
                let off = le::u64_at(bytes, at + 16) as usize;
                let count = le::u64_at(bytes, at + 24) as usize;
                if !range_within(off as u64, count as u64, ncells as u64) {
                    return Err(corrupt("SABD part cell slice out of range"));
                }
                let mut v = Vec::with_capacity(count);
                for j in 0..count {
                    let cat = cells_off + (off + j) * AbsorbedCell::WIRE_SIZE;
                    v.push(AbsorbedCell::decode(
                        &bytes[cat..cat + AbsorbedCell::WIRE_SIZE],
                    )?);
                }
                cells_by_part.insert(part_gen, v);
            }
        }
        Ok(Self {
            rows_by_granule,
            cells_by_part,
            seen_horizon,
        })
    }
}
