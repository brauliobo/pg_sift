//! Safe planner IR evaluators and stateful walkers for CTE read/left/series
//! proofs, lateral inlining/mapping/placement, and top-level aggregate plan
//! compilation/costing.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) consumed through thin FFI shims
//! in `sift-ffi::f2f_scope_unnest_ffi`.

pub mod lateral;
pub mod lateral_engine;
pub mod left_engine;
pub mod left_lat_engine;
pub mod left_spine;
pub mod pg_host;
pub mod plan_core;
pub mod read_engine;
pub mod read_engine_props;
pub mod read_walk;
pub mod read_walk_from;
pub mod series;
pub mod series_engine;

/// Stride (in `u32` words) of a flattened FROM/JOIN tree node.
pub const FROM_NODE_STRIDE: usize = 4;

/// Node kind tags in word 0 (`w0 & 0xF`).
pub const FROM_KIND_OTHER: u32 = 0;
pub const FROM_KIND_REF: u32 = 1;
pub const FROM_KIND_FROM: u32 = 2;
pub const FROM_KIND_JOIN: u32 = 3;

/// Join type tags in word 0 (`(w0 >> 4) & 0xF`).
pub const JOIN_KIND_INNER: u32 = 0;
pub const JOIN_KIND_LEFT: u32 = 1;
pub const JOIN_KIND_FULL: u32 = 2;
pub const JOIN_KIND_RIGHT: u32 = 3;
pub const JOIN_KIND_OTHER: u32 = 4;

/// Per-node boolean flags in word 0 (`w0 >> 8`).
pub const FN_HAS_QUALS: u32 = 1 << 0;
pub const FN_TRUE_QUALS: u32 = 1 << 1;
pub const FN_NO_ALIAS_USING: u32 = 1 << 2;
pub const FN_IS_REL: u32 = 1 << 3;
pub const FN_IS_FN_ROWS: u32 = 1 << 4;
pub const FN_IS_LAT_FN: u32 = 1 << 5;
pub const FN_LEFT_SPINE_OK: u32 = 1 << 6;
pub const FN_LAT_NONEMPTY: u32 = 1 << 7;

/// Packed structural query flags (`u64`) shared across CTE/lateral C extractors.
pub const QF_SELECT: u64 = 1 << 0;
pub const QF_SETOP: u64 = 1 << 1;
pub const QF_LIMIT: u64 = 1 << 2;
pub const QF_OFFSET: u64 = 1 << 3;
pub const QF_HAVING: u64 = 1 << 4;
pub const QF_HAS_JT: u64 = 1 << 5;
pub const QF_JT_QUALS: u64 = 1 << 6;
pub const QF_HAS_AGGS: u64 = 1 << 7;
pub const QF_GROUP: u64 = 1 << 8;
pub const QF_GSETS: u64 = 1 << 9;
pub const QF_WINDOW: u64 = 1 << 10;
pub const QF_DISTINCT: u64 = 1 << 11;
pub const QF_SUBLINKS: u64 = 1 << 12;
pub const QF_ROWMARKS: u64 = 1 << 13;
pub const QF_TARGET_SRFS: u64 = 1 << 14;
pub const QF_CTES: u64 = 1 << 15;
pub const QF_SORT: u64 = 1 << 16;
pub const QF_MOD_CTE: u64 = 1 << 17;
pub const QF_RLS: u64 = 1 << 18;
pub const QF_FROM_EMPTY: u64 = 1 << 19;
pub const QF_FROM_ONE: u64 = 1 << 20;
pub const QF_FROM_ONE_REF: u64 = 1 << 21;
pub const QF_FROM_ONE_JOIN: u64 = 1 << 22;
pub const QF_FROM_ONE_FN: u64 = 1 << 23;
pub const QF_RTABLE_EMPTY: u64 = 1 << 24;
pub const QF_RTABLE_ONE: u64 = 1 << 25;
pub const QF_RTABLE_THREE: u64 = 1 << 26;
pub const QF_QUALS_CONST: u64 = 1 << 27;
pub const QF_LIMIT_OPT_COUNT: u64 = 1 << 28;
pub const QF_FROM_ONE_REF1_FN: u64 = 1 << 29;

/// Decoded view of one flattened FROM/JOIN tree node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlatFromNode {
    pub kind: u32,
    pub join_kind: u32,
    pub flags: u32,
    pub rti: u32,
    pub child_a: u32,
    pub child_b: u32,
}

impl FlatFromNode {
    /// Decodes node `idx` from a packed `nodes` buffer (`4` `u32` words per node).
    #[inline]
    pub fn get(nodes: &[u32], idx: usize) -> Option<Self> {
        let base = idx.checked_mul(FROM_NODE_STRIDE)?;
        if base + FROM_NODE_STRIDE > nodes.len() {
            return None;
        }
        let w0 = nodes[base];
        Some(Self {
            kind: w0 & 0xF,
            join_kind: (w0 >> 4) & 0xF,
            flags: w0 >> 8,
            rti: nodes[base + 1],
            child_a: nodes[base + 2],
            child_b: nodes[base + 3],
        })
    }

    #[inline]
    pub fn has(self, flag: u32) -> bool {
        (self.flags & flag) != 0
    }
}

/// Rust-owned growable FROM/JOIN tree buffer so C needs zero `palloc`/`repalloc`/`pfree`.
#[derive(Clone, Debug, Default)]
pub struct FromTreeBuf {
    pub nodes: Vec<u32>,
    pub children: Vec<u32>,
    pub slots: Vec<u64>,
}

impl FromTreeBuf {
    /// Creates an empty buffer.
    pub fn new() -> Self {
        Self {
            nodes: Vec::with_capacity(64),
            children: Vec::with_capacity(16),
            slots: Vec::with_capacity(16),
        }
    }

    /// Reserves a node slot and returns its 0-based node index.
    pub fn alloc_node(&mut self, slot_tag: u64) -> u32 {
        let idx = (self.nodes.len() / FROM_NODE_STRIDE) as u32;
        self.nodes.extend_from_slice(&[0, 0, 0, 0]);
        self.slots.push(slot_tag);
        idx
    }

    /// Writes the 4 words of a previously allocated node.
    pub fn set_node(&mut self, idx: u32, w0: u32, rti: u32, ca: u32, cb: u32) {
        let base = (idx as usize).saturating_mul(FROM_NODE_STRIDE);
        if base + FROM_NODE_STRIDE <= self.nodes.len() {
            self.nodes[base] = w0;
            self.nodes[base + 1] = rti;
            self.nodes[base + 2] = ca;
            self.nodes[base + 3] = cb;
        }
    }

    /// Appends child indices for a `FromExpr` and returns `(start, len)`.
    pub fn push_children(&mut self, items: &[u32]) -> (u32, u32) {
        let start = self.children.len() as u32;
        self.children.extend_from_slice(items);
        (start, items.len() as u32)
    }

    /// Returns the opaque slot tag saved for node `idx`.
    pub fn slot_of(&self, idx: i32) -> u64 {
        if idx < 0 {
            0
        } else {
            self.slots.get(idx as usize).copied().unwrap_or(0)
        }
    }
}

/// Returns whether a 1-based `rtindex` is present in a bitset word slice.
#[inline]
pub fn bitset_has(words: &[u64], bit: u32) -> bool {
    let idx = (bit as usize) >> 6;
    idx < words.len() && ((words[idx] >> (bit & 63)) & 1) != 0
}

/// Sets a bit in a growable bitset word `Vec`.
#[inline]
pub fn bitset_set(words: &mut Vec<u64>, bit: u32) {
    let idx = (bit as usize) >> 6;
    if idx >= words.len() {
        words.resize(idx + 1, 0);
    }
    words[idx] |= 1u64 << (bit & 63);
}

/// Returns whether `a` and `b` share any set bit.
#[inline]
pub fn bitset_overlap(a: &[u64], b: &[u64]) -> bool {
    a.iter().zip(b.iter()).any(|(&x, &y)| (x & y) != 0)
}

/// Returns whether `sub` is a subset of `sup`.
#[inline]
pub fn bitset_is_subset(sub: &[u64], sup: &[u64]) -> bool {
    for (i, &w) in sub.iter().enumerate() {
        let sw = sup.get(i).copied().unwrap_or(0);
        if (w & !sw) != 0 {
            return false;
        }
    }
    true
}
