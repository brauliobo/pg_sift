//! `PCSY` v1..v3 preagg cost synopsis (`src/col/f2/preagg/cost_synopsis.{h,c}`).

use sift_host::SiftError;

use crate::caps::{SIFT_F24_PLANNER_COST_SYNOPSIS, SiftDerivedLinkHeader};
use crate::le;
use crate::page::crc32c;

// ===========================================================================
// 1. PCSY — Preagg Cost Synopsis (bit 53, v1..v3)
// ===========================================================================

pub const SIFT_PREAGG_SYNOPSIS_MAGIC: u32 = 0x5043_5359; // "PCSY"
pub const SIFT_PREAGG_SYNOPSIS_VERSION_1: u16 = 1;
pub const SIFT_PREAGG_SYNOPSIS_VERSION_2: u16 = 2;
pub const SIFT_PREAGG_SYNOPSIS_VERSION: u16 = 3;
pub const SIFT_PREAGG_MAX_CUBES: usize = 48;

pub const SIFT_PSYN_HAS_CUBE_STATS: u32 = 1u32 << 0;
pub const SIFT_PSYN_HAS_FAMILY_META: u32 = 1u32 << 1;
pub const SIFT_PSYN_IS_GLOBAL: u32 = 1u32 << 2;

pub const PCSY_CRC_OFF: usize = 12;
pub const PCSY_CRC_FROM: usize = 16;

pub const SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE: usize = 40;
pub const SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE: usize = 48;

/// 104-byte header mirroring `SiftPreaggCostSynopsisHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggCostSynopsisHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub flags: u32,
    pub crc32c: u32,
    pub derived_link_gen: u64,
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub link_hdr: SiftDerivedLinkHeader,
    pub sample_part_bytes: u64,
    pub fm_total_stream_bytes: u64,
    pub fm_grain: u8,
    pub pad0: u8,
    pub fm_ncond_preds: u16,
    pub fm_flags: u32,
}

crate::impl_wire_codec!(
    SiftPreaggCostSynopsisHdr,
    size = 104,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        ncubes: u16 => 6,
        flags: u32 => 8,
        crc32c: u32 => 12,
        derived_link_gen: u64 => 16,
        derived_link_blk: u32 => 24,
        nderived_links: u32 => 28,
        link_hdr: SiftDerivedLinkHeader => 32,
        sample_part_bytes: u64 => 80,
        fm_total_stream_bytes: u64 => 88,
        fm_grain: u8 => 96,
        pad0: u8 => 97,
        fm_ncond_preds: u16 => 98,
        fm_flags: u32 => 100,
    ]
);

/// 64-byte cube entry mirroring `SiftPreaggCostSynopsisCube` (v1: 40 B, v2: 48/64 B, v3: 64 B).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggCostSynopsisCube {
    pub cube_bytes: u64,
    pub cube_cells: u64,
    pub fm_cell_count: u64,
    pub fm_stream_bytes: u64,
    pub fm_block_count: u32,
    pub fm_ndims: u8,
    pub fm_nmeasures: u8,
    pub fm_ncond_streams: u16,
    pub soa_blocks: u32,
    pub lead_keys: u32,
    pub fm_elem_count: u64,
    pub fm_member_row_count: u64,
}

impl SiftPreaggCostSynopsisCube {
    pub const WIRE_SIZE: usize = 64;

    /// Decodes a cube entry of wire width `40` (v1), `48` (v2), or `64` (v2/v3),
    /// zero-filling absent tail fields exactly like C `memcpy(..., cube_size)`.
    pub fn decode_with_size(bytes: &[u8], wire_size: usize) -> Result<Self, SiftError> {
        if bytes.len() < wire_size
            || (wire_size != SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE
                && wire_size != SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE
                && wire_size != Self::WIRE_SIZE)
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid SiftPreaggCostSynopsisCube wire size".to_owned(),
                detail: format!("wire_size={wire_size}, avail={}", bytes.len()),
            });
        }
        let mut c = Self {
            cube_bytes: le::u64_at(bytes, 0),
            cube_cells: le::u64_at(bytes, 8),
            fm_cell_count: le::u64_at(bytes, 16),
            fm_stream_bytes: le::u64_at(bytes, 24),
            fm_block_count: le::u32_at(bytes, 32),
            fm_ndims: bytes[36],
            fm_nmeasures: bytes[37],
            fm_ncond_streams: le::u16_at(bytes, 38),
            soa_blocks: 0,
            lead_keys: 0,
            fm_elem_count: 0,
            fm_member_row_count: 0,
        };
        if wire_size >= SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE {
            c.soa_blocks = le::u32_at(bytes, 40);
            c.lead_keys = le::u32_at(bytes, 44);
        }
        if wire_size >= Self::WIRE_SIZE {
            c.fm_elem_count = le::u64_at(bytes, 48);
            c.fm_member_row_count = le::u64_at(bytes, 56);
        }
        Ok(c)
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        self.encode_with_size(dst, Self::WIRE_SIZE)
    }

    pub fn encode_with_size(&self, dst: &mut [u8], wire_size: usize) -> Result<(), SiftError> {
        if dst.len() < wire_size
            || (wire_size != SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE
                && wire_size != SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE
                && wire_size != Self::WIRE_SIZE)
        {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid PCSY cube wire_size {wire_size}"),
            });
        }
        le::put_u64_at(dst, 0, self.cube_bytes);
        le::put_u64_at(dst, 8, self.cube_cells);
        le::put_u64_at(dst, 16, self.fm_cell_count);
        le::put_u64_at(dst, 24, self.fm_stream_bytes);
        le::put_u32_at(dst, 32, self.fm_block_count);
        dst[36] = self.fm_ndims;
        dst[37] = self.fm_nmeasures;
        le::put_u16_at(dst, 38, self.fm_ncond_streams);
        if wire_size >= SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE {
            le::put_u32_at(dst, 40, self.soa_blocks);
            le::put_u32_at(dst, 44, self.lead_keys);
        }
        if wire_size >= Self::WIRE_SIZE {
            le::put_u64_at(dst, 48, self.fm_elem_count);
            le::put_u64_at(dst, 56, self.fm_member_row_count);
        }
        Ok(())
    }
}

/// Decoded `PCSY` Block 0 tail synopsis (`SiftPreaggCostSynopsis`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggCostSynopsis {
    pub hdr: SiftPreaggCostSynopsisHdr,
    pub cubes: Vec<SiftPreaggCostSynopsisCube>,
}

fn pcsy_cube_wire_size(version: u16, ncubes: u16, tail_len: usize) -> Option<usize> {
    let hdr_len = SiftPreaggCostSynopsisHdr::WIRE_SIZE;
    if tail_len < hdr_len {
        return None;
    }
    let n = usize::from(ncubes);
    if n == 0 {
        return if tail_len == hdr_len
            && matches!(
                version,
                SIFT_PREAGG_SYNOPSIS_VERSION_1
                    | SIFT_PREAGG_SYNOPSIS_VERSION_2
                    | SIFT_PREAGG_SYNOPSIS_VERSION
            ) {
            Some(SiftPreaggCostSynopsisCube::WIRE_SIZE)
        } else {
            None
        };
    }
    match version {
        SIFT_PREAGG_SYNOPSIS_VERSION_1 => (tail_len
            == hdr_len + n * SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE)
            .then_some(SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE),
        SIFT_PREAGG_SYNOPSIS_VERSION_2 => {
            if tail_len == hdr_len + n * SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE {
                Some(SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE)
            } else if tail_len == hdr_len + n * SiftPreaggCostSynopsisCube::WIRE_SIZE {
                Some(SiftPreaggCostSynopsisCube::WIRE_SIZE)
            } else {
                None
            }
        }
        SIFT_PREAGG_SYNOPSIS_VERSION => (tail_len
            == hdr_len + n * SiftPreaggCostSynopsisCube::WIRE_SIZE)
            .then_some(SiftPreaggCostSynopsisCube::WIRE_SIZE),
        _ => None,
    }
}

impl SiftPreaggCostSynopsis {
    #[inline]
    pub const fn wire_bytes(ncubes: u16) -> usize {
        SiftPreaggCostSynopsisHdr::WIRE_SIZE
            + (ncubes as usize) * SiftPreaggCostSynopsisCube::WIRE_SIZE
    }

    /// Encodes as `PCSY` v3 and computes/stores the CRC32C over `[16..end)`.
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        self.encode_version(
            SIFT_PREAGG_SYNOPSIS_VERSION,
            SiftPreaggCostSynopsisCube::WIRE_SIZE,
        )
    }

    /// Encodes with explicit `(version, cube_wire_size)` (useful for ver 1/2 golden vectors).
    pub fn encode_version(
        &self,
        version: u16,
        cube_wire_size: usize,
    ) -> Result<Vec<u8>, SiftError> {
        if self.cubes.len() > SIFT_PREAGG_MAX_CUBES {
            return Err(SiftError::Limit {
                msg: format!(
                    "PCSY cube count {} exceeds max {}",
                    self.cubes.len(),
                    SIFT_PREAGG_MAX_CUBES
                ),
                detail: String::new(),
                hint: "Reduce preagg cube count.".to_owned(),
            });
        }
        let total = SiftPreaggCostSynopsisHdr::WIRE_SIZE + self.cubes.len() * cube_wire_size;
        if pcsy_cube_wire_size(version, self.cubes.len() as u16, total).is_none() {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid PCSY version {version} / cube_wire_size {cube_wire_size}"),
            });
        }
        let mut out = vec![0u8; total];
        let mut hdr = self.hdr;
        hdr.magic = SIFT_PREAGG_SYNOPSIS_MAGIC;
        hdr.version = version;
        hdr.ncubes = self.cubes.len() as u16;
        hdr.crc32c = 0;
        hdr.encode(&mut out)?;
        for (i, cube) in self.cubes.iter().enumerate() {
            cube.encode_with_size(
                &mut out[SiftPreaggCostSynopsisHdr::WIRE_SIZE + i * cube_wire_size..],
                cube_wire_size,
            )?;
        }
        let crc = crc32c(&out[PCSY_CRC_FROM..]);
        le::put_u32_at(&mut out, PCSY_CRC_OFF, crc);
        Ok(out)
    }

    /// Decodes and CRC-verifies a `PCSY` v1..v3 payload without metapage binding checks.
    pub fn decode_raw(tail: &[u8]) -> Result<Self, SiftError> {
        let hdr = SiftPreaggCostSynopsisHdr::decode(tail)?;
        if hdr.magic != SIFT_PREAGG_SYNOPSIS_MAGIC
            || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid PCSY header magic or cube count".to_owned(),
                detail: format!("magic=0x{:08x} ncubes={}", hdr.magic, hdr.ncubes),
            });
        }
        let cube_size =
            pcsy_cube_wire_size(hdr.version, hdr.ncubes, tail.len()).ok_or_else(|| {
                SiftError::CorruptIndex {
                    msg: "PCSY length does not match version and cube count".to_owned(),
                    detail: format!(
                        "version={} ncubes={} len={}",
                        hdr.version,
                        hdr.ncubes,
                        tail.len()
                    ),
                }
            })?;
        super::check_synopsis_crc("PCSY", tail, PCSY_CRC_FROM, hdr.crc32c)?;
        let mut cubes = Vec::with_capacity(usize::from(hdr.ncubes));
        for k in 0..usize::from(hdr.ncubes) {
            let off = SiftPreaggCostSynopsisHdr::WIRE_SIZE + k * cube_size;
            cubes.push(SiftPreaggCostSynopsisCube::decode_with_size(
                &tail[off..off + cube_size],
                cube_size,
            )?);
        }
        Ok(Self { hdr, cubes })
    }

    /// Full decode matching `sift_preagg_cost_synopsis_decode`: checks bit 53, link tuple, and CRC32C.
    pub fn decode(
        tail: &[u8],
        compat_flags: u64,
        derived_link_gen: u64,
        derived_link_blk: u32,
        nderived_links: u32,
    ) -> Result<Self, SiftError> {
        super::decode_linked(
            tail,
            compat_flags,
            (derived_link_gen, derived_link_blk, nderived_links),
        )
    }
}

impl super::LinkedSynopsis for SiftPreaggCostSynopsis {
    const TAG: &'static str = "PCSY";
    const CAP_BIT: u64 = SIFT_F24_PLANNER_COST_SYNOPSIS;
    const BIT_NUM: u32 = 53;

    fn decode_raw_tail(tail: &[u8]) -> Result<Self, SiftError> {
        Self::decode_raw(tail)
    }

    fn link_anchor(&self) -> (u64, u32, u32) {
        (
            self.hdr.derived_link_gen,
            self.hdr.derived_link_blk,
            self.hdr.nderived_links,
        )
    }
}
