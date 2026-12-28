//! Safe ordered projection (`sift_proj`) cursor windowing, run merge heap,
//! carried-lineage deduplication, and column-selection algorithms
//! (`src/col/f2/proj/{scan,am}.c`).

use core::cmp::Ordering;

use crate::wire::SIFT_BOUND_BYTES;

/// Initial progressive decode window size (`PROJ_WIN_FIRST`).
pub(crate) const PROJ_WIN_FIRST: i32 = 64;

/// Number of doubling steps before falling back to full-granule decode (`PROJ_WIN_DOUBLED`).
pub(crate) const PROJ_WIN_DOUBLED: i32 = 4;

/// Point-decode row cap (`SIFT_POINT_ROWS_MAX`).
pub(crate) const PROJ_POINT_ROWS_MAX: i32 = 2048;

/// Finds the half-open row span `[r0, r1)` of rows in a granule whose first sort
/// column lies within `[key_lo, key_hi]` or carries a non-zero exception tag.
pub fn window_rows(iv: &[i64], nv: &[bool], tv: &[u8], key_lo: i64, key_hi: i64) -> (i32, i32) {
    let len = iv.len().min(nv.len()).min(tv.len());
    let mut r0 = 0i32;
    let mut r1 = 0i32;
    for r in 0..len {
        if tv[r] != 0 || (!nv[r] && iv[r] >= key_lo && iv[r] <= key_hi) {
            if r1 == 0 {
                r0 = r as i32;
            }
            r1 = (r + 1) as i32;
        }
    }
    (r0, r1)
}

/// Computes the next progressive window width for a granule of `gn` rows after
/// `nwin` windows have already been read.
#[inline]
pub const fn win_width(nwin: i32, gn: u16) -> i32 {
    if nwin >= 0 && nwin < PROJ_WIN_DOUBLED {
        PROJ_WIN_FIRST << (nwin as u32)
    } else {
        gn as i32
    }
}

/// Computes the next `[next_lo, next_hi)` progressive window bounds inside a granule.
#[inline]
pub fn next_window_bounds(backward: bool, lo: u16, hi: u16, gn: u16, nwin: i32) -> (u16, u16) {
    let w = win_width(nwin, gn);
    if backward {
        let next_lo = (lo as i32 - w).max(0) as u16;
        (next_lo, lo)
    } else {
        let next_hi = (hi as i32 + w).min(gn as i32) as u16;
        (hi, next_hi)
    }
}

/// Returns `true` when `[lo, hi)` should use point decoding rather than full granule decode.
#[inline]
pub const fn window_use_point_decode(lo: u16, hi: u16, gn: u16) -> bool {
    let span = hi.saturating_sub(lo) as i32;
    span <= PROJ_POINT_ROWS_MAX && span < gn as i32
}

/// Compares two spilled projection run heads by `(key[40], tid)`.
#[inline]
pub(crate) fn proj_run_cmp(
    a_key: &[u8; SIFT_BOUND_BYTES],
    a_tid: u64,
    b_key: &[u8; SIFT_BOUND_BYTES],
    b_tid: u64,
) -> Ordering {
    a_key.cmp(b_key).then_with(|| a_tid.cmp(&b_tid))
}

/// Restores min-heap property in `heap` starting at `start`, where each heap
/// element is an index into parallel `keys` and `tids` arrays.
pub fn proj_heap_sift_down(
    heap: &mut [i32],
    keys: &[[u8; SIFT_BOUND_BYTES]],
    tids: &[u64],
    mut i: usize,
) {
    let n = heap.len();
    let is_better = |cand_idx: usize, cur_idx: usize| -> bool {
        let ci = cand_idx;
        let bi = cur_idx;
        ci < keys.len()
            && bi < keys.len()
            && ci < tids.len()
            && bi < tids.len()
            && proj_run_cmp(&keys[ci], tids[ci], &keys[bi], tids[bi]) == Ordering::Less
    };
    loop {
        let l = 2 * i + 1;
        let r = l + 1;
        let mut best = i;
        if l < n && is_better(heap[l] as usize, heap[best] as usize) {
            best = l;
        }
        if r < n && is_better(heap[r] as usize, heap[best] as usize) {
            best = r;
        }
        if best == i {
            break;
        }
        heap.swap(i, best);
        i = best;
    }
}

/// Builds a min-heap in place over `heap`.
pub fn proj_heap_build(heap: &mut [i32], keys: &[[u8; SIFT_BOUND_BYTES]], tids: &[u64]) {
    let mut i = heap.len() / 2;
    while i > 0 {
        i -= 1;
        proj_heap_sift_down(heap, keys, tids, i);
    }
}

/// Sorts `(derived_gen, orig_index)` pairs ascending by `derived_gen` and returns
/// `false` if any duplicate `derived_gen` is found.
pub fn proj_carried_sort_unique(pairs: &mut [(u64, usize)]) -> bool {
    if pairs.len() <= 1 {
        return true;
    }
    sift_host::sort::sort_unstable_by_key(&mut pairs[..], |&(dgen, _)| dgen);
    for w in pairs.windows(2) {
        if w[0].0 == w[1].0 {
            return false;
        }
    }
    true
}

/// Propagates `want` flags from layout leaves and ensures every element child
/// column and its parent array group are marked together.
pub fn proj_mark_read_columns(lay_leaves: &[i16], parent: Option<&[i16]>, want: &mut [bool]) {
    for &leaf in lay_leaves {
        if leaf >= 0 && (leaf as usize) < want.len() {
            want[leaf as usize] = true;
        }
    }
    if let Some(par) = parent {
        let ncols = want.len().min(par.len());
        for c in 0..ncols {
            let p = par[c];
            if p >= 0 && (p as usize) < want.len() {
                want[c] = true;
                want[p as usize] = true;
            }
        }
    }
}

/// Checks whether a PostgreSQL type OID is natively orderable by `sift_proj`
/// (excluding `text`/`varchar`, which require collation validation in PG).
#[inline]
pub const fn proj_oid_fixed_orderable(typid: u32) -> Option<bool> {
    // PostgreSQL built-in OIDs from pg_type_d.h.
    match typid {
        16 | 17 | 20 | 21 | 23 | 700 | 701 | 1082 | 1114 | 1184 | 1700 | 2950 => Some(true),
        25 | 1043 => None, // TEXTOID, VARCHAROID -> check collation
        _ => Some(false),
    }
}

/// Validates key and include leaf uniqueness for `sift_derived_proj_spec`.
/// Returns `true` if all key and include leaves are pairwise distinct.
pub fn proj_leaves_unique(key_leaves: &[i16], inc_leaves: &[i16]) -> bool {
    for (i, &k) in key_leaves.iter().enumerate() {
        if key_leaves[..i].contains(&k) {
            return false;
        }
    }
    for (i, &inc) in inc_leaves.iter().enumerate() {
        if key_leaves.contains(&inc) || inc_leaves[..i].contains(&inc) {
            return false;
        }
    }
    true
}

/// Encodes one projection run spool cell header byte `(isnull ? 1 : 0) | (tag << 1)`.
#[inline]
pub const fn proj_cell_hdr(isnull: bool, tag: u8) -> u8 {
    (if isnull { 1 } else { 0 }) | (tag << 1)
}

/// Decodes one projection run spool cell header byte into `(isnull, tag)`.
#[inline]
pub const fn proj_cell_hdr_decode(hdr: u8) -> (bool, u8) {
    ((hdr & 1) != 0, hdr >> 1)
}

/// Safe granule span iterator matching `SiftProjSpans` (`src/col/f2/proj/span.h`).
#[derive(Clone, Debug, Default)]
pub struct ProjSpans {
    spans: Vec<[u32; 2]>,
    at: isize,
    next: u32,
    skipped: u32,
}

impl ProjSpans {
    pub fn whole(ngranules: u32) -> Self {
        let mut s = Self::default();
        s.set(&[[0, ngranules]], ngranules);
        s
    }

    pub fn set(&mut self, spans: &[[u32; 2]], ngranules: u32) {
        self.spans.clear();
        self.spans.extend_from_slice(spans);
        self.at = 0;
        self.next = if !spans.is_empty() { spans[0][0] } else { 0 };
        let covered: u32 = spans.iter().map(|s| s[1].saturating_sub(s[0])).sum();
        self.skipped = ngranules.saturating_sub(covered);
    }

    #[inline]
    pub const fn skipped(&self) -> u32 {
        self.skipped
    }

    pub fn next_granule(&mut self) -> Option<u32> {
        while (self.at as usize) < self.spans.len() && self.next >= self.spans[self.at as usize][1]
        {
            self.at += 1;
            if (self.at as usize) < self.spans.len() {
                self.next = self.spans[self.at as usize][0];
            }
        }
        if (self.at as usize) >= self.spans.len() {
            return None;
        }
        let g = self.next;
        self.next += 1;
        Some(g)
    }

    pub fn reverse(&mut self) {
        self.at = (self.spans.len() as isize) - 1;
        self.next = if self.at >= 0 {
            self.spans[self.at as usize][1]
        } else {
            0
        };
    }

    pub fn prev_granule(&mut self) -> Option<u32> {
        while self.at >= 0 && self.next <= self.spans[self.at as usize][0] {
            self.at -= 1;
            if self.at >= 0 {
                self.next = self.spans[self.at as usize][1];
            }
        }
        if self.at < 0 {
            return None;
        }
        self.next -= 1;
        Some(self.next)
    }
}

/// Safe projection cursor state machine replacing `struct SiftProjCursor` logic in `col/f2/proj/scan.c`.
#[derive(Clone, Debug)]
pub struct ProjCursorState {
    pub dead_only: bool,
    pub backward: bool,
    pub spans: ProjSpans,
    pub nread: u32,
    pub r: i32,
    pub r0: i32,
    pub one_n: i32,
    pub keyed: bool,
    pub progressive: bool,
    pub key_lo: i64,
    pub key_hi: i64,
    pub g: u32,
    pub gn: u16,
    pub lo: u16,
    pub hi: u16,
    pub nwin: i32,
}

impl ProjCursorState {
    pub fn new(ngranules: u32, dead_only: bool) -> Self {
        Self {
            dead_only,
            backward: false,
            spans: ProjSpans::whole(ngranules),
            nread: 0,
            r: 0,
            r0: 0,
            one_n: 0,
            keyed: false,
            progressive: false,
            key_lo: 0,
            key_hi: 0,
            g: 0,
            gn: 0,
            lo: 0,
            hi: 0,
            nwin: 0,
        }
    }

    pub fn set_window(&mut self, lo: i64, hi: i64) {
        self.keyed = true;
        self.key_lo = lo;
        self.key_hi = hi;
    }

    pub fn set_reverse(&mut self) {
        self.backward = true;
        self.spans.reverse();
    }

    /// Returns `Some((at, granule_row))` for the next candidate row in the active buffer,
    /// advancing `self.r`. Returns `None` when the current buffer is exhausted.
    #[inline]
    pub fn step_row(&mut self) -> Option<(i32, u16)> {
        if self.one_n <= 0 || self.r < 0 || self.r >= self.one_n {
            return None;
        }
        let at = self.r;
        let row = (self.r0 + at) as u16;
        self.r += if self.backward { -1 } else { 1 };
        Some((at, row))
    }

    #[inline]
    pub fn clear_buf(&mut self) {
        self.one_n = 0;
        self.r = 0;
    }

    /// Decides whether the cursor needs a new granule and whether to load whole or windowed.
    pub fn next_granule_to_open(&mut self) -> Option<u32> {
        let windows = self.progressive && !self.keyed;
        if !windows
            || (if self.backward {
                self.lo == 0
            } else {
                self.hi == self.gn
            })
        {
            let g = if self.backward {
                self.spans.prev_granule()
            } else {
                self.spans.next_granule()
            };
            return g;
        }
        None
    }

    #[inline]
    pub fn needs_new_granule(&self) -> bool {
        let windows = self.progressive && !self.keyed;
        !windows
            || (if self.backward {
                self.lo == 0
            } else {
                self.hi == self.gn
            })
    }

    pub fn note_granule_opened(&mut self, g: u32, gn: u16) {
        self.g = g;
        self.gn = gn;
        self.lo = gn;
        self.hi = 0;
        self.nread += 1;
    }

    pub fn note_whole_loaded(&mut self, r0: i32, one_n: i32) {
        self.one_n = one_n;
        self.r = if self.backward { one_n - 1 } else { 0 };
        self.r0 = r0;
        self.lo = 0;
        self.hi = self.gn;
    }

    pub fn begin_next_window(&mut self) -> (u16, u16, bool) {
        let (nlo, nhi) = next_window_bounds(self.backward, self.lo, self.hi, self.gn, self.nwin);
        let use_point = window_use_point_decode(nlo, nhi, self.gn);
        self.lo = nlo;
        self.hi = nhi;
        self.nwin += 1;
        (nlo, nhi, use_point)
    }

    pub fn note_window_loaded(&mut self, lo: u16, hi: u16, use_point: bool, one_n: i32) {
        self.one_n = one_n;
        if use_point {
            self.r = if self.backward {
                (hi as i32) - (lo as i32) - 1
            } else {
                0
            };
            self.r0 = lo as i32;
        } else {
            self.r = if self.backward {
                (hi as i32) - 1
            } else {
                lo as i32
            };
            self.r0 = 0;
        }
    }
}

/// Safe min-heap for k-way merging spilled projection runs by `(key[40], tid)`.
#[derive(Clone, Debug, Default)]
pub struct ProjRunMergeHeap {
    keys: Vec<[u8; SIFT_BOUND_BYTES]>,
    tids: Vec<u64>,
    heap: Vec<i32>,
}

impl ProjRunMergeHeap {
    pub fn with_runs(nruns: usize) -> Self {
        Self {
            keys: vec![[0u8; SIFT_BOUND_BYTES]; nruns],
            tids: vec![0u64; nruns],
            heap: Vec::with_capacity(nruns),
        }
    }

    pub fn push_initial(&mut self, run_idx: usize, key: [u8; SIFT_BOUND_BYTES], tid: u64) {
        self.keys[run_idx] = key;
        self.tids[run_idx] = tid;
        self.heap.push(run_idx as i32);
    }

    pub fn build(&mut self) {
        proj_heap_build(&mut self.heap, &self.keys, &self.tids);
    }

    #[inline]
    pub fn peek_min(&self) -> Option<usize> {
        self.heap.first().map(|&idx| idx as usize)
    }

    pub fn update_head(&mut self, key: [u8; SIFT_BOUND_BYTES], tid: u64) {
        if let Some(&idx) = self.heap.first() {
            let u = idx as usize;
            self.keys[u] = key;
            self.tids[u] = tid;
            proj_heap_sift_down(&mut self.heap, &self.keys, &self.tids, 0);
        }
    }

    pub fn pop_head(&mut self) {
        if self.heap.is_empty() {
            return;
        }
        let last = self.heap.pop().unwrap_or(0);
        if !self.heap.is_empty() {
            self.heap[0] = last;
            proj_heap_sift_down(&mut self.heap, &self.keys, &self.tids, 0);
        }
    }
}

/// Checks whether a base part can be reused for a projection (`proj_reuse_part`).
#[inline]
pub const fn proj_part_reusable(
    has_old: bool,
    patched: bool,
    dv_settled: bool,
    sort_sparse: bool,
) -> bool {
    has_old && !patched && (!dv_settled || sort_sparse)
}

#[derive(Debug)]
pub struct ProjMergeLineageOkArgs {
    pub has_prev: bool,
    pub prev_n: i32,
    pub patched: bool,
    pub has_dv: bool,
    pub ndead: u64,
    pub cd_nblocks: u32,
    pub whole_parts: bool,
    pub nsources: u32,
    pub out_nrows: u64,
    pub desc_nrows: u64,
    pub delta_folded: bool,
    pub proj_bloom: u64,
    pub folded_att_bloom: u64,
}
/// Checks whether a compacted part's lineage header is eligible for carried-record merge.
#[inline]
pub const fn proj_merge_lineage_ok(
    ProjMergeLineageOkArgs {
        has_prev,
        prev_n,
        patched,
        has_dv,
        ndead,
        cd_nblocks,
        whole_parts,
        nsources,
        out_nrows,
        desc_nrows,
        delta_folded,
        proj_bloom,
        folded_att_bloom,
    }: ProjMergeLineageOkArgs,
) -> bool {
    if !has_prev || prev_n == 0 || patched || has_dv || ndead != 0 || cd_nblocks != 0 {
        return false;
    }
    if !whole_parts || nsources == 0 || out_nrows != desc_nrows {
        return false;
    }
    !(delta_folded
        && (proj_bloom == 0 || folded_att_bloom == 0 || (folded_att_bloom & proj_bloom) != 0))
}
