use super::*;

pub(crate) struct DecodeFiveBinsFlatArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) sp: &'a0 mut Span<'a1>,
    pub(crate) n: usize,
    pub(crate) np: usize,
    pub(crate) present: Option<&'a2 [u8]>,
    pub(crate) elide_b: Option<usize>,
    pub(crate) totals: &'a3 [u64],
    pub(crate) aos_blk: &'a4 mut [u8],
    pub(crate) csize: usize,
    pub(crate) bins_off: usize,
    pub(crate) bv: &'a5 mut Vec<u64>,
}

pub(super) struct UnpackBinsStreamFlatArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(super) layout: &'a0 AosCellLayout,
    pub(super) data: &'a1 [u8],
    pub(super) codec: u8,
    pub(super) n: usize,
    pub(super) rows: &'a2 [u64],
    pub(super) aos_blk: &'a3 mut [u8],
    pub(super) present: &'a4 mut Vec<u8>,
    pub(super) bv: &'a5 mut Vec<u64>,
}

pub(crate) struct EnsureAosBinsFlatArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9, 'a10> {
    pub(crate) layout: &'a0 AosCellLayout,
    pub(crate) entries: &'a1 [DecodedStreamEntry],
    pub(crate) id_to_idx: &'a2 [u8; 256],
    pub(crate) payload: &'a3 [u8],
    pub(crate) verified: &'a4 mut [bool],
    pub(crate) stats: &'a5 mut SoaDecodeStats,
    pub(crate) n: usize,
    pub(crate) rows: &'a6 [u64],
    pub(crate) aos_blk: &'a7 mut [u8],
    pub(crate) present: &'a8 mut Vec<u8>,
    pub(crate) bv: &'a9 mut Vec<u64>,
    pub(crate) decoded_bins: &'a10 mut bool,
}

pub(crate) struct EnsureAosMeasFlatArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9, 'a10> {
    pub(crate) cd: &'a0 PreaggCubeDesc,
    pub(crate) layout: &'a1 AosCellLayout,
    pub(crate) entries: &'a2 [DecodedStreamEntry],
    pub(crate) id_to_idx: &'a3 [u8; 256],
    pub(crate) payload: &'a4 [u8],
    pub(crate) verified: &'a5 mut [bool],
    pub(crate) stats: &'a6 mut SoaDecodeStats,
    pub(crate) n: usize,
    pub(crate) m: usize,
    pub(crate) rows: &'a7 [u64],
    pub(crate) aos_blk: &'a8 mut [u8],
    pub(crate) scratch: &'a9 mut DecodeScratch,
    pub(crate) decoded_meas_mask: &'a10 mut u32,
}

pub(super) struct DecodeBlockAosArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub(super) cd: &'a0 PreaggCubeDesc,
    pub(super) layout: &'a1 AosCellLayout,
    pub(super) blk: &'a2 [u8],
    pub(super) n: usize,
    pub(super) spec: Option<&'a3 PreaggReadSpec>,
    pub(super) aos_blk: &'a4 mut [u8],
    pub(super) scratch: &'a5 mut DecodeScratch,
    pub(super) entries_buf: &'a6 mut [DecodedStreamEntry; SIFT_SOA_MAX_STREAMS],
    pub(super) id_to_idx: &'a7 mut [u8; 256],
    pub(super) verified: &'a8 mut [bool; SIFT_SOA_MAX_STREAMS],
    pub(super) stats: &'a9 mut SoaDecodeStats,
}

/// Result metadata returned by [`soa_gran_unpack_projected_into`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SoaAosUnpackResult {
    pub ncells: usize,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub stats: SoaDecodeStats,
}

/// Precomputed byte offsets within a single canonical AoS cell (`WireLayout::Compact`).
#[derive(Copy, Clone, Debug)]
pub(crate) struct AosCellLayout {
    pub cell_size: usize,
    pub meas_off: usize,
    pub bins_off: usize,
    pub fact_off: usize,
    pub fact_meas_off: usize,
    pub fact_bins_off: usize,
    pub fact_enum_off: usize,
    pub fact_enum_nn_off: usize,
    pub sketches_off: usize,
    pub dists_off: usize,
    pub has_bins: bool,
    pub per_fact: bool,
    pub has_enum: bool,
    pub has_enum_nn: bool,
    pub nmeas: usize,
    pub nsketches: usize,
    pub ndist: usize,
    pub default_meas_flags: [u32; SIFT_PREAGG_MAX_MEAS],
}
