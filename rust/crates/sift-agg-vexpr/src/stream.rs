//! Safe streaming aggregate planner, spec builder, datum classifier, and
//! batch feed orchestration moved out of `src/agg/stream.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

pub use crate::approx::{OID_DATE, OID_INT2, OID_INT4, OID_INT8};
pub use crate::ast::{OID_FLOAT8, OID_NUMERIC};
use crate::cal::{USECS_PER_DAY, USECS_PER_HOUR, USECS_PER_MINUTE, USECS_PER_SECOND};

pub use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};

pub use sift_abi::agg::{SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64};

pub(crate) const SIFT_OPEN_OPS: f64 = 40000.0;

#[inline]
pub fn classify_stream_agg(name: &str, aggstar: bool) -> Option<i32> {
    let kind = match name {
        "count" => {
            if aggstar {
                SAGG_COUNT_STAR
            } else {
                SAGG_COUNT
            }
        }
        "sum" => SAGG_SUM,
        "avg" => SAGG_AVG,
        "min" => SAGG_MIN,
        "max" => SAGG_MAX,
        _ => return None,
    };
    Some(kind as i32)
}

#[inline]
pub(crate) fn stream_key_type_ok(vec_type: u32) -> bool {
    vec_type == SVEC_I32 || vec_type == SVEC_I64
}

#[inline]
pub(crate) fn stream_value_type_ok(vec_type: u32, typid: u32) -> bool {
    stream_key_type_ok(vec_type)
        || vec_type == SVEC_NUM64
        || (vec_type == SVEC_F64 && typid == OID_FLOAT8)
}

/// Expected PostgreSQL result OID for a streaming aggregate over a column (`InvalidOid` = 0).
#[inline]
pub fn stream_result_type(kind: i32, typid: u32, vec_type: u32) -> u32 {
    let is_num = vec_type == SVEC_NUM64;
    let summable = matches!(typid, OID_INT2 | OID_INT4 | OID_INT8 | OID_FLOAT8) || is_num;
    match u32::try_from(kind) {
        Ok(SAGG_COUNT) => OID_INT8,
        Ok(SAGG_SUM) => {
            if !summable {
                0
            } else if typid == OID_FLOAT8 {
                OID_FLOAT8
            } else if is_num || typid == OID_INT8 {
                OID_NUMERIC
            } else {
                OID_INT8
            }
        }
        Ok(SAGG_AVG) => {
            if !summable {
                0
            } else if typid == OID_FLOAT8 {
                OID_FLOAT8
            } else {
                OID_NUMERIC
            }
        }
        _ => typid,
    }
}

/// Maps `date_trunc` fixed-width unit names to `(stride_us, origin_us)`.
#[inline]
pub fn date_trunc_fixed_bin(unit: &str) -> Option<(i64, i64)> {
    match unit {
        "second" => Some((USECS_PER_SECOND, 0)),
        "minute" => Some((USECS_PER_MINUTE, 0)),
        "hour" => Some((USECS_PER_HOUR, 0)),
        "day" => Some((USECS_PER_DAY, 0)),
        "week" => Some((7 * USECS_PER_DAY, 366 * USECS_PER_DAY)),
        _ => None,
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StreamKeyWidth {
    I16,
    I32,
    I64,
}

#[inline]
pub fn stream_key_width(typid: u32) -> StreamKeyWidth {
    match typid {
        OID_INT2 => StreamKeyWidth::I16,
        OID_INT4 | OID_DATE => StreamKeyWidth::I32,
        _ => StreamKeyWidth::I64,
    }
}

/// Classification of how to materialize a streaming aggregate slot into a PG `Datum`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum StreamDatumPlan {
    Null,
    Count(i64),
    NanNumeric,
    OverflowFloat8,
    OverflowBigint,
    Float8(f64),
    Int64(i64),
    NumericSum,
    NumericAvg,
    NumericMinMax(i64),
    IntKeyMinMax(i64),
}

#[derive(Debug)]
pub struct PlanStreamDatumArgs {
    pub kind: i32,
    pub restype: u32,
    pub is_f64: bool,
    pub has_val: bool,
    pub group_rows: u64,
    pub v_n: u64,
    pub v_n_nan: u64,
    pub v_sum_lo: u64,
    pub v_sum_hi: i64,
    pub v_min: i64,
    pub v_max: i64,
    pub v_fsum: f64,
    pub v_fsum_overflow: bool,
    pub v_fmin: f64,
    pub v_fmax: f64,
}
pub fn plan_stream_datum(
    PlanStreamDatumArgs {
        kind,
        restype,
        is_f64,
        has_val,
        group_rows,
        v_n,
        v_n_nan,
        v_sum_lo,
        v_sum_hi,
        v_min,
        v_max,
        v_fsum,
        v_fsum_overflow,
        v_fmin,
        v_fmax,
    }: PlanStreamDatumArgs,
) -> StreamDatumPlan {
    if kind == SAGG_COUNT_STAR as i32 || kind == SAGG_COUNT as i32 {
        let count = if has_val { v_n } else { group_rows };
        return StreamDatumPlan::Count(count as i64);
    }
    if v_n == 0 {
        return StreamDatumPlan::Null;
    }
    if v_n_nan > 0 && (kind != SAGG_MIN as i32 || v_n_nan == v_n) {
        return StreamDatumPlan::NanNumeric;
    }
    match u32::try_from(kind) {
        Ok(SAGG_SUM) => {
            if is_f64 {
                if v_fsum_overflow {
                    StreamDatumPlan::OverflowFloat8
                } else {
                    StreamDatumPlan::Float8(v_fsum)
                }
            } else if restype == OID_NUMERIC {
                StreamDatumPlan::NumericSum
            } else {
                let sign_ext = if (v_sum_lo as i64) < 0 { -1i64 } else { 0i64 };
                if v_sum_hi != sign_ext {
                    StreamDatumPlan::OverflowBigint
                } else {
                    StreamDatumPlan::Int64(v_sum_lo as i64)
                }
            }
        }
        Ok(SAGG_AVG) => {
            if is_f64 {
                if v_fsum_overflow {
                    StreamDatumPlan::OverflowFloat8
                } else {
                    StreamDatumPlan::Float8(v_fsum / (v_n as f64))
                }
            } else {
                StreamDatumPlan::NumericAvg
            }
        }
        _ => {
            let pick_min = kind == SAGG_MIN as i32;
            if is_f64 {
                StreamDatumPlan::Float8(if pick_min { v_fmin } else { v_fmax })
            } else {
                let bound = if pick_min { v_min } else { v_max };
                if restype == OID_NUMERIC {
                    StreamDatumPlan::NumericMinMax(bound)
                } else {
                    StreamDatumPlan::IntKeyMinMax(bound)
                }
            }
        }
    }
}

/// Fills `SiftBatchSel` mask from optional `src_mask` for `n` rows; returns `(n_active, all_active)`.
pub fn fill_stream_batch_sel(
    dst_mask: &mut [u64],
    src_mask: Option<&[u64]>,
    n: u16,
) -> (u16, bool) {
    for w in dst_mask.iter_mut() {
        *w = 0;
    }
    let words = (n as usize).div_ceil(64);
    if let Some(src) = src_mask {
        let lim = words.min(dst_mask.len()).min(src.len());
        dst_mask[..lim].copy_from_slice(&src[..lim]);
    } else {
        for i in 0..(n as usize) {
            dst_mask[i >> 6] |= 1u64 << (i & 63);
        }
    }
    let mut active = 0u32;
    for &w in &dst_mask[..words.min(dst_mask.len())] {
        active += w.count_ones();
    }
    let a = active as u16;
    (a, a == n)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StreamValSpec {
    pub slot: i32,
    pub filter: i32,
    pub typid: u32,
    pub scale: i32,
    pub is_f64: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StreamAggSpec {
    pub kind: i32,
    pub restype: u32,
    pub val: i32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StreamBinSpec {
    pub key: i32,
    pub stride_us: i64,
    pub origin: i64,
}

/// Computes streaming aggregate startup and total costs.
#[inline]
pub fn compute_stream_costs(
    open: f64,
    scan: f64,
    cached: f64,
    groups: f64,
    cpu_operator_cost: f64,
    cpu_tuple_cost: f64,
) -> (f64, f64) {
    let saving = SIFT_OPEN_OPS * cpu_operator_cost - cached;
    let adj_open = open - saving;
    let adj_scan = scan + cpu_tuple_cost * groups - saving;
    let startup = adj_open + (adj_scan - adj_open) / groups.max(1.0);
    (startup, adj_scan)
}

/// Computes `parallel_safe` for a streaming aggregate path.
#[inline]
pub fn stream_is_parallel_safe(
    base_safe: bool,
    exact_float: bool,
    aggs: &[StreamAggSpec],
    vals: &[StreamValSpec],
) -> bool {
    if !base_safe {
        return false;
    }
    if exact_float {
        for a in aggs {
            if (a.kind == SAGG_SUM as i32 || a.kind == SAGG_AVG as i32)
                && a.val >= 0
                && vals.get(a.val as usize).is_some_and(|v| v.is_f64)
            {
                return false;
            }
        }
    }
    true
}

/// Pure spec-building helper that deduplicates value slots and validates bins/aggs.
#[derive(Clone, Debug, Default)]
pub struct StreamSpecState {
    pub key_slots: Vec<i32>,
    pub key_typids: Vec<u32>,
    pub bins: Vec<StreamBinSpec>,
    pub vals: Vec<StreamValSpec>,
    pub aggs: Vec<StreamAggSpec>,
}

impl StreamSpecState {
    pub fn add_key(
        &mut self,
        slot: i32,
        vec_type: u32,
        typid: u32,
        bin: Option<(i64, i64)>,
    ) -> bool {
        if slot < 0 || !stream_key_type_ok(vec_type) {
            return false;
        }
        if let Some((stride_us, origin)) = bin {
            self.bins.push(StreamBinSpec {
                key: self.key_slots.len() as i32,
                stride_us,
                origin,
            });
        }
        self.key_slots.push(slot);
        self.key_typids.push(typid);
        true
    }

    pub fn bins_valid(&self) -> bool {
        let last_key = (self.key_slots.len() as i32) - 1;
        self.bins.iter().all(|b| b.key == last_key)
    }

    pub(crate) fn intern_val(
        &mut self,
        slot: i32,
        filter: i32,
        typid: u32,
        scale: i32,
        is_f64: bool,
    ) -> i32 {
        for (i, v) in self.vals.iter().enumerate() {
            if v.slot == slot && v.filter == filter {
                return i as i32;
            }
        }
        let idx = self.vals.len() as i32;
        self.vals.push(StreamValSpec {
            slot,
            filter,
            typid,
            scale,
            is_f64,
        });
        idx
    }

    pub fn add_agg_count_star(&mut self, restype: u32, nargs: i32, filter: i32) -> bool {
        if nargs != 0 || restype != OID_INT8 {
            return false;
        }
        let val = if filter < 0 {
            -1
        } else {
            self.intern_val(-1, filter, 0, 0, false)
        };
        self.aggs.push(StreamAggSpec {
            kind: SAGG_COUNT_STAR as i32,
            restype,
            val,
        });
        true
    }

    pub fn add_agg_unary(
        &mut self,
        kind: i32,
        restype: u32,
        slot: i32,
        vec_type: u32,
        typid: u32,
        scale: i32,
        filter: i32,
    ) -> bool {
        if slot < 0 || !stream_value_type_ok(vec_type, typid) {
            return false;
        }
        if stream_result_type(kind, typid, vec_type) != restype {
            return false;
        }
        let val = self.intern_val(slot, filter, typid, scale, vec_type == SVEC_F64);
        self.aggs.push(StreamAggSpec { kind, restype, val });
        true
    }
}

/// Decoded key metadata returned by `StreamHost::spec_read_key`.
#[derive(Copy, Clone, Debug)]
pub struct RawKeyInfo {
    pub slot: i32,
    pub vec_type: u32,
    pub typid: u32,
    pub bin: Option<(i64, i64)>,
}

/// Abstract host for streaming aggregate planning, spec construction, feed loop, and emission.
pub trait StreamHost {
    type Err;

    fn plan_eligible(&mut self) -> Result<bool, Self::Err>;
    fn plan_nsources(&mut self) -> Result<usize, Self::Err>;
    fn plan_source_usable_ordered(&mut self, idx: usize) -> Result<bool, Self::Err>;
    fn plan_try_source(&mut self, idx: usize) -> Result<(), Self::Err>;

    fn spec_counts(&mut self) -> Result<(usize, usize), Self::Err>;
    fn spec_alloc(&mut self, nkeys: usize, naggs: usize) -> Result<(), Self::Err>;
    fn spec_read_key(&mut self, i: usize) -> Result<Option<RawKeyInfo>, Self::Err>;
    fn spec_read_agg(&mut self, j: usize) -> Result<Option<RawAggInfo>, Self::Err>;
    fn spec_intern_filter(&mut self, filter_ptr: usize) -> Result<i32, Self::Err>;
    fn spec_commit(&mut self, st: &StreamSpecState) -> Result<(), Self::Err>;
}

#[derive(Copy, Clone, Debug)]
pub struct RawAggInfo {
    pub kind: i32,
    pub restype: u32,
    pub nargs: i32,
    pub filter_ptr: usize,
    pub arg_slot: i32,
    pub arg_vec_type: u32,
    pub arg_typid: u32,
    pub arg_scale: i32,
}

/// Builds and validates a `SiftAggStreamSpec` in safe Rust (`sift_agg_stream_spec`).
pub fn build_stream_spec<H: StreamHost>(h: &mut H) -> Result<bool, H::Err> {
    let (nkeys, naggs) = h.spec_counts()?;
    if nkeys == 0 || naggs == 0 {
        return Ok(false);
    }
    h.spec_alloc(nkeys, naggs)?;
    let mut state = StreamSpecState::default();
    for i in 0..nkeys {
        let Some(k) = h.spec_read_key(i)? else {
            return Ok(false);
        };
        if !state.add_key(k.slot, k.vec_type, k.typid, k.bin) {
            return Ok(false);
        }
    }
    if !state.bins_valid() {
        return Ok(false);
    }
    for j in 0..naggs {
        let Some(info) = h.spec_read_agg(j)? else {
            return Ok(false);
        };
        let filter = if info.filter_ptr == 0 {
            -1
        } else {
            h.spec_intern_filter(info.filter_ptr)?
        };
        let ok = if info.kind == SAGG_COUNT_STAR as i32 {
            state.add_agg_count_star(info.restype, info.nargs, filter)
        } else {
            state.add_agg_unary(
                info.kind,
                info.restype,
                info.arg_slot,
                info.arg_vec_type,
                info.arg_typid,
                info.arg_scale,
                filter,
            )
        };
        if !ok {
            return Ok(false);
        }
    }
    if state.aggs.is_empty() {
        return Ok(false);
    }
    h.spec_commit(&state)?;
    Ok(true)
}

/// Orchestrates `sift_agg_stream_upper_paths`.
pub fn run_stream_upper_paths<H: StreamHost>(h: &mut H) -> Result<(), H::Err> {
    if !h.plan_eligible()? {
        return Ok(());
    }
    let nsrc = h.plan_nsources()?;
    for i in 0..nsrc {
        if h.plan_source_usable_ordered(i)? {
            h.plan_try_source(i)?;
        }
    }
    Ok(())
}
