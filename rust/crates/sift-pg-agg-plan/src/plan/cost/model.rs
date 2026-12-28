use crate::plan::common::{c_slice, write_opt};
use core::ffi::c_int;
use core::mem::size_of;
use core::slice;
use sift_cost::card_est::{card_estimate_from, card_sample_kept_into};
use sift_cost::card_stats::{
    CardJoint, CardPartition, CardPredKind, CardPredRef, CardQuerySource, CardScopeRoot,
    CardStatsSource, CardZone, SampleGranule, card_mean, card_ndv, card_ndv_multi, card_scope_rows,
};
use sift_cost::model::{CostInputs, choose_workers, cold_share, estimate_cost};
pub use sift_pg_agg_exec::abi::cost::SiftCostInputs;
use sift_plan_ir::PgCostParams;
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsPbCostParams {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub parallel_setup_cost: f64,
    pub parallel_tuple_cost: f64,
    pub effective_cache_pages: f64,
    pub shared_buffers_pages: f64,
    pub work_mem_bytes: u64,
    pub hash_mem_bytes: u64,
    pub max_parallel_workers: i32,
    pub granule_rows: u32,
}
impl From<SiftRsPbCostParams> for PgCostParams {
    fn from(p: SiftRsPbCostParams) -> Self {
        let hash_mult = if p.work_mem_bytes > 0 {
            (p.hash_mem_bytes as f64) / (p.work_mem_bytes as f64)
        } else {
            2.0
        };
        Self {
            seq_page_cost: p.seq_page_cost,
            random_page_cost: p.random_page_cost,
            cpu_tuple_cost: p.cpu_tuple_cost,
            cpu_index_tuple_cost: p.cpu_index_tuple_cost,
            cpu_operator_cost: p.cpu_operator_cost,
            parallel_setup_cost: p.parallel_setup_cost,
            parallel_tuple_cost: p.parallel_tuple_cost,
            effective_cache_pages: p.effective_cache_pages,
            shared_buffers_pages: p.shared_buffers_pages,
            work_mem_bytes: p.work_mem_bytes,
            hash_mem_multiplier: hash_mult,
            max_parallel_workers_per_gather: p.max_parallel_workers,
            granule_rows: p.granule_rows,
            ..PgCostParams::default()
        }
    }
}
pub unsafe fn sift_rs_agg_cold_share(pages: f64, params: *const SiftRsPbCostParams) -> f64 {
    let p = unsafe { params.as_ref() }
        .copied()
        .map(PgCostParams::from)
        .unwrap_or_default();
    cold_share(pages, &p)
}
struct EvalCostOrWorkersArgs {
    inputs: *const SiftCostInputs,
    params: *const SiftRsPbCostParams,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    workers_arg: c_int,
    choose: bool,
    startup_out: *mut f64,
    total_out: *mut f64,
}
unsafe fn eval_cost_or_workers(
    EvalCostOrWorkersArgs {
        inputs,
        params,
        selectivity,
        is_preagg,
        is_streaming,
        fixed_cost,
        workers_arg,
        choose,
        startup_out,
        total_out,
    }: EvalCostOrWorkersArgs,
) -> c_int {
    unsafe {
        let (Some(inp), Some(prm)) = (inputs.as_ref(), params.as_ref()) else {
            return 0;
        };
        let (ci, pp) = (CostInputs::from(*inp), PgCostParams::from(*prm));
        let (w, startup, total) = if choose {
            let ch = choose_workers(
                &ci,
                &pp,
                selectivity,
                is_preagg,
                is_streaming,
                fixed_cost,
                workers_arg,
            );
            (ch.workers, ch.startup, ch.total)
        } else {
            let pair = estimate_cost(
                &ci,
                &pp,
                selectivity,
                is_preagg,
                is_streaming,
                fixed_cost,
                workers_arg,
            );
            (workers_arg, pair.startup, pair.total)
        };
        write_opt(startup_out, startup);
        write_opt(total_out, total);
        w
    }
}
#[derive(Debug)]
pub struct SiftRsAggEstimateCostArgs<'a0> {
    pub inputs: *const SiftCostInputs,
    pub params: &'a0 SiftRsPbCostParams,
    pub selectivity: f64,
    pub is_preagg: bool,
    pub is_streaming: bool,
    pub fixed_cost: f64,
    pub n_workers: c_int,
    pub startup_out: *mut f64,
    pub total_out: *mut f64,
}
pub unsafe fn sift_rs_agg_estimate_cost(
    SiftRsAggEstimateCostArgs {
        inputs,
        params,
        selectivity,
        is_preagg,
        is_streaming,
        fixed_cost,
        n_workers,
        startup_out,
        total_out,
    }: SiftRsAggEstimateCostArgs<'_>,
) {
    let _ = unsafe {
        eval_cost_or_workers(EvalCostOrWorkersArgs {
            inputs,
            params,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            workers_arg: n_workers,
            choose: false,
            startup_out,
            total_out,
        })
    };
}
#[derive(Debug)]
pub struct SiftRsAggChooseWorkersArgs<'a0> {
    pub inputs: *const SiftCostInputs,
    pub params: &'a0 SiftRsPbCostParams,
    pub selectivity: f64,
    pub is_preagg: bool,
    pub is_streaming: bool,
    pub fixed_cost: f64,
    pub max_workers: c_int,
    pub startup_out: *mut f64,
    pub total_out: *mut f64,
}
pub unsafe fn sift_rs_agg_choose_workers(
    SiftRsAggChooseWorkersArgs {
        inputs,
        params,
        selectivity,
        is_preagg,
        is_streaming,
        fixed_cost,
        max_workers,
        startup_out,
        total_out,
    }: SiftRsAggChooseWorkersArgs<'_>,
) -> c_int {
    unsafe {
        eval_cost_or_workers(EvalCostOrWorkersArgs {
            inputs,
            params,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            workers_arg: max_workers,
            choose: true,
            startup_out,
            total_out,
        })
    }
}
pub use sift_pg_col::host::types::card::SiftCardMcv;
const _: () = assert!(size_of::<SiftCardMcv>() == 16);
pub use sift_pg_col::host::types::card::{SiftCardZone, SiftColCardStats};
const _: () = assert!(size_of::<SiftCardZone>() == 24);
pub use sift_pg_col::host::types::card::{
    SiftCardEst, SiftCardJoint, SiftCardPartition, SiftCardPred, SiftCardQuery, SiftCardScopeRoot,
    SiftCardStatsView, SiftSampleGranule,
};
macro_rules! field_getters {
    ($($name:ident : $ty:ty),* $(,)?) => {
        $(
            #[inline]
            fn $name(&self) -> $ty {
                self.$name
            }
        )*
    };
    (len; $($name:ident => $field:ident),* $(,)?) => {
        $(
            #[inline]
            fn $name(&self) -> usize {
                self.$field.len()
            }
        )*
    };
}
#[inline]
fn map_zone(z: SiftCardZone) -> CardZone {
    CardZone {
        min: z.min,
        max: z.max,
        nnull: z.nnull,
        flags: z.flags,
    }
}
enum BorrowedZones<'a> {
    Empty,
    PerCol(&'a [*const SiftCardZone]),
    Flat(&'a [SiftCardZone]),
}
struct BorrowedCardStatsView<'a> {
    total_live_rows: u64,
    total_granules: u64,
    has_l0: bool,
    cols: &'a [SiftColCardStats],
    parts: &'a [SiftCardPartition],
    sample: &'a [SiftSampleGranule],
    zones: BorrowedZones<'a>,
    scope: &'a [SiftCardScopeRoot],
    scope_total_rows: u64,
    joints: &'a [SiftCardJoint],
}
impl<'a> BorrowedCardStatsView<'a> {
    unsafe fn from_c(s: &'a SiftCardStatsView) -> Self {
        unsafe {
            let ncols = s.ncols as usize;
            let n_sample = s.n_sample as usize;
            let cols = c_slice(s.cols, ncols);
            let parts = c_slice(s.parts, s.nparts as usize);
            let sample = c_slice(s.sample, n_sample);
            let zones = if ncols > 0 && n_sample > 0 {
                if !s.col_zones.is_null() {
                    BorrowedZones::PerCol(slice::from_raw_parts(s.col_zones, ncols))
                } else if !s.sample_zones.is_null() {
                    let total = ncols.saturating_mul(n_sample);
                    BorrowedZones::Flat(slice::from_raw_parts(s.sample_zones, total))
                } else {
                    BorrowedZones::Empty
                }
            } else {
                BorrowedZones::Empty
            };
            let scope = c_slice(s.scope, s.n_scope as usize);
            let joints = c_slice(s.joints, s.n_joints as usize);
            Self {
                total_live_rows: s.total_live_rows,
                total_granules: s.total_granules,
                has_l0: s.has_l0,
                cols,
                parts,
                sample,
                zones,
                scope,
                scope_total_rows: s.scope_total_rows,
                joints,
            }
        }
    }
    unsafe fn scope_only(s: &'a SiftCardStatsView) -> Self {
        let scope = unsafe { c_slice(s.scope, s.n_scope as usize) };
        Self {
            total_live_rows: s.total_live_rows,
            total_granules: s.total_granules,
            has_l0: s.has_l0,
            cols: &[],
            parts: &[],
            sample: &[],
            zones: BorrowedZones::Empty,
            scope,
            scope_total_rows: s.scope_total_rows,
            joints: &[],
        }
    }
}
impl CardStatsSource for BorrowedCardStatsView<'_> {
    type Col = SiftColCardStats;
    field_getters!(
        total_live_rows: u64,
        total_granules: u64,
        has_l0: bool,
        scope_total_rows: u64,
    );
    field_getters!(
        len;
        ncols => cols,
        nparts => parts,
        n_sample => sample,
        n_scope => scope,
        n_joints => joints,
    );
    #[inline]
    fn col(&self, col: usize) -> Option<&SiftColCardStats> {
        self.cols.get(col)
    }
    #[inline]
    fn part(&self, idx: usize) -> Option<CardPartition> {
        self.parts.get(idx).map(|p| CardPartition {
            rows: p.rows,
            lo: p.lo,
            hi: p.hi,
        })
    }
    #[inline]
    fn sample(&self, g: usize) -> SampleGranule {
        let sgr = self.sample[g];
        SampleGranule {
            part_idx: sgr.part_idx,
            nrows: sgr.nrows,
            weight: sgr.weight,
            tid_min: sgr.tid_min,
            tid_max: sgr.tid_max,
        }
    }
    #[inline]
    fn zone(&self, col: usize, g: usize) -> CardZone {
        match self.zones {
            BorrowedZones::Empty => CardZone::UNBOUNDED,
            BorrowedZones::PerCol(ptrs) => {
                if let Some(&cp) = ptrs.get(col)
                    && !cp.is_null()
                    && g < self.sample.len()
                {
                    map_zone(unsafe { *cp.add(g) })
                } else {
                    CardZone::UNBOUNDED
                }
            }
            BorrowedZones::Flat(zs) => {
                let idx = col.saturating_mul(self.sample.len()).saturating_add(g);
                zs.get(idx).copied().map_or(CardZone::UNBOUNDED, map_zone)
            }
        }
    }
    #[inline]
    fn scope_at(&self, idx: usize) -> CardScopeRoot {
        let r = self.scope[idx];
        CardScopeRoot {
            key: r.key,
            nrows: r.nrows,
        }
    }
    #[inline]
    fn joint_at(&self, idx: usize) -> CardJoint {
        let j = self.joints[idx];
        CardJoint {
            col_a: j.col_a,
            col_b: j.col_b,
            ndv_est: j.ndv_est,
        }
    }
}
struct BorrowedCardQuery<'a> {
    preds: &'a [SiftCardPred],
    has_window: bool,
    win_lo: i64,
    win_hi: i64,
    lead_col: Option<u16>,
    payload_cols: &'a [u16],
    has_uncovered: bool,
}
impl<'a> BorrowedCardQuery<'a> {
    unsafe fn from_c(q: &'a SiftCardQuery) -> Self {
        let preds = unsafe { c_slice(q.preds, q.npreds as usize) };
        let payload_cols = unsafe { c_slice(q.payload_cols, q.npayload as usize) };
        Self {
            preds,
            has_window: q.has_window,
            win_lo: q.win_lo,
            win_hi: q.win_hi,
            lead_col: if q.lead_col >= 0 {
                Some(q.lead_col as u16)
            } else {
                None
            },
            payload_cols,
            has_uncovered: q.has_uncovered,
        }
    }
}
impl CardQuerySource for BorrowedCardQuery<'_> {
    field_getters!(
        has_window: bool,
        win_lo: i64,
        win_hi: i64,
        lead_col: Option<u16>,
        has_uncovered: bool,
    );
    #[inline]
    fn npreds(&self) -> usize {
        self.preds.len()
    }
    #[inline]
    fn pred(&self, idx: usize) -> CardPredRef<'_> {
        let p = &self.preds[idx];
        let kind = match p.kind {
            0 => CardPredKind::IsNull,
            1 => CardPredKind::IsNotNull,
            2 => CardPredKind::KeyExists,
            3 => CardPredKind::KeyAbsent,
            4 => CardPredKind::Eq,
            5 => CardPredKind::In,
            6 => CardPredKind::Range,
            7 => CardPredKind::LikePrefix,
            _ => CardPredKind::ScopeIn,
        };
        let vals = unsafe { c_slice(p.vals, p.nvals as usize) };
        CardPredRef {
            kind,
            col: p.col,
            has_lo: p.has_lo,
            has_hi: p.has_hi,
            lo: p.lo,
            hi: p.hi,
            vals,
            is_hash: p.is_hash,
            unknown_len: p.unknown_len,
            dict_absent: p.dict_absent,
            dict_lo: p.dict_lo,
            dict_hi: p.dict_hi,
            dict_n: p.dict_n,
        }
    }
    #[inline]
    fn payload_cols(&self) -> &[u16] {
        self.payload_cols
    }
}
pub unsafe fn sift_rs_card_estimate(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
    out: *mut SiftCardEst,
) {
    unsafe {
        let (Some(sv), Some(qv), Some(ov)) = (s.as_ref(), q.as_ref(), out.as_mut()) else {
            return;
        };
        let (view, query) = (
            BorrowedCardStatsView::from_c(sv),
            BorrowedCardQuery::from_c(qv),
        );
        let est = card_estimate_from(&view, &query);
        *ov = SiftCardEst {
            total_live_rows: est.total_live_rows,
            est_rows: est.est_rows,
            selectivity: est.selectivity,
            g_eff: est.g_eff,
            g_total: est.g_total,
            b_pred_comp: est.b_pred_comp,
            b_pay_dec: est.b_pay_dec,
            key_correlation: est.key_correlation,
            confidence: est.confidence,
            exact_zero: est.exact_zero,
            used_scope_l2: est.used_scope_l2,
            decided: est.decided,
            shared: est.shared,
            has_uncovered_quals: est.has_uncovered_quals,
        };
    }
}
pub unsafe fn sift_rs_card_sample_kept(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
    kept: *mut bool,
) {
    unsafe {
        let (Some(sv), Some(qv)) = (s.as_ref(), q.as_ref()) else {
            return;
        };
        if sv.n_sample == 0 || kept.is_null() {
            return;
        }
        let (view, query) = (
            BorrowedCardStatsView::from_c(sv),
            BorrowedCardQuery::from_c(qv),
        );
        let dst = slice::from_raw_parts_mut(kept, sv.n_sample as usize);
        card_sample_kept_into(&view, &query, dst);
    }
}
pub unsafe extern "C" fn sift_card_mean(cs: *const SiftColCardStats) -> f64 {
    let Some(c) = (unsafe { cs.as_ref() }) else {
        return -1.0;
    };
    card_mean(c).unwrap_or(-1.0)
}
pub fn sift_card_ndv(d: f64, n: f64, r_out: f64) -> f64 {
    card_ndv(d, n, r_out)
}
pub fn sift_card_ndv_multi(d: &[f64], nkeys: c_int, r_out: f64, cells: f64) -> f64 {
    if nkeys <= 0 || d.is_empty() {
        return 0.0;
    }
    let s = d;
    card_ndv_multi(s, r_out, cells)
}
pub unsafe extern "C" fn sift_card_scope_rows(
    s: *const SiftCardStatsView,
    keys: *const u64,
    nkeys: u32,
    exact: *mut bool,
) -> f64 {
    unsafe {
        let (Some(sv), Some(ex)) = (s.as_ref(), exact.as_mut()) else {
            return 0.0;
        };
        if nkeys == 0 || sv.n_scope == 0 || sv.scope.is_null() || keys.is_null() {
            *ex = true;
            return 0.0;
        }
        let view = BorrowedCardStatsView::scope_only(sv);
        let ks = slice::from_raw_parts(keys, nkeys as usize);
        let (rows, is_exact) = card_scope_rows(&view, ks);
        *ex = is_exact;
        rows
    }
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftRsInterval {
    pub lo: i64,
    pub hi: i64,
}
pub unsafe fn sift_rs_range_join_merge_intervals(intervals: *mut SiftRsInterval, n: u32) -> u32 {
    if n <= 1 || intervals.is_null() {
        return n;
    }
    let slice = unsafe { slice::from_raw_parts_mut(intervals, n as usize) };
    sift_host::sort::sort_unstable_by(&mut slice[..], &mut |a, b| {
        a.lo.cmp(&b.lo).then_with(|| a.hi.cmp(&b.hi))
    });
    let mut nr = 0usize;
    for i in 0..slice.len() {
        let cur = slice[i];
        if nr == 0 {
            slice[nr] = cur;
            nr = 1;
        } else {
            let prev = &mut slice[nr - 1];
            if cur.lo <= prev.hi || (prev.hi < i64::MAX && cur.lo == prev.hi + 1) {
                prev.hi = prev.hi.max(cur.hi);
            } else {
                slice[nr] = cur;
                nr += 1;
            }
        }
    }
    nr as u32
}
pub fn sift_rs_range_join_sample_share(
    zones: &[SiftCardZone],
    nrows: &[u16],
    n_sample: u32,
    intervals: &[SiftRsInterval],
    n_intervals: u32,
    granules: f64,
) -> f64 {
    let floor_share = 1.0 / granules.max(1.0);
    if n_sample == 0
        || n_intervals == 0
        || zones.is_empty()
        || nrows.is_empty()
        || intervals.is_empty()
    {
        return 1.0;
    }
    let (zs, ns, ivs) = (zones, nrows, intervals);
    let mut keep = 0u32;
    for (z, &nr) in zs.iter().zip(ns.iter()) {
        let nonnull = u32::from(nr).saturating_sub(z.nnull);
        if nonnull > 0 && ivs.iter().any(|iv| z.max >= iv.lo && z.min <= iv.hi) {
            keep += 1;
        }
    }
    ((f64::from(keep.max(1)) / f64::from(n_sample)).max(floor_share)).min(1.0)
}
