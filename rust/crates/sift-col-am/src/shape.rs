//! Pure-Rust range and network containment integer-lane encoding and predicate plan builder
//! (`src/col/shape.c`, `flip7_core_root/col_shape.rs`).

use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_LE, SIFT_COLOP_LT,
    SIFT_COLOP_NE, SIFT_COLOP_NOTNULL,
};

pub use crate::pg::{DATEOID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

pub const SPAN_FIT: i64 = 1i64 << 62;
pub const SPAN_NONE: i64 = i64::MAX;
pub const SPAN_NEVER: i64 = i64::MIN;
pub const NET_W4: i32 = 32;
pub const NET_W6: i32 = 62;
pub const SHAPE_PREDS_CAP: usize = 4;

pub const INETOID: u32 = 869;
pub const CIDROID: u32 = 650;

pub const DATEVAL_NOBEGIN: i64 = i32::MIN as i64;
pub const DATEVAL_NOEND: i64 = i32::MAX as i64;

pub const COLOP_EQ: i32 = SIFT_COLOP_EQ as i32;
pub const COLOP_LT: i32 = SIFT_COLOP_LT as i32;
pub const COLOP_LE: i32 = SIFT_COLOP_LE as i32;
pub const COLOP_GT: i32 = SIFT_COLOP_GT as i32;
pub const COLOP_GE: i32 = SIFT_COLOP_GE as i32;
pub const COLOP_IN: i32 = SIFT_COLOP_IN as i32;
pub const COLOP_NOTNULL: i32 = SIFT_COLOP_NOTNULL as i32;
pub const COLOP_NE: i32 = SIFT_COLOP_NE as i32;

pub const COLW_NONE: i32 = 0;
pub const COLW_NONNULL: i32 = 2;
pub const COLW_SHAPE: i32 = 6;

pub const COLW_R_CONTAINS: i32 = 16;
pub const COLW_R_CONTAINED: i32 = 17;
pub const COLW_R_OVERLAPS: i32 = 18;
pub const COLW_R_BEFORE: i32 = 19;
pub const COLW_R_AFTER: i32 = 20;
pub const COLW_R_OVERLEFT: i32 = 21;
pub const COLW_R_OVERRIGHT: i32 = 22;
pub const COLW_R_ADJACENT: i32 = 23;
pub const COLW_R_ELEM: i32 = 24;
pub const COLW_N_SUB: i32 = 25;
pub const COLW_N_SUBEQ: i32 = 26;
pub const COLW_N_SUP: i32 = 27;
pub const COLW_N_SUPEQ: i32 = 28;
pub const COLW_N_OVERLAP: i32 = 29;
pub const COLW_R_EQ: i32 = 30;
pub const COLW_N_EQ: i32 = 31;
pub const COLW_R_UNARY: i32 = 32;
pub const COLW_R_EMPTY: i32 = 32;
pub const COLW_R_NONEMPTY: i32 = 33;
pub const COLW_R_LOWER_INF: i32 = 34;
pub const COLW_R_LOWER_FIN: i32 = 35;
pub const COLW_R_UPPER_INF: i32 = 36;
pub const COLW_R_UPPER_FIN: i32 = 37;
pub const COLW_R_LOWER_INC: i32 = 38;
pub const COLW_R_LOWER_EXC: i32 = 39;
pub const COLW_R_UPPER_INC: i32 = 40;
pub const COLW_R_UPPER_EXC: i32 = 41;

#[inline]
pub const fn net_width(is_v4: bool) -> i32 {
    if is_v4 { NET_W4 } else { NET_W6 }
}

/// Computes binary-trie DFS `(node, subtree_lo, subtree_hi)` key for an IPv4/IPv6 prefix.
pub const fn net_node(is_v4: bool, t: u64, depth: i32) -> (i64, i64, i64) {
    let w = net_width(is_v4);
    let clamped = if depth < w { depth } else { w };
    let h = (w - clamped) as u32;
    let first = (t >> h) << h;
    let off: i64 = if is_v4 { 0 } else { i64::MIN };
    let lo = ((2u64.wrapping_mul(first).wrapping_add(1)) as i64).wrapping_add(off);
    let span = (1u64 << h).wrapping_sub(1);
    let hi = ((2u64
        .wrapping_mul(first)
        .wrapping_add(2u64.wrapping_mul(span))
        .wrapping_add(1)) as i64)
        .wrapping_add(off);
    let node = ((2u64.wrapping_mul(first).wrapping_add(1u64 << h)) as i64).wrapping_add(off);
    (node, lo, hi)
}

/// Extracts IPv4 host bits below the prefix length.
#[inline]
pub const fn inet_v4_host_bits(prefix: u64, bits: i32) -> i64 {
    let clamped = if bits < NET_W4 { bits } else { NET_W4 };
    let h = (NET_W4 - clamped) as u32;
    let mask = if h >= 64 { u64::MAX } else { (1u64 << h) - 1 };
    (prefix & mask) as i64
}

/// Encodes range bounds into `(first, last)` integer-lane endpoints; returns `None` on overflow.
pub const fn encode_range_span(
    empty: bool,
    lo_inf: bool,
    lo_inc: bool,
    lo_val: i64,
    hi_inf: bool,
    hi_inc: bool,
    hi_val: i64,
) -> Option<(i64, i64)> {
    if empty {
        return Some((SPAN_NONE, SPAN_NEVER));
    }
    let mut first = i64::MIN;
    let mut last = i64::MAX;
    if !lo_inf {
        if lo_val <= -SPAN_FIT || lo_val >= SPAN_FIT {
            return None;
        }
        first = 2 * lo_val + if lo_inc { 0 } else { 1 };
    }
    if !hi_inf {
        if hi_val <= -SPAN_FIT || hi_val >= SPAN_FIT {
            return None;
        }
        last = 2 * hi_val - if hi_inc { 0 } else { 1 };
    }
    Some((first, last))
}

/// One pure predicate descriptor inside a [`ShapePlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapePredSpec {
    Scalar { col: i32, op: i32, key: i64 },
    NotNull { col: i32 },
    Ancestors { col: i32, count: usize },
}

/// Pure-Rust representation of compiled shape predicates (mapped to `SiftColShape` at FFI edge).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapePlan {
    pub verdict: i32,
    pub nalt: usize,
    pub alts: [Vec<ShapePredSpec>; 2],
    pub anc: Vec<i64>,
    pub decide_all: bool,
    pub decide_rows: bool,
    pub unary: bool,
    pub negate: bool,
    pub parity: i32,
}

impl ShapePlan {
    fn new() -> Self {
        Self {
            verdict: COLW_SHAPE,
            nalt: 1,
            alts: [Vec::new(), Vec::new()],
            anc: Vec::new(),
            decide_all: false,
            decide_rows: false,
            unary: false,
            negate: false,
            parity: 0,
        }
    }

    fn push(&mut self, alt: usize, col: i32, op: i32, key: i64) {
        self.alts[alt].push(ShapePredSpec::Scalar { col, op, key });
    }

    fn push_between(&mut self, alt: usize, col: i32, lo: i64, hi: i64) {
        if lo > i64::MIN {
            self.push(alt, col, COLOP_GE, lo);
        }
        if hi < i64::MAX {
            self.push(alt, col, COLOP_LE, hi);
        }
    }

    fn push_pair(&mut self, c0: i32, op0: i32, v0: i64, c1: i32, op1: i32, v1: i64) {
        self.push(0, c0, op0, v0);
        self.push(0, c1, op1, v1);
    }

    fn push_notnull_parity(&mut self, col: i32) {
        self.alts[0].push(ShapePredSpec::NotNull { col });
        self.parity = col;
    }

    fn push_ancestors(&mut self, alt: usize, lane: i32, is_v4: bool, prefix: u64, maxdepth: i32) {
        let n = maxdepth.min(net_width(is_v4));
        self.anc.clear();
        for d in 0..=n {
            let (node, _, _) = net_node(is_v4, prefix, d);
            self.anc.push(node);
        }
        self.alts[alt].push(ShapePredSpec::Ancestors {
            col: lane,
            count: (n + 1) as usize,
        });
    }
}

/// Builds a [`ShapePlan`] for a unary range predicate (`COLW_R_EMPTY..=COLW_R_UPPER_EXC`).
pub fn build_unary_plan(col: i32, elem_oid: u32, op: i32) -> ShapePlan {
    let mut p = ShapePlan::new();
    let s = col + 1;
    let e = col + 2;
    let continuous = elem_oid != INT4OID && elem_oid != INT8OID && elem_oid != DATEOID;
    p.unary = true;
    p.negate = matches!(
        op,
        COLW_R_NONEMPTY | COLW_R_LOWER_FIN | COLW_R_UPPER_FIN | COLW_R_LOWER_EXC | COLW_R_UPPER_EXC
    );
    match op {
        COLW_R_EMPTY => p.push(0, s, COLOP_EQ, SPAN_NONE),
        COLW_R_NONEMPTY => p.push(0, s, COLOP_LT, SPAN_NONE),
        COLW_R_LOWER_INF => p.push(0, s, COLOP_EQ, i64::MIN),
        COLW_R_LOWER_FIN => p.push(0, s, COLOP_GT, i64::MIN),
        COLW_R_UPPER_INF => p.push(0, e, COLOP_EQ, i64::MAX),
        COLW_R_UPPER_FIN => p.push(0, e, COLOP_LT, i64::MAX),
        COLW_R_LOWER_INC => {
            p.push(0, s, COLOP_GT, i64::MIN);
            p.push(0, s, COLOP_LT, SPAN_NONE);
            if elem_oid == DATEOID {
                p.push(0, s, COLOP_NE, 2 * DATEVAL_NOBEGIN + 1);
            }
            p.parity = if continuous { s } else { 0 };
        }
        COLW_R_LOWER_EXC => {
            if continuous {
                p.push_notnull_parity(s);
            } else {
                p.nalt = 2;
                if elem_oid == DATEOID {
                    p.push_pair(
                        s,
                        COLOP_LE,
                        2 * DATEVAL_NOBEGIN + 1,
                        s,
                        COLOP_NE,
                        2 * DATEVAL_NOBEGIN,
                    );
                } else {
                    p.push(0, s, COLOP_EQ, i64::MIN);
                }
                p.push(1, s, COLOP_EQ, SPAN_NONE);
            }
        }
        COLW_R_UPPER_INC => {
            if elem_oid == INT4OID || elem_oid == INT8OID {
                p.verdict = COLW_NONE;
            } else if elem_oid == DATEOID {
                p.push(0, e, COLOP_EQ, 2 * DATEVAL_NOEND);
            } else {
                p.push(0, e, COLOP_GT, SPAN_NEVER);
                p.parity = e;
            }
        }
        COLW_R_UPPER_EXC => {
            if elem_oid == INT4OID || elem_oid == INT8OID {
                p.verdict = COLW_NONNULL;
            } else if elem_oid == DATEOID {
                p.push(0, e, COLOP_NE, 2 * DATEVAL_NOEND);
            } else {
                p.push_notnull_parity(e);
            }
        }
        _ => {}
    }
    p
}

/// Builds a [`ShapePlan`] for an IPv4/IPv6 network containment predicate.
pub fn build_inet_plan(col: i32, mut op: i32, is_v4: bool, bits: i32, prefix: u64) -> ShapePlan {
    let mut p = ShapePlan::new();
    let lane = col + 1;
    let (node, lo, hi) = net_node(is_v4, prefix, bits);
    let decide_rows = !is_v4 && (bits >= NET_W6 || op == COLW_N_EQ);
    p.decide_rows = decide_rows;
    if decide_rows {
        if op == COLW_N_SUB {
            op = COLW_N_SUBEQ;
        } else if op == COLW_N_SUP {
            op = COLW_N_SUPEQ;
        }
    }
    match op {
        COLW_N_EQ => {
            p.push(0, lane, COLOP_EQ, node);
            if is_v4 {
                p.push(0, lane + 1, COLOP_EQ, inet_v4_host_bits(prefix, bits));
            }
        }
        COLW_N_SUBEQ => p.push_between(0, lane, lo, hi),
        COLW_N_SUB => {
            p.nalt = 0;
            if lo < node {
                let alt = p.nalt;
                p.nalt += 1;
                p.push_between(alt, lane, lo, node - 1);
            }
            if node < hi {
                let alt = p.nalt;
                p.nalt += 1;
                p.push_between(alt, lane, node + 1, hi);
            }
        }
        COLW_N_SUPEQ => p.push_ancestors(0, lane, is_v4, prefix, bits),
        COLW_N_SUP => {
            if bits == 0 {
                p.nalt = 0;
            } else {
                p.push_ancestors(0, lane, is_v4, prefix, bits - 1);
            }
        }
        COLW_N_OVERLAP => {
            p.push_between(0, lane, lo, hi);
            if bits > 0 {
                p.nalt = 2;
                p.push_ancestors(1, lane, is_v4, prefix, bits - i32::from(!decide_rows));
            }
        }
        _ => {}
    }
    p
}

/// Builds a [`ShapePlan`] for a binary range predicate (`COLW_R_CONTAINS..=COLW_R_EQ`).
pub fn build_range_plan(col: i32, op: i32, fits: bool, empty: bool, lc: i64, uc: i64) -> ShapePlan {
    let mut p = ShapePlan::new();
    if !fits {
        p.decide_all = true;
        return p;
    }
    if empty && op != COLW_R_EQ {
        if op == COLW_R_CONTAINS {
            p.verdict = COLW_NONNULL;
        } else if op == COLW_R_CONTAINED {
            p.push(0, col + 2, COLOP_LE, SPAN_NEVER);
        } else {
            p.verdict = COLW_NONE;
        }
        return p;
    }
    let s = col + 1;
    let e = col + 2;
    match op {
        COLW_R_CONTAINS => p.push_pair(s, COLOP_LE, lc, e, COLOP_GE, uc),
        COLW_R_ELEM => p.push_pair(s, COLOP_LE, lc, e, COLOP_GE, lc),
        COLW_R_EQ => {
            p.push_between(0, s, lc, lc);
            p.push_between(0, e, uc, uc);
        }
        COLW_R_CONTAINED => p.push_pair(s, COLOP_GE, lc, e, COLOP_LE, uc),
        COLW_R_OVERLAPS => {
            p.push_pair(s, COLOP_LE, uc, e, COLOP_GE, lc);
            if uc == i64::MAX && lc == i64::MIN {
                p.push(0, e, COLOP_GT, SPAN_NEVER);
            }
        }
        COLW_R_BEFORE => p.push_pair(e, COLOP_GT, SPAN_NEVER, e, COLOP_LT, lc),
        COLW_R_AFTER => p.push_pair(s, COLOP_LT, SPAN_NONE, s, COLOP_GT, uc),
        COLW_R_OVERLEFT => p.push_pair(e, COLOP_GT, SPAN_NEVER, e, COLOP_LE, uc),
        COLW_R_OVERRIGHT => p.push_pair(s, COLOP_LT, SPAN_NONE, s, COLOP_GE, lc),
        COLW_R_ADJACENT => {
            p.nalt = 0;
            if lc > i64::MIN {
                let alt = p.nalt;
                p.nalt += 1;
                p.push(alt, e, COLOP_EQ, lc - 1);
            }
            if uc < i64::MAX {
                let alt = p.nalt;
                p.nalt += 1;
                p.push(alt, s, COLOP_EQ, uc + 1);
            }
        }
        _ => {}
    }
    p
}

/// Clears selection bits in `bits` for rows whose parity lane value matches `negate`.
pub fn filter_parity_bits(vals: &[i64], row_indices: &[u32], negate: bool, bits: &mut [u64]) {
    for (&val, &row_idx) in vals.iter().zip(row_indices.iter()) {
        let is_inc = (val & 1) == 0 && val != i64::MIN;
        if is_inc == negate {
            let r = row_idx as usize;
            bits[r / 64] &= !(1u64 << (r & 63));
        }
    }
}

/// Bitwise OR `src` into `dst`.
pub fn bitmap_or_into(dst: &mut [u64], src: &[u64]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d |= s;
    }
}

/// Bitwise AND-NOT `src` out of `dst`.
pub fn bitmap_andnot_into(dst: &mut [u64], src: &[u64]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d &= !s;
    }
}
