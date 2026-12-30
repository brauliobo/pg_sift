//! Matcher of dictionary terms for a prefix, wildcard, fuzzy or regex leaf.
use crate::SiftQNode;
use crate::consts::{SQ_FUZZY, SQ_REGEX};
use crate::dispatch::sift_bm25_host_matcher_raw_pfx;
use crate::host::pg_pfree;
use crate::query_api::is_utf8;
use crate::query_match::{leaf_dead_prefix, leaf_match_inner};
use core::ptr::NonNull;
use sift_bm25::dict::driver::TermMatcherState;
use sift_bm25::dict::fst::FstView;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SQ_PREFIX, SQ_WILDCARD};
use sift_pg_base::guard::opt_slice;

#[derive(Debug)]
pub struct TermMatcher {
    leaf: NonNull<SiftQNode>,
    utf8: bool,
    state: TermMatcherState,
}

impl TermMatcher {
    /// # Safety
    /// `leaf` must be an analyzed query node that stays unchanged for the life of the matcher.
    pub(crate) unsafe fn new(leaf: &SiftQNode) -> Result<Self, SiftError> {
        // SAFETY: the node's text and the returned prefix are readable for their lengths.
        let state = unsafe {
            let text = opt_slice(leaf.text.cast::<u8>(), leaf.textlen.max(0) as usize);
            let (raw, owned, len) = if leaf.kind == SQ_FUZZY || leaf.kind == SQ_REGEX {
                sift_bm25_host_matcher_raw_pfx(leaf.kind, leaf.text, leaf.textlen, leaf.re)?
            } else {
                (core::ptr::null(), core::ptr::null_mut(), 0)
            };
            let prefix = opt_slice(raw.cast::<u8>(), len.max(0) as usize);
            let state = TermMatcherState::new(leaf.kind as i32, text, leaf.field, prefix);
            if !owned.is_null() {
                pg_pfree(owned);
            }
            state?
        };
        Ok(Self { leaf: NonNull::from(leaf), utf8: is_utf8(), state })
    }

    fn leaf(&self) -> &SiftQNode {
        // SAFETY: `new` requires the node to outlive the matcher unchanged.
        unsafe { self.leaf.as_ref() }
    }

    pub(crate) fn bounds(&self) -> (&[u8], Option<&[u8]>) {
        (&self.state.lo, self.state.hi.as_deref())
    }

    pub(crate) fn skips(&self) -> bool {
        self.state.skips
    }

    pub(crate) fn matches(&self, term: &[u8]) -> Result<bool, SiftError> {
        match self.state.strip_for_match(term) {
            Some(word) => leaf_match_inner(self.leaf(), word, self.utf8),
            None => Ok(false),
        }
    }

    /// The next term that can match, empty when none can, or `None` when `term` rules nothing out.
    pub(crate) fn skip(&self, term: &[u8]) -> Option<Vec<u8>> {
        let word = self.state.strip_for_match(term)?;
        let dead = leaf_dead_prefix(self.leaf(), word, self.utf8);
        (dead > 0).then(|| self.state.skip_bound(term, dead).unwrap_or_default())
    }

    /// The dictionary blocks an FST narrows the leaf to, or `None` when it cannot answer the leaf.
    pub(crate) fn fst_blocks(&self, fst: &FstView<'_>) -> Option<Vec<u64>> {
        let leaf = self.leaf();
        let field = (self.state.field != 0).then_some(self.state.field);
        // SAFETY: the node's text and tail are readable for their lengths.
        let (text, tail) = unsafe {
            (
                opt_slice(leaf.text.cast::<u8>(), leaf.textlen.max(0) as usize),
                opt_slice(leaf.tail, leaf.ntail.max(0) as usize),
            )
        };
        let mut blocks = Vec::new();
        let mut push = |block: u64| {
            blocks.push(block);
            true
        };
        let handled = match leaf.kind {
            SQ_PREFIX => {
                fst.scan_prefix(text, field, &mut push);
                true
            }
            SQ_WILDCARD => fst.scan_wildcard(text, field, &mut push),
            SQ_REGEX => fst.scan_regex(text, field, &mut push),
            SQ_FUZZY => {
                let head = &text[..(leaf.headlen.max(0) as usize).min(text.len())];
                fst.scan_fuzzy_u32(head, tail, leaf.fuzzy.clamp(0, 255) as u8, field, &mut push)
            }
            _ => false,
        };
        handled.then_some(blocks)
    }
}
