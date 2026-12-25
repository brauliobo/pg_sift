//! `SEC_GRANULE_STATE` (`0x021A`, `GST1` ver 1/2), per-granule visibility /
//! liveness bitmaps (`vis.{h,c}`), and deletion-vector join helpers (`dv_join.{h,c}`).

use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};
use sift_granule::GDESC_ALL_FROZEN;
use sift_host::SiftError;

use crate::{INVALID_BLOCK_NUMBER, PartHost, corrupt, invalid, le};

pub const SIFT_GRANULE_STATE_MAGIC: u32 = 0x4753_5431; // "GST1"
pub const SIFT_GRANULE_STATE_VERSION_LEGACY: u16 = 1;
pub const SIFT_GRANULE_STATE_VERSION: u16 = 2;

pub const SIFT_GSTATE_HDR_FOLDED: u16 = 1u16 << 0;
pub const SIFT_GSTATE_HDR_APPLIED: u16 = 1u16 << 1;
pub const SIFT_GSTATE_HDR_KNOWN: u16 = SIFT_GSTATE_HDR_FOLDED | SIFT_GSTATE_HDR_APPLIED;

pub const SIFT_GSTATE_HAS_DV: u32 = 1u32 << 0;
pub const SIFT_GSTATE_HAS_DELTA: u32 = 1u32 << 1;
pub const SIFT_GSTATE_DV_SETTLED: u32 = 1u32 << 2;
pub const SIFT_GSTATE_EXACT_DIGEST: u32 = 1u32 << 3;
pub const SIFT_GSTATE_KNOWN: u32 =
    SIFT_GSTATE_HAS_DV | SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_DV_SETTLED | SIFT_GSTATE_EXACT_DIGEST;

pub const SIFT_GSTATE_NO_DV_SLICE: u32 = u32::MAX;
pub const SIFT_GSTATE_HASH_SEED0: u64 = 0x9E37_79B9_7F4A_7C15;
pub const SIFT_GSTATE_HASH_SEED1: u64 = 0xBF58_476D_1CE4_E5B9;

/// 16-byte `SEC_GRANULE_STATE` header (`SiftGranuleStateHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleStateHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<GranuleStateHeader>() == 16);

impl GranuleStateHeader {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SEC_GRANULE_STATE header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            count: le::u32_at(b, 8),
            col_count: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.count);
        le::put_u32_at(dst, 12, self.col_count);
    }
}

/// 24-byte per-column digest entry (`SiftGranuleColDigest`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleColDigest {
    pub attnum: i16,
    pub reserved: [u16; 3],
    pub hash_lo: u64,
    pub hash_hi: u64,
}

const _: () = assert!(core::mem::size_of::<GranuleColDigest>() == 24);

impl GranuleColDigest {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftGranuleColDigest truncated"));
        }
        Ok(Self {
            attnum: le::i16_at(b, 0),
            reserved: [le::u16_at(b, 2), le::u16_at(b, 4), le::u16_at(b, 6)],
            hash_lo: le::u64_at(b, 8),
            hash_hi: le::u64_at(b, 16),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i16_at(dst, 0, self.attnum);
        le::put_u16_at(dst, 2, self.reserved[0]);
        le::put_u16_at(dst, 4, self.reserved[1]);
        le::put_u16_at(dst, 6, self.reserved[2]);
        le::put_u64_at(dst, 8, self.hash_lo);
        le::put_u64_at(dst, 16, self.hash_hi);
    }
}

/// 56-byte per-granule state record (`SiftGranuleState`; legacy v1 = first 48 B).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleState {
    pub slot: u32,
    pub flags: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<GranuleState>() == 56);

impl GranuleState {
    pub const WIRE_SIZE_BASE: usize = 48;
    pub const WIRE_SIZE: usize = 56;

    pub fn decode_v2(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftGranuleState v2 truncated"));
        }
        Ok(Self {
            slot: le::u32_at(b, 0),
            flags: le::u32_at(b, 4),
            dv_gen: le::u64_at(b, 8),
            delta_cut: le::u64_at(b, 16),
            hash_lo: le::u64_at(b, 24),
            hash_hi: le::u64_at(b, 32),
            ndead: le::u32_at(b, 40),
            dv_slice: le::u32_at(b, 44),
            col_off: le::u32_at(b, 48),
            col_count: le::u32_at(b, 52),
        })
    }

    pub fn decode_base(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE_BASE {
            return Err(corrupt("SiftGranuleState v1 truncated"));
        }
        Ok(Self {
            slot: le::u32_at(b, 0),
            flags: le::u32_at(b, 4) & !SIFT_GSTATE_EXACT_DIGEST,
            dv_gen: le::u64_at(b, 8),
            delta_cut: le::u64_at(b, 16),
            hash_lo: le::u64_at(b, 24),
            hash_hi: le::u64_at(b, 32),
            ndead: le::u32_at(b, 40),
            dv_slice: le::u32_at(b, 44),
            col_off: 0,
            col_count: 0,
        })
    }

    pub fn encode_v2(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.slot);
        le::put_u32_at(dst, 4, self.flags);
        le::put_u64_at(dst, 8, self.dv_gen);
        le::put_u64_at(dst, 16, self.delta_cut);
        le::put_u64_at(dst, 24, self.hash_lo);
        le::put_u64_at(dst, 32, self.hash_hi);
        le::put_u32_at(dst, 40, self.ndead);
        le::put_u32_at(dst, 44, self.dv_slice);
        le::put_u32_at(dst, 48, self.col_off);
        le::put_u32_at(dst, 52, self.col_count);
    }

    pub fn encode_base(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.slot);
        le::put_u32_at(dst, 4, self.flags);
        le::put_u64_at(dst, 8, self.dv_gen);
        le::put_u64_at(dst, 16, self.delta_cut);
        le::put_u64_at(dst, 24, self.hash_lo);
        le::put_u64_at(dst, 32, self.hash_hi);
        le::put_u32_at(dst, 40, self.ndead);
        le::put_u32_at(dst, 44, self.dv_slice);
    }
}

/// Decoded `SEC_GRANULE_STATE` section (`SiftGranuleStateSec`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GranuleStateSec {
    pub hdr: GranuleStateHeader,
    pub entries: Vec<GranuleState>,
    pub cols: Vec<GranuleColDigest>,
}

impl GranuleStateSec {
    /// Serializes a v2 `SEC_GRANULE_STATE` section (`sift_granule_state_serialize_cols`).
    pub fn serialize(
        entries: &[GranuleState],
        cols: &[GranuleColDigest],
        hdr_flags: u16,
    ) -> Result<Vec<u8>, SiftError> {
        if entries.is_empty() {
            return Err(invalid("SEC_GRANULE_STATE requires at least one entry"));
        }
        if (hdr_flags & !SIFT_GSTATE_HDR_KNOWN) != 0 {
            return Err(invalid("SEC_GRANULE_STATE unknown header flags"));
        }
        for (i, e) in entries.iter().enumerate() {
            if (e.flags & !SIFT_GSTATE_KNOWN) != 0
                || (i > 0 && e.slot <= entries[i - 1].slot)
                || (e.col_off as usize) + (e.col_count as usize) > cols.len()
            {
                return Err(invalid("SEC_GRANULE_STATE entries invalid or unsorted"));
            }
        }
        let entry_bytes = entries.len() * GranuleState::WIRE_SIZE;
        let col_bytes = cols.len() * GranuleColDigest::WIRE_SIZE;
        let mut out = vec![0u8; GranuleStateHeader::WIRE_SIZE + entry_bytes + col_bytes];
        GranuleStateHeader {
            magic: SIFT_GRANULE_STATE_MAGIC,
            version: SIFT_GRANULE_STATE_VERSION,
            flags: hdr_flags,
            count: entries.len() as u32,
            col_count: cols.len() as u32,
        }
        .encode(&mut out[..GranuleStateHeader::WIRE_SIZE]);

        for (i, e) in entries.iter().enumerate() {
            let off = GranuleStateHeader::WIRE_SIZE + i * GranuleState::WIRE_SIZE;
            e.encode_v2(&mut out[off..off + GranuleState::WIRE_SIZE]);
        }
        let col_base = GranuleStateHeader::WIRE_SIZE + entry_bytes;
        for (i, c) in cols.iter().enumerate() {
            let off = col_base + i * GranuleColDigest::WIRE_SIZE;
            c.encode(&mut out[off..off + GranuleColDigest::WIRE_SIZE]);
        }
        Ok(out)
    }

    /// Serializes a legacy v1 `SEC_GRANULE_STATE` section (48-byte entries).
    pub fn serialize_base(entries: &[GranuleState], hdr_flags: u16) -> Result<Vec<u8>, SiftError> {
        if entries.is_empty() {
            return Err(invalid("SEC_GRANULE_STATE v1 requires at least one entry"));
        }
        let entry_bytes = entries.len() * GranuleState::WIRE_SIZE_BASE;
        let mut out = vec![0u8; GranuleStateHeader::WIRE_SIZE + entry_bytes];
        GranuleStateHeader {
            magic: SIFT_GRANULE_STATE_MAGIC,
            version: SIFT_GRANULE_STATE_VERSION_LEGACY,
            flags: hdr_flags,
            count: entries.len() as u32,
            col_count: 0,
        }
        .encode(&mut out[..GranuleStateHeader::WIRE_SIZE]);
        for (i, e) in entries.iter().enumerate() {
            let off = GranuleStateHeader::WIRE_SIZE + i * GranuleState::WIRE_SIZE_BASE;
            e.encode_base(&mut out[off..off + GranuleState::WIRE_SIZE_BASE]);
        }
        Ok(out)
    }

    /// Decodes and validates a v1 or v2 `SEC_GRANULE_STATE` section (`sift_granule_state_read`).
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut hdr = GranuleStateHeader::decode(bytes)?;
        if hdr.magic != SIFT_GRANULE_STATE_MAGIC || (hdr.flags & !SIFT_GSTATE_HDR_KNOWN) != 0 {
            return Err(corrupt("SEC_GRANULE_STATE header magic or flags invalid"));
        }
        let body = &bytes[GranuleStateHeader::WIRE_SIZE..];
        let count = hdr.count as usize;
        let mut entries = Vec::with_capacity(count);
        let mut cols = Vec::new();

        if hdr.version == SIFT_GRANULE_STATE_VERSION_LEGACY {
            if hdr.col_count != 0 || body.len() != count * GranuleState::WIRE_SIZE_BASE {
                return Err(corrupt("SEC_GRANULE_STATE v1 length invalid"));
            }
            for i in 0..count {
                let off = i * GranuleState::WIRE_SIZE_BASE;
                entries.push(GranuleState::decode_base(
                    &body[off..off + GranuleState::WIRE_SIZE_BASE],
                )?);
            }
            hdr.version = SIFT_GRANULE_STATE_VERSION;
        } else if hdr.version == SIFT_GRANULE_STATE_VERSION {
            let col_count = hdr.col_count as usize;
            let entry_bytes = count
                .checked_mul(GranuleState::WIRE_SIZE)
                .ok_or_else(|| corrupt("SEC_GRANULE_STATE entry size overflow"))?;
            let col_bytes = col_count
                .checked_mul(GranuleColDigest::WIRE_SIZE)
                .ok_or_else(|| corrupt("SEC_GRANULE_STATE col digest size overflow"))?;
            if body.len() != entry_bytes + col_bytes {
                return Err(corrupt("SEC_GRANULE_STATE v2 length invalid"));
            }
            for i in 0..count {
                let off = i * GranuleState::WIRE_SIZE;
                entries.push(GranuleState::decode_v2(
                    &body[off..off + GranuleState::WIRE_SIZE],
                )?);
            }
            cols.reserve(col_count);
            for i in 0..col_count {
                let off = entry_bytes + i * GranuleColDigest::WIRE_SIZE;
                cols.push(GranuleColDigest::decode(
                    &body[off..off + GranuleColDigest::WIRE_SIZE],
                )?);
            }
        } else {
            return Err(corrupt(format!(
                "SEC_GRANULE_STATE unknown version {}",
                hdr.version
            )));
        }

        for (i, e) in entries.iter().enumerate() {
            if (e.flags & !SIFT_GSTATE_KNOWN) != 0
                || (i > 0 && e.slot <= entries[i - 1].slot)
                || u64::from(e.col_off) + u64::from(e.col_count) > u64::from(hdr.col_count)
            {
                return Err(corrupt("SEC_GRANULE_STATE entries are invalid"));
            }
        }

        Ok(Self { hdr, entries, cols })
    }

    /// Binary-searches for granule slot `slot` (`sift_granule_state_find`).
    pub fn find(&self, slot: u32) -> Option<&GranuleState> {
        self.entries
            .binary_search_by_key(&slot, |e| e.slot)
            .ok()
            .map(|idx| &self.entries[idx])
    }

    /// Projects per-column digests onto `att_bloom` (`sift_granule_state_project_digest`).
    pub fn project_digest(&self, st: &GranuleState, att_bloom: u64) -> Option<(u64, u64)> {
        if att_bloom == 0 || st.col_count == 0 {
            return None;
        }
        let start = st.col_off as usize;
        let end = start + st.col_count as usize;
        let slice = self.cols.get(start..end)?;
        let mut h0 = 0u64;
        let mut h1 = 0u64;
        let mut any = false;
        for c in slice {
            let bit = att_bloom_bit(c.attnum);
            if (bit & att_bloom) == 0 {
                continue;
            }
            h0 ^= c.hash_lo;
            h1 ^= c.hash_hi;
            any = true;
        }
        if !any {
            return None;
        }
        if h0 == 0 && h1 == 0 {
            h0 = 1;
        }
        Some((h0, h1))
    }
}

#[inline]
pub const fn att_bloom_bit(attnum: i16) -> u64 {
    if attnum <= 0 {
        0
    } else {
        1u64 << ((attnum as u32) & 63)
    }
}

/// Mixes raw patch bytes into a 128-bit `(h0, h1)` digest using `Host::hash_bytes_ext`.
pub fn digest_patch_bytes<H: PartHost>(host: &H, h0: &mut u64, h1: &mut u64, payload: &[u8]) {
    *h0 = host.hash_bytes_ext(payload, *h0);
    *h1 = host.hash_bytes_ext(payload, *h1);
}

/// Finalizes a 128-bit digest (`sift_granule_state_digest_finish`).
#[inline]
pub fn digest_finish(any: bool, h0: &mut u64, h1: &mut u64) {
    if !any {
        *h0 = 0;
        *h1 = 0;
        return;
    }
    if *h0 == 0 && *h1 == 0 {
        *h0 = 1;
    }
}

// ---------------------------------------------------------------------------
// Granule Liveness Bitmap (AllVisible / AllDead / Mixed) + Part Visibility
// ---------------------------------------------------------------------------

/// Per-granule liveness summary class.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum GranuleLiveness {
    /// Every row in the granule is visible and non-dead.
    AllVisible = 0,
    /// Every row in the granule is dead (0 live rows).
    AllDead = 1,
    /// Granule has a mix of live and dead/unsettled rows.
    Mixed = 2,
}

/// Compact two-bitmap summary tracking all-visible, all-dead, and mixed
/// granules across a part.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleStateBitmap {
    ngranules: u32,
    all_visible: Vec<u64>,
    all_dead: Vec<u64>,
}

impl GranuleStateBitmap {
    /// Builds a bitmap from per-granule `(nrows, ndead, inserts_settled, dv_settled)`.
    pub fn from_granules(granules: &[(u16, u32, bool, bool)]) -> Self {
        let ng = granules.len() as u32;
        let words = (granules.len()).div_ceil(64);
        let mut all_visible = vec![0u64; words];
        let mut all_dead = vec![0u64; words];
        for (g, &(nrows, ndead, ins_settled, dv_settled)) in granules.iter().enumerate() {
            if nrows > 0 && ndead >= u32::from(nrows) && dv_settled {
                all_dead[g >> 6] |= 1u64 << (g & 63);
            } else if ndead == 0 && ins_settled {
                all_visible[g >> 6] |= 1u64 << (g & 63);
            }
        }
        Self {
            ngranules: ng,
            all_visible,
            all_dead,
        }
    }

    #[inline]
    pub const fn ngranules(&self) -> u32 {
        self.ngranules
    }

    /// Classifies granule `g` in O(1).
    pub fn classify(&self, g: u32) -> GranuleLiveness {
        let idx = g as usize;
        if g >= self.ngranules {
            return GranuleLiveness::Mixed;
        }
        let bit = 1u64 << (idx & 63);
        if (self.all_dead[idx >> 6] & bit) != 0 {
            GranuleLiveness::AllDead
        } else if (self.all_visible[idx >> 6] & bit) != 0 {
            GranuleLiveness::AllVisible
        } else {
            GranuleLiveness::Mixed
        }
    }

    pub fn count_all_visible(&self) -> u32 {
        self.all_visible.iter().map(|w| w.count_ones()).sum()
    }

    pub fn count_all_dead(&self) -> u32 {
        self.all_dead.iter().map(|w| w.count_ones()).sum()
    }

    pub fn count_mixed(&self) -> u32 {
        self.ngranules
            .saturating_sub(self.count_all_visible())
            .saturating_sub(self.count_all_dead())
    }
}

/// Visibility fast-path classification matching `SiftVisClass` (`part/vis.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum GranuleVisClass {
    /// Every row in the part is visible, none dead: O(1).
    PartClean = 1,
    /// Every row is visible, deletion vector rows are dead outright.
    PartSettledDv = 2,
    /// Single granule is settled for both inserts and deletes.
    GranuleSettled = 3,
    /// Per-row visibility check required.
    PerRow = 4,
}

#[inline]
const fn xid_older(a: u64, snap_xmin: u64) -> bool {
    a == 0 || a < snap_xmin
}

/// Classifies part-level visibility (`sift_vis_part_class`).
pub const fn part_vis_class(
    part_flags: u32,
    max_xid: u64,
    dv_blk: u32,
    dv_max_xid: u64,
    has_pend_del: bool,
    snap_xmin: u64,
) -> GranuleVisClass {
    if has_pend_del
        || snap_xmin == 0
        || (part_flags & SIFT_PART_FLAG_ALL_VISIBLE) == 0
        || !xid_older(max_xid, snap_xmin)
    {
        return GranuleVisClass::PerRow;
    }
    if dv_blk == INVALID_BLOCK_NUMBER {
        return GranuleVisClass::PartClean;
    }
    if (part_flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && xid_older(dv_max_xid, snap_xmin) {
        GranuleVisClass::PartSettledDv
    } else {
        GranuleVisClass::PerRow
    }
}

/// Classifies granule-level visibility (`sift_vis_granule_class`).
pub const fn granule_vis_class(
    part_flags: u32,
    gdesc_flags: u16,
    gdesc_max_xid: u64,
    dv_xid_max: u64,
    pend_hit: bool,
    snap_xmin: u64,
) -> GranuleVisClass {
    if pend_hit || snap_xmin == 0 {
        return GranuleVisClass::PerRow;
    }
    let ins_ok = (gdesc_flags & GDESC_ALL_FROZEN) != 0
        || ((part_flags & SIFT_PART_FLAG_ALL_VISIBLE) != 0 && xid_older(gdesc_max_xid, snap_xmin));
    let dv_ok = dv_xid_max == 0
        || ((part_flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && xid_older(dv_xid_max, snap_xmin));
    if ins_ok && dv_ok {
        GranuleVisClass::GranuleSettled
    } else {
        GranuleVisClass::PerRow
    }
}

// ---------------------------------------------------------------------------
// Deletion-Vector Join Helper (`src/col/f2/dv_join.{h,c}`)
// ---------------------------------------------------------------------------

/// One dirty granule entry carried across a part join.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DvGran {
    pub granule_id: u32,
    /// Dead row ordinals (`0..8192`) with optional unsettled deleter `(xmax, committed)`.
    pub dead_rows: Vec<(u16, u64)>,
}

/// In-memory deletion vector for a part.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DvSet {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub granules: Vec<DvGran>,
}

/// One input to [`dv_concat_shifted`] (`SiftDvJoinIn`).
#[derive(Clone, Debug)]
pub struct DvJoinIn<'a> {
    pub dv: Option<&'a DvSet>,
    pub ngranules: u32,
}

/// Concatenates and granule-shifts deletion vectors across joined parts
/// (`sift_dv_concat_shifted`), settling committed deletes with `xmax < strip_horizon`
/// into plain (`xmax = 0`) dead rows and tracking the highest stripped deleter XID.
pub fn dv_concat_shifted(
    inputs: &[DvJoinIn<'_>],
    out_gen: u64,
    out_dv_gen: u64,
    strip_horizon: u64,
) -> (Option<DvSet>, u64) {
    let mut shift = 0u32;
    let mut out_grans = Vec::new();
    let mut stripped_max = 0u64;

    for inp in inputs {
        if let Some(dv) = inp.dv {
            for g in &dv.granules {
                if g.dead_rows.is_empty() {
                    continue;
                }
                let mut settled_rows = Vec::with_capacity(g.dead_rows.len());
                for &(row, xmax) in &g.dead_rows {
                    if xmax != 0 && strip_horizon != 0 && xmax < strip_horizon {
                        stripped_max = stripped_max.max(xmax);
                        settled_rows.push((row, 0));
                    } else {
                        settled_rows.push((row, xmax));
                    }
                }
                out_grans.push(DvGran {
                    granule_id: g.granule_id + shift,
                    dead_rows: settled_rows,
                });
            }
        }
        shift += inp.ngranules;
    }

    if out_grans.is_empty() {
        return (None, stripped_max);
    }
    (
        Some(DvSet {
            part_gen: out_gen,
            dv_gen: out_dv_gen,
            ngranules: shift,
            granules: out_grans,
        }),
        stripped_max,
    )
}

/// Returns whether all parts and their union have `< dead_pct`% dead rows
/// (`sift_dv_join_sparse`).
pub fn dv_join_sparse(nrows: &[u64], ndead: &[u64], dead_pct: u64) -> bool {
    let mut total_rows = 0u64;
    let mut total_dead = 0u64;
    for (&r, &d) in nrows.iter().zip(ndead.iter()) {
        if d.saturating_mul(100) >= r.saturating_mul(dead_pct) {
            return false;
        }
        total_rows = total_rows.saturating_add(r);
        total_dead = total_dead.saturating_add(d);
    }
    total_dead.saturating_mul(100) < total_rows.saturating_mul(dead_pct)
}

/// Returns whether quantile sketches remain valid (`<= 1%` dead rows across joined parts,
/// `sift_dv_join_keeps_sketch`).
pub fn dv_join_keeps_sketch(nrows: &[u64], ndead: &[u64]) -> bool {
    let total_rows: u64 = nrows.iter().copied().sum();
    let total_dead: u64 = ndead.iter().copied().sum();
    total_dead.saturating_mul(100) <= total_rows
}
