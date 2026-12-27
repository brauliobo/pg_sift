//! Pure-Rust zone-pruned Top-N tournament scheduler, bound pruning, and winner heap
//! (`src/agg/topn/ffi.h`).

use core::cmp::Ordering;
use core::mem::size_of;

pub(crate) const TOURN_MAX_KEYS: usize = 4;
pub(crate) const TOURN_NO_TIE: u8 = 0xFF;
pub const SIFT_TOPN_FRONTIER: u64 = 64;
pub const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;

pub const STOK_PARTITION: u8 = 1;
pub const STOK_PART: u8 = 2;
pub const STOK_GRANULE: u8 = 3;
pub const STOK_KEY_FRONTIER: u8 = 4;

/// C-ABI mirror of `SiftTournKey` (`src/agg/topn/ffi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftTournKey {
    pub desc: bool,
    pub nulls_first: bool,
}

/// C-ABI mirror of `SiftTournBound` (`src/agg/topn/ffi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftTournBound {
    pub known: bool,
    pub has_null: bool,
    pub all_null: bool,
    pub min: i64,
    pub max: i64,
}

/// C-ABI mirror of `SiftTournSpec` (`src/agg/topn/ffi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftTournSpec {
    pub nkeys: u8,
    pub keys: [SiftTournKey; TOURN_MAX_KEYS],
    pub offset: u64,
    pub limit: u64,
    pub with_ties: bool,
}

/// C-ABI mirror of `SiftTopNSchedTok` (`src/agg/topn/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftTopNSchedTok {
    pub best_val: i64,
    pub best_tie: i64,
    pub part_slot: u32,
    pub local_g: u32,
    pub part_idx: u32,
    pub kind: u8,
    pub null_prio: u8,
    pub tie_prio: u8,
    pub pad: u8,
}

const _: () = assert!(size_of::<SiftTopNSchedTok>() == 32);

/// C-ABI mirror of `SiftTopNWinRow` (`src/agg/topn/ffi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftTopNWinRow {
    pub key: [i64; TOURN_MAX_KEYS],
    pub tid: u64,
    pub part_slot: u32,
    pub local_g: u16,
    pub row_ord: u16,
    pub nulls: u8,
    pub pad: [u8; 7],
}

/// C-ABI mirror of `SiftTournStats` (`src/agg/topn/ffi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftTournStats {
    pub frontier_pushes: u64,
    pub frontier_pops: u64,
    pub frontier_comparisons: u64,
    pub frontier_tokens: u32,
    pub frontier_capacity: u32,
    pub frontier_bytes: usize,
    pub source_bytes: usize,
    pub source_live: usize,
    pub tie_bytes: usize,
    pub unsorted_granules: u64,
    pub key_rows: u64,
    pub simd_pruned_rows: u64,
    pub secondary_rows_decoded: u64,
    pub partitions_pruned: u64,
    pub parts_pruned: u64,
    pub granules_pruned: u64,
    pub granules_scanned: u64,
    pub strides_skipped: u64,
    pub early_terminated: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Verdict {
    Beat,
    Cannot,
    CannotKey0,
}

/// Side-effect requested by `TournamentCore::offer` when tie rows spill or reset.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TieEffect {
    None,
    Spill(SiftTopNWinRow),
    ResetSpill,
}

#[inline]
pub const fn tournament_bytes(rows: u64) -> u64 {
    256 + SIFT_TOPN_FRONTIER * (size_of::<SiftTopNSchedTok>() as u64)
        + rows * (size_of::<SiftTopNWinRow>() as u64)
}

#[inline]
fn key_cmp(k: SiftTournKey, a: &SiftTopNWinRow, b: &SiftTopNWinRow, j: usize) -> Ordering {
    let an = ((a.nulls >> j) & 1) != 0;
    let bn = ((b.nulls >> j) & 1) != 0;
    if an != bn {
        return if an == k.nulls_first {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if an {
        return Ordering::Equal;
    }
    if k.desc {
        b.key[j].cmp(&a.key[j])
    } else {
        a.key[j].cmp(&b.key[j])
    }
}

#[inline]
pub(crate) fn keys_cmp(spec: &SiftTournSpec, a: &SiftTopNWinRow, b: &SiftTopNWinRow) -> Ordering {
    for j in 0..usize::from(spec.nkeys) {
        let c = key_cmp(spec.keys[j], a, b, j);
        if c != Ordering::Equal {
            return c;
        }
    }
    Ordering::Equal
}

#[inline]
pub fn row_cmp(spec: &SiftTournSpec, a: &SiftTopNWinRow, b: &SiftTopNWinRow) -> Ordering {
    keys_cmp(spec, a, b).then_with(|| a.tid.cmp(&b.tid))
}

#[inline]
pub fn best_of(k: SiftTournKey, b: Option<&SiftTournBound>) -> (i64, u8) {
    let mut val = if k.desc { i64::MAX } else { i64::MIN };
    let prio = match b {
        None => {
            if k.nulls_first {
                2
            } else {
                1
            }
        }
        Some(bnd) if !bnd.known => {
            if k.nulls_first {
                2
            } else {
                1
            }
        }
        Some(bnd) if bnd.all_null => {
            if k.nulls_first {
                2
            } else {
                0
            }
        }
        Some(bnd) => {
            val = if k.desc { bnd.max } else { bnd.min };
            if bnd.has_null && k.nulls_first { 2 } else { 1 }
        }
    };
    (val, prio)
}

#[inline]
const fn class_of(k: SiftTournKey, is_null: bool) -> u8 {
    if is_null {
        if k.nulls_first { 2 } else { 0 }
    } else {
        1
    }
}

#[inline]
fn bound_cmp(k: SiftTournKey, prio: u8, val: i64, row_null: bool, row_val: i64) -> Ordering {
    let row_prio = class_of(k, row_null);
    if prio != row_prio {
        return prio.cmp(&row_prio);
    }
    if prio != 1 {
        return Ordering::Equal;
    }
    if k.desc {
        val.cmp(&row_val)
    } else {
        row_val.cmp(&val)
    }
}

#[inline]
fn goodness(k: SiftTournKey, prio: u8, val: i64) -> u64 {
    if prio != 1 {
        return if prio == 2 { u64::MAX } else { 0 };
    }
    let mut u = (val as u64) ^ (1u64 << 63);
    if !k.desc {
        u = !u;
    }
    u.clamp(1, u64::MAX - 1)
}

/// Pure-Rust tournament scheduler state (no raw pointers or host I/O).
#[derive(Debug)]
pub struct TournamentCore {
    pub spec: SiftTournSpec,
    pub k: u64,
    pub max_tie_rows: u64,
    pub sched: Vec<SiftTopNSchedTok>,
    pub sched_cap_limit: u32,
    pub sched_base: usize,
    pub depth: u32,
    pub win: Vec<SiftTopNWinRow>,
    pub tie: Vec<SiftTopNWinRow>,
    pub st: SiftTournStats,
}

impl TournamentCore {
    pub fn new(spec: SiftTournSpec, k: u64, max_tie_rows: u64) -> Self {
        Self {
            spec,
            k,
            max_tie_rows,
            sched: Vec::new(),
            sched_cap_limit: 0,
            sched_base: 0,
            depth: 0,
            win: Vec::new(),
            tie: Vec::new(),
            st: SiftTournStats::default(),
        }
    }

    fn local_verdict(&self, tok: &SiftTopNSchedTok) -> Verdict {
        let th = &self.win[0];
        let tied = if self.spec.with_ties {
            Verdict::Beat
        } else {
            Verdict::Cannot
        };
        match bound_cmp(
            self.spec.keys[0],
            tok.null_prio,
            tok.best_val,
            (th.nulls & 1) != 0,
            th.key[0],
        ) {
            Ordering::Less => return Verdict::CannotKey0,
            Ordering::Greater => return Verdict::Beat,
            Ordering::Equal => {}
        }
        if self.spec.nkeys == 1 {
            return tied;
        }
        if tok.tie_prio == TOURN_NO_TIE {
            return Verdict::Beat;
        }
        match bound_cmp(
            self.spec.keys[1],
            tok.tie_prio,
            tok.best_tie,
            ((th.nulls >> 1) & 1) != 0,
            th.key[1],
        ) {
            Ordering::Less => return Verdict::Cannot,
            Ordering::Greater => return Verdict::Beat,
            Ordering::Equal => {}
        }
        if self.spec.nkeys > 2 {
            Verdict::Beat
        } else {
            tied
        }
    }

    pub fn tok_verdict(&self, tok: &SiftTopNSchedTok, shared_theta: u64) -> Verdict {
        if self.k == 0 {
            return Verdict::Cannot;
        }
        if shared_theta != 0
            && goodness(self.spec.keys[0], tok.null_prio, tok.best_val) < shared_theta
        {
            return Verdict::CannotKey0;
        }
        if (self.win.len() as u64) < self.k {
            Verdict::Beat
        } else {
            self.local_verdict(tok)
        }
    }

    pub fn count_pruned(&mut self, tok: &SiftTopNSchedTok) {
        if tok.kind == STOK_PARTITION {
            self.st.partitions_pruned += 1;
        } else if tok.kind == STOK_PART {
            self.st.parts_pruned += 1;
        } else {
            self.st.granules_pruned += 1;
        }
    }

    fn tok_before(&mut self, a: &SiftTopNSchedTok, b: &SiftTopNSchedTok) -> bool {
        self.st.frontier_comparisons += 1;
        if a.null_prio != b.null_prio {
            return a.null_prio > b.null_prio;
        }
        if a.null_prio == 1 && a.best_val != b.best_val {
            return if self.spec.keys[0].desc {
                a.best_val > b.best_val
            } else {
                a.best_val < b.best_val
            };
        }
        if a.kind != b.kind {
            return a.kind < b.kind;
        }
        if a.part_slot != b.part_slot {
            a.part_slot < b.part_slot
        } else {
            a.local_g < b.local_g
        }
    }

    #[inline]
    pub fn frontier_tokens(&self) -> u32 {
        (self.sched.len() as u32) + self.depth
    }

    pub fn sched_add(&mut self, tok: SiftTopNSchedTok) -> bool {
        if self.depth != 0 && self.frontier_tokens() >= self.sched_cap_limit {
            return false;
        }
        let base = self.sched_base;
        self.sched.push(tok);
        let mut i = self.sched.len() - 1 - base;
        while i > 0 {
            let parent = (i - 1) / 2;
            let ptok = self.sched[base + parent];
            if !self.tok_before(&tok, &ptok) {
                break;
            }
            self.sched[base + i] = ptok;
            i = parent;
        }
        self.sched[base + i] = tok;
        self.st.frontier_pushes += 1;
        self.st.frontier_tokens = self.st.frontier_tokens.max(self.frontier_tokens());
        true
    }

    pub fn sched_pop(&mut self) -> SiftTopNSchedTok {
        let base = self.sched_base;
        let top = self.sched[base];
        let Some(last) = self.sched.pop() else {
            return top;
        };
        let n = self.sched.len() - base;
        let mut i = 0usize;
        loop {
            let mut c = 2 * i + 1;
            if c >= n {
                break;
            }
            if c + 1 < n {
                let left = self.sched[base + c];
                let right = self.sched[base + c + 1];
                if self.tok_before(&right, &left) {
                    c += 1;
                }
            }
            let child = self.sched[base + c];
            if !self.tok_before(&child, &last) {
                break;
            }
            self.sched[base + i] = child;
            i = c;
        }
        if n > 0 {
            self.sched[base + i] = last;
        }
        self.st.frontier_pops += 1;
        top
    }

    fn win_up(&mut self, mut i: usize, row: SiftTopNWinRow) {
        let spec = self.spec;
        while i > 0 {
            let parent = (i - 1) / 2;
            if row_cmp(&spec, &row, &self.win[parent]) != Ordering::Greater {
                break;
            }
            self.win[i] = self.win[parent];
            i = parent;
        }
        self.win[i] = row;
    }

    fn win_down(&mut self, row: SiftTopNWinRow) {
        let spec = self.spec;
        let n = self.win.len();
        let mut i = 0usize;
        loop {
            let mut c = 2 * i + 1;
            if c >= n {
                break;
            }
            if c + 1 < n && row_cmp(&spec, &self.win[c + 1], &self.win[c]) == Ordering::Greater {
                c += 1;
            }
            if row_cmp(&spec, &self.win[c], &row) != Ordering::Greater {
                break;
            }
            self.win[i] = self.win[c];
            i = c;
        }
        self.win[i] = row;
    }

    fn tie_add_in_mem(&mut self, row: SiftTopNWinRow) -> TieEffect {
        if (self.tie.len() as u64) >= self.max_tie_rows {
            return TieEffect::Spill(row);
        }
        if self.tie.len() == self.tie.capacity() {
            let new_cap = ((self.tie.capacity() as u64).saturating_mul(2))
                .max(64)
                .min(self.max_tie_rows) as usize;
            self.tie
                .reserve_exact(new_cap.saturating_sub(self.tie.len()));
            self.st.tie_bytes = self.tie.capacity() * size_of::<SiftTopNWinRow>();
        }
        self.tie.push(row);
        TieEffect::None
    }

    fn current_theta_goodness(&self) -> u64 {
        let k = self.spec.keys[0];
        let is_null = (self.win[0].nulls & 1) != 0;
        goodness(k, class_of(k, is_null), self.win[0].key[0])
    }

    /// Offers a candidate row, returning `(accepted, optional_new_theta, tie_side_effect)`.
    pub fn offer(&mut self, row: SiftTopNWinRow) -> (bool, Option<u64>, TieEffect) {
        if (self.win.len() as u64) < self.k {
            if self.win.is_empty() {
                self.win.reserve_exact(self.k as usize);
            }
            let idx = self.win.len();
            self.win.push(row);
            self.win_up(idx, row);
            let pub_th = if (self.win.len() as u64) == self.k {
                Some(self.current_theta_goodness())
            } else {
                None
            };
            return (true, pub_th, TieEffect::None);
        }
        if self.k == 0 {
            return (false, None, TieEffect::None);
        }
        let c = keys_cmp(&self.spec, &row, &self.win[0]);
        if c == Ordering::Greater || (c == Ordering::Equal && !self.spec.with_ties) {
            return (false, None, TieEffect::None);
        }
        if c == Ordering::Equal {
            let eff = self.tie_add_in_mem(row);
            return (true, None, eff);
        }
        let evicted = self.win[0];
        self.win_down(row);
        let eff = if self.spec.with_ties {
            if keys_cmp(&self.spec, &self.win[0], &evicted) == Ordering::Equal {
                self.tie_add_in_mem(evicted)
            } else {
                self.tie.clear();
                TieEffect::ResetSpill
            }
        } else {
            TieEffect::None
        };
        (true, Some(self.current_theta_goodness()), eff)
    }
}
