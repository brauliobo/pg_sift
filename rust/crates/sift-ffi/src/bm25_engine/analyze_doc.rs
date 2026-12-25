//! C-ABI FFI exports for document bagging (`sift_analyze_doc`), spare term buffers,
//! prefix expansion (`sift_analyzer_expand_prefixes`), and streaming document analysis
//! (`sift_analyze_source`), delegating directly to `sift_bm25::analyze`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::analyze::{field_term_index, term_encode_field_lim};
use sift_bm25::varint::term_hash64;
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF, SIFT_PREFIX_SEP};
use sift_host::SiftError;

use crate::bm25_engine::analyze::RsAnalyzer;
use crate::bm25_engine::{SiftBm25Limits, SiftTermFreq};
use crate::ffi_guard;

/// Analyzes `text[0..len]` into a sorted bag of distinct `SiftTermFreq` entries (`sift_analyze_doc`).
/// Sets `*out_nterms = -1` (with `SiftStatus::Ok`) when `build_budget` is exceeded so the caller
/// spills and retries, matching `src/bm25/analyze/analyze.c`.
///
/// # Safety
/// `a`, `out`, `dl`, and `out_nterms` must be valid pointers; `text` holds `len` readable bytes.
pub unsafe extern "C" fn sift_rs_analyze_doc(
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    lim: *const SiftBm25Limits,
    out: *mut *mut SiftTermFreq,
    dl: *mut u32,
    out_nterms: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `a`.
        let an = unsafe { a.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_analyze_doc: null analyzer".to_owned(),
        })?;
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        an.check_fold_len(len, &limits, false)?;
        // SAFETY: caller guarantees `text` has `len` readable bytes.
        let src = unsafe { opt_slice(text.cast::<u8>(), len.max(0) as usize) };
        if an.build_budget > 0 && src.len() > an.build_budget {
            if !out_nterms.is_null() {
                // SAFETY: caller guarantees `out_nterms` is writable.
                unsafe { *out_nterms = -1 };
            }
            return Ok(());
        }

        let max_terms = limits.doc_terms.max(1) as usize;
        let max_tf = limits.term_tf.min(u32::from(SIFT_MAX_TF));
        let max_dl = u64::from(limits.doc_length.min(u32::from(SIFT_MAX_DL)));
        let max_term_bytes = (limits.term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
        let mut ts_err: Option<SiftError> = None;

        let (bag, doc_len) = if !an.ts.is_null() {
            let mut cb = |w: &mut [u8], n: usize| an.call_ts_stem(w, n, &mut ts_err);
            let res = an.inner.analyze_doc_with_opts(
                src,
                Some(&mut cb),
                max_terms,
                max_term_bytes,
                max_tf,
                max_dl,
            );
            if let Some(e) = ts_err.take() {
                return Err(e);
            }
            res?
        } else {
            an.inner
                .analyze_doc_with_opts::<fn(&mut [u8], usize) -> i32>(
                    src,
                    None,
                    max_terms,
                    max_term_bytes,
                    max_tf,
                    max_dl,
                )?
        };

        let est_bytes = bag
            .iter()
            .map(|t| t.term.len() + t.pos.len() + core::mem::size_of::<SiftTermFreq>())
            .sum::<usize>();
        if an.build_budget > 0 && est_bytes > an.build_budget {
            if !out_nterms.is_null() {
                // SAFETY: caller guarantees `out_nterms` is writable.
                unsafe { *out_nterms = -1 };
            }
            return Ok(());
        }

        an.buf.clear();
        an.pbuf.clear();
        an.terms.clear();
        let mut spans: Vec<(usize, u16, u8, u32, usize, u32)> = Vec::with_capacity(bag.len());
        for t in bag {
            let toff = an.buf.len();
            an.buf.extend_from_slice(&t.term);
            let (poff, plen) = if t.pos.is_empty() {
                (0, 0)
            } else {
                let po = an.pbuf.len();
                let pl = t.pos.len() as u32;
                an.pbuf.extend_from_slice(&t.pos);
                (po, pl)
            };
            spans.push((toff, t.term.len() as u16, t.tf, t.hash, poff, plen));
        }

        let buf_ptr = an.buf.as_ptr().cast::<c_char>();
        let pbuf_ptr = an.pbuf.as_ptr();
        an.terms.reserve(spans.len());
        for (toff, tlen, tf, hash, poff, plen) in spans {
            // SAFETY: `toff <= an.buf.len()`.
            let tptr = unsafe { buf_ptr.add(toff) };
            let pptr = if plen > 0 {
                // SAFETY: `poff <= an.pbuf.len()`.
                unsafe { pbuf_ptr.add(poff) }
            } else {
                ptr::null()
            };
            an.terms.push(SiftTermFreq {
                term: tptr,
                len: tlen,
                tf,
                hash,
                pos: pptr,
                poslen: plen,
                r#ref: 0,
            });
        }

        if !dl.is_null() {
            // SAFETY: caller guarantees `dl` is writable.
            unsafe { *dl = u32::from(doc_len) };
        }
        if !out.is_null() {
            // SAFETY: caller guarantees `out` is writable.
            unsafe { *out = an.terms.as_mut_ptr() };
        }
        if !out_nterms.is_null() {
            // SAFETY: caller guarantees `out_nterms` is writable.
            unsafe { *out_nterms = an.terms.len() as c_int };
        }
        Ok(())
    })
}

/// Reusable spare `SiftTermFreq[n]` buffer owned by `a` (`sift_analyzer_spare_terms`).
///
/// # Safety
/// `a` must be a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_spare_terms(
    a: *mut RsAnalyzer,
    n: usize,
) -> *mut SiftTermFreq {
    // SAFETY: caller guarantees valid `a`.
    let Some(an) = (unsafe { a.as_mut() }) else {
        return ptr::null_mut();
    };
    let need = n.max(1);
    if need > an.spare.capacity() {
        let extra = (need - an.spare.capacity()) * core::mem::size_of::<SiftTermFreq>();
        if an.budget_exceeded(extra) {
            return ptr::null_mut();
        }
        an.spare.resize(
            need,
            SiftTermFreq {
                term: ptr::null(),
                len: 0,
                tf: 0,
                hash: 0,
                pos: ptr::null(),
                poslen: 0,
                r#ref: 0,
            },
        );
    }
    an.spare.as_mut_ptr()
}

/// Expands synthetic prefix terms from already-analyzed base terms (`sift_analyzer_expand_prefixes`).
///
/// # Safety
/// `a`, `out`, and `out_nterms` must be valid; `input` holds `nterms` valid entries.
pub unsafe extern "C" fn sift_rs_analyzer_expand_prefixes(
    a: *mut RsAnalyzer,
    input: *const SiftTermFreq,
    nterms: c_int,
    lim: *const SiftBm25Limits,
    out: *mut *mut SiftTermFreq,
    out_nterms: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `a`.
        let an = unsafe { a.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_analyzer_expand_prefixes: null analyzer".to_owned(),
        })?;
        if an.c_cfg.prefix_len == 0 || nterms <= 0 || input.is_null() {
            if !out.is_null() {
                // SAFETY: caller guarantees `out` is writable.
                unsafe { *out = input.cast_mut() };
            }
            if !out_nterms.is_null() {
                // SAFETY: caller guarantees `out_nterms` is writable.
                unsafe { *out_nterms = nterms.max(0) };
            }
            return Ok(());
        }
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        let max_terms = limits.doc_terms.max(1) as usize;
        let max_tf = limits.term_tf.min(u32::from(SIFT_MAX_TF));
        let nfields = usize::from(an.c_cfg.nfields);
        // SAFETY: caller guarantees `input` holds `nterms` valid entries.
        let in_slice = unsafe { slice::from_raw_parts(input, nterms as usize) };

        let mut pfx_map: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut pfx_entries: Vec<(usize, u16, u32, u32)> = Vec::new();
        let mut pfx_buf = Vec::new();
        let mut kept: Vec<SiftTermFreq> = Vec::with_capacity(in_slice.len());

        for item in in_slice {
            if item.len == 0 || item.term.is_null() {
                continue;
            }
            // SAFETY: `item.term` holds `item.len` readable bytes.
            let b = unsafe { slice::from_raw_parts(item.term.cast::<u8>(), usize::from(item.len)) };
            if b[0] == SIFT_PREFIX_SEP
                || (field_term_index(b[0], nfields).is_some()
                    && b.len() > 1
                    && b[1] == SIFT_PREFIX_SEP)
            {
                continue;
            }
            kept.push(*item);
            an.inner.for_each_prefix(b, |pfx| {
                if let Some(&idx) = pfx_map.get(pfx) {
                    pfx_entries[idx].2 = pfx_entries[idx].2.saturating_add(u32::from(item.tf));
                } else {
                    let idx = pfx_entries.len();
                    let off = pfx_buf.len();
                    pfx_buf.extend_from_slice(pfx);
                    let h32 = (term_hash64(pfx) >> 32) as u32;
                    pfx_map.insert(pfx.to_vec(), idx);
                    pfx_entries.push((off, pfx.len() as u16, u32::from(item.tf), h32));
                }
            });
        }

        let total = kept.len() + pfx_entries.len();
        if total > max_terms {
            return Err(SiftError::Limit {
                msg: format!("sift: document has more than {max_terms} distinct terms"),
                detail: String::new(),
                hint: "Index smaller documents.".to_owned(),
            });
        }
        an.pfx_buf = pfx_buf;
        let base = an.pfx_buf.as_ptr().cast::<c_char>();
        let mut next_terms = Vec::with_capacity(total);
        next_terms.extend_from_slice(&kept);
        for (off, plen, tf, hash) in pfx_entries {
            // SAFETY: `off <= an.pfx_buf.len()`.
            let tptr = unsafe { base.add(off) };
            next_terms.push(SiftTermFreq {
                term: tptr,
                len: plen,
                tf: tf.min(max_tf) as u8,
                hash,
                pos: ptr::null(),
                poslen: 0,
                r#ref: 0,
            });
        }
        an.terms = next_terms;
        if !out.is_null() {
            // SAFETY: caller guarantees `out` is writable.
            unsafe { *out = an.terms.as_mut_ptr() };
        }
        if !out_nterms.is_null() {
            // SAFETY: caller guarantees `out_nterms` is writable.
            unsafe { *out_nterms = an.terms.len() as c_int };
        }
        Ok(())
    })
}

/// One emitted term from `sift_rs_analyze_emit_word` (word, field word, or prefix term).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSourceTerm {
    pub term: *const c_char,
    pub len: c_int,
    pub pos: u32,
    pub positioned: bool,
}

/// Expands one scanned word (plus optional field word and prefix terms) into a small output batch
/// in `a.pfx_buf` for `sift_analyze_source` (so `rs_bridge.c` invokes `emit` in pure C!).
///
/// # Safety
/// `a`, `word`, `out_terms`, `out_count` must be valid pointers.
pub unsafe extern "C" fn sift_rs_analyze_emit_word(
    a: *mut RsAnalyzer,
    word: *const c_char,
    wlen: c_int,
    section: c_int,
    pos: u32,
    max_term_bytes: c_int,
    out_terms: *mut SiftSourceTerm,
    out_cap: c_int,
    out_count: *mut c_int,
) {
    // SAFETY: caller guarantees valid `a`.
    let Some(an) = (unsafe { a.as_mut() }) else {
        return;
    };
    if word.is_null() || wlen <= 0 || out_terms.is_null() || out_count.is_null() || out_cap <= 0 {
        return;
    }
    // SAFETY: caller guarantees `word` holds `wlen` readable bytes.
    let wbytes = unsafe { slice::from_raw_parts(word.cast::<u8>(), wlen as usize) };
    let nfields = usize::from(an.c_cfg.nfields);
    let positioned = an.inner.positions_enabled();
    let utf8 = an.inner.utf8();
    let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);

    an.pfx_buf.clear();
    let mut spans: Vec<(usize, usize, bool)> =
        Vec::with_capacity(2 + 2 * usize::from(an.c_cfg.prefix_len));
    let mut push_one = |term: &[u8]| {
        let off = an.pfx_buf.len();
        an.pfx_buf.extend_from_slice(term);
        spans.push((off, term.len(), positioned));
        an.inner.for_each_prefix(term, |pfx| {
            let poff = an.pfx_buf.len();
            an.pfx_buf.extend_from_slice(pfx);
            spans.push((poff, pfx.len(), false));
        });
    };

    push_one(wbytes);
    if section >= 0 && (section as usize) < nfields {
        let fterm = term_encode_field_lim((section + 1) as u8, wbytes, utf8, lim);
        push_one(&fterm);
    }

    let base = an.pfx_buf.as_ptr().cast::<c_char>();
    let n = spans.len().min(out_cap as usize);
    for (i, &(off, slen, is_pos)) in spans.iter().take(n).enumerate() {
        // SAFETY: `out_terms` has `out_cap` writable slots; `off <= an.pfx_buf.len()`.
        unsafe {
            *out_terms.add(i) = SiftSourceTerm {
                term: base.add(off),
                len: slen as c_int,
                pos,
                positioned: is_pos,
            };
        }
    }
    // SAFETY: caller guarantees `out_count` is writable.
    unsafe { *out_count = n as c_int };
}
