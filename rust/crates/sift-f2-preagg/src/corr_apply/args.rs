use super::*;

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
