//! The pieces that a scan is cut in when its parts number the same text differently.
use crate::gpu::query::{DeviceQuery, Output};
use crate::vexpr::types::CSiftVexprProg;
use core::ops::Range;
use sift_pg_col::f2::gpu_plan_ops::GpuPlan;
/// Granules of the plan in which every text of the query has one code.
#[derive(Debug)]
pub struct GpuScanUnit {
    pub granules: Range<u32>,
    /// Its first part, and the only one when a key is a text.
    pub part: u32,
    /// No row of it passes: a text that the query asks for is in no dictionary of it.
    pub empty: bool,
    /// The filter of the scan with the codes of these parts.
    pub filter: Option<Box<CSiftVexprProg>>,
}
#[derive(Debug)]
pub struct Units {
    pub units: Vec<GpuScanUnit>,
    /// A key is a text, so that equal numbers of two pieces are different groups.
    pub text_key: bool,
}
impl Units {
    pub fn to_run(&self) -> usize {
        self.units.iter().filter(|unit| !unit.empty).count()
    }
}
/// `None` when the query reads no text, and a scan is then one piece.
pub fn units(query: &DeviceQuery<'_>, plan: &GpuPlan) -> Result<Option<Units>, &'static str> {
    let columns = &query.reads.columns;
    if !columns.iter().any(|column| column.is_text()) {
        return Ok(None);
    }
    let text_key = match &query.output {
        Output::Groups { keys, .. } => keys.iter().any(|key| columns[key.slot].is_text()),
        Output::Top { .. } => false,
    };
    let mut units: Vec<GpuScanUnit> = Vec::new();
    let mut last = Vec::new();
    for part in 0..plan.nparts() {
        let codes: Vec<i64> =
            query.texts.iter().map(|test| plan.dictionary(part, test.slot).code(&test.text)).collect();
        let granules = plan.part_granules(part);
        if let Some(unit) = units.last_mut().filter(|_| !text_key && codes == last) {
            unit.granules.end = granules.end;
            continue;
        }
        let empty = query.texts.iter().zip(&codes).any(|(test, &code)| code < 0 && !test.negated);
        let filter = match &query.filter {
            Some(filter) if !empty => {
                let program = filter.test.compile(&codes);
                Some(program.ok_or("a comparison with the constant of a text does not compile for the device")?)
            }
            _ => None,
        };
        units.push(GpuScanUnit { granules, part, empty, filter });
        last = codes;
    }
    Ok(Some(Units { units, text_key }))
}
