use super::*;

pub(crate) struct FactStreams<'a> {
    pub cd: &'a PreaggCubeDesc,
    pub rows: &'a [u64],
    pub entries: &'a [DecodedStreamEntry],
    pub payload: &'a [u8],
    pub verified: &'a mut [bool],
    pub stats: &'a mut SoaDecodeStats,
    pub decoded_meas_mask: &'a mut u32,
    pub decoded_bins: &'a mut bool,
    pub proj_meas_mask: u16,
    pub need_bins: bool,
    pub sel: Option<&'a [u32]>,
}
