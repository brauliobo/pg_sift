//! Safe faceting chunk-buffer, dirty-segment live view cache, posting leapfrog,
//! forward-TID iteration, and k-way min-heap dictionary merge driver drained from
//! `src/bm25/facet/facet.c` into `#![forbid(unsafe_code)]` Rust.

use core::cmp::Ordering;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::BinaryHeap;

use sift_host::SiftError;

use crate::facet_logic::{
    AddPagePlanArgs, FacetQSb, PrepareTrimKeepArgs, add_page_plan, count_rows_total, grp_has_key,
    prepare_trim_keep, qsb_lower_bound,
};
use crate::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};

const ROW_BYTES: usize = SIFT_OFFMASK_WORDS * 8;
const GRP_SIZEOF: usize = 56;
const PTR_SIZE: usize = 8;

/// Filtered live-doc view of one query superblock against one dirty segment.
#[derive(Clone, Debug)]
pub struct LiveView {
    pub sb: u32,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
    pub rows: Vec<[u64; SIFT_OFFMASK_WORDS]>,
}

impl LiveView {
    #[inline]
    pub(crate) fn charged_bytes(&self) -> usize {
        GRP_SIZEOF + self.rows.len() * ROW_BYTES
    }
}

/// Result of resolving a query superblock view for a segment.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ViewRef {
    /// No live matches in this superblock.
    Empty,
    /// Use the unmodified query group `qsb[sb_idx]`.
    Query(usize),
    /// Use filtered dirty view `seg_views[seg_idx][sb_idx]`.
    Filtered(usize, usize),
}

/// Safe state for one superblock-range chunk of `sift.facets()`.
#[derive(Debug, Default)]
pub struct FacetChunkState {
    pub qsb: Vec<FacetQSb>,
    pub qsb_cap: usize,
    pub rows: Vec<[u64; SIFT_OFFMASK_WORDS]>,
    pub row_cap: usize,
    pub viewbytes: usize,
    pub chunk_cut: bool,
    pub cutoff_sb: u32,
    pub total: i64,
    pub dirty: Vec<bool>,
    pub views: Vec<Vec<Option<LiveView>>>,
    pub viewed: Vec<Vec<bool>>,
    pub use_query: Vec<Vec<bool>>,
}

impl FacetChunkState {
    pub fn reset(&mut self) {
        self.qsb = Vec::new();
        self.qsb_cap = 0;
        self.rows = Vec::new();
        self.row_cap = 0;
        self.viewbytes = 0;
        self.chunk_cut = false;
        self.cutoff_sb = 0;
        self.total = 0;
        self.dirty.clear();
        self.views.clear();
        self.viewed.clear();
        self.use_query.clear();
    }

    pub fn mem_bytes(&self) -> usize {
        self.qsb_cap * core::mem::size_of::<FacetQSb>()
            + self.qsb.len() * GRP_SIZEOF
            + self.row_cap * ROW_BYTES
            + self.viewbytes
    }

    #[inline]
    pub fn fits(bytes: usize, work_mem_kb: usize) -> bool {
        bytes / 1024 <= work_mem_kb
    }

    /// Adds one matching heap page (`blk`, `offmask`) to the current chunk.
    /// Returns `false` if chunk must be cut at `sb`.
    pub fn add_page(
        &mut self,
        blk: u32,
        offmask: [u64; SIFT_OFFMASK_WORDS],
        chunk_sbs: u32,
        work_mem_kb: usize,
    ) -> bool {
        let sb = blk / (SIFT_SB_PAGES as u32);
        let page = (blk as usize) & (SIFT_SB_PAGES - 1);
        let nqsb = self.qsb.len() as i64;
        let last_sb = self.qsb.last().map_or(0, |q| q.sb);
        let (accept, new_sb, next_qcap, next_rcap) = add_page_plan(AddPagePlanArgs {
            sb,
            nqsb,
            last_sb,
            qsbcap: self.qsb_cap as i64,
            nrows: self.rows.len() as i64,
            rowcap: self.row_cap as i64,
            viewbytes: self.viewbytes,
            chunk_sbs,
            work_mem_kb,
            qsb_sizeof: core::mem::size_of::<FacetQSb>(),
            grp_sizeof: GRP_SIZEOF,
            row_sizeof: ROW_BYTES,
        });
        if !accept {
            if !new_sb && let Some(popped) = self.qsb.pop() {
                self.rows.truncate(popped.row as usize);
            }
            self.cutoff_sb = sb;
            self.chunk_cut = true;
            return false;
        }
        self.qsb_cap = next_qcap as usize;
        self.row_cap = next_rcap as usize;
        if new_sb {
            self.qsb.push(FacetQSb {
                sb,
                row: self.rows.len() as i64,
                pages: [0; SIFT_PAGEMASK_WORDS],
            });
        }
        if let Some(q) = self.qsb.last_mut() {
            q.pages[page / 64] |= 1u64 << (page % 64);
        }
        self.rows.push(offmask);
        true
    }

    pub fn recompute_total(&mut self) -> i64 {
        self.total = count_rows_total(&self.rows);
        self.total
    }

    pub(crate) fn trim_chunk(&mut self, keep_qsb: usize) {
        self.cutoff_sb = self.qsb[keep_qsb].sb;
        self.chunk_cut = true;
        let keep_rows = self.qsb[keep_qsb].row as usize;
        self.rows.truncate(keep_rows);
        self.qsb.truncate(keep_qsb);
        self.recompute_total();
    }

    pub fn query_rows_for(&self, i: usize) -> &[[u64; SIFT_OFFMASK_WORDS]] {
        let start = self.qsb[i].row as usize;
        let end = if i + 1 < self.qsb.len() {
            self.qsb[i + 1].row as usize
        } else {
            self.rows.len()
        };
        &self.rows[start..end]
    }

    /// Computes a filtered live view for `qsb[i]` against one dirty segment.
    /// `probe_sb(sb)` returns `None` if absent, `Some(false)` if clean, `Some(true)` if dirty.
    /// `page_live(page)` fills the live offset mask for `page`.
    pub fn build_live_view<P, L>(
        &mut self,
        i: usize,
        work_mem_kb: usize,
        check_budget: bool,
        mut probe_sb: P,
        mut page_live: L,
    ) -> Result<(Option<LiveView>, bool, usize), SiftError>
    where
        P: FnMut(u32) -> Result<Option<bool>, SiftError>,
        L: FnMut(i32) -> Result<[u64; SIFT_OFFMASK_WORDS], SiftError>,
    {
        let sb = self.qsb[i].sb;
        let q_pages = self.qsb[i].pages;
        let row_base = self.qsb[i].row as usize;
        let Some(is_dirty) = probe_sb(sb)? else {
            return Ok((None, false, 0));
        };
        if !is_dirty {
            return Ok((None, true, 0));
        }
        let mut kept = Vec::new();
        let mut out_pages = [0u64; SIFT_PAGEMASK_WORDS];
        let mut idx = 0usize;
        for (wd, &pw) in q_pages.iter().enumerate() {
            let mut m = pw;
            while m != 0 {
                let page = (wd * 64 + m.trailing_zeros() as usize) as i32;
                let live = page_live(page)?;
                let src = self.rows[row_base + idx];
                let mut row = [0u64; SIFT_OFFMASK_WORDS];
                let mut any = 0u64;
                for k in 0..SIFT_OFFMASK_WORDS {
                    row[k] = src[k] & live[k];
                    any |= row[k];
                }
                if any != 0 {
                    out_pages[wd] |= 1u64 << (page % 64);
                    kept.push(row);
                }
                idx += 1;
                m &= m - 1;
            }
        }
        if kept.is_empty() {
            return Ok((None, false, 0));
        }
        let need = GRP_SIZEOF + kept.len() * ROW_BYTES;
        if check_budget && !Self::fits(self.mem_bytes() + need, work_mem_kb) {
            return Ok((None, false, need));
        }
        self.viewbytes += need;
        Ok((
            Some(LiveView {
                sb,
                pages: out_pages,
                rows: kept,
            }),
            false,
            0,
        ))
    }

    /// Initializes segment view slots, trimming the chunk to fit `work_mem_kb`.
    /// Returns `Ok(Some(extra_need))` if even SB 0 exceeds `work_mem_kb`.
    pub fn prepare_segments<F>(
        &mut self,
        dirty_flags: &[bool],
        work_mem_kb: usize,
        mut make_view: F,
    ) -> Result<Option<usize>, SiftError>
    where
        F: FnMut(
            &mut Self,
            usize,
            usize,
            bool,
        ) -> Result<(Option<LiveView>, bool, usize), SiftError>,
    {
        let n_dirty = dirty_flags.iter().filter(|&&d| d).count();
        let keep = prepare_trim_keep(PrepareTrimKeepArgs {
            n_dirty,
            nqsb: self.qsb.len() as i64,
            qsbcap: self.qsb_cap as i64,
            rowcap: self.row_cap as i64,
            work_mem_kb,
            qsb_sizeof: core::mem::size_of::<FacetQSb>(),
            grp_sizeof: GRP_SIZEOF,
            row_sizeof: ROW_BYTES,
            ptr_size: PTR_SIZE,
        });
        if keep > 0 {
            self.trim_chunk(keep as usize);
        }
        let nseg = dirty_flags.len();
        let nqsb = self.qsb.len();
        self.dirty = dirty_flags.to_vec();
        self.views.clear();
        self.viewed.clear();
        self.use_query.clear();
        for &d in dirty_flags {
            if d {
                self.viewbytes += nqsb * (PTR_SIZE + 1);
                self.views.push(vec![None; nqsb]);
                self.viewed.push(vec![false; nqsb]);
                self.use_query.push(vec![false; nqsb]);
            } else {
                self.views.push(Vec::new());
                self.viewed.push(Vec::new());
                self.use_query.push(Vec::new());
            }
        }
        let worst_views = n_dirty.saturating_mul(nqsb * GRP_SIZEOF + self.rows.len() * ROW_BYTES);
        if n_dirty > 0 && nqsb > 1 && !Self::fits(self.mem_bytes() + worst_views, work_mem_kb) {
            for i in 0..nqsb {
                for s in 0..nseg {
                    if !self.dirty[s] {
                        continue;
                    }
                    let (lv, is_q, need) = make_view(self, s, i, true)?;
                    if need > 0 {
                        if i == 0 {
                            return Ok(Some(need));
                        }
                        for p in 0..s {
                            if self.dirty[p] {
                                if let Some(old) = self.views[p][i].take() {
                                    self.viewbytes =
                                        self.viewbytes.saturating_sub(old.charged_bytes());
                                }
                                self.viewed[p][i] = false;
                                self.use_query[p][i] = false;
                            }
                        }
                        self.viewbytes = self
                            .viewbytes
                            .saturating_sub(n_dirty * (nqsb - i) * (PTR_SIZE + 1));
                        self.trim_chunk(i);
                        return Ok(None);
                    }
                    self.views[s][i] = lv;
                    self.use_query[s][i] = is_q;
                    self.viewed[s][i] = true;
                }
            }
        }
        Ok(None)
    }

    pub fn resolve_view<F>(
        &mut self,
        seg: usize,
        i: usize,
        mut make_view: F,
    ) -> Result<ViewRef, SiftError>
    where
        F: FnMut(&mut Self, usize, usize) -> Result<(Option<LiveView>, bool), SiftError>,
    {
        if !self.dirty[seg] {
            return Ok(ViewRef::Query(i));
        }
        if !self.viewed[seg][i] {
            let (lv, is_q) = make_view(self, seg, i)?;
            self.views[seg][i] = lv;
            self.use_query[seg][i] = is_q;
            self.viewed[seg][i] = true;
        }
        if self.use_query[seg][i] {
            Ok(ViewRef::Query(i))
        } else if self.views[seg][i].is_some() {
            Ok(ViewRef::Filtered(seg, i))
        } else {
            Ok(ViewRef::Empty)
        }
    }

    pub(crate) fn view_has_key(&self, v: ViewRef, key: u64) -> bool {
        match v {
            ViewRef::Empty => false,
            ViewRef::Query(i) => grp_has_key(&self.qsb[i].pages, self.query_rows_for(i), key),
            ViewRef::Filtered(s, i) => match &self.views[s][i] {
                Some(lv) => grp_has_key(&lv.pages, &lv.rows, key),
                None => false,
            },
        }
    }

    /// Counts matches of an inline term across `inline_keys` (`count_inline`).
    pub fn count_inline<F>(
        &mut self,
        seg: usize,
        inline_keys: &[u64],
        mut make_view: F,
    ) -> Result<i64, SiftError>
    where
        F: FnMut(&mut Self, usize, usize) -> Result<(Option<LiveView>, bool), SiftError>,
    {
        let mut n = 0i64;
        for &key in inline_keys {
            let sb = (key >> 16) as u32 / (SIFT_SB_PAGES as u32);
            let i = qsb_lower_bound(&self.qsb, 0, sb);
            if i < self.qsb.len() && self.qsb[i].sb == sb {
                let v = self.resolve_view(seg, i, &mut make_view)?;
                if self.view_has_key(v, key) {
                    n += 1;
                }
            }
        }
        Ok(n)
    }

    /// Tests whether `key` is in the unmodified query chunk (`count_key`).
    pub fn query_has_key(&self, key: u64) -> bool {
        let sb = (key >> 16) as u32 / (SIFT_SB_PAGES as u32);
        let i = qsb_lower_bound(&self.qsb, 0, sb);
        i < self.qsb.len()
            && self.qsb[i].sb == sb
            && grp_has_key(&self.qsb[i].pages, self.query_rows_for(i), key)
    }

    /// Iterates every matching `(block, offset)` TID in this chunk (`count_forward`).
    pub fn walk_tids<F>(&self, mut visit: F) -> Result<(), SiftError>
    where
        F: FnMut(u32, u16) -> Result<(), SiftError>,
    {
        for q in &self.qsb {
            let mut idx = 0usize;
            for (wd, &pw) in q.pages.iter().enumerate() {
                let mut pm = pw;
                while pm != 0 {
                    let pbit = pm.trailing_zeros() as usize;
                    let blk = q.sb * (SIFT_SB_PAGES as u32) + (wd * 64 + pbit) as u32;
                    let offmask = self.rows[(q.row as usize) + idx];
                    for (w, &ow) in offmask.iter().enumerate() {
                        let mut om = ow;
                        while om != 0 {
                            let obit = om.trailing_zeros() as usize;
                            let off = (w * 64 + obit + 1) as u16;
                            visit(blk, off)?;
                            om &= om - 1;
                        }
                    }
                    idx += 1;
                    pm &= pm - 1;
                }
            }
        }
        Ok(())
    }
}

#[derive(Eq, PartialEq)]
struct HeapItem {
    term: Vec<u8>,
    seg: usize,
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap on lexicographic term order, breaking ties by segment index.
        other
            .term
            .cmp(&self.term)
            .then_with(|| other.seg.cmp(&self.seg))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// K-way min-heap merge across `nseg` dictionary streams (`count_dict` in `facet.c`).
/// `next_term(seg)` advances segment `seg` and returns `Some(term_bytes)`.
/// `count_current(seg)` counts matching docs for segment `seg`'s current term.
/// `emit(term, total_count)` outputs a term whose summed count > 0.
pub fn merge_facet_dicts<N, C, E>(
    nseg: usize,
    mut next_term: N,
    mut count_current: C,
    mut emit: E,
) -> Result<(), SiftError>
where
    N: FnMut(usize) -> Result<Option<Vec<u8>>, SiftError>,
    C: FnMut(usize) -> Result<i64, SiftError>,
    E: FnMut(&[u8], i64) -> Result<(), SiftError>,
{
    let mut heap = BinaryHeap::with_capacity(nseg);
    for s in 0..nseg {
        if let Some(term) = next_term(s)? {
            heap.push(HeapItem { term, seg: s });
        }
    }
    while let Some(first) = heap.pop() {
        let cur_term = first.term;
        let mut total = count_current(first.seg)?;
        if let Some(nt) = next_term(first.seg)? {
            heap.push(HeapItem {
                term: nt,
                seg: first.seg,
            });
        }
        while let Some(top) = heap.peek() {
            if top.term != cur_term {
                break;
            }
            let Some(item) = heap.pop() else {
                break;
            };
            total += count_current(item.seg)?;
            if let Some(nt) = next_term(item.seg)? {
                heap.push(HeapItem {
                    term: nt,
                    seg: item.seg,
                });
            }
        }
        if total > 0 {
            emit(&cur_term, total)?;
        }
    }
    Ok(())
}
