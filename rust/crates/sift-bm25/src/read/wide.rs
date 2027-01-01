use std::collections::BTreeMap;

use core::ops::Deref;
use sift_host::SiftError;
use sift_page::PageSource;

use super::meta::SegmentMeta;
use super::postings::Postings;
use super::segment::Segment;
use crate::query::Words;
use crate::segment::masks::{PageMasks, PageUnion};

/// The documents of more terms than a search keeps open. They are read one term after the other and gathered, as many superblocks
/// at a time as the memory allows.
#[derive(Debug)]
pub(super) struct Wide {
    words: Words,
    /// Superblocks gathered at a time.
    window: u32,
    end: u32,
    gathered: BTreeMap<u32, PageUnion>,
}

impl Wide {
    pub(super) fn new(words: &Words, budget: usize) -> Self {
        let window = u32::try_from(budget / PageUnion::MEMORY).unwrap_or(u32::MAX).max(1);
        Self { words: words.clone(), window, end: 0, gathered: BTreeMap::new() }
    }

    pub(super) fn rewind(&mut self) {
        self.end = 0;
        self.gathered.clear();
    }

    /// Copies the first superblock with documents at or after `sb` to `rows`.
    pub(super) fn seek<S: PageSource + Clone, M: Deref<Target = SegmentMeta>>(
        &mut self,
        segment: &mut Segment<S, M>,
        sb: u32,
        rows: &mut PageMasks,
    ) -> Result<Option<u32>, SiftError> {
        let (first, last) = (segment.meta().header.sb_lo, segment.meta().header.sb_hi);
        loop {
            if let Some((&sb, found)) = self.gathered.range(sb..).next() {
                found.copy_to(rows);
                return Ok(Some(sb));
            }
            let from = sb.max(self.end).max(first);
            if from > last {
                return Ok(None);
            }
            self.gather(segment, from, from.saturating_add(self.window).min(last + 1))?;
        }
    }

    fn gather<S: PageSource + Clone, M: Deref<Target = SegmentMeta>>(
        &mut self,
        segment: &mut Segment<S, M>,
        from: u32,
        end: u32,
    ) -> Result<(), SiftError> {
        self.gathered.clear();
        self.end = end;
        let mut bytes = segment.bytes()?;
        let mut terms = segment.terms_from(self.words.range().0)?;
        let mut rows = PageMasks::default();
        while let Some(term) = terms.next_of(&mut self.words)? {
            let mut postings = Postings::new(&mut bytes, term)?;
            let mut sb = from;
            while let Some(group) = postings.seek(sb)?.filter(|group| group.documents().sb < end) {
                let documents = group.documents();
                documents.copy_to(&mut rows);
                self.gathered.entry(documents.sb).or_default().add(&rows);
                sb = documents.sb + 1;
            }
        }
        Ok(())
    }
}
