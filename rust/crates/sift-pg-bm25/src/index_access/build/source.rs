use crate::analyze::{RsAnalyzer, WordStream};
use crate::host::{check_interrupts_err, pg_alloc_res, pg_mcxt_current, pg_pfree, repalloc_res};
use crate::query_api::read_bm25_limits;
use sift_bm25::analyze::{SIFT_FIELD_GAP, term_encode_field_lim};
use sift_bm25::source_chunks::{SourceBuffer, source_chunk};
use sift_bm25::{SIFT_FIELD_SEP, SIFT_MAX_TERM_BYTES};
use sift_host::SiftError;
#[derive(Default)]
struct LongWord {
    data: *mut u8,
    capacity: usize,
}
impl SourceBuffer for LongWord {
    fn grow(&mut self, len: usize) -> Result<&mut [u8], SiftError> {
        if len > self.capacity {
            let cap = len.max(2 * self.capacity).max(65536);
            // SAFETY: this buffer owns the allocation and initializes each extension before borrowing it.
            self.data = unsafe {
                if self.data.is_null() {
                    pg_alloc_res(pg_mcxt_current().as_ref(), cap, true, true)?
                } else {
                    let data = repalloc_res(self.data, cap, true)?;
                    sift_pg_base::zero::zero_slice(data.add(self.capacity), cap - self.capacity);
                    data
                }
            };
            self.capacity = cap;
        }
        // SAFETY: the allocation contains at least len initialized bytes and is exclusively borrowed.
        Ok(unsafe { crate::guard::opt_slice_mut(self.data, len) })
    }
}
impl Drop for LongWord {
    fn drop(&mut self) {
        // SAFETY: only this owner frees the current allocation.
        unsafe { pg_pfree(self.data) };
    }
}
pub(super) fn analyze_source(
    analyzer: &RsAnalyzer,
    len: usize,
    mut read: impl FnMut(usize, &mut [u8]) -> Result<(), SiftError>,
    mut emit: impl FnMut(&[u8], u32, bool) -> Result<(), SiftError>,
) -> Result<u32, SiftError> {
    let limits = read_bm25_limits();
    let (fields, term_bytes) = (usize::from(analyzer.config.nfields), limits.term_bytes.max(1) as usize);
    let (mut words, mut position, mut section, mut pending_gap, mut remaining) = (0u32, 0, 0, false, len);
    let mut buf = [0u8; 8192];
    let (mut long, mut term) = (LongWord::default(), Vec::with_capacity(64));
    analyzer.begin();
    while remaining != 0 {
        check_interrupts_err()?;
        let bytes = source_chunk(remaining, &mut buf, &mut long, |off, dst| read(len - remaining + off, dst))?;
        analyzer.check_length(bytes.len())?;
        let (mut stream, mut before) = (WordStream { at: 0, position }, 0);
        while let Some(mut word) = analyzer.next_word(bytes, &mut stream, &mut term)? {
            check_interrupts_err()?;
            let next = advance_section(section, fields, &bytes[before..word.start]);
            let last = core::mem::replace(&mut section, next);
            if core::mem::take(&mut pending_gap) {
                if section == last {
                    word.position = word.position.wrapping_add(SIFT_FIELD_GAP);
                }
                stream.position = word.position.wrapping_add(1);
            }
            analyzer.each_term_of_word(&term, section, term_bytes.min(SIFT_MAX_TERM_BYTES), |term, positioned| {
                emit(term, word.position, positioned)
            })?;
            position = word.position.wrapping_add(1);
            words = words.wrapping_add(1);
            before = word.end;
        }
        let next = advance_section(section, fields, &bytes[before..]);
        let last = core::mem::replace(&mut section, next);
        pending_gap |= section > last;
        remaining -= bytes.len();
    }
    Ok(words.min(limits.doc_length))
}
fn advance_section(section: usize, fields: usize, bytes: &[u8]) -> usize {
    section + bytes.iter().filter(|&&b| b == SIFT_FIELD_SEP).take(fields - section).count()
}
impl RsAnalyzer {
    /// Passes the terms of `word` to `emit`: the word, its prefixes, and both of its section.
    fn each_term_of_word(
        &self,
        word: &[u8],
        section: usize,
        term_bytes: usize,
        mut emit: impl FnMut(&[u8], bool) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let positioned = self.inner.positions_enabled();
        let mut with_prefixes = |term: &[u8]| {
            emit(term, positioned)?;
            let mut result = Ok(());
            self.inner.for_each_prefix(term, |prefix| {
                if result.is_ok() {
                    result = emit(prefix, false);
                }
            });
            result
        };
        with_prefixes(word)?;
        if section < usize::from(self.config.nfields) {
            with_prefixes(&term_encode_field_lim(section as u8 + 1, word, self.inner.utf8(), term_bytes))?;
        }
        Ok(())
    }
}
