use super::*;

pub(super) struct UnpackFactBodyStreamsFlatArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(super) streams: FactStreams<'a0>,
    pub(super) layout: &'a1 AosCellLayout,
    pub(super) sp: &'a2 mut Span<'a3>,
    pub(super) fact_flags: u8,
    pub(super) fcnt: &'a4 [u64],
    pub(super) id_to_idx: &'a5 [u8; 256],
    pub(super) aos_blk: &'a6 mut [u8],
    pub(super) scratch: &'a7 mut DecodeScratch,
}

pub(crate) struct FactStreams<'a> {
    pub cd: &'a PreaggCubeDesc,
    pub rows: &'a [u64],
    pub entries: &'a [DecodedStreamEntry],
    pub payload: &'a [u8],
    pub verified: &'a mut [bool],
    pub stats: &'a mut SoaDecodeStats,
    pub decoded_meas_mask: &'a mut u32,
    pub decoded_bins: &'a mut bool,
}
