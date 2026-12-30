use crate::SiftTermFreq;
use crate::analyze::{RsAnalyzer, sift_term_hash};
use crate::analyze_doc::sift_analyzer_spare_terms;
use crate::consts::SIFT_UNIQUE_TERM_BYTES;
use core::ffi::{c_char, c_int};
use core::ptr;
sift_pg_base::pg_backend_local! {
    static UNIQUE_KEY_BUF: core::cell::RefCell<[u8; SIFT_UNIQUE_TERM_BYTES]> =
        const { core::cell::RefCell::new([0u8; SIFT_UNIQUE_TERM_BYTES]) };
}
pub unsafe fn sift_bm25_unique_term(key: u64, term: *mut c_char) {
    let bytes = key.to_be_bytes();
    unsafe {
        *term = 0;
        sift_pg_base::guard::copy_opt(bytes.as_ptr(), term.add(1).cast::<u8>(), 8);
    }
}
pub unsafe extern "C" fn sift_bm25_unique_terms(
    an: *mut RsAnalyzer,
    terms: *const SiftTermFreq,
    nterms: c_int,
    key: u64,
    dl: *mut u32,
    out: *mut *mut SiftTermFreq,
) -> c_int {
    unsafe {
        let n = nterms.max(0) as usize;
        let merged = sift_analyzer_spare_terms(an, n + 1);
        if merged.is_null() {
            return -1;
        }
        let key_ptr = UNIQUE_KEY_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf[0] = 0;
            buf[1..9].copy_from_slice(&key.to_be_bytes());
            buf.as_ptr().cast::<c_char>()
        });
        let khash = sift_term_hash(key_ptr, SIFT_UNIQUE_TERM_BYTES as i32);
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
        {
            let kslice =
                sift_pg_base::guard::opt_slice(key_ptr.cast::<u8>(), SIFT_UNIQUE_TERM_BYTES);
            while at < n {
                let t = &*terms.add(at);
                if t.hash < khash {
                    at += 1;
                    continue;
                }
                if t.hash == khash {
                    let ts =
                        sift_pg_base::guard::opt_slice(t.term.cast::<u8>(), usize::from(t.len));
                    let cmp_len = ts.len().min(kslice.len());
                    if ts[..cmp_len] < kslice[..cmp_len] {
                        at += 1;
                        continue;
                    }
                }
                break;
            }
            if n > 0 {
                sift_pg_base::guard::copy_opt(terms, merged, at);
                sift_pg_base::guard::copy_opt(terms.add(at), merged.add(at + 1), n - at);
            }
            *merged.add(at) = kentry;
            *dl = (*dl).max(1);
            *out = merged;
        }
        (n + 1) as i32
    }
}
