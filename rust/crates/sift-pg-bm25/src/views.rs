//! Borrowed boundary views over BM25 query, plan, leaf, filter, wbuf, and run descriptors.
//!
//! Each view validates null/length invariants once at the FFI/descriptor boundary and
//! exposes safe Rust slices (`&'a [T]`) and `Option<&'a ...>` accessors so internal
//! evaluation, binding, iteration, and run-merge kernels avoid raw pointer arithmetic.

use core::ffi::{c_char, c_int};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_pg_base::guard::opt_slice;

use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CLeafTerm, CPhraseCheck, CSiftFilter, CSiftFilterSB, CSiftPlan,
    CSiftQNode, CSiftQuery, CWbufHit, CWbufTfs,
};
use crate::runs::{CBatch, CRunReader};
use crate::seg_abi::{CSiftAttrTest, CSiftSegment, pc64};

/// Returns the term byte slice of a [`CLeafTerm`].
///
/// # Safety
/// `term.term` must be null or valid for `term.len.max(0)` bytes for lifetime `'a`.
#[inline]
pub unsafe fn leaf_term_bytes<'a>(term: &'a CLeafTerm) -> &'a [u8] {
    let len = term.len.max(0) as usize;
    // SAFETY: caller guarantees `term.term` is valid for `len` bytes when non-null.
    unsafe { opt_slice(term.term.cast::<u8>(), len) }
}

/// Borrowed view over a [`CSiftFilter`] superblock/row bitmap table.
#[derive(Copy, Clone, Debug)]
pub struct FilterView<'a> {
    pub sbs: &'a [CSiftFilterSB],
    pub rows: &'a [[u64; SIFT_OFFMASK_WORDS]],
}

impl<'a> FilterView<'a> {
    /// Constructs a borrowed view from a raw [`CSiftFilter`] pointer.
    ///
    /// # Safety
    /// If non-null, `f` must point to an initialized `CSiftFilter` whose `sb` and `row`
    /// arrays remain valid for `nsb` and `nrow` elements respectively for `'a`.
    #[inline]
    pub unsafe fn from_raw(f: *const CSiftFilter) -> Option<Self> {
        if f.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `f` is non-null and initialized for `'a`.
        let r = unsafe { &*f };
        Some(Self {
            // SAFETY: caller guarantees `sb` is valid for `nsb` elements for `'a`.
            sbs: unsafe { opt_slice(r.sb, r.nsb.max(0) as usize) },
            // SAFETY: caller guarantees `row` is valid for `nrow` elements for `'a`.
            rows: unsafe { opt_slice(r.row, r.nrow.max(0) as usize) },
        })
    }

    /// Intersects `mask` with the filter's page row bitmap for `page` inside `fs_ref`.
    /// Returns `false` if the page is excluded by the filter.
    #[inline]
    pub fn apply_page_mask(
        &self,
        fs_ref: &CSiftFilterSB,
        page: usize,
        mask: &mut [u64; SIFT_OFFMASK_WORDS],
    ) -> bool {
        let (wd, bit) = (page / 64, page & 63);
        let Some(&pword) = fs_ref.pages.get(wd) else {
            return false;
        };
        if ((pword >> bit) & 1) == 0 {
            return false;
        }
        if ((fs_ref.lossy[wd] >> bit) & 1) != 0 {
            return true;
        }
        let mut row = 0u32;
        for w in 0..wd {
            row += pc64(fs_ref.pages[w] & !fs_ref.lossy[w]);
        }
        row += pc64(pword & !fs_ref.lossy[wd] & ((1u64 << bit) - 1));
        if let Some(frow) = self.rows.get((fs_ref.row + row) as usize) {
            for (dst, &src) in mask.iter_mut().zip(frow.iter()) {
                *dst &= src;
            }
        }
        true
    }
}

/// Borrowed view over a [`CEvalNode`] AST node and its child slice.
#[derive(Copy, Clone, Debug)]
pub struct EvalNodeView<'a> {
    pub raw: &'a CEvalNode,
    pub children: &'a [*mut CEvalNode],
}

impl<'a> EvalNodeView<'a> {
    /// Constructs a view from a reference to [`CEvalNode`].
    ///
    /// # Safety
    /// `node.child` must be null or valid for `node.nchild.max(0)` pointers for `'a`.
    #[inline]
    pub unsafe fn from_ref(node: &'a CEvalNode) -> Self {
        Self {
            raw: node,
            // SAFETY: caller guarantees `node.child` is valid for `node.nchild` elements.
            children: unsafe { opt_slice(node.child, node.nchild.max(0) as usize) },
        }
    }

    /// Constructs a view from a nullable raw [`CEvalNode`] pointer.
    ///
    /// # Safety
    /// If non-null, `node` must be initialized and its `child` slice valid for `'a`.
    #[inline]
    pub unsafe fn from_raw(node: *const CEvalNode) -> Option<Self> {
        if node.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `node` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*node) })
        }
    }

    #[inline]
    pub fn kind(&self) -> c_int {
        self.raw.kind
    }

    #[inline]
    pub fn leaf(&self) -> usize {
        self.raw.leaf.max(0) as usize
    }

    #[inline]
    pub fn phrase(&self) -> c_int {
        self.raw.phrase
    }
}

/// Borrowed view over a [`CSiftQNode`] query AST node.
#[derive(Copy, Clone, Debug)]
pub struct QNodeView<'a> {
    pub raw: &'a CSiftQNode,
    pub text: &'a [u8],
    pub terms: &'a [*mut c_char],
    pub termlens: &'a [c_int],
    pub offs: &'a [c_int],
    pub children: &'a [*mut CSiftQNode],
    pub tail: &'a [u32],
}

impl<'a> QNodeView<'a> {
    /// Constructs a borrowed view from a [`CSiftQNode`] reference.
    ///
    /// # Safety
    /// All array pointers in `node` must be null or valid for their declared lengths for `'a`.
    #[inline]
    pub unsafe fn from_ref(node: &'a CSiftQNode) -> Self {
        let nterms = node.nterms.max(0) as usize;
        Self {
            raw: node,
            // SAFETY: caller guarantees array pointers match their lengths for `'a`.
            text: unsafe { opt_slice(node.text.cast::<u8>(), node.textlen.max(0) as usize) },
            // SAFETY: caller guarantees `terms` is valid for `nterms`.
            terms: unsafe { opt_slice(node.terms, nterms) },
            // SAFETY: caller guarantees `termlens` is valid for `nterms`.
            termlens: unsafe { opt_slice(node.termlens, nterms) },
            // SAFETY: caller guarantees `offs` is valid for `nterms`.
            offs: unsafe { opt_slice(node.offs, nterms) },
            // SAFETY: caller guarantees `child` is valid for `nchild`.
            children: unsafe { opt_slice(node.child, node.nchild.max(0) as usize) },
            // SAFETY: caller guarantees `tail` is valid for `ntail`.
            tail: unsafe { opt_slice(node.tail, node.ntail.max(0) as usize) },
        }
    }
}

/// Borrowed view over a [`CEvalLeaf`] and its per-segment term tables.
#[derive(Copy, Clone, Debug)]
pub struct EvalLeafView<'a> {
    pub raw: &'a CEvalLeaf,
    pub nterms: &'a [c_int],
    pub terms: &'a [*mut CLeafTerm],
    pub uniq: &'a [*mut CLeafTerm],
    pub wide: Option<&'a [u8]>,
    pub wide_key: Option<&'a [u8]>,
    pub node: Option<&'a CSiftQNode>,
    pub phrase: Option<&'a CSiftQNode>,
}

impl<'a> EvalLeafView<'a> {
    /// Constructs a borrowed view of `leaf` with `nsegs` segment slots.
    ///
    /// # Safety
    /// All pointer arrays on `leaf` must be null or valid for `nsegs` / `nuniq` / `widelen` /
    /// `wide_keylen` for `'a`.
    #[inline]
    pub unsafe fn from_ref(leaf: &'a CEvalLeaf, nsegs: usize) -> Self {
        let wide = if leaf.wide.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `wide` is valid for `widelen` bytes.
            Some(unsafe { opt_slice(leaf.wide.cast::<u8>(), leaf.widelen.max(0) as usize) })
        };
        let wide_key = if leaf.wide_key.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `wide_key` is valid for `wide_keylen` bytes.
            Some(unsafe { opt_slice(leaf.wide_key.cast::<u8>(), leaf.wide_keylen.max(0) as usize) })
        };
        Self {
            raw: leaf,
            // SAFETY: caller guarantees `nterms` has `nsegs` entries when non-null.
            nterms: unsafe { opt_slice(leaf.nterms, nsegs) },
            // SAFETY: caller guarantees `terms` has `nsegs` entries when non-null.
            terms: unsafe { opt_slice(leaf.terms, nsegs) },
            // SAFETY: caller guarantees `uniq` has `nuniq` entries when non-null.
            uniq: unsafe { opt_slice(leaf.uniq, leaf.nuniq.max(0) as usize) },
            wide,
            wide_key,
            // SAFETY: caller guarantees `node` is null or valid for `'a`.
            node: unsafe { leaf.node.as_ref() },
            // SAFETY: caller guarantees `phrase` is null or valid for `'a`.
            phrase: unsafe { leaf.phrase.as_ref() },
        }
    }

    /// Returns the slice of [`CLeafTerm`]s resolved for segment `seg_idx`.
    ///
    /// # Safety
    /// `self.terms[seg_idx]` must be null or valid for `self.nterms[seg_idx].max(0)` items.
    #[inline]
    pub unsafe fn seg_terms(&self, seg_idx: usize) -> &'a [CLeafTerm] {
        let nt = self.nterms.get(seg_idx).copied().unwrap_or(0).max(0) as usize;
        let ptr = self
            .terms
            .get(seg_idx)
            .copied()
            .unwrap_or(core::ptr::null_mut());
        // SAFETY: caller guarantees `terms[seg_idx]` is valid for `nt` entries.
        unsafe { opt_slice(ptr, nt) }
    }

    /// Returns the total resolved term count across all segments.
    #[inline]
    pub fn total_seg_terms(&self) -> usize {
        self.nterms.iter().map(|&n| n.max(0) as usize).sum()
    }
}

/// Borrowed view over a [`CWbufTfs`] write-buffer term-frequency vector.
#[derive(Copy, Clone, Debug)]
pub struct WbufTfsView<'a> {
    pub dl: u16,
    pub field_dl: &'a [u16],
    pub leaf: &'a [i32],
    pub tf: &'a [u8],
}

impl<'a> WbufTfsView<'a> {
    /// Constructs a borrowed view from a [`CWbufTfs`] reference.
    ///
    /// # Safety
    /// `tfs.field_dl` must be null or valid for `tfs.nfields` items; `tfs.leaf` and `tfs.tf`
    /// must be null or valid for `tfs.n.max(0)` items for `'a`.
    #[inline]
    pub unsafe fn from_ref(tfs: &'a CWbufTfs) -> Self {
        let n = tfs.n.max(0) as usize;
        Self {
            dl: tfs.dl,
            // SAFETY: caller guarantees `field_dl` is valid for `nfields`.
            field_dl: unsafe { opt_slice(tfs.field_dl, usize::from(tfs.nfields)) },
            // SAFETY: caller guarantees `leaf` is valid for `n`.
            leaf: unsafe { opt_slice(tfs.leaf, n) },
            // SAFETY: caller guarantees `tf` is valid for `n`.
            tf: unsafe { opt_slice(tfs.tf, n) },
        }
    }
}

/// Borrowed view over a [`CSiftPlan`] query evaluation plan.
#[derive(Copy, Clone, Debug)]
pub struct Bm25PlanView<'a> {
    pub raw: &'a CSiftPlan,
    pub leaves: &'a [CEvalLeaf],
    pub segs: &'a [*mut CSiftSegment],
    pub segno: &'a [c_int],
    pub wbufno: &'a [c_int],
    pub mhit: &'a [CWbufHit],
    pub queries: &'a [*mut CSiftQuery],
    pub phr: &'a [CPhraseCheck],
    pub pleaf: &'a [c_int],
    pub phok: &'a [bool],
    pub segheap: &'a [bool],
    pub attrs: &'a [CSiftAttrTest],
    pub root: Option<&'a CEvalNode>,
    pub sure: Option<&'a CEvalNode>,
    pub filter: Option<FilterView<'a>>,
}

impl<'a> Bm25PlanView<'a> {
    /// Constructs a borrowed view over `plan`.
    ///
    /// # Safety
    /// All slice pointers on `plan` must be null or valid for their declared counts for `'a`.
    #[inline]
    pub unsafe fn from_ref(plan: &'a CSiftPlan) -> Self {
        let nsegs = plan.nsegs.max(0) as usize;
        let nwbuf = plan.nwbuf.max(0) as usize;
        let nleaves = plan.nleaves.max(0) as usize;
        let nmhit = plan.nmhit.max(0) as usize;
        Self {
            raw: plan,
            // SAFETY: caller guarantees `leaves` is valid for `nleaves`.
            leaves: unsafe { opt_slice(plan.leaves, nleaves) },
            // SAFETY: caller guarantees `seg` is valid for `nsegs`.
            segs: unsafe { opt_slice(plan.seg, nsegs) },
            // SAFETY: caller guarantees `segno` is valid for `nsegs`.
            segno: unsafe { opt_slice(plan.segno, nsegs) },
            // SAFETY: caller guarantees `wbufno` is valid for `nwbuf`.
            wbufno: unsafe { opt_slice(plan.wbufno, nwbuf) },
            // SAFETY: caller guarantees `mhit` is valid for `nmhit`.
            mhit: unsafe { opt_slice(plan.mhit, nmhit) },
            // SAFETY: caller guarantees `queries` is valid for `nqueries`.
            queries: unsafe { opt_slice(plan.queries, plan.nqueries.max(0) as usize) },
            // SAFETY: caller guarantees `phr` is valid for `nphr`.
            phr: unsafe { opt_slice(plan.phr, plan.nphr.max(0) as usize) },
            // SAFETY: caller guarantees `pleaf` is valid for `npleaf`.
            pleaf: unsafe { opt_slice(plan.pleaf, plan.npleaf.max(0) as usize) },
            // SAFETY: caller guarantees `phok` is valid for `nphr`.
            phok: unsafe { opt_slice(plan.phok, plan.nphr.max(0) as usize) },
            // SAFETY: caller guarantees `segheap` is valid for `nsegs`.
            segheap: unsafe { opt_slice(plan.segheap, nsegs) },
            // SAFETY: caller guarantees `attrs` is valid for `nattrs`.
            attrs: unsafe { opt_slice(plan.attrs, plan.nattrs.max(0) as usize) },
            // SAFETY: caller guarantees `root` is null or valid for `'a`.
            root: unsafe { plan.root.as_ref() },
            // SAFETY: caller guarantees `sure` is null or valid for `'a`.
            sure: unsafe { plan.sure.as_ref() },
            // SAFETY: caller guarantees `filter` is null or valid for `'a`.
            filter: unsafe { FilterView::from_raw(plan.filter) },
        }
    }

    /// Returns a borrowed [`EvalLeafView`] for `leaf_idx` if in range.
    ///
    /// # Safety
    /// The leaf's per-segment term tables must be valid for `self.segs.len()`.
    #[inline]
    pub unsafe fn leaf_view(&self, leaf_idx: usize) -> Option<EvalLeafView<'a>> {
        let leaf = self.leaves.get(leaf_idx)?;
        // SAFETY: caller guarantees `leaf`'s segment arrays match `self.segs.len()`.
        Some(unsafe { EvalLeafView::from_ref(leaf, self.segs.len()) })
    }
}

/// Borrowed view over a [`CRunReader`]'s current term, field lengths, attributes, and position record.
#[derive(Copy, Clone, Debug)]
pub struct RunReaderView<'a> {
    pub term: &'a [u8],
    pub dfdl: &'a [u16],
    pub attrs: &'a [i64],
    pub prec: &'a [u8],
}

impl<'a> RunReaderView<'a> {
    /// Constructs a borrowed view of `r`.
    ///
    /// # Safety
    /// `r.prec` must be null or valid for `r.prlen` bytes for `'a`.
    #[inline]
    pub unsafe fn from_ref(r: &'a CRunReader) -> Self {
        let tlen = (r.len.max(0) as usize).min(r.term.len());
        let nf = (r.nf.max(0) as usize).min(r.dfdl.len());
        Self {
            term: &r.term[..tlen],
            dfdl: &r.dfdl[..nf],
            attrs: &r.attrs,
            // SAFETY: caller guarantees `prec` is valid for `prlen` bytes when non-null.
            prec: unsafe { opt_slice(r.prec, r.prlen as usize) },
        }
    }
}

/// Borrowed slice view over the active postings buffered in a [`CBatch`].
#[derive(Copy, Clone, Debug)]
pub struct BatchView<'a> {
    pub keys: &'a [u64],
    pub tf: &'a [u8],
    pub dl: &'a [u16],
    pub plen: &'a [u32],
    pub pos: &'a [u8],
}

impl<'a> BatchView<'a> {
    /// Constructs a borrowed view of the `n` active postings in `bt`.
    ///
    /// # Safety
    /// `bt.pos` must be null or valid for `bt.poslen` bytes for `'a`.
    #[inline]
    pub unsafe fn from_ref(bt: &'a CBatch) -> Self {
        let n = (bt.n.max(0) as usize).min(bt.keys.len());
        Self {
            keys: &bt.keys[..n],
            tf: &bt.tf[..n],
            dl: &bt.dl[..n],
            plen: &bt.plen[..n],
            // SAFETY: caller guarantees `bt.pos` is valid for `bt.poslen` bytes when non-null.
            pos: unsafe { opt_slice(bt.pos, bt.poslen) },
        }
    }
}
