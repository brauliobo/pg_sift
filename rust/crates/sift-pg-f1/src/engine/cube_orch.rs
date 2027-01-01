use crate::consts::SIFT_SRC_CAL;
use crate::engine::cube_abi::*;
use crate::engine::cube_sinks::{RollupState, merge_group_values, merge_presence};
use crate::engine::pg::cal_key::CalendarKey;
use crate::engine::pg::cube::{CubeBinding, bind_cube, leaf_type};
use crate::engine::preagg_orch::{CubeAggregate, GroupFold, fold_groups};
use crate::engine::pred::{Pred, could_leave_out, keep_cells, with_unit_verdicts};
use crate::engine::stored::{GroupTable, Groups, ScanStats, Scratch, UnitReader, VectorBatch};
use crate::engine::{F1P_NOTNULL, F1P_NULL, SF1V_NONE, SF1V_SOME, SIFT_CAL_DAY};
pub(crate) use crate::pagg::types::SIFT_PAGG_CAL_GROUPS;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM, SIFT_VEC_LEN};
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_f1_col::engine::preagg_eval::{
    CubeAggMeta, cube_bind_hist_slots, cube_seg_leaf_select, eval_cube_unit_verdict,
};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[allow(missing_debug_implementations)]
pub struct CubeState {
    sink: SiftF1UnitSinkC,
    group: GroupTable,
    stats: ScanStats,
    pub(super) nkeys: usize,
    pub(super) key_leaf: [c_int; CUBE_KEYS],
    key_text: [bool; CUBE_KEYS],
    cal_key: Option<CalendarKey>,
    pub(super) rollup: Option<RollupState>,
    dist_leaf: c_int,
    dist_agg: usize,
    one_dist: bool,
    pub(super) hist_leaf: c_int,
    hist_text: bool,
    by_group: bool,
    filtered: bool,
    cal_type: u32,
    cell_keep: Vec<bool>,
    aggs: Vec<CubeAggregate>,
    pub(super) preds: Vec<Pred>,
    nprune: usize,
    pub(super) need: SiftSrcRollupNeedC,
    scratch: Scratch,
    acc: Vec<Acc>,
    keys: VectorBatch,
    values: VectorBatch,
}
/// The tests that a group of one column has to pass.
#[derive(Copy, Clone)]
struct GroupTests<'s> {
    preds: &'s [Pred],
    leaf: c_int,
    cell_keep: &'s [bool],
}
impl GroupTests<'_> {
    fn keeps(&self, h: &Groups<'_>, group: usize) -> Result<bool, SiftError> {
        if h.grain > 0 {
            return Ok(self.cell_keep.get(group).copied().unwrap_or(false));
        }
        for pred in self.preds.iter().filter(|p| p.leaf == self.leaf) {
            if !pred.passes(h, group)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
struct KeyedFold<'s, 'a> {
    h: &'s Groups<'a>,
    tests: Option<GroupTests<'s>>,
    keyed: bool,
    cal_key: Option<&'s mut CalendarKey>,
    keys: &'s mut VectorBatch,
    group: GroupTable,
}
impl GroupFold for KeyedFold<'_, '_> {
    fn keeps(&self, group: usize) -> Result<bool, SiftError> {
        self.tests.map_or(Ok(true), |tests| tests.keeps(self.h, group))
    }
    fn put(&mut self, group: usize, row: usize) -> Result<(), SiftError> {
        if !self.keyed {
            return Ok(());
        }
        match &mut self.cal_key {
            Some(cal_key) => cal_key.put(self.h, group, row),
            None => self.keys.put(row, (!self.h.is_null(group)).then(|| self.h.value(group))),
        }
        Ok(())
    }
    fn flush(&mut self, states: &[Acc], n: usize) -> Result<(), SiftError> {
        if !self.keyed {
            return self.group.merge(&mut [], states, n);
        }
        let key = match &mut self.cal_key {
            Some(cal_key) => cal_key.column(n)?,
            None => self.keys.column(n, !self.h.has_null),
        };
        self.group.merge(&mut [key], states, n)?;
        self.keys.clear();
        Ok(())
    }
}
impl CubeState {
    fn tests(&self) -> GroupTests<'_> {
        GroupTests { preds: &self.preds, leaf: self.hist_leaf, cell_keep: &self.cell_keep }
    }
    fn unit_verdict(&mut self, unit: &UnitReader<'_>) -> Result<(c_int, c_int, bool), SiftError> {
        let (verdict, except, alone, by_group) = with_unit_verdicts(&self.preds, unit, |tests, verdict| {
            eval_cube_unit_verdict(tests, self.hist_leaf, verdict)
        })?;
        self.by_group = by_group;
        Ok((verdict, except, alone))
    }
    fn unit_acc(&self, unit: &UnitReader<'_>, aggregate: &CubeAggregate) -> Result<Option<Acc>, SiftError> {
        let nrow = i64::from(unit.nrow());
        if aggregate.is(SAGG_COUNT_STAR) {
            return Ok(Some(Acc { n: nrow, ..Acc::default() }));
        }
        if aggregate.is(SAGG_COUNT_DISTINCT) {
            return Ok(Some(Acc::default()));
        }
        if aggregate.sketch {
            return unit.sketch(aggregate.leaf, &self.scratch);
        }
        Ok(unit.aggregate(aggregate.leaf)?.and_then(|zone| aggregate.of_unit(&zone, nrow)))
    }
    /// The groups of a distinct aggregate, when the unit keeps them with the texts that they need.
    fn distinct_groups<'a>(&self, unit: &UnitReader<'a>, aggregate: usize) -> Result<Option<Groups<'a>>, SiftError> {
        let aggregate = &self.aggs[aggregate];
        let groups = unit.groups(aggregate.leaf, &SiftSrcRollupNeedC::default())?;
        Ok(groups.filter(|h| !aggregate.is_text || h.dict.is_some()))
    }
    fn fold_distinct(&mut self, unit: &UnitReader<'_>, merge: bool) -> Result<bool, SiftError> {
        for j in 0..self.aggs.len() {
            let aggregate = &self.aggs[j];
            if !aggregate.is(SAGG_COUNT_DISTINCT) {
                continue;
            }
            let (leaf, text) = (aggregate.leaf, aggregate.is_text);
            if let Some(h) = unit.groups(leaf, &SiftSrcRollupNeedC::default())? {
                if text && h.dict.is_none() {
                    return Ok(false);
                }
                if merge {
                    merge_group_values(self.group, j, &h, text, &mut self.values, |_| Ok(true))?;
                }
                continue;
            }
            if text {
                return Ok(false);
            }
            let Some(presence) = unit.presence(leaf)? else { return Ok(false) };
            if merge {
                merge_presence(self.group, j, &presence, &mut self.values)?;
            }
        }
        Ok(true)
    }
    fn fold_global(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        if self.by_group {
            return self.fold_global_by_group(unit);
        }
        for j in 0..self.aggs.len() {
            let Some(acc) = self.unit_acc(unit, &self.aggs[j])? else { return Ok(false) };
            self.acc[j] = acc;
        }
        if !self.fold_distinct(unit, false)? {
            return Ok(false);
        }
        self.group.merge(&mut [], &self.acc, 1)?;
        self.fold_distinct(unit, true)
    }
    /// A query without keys whose tests are on the column that it counts the values of.
    fn fold_global_by_group(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        if !self.one_dist {
            return Ok(false);
        }
        let Some(h) = self.distinct_groups(unit, self.dist_agg)?.filter(|h| !h.count.is_empty()) else {
            return Ok(false);
        };
        let mut kept = vec![false; h.count.len()];
        for (group, keep) in kept.iter_mut().enumerate() {
            *keep = self.tests().keeps(&h, group)?;
        }
        let rows = h.count.iter().zip(&kept).filter(|&(_, &keep)| keep).map(|(&count, _)| i64::from(count)).sum();
        for (aggregate, acc) in self.aggs.iter().zip(&mut self.acc) {
            if !aggregate.is(SAGG_COUNT_STAR) && !aggregate.is(SAGG_COUNT_DISTINCT) {
                return Ok(false);
            }
            *acc = Acc { n: if aggregate.is(SAGG_COUNT_STAR) { rows } else { 0 }, ..Acc::default() };
        }
        self.group.merge(&mut [], &self.acc, 1)?;
        for (j, aggregate) in self.aggs.iter().enumerate().filter(|(_, a)| a.is(SAGG_COUNT_DISTINCT)) {
            merge_group_values(self.group, j, &h, aggregate.is_text, &mut self.values, |group| Ok(kept[group]))?;
        }
        Ok(true)
    }
    fn bind_measures(&mut self, h: &Groups<'_>) -> bool {
        let metas: Vec<CubeAggMeta> = self.aggs.iter().map(CubeAggregate::meta).collect();
        let leaves: Vec<c_int> = h.measures.iter().map(|m| m.leaf).collect();
        let sums: Vec<bool> = h.measures.iter().map(|m| m.sum.is_some()).collect();
        let float_sums: Vec<bool> = h.measures.iter().map(|m| m.sumf.is_some()).collect();
        let extremes: Vec<bool> = h.measures.iter().map(|m| m.min.is_some() && m.max.is_some()).collect();
        let slots =
            cube_bind_hist_slots(&metas, self.key_leaf[0], self.hist_leaf, &leaves, &sums, &float_sums, &extremes);
        let Some(slots) = slots else { return false };
        for (aggregate, slot) in self.aggs.iter_mut().zip(slots) {
            aggregate.slot = slot;
        }
        true
    }
    fn fold_keyed(&mut self, h: &Groups<'_>) -> Result<bool, SiftError> {
        if (self.hist_text && h.dict.is_none()) || !self.bind_measures(h) {
            return Ok(false);
        }
        self.keys.start(self.key_text[0]);
        let tests = GroupTests { preds: &self.preds, leaf: self.hist_leaf, cell_keep: &self.cell_keep };
        let tests = self.by_group.then_some(tests);
        let mut fold = KeyedFold {
            h,
            tests,
            keyed: self.nkeys > 0,
            cal_key: self.cal_key.as_mut(),
            keys: &mut self.keys,
            group: self.group,
        };
        if !fold_groups(&self.aggs, h, &mut self.acc, &mut fold)? {
            return Ok(false);
        }
        for (j, _) in self.aggs.iter().enumerate().filter(|(_, a)| a.is(SAGG_COUNT_DISTINCT)) {
            merge_group_values(self.group, j, h, self.key_text[0], &mut self.values, |group| {
                tests.map_or(Ok(true), |tests| tests.keeps(h, group))
            })?;
        }
        Ok(true)
    }
    pub(super) fn fold_segment(&mut self, h: &Groups<'_>) -> Result<bool, SiftError> {
        if !self.group.takes_cells() {
            return Ok(false);
        }
        self.by_group = !self.preds.is_empty();
        self.fold_keyed(h)
    }
    fn fold_hist(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        if let Some(h) = unit.groups(self.hist_leaf, &self.need)? {
            return self.fold_keyed(&h);
        }
        if self.cal_type == 0 {
            return Ok(false);
        }
        let Some(h) = unit.groups(SIFT_SRC_CAL + self.hist_leaf, &self.need)? else { return Ok(false) };
        let fits = self.cal_key.as_ref().map_or(self.nkeys == 0 || h.grain == SIFT_CAL_DAY, |cal_key| cal_key.fits(&h));
        if !fits || !keep_cells(&h, &self.preds, self.hist_leaf, self.cal_type, &mut self.cell_keep)? {
            return Ok(false);
        }
        self.fold_keyed(&h)
    }
    fn fold_rollup(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        let Some(rollup) = self.rollup.as_mut() else { return Ok(false) };
        let Some(r) = rollup.read(unit, &self.preds)? else { return Ok(false) };
        let h = r.groups();
        if !self.bind_measures(&h) {
            return Ok(false);
        }
        let Some(rollup) = self.rollup.as_mut() else { return Ok(false) };
        fold_groups(&self.aggs, &h, &mut self.acc, &mut rollup.fold(&r, &self.preds, self.group))
    }
    fn fold_unit(&mut self, unit: &UnitReader<'_>, live: &UnitReader<'_>) -> Result<bool, SiftError> {
        self.scratch.reset()?;
        for pred in &self.preds[self.nprune.min(self.preds.len())..] {
            let zone = live.aggregate(pred.leaf)?;
            if !zone.is_some_and(|z| z.nvals == i64::from(live.nrow()) && !z.overflow) {
                return Ok(false);
            }
        }
        let (verdict, except, alone) = self.unit_verdict(live)?;
        let summaries = u64::from(unit.summaries().max(1));
        if verdict == SF1V_NONE {
            self.stats.add(|s| s.grans_pruned_zone += summaries);
            return Ok(true);
        }
        let mut left_out = false;
        let done = if self.nkeys > 1 {
            self.fold_rollup(live)?
        } else if verdict == SF1V_SOME {
            let mut done = self.fold_rollup(live)?;
            if !done && alone && self.dist_leaf < 0 && except >= 0 && live.leave_out(except)? {
                done = self.fold_hist(live)?;
                live.leave_out(-1)?;
                left_out = done;
            }
            done
        } else {
            let first = if self.nkeys == 0 && !self.filtered && (self.dist_leaf >= 0 || !self.by_group) {
                self.fold_global(live)?
            } else {
                self.fold_hist(live)?
            };
            first || self.fold_rollup(live)?
        };
        if done {
            self.stats.add(|s| {
                s.grans_preagg += summaries;
                s.grans_preagg_super += u64::from(unit.summaries() > 0);
                s.grans_preagg_delta += u64::from(live.nrow() < unit.nrow());
                s.grans_preagg_net += u64::from(left_out);
            });
        }
        Ok(done)
    }
    pub(super) fn offer(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        if self.group.takes_cells() {
            let rows = unit.rows()?;
            if rows >= 0 && self.fold_unit(unit, &unit.with_rows(rows))? {
                return Ok(true);
            }
        }
        if could_leave_out(&self.preds, unit)? {
            self.stats.add(|s| s.grans_except_read += 1);
        }
        Ok(false)
    }
}
/// The measures that the aggregates need for each group, or none when there are too many.
fn needed_measures(aggs: &[CubeAggregate], key_leaf: c_int) -> Option<SiftSrcRollupNeedC> {
    let mut need = SiftSrcRollupNeedC::default();
    for g in aggs.iter().filter(|g| !g.sketch && !g.is(SAGG_COUNT_DISTINCT) && g.leaf >= 0 && g.leaf != key_leaf) {
        let used = need.nmeas as usize;
        let m = need.meas[..used].iter().position(|x| x.leaf == g.leaf).unwrap_or(used);
        let slot = need.meas.get_mut(m)?;
        slot.leaf = g.leaf;
        slot.sums |= g.is(SAGG_SUM) || g.is(SAGG_AVG);
        slot.minmax |= g.is(SAGG_MIN) || g.is(SAGG_MAX) || g.linear.is_some();
        need.nmeas = need.nmeas.max((m + 1) as c_int);
    }
    Some(need)
}
/// # Safety
/// `a` and `scan` are the live arguments of a scan, and `cx` lives as long as the sink is used.
pub(crate) unsafe fn sift_rs_f1_cube_begin(
    a: &crate::engine::pg::cal_key::SiftSrcFoldArgsC,
    scan: *const crate::abi::ws::SiftF1ScanC,
    cx: Option<&HostMemCtx>,
) -> Result<*mut SiftF1UnitSinkC, SiftError> {
    unsafe {
        let Some(CubeBinding { offer, group, stats, cal_key, key_leaf, key_text, distinct, aggs, preds, nprune }) =
            bind_cube(a, scan.as_ref(), McxtRef::from_raw(cx.map_or(::core::ptr::null_mut(), |r| r.as_ptr())))?
        else {
            return Ok(ptr::null_mut());
        };
        let nkeys = key_leaf.iter().filter(|&&leaf| leaf >= 0).count();
        let filtered = aggs.iter().any(|g| !g.filter.is_empty());
        let Some(need) = needed_measures(&aggs, key_leaf[0]) else { return Ok(ptr::null_mut()) };
        let (dist_leaf, dist_agg, one_dist) = distinct.map_or((-1, 0, false), |d| (d.leaf, d.aggregate, d.only_leaf));
        let hist_leaf = if nkeys > 0 {
            key_leaf[0]
        } else if dist_leaf >= 0 {
            dist_leaf
        } else if filtered {
            aggs.iter().find_map(|g| g.filter.first()).map_or(-1, |p| p.leaf)
        } else {
            let tested = preds.iter().find(|p| p.kind != F1P_NULL && p.kind != F1P_NOTNULL);
            tested.or_else(|| preds.first()).map_or(-1, |p| p.leaf)
        };
        let (typid, hist_text) = if hist_leaf >= 0 { leaf_type(a, hist_leaf)? } else { (0, false) };
        let calendar = hist_leaf >= 0
            && hist_leaf < SIFT_SRC_CAL
            && dist_leaf < 0
            && !filtered
            && (cal_key.is_some()
                || typid == DATEOID && (nkeys > 0 || !preds.is_empty())
                || nkeys == 0 && !preds.is_empty() && (typid == TIMESTAMPOID || typid == TIMESTAMPTZOID));
        let (cal_type, cell_keep) =
            if calendar { (typid, vec![false; SIFT_PAGG_CAL_GROUPS as usize + 1]) } else { (0, Vec::new()) };
        let aggregates_key = aggs.iter().any(|g| key_leaf[..nkeys].contains(&g.leaf));
        let rollup = if !filtered && dist_leaf < 0 && cal_key.is_none() && !aggregates_key {
            RollupState::open(&key_leaf[..nkeys], &key_text[..nkeys], &preds, &need)
        } else {
            None
        };
        let filters_fit = !(filtered && nkeys == 0 && dist_leaf >= 0)
            && aggs.iter().flat_map(|g| &g.filter).all(|p| p.leaf == hist_leaf);
        if !filters_fit || (nkeys >= 2 && rollup.is_none()) {
            return Ok(ptr::null_mut());
        }
        let state = CubeState {
            sink: SiftF1UnitSinkC { offer: Some(offer), arg: ptr::null_mut() },
            group,
            stats,
            nkeys,
            key_leaf,
            key_text,
            cal_key,
            rollup,
            dist_leaf,
            dist_agg,
            one_dist,
            hist_leaf,
            hist_text,
            by_group: false,
            filtered,
            cal_type,
            cell_keep,
            acc: vec![Acc::default(); SIFT_VEC_LEN * aggs.len().max(1)],
            aggs,
            preds,
            nprune,
            need,
            scratch: Scratch::new(
                match cx {
                    Some(r) => r.as_ptr(),
                    None => ::core::ptr::null_mut(),
                },
                c"sift f1 cube sketches",
            )?,
            keys: VectorBatch::new(),
            values: VectorBatch::new(),
        };
        let raw = register_box(cx, state)?;
        (*raw).sink.arg = raw.cast();
        Ok(&raw mut (*raw).sink)
    }
}
/// The state behind the sink that `sift_rs_f1_cube_begin` made.
///
/// # Safety
/// `sink` is such a sink, and nobody else holds a reference to its state.
pub(crate) unsafe fn cube_of<'a>(sink: *const SiftF1UnitSinkC) -> &'a mut CubeState {
    unsafe { &mut *(*sink).arg.cast::<CubeState>() }
}
impl CubeState {
    pub(crate) fn set_group(&mut self, group: GroupTable) {
        self.group = group;
    }
    pub(crate) fn segment_leaf(&self) -> c_int {
        let tested: Vec<c_int> = self.preds.iter().map(|p| p.leaf).collect();
        let keys = self.nkeys as c_int;
        cube_seg_leaf_select(self.hist_leaf, self.hist_text, keys, self.cal_key.is_some(), self.dist_leaf, &tested)
    }
}
/// # Safety
/// `arg` is the state of a live cube sink.
pub(crate) unsafe fn sift_rs_f1_cube_offer(arg: *mut c_void, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
    unsafe { &mut *arg.cast::<CubeState>() }.offer(unit)
}
