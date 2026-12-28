//! Pure-Rust ASOF join planner helpers, plan decoding, dim-batch packing, and
//! sans-IO execution state machine (`src/agg/join/asof_run.c`).

pub use crate::analytical_plan::{OID_INT4, OID_INT8};
pub use crate::hybrid_scan::OID_DATE;
pub(crate) use crate::hybrid_scan::OID_TIMESTAMP;
use core::cmp::Ordering;
use sift_abi::pg::TIMESTAMPTZOID;

use crate::join::exec::CSiftAsofStats;
use crate::join::exec::SIFT_ASOF_BACKWARD;
use crate::unnest_exec::opt_bit_at;

pub(crate) const BT_LESS_STRAT: i32 = 1;
pub const BT_LESS_EQUAL_STRAT: i32 = 2;
pub const BT_EQUAL_STRAT: i32 = 3;
pub(crate) const BT_GREATER_EQUAL_STRAT: i32 = 4;
pub const BT_GREATER_STRAT: i32 = 5;

pub const SAC_LE: u32 = 0;
pub(crate) const SAC_LT: u32 = 1;
pub(crate) const SAC_GE: u32 = 2;
pub const SAC_GT: u32 = 3;

pub const ASOF_QUAL_OTHER: u8 = 0;
pub const ASOF_QUAL_KEY_EQ: u8 = 1;
pub const ASOF_QUAL_TS_CMP: u8 = 2;

pub const ASOF_ACT_DONE: i32 = 0;
pub const ASOF_ACT_PULL_FIRST: i32 = 1;
pub const ASOF_ACT_PULL_PENDING: i32 = 2;
pub const ASOF_ACT_PULL_FACT: i32 = 3;
pub const ASOF_ACT_SORT_PUT_FIRST: i32 = 4;
pub const ASOF_ACT_SORT_PUT_CUR: i32 = 5;
pub const ASOF_ACT_SORT_START_MERGE: i32 = 6;
pub const ASOF_ACT_PULL_SORTED: i32 = 7;
pub const ASOF_ACT_PROBE_FIRST: i32 = 8;
pub const ASOF_ACT_PROBE_CUR: i32 = 9;
pub const ASOF_ACT_CLOSE_DONE: i32 = 10;

/// Returns true iff `typid` is a supported 64-bit-ordered ASOF key/timestamp type.
#[inline]
pub const fn asof_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        OID_INT4 | OID_INT8 | OID_DATE | OID_TIMESTAMP | TIMESTAMPTZOID
    )
}

/// Classifies B-tree operator strategies into `(ASOF_QUAL_*, SAC_*)`.
pub fn asof_classify_strategies(strategies: &[i32]) -> (u8, u32) {
    for &st in strategies {
        if st == BT_EQUAL_STRAT {
            return (ASOF_QUAL_KEY_EQ, 0);
        }
        match st {
            BT_LESS_EQUAL_STRAT => return (ASOF_QUAL_TS_CMP, SAC_LE),
            BT_LESS_STRAT => return (ASOF_QUAL_TS_CMP, SAC_LT),
            BT_GREATER_EQUAL_STRAT => return (ASOF_QUAL_TS_CMP, SAC_GE),
            BT_GREATER_STRAT => return (ASOF_QUAL_TS_CMP, SAC_GT),
            _ => {}
        }
    }
    (ASOF_QUAL_OTHER, 0)
}

/// Checks `sift_agg_asof_paths` top-level gate flags.
#[inline]
pub const fn asof_plan_gate_ok(fail_flags: u32) -> bool {
    fail_flags == 0
}

/// Computes `(startup_cost, total_cost)` for `sift_agg_asof_paths`.
#[inline]
pub fn asof_plan_costs(
    fact_rows: f64,
    fact_total_cost: f64,
    dim_tuples: f64,
    joinrel_rows: f64,
    cpu_operator_cost: f64,
    cpu_tuple_cost: f64,
    cpu_index_tuple_cost: f64,
) -> (f64, f64) {
    let n = fact_rows.max(1.0);
    let m = dim_tuples.max(1.0);
    let startup = fact_total_cost + 2.0 * cpu_operator_cost * n * (n + 1.0).log2().ceil();
    let total = startup
        + cpu_tuple_cost * 0.05 * m
        + (cpu_tuple_cost + cpu_index_tuple_cost) * n
        + cpu_tuple_cost * joinrel_rows;
    (startup, total)
}

/// Deduplicates projected dimension columns into `fetch_out[0..nfetch]` and maps
/// each output column to its fetch slot (`-1` for fact columns).
pub(crate) fn asof_dedup_fetch(
    is_dim: &[bool],
    col_attno: &[i16],
    fetch_out: &mut [i16],
    fetch_at_out: &mut [i32],
) -> i32 {
    let nout = is_dim
        .len()
        .min(col_attno.len())
        .min(fetch_out.len())
        .min(fetch_at_out.len());
    let mut nfetch = 0usize;
    for i in 0..nout {
        fetch_at_out[i] = -1;
        if !is_dim[i] {
            continue;
        }
        let att = col_attno[i];
        if let Some(j) = (0..nfetch).find(|&j| fetch_out[j] == att) {
            fetch_at_out[i] = j as i32;
        } else {
            fetch_out[nfetch] = att;
            fetch_at_out[i] = nfetch as i32;
            nfetch += 1;
        }
    }
    nfetch as i32
}

/// Decodes the serialized `ints` plan list from `asof_plan_path`:
/// returns `(lookahead, nfetch)` and fills `dim_out`, `col_out`, `fetch_out`, `fetch_at_out`.
pub fn asof_decode_plan_cols(
    ints: &[i32],
    nout: usize,
    dim_out: &mut [bool],
    col_out: &mut [i16],
    fetch_out: &mut [i16],
    fetch_at_out: &mut [i32],
) -> (bool, i32) {
    let mut at = 13usize;
    let n = nout.min(dim_out.len()).min(col_out.len());
    for i in 0..n {
        if at + 1 < ints.len() {
            dim_out[i] = ints[at] != 0;
            col_out[i] = ints[at + 1] as i16;
        }
        at += 2;
    }
    let nfetch = asof_dedup_fetch(&dim_out[..n], &col_out[..n], fetch_out, fetch_at_out);
    let lookahead = ints.get(at).copied().unwrap_or(0) != 0;
    (lookahead, nfetch)
}

/// Decoded integer column view for packing a dim batch into dense ASOF arrays.
#[derive(Copy, Clone, Debug)]
pub enum IntColSlice<'a> {
    I32(&'a [i32]),
    I64(&'a [i64]),
    Bool(&'a [u8]),
}

impl<'a> IntColSlice<'a> {
    #[inline]
    fn get(&self, idx: usize) -> i64 {
        match *self {
            Self::I32(s) => i64::from(s[idx]),
            Self::I64(s) => s[idx],
            Self::Bool(s) => i64::from(s[idx]),
        }
    }
}

#[derive(Debug)]
pub struct AsofPackDimBatchArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub n_raw: u32,
    pub mask: Option<&'a0 [u64]>,
    pub kv: IntColSlice<'a1>,
    pub k_valid: Option<&'a2 [u64]>,
    pub tv: IntColSlice<'a3>,
    pub t_valid: Option<&'a4 [u64]>,
    pub generation: u64,
    pub out_key: &'a5 mut [i64],
    pub out_ts: &'a6 mut [i64],
    pub out_tag: &'a7 mut [u64],
    pub out_kvalid: &'a8 mut [u64],
    pub out_tvalid: &'a9 mut [u64],
}
/// Packs active rows of a columnar dim batch into dense `(key, ts, tag, kvalid, tvalid)` arrays.
pub fn asof_pack_dim_batch(
    AsofPackDimBatchArgs {
        n_raw,
        mask,
        kv,
        k_valid,
        tv,
        t_valid,
        generation,
        out_key,
        out_ts,
        out_tag,
        out_kvalid,
        out_tvalid,
    }: AsofPackDimBatchArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> u32 {
    out_kvalid.fill(0);
    out_tvalid.fill(0);
    let cap = out_key.len().min(out_ts.len()).min(out_tag.len()) as u32;
    let mut n = 0u32;
    let gen_hi = generation << 32;
    for r in 0..n_raw {
        if let Some(m) = mask
            && ((m[(r >> 6) as usize] >> (r & 63)) & 1) == 0
        {
            continue;
        }
        if n >= cap {
            break;
        }
        let ni = n as usize;
        let ri = r as usize;
        out_key[ni] = kv.get(ri);
        out_ts[ni] = tv.get(ri);
        out_tag[ni] = gen_hi | u64::from(r);
        if opt_bit_at(k_valid, r) {
            out_kvalid[(n >> 6) as usize] |= 1u64 << (n & 63);
        }
        if opt_bit_at(t_valid, r) {
            out_tvalid[(n >> 6) as usize] |= 1u64 << (n & 63);
        }
        n += 1;
    }
    n
}

#[derive(Debug)]
pub struct AsofScatterRowArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub is_dim: &'a0 [bool],
    pub col: &'a1 [i16],
    pub fetch_at: &'a2 [i32],
    pub hit_found: bool,
    pub fact_vals: &'a3 [u64],
    pub fact_nulls: &'a4 [bool],
    pub dim_vals: &'a5 [u64],
    pub dim_nulls: &'a6 [bool],
    pub out_vals: &'a7 mut [u64],
    pub out_nulls: &'a8 mut [bool],
}
/// Scatters one output row from fact values/nulls and optional matched dim values/nulls.
pub fn asof_scatter_row(
    AsofScatterRowArgs {
        is_dim,
        col,
        fetch_at,
        hit_found,
        fact_vals,
        fact_nulls,
        dim_vals,
        dim_nulls,
        out_vals,
        out_nulls,
    }: AsofScatterRowArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) {
    let n = is_dim
        .len()
        .min(col.len())
        .min(fetch_at.len())
        .min(out_vals.len())
        .min(out_nulls.len());
    for i in 0..n {
        if is_dim[i] {
            let fi = fetch_at[i] as usize;
            let is_null = !hit_found || dim_nulls.get(fi).copied().unwrap_or(true);
            out_nulls[i] = is_null;
            out_vals[i] = if is_null {
                0
            } else {
                dim_vals.get(fi).copied().unwrap_or(0)
            };
        } else {
            let ci = (col[i] - 1) as usize;
            let is_null = fact_nulls.get(ci).copied().unwrap_or(true);
            out_nulls[i] = is_null;
            out_vals[i] = if is_null {
                0
            } else {
                fact_vals.get(ci).copied().unwrap_or(0)
            };
        }
    }
}

#[derive(Debug)]
pub struct FactCmpArgs {
    pub ak: i64,
    pub ak_null: bool,
    pub ats: i64,
    pub ats_null: bool,
    pub bk: i64,
    pub bk_null: bool,
    pub bts: i64,
    pub bts_null: bool,
}
/// Ordering of `(k, ts)` with NULLs last (`fact_cmp` in `asof_run.c`).
#[inline]
pub fn fact_cmp(
    FactCmpArgs {
        ak,
        ak_null,
        ats,
        ats_null,
        bk,
        bk_null,
        bts,
        bts_null,
    }: FactCmpArgs,
) -> Ordering {
    if ak_null != bk_null {
        return if ak_null {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if !ak_null && ak != bk {
        return ak.cmp(&bk);
    }
    if ats_null != bts_null {
        return if ats_null {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if ats_null || ats == bts {
        Ordering::Equal
    } else {
        ats.cmp(&bts)
    }
}

#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum DriverPhase {
    Idle = 0,
    AwaitFirst = 1,
    AwaitPending = 2,
    InOrder = 3,
    AwaitFact = 4,
    Sorted = 5,
    Done = 6,
}

/// Sans-IO execution driver for `AggAsof` (`src/agg/join/asof_run.c`).
#[derive(Copy, Clone, Debug)]
pub struct AsofExecDriver {
    lookahead: bool,
    phase: DriverPhase,
    have_prev: bool,
    prev_k: i64,
    prev_ts: i64,
    prev_knull: bool,
    prev_tsnull: bool,
    has_pending: bool,
    pend_k: i64,
    pend_ts: i64,
    pend_knull: bool,
    pend_tsnull: bool,
    fact_eof: bool,
    has_rest: bool,
    need_probe_first: bool,
    stats: CSiftAsofStats,
}

impl AsofExecDriver {
    pub const fn new(lookahead: bool) -> Self {
        Self {
            lookahead,
            phase: DriverPhase::Idle,
            have_prev: false,
            prev_k: 0,
            prev_ts: 0,
            prev_knull: false,
            prev_tsnull: false,
            has_pending: false,
            pend_k: 0,
            pend_ts: 0,
            pend_knull: false,
            pend_tsnull: false,
            fact_eof: false,
            has_rest: false,
            need_probe_first: false,
            stats: CSiftAsofStats {
                fact_rows: 0,
                dim_rows: 0,
                dim_null_rows: 0,
                matched: 0,
            },
        }
    }

    pub fn reset(&mut self) {
        let la = self.lookahead;
        *self = Self::new(la);
    }

    fn record_in_order(&mut self, k: i64, knull: bool, ts: i64, tsnull: bool) -> bool {
        if self.have_prev
            && fact_cmp(FactCmpArgs {
                ak: self.prev_k,
                ak_null: self.prev_knull,
                ats: self.prev_ts,
                ats_null: self.prev_tsnull,
                bk: k,
                bk_null: knull,
                bts: ts,
                bts_null: tsnull,
            }) == Ordering::Greater
        {
            return false;
        }
        self.have_prev = true;
        self.prev_k = k;
        self.prev_knull = knull;
        self.prev_ts = ts;
        self.prev_tsnull = tsnull;
        true
    }

    pub fn add_stats(&mut self, s: CSiftAsofStats) {
        self.stats.fact_rows += s.fact_rows;
        self.stats.dim_rows += s.dim_rows;
        self.stats.dim_null_rows += s.dim_null_rows;
        self.stats.matched += s.matched;
    }

    pub fn explain_stats(&self, live: Option<CSiftAsofStats>) -> (CSiftAsofStats, bool) {
        let mut s = self.stats;
        if let Some(l) = live {
            s.fact_rows += l.fact_rows;
            s.dim_rows += l.dim_rows;
            s.dim_null_rows += l.dim_null_rows;
            s.matched += l.matched;
        }
        (s, self.phase != DriverPhase::Idle || s.fact_rows > 0)
    }

    #[inline]
    pub const fn dir_label(dir: u32) -> &'static str {
        if dir == SIFT_ASOF_BACKWARD {
            "Backward"
        } else {
            "Forward"
        }
    }

    fn finish_in_order(&mut self) -> i32 {
        if self.has_rest {
            self.phase = DriverPhase::Sorted;
            ASOF_ACT_SORT_START_MERGE
        } else {
            self.phase = DriverPhase::Done;
            ASOF_ACT_CLOSE_DONE
        }
    }

    /// Unified event callback: `ev = 0 (first), 1 (pending), 2 (fact), 3 (sorted)`.
    pub fn on_event(
        &mut self,
        ev: i32,
        eof: bool,
        k: i64,
        knull: bool,
        ts: i64,
        tsnull: bool,
    ) -> i32 {
        match ev {
            0 => {
                if eof {
                    self.phase = DriverPhase::Done;
                    return ASOF_ACT_DONE;
                }
                self.have_prev = false;
                self.record_in_order(k, knull, ts, tsnull);
                if self.lookahead {
                    self.phase = DriverPhase::AwaitPending;
                    ASOF_ACT_PULL_PENDING
                } else {
                    self.phase = DriverPhase::InOrder;
                    self.need_probe_first = true;
                    self.next_action()
                }
            }
            1 => {
                self.phase = DriverPhase::InOrder;
                if eof {
                    self.fact_eof = true;
                    self.has_pending = false;
                    self.need_probe_first = true;
                    return self.next_action();
                }
                self.has_pending = true;
                self.pend_k = k;
                self.pend_knull = knull;
                self.pend_ts = ts;
                self.pend_tsnull = tsnull;
                if !self.record_in_order(k, knull, ts, tsnull) {
                    self.has_rest = true;
                    self.need_probe_first = false;
                    return ASOF_ACT_SORT_PUT_FIRST;
                }
                self.need_probe_first = true;
                self.next_action()
            }
            2 => {
                if eof {
                    return self.finish_in_order();
                }
                self.phase = DriverPhase::InOrder;
                if !self.has_rest && self.record_in_order(k, knull, ts, tsnull) {
                    return ASOF_ACT_PROBE_CUR;
                }
                self.has_rest = true;
                ASOF_ACT_SORT_PUT_CUR
            }
            3 => {
                if eof {
                    self.phase = DriverPhase::Done;
                    ASOF_ACT_CLOSE_DONE
                } else {
                    ASOF_ACT_PULL_SORTED
                }
            }
            _ => ASOF_ACT_DONE,
        }
    }

    pub fn next_action(&mut self) -> i32 {
        match self.phase {
            DriverPhase::Idle => {
                self.phase = DriverPhase::AwaitFirst;
                ASOF_ACT_PULL_FIRST
            }
            DriverPhase::AwaitFirst => ASOF_ACT_PULL_FIRST,
            DriverPhase::AwaitPending => ASOF_ACT_PULL_PENDING,
            DriverPhase::InOrder => {
                if self.need_probe_first {
                    self.need_probe_first = false;
                    return ASOF_ACT_PROBE_FIRST;
                }
                if self.has_pending {
                    self.has_pending = false;
                    return self.on_event(
                        2,
                        false,
                        self.pend_k,
                        self.pend_knull,
                        self.pend_ts,
                        self.pend_tsnull,
                    );
                }
                if self.fact_eof {
                    return self.finish_in_order();
                }
                self.phase = DriverPhase::AwaitFact;
                ASOF_ACT_PULL_FACT
            }
            DriverPhase::AwaitFact => ASOF_ACT_PULL_FACT,
            DriverPhase::Sorted => ASOF_ACT_PULL_SORTED,
            DriverPhase::Done => ASOF_ACT_DONE,
        }
    }
}
