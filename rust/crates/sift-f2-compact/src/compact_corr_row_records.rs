//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_CORR_VAL_NULL: u8 = 1;

pub const SIFT_CORR_VAL_GROUP: u8 = 2;

pub const SIFT_CORR_VAL_CHILD: u8 = 4;

pub const SIFT_CORR_ROW_F_HAS_ELEMS: u16 = 1;

use sift_f2_wire::transform_log::{SIFT_TRANSFORM_CORR_CAP, SiftTransformCorrection, transform_corr_payload_stride};

pub use sift_f2_wire::common::CorrVal as CCorrVal;

#[derive(Debug, Default)]
pub struct CorrRows {
    pub corrs: Vec<SiftTransformCorrection>,
    pub payload: Vec<u8>,
    pub overflow: bool,
    pub enabled: bool,
}

impl CorrRows {
    pub fn mem_bytes(&self) -> usize {
        self.corrs.capacity() * core::mem::size_of::<SiftTransformCorrection>() + self.payload.capacity()
    }

    pub fn push(&mut self, hdr_flags: u16, vals: &[CCorrVal], strs: &[u8], mut record: SiftTransformCorrection) {
        let off = self.payload.len();
        let total = 8 + vals.len() * 16 + strs.len();
        if vals.len() > usize::from(u16::MAX)
            || off + total > SIFT_TRANSFORM_CORR_CAP as usize
            || (self.corrs.len() + 1) * SiftTransformCorrection::WIRE_SIZE > SIFT_TRANSFORM_CORR_CAP as usize
        {
            self.overflow = true;
            return;
        }
        self.payload.extend_from_slice(&(vals.len() as u16).to_le_bytes());
        self.payload.extend_from_slice(&hdr_flags.to_le_bytes());
        self.payload.extend_from_slice(&(strs.len() as u32).to_le_bytes());
        for val in vals {
            self.payload.extend_from_slice(&val.leaf.to_le_bytes());
            self.payload.extend([val.kind, val.isnull]);
            self.payload.extend_from_slice(&val.str_len.to_le_bytes());
            self.payload.extend_from_slice(&val.val.to_le_bytes());
        }
        self.payload.extend_from_slice(strs);
        record.payload_off = off as u32;
        record.payload_len = total as u32;
        self.payload.resize(off + transform_corr_payload_stride(record.payload_len) as usize, 0);
        self.corrs.push(record);
    }
}
