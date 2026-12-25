//! C-ABI FFI exports for the Portable BM25 Engine (`sift-bm25`), replacing:
//! - `src/bm25/analyze/{analyze.c,stem.c,config.c,scan.h,tables.h,tables/*.h}`
//! - `src/bm25/dict/{fst.c,fst_nfa.c}`
//! - `src/bm25/query/{query.c,analyze.c,match.c,int.h}`
//! - `src/bm25/posting/bmw128.c`
//! - `src/bm25/posblk.c`
//! - BND2 live-bounds checksum & clamp helpers (`sift-bm25::segment::live`).

pub mod analyze;
pub mod analyze_api;
pub mod analyze_doc;
pub mod bmw128;
pub mod fst;
pub mod fst_api;
pub mod posblk;
pub mod posblk_api;
pub mod query;
pub mod query_api;
pub mod query_match;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::analyze::SIFT_FIELDS_BYTES;
use sift_bm25::query::QueryLimits;
use sift_host::SiftError;

use crate::c_host::sift_host_alloc;

/// `SIFT_TSCONFIG_BYTES` (128) matching `src/core/sift.h`.
pub const SIFT_TSCONFIG_BYTES: usize = 128;
/// `SIFT_POS_EVERY` (32) matching `src/bm25/posting/posting.h`.
pub const SIFT_POS_EVERY: usize = 32;

/// C-ABI mirror of `SiftAnalyzerConfig` in `src/bm25/analyze/analyze.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAnalyzerConfig {
    pub case_fold: bool,
    pub accent_fold: bool,
    pub stemmer: u8,
    pub prefix_len: u8,
    pub nfields: u8,
    pub field_names: [c_char; SIFT_FIELDS_BYTES],
    pub tsconfig: [c_char; SIFT_TSCONFIG_BYTES],
    pub keyword: bool,
    pub hash: u32,
}

impl SiftAnalyzerConfig {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
        Self {
            case_fold: false,
            accent_fold: false,
            stemmer: 0,
            prefix_len: 0,
            nfields: 0,
            field_names: [0; SIFT_FIELDS_BYTES],
            tsconfig: [0; SIFT_TSCONFIG_BYTES],
            keyword: false,
            hash: 0,
        }
    }
}

/// C-ABI mirror of `SiftToken` in `src/bm25/analyze/analyze.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftToken {
    pub str: *const c_char,
    pub len: u16,
    pub pos: u32,
    pub start: u32,
    pub end: u32,
}

/// C-ABI mirror of `SiftTermFreq` in `src/bm25/analyze/analyze.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTermFreq {
    pub term: *const c_char,
    pub len: u16,
    pub tf: u8,
    pub hash: u32,
    pub pos: *const u8,
    pub poslen: u32,
    pub r#ref: u32,
}

/// C-ABI mirror of `SiftTokenStream` in `src/bm25/analyze/analyze.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTokenStream {
    pub text: *const c_char,
    pub len: c_int,
    pub off: c_int,
    pub pos: u32,
}

/// C-ABI mirror of `SiftQNode` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftQNode {
    pub kind: u32,
    pub boost: f32,
    pub loc: c_int,
    pub fuzzy: c_int,
    pub text: *mut c_char,
    pub textlen: c_int,
    pub nterms: c_int,
    pub terms: *mut *mut c_char,
    pub termlens: *mut c_int,
    pub offs: *mut c_int,
    pub nchild: c_int,
    pub child: *mut *mut SiftQNode,
    pub fieldname: *mut c_char,
    pub field: u8,
    pub gram: bool,
    pub leafno: c_int,
    pub re: *mut c_void,
    pub headlen: c_int,
    pub tail: *mut u32,
    pub ntail: c_int,
}

/// C-ABI mirror of `SiftQuery` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftQuery {
    pub root: *mut SiftQNode,
    pub nleaves: c_int,
    pub analyzed: bool,
    pub needs_recheck: bool,
}

/// C-ABI mirror of `SiftFst` (opaque to callers, allocated in `mcxt`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftFst {
    pub data: *const u8,
    pub len: u64,
    pub root_off: u64,
}

/// C-ABI mirror of `SiftBmw128` in `src/bm25/posting/posting.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBmw128 {
    pub max_tf: u8,
    pub flags: u8,
    pub min_dl: u16,
}

/// C-ABI mirror of `SiftPosBlk` in `src/bm25/posting/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPosBlk {
    pub b: *const u8,
    pub nbits: u64,
    pub first_bp: u64,
    pub end_bp: u64,
    pub rb: u64,
    pub ub: u64,
    pub upos: u64,
    pub ug: u64,
    pub uck_g: [u64; 4],
    pub uck_pos: [u64; 4],
    pub uck_valid: u8,
    pub k: u32,
    pub wf: u32,
    pub multi: u32,
    pub kr: u32,
    pub cnt: [u32; SIFT_POS_EVERY],
    pub gofs: [u64; SIFT_POS_EVERY + 1],
}

/// C-ABI mirror of `SiftPosBytes` in `src/bm25/posting/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPosBytes {
    pub data: *mut u8,
    pub len: usize,
    pub cap: usize,
    pub mcxt: *mut HostMemCtx,
}

/// C-ABI mirror of `SiftPosBuf` in `src/bm25/posting/posting.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPosBuf {
    pub v: *mut u32,
    pub n: u32,
    pub cap: u32,
    pub mcxt: *mut HostMemCtx,
}

/// Runtime limits passed from C (`sift_limit` macros, honoring `SIFT_TESTING` overrides).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBm25Limits {
    pub fields: i32,
    pub fold_bytes: i32,
    pub doc_terms: i32,
    pub doc_length: u32,
    pub term_tf: u32,
    pub term_bytes: i32,
    pub query_bytes: i64,
    pub query_any_bytes: i64,
    pub query_leaves: i32,
    pub query_depth: i32,
    pub phrase_terms: i32,
    pub regex_bytes: i32,
    pub boost: f64,
}

impl Default for SiftBm25Limits {
    fn default() -> Self {
        Self {
            fields: sift_bm25::SIFT_MAX_FIELDS as i32,
            fold_bytes: (i32::MAX - 1) / sift_bm25::analyze::tables::SIFT_FOLD_MAX_EXPAND as i32,
            doc_terms: 1 << 24,
            doc_length: u32::from(sift_bm25::SIFT_MAX_DL),
            term_tf: u32::from(sift_bm25::SIFT_MAX_TF),
            term_bytes: SIFT_MAX_TERM_BYTES as i32,
            query_bytes: sift_bm25::query::SIFT_QUERY_MAX_BYTES as i64,
            query_any_bytes: sift_bm25::query::SIFT_QUERY_ANY_MAX_BYTES as i64,
            query_leaves: sift_bm25::query::SIFT_MAX_LEAVES as i32,
            query_depth: sift_bm25::query::SIFT_MAX_DEPTH as i32,
            phrase_terms: sift_bm25::query::SIFT_MAX_PHRASE as i32,
            regex_bytes: sift_bm25::query::SIFT_MAX_REGEX_BYTES as i32,
            boost: sift_bm25::query::SIFT_MAX_BOOST,
        }
    }
}

impl SiftBm25Limits {
    pub fn to_query_limits(self) -> QueryLimits {
        QueryLimits {
            query_bytes: self.query_bytes.max(0) as usize,
            query_any_bytes: self.query_any_bytes.max(0) as usize,
            max_leaves: self.query_leaves.max(0) as usize,
            max_depth: self.query_depth.max(0) as usize,
            max_phrase: self.phrase_terms.max(0) as usize,
            max_boost: self.boost,
            max_regex_bytes: self.regex_bytes.max(0) as usize,
        }
    }
}

/// Reads a NUL-terminated C string from a fixed-size `c_char` buffer.
pub(crate) fn c_array_bytes(buf: &[c_char]) -> &[u8] {
    // SAFETY: `c_char` and `u8` have identical size and alignment (1 byte).
    let raw = unsafe { slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len()) };
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    &raw[..end]
}

/// Copies `src` into a fixed-size NUL-terminated `c_char` buffer (like `strlcpy`).
pub(crate) fn write_c_array(dst: &mut [c_char], src: &[u8]) {
    dst.fill(0);
    if dst.is_empty() {
        return;
    }
    let take = src.len().min(dst.len() - 1);
    for (d, &b) in dst.iter_mut().take(take).zip(src.iter()) {
        *d = b as c_char;
    }
}

/// Reads a C string pointer into a byte slice (empty if null).
///
/// # Safety
/// If `p` is non-null, it must point to a valid NUL-terminated C string.
pub(crate) unsafe fn c_str_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_bytes()
    }
}

/// Allocates `bytes` (zeroed when `zero` is true) in `CurrentMemoryContext` (or `cx` if non-null).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
pub(crate) unsafe fn host_alloc_checked(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let req = bytes.max(1);
    // SAFETY: `sift_host_alloc` wraps PG/SQLite allocation safely without longjmp.
    let ptr = unsafe { sift_host_alloc(cx, ptr::null_mut(), req, 8, zero, &mut eb) };
    if ptr.is_null() {
        let st = if eb.status == 0 {
            SiftStatus::ErrOom
        } else {
            SiftStatus::from_u32(eb.status)
        };
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(ptr)
}

/// Duplicates `bytes` as a NUL-terminated C string in `CurrentMemoryContext`.
///
/// # Safety
/// Must be called with a valid active host `CurrentMemoryContext`.
pub(crate) unsafe fn host_pnstrdup(bytes: &[u8]) -> Result<*mut c_char, SiftError> {
    // SAFETY: allocates `bytes.len() + 1` bytes in `CurrentMemoryContext`.
    let dst = unsafe { host_alloc_checked(ptr::null_mut(), bytes.len() + 1, false)? }.cast::<u8>();
    if !bytes.is_empty() {
        // SAFETY: `dst` has `bytes.len() + 1` writable bytes, disjoint from `bytes`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
    }
    // SAFETY: index `bytes.len()` is within allocated buffer.
    unsafe { *dst.add(bytes.len()) = 0 };
    Ok(dst.cast::<c_char>())
}

/// Rebinds BM25 engine SIMD dispatch pointers when `sift.simd` changes.
pub fn rebind_bm25_simd() {
    bmw128::rebind_bmw128_simd();
}
