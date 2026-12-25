//! Pollable `SiftWindowEngine` (`src/agg/window.c`, `src/agg/win/{runner,frame,func,partsort,spill,datebin}.c`).
//!
//! Streaming partition-by-partition window function engine supporting:
//! - Ranking: `ROW_NUMBER`, `RANK`, `DENSE_RANK`, `NTILE`, `PERCENT_RANK`, `CUME_DIST`
//! - Navigation: `LAG`, `LEAD`, `FIRST_VALUE`, `LAST_VALUE`, `NTH_VALUE`
//! - Rolling frames: `ROWS`, `RANGE`, `GROUPS` with `UNBOUNDED`/`OFFSET`/`CURRENT ROW` bounds
//!   and `EXCLUDE CURRENT ROW` / `GROUP` / `TIES`
//! - Aggregates: `COUNT(*)`, `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` + per-function `FILTER`
//! - Modes: `Window`, `DistinctFirst`, `DistinctLast`
//! - Top-K run condition early partition stop (`ROW_NUMBER`/`RANK`/`DENSE_RANK <= K`)
//! - Optional `partsort` + spill (`PartSort`), optional `date_bin` key derivation.

pub mod carry;
pub mod datebin;
pub mod frame_math;
pub mod partsort;
pub mod plan_helpers;
pub mod regroup;
pub mod spill_codec;

use core::cmp::Ordering;

use sift_agg_group::{GroupRow, GroupVal};
use sift_host::{Host, SiftError, check_interrupts};
use sift_vec::{FilterClause, VEC_LEN};

use crate::explain::ExplainReport;
use crate::stats::ScanStats;
use crate::step::{ChildId, EmitBatch, PollEngine, StepAction, TupleBatch};
use crate::win::datebin::DateBin;
use crate::win::partsort::{PartSort, WinSortKey, cmp_row_by_keys, rows_same_keys};

/// Window execution mode (`SiftWinMode`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WinMode {
    #[default]
    Window = 0,
    DistinctFirst = 1,
    DistinctLast = 2,
}

/// Window function kind (`SiftWinFuncKind`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum WinFuncKind {
    RowNumber,
    Rank,
    DenseRank,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
    Ntile,
    PercentRank,
    CumeDist,
    CountStar,
    Count,
    Sum,
    Avg,
    Min,
    Max,
}

/// Frame unit mode (`SiftWinFrameMode`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WinFrameMode {
    #[default]
    Range = 0,
    Rows = 1,
    Groups = 2,
}

/// Frame endpoint kind (`SiftWinBoundKind`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WinBoundKind {
    #[default]
    UnboundedPreceding = 0,
    OffsetPreceding = 1,
    CurrentRow = 2,
    OffsetFollowing = 3,
    UnboundedFollowing = 4,
}

/// Frame exclusion clause (`SiftWinExcludeKind`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WinExcludeKind {
    #[default]
    None = 0,
    CurrentRow = 1,
    Group = 2,
    Ties = 3,
}

/// Window frame specification (`SiftWinFrame`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WinFrame {
    pub mode: WinFrameMode,
    pub start_kind: WinBoundKind,
    pub end_kind: WinBoundKind,
    pub exclude: WinExcludeKind,
    pub start_off: i64,
    pub end_off: i64,
}

impl Default for WinFrame {
    fn default() -> Self {
        Self {
            mode: WinFrameMode::Range,
            start_kind: WinBoundKind::UnboundedPreceding,
            end_kind: WinBoundKind::CurrentRow,
            exclude: WinExcludeKind::None,
            start_off: 0,
            end_off: 0,
        }
    }
}

/// Specification of one window function call.
#[derive(Clone, Debug)]
pub struct WinFuncSpec {
    pub kind: WinFuncKind,
    pub arg_col: Option<usize>,
    pub offset: usize,
    pub default_val: GroupVal,
    pub nth: usize,
    pub frame: WinFrame,
    pub filter: Option<FilterClause>,
}

impl WinFuncSpec {
    pub fn rank_fn(kind: WinFuncKind) -> Self {
        Self {
            kind,
            arg_col: None,
            offset: 1,
            default_val: GroupVal::Null,
            nth: 1,
            frame: WinFrame::default(),
            filter: None,
        }
    }

    pub fn agg(kind: WinFuncKind, arg_col: Option<usize>, frame: WinFrame) -> Self {
        Self {
            kind,
            arg_col,
            offset: 1,
            default_val: GroupVal::Null,
            nth: 1,
            frame,
            filter: None,
        }
    }

    pub fn lag(arg_col: usize, offset: usize, default_val: GroupVal) -> Self {
        Self {
            kind: WinFuncKind::Lag,
            arg_col: Some(arg_col),
            offset,
            default_val,
            nth: 1,
            frame: WinFrame::default(),
            filter: None,
        }
    }

    pub fn lead(arg_col: usize, offset: usize, default_val: GroupVal) -> Self {
        Self {
            kind: WinFuncKind::Lead,
            arg_col: Some(arg_col),
            offset,
            default_val,
            nth: 1,
            frame: WinFrame::default(),
            filter: None,
        }
    }
}

/// Optional Top-K run condition (`WHERE rn <= K` over `ROW_NUMBER`/`RANK`/`DENSE_RANK`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WinTopKCond {
    pub func_idx: usize,
    pub k: i64,
}

/// Plan specification for [`SiftWindowEngine`].
#[derive(Clone, Debug)]
pub struct SiftWindowSpec {
    pub child_id: ChildId,
    pub mode: WinMode,
    pub part_cols: Vec<usize>,
    pub order_keys: Vec<WinSortKey>,
    pub funcs: Vec<WinFuncSpec>,
    pub topk: Option<WinTopKCond>,
    /// When `true`, input is only grouped/sorted by `part_cols` (or unsorted if `regroup`),
    /// so each partition is sorted by `order_keys` via [`PartSort`].
    pub partsort: bool,
    /// When `true`, input is not even ordered by `part_cols` and is grouped into partitions first.
    pub regroup: bool,
    pub sort_budget_bytes: usize,
    /// Optional `(input_ts_col, DateBin)` derived column appended to every row before partitioning.
    pub date_bin_col: Option<(usize, DateBin)>,
    pub offset: usize,
    pub limit: Option<usize>,
    pub emit_chunk_rows: usize,
}

impl SiftWindowSpec {
    pub fn streaming(
        child_id: ChildId,
        part_cols: Vec<usize>,
        order_keys: Vec<WinSortKey>,
        funcs: Vec<WinFuncSpec>,
    ) -> Self {
        Self {
            child_id,
            mode: WinMode::Window,
            part_cols,
            order_keys,
            funcs,
            topk: None,
            partsort: false,
            regroup: false,
            sort_budget_bytes: 4 * 1024 * 1024,
            date_bin_col: None,
            offset: 0,
            limit: None,
            emit_chunk_rows: VEC_LEN,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WinPhase {
    Streaming,
    DrainingFinal,
    Done,
}

/// Pollable streaming partition-by-partition window execution engine (`Sift Window`).
#[derive(Debug)]
pub struct SiftWindowEngine {
    spec: SiftWindowSpec,
    phase: WinPhase,
    current_part: Vec<Vec<GroupVal>>,
    regroup_buf: Option<PartSort>,
    pending_batch: Option<TupleBatch>,
    ready_out: Vec<GroupRow>,
    out_cursor: usize,
    total_skipped: usize,
    total_emitted: usize,
    seq: u64,
    stats: ScanStats,
    pub spilled_runs: u32,
}

impl SiftWindowEngine {
    pub fn new(spec: SiftWindowSpec) -> Self {
        let regroup_buf = if spec.regroup {
            let mut all_keys: Vec<WinSortKey> =
                spec.part_cols.iter().map(|&c| WinSortKey::asc(c)).collect();
            all_keys.extend(spec.order_keys.iter().copied());
            Some(PartSort::new(all_keys, spec.sort_budget_bytes))
        } else {
            None
        };
        Self {
            spec,
            phase: WinPhase::Streaming,
            current_part: Vec::new(),
            regroup_buf,
            pending_batch: None,
            ready_out: Vec::new(),
            out_cursor: 0,
            total_skipped: 0,
            total_emitted: 0,
            seq: 0,
            stats: ScanStats::default(),
            spilled_runs: 0,
        }
    }

    #[inline]
    pub const fn stats(&self) -> &ScanStats {
        &self.stats
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift Window");
        r.prop("Mode", format!("{:?}", self.spec.mode));
        if self.spec.partsort {
            r.prop("PartSort", "true");
        }
        if self.spec.regroup {
            r.prop("Regroup", "true");
        }
        r.prop_u64_nonzero("Spilled Sort Runs", u64::from(self.spilled_runs));
        r.add_scan_stats(&self.stats, analyze);
        r
    }

    fn limit_reached(&self) -> bool {
        self.spec.limit.is_some_and(|lim| self.total_emitted >= lim)
    }

    fn ingest_batch(&mut self, batch: &TupleBatch) -> Result<(), SiftError> {
        if batch.is_empty() {
            return Ok(());
        }
        self.stats.batches_in += 1;
        self.stats.rows_scanned += u64::from(batch.n_active());

        let mut rows = batch.to_rows();
        if let Some((ts_col, dbin)) = self.spec.date_bin_col {
            for row in &mut rows {
                let binned = match row.get(ts_col).and_then(GroupVal::as_i64) {
                    Some(ts) => {
                        let v = dbin.eval_one(ts).map_err(|st| SiftError::Range {
                            msg: st.message().to_owned(),
                        })?;
                        GroupVal::I64(v)
                    }
                    None => GroupVal::Null,
                };
                row.push(binned);
            }
        }

        if let Some(ps) = &mut self.regroup_buf {
            for row in rows {
                self.seq += 1;
                ps.push(self.seq, row)?;
            }
            return Ok(());
        }

        self.push_partition_rows(rows)
    }

    fn push_partition_rows(&mut self, rows: Vec<Vec<GroupVal>>) -> Result<(), SiftError> {
        for row in rows {
            if self.limit_reached() {
                break;
            }
            if !self.current_part.is_empty()
                && !self.spec.part_cols.is_empty()
                && !rows_same_keys(&self.current_part[0], &row, &self.spec.part_cols)
            {
                self.flush_current_partition()?;
                if self.limit_reached() {
                    break;
                }
            }
            self.current_part.push(row);
        }
        Ok(())
    }

    fn flush_current_partition(&mut self) -> Result<(), SiftError> {
        if self.current_part.is_empty() {
            return Ok(());
        }
        let mut part = core::mem::take(&mut self.current_part);
        if self.spec.partsort && !self.spec.order_keys.is_empty() {
            let mut ps = PartSort::new(self.spec.order_keys.clone(), self.spec.sort_budget_bytes);
            for (i, r) in part.into_iter().enumerate() {
                ps.push(i as u64, r)?;
            }
            part = ps.finish()?;
            self.spilled_runs = self.spilled_runs.saturating_add(ps.spilled_runs);
            self.stats.spill_bytes = self.stats.spill_bytes.saturating_add(ps.spill_bytes);
        }

        let emitted = eval_partition(&self.spec, &part)?;
        for row in emitted {
            if self.total_skipped < self.spec.offset {
                self.total_skipped += 1;
                continue;
            }
            if self.limit_reached() {
                break;
            }
            self.ready_out.push(row);
            self.total_emitted += 1;
        }
        Ok(())
    }

    fn finish_regroup(&mut self) -> Result<(), SiftError> {
        let Some(mut ps) = self.regroup_buf.take() else {
            return Ok(());
        };
        let sorted = ps.finish()?;
        self.spilled_runs = self.spilled_runs.saturating_add(ps.spilled_runs);
        self.stats.spill_bytes = self.stats.spill_bytes.saturating_add(ps.spill_bytes);
        self.push_partition_rows(sorted)?;
        self.flush_current_partition()
    }

    fn next_emit_chunk(&mut self) -> Option<EmitBatch> {
        crate::step::take_emit_chunk(
            &mut self.ready_out,
            &mut self.out_cursor,
            self.spec.emit_chunk_rows,
            &mut self.stats.rows_emitted,
        )
    }
}

impl PollEngine for SiftWindowEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        loop {
            if let Some(eb) = self.next_emit_chunk() {
                return Ok(StepAction::EmitRows(eb));
            }
            match self.phase {
                WinPhase::Streaming => {
                    if self.limit_reached() {
                        self.phase = WinPhase::Done;
                        return Ok(StepAction::Done);
                    }
                    if let Some(batch) = self.pending_batch.take() {
                        if batch.eof {
                            if self.regroup_buf.is_some() {
                                self.finish_regroup()?;
                            } else {
                                self.flush_current_partition()?;
                            }
                            self.phase = WinPhase::DrainingFinal;
                            continue;
                        }
                        self.ingest_batch(&batch)?;
                        if let Some(eb) = self.next_emit_chunk() {
                            return Ok(StepAction::EmitRows(eb));
                        }
                    }
                    return Ok(StepAction::NeedChildBatch {
                        child_id: self.spec.child_id,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                WinPhase::DrainingFinal => {
                    self.phase = WinPhase::Done;
                    return Ok(StepAction::Done);
                }
                WinPhase::Done => return Ok(StepAction::Done),
            }
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        if child_id != self.spec.child_id {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "SiftWindowEngine expected child {}, got {child_id}",
                    self.spec.child_id
                ),
            });
        }
        self.pending_batch = Some(batch);
        Ok(())
    }
}

/// Evaluates all window functions over one sorted partition.
fn eval_partition(
    spec: &SiftWindowSpec,
    part: &[Vec<GroupVal>],
) -> Result<Vec<GroupRow>, SiftError> {
    let n = part.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    if spec.mode == WinMode::DistinctFirst {
        return Ok(vec![GroupRow {
            keys: part[0].clone(),
            aggs: Vec::new(),
            set_idx: 0,
        }]);
    }
    if spec.mode == WinMode::DistinctLast {
        return Ok(vec![GroupRow {
            keys: part[n - 1].clone(),
            aggs: Vec::new(),
            set_idx: 0,
        }]);
    }

    // Precompute peer group boundaries [peer_start[i], peer_end[i]) and group IDs.
    let mut peer_start = vec![0usize; n];
    let mut peer_end = vec![n; n];
    let mut group_id = vec![0usize; n];
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut g_start = 0usize;
    while g_start < n {
        let mut g_end = g_start + 1;
        while g_end < n
            && (spec.order_keys.is_empty()
                || cmp_row_by_keys(&part[g_start], &part[g_end], &spec.order_keys)
                    == Ordering::Equal)
        {
            g_end += 1;
        }
        let gid = groups.len();
        groups.push((g_start, g_end));
        for i in g_start..g_end {
            peer_start[i] = g_start;
            peer_end[i] = g_end;
            group_id[i] = gid;
        }
        g_start = g_end;
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut res = Vec::with_capacity(spec.funcs.len());
        for f in &spec.funcs {
            let val = eval_func_at(
                f,
                part,
                i,
                &spec.order_keys,
                &peer_start,
                &peer_end,
                &group_id,
                &groups,
            );
            res.push(val);
        }

        if let Some(tk) = spec.topk
            && let Some(v) = res.get(tk.func_idx).and_then(GroupVal::as_i64)
            && v > tk.k
        {
            // Run condition exceeded (monotonically increasing rank/row_number): stop partition!
            break;
        }

        out.push(GroupRow {
            keys: part[i].clone(),
            aggs: res,
            set_idx: 0,
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn eval_func_at(
    f: &WinFuncSpec,
    part: &[Vec<GroupVal>],
    i: usize,
    order_keys: &[WinSortKey],
    peer_start: &[usize],
    peer_end: &[usize],
    group_id: &[usize],
    groups: &[(usize, usize)],
) -> GroupVal {
    let n = part.len();
    match f.kind {
        WinFuncKind::RowNumber => GroupVal::I64((i + 1) as i64),
        WinFuncKind::Rank => GroupVal::I64((peer_start[i] + 1) as i64),
        WinFuncKind::DenseRank => GroupVal::I64((group_id[i] + 1) as i64),
        WinFuncKind::PercentRank => {
            if n <= 1 {
                GroupVal::F64(0.0)
            } else {
                GroupVal::F64((peer_start[i] as f64) / ((n - 1) as f64))
            }
        }
        WinFuncKind::CumeDist => GroupVal::F64((peer_end[i] as f64) / (n as f64)),
        WinFuncKind::Ntile => {
            let buckets = f.nth.max(1);
            let q = n / buckets;
            let rem = n % buckets;
            let cutoff = rem * (q + 1);
            let b = if i < cutoff {
                i / (q + 1) + 1
            } else {
                rem + (i - cutoff) / q.max(1) + 1
            };
            GroupVal::I64(b as i64)
        }
        WinFuncKind::Lag => {
            if i < f.offset {
                f.default_val.clone()
            } else {
                arg_val(part, i - f.offset, f.arg_col)
            }
        }
        WinFuncKind::Lead => {
            let target = i.saturating_add(f.offset);
            if target >= n {
                f.default_val.clone()
            } else {
                arg_val(part, target, f.arg_col)
            }
        }
        WinFuncKind::FirstValue
        | WinFuncKind::LastValue
        | WinFuncKind::NthValue
        | WinFuncKind::CountStar
        | WinFuncKind::Count
        | WinFuncKind::Sum
        | WinFuncKind::Avg
        | WinFuncKind::Min
        | WinFuncKind::Max => {
            let (lo, hi) = frame_bounds(
                f.frame, part, i, order_keys, peer_start, peer_end, group_id, groups,
            );
            eval_frame_func(f, part, i, lo, hi, peer_start, peer_end)
        }
    }
}

#[inline]
fn arg_val(part: &[Vec<GroupVal>], row: usize, col: Option<usize>) -> GroupVal {
    col.and_then(|c| part[row].get(c))
        .cloned()
        .unwrap_or(GroupVal::Null)
}

#[allow(clippy::too_many_arguments)]
fn frame_bounds(
    frame: WinFrame,
    part: &[Vec<GroupVal>],
    i: usize,
    order_keys: &[WinSortKey],
    peer_start: &[usize],
    peer_end: &[usize],
    group_id: &[usize],
    groups: &[(usize, usize)],
) -> (usize, usize) {
    let n = part.len();
    match frame.mode {
        WinFrameMode::Rows => {
            let lo = match frame.start_kind {
                WinBoundKind::UnboundedPreceding => 0,
                WinBoundKind::OffsetPreceding => i.saturating_sub(frame.start_off.max(0) as usize),
                WinBoundKind::CurrentRow => i,
                WinBoundKind::OffsetFollowing => {
                    i.saturating_add(frame.start_off.max(0) as usize).min(n)
                }
                WinBoundKind::UnboundedFollowing => n,
            };
            let hi = match frame.end_kind {
                WinBoundKind::UnboundedPreceding => 0,
                WinBoundKind::OffsetPreceding => {
                    let off = frame.end_off.max(0) as usize;
                    if i < off { 0 } else { (i - off) + 1 }
                }
                WinBoundKind::CurrentRow => (i + 1).min(n),
                WinBoundKind::OffsetFollowing => {
                    i.saturating_add(frame.end_off.max(0) as usize + 1).min(n)
                }
                WinBoundKind::UnboundedFollowing => n,
            };
            (lo, hi)
        }
        WinFrameMode::Groups => {
            let g = group_id[i];
            let ng = groups.len();
            let lo = match frame.start_kind {
                WinBoundKind::UnboundedPreceding => 0,
                WinBoundKind::OffsetPreceding => {
                    groups[g.saturating_sub(frame.start_off.max(0) as usize)].0
                }
                WinBoundKind::CurrentRow => groups[g].0,
                WinBoundKind::OffsetFollowing => {
                    let tg = g.saturating_add(frame.start_off.max(0) as usize);
                    if tg >= ng { n } else { groups[tg].0 }
                }
                WinBoundKind::UnboundedFollowing => n,
            };
            let hi = match frame.end_kind {
                WinBoundKind::UnboundedPreceding => 0,
                WinBoundKind::OffsetPreceding => {
                    let off = frame.end_off.max(0) as usize;
                    if g < off { 0 } else { groups[g - off].1 }
                }
                WinBoundKind::CurrentRow => groups[g].1,
                WinBoundKind::OffsetFollowing => {
                    let tg = g.saturating_add(frame.end_off.max(0) as usize).min(ng - 1);
                    groups[tg].1
                }
                WinBoundKind::UnboundedFollowing => n,
            };
            (lo, hi)
        }
        WinFrameMode::Range => {
            let ord0 = order_keys.first().copied();
            let lo = match frame.start_kind {
                WinBoundKind::UnboundedPreceding => 0,
                WinBoundKind::CurrentRow => peer_start[i],
                WinBoundKind::OffsetPreceding => {
                    range_bound_lo(part, i, ord0, frame.start_off, true)
                }
                WinBoundKind::OffsetFollowing => {
                    range_bound_lo(part, i, ord0, frame.start_off, false)
                }
                WinBoundKind::UnboundedFollowing => n,
            };
            let hi = match frame.end_kind {
                WinBoundKind::UnboundedPreceding => 0,
                WinBoundKind::CurrentRow => peer_end[i],
                WinBoundKind::OffsetPreceding => range_bound_hi(part, i, ord0, frame.end_off, true),
                WinBoundKind::OffsetFollowing => {
                    range_bound_hi(part, i, ord0, frame.end_off, false)
                }
                WinBoundKind::UnboundedFollowing => n,
            };
            (lo, hi)
        }
    }
}

fn range_bound_lo(
    part: &[Vec<GroupVal>],
    i: usize,
    ord0: Option<WinSortKey>,
    off: i64,
    preceding: bool,
) -> usize {
    let Some(k) = ord0 else {
        return 0;
    };
    let Some(cur) = part[i].get(k.col_idx).and_then(GroupVal::as_i64) else {
        return i;
    };
    let mut lo = 0;
    while lo < part.len() {
        if let Some(v) = part[lo].get(k.col_idx).and_then(GroupVal::as_i64) {
            let in_range = if k.desc {
                if preceding {
                    v <= cur.saturating_add(off)
                } else {
                    v <= cur.saturating_sub(off)
                }
            } else if preceding {
                v >= cur.saturating_sub(off)
            } else {
                v >= cur.saturating_add(off)
            };
            if in_range {
                break;
            }
        }
        lo += 1;
    }
    lo
}

fn range_bound_hi(
    part: &[Vec<GroupVal>],
    i: usize,
    ord0: Option<WinSortKey>,
    off: i64,
    preceding: bool,
) -> usize {
    let Some(k) = ord0 else {
        return part.len();
    };
    let Some(cur) = part[i].get(k.col_idx).and_then(GroupVal::as_i64) else {
        return i + 1;
    };
    let mut hi = part.len();
    while hi > 0 {
        if let Some(v) = part[hi - 1].get(k.col_idx).and_then(GroupVal::as_i64) {
            let in_range = if k.desc {
                if preceding {
                    v >= cur.saturating_add(off)
                } else {
                    v >= cur.saturating_sub(off)
                }
            } else if preceding {
                v <= cur.saturating_sub(off)
            } else {
                v <= cur.saturating_add(off)
            };
            if in_range {
                break;
            }
        }
        hi -= 1;
    }
    hi
}

fn eval_frame_func(
    f: &WinFuncSpec,
    part: &[Vec<GroupVal>],
    cur: usize,
    lo: usize,
    hi: usize,
    peer_start: &[usize],
    peer_end: &[usize],
) -> GroupVal {
    let mut rows = Vec::new();
    if lo < hi {
        for r in lo..hi {
            let excluded = match f.frame.exclude {
                WinExcludeKind::None => false,
                WinExcludeKind::CurrentRow => r == cur,
                WinExcludeKind::Group => r >= peer_start[cur] && r < peer_end[cur],
                WinExcludeKind::Ties => r >= peer_start[cur] && r < peer_end[cur] && r != cur,
            };
            if !excluded {
                rows.push(r);
            }
        }
    }

    match f.kind {
        WinFuncKind::FirstValue => rows
            .first()
            .map_or(GroupVal::Null, |&r| arg_val(part, r, f.arg_col)),
        WinFuncKind::LastValue => rows
            .last()
            .map_or(GroupVal::Null, |&r| arg_val(part, r, f.arg_col)),
        WinFuncKind::NthValue => {
            if f.nth == 0 {
                GroupVal::Null
            } else {
                rows.get(f.nth - 1)
                    .map_or(GroupVal::Null, |&r| arg_val(part, r, f.arg_col))
            }
        }
        WinFuncKind::CountStar => GroupVal::I64(rows.len() as i64),
        WinFuncKind::Count => {
            let cnt = rows
                .iter()
                .filter(|&&r| !arg_val(part, r, f.arg_col).is_null())
                .count();
            GroupVal::I64(cnt as i64)
        }
        WinFuncKind::Sum | WinFuncKind::Avg => {
            let mut is_float = false;
            let mut sum_i = 0i128;
            let mut sum_f = 0.0f64;
            let mut cnt = 0u64;
            for &r in &rows {
                let v = arg_val(part, r, f.arg_col);
                match v {
                    GroupVal::I32(x) => {
                        sum_i += i128::from(x);
                        sum_f += f64::from(x);
                        cnt += 1;
                    }
                    GroupVal::I64(x) => {
                        sum_i += i128::from(x);
                        sum_f += x as f64;
                        cnt += 1;
                    }
                    GroupVal::F64(x) => {
                        is_float = true;
                        sum_f += x;
                        cnt += 1;
                    }
                    _ => {}
                }
            }
            if cnt == 0 {
                return GroupVal::Null;
            }
            if f.kind == WinFuncKind::Sum {
                if is_float {
                    GroupVal::F64(sum_f)
                } else {
                    GroupVal::I64(sum_i as i64)
                }
            } else if is_float {
                GroupVal::F64(sum_f / (cnt as f64))
            } else {
                GroupVal::F64((sum_i as f64) / (cnt as f64))
            }
        }
        WinFuncKind::Min | WinFuncKind::Max => {
            let want_max = f.kind == WinFuncKind::Max;
            let mut best: Option<GroupVal> = None;
            for &r in &rows {
                let v = arg_val(part, r, f.arg_col);
                if v.is_null() {
                    continue;
                }
                let replace = match &best {
                    None => true,
                    Some(cur_best) => {
                        let c = v.cmp_non_null(cur_best);
                        if want_max {
                            c == Ordering::Greater
                        } else {
                            c == Ordering::Less
                        }
                    }
                };
                if replace {
                    best = Some(v);
                }
            }
            best.unwrap_or(GroupVal::Null)
        }
        _ => GroupVal::Null,
    }
}
