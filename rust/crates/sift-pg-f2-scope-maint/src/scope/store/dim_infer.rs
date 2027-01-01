use super::dims::p1::DimCandidate;
use super::dims::rt::DimReader;
use crate::scope::common::{SIFT_SDIM_INT, SIFT_SDIM_KEY_EXISTS};
use sift_f2_scope_store::dim_infer::{
    DimInferHost, DimInferInput, DimStrings, IntStats, infer_dim_candidates, scan_str_dim,
};
use sift_host::SiftError;
struct Infer<'a, 'p> {
    rows: &'a mut DimReader<'p>,
    dict_budget: usize,
    candidates: Vec<DimCandidate>,
}
impl DimInferHost for Infer<'_, '_> {
    type Error = SiftError;
    type Vec = DimStrings;
    fn int_stats(&mut self, leaf: u32) -> Result<IntStats, SiftError> {
        self.rows.stats(leaf)
    }
    fn int_sample(&mut self, sample: u32, leaf: u32, out: &mut Vec<i64>) -> Result<bool, SiftError> {
        self.rows.sample(sample, leaf, out)
    }
    fn new_vec(&mut self, max_items: u32, budgeted: bool) -> DimStrings {
        DimStrings::new(max_items, if budgeted { self.dict_budget } else { 0 })
    }
    fn collect(&mut self, leaf: u32, is_child: bool, vec: &mut DimStrings) -> Result<bool, SiftError> {
        scan_str_dim(self.rows, vec, leaf, is_child)
    }
    fn emit_int(&mut self, leaf: u32, card: u32, wide_dict: bool) {
        let mut cand = DimCandidate::new(leaf as i16, SIFT_SDIM_INT, card);
        cand.desc.wide_dict = u32::from(wide_dict);
        self.candidates.push(cand);
    }
    fn emit_key_exists(&mut self, leaf: u32) {
        self.candidates.push(DimCandidate::new(leaf as i16, SIFT_SDIM_KEY_EXISTS, 2));
    }
    fn emit_dict(&mut self, leaf: u32, vec: &mut DimStrings, wide_dict: bool) -> Result<(), SiftError> {
        let mut cand = DimCandidate::dictionary(leaf as i16, vec.take());
        cand.desc.wide_dict = u32::from(wide_dict);
        self.candidates.push(cand);
        Ok(())
    }
    fn emit_arr_flags(&mut self, leaf: u32, vec: &mut DimStrings) {
        self.candidates.push(DimCandidate::flags(leaf as i16, vec.take()));
    }
}
pub(super) fn infer(
    rows: &mut DimReader<'_>,
    input: &DimInferInput<'_>,
    dict_budget: usize,
) -> Result<Vec<DimCandidate>, SiftError> {
    let mut host = Infer { rows, dict_budget, candidates: Vec::new() };
    infer_dim_candidates(&mut host, input)?;
    Ok(host.candidates)
}
