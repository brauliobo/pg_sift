//! Direct PostgreSQL-only C-ABI entrypoints for BM25 document unique-key term encoding
//! and sorted insertion (replaces pure logic from `src/bm25/doc.c`).

use core::ffi::{c_char, c_int};
use core::ptr;

use crate::bm25_engine::SiftTermFreq;
use crate::bm25_engine::analyze::{RsAnalyzer, sift_term_hash};
use crate::bm25_engine::analyze_doc::sift_analyzer_spare_terms;

use crate::bm25::consts::SIFT_UNIQUE_TERM_BYTES;

std::thread_local! {
    static UNIQUE_KEY_BUF: core::cell::RefCell<[u8; SIFT_UNIQUE_TERM_BYTES]> =
        const { core::cell::RefCell::new([0u8; SIFT_UNIQUE_TERM_BYTES]) };
}

/// Encodes a 64-bit unique key into its 9-byte synthetic term (`sift_bm25_unique_term`).
///
/// # Safety
/// `term` must point to at least 9 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_unique_term(key: u64, term: *mut c_char) {
    let bytes = key.to_be_bytes();
    // SAFETY: `term` has 9 writable bytes.
    unsafe {
        *term = 0;
        ptr::copy_nonoverlapping(bytes.as_ptr(), term.add(1).cast::<u8>(), 8);
    }
}

/// Inserts the unique-key term into sorted `terms[..nterms]` (`sift_bm25_unique_terms`).
///
/// # Safety
/// `an`, `terms`, `dl`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_unique_terms(
    an: *mut RsAnalyzer,
    terms: *const SiftTermFreq,
    nterms: c_int,
    key: u64,
    dl: *mut u32,
    out: *mut *mut SiftTermFreq,
) -> c_int {
    let n = nterms.max(0) as usize;
    // SAFETY: allocates spare term array in analyzer.
    let merged = unsafe { sift_analyzer_spare_terms(an, n + 1) };
    if merged.is_null() {
        return -1;
    }
    let key_ptr = UNIQUE_KEY_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf[0] = 0;
        buf[1..9].copy_from_slice(&key.to_be_bytes());
        buf.as_ptr().cast::<c_char>()
    });
    // SAFETY: `key_ptr` points to 9 readable bytes in thread-local buffer.
    let khash = unsafe { sift_term_hash(key_ptr, SIFT_UNIQUE_TERM_BYTES as c_int) };
    let kentry = SiftTermFreq {
        term: key_ptr,
        len: SIFT_UNIQUE_TERM_BYTES as u16,
        tf: 1,
        hash: khash,
        pos: ptr::null(),
        poslen: 0,
        r#ref: 0,
    };
    let mut at = 0usize;
    // SAFETY: `terms[..n]` is sorted by `(hash, bytes)` and `key_ptr` has 9 bytes.
    unsafe {
        let kslice = core::slice::from_raw_parts(key_ptr.cast::<u8>(), SIFT_UNIQUE_TERM_BYTES);
        while at < n {
            let t = &*terms.add(at);
            if t.hash < khash {
                at += 1;
                continue;
            }
            if t.hash == khash {
                let ts = core::slice::from_raw_parts(t.term.cast::<u8>(), usize::from(t.len));
                let cmp_len = ts.len().min(kslice.len());
                if ts[..cmp_len] < kslice[..cmp_len] {
                    at += 1;
                    continue;
                }
            }
            break;
        }
        if n > 0 {
            ptr::copy_nonoverlapping(terms, merged, at);
            ptr::copy_nonoverlapping(terms.add(at), merged.add(at + 1), n - at);
        }
        *merged.add(at) = kentry;
        *dl = (*dl).max(1);
        *out = merged;
    }
    (n + 1) as c_int
}
