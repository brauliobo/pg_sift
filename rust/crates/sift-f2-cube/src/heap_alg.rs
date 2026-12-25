//! Safe binary max-heap (eviction priority) and Top-K newest-row min-heap
//! algorithms for Format 2.5 scope cube builds.

use core::cmp::Ordering;

pub const NOT_IN_HEAP: u32 = u32::MAX;
pub const TOPK_CAP: u32 = 64;
pub const GRANULE_ROW_BITS: u32 = 13;
pub const GRANULE_ROW_MASK: u32 = (1u32 << GRANULE_ROW_BITS) - 1;
pub const TOPK_COMPACT_GRANS: u32 = 1u32 << 19;

/// Binary max-heap indexed by key ordinal over an external `size` slice.
#[derive(Debug)]
pub struct MaxHeapView<'a> {
    pub n: u32,
    pub cmps: u64,
    pub size: &'a [usize],
    pub ord: &'a mut [u32],
    pub pos: &'a mut [u32],
}

impl<'a> MaxHeapView<'a> {
    #[inline]
    fn bigger(&mut self, i: u32, j: u32) -> bool {
        self.cmps = self.cmps.wrapping_add(1);
        let oi = self.ord[i as usize] as usize;
        let oj = self.ord[j as usize] as usize;
        self.size[oi] > self.size[oj]
    }

    #[inline]
    fn swap(&mut self, i: u32, j: u32) {
        let oi = self.ord[i as usize];
        let oj = self.ord[j as usize];
        self.ord[i as usize] = oj;
        self.ord[j as usize] = oi;
        self.pos[oj as usize] = i;
        self.pos[oi as usize] = j;
    }

    fn sift_up(&mut self, mut i: u32) {
        while i > 0 {
            let p = (i - 1) / 2;
            if !self.bigger(i, p) {
                break;
            }
            self.swap(i, p);
            i = p;
        }
    }

    fn sift_down(&mut self, mut i: u32) {
        loop {
            let l = 2 * i + 1;
            let r = l + 1;
            let mut m = i;
            if l < self.n && self.bigger(l, m) {
                m = l;
            }
            if r < self.n && self.bigger(r, m) {
                m = r;
            }
            if m == i {
                return;
            }
            self.swap(i, m);
            i = m;
        }
    }

    /// Inserts or updates priority of key `k` and restores the max-heap invariant.
    pub fn set(&mut self, k: u32) {
        let ku = k as usize;
        if self.pos[ku] == NOT_IN_HEAP {
            let idx = self.n;
            self.n += 1;
            self.ord[idx as usize] = k;
            self.pos[ku] = idx;
        }
        let p1 = self.pos[ku];
        self.sift_up(p1);
        let p2 = self.pos[ku];
        self.sift_down(p2);
    }

    /// Removes key `k` if present and restores the max-heap invariant.
    pub fn remove(&mut self, k: u32) {
        let ku = k as usize;
        let i = self.pos[ku];
        if i == NOT_IN_HEAP {
            return;
        }
        let last = self.n - 1;
        self.swap(i, last);
        self.n = last;
        self.pos[ku] = NOT_IN_HEAP;
        if i < self.n {
            let elem = self.ord[i as usize];
            self.set(elem);
        }
    }

    /// Returns the ordinal at the top of the heap, or `u32::MAX` when empty.
    #[inline]
    pub fn top(&self) -> u32 {
        if self.n == 0 { u32::MAX } else { self.ord[0] }
    }
}

/// Top-K row identity `(time, gidx, row_ord)`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TopKNewest {
    pub time: i64,
    pub gidx: u32,
    pub row_ord: u32,
}

/// Zero-copy trait allowing FFI `#[repr(C)]` entry types to use safe heap ops directly.
pub trait TopKEntry: Copy {
    fn as_newest(&self) -> TopKNewest;
    fn from_newest(v: TopKNewest) -> Self;
}

impl TopKEntry for TopKNewest {
    #[inline]
    fn as_newest(&self) -> TopKNewest {
        *self
    }

    #[inline]
    fn from_newest(v: TopKNewest) -> Self {
        v
    }
}

/// Borrowed part-order table mapping granule bases to logical tie-break ranks.
#[derive(Copy, Clone, Debug)]
pub struct TopKOrderView<'a> {
    pub base: &'a [u32],
    pub rank: &'a [u32],
}

impl<'a> TopKOrderView<'a> {
    /// Returns the tie-break rank of the part containing `gidx`.
    #[inline]
    pub fn rank_of(&self, gidx: u32) -> u32 {
        let mut lo = 0usize;
        let mut hi = self.base.len();
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if self.base[mid] <= gidx {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        self.rank[lo]
    }
}

/// Total order on `TopKNewest` by `(time, gidx, row_ord)`.
#[inline]
pub fn newest_cmp(a: &TopKNewest, b: &TopKNewest) -> i32 {
    if a.time != b.time {
        return if a.time < b.time { -1 } else { 1 };
    }
    if a.gidx != b.gidx {
        return if a.gidx < b.gidx { -1 } else { 1 };
    }
    i32::from(a.row_ord > b.row_ord) - i32::from(a.row_ord < b.row_ord)
}

/// Ring comparison honoring optional part-rank tie breaking on equal timestamps.
#[inline]
pub fn ring_cmp(order: Option<TopKOrderView<'_>>, a: &TopKNewest, b: &TopKNewest) -> i32 {
    if let Some(ord) = order
        && !ord.base.is_empty()
        && a.time == b.time
        && a.gidx != b.gidx
    {
        let ra = ord.rank_of(a.gidx);
        let rb = ord.rank_of(b.gidx);
        if ra != rb {
            return if ra < rb { -1 } else { 1 };
        }
    }
    newest_cmp(a, b)
}

/// Effective Top-K ring depth (0 defaults to `TOPK_CAP`).
#[inline]
pub const fn topk_depth(depth: u32) -> u32 {
    if depth != 0 { depth } else { TOPK_CAP }
}

/// Returns whether a ring heap is truncated (`invalid` or dropped below `TOPK_CAP`).
#[inline]
pub const fn topk_truncated(invalid: bool, dropped: bool, depth: u32) -> bool {
    invalid || (dropped && topk_depth(depth) < TOPK_CAP)
}

/// Returns whether a row at `time` might enter the heap and updates `dropped`.
#[inline]
pub fn topk_wants(
    invalid: bool,
    n: u32,
    depth: u32,
    root_time: Option<i64>,
    dropped: &mut bool,
    time: i64,
) -> bool {
    if invalid {
        return false;
    }
    let wants = if n < topk_depth(depth) {
        true
    } else {
        match root_time {
            Some(rt) => time >= rt,
            None => true,
        }
    };
    *dropped |= !wants;
    wants
}

#[inline]
fn topk_swap<E: TopKEntry>(entries: &mut [E], excl_bits: &mut u64, i: usize, j: usize) {
    entries.swap(i, j);
    let bi = (*excl_bits >> i) & 1;
    let bj = (*excl_bits >> j) & 1;
    if bi != bj {
        *excl_bits ^= (1u64 << i) | (1u64 << j);
    }
}

#[inline]
fn topk_set_excl(excl_bits: &mut u64, i: usize, excl: bool) {
    if excl {
        *excl_bits |= 1u64 << i;
    } else {
        *excl_bits &= !(1u64 << i);
    }
}

/// Restores the min-heap invariant downwards from `i` within `entries[..n]`.
pub fn topk_sift_down<E: TopKEntry>(
    entries: &mut [E],
    n: usize,
    excl_bits: &mut u64,
    order: Option<TopKOrderView<'_>>,
    mut i: usize,
) {
    loop {
        let l = 2 * i + 1;
        let r = l + 1;
        let mut m = i;
        if l < n && ring_cmp(order, &entries[l].as_newest(), &entries[m].as_newest()) < 0 {
            m = l;
        }
        if r < n && ring_cmp(order, &entries[r].as_newest(), &entries[m].as_newest()) < 0 {
            m = r;
        }
        if m == i {
            return;
        }
        topk_swap(entries, excl_bits, i, m);
        i = m;
    }
}

/// Inserts a new element at index `i` (caller already grew `entries` and bumped `n`)
/// and sifts it upward to restore the min-heap invariant.
pub fn topk_insert_sift_up<E: TopKEntry>(
    entries: &mut [E],
    excl_bits: &mut u64,
    order: Option<TopKOrderView<'_>>,
    mut i: usize,
    cand: TopKNewest,
    excl: bool,
) {
    entries[i] = E::from_newest(cand);
    topk_set_excl(excl_bits, i, excl);
    while i > 0 {
        let p = (i - 1) / 2;
        if ring_cmp(order, &entries[i].as_newest(), &entries[p].as_newest()) >= 0 {
            break;
        }
        topk_swap(entries, excl_bits, i, p);
        i = p;
    }
}

/// Offers `cand` against a full min-heap (`n == depth`), replacing the root when newer.
pub fn topk_offer_full<E: TopKEntry>(
    entries: &mut [E],
    n: usize,
    excl_bits: &mut u64,
    order: Option<TopKOrderView<'_>>,
    cand: TopKNewest,
    excl: bool,
) {
    if n > 0 && ring_cmp(order, &cand, &entries[0].as_newest()) > 0 {
        entries[0] = E::from_newest(cand);
        topk_set_excl(excl_bits, 0, excl);
        topk_sift_down(entries, n, excl_bits, order, 0);
    }
}

/// Computes the sorted-descending exclusion bitmask over `entries`.
pub fn topk_excl_mask<E: TopKEntry>(
    entries: &[E],
    excl_bits: u64,
    order: Option<TopKOrderView<'_>>,
) -> u64 {
    if excl_bits == 0 || entries.is_empty() {
        return 0;
    }
    let n = entries.len().min(TOPK_CAP as usize);
    let mut items = [(TopKNewest::default(), 0u8); TOPK_CAP as usize];
    for i in 0..n {
        items[i] = (entries[i].as_newest(), ((excl_bits >> i) & 1) as u8);
    }
    items[..n].sort_by(|a, b| {
        let c = ring_cmp(order, &a.0, &b.0);
        (-c).cmp(&0)
    });
    let mut mask = 0u64;
    for (i, item) in items[..n].iter().enumerate() {
        if item.1 != 0 {
            mask |= 1u64 << i;
        }
    }
    mask
}

/// Packs `(gidx, row_ord)` into a 32-bit compact Top-K location word.
#[inline]
pub const fn topk_loc_pack(gidx: u32, row_ord: u32) -> u32 {
    (gidx << GRANULE_ROW_BITS) | (row_ord & GRANULE_ROW_MASK)
}

/// Encodes `entries` sorted newest-first into either wide (16-byte) or compact
/// (12-byte) delta-timestamp wire records.
///
/// Returns `Err(&'static str)` if `!wide` and any entry has `gidx >= TOPK_COMPACT_GRANS`.
pub fn topk_encode_wire<E: TopKEntry>(
    entries: &[E],
    order: Option<TopKOrderView<'_>>,
    wide: bool,
    out: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let n = entries.len().min(TOPK_CAP as usize);
    let mut sorted = [TopKNewest::default(); TOPK_CAP as usize];
    for i in 0..n {
        sorted[i] = entries[i].as_newest();
    }
    sorted[..n].sort_by(|a, b| {
        let c = ring_cmp(order, a, b);
        (-c).cmp(&0)
    });
    let rec_size = if wide { 16 } else { 12 };
    out.reserve(n * rec_size);
    for i in 0..n {
        let time = if i == 0 {
            sorted[0].time
        } else {
            (sorted[i - 1].time as u64).wrapping_sub(sorted[i].time as u64) as i64
        };
        if !wide && sorted[i].gidx >= TOPK_COMPACT_GRANS {
            return Err("scope ring: granule does not fit a compact entry");
        }
        out.extend_from_slice(&time.to_le_bytes());
        if wide {
            out.extend_from_slice(&sorted[i].gidx.to_le_bytes());
            out.extend_from_slice(&(sorted[i].row_ord as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        } else {
            let loc = topk_loc_pack(sorted[i].gidx, sorted[i].row_ord);
            out.extend_from_slice(&loc.to_le_bytes());
        }
    }
    Ok(())
}

/// Compares two `TopKNewest` entries as a standard `Ordering`.
#[inline]
pub fn newest_ordering(a: &TopKNewest, b: &TopKNewest) -> Ordering {
    newest_cmp(a, b).cmp(&0)
}
