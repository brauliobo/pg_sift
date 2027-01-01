//! What the granules of a derived list depend on, as the list itself stores it when it has no dependencies section.

use sift_f2_wire::lookup_deps::DepRefs;

use super::deps_writer::GranDepsSummary;
use super::{SIFT_DERIVED_LIST_BYPASS_ONLY, SIFT_DERIVED_LIST_DEPS, SIFT_DERIVED_LIST_REFS};
use crate::{le, rup8_u64};

const SPAN_BYTES: usize = 8;
const SUMMARY_BYTES: usize = 40;

#[derive(Copy, Clone, Debug, Default)]
pub struct ListDeps<'a> {
    dependent: Option<&'a [u8]>,
    refs: Option<ListRefs<'a>>,
}

#[derive(Copy, Clone, Debug)]
struct ListRefs<'a> {
    spans: &'a [[u8; SPAN_BYTES]],
    data: &'a [u8],
    summarized: bool,
}

/// One granule. An old list has the references alone, without the summary of their keys.
#[derive(Copy, Clone, Debug, Default)]
pub struct ListGranule<'a> {
    pub summary: Option<SummarizedGranule<'a>>,
    refs: &'a [u8],
}

#[derive(Copy, Clone, Debug)]
pub struct SummarizedGranule<'a> {
    pub head: GranDepsSummary,
    pub fk_bytes: &'a [u8],
    pub map_bytes: &'a [u8],
}

impl<'a> ListDeps<'a> {
    /// Checks the end of a list section, from its last dictionary to its pre-aggregate. None when it is damaged.
    pub fn parse(tail: &'a [u8], flags: u16, ngranules: u32) -> Option<Self> {
        let has_refs = flags & SIFT_DERIVED_LIST_REFS != 0;
        if tail.is_empty() {
            return (!has_refs).then(Self::default);
        }
        if ngranules == 0 || flags & SIFT_DERIVED_LIST_BYPASS_ONLY != 0 {
            return None;
        }
        let bitmap_bytes = rup8_u64(u64::from(ngranules).div_ceil(8)) as usize;
        let (bitmap, rest) = tail.split_at_checked(bitmap_bytes)?;
        let dependent = &bitmap[..ngranules.div_ceil(8) as usize];
        if !has_refs {
            return rest.is_empty().then_some(Self { dependent: Some(dependent), refs: None });
        }
        let (spans, data) = rest.split_at_checked(ngranules as usize * SPAN_BYTES)?;
        let refs = ListRefs { spans: spans.as_chunks().0, data, summarized: flags & SIFT_DERIVED_LIST_DEPS != 0 };
        let mut used = 0;
        for span in refs.spans {
            let (off, len) = (le::u32_at(span, 0) as usize, le::u32_at(span, 4) as usize);
            if len != 0 && off != used {
                return None;
            }
            used += len;
            if used > data.len() {
                return None;
            }
        }
        (rup8_u64(used as u64) == data.len() as u64).then_some(Self { dependent: Some(dependent), refs: Some(refs) })
    }

    pub const fn has_refs(&self) -> bool {
        self.refs.is_some()
    }

    /// The list says of each granule whether it depends on the lookup.
    pub const fn lists_dependents(&self) -> bool {
        self.dependent.is_some()
    }

    /// The list says that no granule depends on the lookup.
    pub fn none_dependent(&self) -> bool {
        self.dependent.is_some_and(|bits| bits.iter().all(|byte| *byte == 0))
    }

    /// None when the list does not say.
    pub fn is_dependent(&self, g: u32) -> Option<bool> {
        self.dependent.map(|bits| bits.get(g as usize / 8).is_some_and(|byte| byte >> (g % 8) & 1 != 0))
    }

    /// Bytes that the list stores for the granule.
    pub fn span(&self, g: u32) -> &'a [u8] {
        let Some(refs) = self.refs else { return &[] };
        let Some(span) = refs.spans.get(g as usize) else { return &[] };
        let (off, len) = (le::u32_at(span, 0) as usize, le::u32_at(span, 4) as usize);
        refs.data.get(off..off + len).unwrap_or_default()
    }

    /// None when the granule is damaged.
    pub fn granule(&self, g: u32) -> Option<ListGranule<'a>> {
        let span = self.span(g);
        if span.is_empty() || !self.refs.is_some_and(|refs| refs.summarized) {
            return Some(ListGranule { summary: None, refs: span });
        }
        let (head, rest) = span.split_at_checked(SUMMARY_BYTES)?;
        let head = GranDepsSummary {
            fk_min: le::i64_at(head, 0),
            fk_max: le::i64_at(head, 8),
            fk_bloom: le::u64_at(head, 16),
            map_bloom: le::u64_at(head, 24),
            n_fks: le::u32_at(head, 32),
            n_maps: le::u32_at(head, 36),
        };
        let (fk_bytes, rest) = rest.split_at_checked(head.n_fks as usize * 8)?;
        let (map_bytes, refs) = rest.split_at_checked(head.n_maps as usize * 8)?;
        Some(ListGranule { summary: Some(SummarizedGranule { head, fk_bytes, map_bytes }), refs })
    }
}

impl<'a> ListGranule<'a> {
    pub const fn refs(&self, n_out: u16) -> DepRefs<'a> {
        DepRefs::new(self.refs, None, n_out)
    }
}

impl<'a> SummarizedGranule<'a> {
    pub fn fks(&self) -> impl Iterator<Item = i64> + 'a {
        self.fk_bytes.as_chunks().0.iter().map(|key| i64::from_le_bytes(*key))
    }

    pub fn maps(&self) -> impl Iterator<Item = i64> + 'a {
        self.map_bytes.as_chunks().0.iter().map(|key| i64::from_le_bytes(*key))
    }
}
