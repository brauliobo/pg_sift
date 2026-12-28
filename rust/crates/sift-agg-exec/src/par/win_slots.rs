//! Safe Rust columnar slot store & partition-splitting feeder for parallel window execution
//! (`#![forbid(unsafe_code)]`).
//!
//! Replaces `WinSlot`, `slot_free`, `seal_slot`, `grow_arr`, `grow_cap`, `starts_part`,
//! `win_feed` row ingestion/partition-splitting/spill-handoff, and `sift_agg_par_win_wanted`
//! in `src/agg/par/win_pg.c` (555 LOC).

use crate::topn_scan::VEC_I32;
use crate::win::frame_math::MODE_WINDOW;
use crate::win::regroup::VEC_F64;
use crate::win::regroup::VEC_I64;
#[derive(Debug)]
pub struct ParWinWantedArgs<'a0, 'a1, 'a2, 'a3> {
    pub has_winx: bool,
    pub partsort: bool,
    pub mode: u32,
    pub topk_active: bool,
    pub needs_frame_buf: bool,
    pub pool_threads: i32,
    pub part_types: &'a0 [u32],
    pub ord_types: &'a1 [u32],
    pub func_ok: &'a2 [bool],
    pub func_range_frame: &'a3 [bool],
}
/// Checks whether a parallel window spec + input column types qualify for thread-pool execution
/// (`sift_agg_par_win_wanted`).
#[must_use]
pub fn par_win_wanted(
    ParWinWantedArgs {
        has_winx,
        partsort,
        mode,
        topk_active,
        needs_frame_buf,
        pool_threads,
        part_types,
        ord_types,
        func_ok,
        func_range_frame,
    }: ParWinWantedArgs<'_, '_, '_, '_>,
) -> bool {
    if has_winx
        || !partsort
        || mode != MODE_WINDOW
        || topk_active
        || needs_frame_buf
        || part_types.is_empty()
        || pool_threads < 2
    {
        return false;
    }
    if !part_types.iter().all(|&t| t == VEC_I32 || t == VEC_I64) {
        return false;
    }
    if !ord_types
        .iter()
        .all(|&t| t == VEC_I32 || t == VEC_I64 || t == VEC_F64)
    {
        return false;
    }
    let no_ord = ord_types.is_empty();
    for (&ok, &rf) in func_ok.iter().zip(func_range_frame.iter()) {
        if !ok || (rf && no_ord) {
            return false;
        }
    }
    true
}

/// Columnar storage for one parallel window ring slot (`WinSlot` in `src/agg/par/win_pg.c`).
#[derive(Debug, Default)]
pub struct ParWinSlotBuf {
    pub n: usize,
    pub nparts: usize,
    pub tag: Vec<u64>,
    pub ord: Vec<Vec<i64>>,
    pub ord_null: Vec<Vec<u8>>,
    pub arg: Vec<Vec<i64>>,
    pub arg_null: Vec<Vec<u8>>,
    pub pstart: Vec<u32>,
    pub perm: Vec<u32>,
    pub tmp: Vec<u32>,
    pub peer: Vec<u8>,
    pub otag: Vec<u64>,
    pub res_raw: Vec<[u64; 2]>,
    pub res_nulls: Vec<bool>,
}

impl ParWinSlotBuf {
    /// Creates an empty slot sized for `n_ord` order keys and `nfuncs` window functions.
    #[must_use]
    pub fn new(n_ord: usize, nfuncs: usize) -> Self {
        Self {
            n: 0,
            nparts: 0,
            tag: Vec::new(),
            ord: (0..n_ord).map(|_| Vec::new()).collect(),
            ord_null: (0..n_ord).map(|_| Vec::new()).collect(),
            arg: (0..nfuncs).map(|_| Vec::new()).collect(),
            arg_null: (0..nfuncs).map(|_| Vec::new()).collect(),
            pstart: Vec::new(),
            perm: Vec::new(),
            tmp: Vec::new(),
            peer: Vec::new(),
            otag: Vec::new(),
            res_raw: Vec::new(),
            res_nulls: Vec::new(),
        }
    }

    /// Resets row/partition counters without releasing reusable buffers.
    pub fn clear_for_fill(&mut self) {
        self.n = 0;
        self.nparts = 0;
        self.tag.clear();
        for v in &mut self.ord {
            v.clear();
        }
        for v in &mut self.ord_null {
            v.clear();
        }
        for v in &mut self.arg {
            v.clear();
        }
        for v in &mut self.arg_null {
            v.clear();
        }
        self.pstart.clear();
    }

    /// Releases buffers when a slot grew past `2 * target` (`slot_free`).
    pub fn shrink_if_oversized(&mut self, target: usize) {
        if self.tag.capacity() > 2 * target {
            let n_ord = self.ord.len();
            let nfuncs = self.arg.len();
            *self = Self::new(n_ord, nfuncs);
        }
    }

    /// Marks the start of a new partition at current row `self.n`.
    pub fn start_partition(&mut self) {
        self.pstart.push(self.n as u32);
        self.nparts += 1;
    }

    /// Appends one row's tag, order key values/nulls, and function arg values/nulls.
    pub fn push_row(
        &mut self,
        tag: u64,
        ord_vals: &[i64],
        ord_nulls: &[u8],
        arg_vals: &[i64],
        arg_nulls: &[u8],
        has_arg: &[bool],
    ) {
        self.tag.push(tag);
        for (k, (&v, &nl)) in ord_vals.iter().zip(ord_nulls.iter()).enumerate() {
            self.ord[k].push(v);
            self.ord_null[k].push(nl);
        }
        for (f, &used) in has_arg.iter().enumerate() {
            if used {
                self.arg[f].push(arg_vals[f]);
                self.arg_null[f].push(arg_nulls[f]);
            }
        }
        self.n += 1;
    }

    /// Truncates back to `from` rows when handing the trailing oversized partition to spill.
    pub fn truncate_trailing_partition(&mut self) -> usize {
        let from = self.pstart[self.nparts - 1] as usize;
        self.n = from;
        self.nparts -= 1;
        self.pstart.truncate(self.nparts);
        self.tag.truncate(from);
        for v in &mut self.ord {
            v.truncate(from);
        }
        for v in &mut self.ord_null {
            v.truncate(from);
        }
        for v in &mut self.arg {
            if v.len() > from {
                v.truncate(from);
            }
        }
        for v in &mut self.arg_null {
            if v.len() > from {
                v.truncate(from);
            }
        }
        from
    }

    /// Seals sentinel `pstart[nparts] = n` and ensures output scratch arrays cover `n` rows.
    pub fn seal(&mut self, nfuncs: usize) {
        if self.pstart.len() == self.nparts {
            self.pstart.push(self.n as u32);
        } else {
            self.pstart[self.nparts] = self.n as u32;
        }
        if self.perm.len() < self.n {
            self.perm.resize(self.n, 0);
            self.tmp.resize(self.n, 0);
            self.peer.resize(self.n, 0);
            self.otag.resize(self.n, 0);
            self.res_raw.resize(self.n * nfuncs, [0u64; 2]);
            self.res_nulls.resize(self.n * nfuncs, false);
        }
    }
}

/// Multi-slot ring state & partition-boundary tracker for parallel window execution.
#[derive(Debug)]
pub struct ParWinSlotRing {
    pub slots: Vec<ParWinSlotBuf>,
    pub n_part: usize,
    pub n_ord: usize,
    pub nfuncs: usize,
    pub has_arg: Vec<bool>,
    pub prev: Vec<i64>,
    pub prev_null: Vec<u8>,
    pub have_prev: bool,
    pub part_bytes: u64,
    pub inflight_bytes: u64,
    pub rows_in: u64,
}

impl ParWinSlotRing {
    /// Creates a new `ParWinSlotRing` with `nslots` reusable slots.
    #[must_use]
    pub fn new(nslots: usize, n_part: usize, n_ord: usize, has_arg: Vec<bool>) -> Self {
        let nfuncs = has_arg.len();
        Self {
            slots: (0..nslots)
                .map(|_| ParWinSlotBuf::new(n_ord, nfuncs))
                .collect(),
            n_part,
            n_ord,
            nfuncs,
            has_arg,
            prev: vec![0i64; n_part],
            prev_null: vec![0u8; n_part],
            have_prev: false,
            part_bytes: 0,
            inflight_bytes: 0,
            rows_in: 0,
        }
    }

    /// Checks whether `(part_vals, part_nulls)` begins a new partition relative to `prev`.
    #[inline]
    #[must_use]
    pub fn starts_partition(&self, part_vals: &[i64], part_nulls: &[u8]) -> bool {
        if !self.have_prev {
            return true;
        }
        part_vals != self.prev.as_slice() || part_nulls != self.prev_null.as_slice()
    }

    /// Updates `prev` partition key and resets `part_bytes`.
    #[inline]
    pub fn set_partition_key(&mut self, part_vals: &[i64], part_nulls: &[u8]) {
        self.prev.copy_from_slice(part_vals);
        self.prev_null.copy_from_slice(part_nulls);
        self.have_prev = true;
        self.part_bytes = 0;
    }
}
