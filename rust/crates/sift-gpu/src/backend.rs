//! `VkBackend` trait, safe CPU-emulated test backend, and `SIFT_VK_PARTIAL`
//! continuation + graceful CPU fallback driver (`src/agg/gpu/scan.c`).

use std::collections::{BTreeMap, HashSet};

use sift_vec::{f8_total_cmp, ord_u64_of_f64};

use crate::f2::GpuChunkCache;
use crate::guc::{GpuGucConfig, GpuNoticeState};
use crate::vk_types::{
    SIFT_VK_GRANULE_ROWS, SIFT_VK_NONE8, SIFT_VK_RETRY_WORDS, SiftVkKey, VkAggKind, VkCaps,
    VkCmpOp, VkFinish, VkJob, VkMode, VkOp, VkOpCode, VkProgErr, VkResult, VkStatus, VkValType,
    vk_job_is_fast,
};

/// Abstract Vulkan compute backend implemented by the safe CPU-emulated test
/// backend, the stub backend, and the `#[cfg(feature = "vulkan")]` device backend.
pub trait VkBackend {
    fn caps(&self) -> &VkCaps;
    fn is_usable(&self) -> bool;
    fn resident_batch(&self, keys: &[SiftVkKey], out: &mut [bool]) -> u32;
    fn run_job(&mut self, job: &VkJob) -> VkResult;
}

/// Safe CPU-emulated [`VkBackend`] for deterministic testing of bytecode execution,
/// chunk cache hits, failure injection, and `SIFT_VK_PARTIAL` continuation.
#[derive(Clone, Debug)]
pub struct SoftwareVkBackend {
    caps: VkCaps,
    cache: GpuChunkCache,
    usable: bool,
    injected_status: Option<VkStatus>,
}

impl Default for SoftwareVkBackend {
    fn default() -> Self {
        Self::new(64 << 20)
    }
}

impl SoftwareVkBackend {
    pub fn new(cache_bytes: u64) -> Self {
        let caps = VkCaps {
            cache_bytes,
            ..VkCaps::default()
        };
        Self {
            caps,
            cache: GpuChunkCache::new(cache_bytes),
            usable: true,
            injected_status: None,
        }
    }

    pub fn inject_next_status(&mut self, status: VkStatus) {
        self.injected_status = Some(status);
    }

    pub fn cache(&self) -> &GpuChunkCache {
        &self.cache
    }

    pub fn cache_mut(&mut self) -> &mut GpuChunkCache {
        &mut self.cache
    }
}

impl VkBackend for SoftwareVkBackend {
    fn caps(&self) -> &VkCaps {
        &self.caps
    }

    fn is_usable(&self) -> bool {
        self.usable
    }

    fn resident_batch(&self, keys: &[SiftVkKey], out: &mut [bool]) -> u32 {
        self.cache.resident_batch(keys, out)
    }

    fn run_job(&mut self, job: &VkJob) -> VkResult {
        if let Some(st) = self.injected_status.take() {
            if st.invalidates_device() {
                self.usable = false;
            }
            return VkResult {
                status: st,
                ..VkResult::default()
            };
        }

        let mut res = VkResult {
            status: VkStatus::Ok,
            fast: vk_job_is_fast(job, self.caps.shared_bytes),
            tab_hit: self.cache.touch_tab(job.tab),
            batches: 1,
            ..VkResult::default()
        };

        // Update chunk cache residency stats.
        for g in &job.granules {
            for ch in g.cols.iter().flatten() {
                if self.cache.contains(&ch.key) {
                    res.chunks_resident += 1;
                } else if let Some(b) = &ch.bytes {
                    res.chunks_uploaded += 1;
                    res.bytes_uploaded = res.bytes_uploaded.saturating_add(b.len() as u64);
                    let _ = self.cache.insert(ch.key, std::sync::Arc::clone(b));
                } else if ch.decoded_vals.is_none() {
                    res.status = VkStatus::NeedBytes;
                    return res;
                }
            }
        }

        emulate_vk_job(job, &mut res);
        res
    }
}

/// Decoded aggregate group produced by GPU execution (or folded during continuation).
#[derive(Clone, Debug, PartialEq)]
pub struct GpuGroupAcc {
    pub keys: Vec<Option<i64>>,
    pub rows: u64,
    pub aggs: Vec<GpuAggValue>,
}

/// Decoded aggregate value for one aggregate slot in a GPU result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GpuAggValue {
    Count(u64),
    SumI128 { sum: i128, count: u64 },
    SumF64 { sum: f64, count: u64 },
    MinI64 { val: i64, count: u64 },
    MaxI64 { val: i64, count: u64 },
    MinF64 { val: f64, count: u64 },
    MaxF64 { val: f64, count: u64 },
}

/// Per-granule bitmask of rows that still require CPU continuation after `SIFT_VK_PARTIAL`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetryRowMask {
    pub granules: Vec<[u64; SIFT_VK_RETRY_WORDS]>,
}

impl RetryRowMask {
    pub fn row_needs_retry(&self, gran_idx: usize, row: usize) -> bool {
        let Some(words) = self.granules.get(gran_idx) else {
            return false;
        };
        row < SIFT_VK_GRANULE_ROWS && ((words[row >> 6] >> (row & 63)) & 1) != 0
    }

    pub fn total_retry_rows(&self) -> u64 {
        self.granules
            .iter()
            .flat_map(|w| w.iter())
            .map(|w| u64::from(w.count_ones()))
            .sum()
    }
}

/// Outcome of driving a GPU job with automatic `SIFT_VK_PARTIAL` and CPU fallback handling.
#[derive(Clone, Debug)]
pub enum GpuExecOutcome {
    Complete {
        groups: Vec<GpuGroupAcc>,
        distinct: u64,
        candidates: Vec<(i64, i64)>,
        fast: bool,
    },
    Partial {
        groups: Vec<GpuGroupAcc>,
        retry: RetryRowMask,
    },
    FallbackCpu {
        status: VkStatus,
        notice: Option<String>,
    },
}

/// Executes `job` on `backend`, decoding results and handling `SIFT_VK_PARTIAL` or CPU fallback.
pub fn execute_gpu_job_with_fallback<B: VkBackend>(
    cfg: &GpuGucConfig,
    notice_state: &mut GpuNoticeState,
    now_ms: u64,
    backend: &mut B,
    job: &VkJob,
) -> GpuExecOutcome {
    if !cfg.mode.is_enabled() {
        return GpuExecOutcome::FallbackCpu {
            status: VkStatus::Fail,
            notice: None,
        };
    }
    if notice_state.in_retry_cooldown(now_ms) || !backend.is_usable() {
        let notice = notice_state
            .emit_once("sift.gpu: Vulkan device unavailable; falling back to CPU")
            .map(str::to_owned);
        return GpuExecOutcome::FallbackCpu {
            status: VkStatus::Lost,
            notice,
        };
    }

    let res = backend.run_job(job);
    match res.status {
        VkStatus::Ok => GpuExecOutcome::Complete {
            groups: decode_gpu_groups(job, &res),
            distinct: res.distinct,
            candidates: res.cand,
            fast: res.fast,
        },
        VkStatus::Partial => GpuExecOutcome::Partial {
            groups: decode_gpu_groups(job, &res),
            retry: RetryRowMask {
                granules: res.retry,
            },
        },
        st => {
            let reason = format!("sift.gpu: device returned {st:?}; falling back to CPU");
            let notice = if st.invalidates_device() {
                notice_state
                    .record_failure(now_ms, reason)
                    .map(str::to_owned)
            } else {
                notice_state.emit_once(reason).map(str::to_owned)
            };
            GpuExecOutcome::FallbackCpu { status: st, notice }
        }
    }
}

/// Decodes `VkResult.acc` words into typed [`GpuGroupAcc`] records (including exact 128-bit
/// two-half integer sum reconstruction: `w1 * 2^32 + w0`).
pub fn decode_gpu_groups(job: &VkJob, res: &VkResult) -> Vec<GpuGroupAcc> {
    let naggs = job.aggs.len();
    let nkeys = job.key_regs.len();
    let mut out = Vec::new();
    match job.mode {
        VkMode::Ungrouped => {
            let stride = 1 + 3 * naggs;
            if res.acc.len() < stride {
                return out;
            }
            out.push(GpuGroupAcc {
                keys: Vec::new(),
                rows: res.acc[0] as u64,
                aggs: decode_agg_words(&job.aggs, &res.acc[1..stride]),
            });
        }
        VkMode::Dense => {
            let stride = 1 + 3 * naggs;
            let ng = res.ngroups as usize;
            let span0 = job.dense_span[0].max(1) as usize;
            for g in 0..ng {
                let base = g * stride;
                if base + stride > res.acc.len() {
                    break;
                }
                let rows = res.acc[base] as u64;
                if rows == 0 {
                    continue;
                }
                let mut keys = Vec::with_capacity(nkeys);
                if nkeys >= 1 {
                    let k0 = g % span0;
                    if k0 + 1 == span0 {
                        keys.push(None);
                    } else {
                        keys.push(Some(job.dense_kmin[0] + k0 as i64));
                    }
                }
                if nkeys >= 2 {
                    let span1 = job.dense_span[1].max(1) as usize;
                    let k1 = g / span0;
                    if k1 + 1 == span1 {
                        keys.push(None);
                    } else {
                        keys.push(Some(job.dense_kmin[1] + k1 as i64));
                    }
                }
                out.push(GpuGroupAcc {
                    keys,
                    rows,
                    aggs: decode_agg_words(&job.aggs, &res.acc[base + 1..base + stride]),
                });
            }
        }
        VkMode::Hash => {
            if matches!(job.finish, VkFinish::Count | VkFinish::DenseCount) {
                return out;
            }
            let stride = res.rec_words as usize;
            if stride == 0 {
                return out;
            }
            for g in 0..(res.ngroups as usize) {
                let base = g * stride;
                if base + stride > res.acc.len() {
                    break;
                }
                let null_mask = res.acc[base + nkeys] as u64;
                let mut keys = Vec::with_capacity(nkeys);
                for k in 0..nkeys {
                    if ((null_mask >> k) & 1) != 0 {
                        keys.push(None);
                    } else {
                        keys.push(Some(res.acc[base + k]));
                    }
                }
                let rows = res.acc[base + nkeys + 1] as u64;
                let aggs = decode_agg_words(&job.aggs, &res.acc[base + nkeys + 2..base + stride]);
                out.push(GpuGroupAcc { keys, rows, aggs });
            }
        }
        VkMode::TopN => {}
    }
    out
}

fn decode_agg_words(specs: &[crate::vk_types::VkAggSpec], words: &[i64]) -> Vec<GpuAggValue> {
    let mut out = Vec::with_capacity(specs.len());
    for (i, a) in specs.iter().enumerate() {
        let w0 = words[i * 3];
        let w1 = words[i * 3 + 1];
        let w2 = words[i * 3 + 2] as u64;
        let val = match a.kind {
            VkAggKind::CountStar | VkAggKind::Count => GpuAggValue::Count(w0 as u64),
            VkAggKind::SumI => {
                // Exact 128-bit reconstruction from low unsigned 32-bit half + high signed half.
                let sum = (i128::from(w1) << 32) + i128::from(w0 as u64);
                GpuAggValue::SumI128 { sum, count: w2 }
            }
            VkAggKind::SumF => GpuAggValue::SumF64 {
                sum: f64::from_bits(w0 as u64),
                count: w2,
            },
            VkAggKind::Min => GpuAggValue::MinI64 { val: w0, count: w2 },
            VkAggKind::Max => GpuAggValue::MaxI64 { val: w0, count: w2 },
            VkAggKind::MinF => GpuAggValue::MinF64 {
                val: f64::from_bits(w0 as u64),
                count: w2,
            },
            VkAggKind::MaxF => GpuAggValue::MaxF64 {
                val: f64::from_bits(w0 as u64),
                count: w2,
            },
        };
        out.push(val);
    }
    out
}

#[derive(Clone, Default)]
struct EmulatedAcc {
    rows: u64,
    sum_lo: Vec<u64>,
    sum_hi: Vec<i64>,
    sum_f: Vec<f64>,
    minmax_i: Vec<i64>,
    minmax_f: Vec<f64>,
    count: Vec<u64>,
}

impl EmulatedAcc {
    fn new(naggs: usize) -> Self {
        Self {
            rows: 0,
            sum_lo: vec![0; naggs],
            sum_hi: vec![0; naggs],
            sum_f: vec![0.0; naggs],
            minmax_i: vec![0; naggs],
            minmax_f: vec![0.0; naggs],
            count: vec![0; naggs],
        }
    }

    fn fold(&mut self, job: &VkJob, regs: &[Option<i64>; 16], masks: &[Option<bool>; 16]) -> bool {
        self.rows += 1;
        for (i, a) in job.aggs.iter().enumerate() {
            if a.freg != SIFT_VK_NONE8 && masks[usize::from(a.freg)] != Some(true) {
                continue;
            }
            match a.kind {
                VkAggKind::CountStar => {
                    self.count[i] += 1;
                }
                VkAggKind::Count => {
                    if regs[usize::from(a.vreg)].is_some() {
                        self.count[i] += 1;
                    }
                }
                VkAggKind::SumI => {
                    if let Some(v) = regs[usize::from(a.vreg)] {
                        let lo = (v as u64) & 0xFFFF_FFFF;
                        let hi = v >> 32;
                        self.sum_lo[i] = self.sum_lo[i].wrapping_add(lo);
                        self.sum_hi[i] = self.sum_hi[i].wrapping_add(hi);
                        self.count[i] += 1;
                    }
                }
                VkAggKind::SumF => {
                    if let Some(v) = regs[usize::from(a.vreg)] {
                        let f = f64::from_bits(v as u64);
                        self.sum_f[i] += f;
                        if !self.sum_f[i].is_finite() {
                            return false;
                        }
                        self.count[i] += 1;
                    }
                }
                VkAggKind::Min | VkAggKind::Max => {
                    if let Some(v) = regs[usize::from(a.vreg)] {
                        let is_min = matches!(a.kind, VkAggKind::Min);
                        fold_ext(&mut self.minmax_i[i], &mut self.count[i], v, |cand, cur| {
                            if is_min { cand < cur } else { cand > cur }
                        });
                    }
                }
                VkAggKind::MinF | VkAggKind::MaxF => {
                    if let Some(v) = regs[usize::from(a.vreg)] {
                        let is_min = matches!(a.kind, VkAggKind::MinF);
                        let f = f64::from_bits(v as u64);
                        fold_ext(&mut self.minmax_f[i], &mut self.count[i], f, |cand, cur| {
                            let ord = f8_total_cmp(cand, cur);
                            if is_min { ord.is_lt() } else { ord.is_gt() }
                        });
                    }
                }
            }
        }
        true
    }

    fn write_words(&self, job: &VkJob, out: &mut Vec<i64>) {
        out.push(self.rows as i64);
        for (i, a) in job.aggs.iter().enumerate() {
            match a.kind {
                VkAggKind::CountStar | VkAggKind::Count => {
                    out.push(self.count[i] as i64);
                    out.push(0);
                    out.push(self.count[i] as i64);
                }
                VkAggKind::SumI => {
                    out.push(self.sum_lo[i] as i64);
                    out.push(self.sum_hi[i]);
                    out.push(self.count[i] as i64);
                }
                VkAggKind::SumF => {
                    out.push(self.sum_f[i].to_bits() as i64);
                    out.push(0);
                    out.push(self.count[i] as i64);
                }
                VkAggKind::Min | VkAggKind::Max => {
                    out.push(self.minmax_i[i]);
                    out.push(0);
                    out.push(self.count[i] as i64);
                }
                VkAggKind::MinF | VkAggKind::MaxF => {
                    out.push(self.minmax_f[i].to_bits() as i64);
                    out.push(0);
                    out.push(self.count[i] as i64);
                }
            }
        }
    }
}

fn emulate_vk_job(job: &VkJob, res: &mut VkResult) {
    let naggs = job.aggs.len();
    let mut ungrouped = EmulatedAcc::new(naggs);
    let mut hash_map: BTreeMap<Vec<Option<i64>>, EmulatedAcc> = BTreeMap::new();
    let mut distinct_set: HashSet<Vec<Option<i64>>> = HashSet::new();
    let mut cands: Vec<(i64, i64)> = Vec::new();
    let mut retry = vec![[0u64; SIFT_VK_RETRY_WORDS]; job.granules.len()];
    let mut any_retry = false;

    for (g_idx, g) in job.granules.iter().enumerate() {
        let nrows = (g.nrows as usize).min(SIFT_VK_GRANULE_ROWS);
        for r in 0..nrows {
            if let Some(dead) = &g.dead
                && ((dead[r >> 6] >> (r & 63)) & 1) != 0
            {
                continue;
            }
            let (regs, masks) = match eval_row_ops(job, g, r) {
                Ok(v) => v,
                Err((op_idx, err)) => {
                    res.status = VkStatus::ProgError;
                    res.prog_err = Some((g.id, r as u32, op_idx as u32, err));
                    return;
                }
            };
            if job.where_slot != SIFT_VK_NONE8 && masks[usize::from(job.where_slot)] != Some(true) {
                continue;
            }
            match job.mode {
                VkMode::Ungrouped => {
                    if !ungrouped.fold(job, &regs, &masks) {
                        res.status = VkStatus::NonFinite;
                        return;
                    }
                }
                VkMode::Dense | VkMode::Hash => {
                    let key: Vec<Option<i64>> = job
                        .key_regs
                        .iter()
                        .map(|&kr| regs[usize::from(kr)])
                        .collect();
                    if matches!(job.mode, VkMode::Hash) && matches!(job.finish, VkFinish::Count) {
                        if key.last().is_some_and(Option::is_some) {
                            distinct_set.insert(key);
                        }
                        continue;
                    }
                    if let Some(limit) = job.max_hash_groups
                        && !hash_map.contains_key(&key)
                        && hash_map.len() >= limit
                    {
                        if job.partial {
                            retry[g_idx][r >> 6] |= 1u64 << (r & 63);
                            any_retry = true;
                            continue;
                        }
                        res.status = VkStatus::Overflow;
                        return;
                    }
                    let entry = hash_map
                        .entry(key)
                        .or_insert_with(|| EmulatedAcc::new(naggs));
                    if !entry.fold(job, &regs, &masks) {
                        res.status = VkStatus::NonFinite;
                        return;
                    }
                }
                VkMode::TopN => {
                    let v = regs[usize::from(job.sort_reg)];
                    let mut packed = (u64::from(g.id) << 32) | (r as u64);
                    let sort_key = match v {
                        None => {
                            if !job.topn_nulls {
                                continue;
                            }
                            packed |= 1u64 << 62;
                            0
                        }
                        Some(raw) => {
                            if job.sort_float {
                                ord_u64_of_f64(f64::from_bits(raw as u64)) as i64
                            } else {
                                raw
                            }
                        }
                    };
                    cands.push((sort_key, packed as i64));
                }
            }
        }
    }

    match job.mode {
        VkMode::Ungrouped => {
            ungrouped.write_words(job, &mut res.acc);
            res.ngroups = 1;
        }
        VkMode::Dense => {
            let span0 = job.dense_span[0].max(1) as usize;
            let span1 = if job.key_regs.len() >= 2 {
                job.dense_span[1].max(1) as usize
            } else {
                1
            };
            let total = span0 * span1;
            let stride = 1 + 3 * naggs;
            res.acc = vec![0; total * stride];
            res.ngroups = total as u32;
            for (k, acc) in &hash_map {
                let i0 = match k.first().copied().flatten() {
                    None => span0 - 1,
                    Some(v) => (v - job.dense_kmin[0]).clamp(0, (span0 - 2) as i64) as usize,
                };
                let i1 = if job.key_regs.len() >= 2 {
                    match k.get(1).copied().flatten() {
                        None => span1 - 1,
                        Some(v) => (v - job.dense_kmin[1]).clamp(0, (span1 - 2) as i64) as usize,
                    }
                } else {
                    0
                };
                let slot = i1 * span0 + i0;
                let mut tmp = Vec::with_capacity(stride);
                acc.write_words(job, &mut tmp);
                res.acc[slot * stride..(slot + 1) * stride].copy_from_slice(&tmp);
            }
        }
        VkMode::Hash => {
            if matches!(job.finish, VkFinish::Count) {
                res.distinct = distinct_set.len() as u64;
                return;
            }
            let nkeys = job.key_regs.len();
            let stride = nkeys + 2 + 3 * naggs;
            res.rec_words = stride as u32;
            res.ngroups = hash_map.len() as u32;
            for (k, acc) in &hash_map {
                let mut null_mask = 0u64;
                for (ki, kv) in k.iter().enumerate() {
                    match kv {
                        Some(v) => res.acc.push(*v),
                        None => {
                            null_mask |= 1u64 << ki;
                            res.acc.push(0);
                        }
                    }
                }
                res.acc.push(null_mask as i64);
                acc.write_words(job, &mut res.acc);
            }
            if any_retry {
                res.status = VkStatus::Partial;
                res.retry = retry;
            }
        }
        VkMode::TopN => {
            cands.sort_by(|a, b| {
                if job.topn_desc {
                    b.0.cmp(&a.0)
                } else {
                    a.0.cmp(&b.0)
                }
            });
            cands.truncate(job.topn_k as usize);
            res.cand = cands;
        }
    }
}

#[inline]
fn fold_ext<T: Copy>(slot: &mut T, count: &mut u64, v: T, better: impl FnOnce(T, T) -> bool) {
    if *count == 0 || better(v, *slot) {
        *slot = v;
    }
    *count += 1;
}

#[inline]
fn eval_bin_i64(
    a: Option<i64>,
    b: Option<i64>,
    op: fn(i64, i64) -> Option<i64>,
) -> Result<Option<i64>, VkProgErr> {
    match (a, b) {
        (Some(x), Some(y)) => op(x, y).map(Some).ok_or(VkProgErr::Int8),
        _ => Ok(None),
    }
}

#[inline]
fn eval_un_i64(a: Option<i64>, op: fn(i64) -> Option<i64>) -> Result<Option<i64>, VkProgErr> {
    match a {
        Some(x) => op(x).map(Some).ok_or(VkProgErr::Int8),
        None => Ok(None),
    }
}

type RowEvalOut = ([Option<i64>; 16], [Option<bool>; 16]);

fn eval_row_ops(
    job: &VkJob,
    granule: &crate::vk_types::VkGranule,
    row: usize,
) -> Result<RowEvalOut, (usize, VkProgErr)> {
    let mut regs = [None; 16];
    let mut masks = [None; 16];

    for (idx, op) in job.ops.iter().enumerate() {
        let act = op.act();
        if act != SIFT_VK_NONE8 && masks[usize::from(act)] != Some(true) {
            continue;
        }
        exec_single_op(job, granule, row, op, &mut regs, &mut masks).map_err(|e| (idx, e))?;
    }
    Ok((regs, masks))
}

fn exec_single_op(
    job: &VkJob,
    granule: &crate::vk_types::VkGranule,
    row: usize,
    op: &VkOp,
    regs: &mut [Option<i64>; 16],
    masks: &mut [Option<bool>; 16],
) -> Result<(), VkProgErr> {
    let dst = usize::from(op.dst());
    let s0 = usize::from(op.src0());
    let s1 = usize::from(op.src1());

    match op.opcode_raw() {
        x if x == VkOpCode::LoadCol as u32 => {
            let val = granule
                .cols
                .get(s0)
                .and_then(|c| c.as_ref())
                .and_then(|ch| {
                    let valid = ch
                        .decoded_valid
                        .as_ref()
                        .is_none_or(|v| v.get(row).copied().unwrap_or(false));
                    if !valid {
                        return None;
                    }
                    ch.decoded_vals
                        .as_ref()
                        .and_then(|vals| vals.get(row).copied())
                });
            regs[dst] = val;
        }
        x if x == VkOpCode::LoadConst as u32 => {
            regs[dst] = Some(op.imm_i64());
        }
        x if x == VkOpCode::LoadNull as u32 || x == VkOpCode::InitNull as u32 => {
            regs[dst] = None;
        }
        x if x == VkOpCode::Copy as u32 => {
            regs[dst] = regs[s0];
        }
        x if x == VkOpCode::Add as u32 => {
            regs[dst] = eval_bin_i64(regs[s0], regs[s1], i64::checked_add)?
        }
        x if x == VkOpCode::Sub as u32 => {
            regs[dst] = eval_bin_i64(regs[s0], regs[s1], i64::checked_sub)?
        }
        x if x == VkOpCode::Mul as u32 => {
            regs[dst] = eval_bin_i64(regs[s0], regs[s1], i64::checked_mul)?
        }
        x if x == VkOpCode::Div as u32 => {
            if matches!((regs[s0], regs[s1]), (Some(_), Some(0))) {
                return Err(VkProgErr::Div0);
            }
            regs[dst] = eval_bin_i64(regs[s0], regs[s1], i64::checked_div)?;
        }
        x if x == VkOpCode::Neg as u32 => regs[dst] = eval_un_i64(regs[s0], i64::checked_neg)?,
        x if x == VkOpCode::Abs as u32 => regs[dst] = eval_un_i64(regs[s0], i64::checked_abs)?,
        x if x == VkOpCode::Cmp as u32 => {
            let vtype = (op.aux() >> 8) as u8;
            let cmp_code = (op.aux() & 0xFF) as u8;
            masks[dst] = match (regs[s0], regs[s1]) {
                (Some(a), Some(b)) => Some(eval_cmp(vtype, cmp_code, a, b)),
                _ => None,
            };
        }
        x if x == VkOpCode::IsNull as u32 => {
            masks[dst] = Some(regs[s0].is_none());
        }
        x if x == VkOpCode::MaskAnd as u32 => {
            masks[dst] = match (masks[s0], masks[s1]) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
        }
        x if x == VkOpCode::MaskOr as u32 => {
            masks[dst] = match (masks[s0], masks[s1]) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            };
        }
        x if x == VkOpCode::MaskNot as u32 => {
            masks[dst] = masks[s0].map(|b| !b);
        }
        x if x == VkOpCode::MaskConst as u32 => {
            masks[dst] = Some(op.words[5] != 0);
        }
        x if x == VkOpCode::InSet as u32 => {
            let neg = op.aux() != 0;
            let off = op.words[5] as usize;
            let len = op.words[6] as usize;
            masks[dst] = regs[s0].map(|v| {
                let mut found = false;
                for k in 0..len {
                    let lo = u64::from(job.pool[off + k * 2]);
                    let hi = u64::from(job.pool[off + k * 2 + 1]);
                    let elem = ((hi << 32) | lo) as i64;
                    if elem == v {
                        found = true;
                        break;
                    }
                }
                if neg { !found } else { found }
            });
        }
        _ => {}
    }
    Ok(())
}

fn eval_cmp(vtype: u8, cmp: u8, a: i64, b: i64) -> bool {
    let ord = if vtype == VkValType::F64 as u8 {
        f8_total_cmp(f64::from_bits(a as u64), f64::from_bits(b as u64))
    } else {
        a.cmp(&b)
    };
    match cmp {
        x if x == VkCmpOp::Eq as u8 => ord.is_eq(),
        x if x == VkCmpOp::Ne as u8 => ord.is_ne(),
        x if x == VkCmpOp::Lt as u8 => ord.is_lt(),
        x if x == VkCmpOp::Le as u8 => ord.is_le(),
        x if x == VkCmpOp::Gt as u8 => ord.is_gt(),
        x if x == VkCmpOp::Ge as u8 => ord.is_ge(),
        _ => false,
    }
}
