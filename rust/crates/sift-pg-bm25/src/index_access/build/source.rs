use crate::SiftTokenStream;
use crate::analyze::RsAnalyzer;
use crate::analyze_api::analyzer_ts_begin_local;
use crate::host::{check_interrupts_err, pg_alloc_res, pg_mcxt_current, pg_pfree, repalloc_res};
use crate::index_access::guarded_call;
use crate::query_api::read_bm25_limits;
use core::ffi::c_int;
use sift_bm25::analyze::{SIFT_FIELD_GAP, term_encode_field_lim};
use sift_bm25::source_chunks::{SourceBuffer, source_chunk};
use sift_bm25::{SIFT_FIELD_SEP, SIFT_MAX_TERM_BYTES};
use sift_host::SiftError;
const SIFT_MAX_PREFIX_INDEX: usize = 15;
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
                    pg_alloc_res(pg_mcxt_current(), cap, true, true)?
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
    an: &mut RsAnalyzer,
    len: usize,
    mut read: impl FnMut(usize, &mut [u8]) -> Result<(), SiftError>,
    mut emit: impl FnMut(&[u8], u32, bool) -> Result<(), SiftError>,
) -> Result<u32, SiftError> {
    let lim = guarded_call(read_bm25_limits)?;
    let nfields = c_int::from(an.c_cfg.nfields);
    let (mut ntok, mut pos) = (0u32, 0u32);
    let mut section = 0;
    let mut pending_gap = false;
    let mut remaining = len;
    let mut buf = [0u8; 8192];
    guarded_call(|| unsafe { analyzer_ts_begin_local(an) })?;
    let mut long = LongWord::default();
    while remaining != 0 {
        check_interrupts_err()?;
        let bytes = source_chunk(remaining, &mut buf, &mut long, |off, dst| read(len - remaining + off, dst))?;
        let mut ts = SiftTokenStream { text: bytes.as_ptr().cast(), len: bytes.len() as c_int, off: 0, pos };
        an.check_fold_len(ts.len, &lim, false)?;
        let mut prev = 0;
        while let Some(mut tok) = an.next_token(bytes, &mut ts)? {
            check_interrupts_err()?;
            let before = section;
            section = advance_section(section, nfields, &bytes[prev..tok.start as usize]);
            if pending_gap {
                if section == before {
                    tok.pos = tok.pos.wrapping_add(SIFT_FIELD_GAP);
                }
                ts.pos = tok.pos.wrapping_add(1);
                pending_gap = false;
            }
            pos = tok.pos;
            let batch = an.source_terms(section, lim.term_bytes);
            for (term, positioned) in batch.take(2 * (SIFT_MAX_PREFIX_INDEX + 1)) {
                emit(term, pos, positioned)?;
            }
            pos = pos.wrapping_add(1);
            ntok = ntok.wrapping_add(1);
            prev = tok.end as usize;
        }
        let before = section;
        section = advance_section(section, nfields, &bytes[prev..]);
        pending_gap |= section > before;
        remaining -= bytes.len();
    }
    Ok(ntok.min(lim.doc_length))
}
fn advance_section(section: c_int, fields: c_int, bytes: &[u8]) -> c_int {
    section + bytes.iter().filter(|&&b| b == SIFT_FIELD_SEP).take((fields - section) as usize).count() as c_int
}
impl RsAnalyzer {
    fn source_terms(&mut self, section: c_int, max_term_bytes: c_int) -> impl Iterator<Item = (&[u8], bool)> {
        let wbytes = self.scratch.as_slice();
        let nfields = usize::from(self.c_cfg.nfields);
        let positioned = self.inner.positions_enabled();
        let utf8 = self.inner.utf8();
        let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
        self.pfx_buf.clear();
        let mut spans: Vec<(usize, usize, bool)> = Vec::with_capacity(2 + 2 * usize::from(self.c_cfg.prefix_len));
        let mut push_one = |term: &[u8]| {
            let off = self.pfx_buf.len();
            self.pfx_buf.extend_from_slice(term);
            spans.push((off, term.len(), positioned));
            self.inner.for_each_prefix(term, |pfx| {
                let poff = self.pfx_buf.len();
                self.pfx_buf.extend_from_slice(pfx);
                spans.push((poff, pfx.len(), false));
            });
        };
        push_one(wbytes);
        if section >= 0 && (section as usize) < nfields {
            let fterm = term_encode_field_lim((section + 1) as u8, wbytes, utf8, lim);
            push_one(&fterm);
        }
        spans.into_iter().map(|(off, len, positioned)| (&self.pfx_buf[off..off + len], positioned))
    }
}
