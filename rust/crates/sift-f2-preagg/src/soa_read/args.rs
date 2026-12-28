use super::*;

pub(crate) struct UnpackMeasStreamScratchArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) cd: &'a0 PreaggCubeDesc,
    pub(crate) data: &'a1 [u8],
    pub(crate) n: usize,
    pub(crate) m: usize,
    pub(crate) rows: &'a2 [u64],
    pub(crate) dst: &'a3 mut [PreaggMeasure],
    pub(crate) v0: &'a4 mut Vec<u64>,
    pub(crate) v1: &'a5 mut Vec<u64>,
    pub(crate) present: &'a6 mut Vec<u8>,
    pub(crate) float_sc: &'a7 mut FloatDecodeScratch,
}

pub(crate) struct EnsureAosMeasArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) cd: &'a0 PreaggCubeDesc,
    pub(crate) entries: &'a1 [DecodedStreamEntry],
    pub(crate) payload: &'a2 [u8],
    pub(crate) verified: &'a3 mut [bool],
    pub(crate) stats: &'a4 mut SoaDecodeStats,
    pub(crate) m: usize,
    pub(crate) rows: &'a5 [u64],
    pub(crate) cells: &'a6 mut [PreaggCell],
    pub(crate) decoded_meas_mask: &'a7 mut u32,
}

pub(super) struct DecodeBlockArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(super) cd: &'a0 PreaggCubeDesc,
    pub(super) blk: &'a1 [u8],
    pub(super) n: usize,
    pub(super) spec: Option<&'a2 PreaggReadSpec>,
    pub(super) aos_dst: Option<&'a3 mut [PreaggCell]>,
    pub(super) soa_dst: Option<&'a4 mut PreaggSoaGran>,
    pub(super) cell_base: usize,
    pub(super) stats: &'a5 mut SoaDecodeStats,
}

pub(super) struct DecodeSelectedBlocksArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(super) cd: &'a0 PreaggCubeDesc,
    pub(super) metas: &'a1 [crate::soa::prune::SoaBlockMeta],
    pub(super) keep: &'a2 [bool],
    pub(super) payload: &'a3 [u8],
    pub(super) spec: Option<&'a4 PreaggReadSpec>,
    pub(super) aos_dst: Option<&'a5 mut [PreaggCell]>,
    pub(super) soa_dst: Option<&'a6 mut PreaggSoaGran>,
    pub(super) stats: &'a7 mut SoaDecodeStats,
}
