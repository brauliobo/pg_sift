use crate::engine::cube_abi::*;
use crate::engine::cube_orch::{CubeState, cube_of};
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::cube::bind_dict_count;
use crate::engine::preagg_orch::GroupFold;
use crate::engine::pred::{Pred, rollup_passes};
use crate::engine::stored::{
    GroupTable, Groups, Presence, Rollup, ScanStats, SegmentId, UnitReader, Value, VectorBatch,
};
use crate::execution_kernels::agg_abi::CSiftAggPipe;
use crate::pagg::reader_preagg::SiftSrcPreaggC;
use crate::root::scan_sample_exports::{SiftRollupCoverDescC, sift_rs_eng_rollup_covers};
use core::ffi::c_int;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::col::SIFT_COL_CMP_CONTAINS;
use sift_abi::{HostMemCtx, HostRel};
use sift_f1_col::engine::preagg_eval::{expand_presence_chunks, rollup_collect_dims, rollup_map_dims};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[derive(Copy, Clone)]
pub(super) enum GroupRef {
    Direct(GroupTable),
    /// The group table that a pipe has at the time of a merge.
    Pipe(*const CSiftAggPipe),
}
impl GroupRef {
    pub(super) fn get(self) -> GroupTable {
        match self {
            Self::Direct(group) => group,
            Self::Pipe(pipe) => unsafe { GroupTable::new((*pipe).group) },
        }
    }
}
/// Answers a whole segment at its first unit with one count, and passes on what it cannot count.
pub(super) struct SegCountState {
    next: *const SiftF1UnitSinkC,
    group: GroupRef,
    stats: ScanStats,
    counted: Vec<SegmentId>,
    read: Vec<SegmentId>,
}
impl SegCountState {
    /// # Safety
    /// `next` is null or a sink, and the pipe of `group` a pipe, that outlives the value.
    pub(super) const unsafe fn new(next: *const SiftF1UnitSinkC, group: GroupRef, stats: ScanStats) -> Self {
        Self { next, group, stats, counted: Vec::new(), read: Vec::new() }
    }
    pub(super) fn offer(
        &mut self,
        unit: &UnitReader<'_>,
        count: impl FnOnce() -> Result<Option<u64>, SiftError>,
    ) -> Result<bool, SiftError> {
        let group = self.group.get();
        let segment = unit.segment()?.filter(|segment| !self.read.contains(segment) && group.takes_cells());
        let Some(segment) = segment else { return unsafe { unit.offer_to(self.next) } };
        if !self.counted.contains(&segment) {
            let Some(rows) = count()? else {
                self.read.push(segment);
                return unsafe { unit.offer_to(self.next) };
            };
            self.counted.push(segment);
            group.merge(&mut [], &[Acc { n: rows as i64, ..Acc::default() }], 1)?;
        }
        self.stats.add(|s| s.grans_preagg += 1);
        Ok(true)
    }
}
/// The rollup that has the keys and the tested columns of a query, and where they are in it.
pub(super) struct RollupState {
    need: SiftSrcRollupNeedC,
    key: Vec<c_int>,
    key_text: Vec<bool>,
    key_dims: Vec<c_int>,
    pred_dims: Vec<c_int>,
    keys: Vec<VectorBatch>,
}
impl RollupState {
    pub(super) fn open(key: &[c_int], key_text: &[bool], preds: &[Pred], need: &SiftSrcRollupNeedC) -> Option<Self> {
        let tested: Vec<c_int> = preds.iter().map(|p| p.leaf).collect();
        let dims = rollup_collect_dims(key, &tested, SIFT_SRC_MAX_RDIMS)?;
        let mut need = SiftSrcRollupNeedC { ndims: dims.len() as c_int, ..*need };
        need.dim[..dims.len()].copy_from_slice(&dims);
        Some(Self {
            need,
            key: key.to_vec(),
            key_text: key_text.to_vec(),
            key_dims: Vec::new(),
            pred_dims: Vec::new(),
            keys: key.iter().map(|_| VectorBatch::new()).collect(),
        })
    }
    pub(super) fn read<'a>(&mut self, unit: &UnitReader<'a>, preds: &[Pred]) -> Result<Option<Rollup<'a>>, SiftError> {
        let Some(rollup) = unit.rollup(-1, Some(&self.need))? else { return Ok(None) };
        let leaves: Vec<c_int> = rollup.dims.iter().map(|dim| dim.leaf).collect();
        let texts: Vec<bool> = rollup.dims.iter().map(|dim| dim.dict.is_some()).collect();
        let tested: Vec<c_int> = preds.iter().map(|p| p.leaf).collect();
        let Some(dims) = rollup_map_dims(&leaves, &texts, &self.key, &self.key_text, &tested) else {
            return Ok(None);
        };
        (self.key_dims, self.pred_dims) = dims;
        Ok(Some(rollup))
    }
    pub(super) fn fold<'s, 'a>(
        &'s mut self,
        rollup: &'s Rollup<'a>,
        preds: &'s [Pred],
        group: GroupTable,
    ) -> RollupFold<'s, 'a> {
        for (keys, &text) in self.keys.iter_mut().zip(&self.key_text) {
            keys.start(text);
        }
        RollupFold { rollup, preds, state: self, group }
    }
}
pub(super) struct RollupFold<'s, 'a> {
    rollup: &'s Rollup<'a>,
    preds: &'s [Pred],
    state: &'s mut RollupState,
    group: GroupTable,
}
impl GroupFold for RollupFold<'_, '_> {
    fn keeps(&self, tuple: usize) -> Result<bool, SiftError> {
        rollup_passes(self.preds, &self.state.pred_dims, self.rollup, tuple)
    }
    fn put(&mut self, tuple: usize, row: usize) -> Result<(), SiftError> {
        for (keys, &dim) in self.state.keys.iter_mut().zip(&self.state.key_dims) {
            let dim = &self.rollup.dims[dim as usize];
            let value = dim
                .code(tuple)
                .map(|code| dim.dict.as_ref().map_or(Value::Int(code), |dict| Value::Text(dict.text(code))));
            keys.put(row, value);
        }
        Ok(())
    }
    fn flush(&mut self, states: &[Acc], n: usize) -> Result<(), SiftError> {
        let mut columns: Vec<_> = self.state.keys.iter_mut().map(|keys| keys.column(n, false)).collect();
        self.group.merge(&mut columns, states, n)?;
        self.state.keys.iter_mut().for_each(VectorBatch::clear);
        Ok(())
    }
}
/// Merges the values of the groups that `keeps` lets through into a distinct aggregate.
pub(super) fn merge_group_values(
    table: GroupTable,
    aggregate: usize,
    h: &Groups<'_>,
    text: bool,
    values: &mut VectorBatch,
    keeps: impl Fn(usize) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    values.start(text);
    let mut n = 0;
    for (group, &count) in h.count.iter().enumerate() {
        if count == 0 || h.is_null(group) || !keeps(group)? {
            continue;
        }
        values.put(n, Some(h.value(group)));
        n += 1;
        if n == SIFT_VEC_LEN {
            table.merge_distinct(aggregate, values.column(n, true), n)?;
            n = 0;
        }
    }
    if n > 0 {
        table.merge_distinct(aggregate, values.column(n, true), n)?;
    }
    Ok(())
}
pub(super) fn merge_presence(
    table: GroupTable,
    aggregate: usize,
    presence: &Presence<'_>,
    values: &mut VectorBatch,
) -> Result<(), SiftError> {
    values.start(false);
    let (keys, words, mut merged) = (presence.keys, presence.words, Ok(()));
    expand_presence_chunks(keys, presence.first_word, words, words.len() as u64 / 8, SIFT_VEC_LEN, |chunk| {
        if merged.is_ok() {
            values.put_ints(chunk);
            merged = table.merge_distinct(aggregate, values.column(chunk.len(), true), chunk.len());
        }
    });
    merged
}
/// Answers a segment from its table of keys, and gives the units of the others to the cube sink.
struct KtabState {
    sink: SiftF1UnitSinkC,
    cube: *mut CubeState,
    stats: ScanStats,
    leaf: c_int,
    answered: Vec<SegmentId>,
    read: Vec<SegmentId>,
}
impl KtabState {
    fn offer(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        let cube = unsafe { &mut *self.cube };
        let Some(segment) = unit.segment()?.filter(|segment| !self.read.contains(segment)) else {
            return cube.offer(unit);
        };
        if !self.answered.contains(&segment) {
            let answered = match unit.segment_groups(self.leaf)? {
                Some(groups) => cube.fold_segment(&groups)?,
                None => false,
            };
            if !answered {
                self.read.push(segment);
                return cube.offer(unit);
            }
            self.answered.push(segment);
        }
        self.stats.add(|s| s.grans_preagg += 1);
        Ok(true)
    }
}
struct DictCountState {
    sink: SiftF1UnitSinkC,
    seg: SegCountState,
    leaf: c_int,
    op: c_int,
    text: Vec<u8>,
}
/// # Safety
/// `cube` is null or the sink of a cube that lives as long as `cx`, with nobody else holding a reference to its state.
pub(crate) unsafe fn sift_rs_f1_ktab_begin(
    stats: ScanStats,
    cx: &HostMemCtx,
    cube: *mut SiftF1UnitSinkC,
    has_segment_groups: bool,
    offer: UnitOffer,
) -> Result<*mut SiftF1UnitSinkC, SiftError> {
    unsafe {
        if cube.is_null() || !has_segment_groups {
            return Ok(cube);
        }
        let state = cube_of(cube);
        let leaf = state.segment_leaf();
        if leaf < 0 {
            return Ok(cube);
        }
        let raw = register_box(
            Some(cx),
            KtabState {
                sink: SiftF1UnitSinkC { offer: Some(offer), arg: ptr::null_mut() },
                cube: state,
                stats,
                leaf,
                answered: Vec::new(),
                read: Vec::new(),
            },
        )?;
        (*raw).sink.arg = raw.cast();
        Ok(&raw mut (*raw).sink)
    }
}
/// # Safety
/// `arg` is the state of a live sink of `sift_rs_f1_ktab_begin`.
pub(crate) unsafe fn sift_rs_f1_ktab_offer(
    arg: *mut core::ffi::c_void,
    unit: &UnitReader<'_>,
) -> Result<bool, SiftError> {
    unsafe { &mut *arg.cast::<KtabState>() }.offer(unit)
}
/// # Safety
/// `a` and `scan` are the live arguments of a scan; `cx` and `next` live as long as the sink is used.
pub(crate) unsafe fn sift_rs_f1_dict_count_begin(
    a: &SiftSrcFoldArgsC,
    scan: *const crate::abi::ws::SiftF1ScanC,
    cx: &HostMemCtx,
    next: *mut SiftF1UnitSinkC,
) -> Result<*mut SiftF1UnitSinkC, SiftError> {
    unsafe {
        let bound = bind_dict_count(a, scan.as_ref(), McxtRef::from_raw(cx.as_ptr()))?
            .filter(|bound| bound.test.op != SIFT_COL_CMP_CONTAINS as c_int);
        let Some(bound) = bound else { return Ok(next) };
        let raw = register_box(
            Some(cx),
            DictCountState {
                sink: SiftF1UnitSinkC { offer: Some(bound.offer), arg: ptr::null_mut() },
                seg: SegCountState::new(next, GroupRef::Direct(bound.group), bound.stats),
                leaf: bound.test.leaf,
                op: bound.test.op,
                text: bound.test.text,
            },
        )?;
        (*raw).sink.arg = raw.cast();
        Ok(&raw mut (*raw).sink)
    }
}
/// # Safety
/// `arg` is the state of a live sink of `sift_rs_f1_dict_count_begin`.
pub(crate) unsafe fn sift_rs_f1_dc_offer(
    arg: *mut core::ffi::c_void,
    unit: &UnitReader<'_>,
) -> Result<bool, SiftError> {
    let DictCountState { seg, leaf, op, text, .. } = unsafe { &mut *arg.cast::<DictCountState>() };
    seg.offer(unit, || unit.segment_count(*leaf, *op, text))
}
/// The share of the units that the rollups of an index answer for this cube.
///
/// # Safety
/// `index` is an open Format 1 index.
pub(crate) unsafe fn rollup_coverage(
    cube: &CubeState,
    stored: &SiftSrcPreaggC,
    index: &HostRel,
) -> Result<f64, SiftError> {
    let needs_rollup = cube.nkeys > 1 || cube.preds.iter().any(|p| p.leaf != cube.hist_leaf);
    if !needs_rollup || cube.rollup.is_none() {
        return Ok(0.0);
    }
    let rollups: Vec<_> = stored.rollup[..stored.nrollups.max(0) as usize]
        .iter()
        .map(|r| SiftRollupCoverDescC {
            list: r.list,
            ndims: r.ndims,
            dims: r.dim.as_ptr(),
            nmeas: r.nmeas,
            meas: r.meas.as_ptr(),
        })
        .collect();
    let needed = &cube.need.meas[..cube.need.nmeas.max(0) as usize];
    let leaves: Vec<c_int> = needed.iter().map(|m| m.leaf).collect();
    let extremes: Vec<bool> = needed.iter().map(|m| m.minmax).collect();
    let mut columns = cube.key_leaf[..cube.nkeys].to_vec();
    columns.extend(cube.preds.iter().map(|p| p.leaf));
    if !unsafe { sift_rs_eng_rollup_covers(&rollups, cube.need.all, &leaves, &extremes, &columns) } {
        return Ok(0.0);
    }
    crate::engine::pg::cube_rd::rows_per_unit_share(index)
}
