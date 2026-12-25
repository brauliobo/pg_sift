//! `CPSY` v1 column planner cardinality synopsis (`src/col/f2/agg/synopsis.{h,c}`).

use sift_host::SiftError;

use crate::caps::SIFT_F25_COL_SYNOPSIS;
use crate::le;
use crate::page::crc32c;

// ===========================================================================
// 2. CPSY — Column Planner Cardinality Synopsis (bit 60, v1)
// ===========================================================================

pub const SIFT_COL_SYNOPSIS_MAGIC: u32 = 0x4350_5359; // "CPSY"
pub const SIFT_COL_SYNOPSIS_VERSION: u16 = 1;
pub const SIFT_COL_SYNOPSIS_MAX_COLS: usize = 64;
pub const SIFT_CARD_JOINT_MAX: usize = 8;

pub const SIFT_CSYN_ALL_PARTS: u16 = 1u16 << 0;
pub const SIFT_CSYN_HAS_PREAGG: u16 = 1u16 << 1;

pub const CPSY_CRC_OFF: usize = 12;
pub const CPSY_CRC_FROM: usize = 16;

/// 64-byte header mirroring `SiftColPlanSynopsisHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftColPlanSynopsisHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub njoints: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub manifest_version: u64,
    pub schema_hash: u32,
    pub nfiles: u32,
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub column_bytes: u64,
    pub reserved: u64,
}

crate::impl_wire_codec!(
    SiftColPlanSynopsisHdr,
    size = 64,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        ncols: u16 => 6,
        njoints: u16 => 8,
        flags: u16 => 10,
        crc32c: u32 => 12,
        manifest_version: u64 => 16,
        schema_hash: u32 => 24,
        nfiles: u32 => 28,
        total_live_rows: u64 => 32,
        total_granules: u64 => 40,
        column_bytes: u64 => 48,
        reserved: u64 => 56,
    ]
);

/// 64-byte per-column statistics entry mirroring `SiftColPlanSynopsisCol`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SiftColPlanSynopsisCol {
    pub flags: u16,
    pub pad0: u16,
    pub ndv_est: f32,
    pub avg_comp_bytes_row: f32,
    pub zone_overlap_ratio: f32,
    pub zone_monotonicity: f32,
    pub null_frac: f32,
    pub key_present_frac: f32,
    pub unheld_frac: f32,
    pub skip_cover: f32,
    pub skip_keys: f32,
    pub mean: f32,
    pub pad1: u32,
    pub min_i64: i64,
    pub max_i64: i64,
}

crate::impl_wire_codec!(
    SiftColPlanSynopsisCol,
    size = 64,
    fields = [
        flags: u16 => 0,
        pad0: u16 => 2,
        ndv_est: f32 => 4,
        avg_comp_bytes_row: f32 => 8,
        zone_overlap_ratio: f32 => 12,
        zone_monotonicity: f32 => 16,
        null_frac: f32 => 20,
        key_present_frac: f32 => 24,
        unheld_frac: f32 => 28,
        skip_cover: f32 => 32,
        skip_keys: f32 => 36,
        mean: f32 => 40,
        pad1: u32 => 44,
        min_i64: i64 => 48,
        max_i64: i64 => 56,
    ]
);

/// 16-byte joint column NDV entry mirroring `SiftCardJoint` in `src/agg/cost/card_est.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SiftCardJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub pad: u32,
    pub ndv_est: f64,
}

crate::impl_wire_codec!(
    SiftCardJoint,
    size = 16,
    fields = [col_a: u16 => 0, col_b: u16 => 2, pad: u32 => 4, ndv_est: f64 => 8]
);

/// Decoded `CPSY` Block 0 tail synopsis (`SiftColPlanSynopsis`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiftColPlanSynopsis {
    pub hdr: SiftColPlanSynopsisHdr,
    pub cols: Vec<SiftColPlanSynopsisCol>,
    pub joints: Vec<SiftCardJoint>,
}

impl SiftColPlanSynopsis {
    #[inline]
    pub const fn wire_bytes(ncols: u16, njoints: u16) -> usize {
        SiftColPlanSynopsisHdr::WIRE_SIZE
            + (ncols as usize) * SiftColPlanSynopsisCol::WIRE_SIZE
            + (njoints as usize) * SiftCardJoint::WIRE_SIZE
    }

    /// Encodes `CPSY` v1 and computes/stores CRC32C over `[16..end)`.
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.cols.is_empty()
            || self.cols.len() > SIFT_COL_SYNOPSIS_MAX_COLS
            || self.joints.len() > SIFT_CARD_JOINT_MAX
        {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "invalid CPSY counts: ncols={} njoints={}",
                    self.cols.len(),
                    self.joints.len()
                ),
            });
        }
        let total = Self::wire_bytes(self.cols.len() as u16, self.joints.len() as u16);
        let mut out = vec![0u8; total];
        let mut hdr = self.hdr;
        hdr.magic = SIFT_COL_SYNOPSIS_MAGIC;
        hdr.version = SIFT_COL_SYNOPSIS_VERSION;
        hdr.ncols = self.cols.len() as u16;
        hdr.njoints = self.joints.len() as u16;
        hdr.crc32c = 0;
        hdr.encode(&mut out)?;

        let mut at = SiftColPlanSynopsisHdr::WIRE_SIZE;
        le::encode_slice(&self.cols, &mut out, &mut at)?;
        le::encode_slice(&self.joints, &mut out, &mut at)?;
        let crc = crc32c(&out[CPSY_CRC_FROM..]);
        le::put_u32_at(&mut out, CPSY_CRC_OFF, crc);
        Ok(out)
    }

    /// Decodes and CRC-verifies a `CPSY` v1 payload without metapage binding checks.
    pub fn decode_raw(tail: &[u8]) -> Result<Self, SiftError> {
        let hdr = SiftColPlanSynopsisHdr::decode(tail)?;
        if hdr.magic != SIFT_COL_SYNOPSIS_MAGIC
            || hdr.version != SIFT_COL_SYNOPSIS_VERSION
            || hdr.ncols == 0
            || usize::from(hdr.ncols) > SIFT_COL_SYNOPSIS_MAX_COLS
            || usize::from(hdr.njoints) > SIFT_CARD_JOINT_MAX
            || hdr.manifest_version == 0
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid CPSY header".to_owned(),
                detail: format!(
                    "magic=0x{:08x} version={} ncols={} njoints={} mver={}",
                    hdr.magic, hdr.version, hdr.ncols, hdr.njoints, hdr.manifest_version
                ),
            });
        }
        super::check_synopsis_len("CPSY", tail.len(), Self::wire_bytes(hdr.ncols, hdr.njoints))?;
        super::check_synopsis_crc("CPSY", tail, CPSY_CRC_FROM, hdr.crc32c)?;
        let mut at = SiftColPlanSynopsisHdr::WIRE_SIZE;
        let cols = le::decode_vec(tail, &mut at, usize::from(hdr.ncols))?;
        let joints = le::decode_vec(tail, &mut at, usize::from(hdr.njoints))?;
        Ok(Self { hdr, cols, joints })
    }

    /// Full decode matching `sift_col_plan_synopsis_decode`.
    pub fn decode(
        tail: &[u8],
        compat_flags: u64,
        meta_manifest_version: u64,
        expected_schema_hash: Option<u32>,
        expected_ncols: Option<u32>,
    ) -> Result<Self, SiftError> {
        if (compat_flags & SIFT_F25_COL_SYNOPSIS) == 0 {
            return Err(SiftError::CorruptIndex {
                msg: "CPSY capability bit 60 is not set on metapage".to_owned(),
                detail: String::new(),
            });
        }
        let syn = Self::decode_raw(tail)?;
        if syn.hdr.manifest_version > meta_manifest_version {
            return Err(SiftError::CorruptIndex {
                msg: "CPSY manifest_version exceeds metapage manifest_version".to_owned(),
                detail: String::new(),
            });
        }
        if let Some(sh) = expected_schema_hash
            && sh != 0
            && syn.hdr.schema_hash != sh
        {
            return Err(SiftError::CorruptIndex {
                msg: "CPSY schema_hash mismatch".to_owned(),
                detail: String::new(),
            });
        }
        if let Some(nc) = expected_ncols
            && nc != 0
            && u32::from(syn.hdr.ncols) != nc
        {
            return Err(SiftError::CorruptIndex {
                msg: "CPSY ncols mismatch".to_owned(),
                detail: String::new(),
            });
        }
        Ok(syn)
    }
}
