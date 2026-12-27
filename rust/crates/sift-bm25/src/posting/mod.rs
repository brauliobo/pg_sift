//! Term posting blobs (`LIST` / `GROUPED` codec + scoring sidecars + `SiftBmw128` +
//! `FMT11` random-access metadata + L1/nibble/escape TF stream + position streams).
//!
//! Matches `src/bm25/posting/{posting.h,posting.c,bmw128.c}` and `src/bm25/postw/postw.c`
//! byte-for-byte across `FMT1..FMT11`.

pub mod phrase;
pub mod pos_driver;
pub mod posblk;
pub mod posblk_stream;
pub mod postw_driver;
pub mod postw_logic;
pub mod postw_spool_driver;
pub mod stream_driver;
pub mod stream_tf;
pub mod tf;

use crate::bitmap::SIFT_LIST_BLOCK;

pub(crate) const SIFT_BLKBOUND_MIN: usize = 64;
pub(crate) const SIFT_GROUPED_MIN_DF: usize = 8192;
pub(crate) const SIFT_BMW128_SHIFT: u32 = 7;
pub(crate) const SIFT_BMW128_SIZE: usize = 128;
pub(crate) const SIFT_POST_WINDOW: usize = 8;

pub(crate) const SIFT_GS_ALL_TF1: u8 = 0x01;
pub(crate) const SIFT_GS_BLKBOUND: u8 = 0x02;
pub(crate) const SIFT_GS_TF_CKPT: u8 = 0x04;

pub(crate) const SIFT_TF_CKPT_MIN: usize = 256;
pub(crate) const SIFT_LIST_RESTART_BLOCKS: usize = 8;
pub(crate) const SIFT_LIST_RESTART_STEP: usize = SIFT_LIST_BLOCK * SIFT_LIST_RESTART_BLOCKS;

#[inline]
pub(crate) const fn list_restart_count(df: u32) -> usize {
    let d = df as usize;
    if d > SIFT_LIST_RESTART_STEP {
        (d - 1) / SIFT_LIST_RESTART_STEP
    } else {
        0
    }
}

/// Format 2.1 fixed 128-doc BMW block header (4 bytes, `SiftBmw128`).
#[repr(C)]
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
