use super::*;

pub(super) struct ApplyOneRowCellArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub(super) cd: &'a0 PreaggCubeDesc,
    pub(super) reader: &'a1 PreaggPartReader<BytesPartSource>,
    pub(super) dicts: &'a2 [Option<Vec<&'a3 [u8]>>],
    pub(super) cells: &'a4 mut Vec<PreaggCell>,
    pub(super) local_dist: &'a5 mut Vec<u8>,
    pub(super) vals: &'a6 [CorrVal],
    pub(super) strs: &'a7 [u8],
    pub(super) is_add: bool,
    pub(super) elem_idx: Option<u32>,
    pub(super) rfa: Option<&'a8 mut Vec<FactAcc>>,
}

#[derive(Debug)]
pub struct ApplyCorrectionsSectionArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub pa_data: &'a0 [u8],
    pub group_leaf: i32,
    pub dicts: &'a1 [Option<Vec<&'a2 [u8]>>],
    pub ngranules: u32,
    pub by_granule: bool,
    pub corrs: &'a3 [CorrRecord],
    pub payload: &'a4 [u8],
    pub filters: &'a5 [CorrFilter],
    pub allow_seek: bool,
}
