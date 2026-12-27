//! Pure Rust algorithms backing `src/col/f2/scan/{frontier,rescan_cache}.c` and
//! `src/col/f2/store/prefetch.c` / `src/col/f2/sink/ext_ahead.c`:
//! - Conservative Top-K frontier ordering & exclusion (`FrontierBound`, `FrontierPart`, `FrontierGran`)
//! - Rescan decoded-granule binary search windowing (`RescanBound`, `rescan_rows_window`)
//! - 64-slot LRU victim selection (`rc_slot_select`)
//! - Contiguous granule span coalescing for async prefetch (`PrefetchSpans`).

use core::cmp::Ordering;

/// Snapshot of `SiftF2Bound` fields needed for Top-K frontier pruning (`frontier.c`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrontierBound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}

impl FrontierBound {
    /// Returns `true` when `best_val` cannot beat the current K-th accepted winner
    /// (`frontier.c:bound_excludes_val`).
    #[inline]
    pub const fn excludes_val(self, best_val: i64) -> bool {
        if !self.active {
            return false;
        }
        if self.worst_null {
            return self.nulls_first;
        }
        if self.ties {
            if self.desc {
                best_val < self.value
            } else {
                best_val > self.value
            }
        } else if self.desc {
            best_val <= self.value
        } else {
            best_val >= self.value
        }
    }

    /// Best-first rank key for a known `best_val` (`desc`: `~best_val`, `asc`: `best_val`).
    #[inline]
    pub const fn rank_for(self, best_val: i64) -> i64 {
        if self.desc { !best_val } else { best_val }
    }
}

/// Candidate part in the Top-K frontier (`frontier.c:FrontierPart`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrontierPart {
    pub pi: i32,
    pub pj: i32,
    pub known: bool,
    pub best_val: i64,
    pub rank: i64,
}

/// Candidate granule in a pinned part's Top-K frontier (`frontier.c:FrontierGran`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrontierGran {
    pub g: u32,
    pub known: bool,
    pub best_val: i64,
    pub rank: i64,
}

/// Sorts frontier parts: unknown-bound parts first (tighten threshold conservatively),
/// then ascending `rank`, breaking ties by `(pi, pj)` (`frontier.c:frontier_part_cmp`).
pub fn sort_frontier_parts(parts: &mut [FrontierPart]) {
    sift_host::sort::sort_by_key(&mut parts[..], |x| (x.known, x.rank, x.pi, x.pj));
}

/// Sorts frontier granules: unknown-bound granules first, then ascending `rank`,
/// breaking ties by granule id `g` (`frontier.c:frontier_gran_cmp`).
pub fn sort_frontier_grans(grans: &mut [FrontierGran]) {
    sift_host::sort::sort_by_key(&mut grans[..], |x| (x.known, x.rank, x.g));
}

/// One side of a key bound in `SiftRescanScan` (`rescan_cache.c:RcBound`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RescanBound {
    pub set: bool,
    pub incl: bool,
    pub v: i64,
}

impl RescanBound {
    /// Tightens `self` with a new lower (`is_lower == true`) or upper bound (`rescan_cache.c:bound_tighten`).
    #[inline]
    pub fn tighten(&mut self, is_lower: bool, v: i64, incl: bool) {
        if !self.set || (if is_lower { v > self.v } else { v < self.v }) || (v == self.v && !incl) {
            *self = Self { set: true, incl, v };
        }
    }
}

/// Binary searches `[a, b)` for the first row index whose key is not before `v`
/// under `desc` and `strict` (`rescan_cache.c:first_not_before`).
#[inline]
pub(crate) fn rescan_first_not_before<F>(
    mut a: usize,
    mut b: usize,
    v: i64,
    desc: bool,
    strict: bool,
    key_at: F,
) -> usize
where
    F: Fn(usize) -> i64,
{
    while a < b {
        let m = a + ((b - a) >> 1);
        let k = key_at(m);
        let before = if desc { k > v } else { k < v };
        if before || (strict && k == v) {
            a = m + 1;
        } else {
            b = m;
        }
    }
    a
}

/// Computes the half-open row window `[lo, hi)` within a sorted granule of `n` rows
/// (`nnull` NULLs placed at the front when `nulls_first` else at the end) satisfying
/// `first` / `last` / `null_only` / `nonnull` (`rescan_cache.c:rows_window`).
pub fn rescan_rows_window<F>(
    n: usize,
    nnull: usize,
    desc: bool,
    nulls_first: bool,
    null_only: bool,
    nonnull: bool,
    first: RescanBound,
    last: RescanBound,
    key_at: F,
) -> (usize, usize)
where
    F: Fn(usize) -> i64,
{
    let nonnull_lo = if nulls_first { nnull } else { 0 };
    let nonnull_hi = if nulls_first {
        n
    } else {
        n.saturating_sub(nnull)
    };

    if null_only {
        return if nulls_first {
            (0, nnull)
        } else {
            (nonnull_hi, n)
        };
    }
    if !nonnull {
        return (0, n);
    }
    let mut lo = nonnull_lo;
    let mut hi = nonnull_hi;
    if first.set {
        lo = rescan_first_not_before(lo, hi, first.v, desc, !first.incl, &key_at);
    }
    if last.set {
        hi = rescan_first_not_before(lo, hi, last.v, desc, last.incl, &key_at);
    }
    (lo, hi)
}

/// Accumulates ascending granule ids into coalesced `[lo, hi)` spans for async prefetch
/// (`store/prefetch.c`, `sink/ext_ahead.c`).
#[derive(Clone, Debug)]
pub struct PrefetchSpans<const N: usize> {
    pub spans: [[u32; 2]; N],
    pub len: usize,
}

impl<const N: usize> Default for PrefetchSpans<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> PrefetchSpans<N> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            spans: [[0; 2]; N],
            len: 0,
        }
    }

    /// Appends granule `g`, extending the previous span when `g == prev.hi`.
    #[inline]
    pub fn push(&mut self, g: u32) {
        if self.len > 0 && self.spans[self.len - 1][1] == g {
            self.spans[self.len - 1][1] = g + 1;
        } else if self.len < N {
            self.spans[self.len] = [g, g + 1];
            self.len += 1;
        }
    }
}

/// Ordered-scan cursor row window (`OrdWin` in `col/f2/scan/ord_int.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OrdWin {
    pub gi: u32,
    pub lo: u16,
    pub hi: u16,
}

/// Compares two ordered-scan rows by `(key[..nkey], knull, tid)` under per-key
/// `(desc, nulls_first)` (`ord_cursor.c:ord_row_cmp`).
#[inline]
pub fn ord_row_cmp_keys(
    nkey: usize,
    desc: &[bool],
    nulls_first: &[bool],
    a_keys: &[i64],
    a_knull: u8,
    a_tid: u64,
    b_keys: &[i64],
    b_knull: u8,
    b_tid: u64,
) -> i32 {
    for k in 0..nkey {
        let na = ((a_knull >> k) & 1) != 0;
        let nb = ((b_knull >> k) & 1) != 0;
        if na || nb {
            if na != nb {
                return if na == nulls_first[k] { -1 } else { 1 };
            }
            continue;
        }
        let c = match a_keys[k].cmp(&b_keys[k]) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        };
        if c != 0 {
            return if desc[k] { -c } else { c };
        }
    }
    match a_tid.cmp(&b_tid) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// Resolves cursor-relative granule ordinal `gi` into its part granule id across `spans`
/// using optional prefix-sum `span_ends` (`ord_cursor.c:ord_cur_granule`).
#[inline]
pub fn ord_cur_granule_lookup(spans: &[[u32; 2]], span_ends: Option<&[u32]>, mut gi: u32) -> u32 {
    if let Some(ends) = span_ends {
        let sp = ends.partition_point(|&e| e <= gi);
        return spans[sp][1] - (ends[sp] - gi);
    }
    for &[lo, hi] in spans {
        let len = hi - lo;
        if gi < len {
            return lo + gi;
        }
        gi -= len;
    }
    0
}

/// Computes progressive window keep size for an uncached cursor (`ord_cursor.c:req_keep`).
#[inline]
pub const fn ord_req_keep(cached: bool, nwin: i32, window_rows: i32) -> i32 {
    if cached {
        return 0;
    }
    if nwin < 4 {
        let doubled = 64i32 << (nwin as u32);
        if doubled < window_rows {
            doubled
        } else {
            window_rows
        }
    } else {
        window_rows
    }
}

/// Computes the per-cursor row window for an ordered scan merge heap given `work_mem`
/// (in KiB), per-cursor metadata bytes, per-row `OrdRow` stride, and max inputs across
/// partitions (`ord_stream.c:order_inputs`). Returns `None` when the fan-in exceeds
/// budget and must spill to tuplesort.
#[inline]
pub const fn ord_fan_in_window(
    work_mem_kb: usize,
    metadata: usize,
    stride: usize,
    inputs: usize,
) -> Option<usize> {
    let budget = work_mem_kb.saturating_mul(1024) / 2;
    let per_input = metadata.saturating_add(64usize.saturating_mul(stride));
    if per_input == 0 || inputs == 0 || stride == 0 {
        return None;
    }
    let raw_fan = budget / per_input;
    let capped = if raw_fan > 1024 { 1024 } else { raw_fan };
    let fan_in = if capped < 1 { 1 } else { capped };
    let per = budget / inputs;
    if inputs <= fan_in && per > metadata {
        let rows = (per - metadata) / stride;
        let clamped = if rows > u16::MAX as usize {
            u16::MAX as usize
        } else {
            rows
        };
        if clamped >= 1 {
            return Some(clamped);
        }
    }
    None
}

/// Sifts `heap[pos]` down in a binary min-heap ordered by `before(&a, &b)`
/// (`SIFT_DEFINE_HEAP(ord_heap)` in `ord_stream.c`).
#[inline]
pub fn ord_heap_sift_down<F>(heap: &mut [i32], mut pos: usize, mut before: F)
where
    F: FnMut(i32, i32) -> bool,
{
    let n = heap.len();
    loop {
        let left = 2 * pos + 1;
        if left >= n {
            break;
        }
        let right = left + 1;
        let best = if right < n && before(heap[right], heap[left]) {
            right
        } else {
            left
        };
        if !before(heap[best], heap[pos]) {
            break;
        }
        heap.swap(pos, best);
        pos = best;
    }
}

/// Floyd's bottom-up heapify over `heap` ordered by `before(&a, &b)`.
#[inline]
pub fn ord_heap_heapify<F>(heap: &mut [i32], mut before: F)
where
    F: FnMut(i32, i32) -> bool,
{
    let n = heap.len();
    if n < 2 {
        return;
    }
    let mut i = n / 2;
    while i > 0 {
        i -= 1;
        ord_heap_sift_down(heap, i, &mut before);
    }
}

/// Returns `true` when a scope router's mask is sparse enough to switch visibility
/// tracking to sparse mode (`agg/scan_plan.c:prepare_index_plan`).
#[inline]
pub const fn router_is_sparse(kept: u32, total: u32) -> bool {
    kept <= 256 || kept.saturating_mul(8) <= total
}

/// Decodes PostgreSQL `NUMERIC(p, s)` typmod into a scaled-int64 scale (`store/schema.c:sift_f2_attr_num64`).
#[inline]
pub const fn attr_num64_scale(is_numeric: bool, typmod: i32, max_scale: i32) -> Option<u8> {
    if !is_numeric || typmod < 4 {
        return None;
    }
    let raw = typmod - 4;
    let p = (raw >> 16) & 0xffff;
    let s = ((raw & 0x7ff) ^ 1024) - 1024;
    if p > max_scale || s < 0 || s > p {
        return None;
    }
    Some(s as u8)
}

/// Counts contiguous leaves belonging to attribute `att` (`store/schema.c:sift_f2_store_attr_leaves`).
#[inline]
pub fn store_attr_leaves(first_leaf: i32, leaf_attno: &[i16], att: i16) -> usize {
    if first_leaf < 0 {
        return 0;
    }
    let mut n = 0usize;
    let mut c = first_leaf as usize;
    while c < leaf_attno.len() && leaf_attno[c] == att {
        n += 1;
        c += 1;
    }
    n
}

/// Encodes a range bound comparison `(lower/upper(r) <op> v)` into `(lo_val, hi_val, lo_strict, hi_strict)`
/// in the doubled-integer lane domain (`agg/range_qual.c:bound_test`).
#[inline]
pub const fn range_bound_limits(
    v: i64,
    upper: bool,
    strategy: i32,
) -> Option<(i64, i64, bool, bool)> {
    const LIMIT: i64 = 1i64 << 62;
    // BTLess=1, BTLessEqual=2, BTEqual=3, BTGreaterEqual=4, BTGreater=5
    if v <= -LIMIT || v >= LIMIT || strategy < 1 || strategy > 5 {
        return None;
    }
    let u = if upper { 1i64 } else { 0i64 };
    let lo = 2 * v - u;
    let hi = 2 * v + (1 - u);
    let lo_val = if strategy == 5 {
        hi
    } else if strategy >= 3 {
        lo
    } else {
        i64::MIN + 1
    };
    let hi_val = if strategy == 1 {
        lo
    } else if strategy <= 3 {
        hi
    } else {
        i64::MAX
    };
    Some((lo_val, hi_val, strategy == 5, strategy == 1))
}

/// Maps a dynamic JSONB integer comparison `(btree strategy, value)` into `(is_eq, lo, hi)`
/// (`agg/zones_dyn.c`).
#[inline]
pub const fn dyn_int_range(strategy: i32, v: i64) -> Option<(bool, i64, i64)> {
    match strategy {
        3 => Some((true, v, v)),
        5 if v < i64::MAX => Some((false, v + 1, i64::MAX)),
        4 => Some((false, v, i64::MAX)),
        1 if v > i64::MIN => Some((false, i64::MIN, v - 1)),
        2 => Some((false, i64::MIN, v)),
        _ => None,
    }
}

/// Computes the per-leaf dictionary-code eligibility mask for a table scan (`agg/scan_table.c:table_dict_leaves`).
pub fn table_dict_leaves_mask(
    col_leaves: &[i32],
    col_dict_ok: &[bool],
    nleaves: usize,
) -> Vec<bool> {
    let mut dict = vec![false; nleaves];
    let mut blocked = vec![false; nleaves];
    for (&leaf, &ok) in col_leaves.iter().zip(col_dict_ok.iter()) {
        if leaf >= 0 && (leaf as usize) < nleaves {
            let idx = leaf as usize;
            if ok {
                dict[idx] = true;
            } else {
                blocked[idx] = true;
            }
        }
    }
    for (d, b) in dict.iter_mut().zip(blocked.iter()) {
        if *b {
            *d = false;
        }
    }
    dict
}

/// Initializes a granule's live-row bitmap from `n` rows and optional `dead` mask (`agg/read.c:live_rows`).
#[inline]
pub fn live_rows_mask(n: usize, dead: Option<&[u64]>, out: &mut [u64]) {
    let words = n.div_ceil(64);
    out[..words].fill(!0u64);
    if (n & 63) != 0 && words > 0 {
        out[words - 1] = (1u64 << (n & 63)) - 1;
    }
    if let Some(d) = dead {
        for w in 0..words {
            out[w] &= !d[w];
        }
    }
}
