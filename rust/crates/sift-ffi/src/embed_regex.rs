//! Thin C ABI shim exposing `sift_bm25::regex` as `pg_regcomp`/`pg_regexec`/`pg_regprefix`/
//! `pg_regfree`/`pg_regerror` for embedded hosts (`host-embed`: SQLite and MariaDB).

#[cfg(feature = "host-embed")]
use core::ffi::c_char;
use core::ffi::{c_int, c_long, c_uint, c_void};
use core::ptr;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(feature = "host-embed")]
use sift_bm25::regex::{REG_EXACT, REG_NOMATCH, REG_PREFIX, error_message};
use sift_bm25::regex::{REG_OKAY, REG_UBACKREF, RegMatch, Regex, RegexError};

const REMAGIC: c_int = 0xfed7;

/// C-ABI mirror of `regex_t` in `sqlite/host/core.h`.
#[repr(C)]
#[derive(Debug)]
pub struct EmbedRegexT {
    pub posix: *mut c_void,
    pub magic: c_int,
    pub re_info: c_long,
}

/// C-ABI mirror of `RxMatch` (`regmatch_t` equivalent for `pg_regexec`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct EmbedRegMatch {
    rm_so: c_long,
    rm_eo: c_long,
}

/// Compiles a UCS-4 (`pg_wchar`) pattern into `re`.
///
fn regcomp_inner(re: *mut EmbedRegexT, pattern: *const u32, len: usize, cflags: c_int) -> c_int {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if re.is_null() || (len > 0 && pattern.is_null()) {
            return RegexError::InvArg.code();
        }
        let pat = if len == 0 {
            &[]
        } else {
            // SAFETY: `pattern` is non-null and valid for `len` elements per caller contract.
            unsafe { core::slice::from_raw_parts(pattern, len) }
        };
        match Regex::compile(pat, cflags) {
            Ok(rx) => {
                let re_info: c_long = if rx.has_backref() { REG_UBACKREF } else { 0 };
                let raw = Box::into_raw(Box::new(rx)).cast::<c_void>();
                // SAFETY: `re` is non-null and writable per caller contract.
                unsafe {
                    (*re).posix = raw;
                    (*re).magic = REMAGIC;
                    (*re).re_info = re_info;
                }
                REG_OKAY
            }
            Err(e) => e.code(),
        }
    }));
    res.unwrap_or_else(|_| RegexError::Assert.code())
}

/// # Safety
/// `re` must point to a valid writable `EmbedRegexT`; `pattern` must be valid for `len` `u32`
/// elements when `len > 0`.
#[cfg(feature = "host-embed")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_regcomp(
    re: *mut EmbedRegexT,
    pattern: *const u32,
    len: usize,
    cflags: c_int,
    _collation: c_uint,
) -> c_int {
    regcomp_inner(re, pattern, len, cflags)
}

/// # Safety
/// Same contract as `pg_regcomp`; exported under `testing` for `test/scaling` without colliding
/// with PostgreSQL's own `pg_regcomp` symbol.
#[cfg(all(not(feature = "host-embed"), feature = "testing"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_embed_regcomp(
    re: *mut EmbedRegexT,
    pattern: *const u32,
    len: usize,
    cflags: c_int,
    _collation: c_uint,
) -> c_int {
    regcomp_inner(re, pattern, len, cflags)
}

fn regexec_inner(
    re: *mut EmbedRegexT,
    data: *const u32,
    len: usize,
    search_start: usize,
    nmatch: usize,
    pmatch: *mut c_void,
) -> c_int {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if re.is_null() || (len > 0 && data.is_null()) {
            return RegexError::InvArg.code();
        }
        // SAFETY: `re` is non-null and points to a compiled `EmbedRegexT`.
        let rx_ptr = unsafe { (*re).posix.cast::<Regex>() };
        if rx_ptr.is_null() {
            return RegexError::InvArg.code();
        }
        // SAFETY: `rx_ptr` was allocated by `pg_regcomp` and is exclusively accessed during exec.
        let rx = unsafe { &mut *rx_ptr };
        let slice = if len == 0 {
            &[]
        } else {
            // SAFETY: `data` is non-null and valid for `len` elements per caller contract.
            unsafe { core::slice::from_raw_parts(data, len) }
        };

        let mut stack_buf = [RegMatch::default(); 16];
        let mut heap_buf = Vec::new();
        let match_slice: &mut [RegMatch] = if nmatch == 0 || pmatch.is_null() {
            &mut []
        } else if nmatch <= stack_buf.len() {
            &mut stack_buf[..nmatch]
        } else {
            heap_buf.resize(nmatch, RegMatch::default());
            &mut heap_buf[..]
        };

        match rx.exec(slice, search_start, match_slice) {
            Ok(()) => {
                if !match_slice.is_empty() && !pmatch.is_null() {
                    // SAFETY: `pmatch` is non-null and valid for `nmatch` `EmbedRegMatch` entries.
                    let out = unsafe {
                        core::slice::from_raw_parts_mut(pmatch.cast::<EmbedRegMatch>(), nmatch)
                    };
                    for (dst, src) in out.iter_mut().zip(match_slice.iter()) {
                        dst.rm_so = src.rm_so as c_long;
                        dst.rm_eo = src.rm_eo as c_long;
                    }
                }
                REG_OKAY
            }
            Err(e) => e.code(),
        }
    }));
    res.unwrap_or_else(|_| RegexError::Assert.code())
}

/// Executes a compiled regex against `data[..len]` starting at `search_start`.
///
/// # Safety
/// `re` must point to a live `EmbedRegexT` initialized by `pg_regcomp`; `data` must be valid
/// for `len` `u32` elements when `len > 0`; `pmatch` must be valid for `nmatch` `EmbedRegMatch`
/// entries when `nmatch > 0`.
#[cfg(feature = "host-embed")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_regexec(
    re: *mut EmbedRegexT,
    data: *const u32,
    len: usize,
    search_start: usize,
    _details: *mut c_void,
    nmatch: usize,
    pmatch: *mut c_void,
    _eflags: c_int,
) -> c_int {
    regexec_inner(re, data, len, search_start, nmatch, pmatch)
}

/// # Safety
/// Same contract as `pg_regexec`; exported under `testing` for `test/scaling`.
#[cfg(all(not(feature = "host-embed"), feature = "testing"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_embed_regexec(
    re: *mut EmbedRegexT,
    data: *const u32,
    len: usize,
    search_start: usize,
    _details: *mut c_void,
    nmatch: usize,
    pmatch: *mut c_void,
    _eflags: c_int,
) -> c_int {
    regexec_inner(re, data, len, search_start, nmatch, pmatch)
}

/// Extracts the mandatory literal prefix of `re`, allocating `*string` with `palloc`.
///
/// # Safety
/// `re`, `string`, and `slength` must be valid non-null pointers.
#[cfg(feature = "host-embed")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_regprefix(
    re: *mut EmbedRegexT,
    string: *mut *mut u32,
    slength: *mut usize,
) -> c_int {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if re.is_null() || string.is_null() || slength.is_null() {
            return RegexError::InvArg.code();
        }
        // SAFETY: `re` is non-null.
        let rx_ptr = unsafe { (*re).posix.cast::<Regex>() };
        if rx_ptr.is_null() {
            return REG_NOMATCH;
        }
        // SAFETY: `rx_ptr` is a live `Regex` allocated by `pg_regcomp`.
        let rx = unsafe { &*rx_ptr };
        let Some(pfx) = rx.prefix() else {
            return REG_NOMATCH;
        };
        let n = pfx.chars.len();
        let src_ptr = pfx.chars.as_ptr();
        let exact = pfx.exact;
        let bytes = n.saturating_mul(core::mem::size_of::<u32>());
        // SAFETY: No live Rust heap allocations are held across `palloc`; `palloc` returns a
        // writable buffer of `bytes` bytes (or longjmps cleanly on OOM).
        let dst = unsafe { sift_pg_base::palloc(bytes) }.cast::<u32>();
        if dst.is_null() {
            return RegexError::ESpace.code();
        }
        // SAFETY: `src_ptr` and `dst` are valid, non-overlapping buffers of `n` `u32` elements.
        unsafe {
            ptr::copy_nonoverlapping(src_ptr, dst, n);
            *string = dst;
            *slength = n;
        }
        if exact { REG_EXACT } else { REG_PREFIX }
    }));
    res.unwrap_or_else(|_| RegexError::Assert.code())
}

fn regfree_inner(re: *mut EmbedRegexT) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if re.is_null() {
            return;
        }
        // SAFETY: `re` is non-null and writable.
        let rx_ptr = unsafe { (*re).posix.cast::<Regex>() };
        if !rx_ptr.is_null() {
            // SAFETY: `rx_ptr` was created with `Box::into_raw` in `pg_regcomp`.
            drop(unsafe { Box::from_raw(rx_ptr) });
        }
        // SAFETY: `re` is non-null and writable.
        unsafe {
            (*re).magic = 0;
            (*re).posix = ptr::null_mut();
        }
    }));
}

/// Frees the compiled regex owned by `re`.
///
/// # Safety
/// `re` must be null or point to a valid `EmbedRegexT` initialized by `pg_regcomp`.
#[cfg(feature = "host-embed")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_regfree(re: *mut EmbedRegexT) {
    regfree_inner(re);
}

/// # Safety
/// Same contract as `pg_regfree`; exported under `testing` for `test/scaling`.
#[cfg(all(not(feature = "host-embed"), feature = "testing"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_embed_regfree(re: *mut EmbedRegexT) {
    regfree_inner(re);
}

/// Formats a human-readable regex error message into `errbuf[..errbuf_size]`.
///
/// # Safety
/// `errbuf` must be valid for `errbuf_size` writable bytes when `errbuf_size > 0`.
#[cfg(feature = "host-embed")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_regerror(
    errcode: c_int,
    _preg: *const EmbedRegexT,
    errbuf: *mut c_char,
    errbuf_size: usize,
) -> usize {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let msg = error_message(errcode);
        let bytes = msg.as_bytes();
        if errbuf_size > 0 && !errbuf.is_null() {
            let copy_len = bytes.len().min(errbuf_size - 1);
            // SAFETY: `errbuf` is non-null and writable for `errbuf_size` bytes.
            let out = unsafe { core::slice::from_raw_parts_mut(errbuf.cast::<u8>(), errbuf_size) };
            out[..copy_len].copy_from_slice(&bytes[..copy_len]);
            out[copy_len] = 0;
        }
        bytes.len() + 1
    }));
    res.unwrap_or(1)
}
