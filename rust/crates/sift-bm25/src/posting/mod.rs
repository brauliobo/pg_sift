//! Term posting blobs (`LIST` / `GROUPED` codec + scoring sidecars + `SiftBmw128` +
//! `FMT11` random-access metadata + L1/nibble/escape TF stream + position streams).
//!
//! Matches `src/bm25/posting/{posting.h,posting.c,bmw128.c}` and `src/bm25/postw/postw.c`
//! byte-for-byte across `FMT1..FMT11`.

pub mod cursor;
pub mod phrase;
pub mod pos_driver;
pub mod posblk;
pub mod posblk_stream;
pub mod postw_driver;
pub mod postw_logic;
pub mod postw_spool_driver;
pub mod stream_driver;
pub mod stream_tf;
pub mod tf_ops;
pub mod writer;

pub use cursor::PostingCursor;
pub use writer::PostingWriter;

use sift_host::SiftError;

use crate::bitmap::SIFT_LIST_BLOCK;
use crate::varint::get_u24;
use crate::{SIFT_BLKS_PER_SB, SIFT_MAX_FIELDS};

pub const SIFT_BLKBOUND_MIN: usize = 64;
pub const SIFT_GROUPED_MIN_DF: usize = 8192;
pub const SIFT_BMW128_SHIFT: u32 = 7;
pub const SIFT_BMW128_SIZE: usize = 128;
pub const SIFT_POST_WINDOW: usize = 8;

pub const SIFT_GS_ALL_TF1: u8 = 0x01;
pub const SIFT_GS_BLKBOUND: u8 = 0x02;
pub const SIFT_GS_TF_CKPT: u8 = 0x04;

pub const SIFT_TF_CKPT_MIN: usize = 256;
pub const SIFT_LIST_RESTART_BLOCKS: usize = 8;
pub const SIFT_LIST_RESTART_STEP: usize = SIFT_LIST_BLOCK * SIFT_LIST_RESTART_BLOCKS;

#[inline]
pub const fn bmw128_count(df: u32) -> usize {
    (df as usize).div_ceil(SIFT_BMW128_SIZE)
}

#[inline]
pub const fn list_restart_count(df: u32) -> usize {
    let d = df as usize;
    if d > SIFT_LIST_RESTART_STEP {
        (d - 1) / SIFT_LIST_RESTART_STEP
    } else {
        0
    }
}

/// Format 2.1 fixed 128-doc BMW block header (4 bytes, `SiftBmw128`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftBmw128 {
    pub max_tf: u8,
    pub flags: u8,
    pub min_dl: u16,
}

impl SiftBmw128 {
    pub const WIRE_SIZE: usize = 4;

    pub fn to_le_bytes(self) -> [u8; 4] {
        let mut out = [0u8; 4];
        out[0] = self.max_tf;
        out[1] = self.flags;
        out[2..4].copy_from_slice(&self.min_dl.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 4]) -> Self {
        Self {
            max_tf: src[0],
            flags: src[1],
            min_dl: u16::from_le_bytes([src[2], src[3]]),
        }
    }
}

/// Per-group score sidecar entry (12 bytes, `SiftGroupScore`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftGroupScore {
    pub nib_base: u32,
    pub esc_base: u32,
    pub bound: u8,
    pub flags: u8,
    pub blk_mask: u16,
}

impl SiftGroupScore {
    pub const WIRE_SIZE: usize = 12;

    pub fn to_le_bytes(self) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0..4].copy_from_slice(&self.nib_base.to_le_bytes());
        out[4..8].copy_from_slice(&self.esc_base.to_le_bytes());
        out[8] = self.bound;
        out[9] = self.flags;
        out[10..12].copy_from_slice(&self.blk_mask.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 12]) -> Self {
        Self {
            nib_base: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            esc_base: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
            bound: src[8],
            flags: src[9],
            blk_mask: u16::from_le_bytes([src[10], src[11]]),
        }
    }
}

/// Format 11 GROUPED sidecar header (8 bytes, `SiftGroupedSideHdr`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftGroupedSideHdr {
    pub total_rows: u32,
    pub total_tf_ckpts: u32,
}

impl SiftGroupedSideHdr {
    pub const WIRE_SIZE: usize = 8;

    pub fn to_le_bytes(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..4].copy_from_slice(&self.total_rows.to_le_bytes());
        out[4..8].copy_from_slice(&self.total_tf_ckpts.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 8]) -> Self {
        Self {
            total_rows: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            total_tf_ckpts: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
        }
    }
}

/// Format 11 GROUPED 8-group window directory entry (8 bytes, `SiftWinDirEnt`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWinDirEnt {
    pub last_gid: [u8; 3],
    pub max_bound: u8,
    pub row_prefix: u32,
}

impl SiftWinDirEnt {
    pub const WIRE_SIZE: usize = 8;

    #[inline]
    pub const fn last_gid_u32(&self) -> u32 {
        get_u24(self.last_gid)
    }

    pub fn to_le_bytes(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..3].copy_from_slice(&self.last_gid);
        out[3] = self.max_bound;
        out[4..8].copy_from_slice(&self.row_prefix.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 8]) -> Self {
        Self {
            last_gid: [src[0], src[1], src[2]],
            max_bound: src[3],
            row_prefix: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
        }
    }
}

/// Format 11 dense group quarter TF checkpoints (24 bytes, `SiftTfCkpt`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTfCkpt {
    pub group_idx: u32,
    pub nib_rel: [[u8; 3]; 3],
    pub esc_rel: [[u8; 3]; 3],
    pub reserved: u16,
}

impl SiftTfCkpt {
    pub const WIRE_SIZE: usize = 24;

    pub fn to_le_bytes(self) -> [u8; 24] {
        let mut out = [0u8; 24];
        out[0..4].copy_from_slice(&self.group_idx.to_le_bytes());
        for i in 0..3 {
            out[4 + i * 3..4 + (i + 1) * 3].copy_from_slice(&self.nib_rel[i]);
            out[13 + i * 3..13 + (i + 1) * 3].copy_from_slice(&self.esc_rel[i]);
        }
        out[22..24].copy_from_slice(&self.reserved.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 24]) -> Self {
        let mut nib_rel = [[0u8; 3]; 3];
        let mut esc_rel = [[0u8; 3]; 3];
        for i in 0..3 {
            nib_rel[i].copy_from_slice(&src[4 + i * 3..4 + (i + 1) * 3]);
            esc_rel[i].copy_from_slice(&src[13 + i * 3..13 + (i + 1) * 3]);
        }
        Self {
            group_idx: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            nib_rel,
            esc_rel,
            reserved: u16::from_le_bytes([src[22], src[23]]),
        }
    }
}

/// Format 11 sparse LIST restart record (24 bytes, `SiftListRestart`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftListRestart {
    pub codec_off: u64,
    pub prev_key: u64,
    pub nib_base: u32,
    pub esc_base: u32,
}

impl SiftListRestart {
    pub const WIRE_SIZE: usize = 24;

    pub fn to_le_bytes(self) -> [u8; 24] {
        let mut out = [0u8; 24];
        out[0..8].copy_from_slice(&self.codec_off.to_le_bytes());
        out[8..16].copy_from_slice(&self.prev_key.to_le_bytes());
        out[16..20].copy_from_slice(&self.nib_base.to_le_bytes());
        out[20..24].copy_from_slice(&self.esc_base.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 24]) -> Self {
        Self {
            codec_off: u64::from_le_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]),
            prev_key: u64::from_le_bytes([
                src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
            ]),
            nib_base: u32::from_le_bytes([src[16], src[17], src[18], src[19]]),
            esc_base: u32::from_le_bytes([src[20], src[21], src[22], src[23]]),
        }
    }
}

/// Reference BM25 scoring parameters used for stored upper bounds (`SiftScoreRef`).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ScoreRef {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub avgdl_ref: [f32; SIFT_MAX_FIELDS],
}

impl Default for ScoreRef {
    fn default() -> Self {
        Self {
            k1: 1.2,
            b: 0.75,
            avgdl: 1.0,
            avgdl_ref: [0.0; SIFT_MAX_FIELDS],
        }
    }
}

/// Conservative quantized 8-bit upper bound matching `sift_kern_bound_u8`.
#[inline]
pub fn bound_u8(k1: f32, b: f32, avgdl: f32, tf: u32, dl: u32) -> u8 {
    let avg = if avgdl > 0.0 { f64::from(avgdl) } else { 1.0 };
    let k = f64::from(k1) * (1.0 - f64::from(b) + f64::from(b) * f64::from(dl) / avg);
    let q = (255.0 * f64::from(tf) / (f64::from(tf) + k)).ceil();
    if q < 1.0 {
        1
    } else if q > 255.0 {
        255
    } else {
        q as u8
    }
}

/// Encodes `tf` values (`1..=255`) into `(l1, nib, esc)` matching `sift_kern_tf_encode`.
pub fn tf_encode(tf: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut nnib = 0usize;
    let mut nesc = 0usize;
    for &t in tf {
        if t > 1 {
            nnib += 1;
            if t >= 17 {
                nesc += 1;
            }
        }
    }
    let mut l1 = vec![0u8; tf.len().div_ceil(8)];
    let mut nib = vec![0u8; nnib.div_ceil(2)];
    let mut esc = Vec::with_capacity(nesc);
    let mut nib_idx = 0usize;
    for (rank, &t) in tf.iter().enumerate() {
        if t <= 1 {
            continue;
        }
        l1[rank >> 3] |= 1u8 << (rank & 7);
        let n = (t - 2).min(15);
        nib[nib_idx >> 1] |= n << ((nib_idx & 1) * 4);
        nib_idx += 1;
        if n == 15 {
            esc.push(t - 17);
        }
    }
    (l1, nib, esc)
}

/// Position inside a term's TF stream (`SiftTfPos`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TfPos {
    pub rank: usize,
    pub nib: usize,
    pub esc: usize,
}

/// Decodes `count` TF values starting at `pos` (`sift_kern_tf_decode_scalar`).
pub fn tf_decode(
    l1: &[u8],
    nib: &[u8],
    esc: &[u8],
    pos: &mut TfPos,
    count: usize,
    out: &mut Vec<u8>,
) -> Result<(), SiftError> {
    out.clear();
    out.reserve(count);
    for _ in 0..count {
        let byte_idx = pos.rank >> 3;
        let bit = ((l1.get(byte_idx).copied().unwrap_or(0)) >> (pos.rank & 7)) & 1;
        pos.rank += 1;
        if bit == 0 {
            out.push(1);
            continue;
        }
        let nb = *nib
            .get(pos.nib >> 1)
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "truncated TF nibble stream".to_owned(),
                detail: String::new(),
            })?;
        let n = (nb >> ((pos.nib & 1) * 4)) & 15;
        pos.nib += 1;
        if n < 15 {
            out.push(n + 2);
        } else {
            let e = *esc.get(pos.esc).ok_or_else(|| SiftError::CorruptIndex {
                msg: "truncated TF escape stream".to_owned(),
                detail: String::new(),
            })?;
            pos.esc += 1;
            out.push(e.saturating_add(17));
        }
    }
    Ok(())
}

/// Per-group upper bounds view (`SiftGroupBounds`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GroupBounds {
    pub gid: u32,
    pub bound: u8,
    pub blk_bound: [u8; SIFT_BLKS_PER_SB],
}
