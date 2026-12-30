//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftTransformCorrection` in `src/col/f2/journal.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTransformCorrectionC {
    pub consumer_identity: u64,
    pub source_gen: u64,
    pub src_granule: u32,
    pub dst_idx: u32,
    pub dst_granule: u32,
    pub kind: u16,
    pub flags: u16,
    pub payload_off: u32,
    pub payload_len: u32,
}

const _: () = assert!(size_of::<SiftTransformCorrectionC>() == 40);

/// C-ABI mirror of `SiftPreaggCorrFilter` in `src/col/f2/journal.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCorrFilterC {
    pub src_gen: u64,
    pub gran_lo: u32,
    pub gran_hi: u32,
    pub out_base: u32,
    pub apply_dv: bool,
    pub apply_cd: bool,
    pub reject_dv: bool,
    pub _pad0: u8,
}

const _: () = assert!(size_of::<SiftPreaggCorrFilterC>() == 24);

/// C-ABI mirror of `SiftPreaggCostSynopsisCube` in `src/col/f2/journal.h` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCostSynopsisCubeC {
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

const _: () = assert!(size_of::<SiftPreaggCostSynopsisCubeC>() == 64);

impl From<&SiftTransformCorrectionC> for crate::corr_apply::CorrRecord {
    fn from(c: &SiftTransformCorrectionC) -> Self {
        Self {
            source_gen: c.source_gen,
            src_granule: c.src_granule,
            kind: c.kind,
            flags: c.flags,
            payload_off: c.payload_off,
            payload_len: c.payload_len,
        }
    }
}

impl From<&SiftPreaggCorrFilterC> for crate::corr_apply::CorrFilter {
    fn from(f: &SiftPreaggCorrFilterC) -> Self {
        Self {
            src_gen: f.src_gen,
            gran_lo: f.gran_lo,
            gran_hi: f.gran_hi,
            out_base: f.out_base,
            apply_dv: f.apply_dv,
            apply_cd: f.apply_cd,
            reject_dv: f.reject_dv,
        }
    }
}
