//! Thin C ABI shim exposing `sift_bm25::regex` as `pg_regcomp`/`pg_regexec`/`pg_regprefix`/
//! `pg_regfree`/`pg_regerror` for embedded hosts (`host-embed`: SQLite and MariaDB).

#[cfg(feature = "host-embed")]
use core::ffi::c_char;
use core::ffi::{c_int, c_long, c_uint, c_void};
use core::ptr;

#[cfg(feature = "host-embed")]
use sift_bm25::regex::{REG_EXACT, REG_NOMATCH, REG_PREFIX, error_message};
use sift_bm25::regex::{REG_OKAY, REG_UBACKREF, RegMatch, Regex, RegexError};
use sift_pg_base::ffi_catch_or;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::{opt_mut, opt_ref};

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

fn regcomp_safe(re: &mut EmbedRegexT, pat: &[u32], cflags: c_int) -> c_int {
    match Regex::compile(pat, cflags) {
        Ok(rx) => {
            re.re_info = if rx.has_backref() { REG_UBACKREF } else { 0 };
            re.posix = Box::into_raw(Box::new(rx)).cast::<c_void>();
            re.magic = REMAGIC;
            REG_OKAY
        }
        Err(e) => e.code(),
    }
}

/// # Safety
/// `re` must point to a valid writable `EmbedRegexT`; `pattern` must be valid for `len` `u32`
/// elements when `len > 0`.
unsafe fn regcomp_entry(re: *mut EmbedRegexT, pattern: *const u32, len: usize, cflags: c_int) -> c_int {
    ffi_catch_or!(RegexError::Assert.code(), {
        if len > 0 && pattern.is_null() {
            return RegexError::InvArg.code();
        }
        // SAFETY: caller upholds `re` and `pattern[..len]` validity.
        let (Some(re), pat) = (unsafe { opt_mut(re) }, unsafe { opt_slice(pattern, len) }) else {
            return RegexError::InvArg.code();
        };
        regcomp_safe(re, pat, cflags)
    })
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
    // SAFETY: forwarded directly from C entry contract.
    unsafe { regcomp_entry(re, pattern, len, cflags) }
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
    // SAFETY: forwarded directly from C entry contract.
    unsafe { regcomp_entry(re, pattern, len, cflags) }
}

fn regexec_safe(rx: &mut Regex, slice: &[u32], search_start: usize, matches: &mut [EmbedRegMatch]) -> c_int {
    let mut stack_buf = [RegMatch::default(); 16];
    let mut heap_buf = Vec::new();
    let match_slice: &mut [RegMatch] = if matches.is_empty() {
        &mut []
    } else if matches.len() <= stack_buf.len() {
        &mut stack_buf[..matches.len()]
    } else {
        heap_buf.resize(matches.len(), RegMatch::default());
        &mut heap_buf[..]
    };
    match rx.exec(slice, search_start, match_slice) {
        Ok(()) => {
            for (dst, src) in matches.iter_mut().zip(match_slice.iter()) {
                dst.rm_so = src.rm_so as c_long;
                dst.rm_eo = src.rm_eo as c_long;
            }
            REG_OKAY
        }
        Err(e) => e.code(),
    }
}

/// # Safety
/// `re` must point to a live `EmbedRegexT` initialized by `pg_regcomp`; `data` must be valid
/// for `len` `u32` elements when `len > 0`; `pmatch` must be valid for `nmatch` `EmbedRegMatch`
/// entries when `nmatch > 0` and non-null.
unsafe fn regexec_entry(
    re: *mut EmbedRegexT,
    data: *const u32,
    len: usize,
    search_start: usize,
    nmatch: usize,
    pmatch: *mut EmbedRegMatch,
) -> c_int {
    ffi_catch_or!(RegexError::Assert.code(), {
        if len > 0 && data.is_null() {
            return RegexError::InvArg.code();
        }
        // SAFETY: `re`, `re.posix`, `data[..len]`, and `pmatch[..nmatch]` satisfy the entry contract.
        unsafe {
            let Some(re) = opt_ref(re) else { return RegexError::InvArg.code() };
            let Some(rx) = opt_mut(re.posix.cast::<Regex>()) else { return RegexError::InvArg.code() };
            let slice = opt_slice(data, len);
            let out = if nmatch == 0 || pmatch.is_null() { &mut [] } else { opt_slice_mut(pmatch, nmatch) };
            regexec_safe(rx, slice, search_start, out)
        }
    })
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
    // SAFETY: forwarded directly from C entry contract.
    unsafe { regexec_entry(re, data, len, search_start, nmatch, pmatch.cast()) }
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
    // SAFETY: forwarded directly from C entry contract.
    unsafe { regexec_entry(re, data, len, search_start, nmatch, pmatch.cast()) }
}

/// Extracts the mandatory literal prefix of `re`, allocating `*string` with `palloc`.
///
/// # Safety
/// `re`, `string`, and `slength` must be valid non-null pointers.
#[cfg(feature = "host-embed")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_regprefix(re: *mut EmbedRegexT, string: *mut *mut u32, slength: *mut usize) -> c_int {
    ffi_catch_or!(RegexError::Assert.code(), {
        // SAFETY: `re`, `re.posix`, `string`, `slength`, and the `palloc` buffer satisfy the entry contract.
        unsafe {
            let Some(re) = opt_ref(re) else { return RegexError::InvArg.code() };
            if string.is_null() || slength.is_null() {
                return RegexError::InvArg.code();
            }
            let Some(rx) = opt_ref(re.posix.cast::<Regex>()) else { return REG_NOMATCH };
            let Some(pfx) = rx.prefix() else { return REG_NOMATCH };
            let n = pfx.chars.len();
            let exact = pfx.exact;
            let Ok(bytes) = sift_pg_base::pg::mem::checked_array_bytes::<u32>(n) else {
                return RegexError::ESpace.code();
            };
            let dst = sift_pg_base::palloc(bytes).cast::<u32>();
            if dst.is_null() {
                return RegexError::ESpace.code();
            }
            sift_pg_base::guard::copy_opt(pfx.chars.as_ptr(), dst, n);
            sift_pg_base::guard::write_opt(string, dst);
            sift_pg_base::guard::write_opt(slength, n);
            if exact { REG_EXACT } else { REG_PREFIX }
        }
    })
}

/// # Safety
/// `re` must be null or point to a valid `EmbedRegexT` initialized by `pg_regcomp`.
unsafe fn regfree_entry(re: *mut EmbedRegexT) {
    ffi_catch_or!((), {
        // SAFETY: `re` and `re.posix` satisfy the entry contract.
        unsafe {
            let Some(re) = opt_mut(re) else { return };
            sift_pg_base::guard::drop_raw_box(re.posix.cast::<Regex>());
            re.magic = 0;
            re.posix = ptr::null_mut();
        }
    });
}

/// Frees the compiled regex owned by `re`.
///
/// # Safety
/// `re` must be null or point to a valid `EmbedRegexT` initialized by `pg_regcomp`.
#[cfg(feature = "host-embed")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_regfree(re: *mut EmbedRegexT) {
    // SAFETY: forwarded directly from C entry contract.
    unsafe { regfree_entry(re) };
}

/// # Safety
/// Same contract as `pg_regfree`; exported under `testing` for `test/scaling`.
#[cfg(all(not(feature = "host-embed"), feature = "testing"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_embed_regfree(re: *mut EmbedRegexT) {
    // SAFETY: forwarded directly from C entry contract.
    unsafe { regfree_entry(re) };
}

#[cfg(feature = "host-embed")]
fn regerror_safe(errcode: c_int, errbuf: &mut [u8]) -> usize {
    let bytes = error_message(errcode).as_bytes();
    let _ = sift_pg_base::cstr::write_cstr_buf(errbuf, bytes);
    bytes.len() + 1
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
    ffi_catch_or!(1, {
        // SAFETY: `errbuf` is valid for `errbuf_size` writable bytes per caller contract.
        regerror_safe(errcode, unsafe { opt_slice_mut(errbuf.cast::<u8>(), errbuf_size) })
    })
}
