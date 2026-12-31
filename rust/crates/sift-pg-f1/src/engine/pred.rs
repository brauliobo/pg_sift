//! The tests of a scan on stored groups: whether a unit, a group or a calendar cell passes.
use crate::engine::pg::cal_key::{CalendarTest, compare_texts};
use crate::engine::stored::{Groups, Rollup, UnitReader, Value};
use crate::engine::{
    F1P_AND, F1P_ANY, F1P_NULL, F1P_OR, SF1O_EQ, SF1O_NE, SF1V_ALL, SF1V_NONE, SF1V_SOME, SIFT_CAL_DAY, SIFT_CAL_MONTH,
    sift_rs_eng_cmp_holds,
};
use crate::pagg::types::sift_cpagg_cal_cell;
use core::ffi::c_int;
use sift_abi::pg::{DATEOID, USECS_PER_DAY};
use sift_f1_col::engine::preagg_eval::{
    LeafPred, ZoneStats, eval_zone_tests_net, leaf_pred_passes_int, leaf_pred_passes_str_eq, leaf_pred_verdict,
};
use sift_host::SiftError;

/// A test of one leaf, or tests of the same leaf joined by AND or OR.
#[derive(Clone, Debug, Default)]
pub(crate) struct Pred {
    pub(crate) kind: c_int,
    pub(crate) leaf: c_int,
    pub(crate) op: c_int,
    pub(crate) val: i64,
    pub(crate) set: Vec<i64>,
    pub(crate) texts: Option<Vec<Vec<u8>>>,
    pub(crate) collation: u32,
    pub(crate) kids: Vec<Self>,
    pub(crate) calendar: Option<CalendarTest>,
}
impl Pred {
    /// What the counts and the range of a set of rows say about them: none, some or all pass.
    pub(crate) fn verdict(&self, zone: &ZoneStats) -> c_int {
        match self.kind {
            F1P_AND => self.kids.iter().map(|kid| kid.verdict(zone)).min().unwrap_or(SF1V_ALL).min(SF1V_ALL),
            F1P_OR => self.kids.iter().map(|kid| kid.verdict(zone)).max().unwrap_or(SF1V_NONE).max(SF1V_NONE),
            kind => leaf_pred_verdict(
                &LeafPred { kind, op: self.op, val: self.val, set: &self.set, has_str: self.texts.is_some() },
                zone,
            ),
        }
    }
    pub(crate) fn passes(&self, h: &Groups<'_>, group: usize) -> Result<bool, SiftError> {
        if self.kind == F1P_AND || self.kind == F1P_OR {
            let wanted = self.kind == F1P_OR;
            for kid in &self.kids {
                if kid.passes(h, group)? == wanted {
                    return Ok(wanted);
                }
            }
            return Ok(!wanted);
        }
        if let Some(calendar) = &self.calendar {
            return calendar.passes(h, group);
        }
        if h.is_null(group) {
            return Ok(self.kind == F1P_NULL);
        }
        match (&self.texts, h.value(group)) {
            (Some(texts), Value::Text(text)) => self.passes_text(texts, text),
            _ => Ok(leaf_pred_passes_int(self.kind, self.op, self.val, &self.set, false, h.key[group])),
        }
    }
    fn passes_text(&self, texts: &[Vec<u8>], text: &[u8]) -> Result<bool, SiftError> {
        if self.kind == F1P_ANY || self.op == SF1O_EQ || self.op == SF1O_NE {
            let needles: Vec<&[u8]> = texts.iter().map(Vec::as_slice).collect();
            return Ok(leaf_pred_passes_str_eq(self.kind, self.op, &needles, text));
        }
        Ok(sift_rs_eng_cmp_holds(self.op, compare_texts(text, &texts[0], self.collation)?))
    }
    /// The verdict on a calendar cell of a column of type `typid`.
    fn cell(&self, typid: u32, h: &Groups<'_>, group: usize) -> Result<c_int, SiftError> {
        if let Some(calendar) = &self.calendar {
            return calendar.cell(h, group);
        }
        let first = h.key[group];
        let unit = if typid == DATEOID { 1 } else { USECS_PER_DAY };
        let next = match h.grain {
            SIFT_CAL_DAY => first + 1,
            SIFT_CAL_MONTH => sift_cpagg_cal_cell(h.grain, first + 31),
            _ => sift_cpagg_cal_cell(h.grain, first + 366),
        };
        Ok(self.verdict(&ZoneStats {
            nvals: i64::from(h.count[group]),
            nnull: 0,
            has_minmax: true,
            zmin: first * unit,
            zmax: next * unit - 1,
            overflow: false,
        }))
    }
    /// The verdict on a unit, or none when it keeps no counts of exactly its rows.
    pub(crate) fn unit_verdict(&self, unit: &UnitReader<'_>) -> Result<Option<c_int>, SiftError> {
        let zone = unit.aggregate(self.leaf)?.filter(|zone| zone.nvals == i64::from(unit.nrow()));
        Ok(zone.map(|z| {
            self.verdict(&ZoneStats {
                nvals: z.nvals,
                nnull: z.nnull,
                has_minmax: z.has_minmax,
                zmin: z.min,
                zmax: z.max,
                overflow: z.overflow,
            })
        }))
    }
}

/// `eval` with the verdict of each test on `unit`; the first error ends it.
pub(crate) fn with_unit_verdicts<T>(
    preds: &[Pred],
    unit: &UnitReader<'_>,
    eval: impl FnOnce(&[(c_int, c_int)], &mut dyn FnMut(usize) -> Option<c_int>) -> T,
) -> Result<T, SiftError> {
    let tests: Vec<(c_int, c_int)> = preds.iter().map(|p| (p.kind, p.leaf)).collect();
    let mut failed = None;
    let result = eval(&tests, &mut |i| {
        if failed.is_some() {
            return None;
        }
        preds[i].unit_verdict(unit).unwrap_or_else(|err| {
            failed = Some(err);
            None
        })
    });
    failed.map_or(Ok(result), Err)
}

/// The leaf whose null rows a unit has to leave out so that all others pass, -1 for none, or `SIFT_F1_ZONE_READ` when its rows have to be read.
pub(crate) fn zone_tests_net(preds: &[Pred], unit: &UnitReader<'_>) -> Result<c_int, SiftError> {
    with_unit_verdicts(preds, unit, |tests, verdict| eval_zone_tests_net(tests, verdict))
}

/// Whether the unit could have left the rows out that a null test refuses.
pub(crate) fn could_leave_out(preds: &[Pred], unit: &UnitReader<'_>) -> Result<bool, SiftError> {
    for pred in preds.iter().filter(|p| p.kind == F1P_NULL) {
        if unit.can_leave_out(pred.leaf)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a tuple of `rollup` passes; `dims` has the dimension of each test.
pub(crate) fn rollup_passes(
    preds: &[Pred],
    dims: &[c_int],
    rollup: &Rollup<'_>,
    tuple: usize,
) -> Result<bool, SiftError> {
    let null_group = Groups { has_null: true, grain: 0, count: &[0], key: &[], dict: None, measures: Vec::new() };
    for (pred, &dim) in preds.iter().zip(dims) {
        let dim = &rollup.dims[dim as usize];
        let ok =
            if dim.code(tuple).is_none() { pred.passes(&null_group, 0)? } else { pred.passes(&dim.groups(), tuple)? };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Marks the calendar cells whose rows pass. False when a cell with rows passes only in part.
pub(crate) fn keep_cells(
    h: &Groups<'_>,
    preds: &[Pred],
    leaf: c_int,
    typid: u32,
    keep: &mut [bool],
) -> Result<bool, SiftError> {
    for (group, &count) in h.count.iter().enumerate() {
        let mut verdict = SF1V_ALL;
        for pred in preds.iter().filter(|p| p.leaf == leaf) {
            verdict = verdict.min(if !h.is_null(group) {
                pred.cell(typid, h, group)?
            } else if pred.passes(h, group)? {
                SF1V_ALL
            } else {
                SF1V_NONE
            });
        }
        if verdict == SF1V_SOME && count > 0 {
            return Ok(false);
        }
        keep[group] = verdict == SF1V_ALL;
    }
    Ok(true)
}
