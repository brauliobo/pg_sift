use core::fmt;

use sift_host::SiftError;
use sift_page::{ByteSource, PageSource, StreamReader};

use super::postings::TermInfo;
use crate::dict::driver::{DictEntryOut, DictIterState, DictReadHost, DictReaderState};
use crate::query::Words;
use crate::seg_abi_consts::SIFT_SEGFMT_F21;
use crate::segment::header::SegmentHeader;
use sift_host::pg_consts_shared::SIFT_SEGFMT_FMT11;

/// The pages of the dictionary. Their source checks for interrupts at each read.
pub(super) struct DictPages<'s, S: PageSource>(pub(super) &'s mut StreamReader<S>);

impl<S: PageSource> DictReadHost for DictPages<'_, S> {
    fn read_stream(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.0.read(off, dst)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

pub(super) fn open<S: PageSource>(
    pages: &mut DictPages<'_, S>,
    header: &SegmentHeader,
    format: u8,
) -> Result<DictReaderState, SiftError> {
    let (dict, index, end) = (&header.dict, &header.dict_index, pages.0.len());
    let mut state = DictReaderState::open(
        pages,
        dict.off,
        dict.len,
        index.off,
        index.len,
        header.dict_root_off,
        header.dict_root_len,
        header.nterms,
        format >= SIFT_SEGFMT_F21,
        end,
    )?;
    state.fmt11 = format >= SIFT_SEGFMT_FMT11;
    Ok(state)
}

/// `block` is the dictionary block that `entry` was decoded from.
pub(super) fn term_info(entry: &DictEntryOut, block: &[u8]) -> TermInfo {
    let inline_positions = entry.inline_pos_abs.map(|at| block[at..][..entry.meta.pos_len as usize].to_vec());
    TermInfo { meta: entry.meta, inline_positions: inline_positions.unwrap_or_default() }
}

/// All terms of a segment, ascending.
pub struct Terms<'s, S: PageSource> {
    dict: &'s mut DictReaderState,
    pages: DictPages<'s, S>,
    at: DictIterState,
}

impl<S: PageSource> fmt::Debug for Terms<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Terms")
            .field("term", &self.at.term_buf[..self.at.term_len].escape_ascii())
            .finish_non_exhaustive()
    }
}

impl<'s, S: PageSource> Terms<'s, S> {
    /// From the first term that is not before `first`.
    pub(super) fn new(
        dict: &'s mut DictReaderState,
        mut pages: DictPages<'s, S>,
        first: Option<&[u8]>,
    ) -> Result<Self, SiftError> {
        let at = DictIterState::open(dict, &mut pages, first)?;
        Ok(Self { dict, pages, at })
    }

    #[expect(clippy::should_implement_trait, reason = "the term is lent until the next call")]
    pub fn next(&mut self) -> Result<Option<(&[u8], TermInfo)>, SiftError> {
        let no_skip = None::<fn(&[u8]) -> Result<Option<Vec<u8>>, SiftError>>;
        let entry = self.at.next_skipping(self.dict, &mut self.pages, None, no_skip)?;
        Ok(entry.map(|entry| (&self.at.term_buf[..self.at.term_len], term_info(&entry, &self.at.blk_buf))))
    }

    /// The next term that stands for one of these words.
    pub(super) fn next_of(&mut self, words: &mut Words) -> Result<Option<TermInfo>, SiftError> {
        Ok(self.next_entry_of(words)?.map(|(_, info)| info))
    }

    /// The next term and its bytes that stand for one of these words.
    pub(super) fn next_entry_of(&mut self, words: &mut Words) -> Result<Option<(Vec<u8>, TermInfo)>, SiftError> {
        loop {
            let skip = |term: &[u8]| Ok(words.skip(term));
            let (_, end) = words.range();
            let Some(entry) = self.at.next_skipping(self.dict, &mut self.pages, end, Some(skip))? else {
                return Ok(None);
            };
            let bytes = &self.at.term_buf[..self.at.term_len];
            if words.matches_term(bytes)? {
                return Ok(Some((bytes.to_vec(), term_info(&entry, &self.at.blk_buf))));
            }
        }
    }
}

impl<S: PageSource> Terms<'_, S> {
    pub(super) fn fst_bytes(&self) -> u64 {
        self.dict.fst_len
    }

    pub(super) fn verify_block_slot(&mut self, block: u64, slot: u32) -> Result<(), SiftError> {
        let (_, _, base) = self.dict.read_idx(&mut self.pages, block)?;
        if base != slot {
            return Err(SiftError::corrupt_index(format!(
                "Dictionary block {block} starts at slot {base}, expected {slot}."
            )));
        }
        Ok(())
    }
}
