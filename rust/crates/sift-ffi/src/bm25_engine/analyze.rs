//! C-ABI FFI exports for `bm25/analyze` config, hashing, stemming, token stream, and folding
//! (`src/bm25/analyze/analyze.h`), replacing `src/bm25/analyze/{analyze.c,stem.c,config.c,scan.h,tables.h,tables/*.h}`
//! and backed by `sift_bm25::analyze`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::analyze::stem::stem_en_in_place;
use sift_bm25::analyze::{
    Analyzer, AnalyzerConfig, SIFT_ANALYZER_VERSION, Stemmer, Token, field_term_index,
    parse_and_validate_fields_max, term_encode_field_lim,
};
use sift_bm25::varint::{term_hash, term_hash64};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES, SIFT_PREFIX_SEP};
use sift_host::SiftError;

use crate::bm25_engine::{
    SiftAnalyzerConfig, SiftBm25Limits, SiftTermFreq, SiftToken, SiftTokenStream, c_array_bytes,
    c_str_bytes, write_c_array,
};
use crate::ffi_guard;

const SIFT_STEM_NONE: u8 = 0;
const SIFT_STEM_EN: u8 = 1;
const SIFT_STEM_TS: u8 = 2;
const KEEP_BYTES: usize = 1024 * 1024;

unsafe extern "C" {
    /// Host callback wrapping `sift_ts_stem` inside `SIFT_HOST_TRY` (PG) or no-op (SQLite/MariaDB).
    pub(crate) fn sift_host_ts_stem(
        ts: *mut c_void,
        w: *mut c_char,
        len: c_int,
        out_len: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Heap-allocated Rust analyzer behind opaque `SiftAnalyzer*`, dropped via `MemoryContextCallback`.
#[derive(Debug)]
pub struct RsAnalyzer {
    pub inner: Analyzer,
    pub c_cfg: SiftAnalyzerConfig,
    pub ts: *mut c_void,
    pub build_budget: usize,
    pub buf: Vec<u8>,
    pub pfx_buf: Vec<u8>,
    pub fold_buf: Vec<u8>,
    pub toks: Vec<SiftToken>,
    pub terms: Vec<SiftTermFreq>,
    pub spare: Vec<SiftTermFreq>,
    pub pbuf: Vec<u8>,
    pub scratch: Vec<u8>,
}

impl RsAnalyzer {
    /// Estimates live Rust heap bytes owned by this analyzer for `build_budget` enforcement.
    pub fn live_buffer_bytes(&self) -> usize {
        self.buf.capacity()
            + self.pfx_buf.capacity()
            + self.fold_buf.capacity()
            + self.toks.capacity() * core::mem::size_of::<SiftToken>()
            + self.terms.capacity() * core::mem::size_of::<SiftTermFreq>()
            + self.spare.capacity() * core::mem::size_of::<SiftTermFreq>()
            + self.pbuf.capacity()
            + self.scratch.capacity()
    }

    pub fn budget_exceeded(&self, extra: usize) -> bool {
        self.build_budget > 0 && self.live_buffer_bytes().saturating_add(extra) > self.build_budget
    }

    /// Checks keyword/fold length against `limits.fold_bytes`.
    pub fn check_fold_len(
        &self,
        len: c_int,
        limits: &SiftBm25Limits,
        always: bool,
    ) -> Result<(), SiftError> {
        if (always || (self.c_cfg.keyword && (self.c_cfg.case_fold || self.c_cfg.accent_fold)))
            && len > limits.fold_bytes
        {
            return Err(SiftError::Limit {
                msg: format!(
                    "sift: a text of {len} bytes is longer than the {} bytes a word or a keyword can be folded from",
                    limits.fold_bytes
                ),
                detail: String::new(),
                hint:
                    "Store the text in smaller values, or index it without case and accent folding."
                        .to_owned(),
            });
        }
        Ok(())
    }

    /// Scans all tokens from `src` honoring both built-in and external PG TS stemmers.
    pub fn scan_tokens_checked(&self, src: &[u8]) -> Result<Vec<Token>, SiftError> {
        if self.ts.is_null() {
            return Ok(self.inner.analyze_tokens(src));
        }
        let mut out = Vec::new();
        let mut off = 0usize;
        let mut pos = 0u32;
        let mut scratch = Vec::with_capacity(64);
        let mut ts_err: Option<SiftError> = None;
        loop {
            let prev = off;
            let mut gap = 0u32;
            let mut cb = |w: &mut [u8], n: usize| self.call_ts_stem(w, n, &mut ts_err);
            let start =
                self.inner
                    .scan_token_with_ts(src, &mut off, &mut scratch, &mut gap, Some(&mut cb));
            if let Some(e) = ts_err.take() {
                return Err(e);
            }
            let Some(start) = start else {
                break;
            };
            gap = gap.wrapping_add(self.inner.section_gap_bytes(&src[prev..start]));
            pos = pos.wrapping_add(gap);
            out.push(Token {
                term: scratch.clone(),
                pos,
                start,
                end: off,
            });
            pos = pos.wrapping_add(1);
        }
        Ok(out)
    }

    /// Runs `ts_stem` host callback safely (captures any PG error without longjmp).
    pub fn call_ts_stem(&self, w: &mut [u8], n: usize, err_slot: &mut Option<SiftError>) -> i32 {
        if self.ts.is_null() || err_slot.is_some() {
            return n as i32;
        }
        let mut out_len: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `self.ts` is a valid host `SiftTsStem*`; `w` has >= 288 writable bytes;
        // `sift_host_ts_stem` wraps PG calls in `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_host_ts_stem(
                self.ts,
                w.as_mut_ptr().cast::<c_char>(),
                n as c_int,
                &mut out_len,
                &mut eb,
            )
        };
        if !st.is_ok() {
            *err_slot = Some(SiftError::from_err_buf(st, &eb));
            return 0;
        }
        out_len
    }
}

fn c_cfg_to_rust(cfg: &SiftAnalyzerConfig) -> AnalyzerConfig {
    let stemmer = match cfg.stemmer {
        SIFT_STEM_EN => Stemmer::En,
        SIFT_STEM_TS => {
            let s = String::from_utf8_lossy(c_array_bytes(&cfg.tsconfig)).into_owned();
            Stemmer::Ts(s)
        }
        _ => Stemmer::None,
    };
    let fields_str = String::from_utf8_lossy(c_array_bytes(&cfg.field_names));
    let fields: Vec<String> = if fields_str.is_empty() {
        Vec::new()
    } else {
        fields_str.split(',').map(str::to_owned).collect()
    };
    let mut out = AnalyzerConfig {
        case_fold: cfg.case_fold,
        accent_fold: cfg.accent_fold,
        stemmer,
        prefix_len: cfg.prefix_len,
        fields,
        keyword: cfg.keyword,
        hash: cfg.hash,
    };
    out.refresh_hash();
    out
}

pub(crate) fn refresh_c_config_hash(cfg: &mut SiftAnalyzerConfig) {
    let mut key = Vec::with_capacity(16 + 128);
    key.push(SIFT_ANALYZER_VERSION);
    key.push(u8::from(cfg.case_fold));
    key.push(u8::from(cfg.accent_fold));
    key.push(cfg.stemmer);
    if cfg.stemmer == SIFT_STEM_TS {
        key.extend_from_slice(c_array_bytes(&cfg.tsconfig));
        key.push(0);
    }
    if cfg.prefix_len != 0 {
        key.push(2);
        key.push(cfg.prefix_len);
    }
    if cfg.nfields != 0 {
        key.push(3);
        key.push(cfg.nfields);
    }
    if cfg.keyword {
        key.push(4);
    }
    cfg.hash = term_hash(&key);
}

fn builtin_stemmer(name: &[u8]) -> Option<u8> {
    if name.is_empty() || name.eq_ignore_ascii_case(b"none") {
        Some(SIFT_STEM_NONE)
    } else if name.eq_ignore_ascii_case(b"en")
        || name.eq_ignore_ascii_case(b"english")
        || name.eq_ignore_ascii_case(b"english_stem")
    {
        Some(SIFT_STEM_EN)
    } else {
        None
    }
}

// ============================================================================
// Direct C-ABI exports: hashing, stemming, config (infallible)
// ============================================================================

/// 64-bit stable xxh64-style term hash (`sift_term_hash64`).
///
/// # Safety
/// When `len > 0`, `term` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_term_hash64(term: *const c_char, len: c_int) -> u64 {
    if len <= 0 || term.is_null() {
        return term_hash64(&[]);
    }
    // SAFETY: caller guarantees `term` points to `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(term.cast::<u8>(), len as usize) };
    term_hash64(bytes)
}

/// 32-bit stable term hash (high 32 bits of `sift_term_hash64`).
///
/// # Safety
/// When `len > 0`, `term` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_term_hash(term: *const c_char, len: c_int) -> u32 {
    if len <= 0 || term.is_null() {
        return term_hash(&[]);
    }
    // SAFETY: caller guarantees `term` points to `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(term.cast::<u8>(), len as usize) };
    term_hash(bytes)
}

/// Snowball English (Porter2) in-place stemmer (`sift_analyze_stem_en`).
///
/// # Safety
/// When `len > 0`, `w` must point to `len` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_stem_en(w: *mut c_char, len: c_int) -> c_int {
    if len <= 0 || w.is_null() {
        return len.max(0);
    }
    // SAFETY: caller guarantees `w` has `len` writable bytes.
    let buf = unsafe { slice::from_raw_parts_mut(w.cast::<u8>(), len as usize) };
    stem_en_in_place(buf, len as usize) as c_int
}

/// No-op SIMD init hook (Rust SIMD dispatch is managed via `sift_rs_init`/`sift_rs_cpu_rebind`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_analyze_init() {}

/// Maps a stemmer option string to `SiftStemmer` (`sift_analyze_stemmer`).
///
/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_stemmer(name: *const c_char) -> u32 {
    // SAFETY: caller guarantees `name` is null or a valid C string.
    let bytes = unsafe { c_str_bytes(name) };
    u32::from(builtin_stemmer(bytes).unwrap_or(SIFT_STEM_TS))
}

/// Sets default analyzer configuration (`case_fold=true, accent_fold=true, stemmer=none`).
///
/// # Safety
/// `cfg` must be a valid writable `SiftAnalyzerConfig`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_default(cfg: *mut SiftAnalyzerConfig) {
    // SAFETY: forwarding valid pointer to `sift_analyzer_config_set`.
    unsafe { sift_analyzer_config_set(cfg, true, true, u32::from(SIFT_STEM_NONE)) };
}

/// Sets core fields of `SiftAnalyzerConfig`, clears synthetic/keyword, and refreshes hash.
///
/// # Safety
/// `cfg` must be a valid writable `SiftAnalyzerConfig`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_set(
    cfg: *mut SiftAnalyzerConfig,
    case_fold: bool,
    accent_fold: bool,
    stemmer: u32,
) {
    // SAFETY: caller guarantees `cfg` is writable.
    let Some(c) = (unsafe { cfg.as_mut() }) else {
        return;
    };
    c.case_fold = case_fold;
    c.accent_fold = accent_fold;
    c.stemmer = stemmer as u8;
    c.prefix_len = 0;
    c.nfields = 0;
    c.field_names.fill(0);
    c.tsconfig.fill(0);
    c.keyword = false;
    refresh_c_config_hash(c);
}

/// Sets `keyword` flag and refreshes hash.
///
/// # Safety
/// `cfg` must be a valid writable `SiftAnalyzerConfig`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_set_keyword(
    cfg: *mut SiftAnalyzerConfig,
    keyword: bool,
) {
    // SAFETY: caller guarantees `cfg` is writable.
    let Some(c) = (unsafe { cfg.as_mut() }) else {
        return;
    };
    c.keyword = keyword;
    refresh_c_config_hash(c);
}

/// Sets `accent_fold` flag and refreshes hash.
///
/// # Safety
/// `cfg` must be a valid writable `SiftAnalyzerConfig`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_set_accent_fold(
    cfg: *mut SiftAnalyzerConfig,
    accent_fold: bool,
) {
    // SAFETY: caller guarantees `cfg` is writable.
    let Some(c) = (unsafe { cfg.as_mut() }) else {
        return;
    };
    c.accent_fold = accent_fold;
    refresh_c_config_hash(c);
}

/// Sets stemmer by name and refreshes hash (`sift_analyzer_config_set_stemmer`).
///
/// # Safety
/// `cfg` must be writable; `name` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_set_stemmer(
    cfg: *mut SiftAnalyzerConfig,
    name: *const c_char,
) {
    // SAFETY: caller guarantees valid pointers.
    let Some(c) = (unsafe { cfg.as_mut() }) else {
        return;
    };
    // SAFETY: caller guarantees `name` is null or valid C string.
    let bytes = unsafe { c_str_bytes(name) };
    if let Some(id) = builtin_stemmer(bytes) {
        c.tsconfig[0] = 0;
        c.stemmer = id;
    } else {
        c.stemmer = SIFT_STEM_TS;
        write_c_array(&mut c.tsconfig, bytes);
    }
    refresh_c_config_hash(c);
}

/// Checks whether two analyzer configurations answer every query alike.
///
/// # Safety
/// `a` and `b` must be valid readable `SiftAnalyzerConfig` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_agrees(
    a: *const SiftAnalyzerConfig,
    b: *const SiftAnalyzerConfig,
) -> bool {
    // SAFETY: caller guarantees valid pointers.
    let (Some(a), Some(b)) = (unsafe { a.as_ref() }, unsafe { b.as_ref() }) else {
        return false;
    };
    a.case_fold == b.case_fold
        && a.accent_fold == b.accent_fold
        && a.stemmer == b.stemmer
        && c_array_bytes(&a.tsconfig) == c_array_bytes(&b.tsconfig)
        && a.keyword == b.keyword
        && c_array_bytes(&a.field_names) == c_array_bytes(&b.field_names)
}

/// Validates comma-separated lowercase field names (`sift_analyze_validate_fields` backend).
///
/// # Safety
/// `names` must be null or a valid NUL-terminated C string; `err` must be writable or null.
pub unsafe extern "C" fn sift_rs_analyze_validate_fields(
    names: *const c_char,
    max_fields: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `names` is null or a valid C string.
        let bytes = unsafe { c_str_bytes(names) };
        let name_str = String::from_utf8_lossy(bytes);
        let _ = parse_and_validate_fields_max(&name_str, max_fields.max(0) as usize)?;
        Ok(())
    })
}

/// Sets `prefix_len` and `fields` on `SiftAnalyzerConfig` and refreshes hash.
///
/// # Safety
/// `cfg` must be writable; `fields` must be null or a valid C string.
pub unsafe extern "C" fn sift_rs_analyzer_config_set_synthetic(
    cfg: *mut SiftAnalyzerConfig,
    prefix_len: c_int,
    fields: *const c_char,
    max_fields: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `cfg`.
        let c = unsafe { cfg.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_analyzer_config_set_synthetic: null config".to_owned(),
        })?;
        // SAFETY: caller guarantees `fields` is null or valid C string.
        let bytes = unsafe { c_str_bytes(fields) };
        c.prefix_len = prefix_len as u8;
        write_c_array(&mut c.field_names, bytes);
        let stored = c_array_bytes(&c.field_names);
        let max_f = max_fields.max(0) as usize;
        let mut n = 0usize;
        if !stored.is_empty() {
            for part in stored.split(|&b| b == b',') {
                n += 1;
                if part.is_empty() || n > max_f {
                    let s = String::from_utf8_lossy(stored);
                    return Err(SiftError::Limit {
                        msg: format!(
                            "sift fields \"{s}\" name an empty section or more than {max_f} sections"
                        ),
                        detail: String::new(),
                        hint: format!(
                            "Recreate the index with at most {max_f} field names and no empty one."
                        ),
                    });
                }
            }
        }
        c.nfields = n as u8;
        refresh_c_config_hash(c);
        Ok(())
    })
}

// ============================================================================
// Analyzer lifecycle & accessors
// ============================================================================

/// Creates a heap-allocated `RsAnalyzer` (ownership registered on `mcxt` by `rs_bridge.c`).
///
/// # Safety
/// `cfg` must be valid; `ts` is null or a valid host `SiftTsStem*`.
pub unsafe extern "C" fn sift_rs_analyzer_create(
    cfg: *const SiftAnalyzerConfig,
    utf8: bool,
    ts: *mut c_void,
) -> *mut RsAnalyzer {
    // SAFETY: caller guarantees valid `cfg`.
    let Some(c_cfg) = (unsafe { cfg.as_ref() }).copied() else {
        return ptr::null_mut();
    };
    let rust_cfg = c_cfg_to_rust(&c_cfg);
    let inner = Analyzer::with_encoding(rust_cfg, utf8);
    Box::into_raw(Box::new(RsAnalyzer {
        inner,
        c_cfg,
        ts,
        build_budget: 0,
        buf: Vec::new(),
        pfx_buf: Vec::new(),
        fold_buf: Vec::new(),
        toks: Vec::new(),
        terms: Vec::new(),
        spare: Vec::new(),
        pbuf: Vec::new(),
        scratch: Vec::new(),
    }))
}

/// Drops a `RsAnalyzer` when its owning `MemoryContext` resets or deletes.
///
/// # Safety
/// `a` must be null or a pointer returned by `sift_rs_analyzer_create` not yet dropped.
pub unsafe extern "C" fn sift_rs_analyzer_drop(a: *mut c_void) {
    if !a.is_null() {
        // SAFETY: `a` was created by `Box::into_raw` in `sift_rs_analyzer_create`.
        let _ = unsafe { Box::from_raw(a.cast::<RsAnalyzer>()) };
    }
}

/// Returns the `SiftTsStem*` attached to `a` (null when not `SIFT_STEM_TS`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_analyzer_ts(a: *const RsAnalyzer) -> *mut c_void {
    // SAFETY: caller guarantees valid or null `a`.
    unsafe { a.as_ref() }.map_or(ptr::null_mut(), |an| an.ts)
}

/// Returns the configured prefix index length (`sift_analyzer_prefix_len`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_prefix_len(a: *const RsAnalyzer) -> c_int {
    // SAFETY: caller guarantees valid `a`.
    unsafe { a.as_ref() }.map_or(0, |an| c_int::from(an.c_cfg.prefix_len))
}

/// Returns the number of configured fields (`sift_analyzer_nfields`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_nfields(a: *const RsAnalyzer) -> c_int {
    // SAFETY: caller guarantees valid `a`.
    unsafe { a.as_ref() }.map_or(0, |an| c_int::from(an.c_cfg.nfields))
}

/// Returns the NUL-terminated comma-separated field names (`sift_analyzer_field_names`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_field_names(a: *const RsAnalyzer) -> *const c_char {
    // SAFETY: caller guarantees valid `a`; `c_cfg.field_names` is NUL-terminated.
    unsafe { a.as_ref() }.map_or(c"".as_ptr(), |an| an.c_cfg.field_names.as_ptr())
}

/// Resolves a field name (case-insensitive) to its 1-based index, or 0 (`sift_analyzer_field`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`; `name` must hold `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_field(
    a: *const RsAnalyzer,
    name: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: caller guarantees valid `a`.
    let Some(an) = (unsafe { a.as_ref() }) else {
        return 0;
    };
    if len <= 0 || name.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `name` has `len` readable bytes.
    let needle = unsafe { slice::from_raw_parts(name.cast::<u8>(), len as usize) };
    let stored = c_array_bytes(&an.c_cfg.field_names);
    if stored.is_empty() {
        return 0;
    }
    for (idx, part) in stored.split(|&b| b == b',').enumerate() {
        if part.len() == needle.len() && part.eq_ignore_ascii_case(needle) {
            return (idx + 1) as c_int;
        }
    }
    0
}

/// Enables or disables position recording in `sift_analyze_doc` (`sift_analyzer_set_positions`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_set_positions(a: *mut RsAnalyzer, on: bool) {
    // SAFETY: caller guarantees valid `a`.
    if let Some(an) = unsafe { a.as_mut() } {
        an.inner.set_positions(on);
    }
}

/// Sets the memory build budget for `sift_analyze_doc` (`sift_analyzer_set_build_budget`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_set_build_budget(a: *mut RsAnalyzer, budget: usize) {
    // SAFETY: caller guarantees valid `a`.
    if let Some(an) = unsafe { a.as_mut() } {
        an.build_budget = budget;
    }
}

/// Releases internal analyzer buffers grown past `KEEP_BYTES` (`sift_analyzer_reset`).
///
/// # Safety
/// `a` must be null or a valid `RsAnalyzer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_reset(a: *mut RsAnalyzer) {
    // SAFETY: caller guarantees valid `a`.
    let Some(an) = (unsafe { a.as_mut() }) else {
        return;
    };
    if an.buf.capacity() > KEEP_BYTES {
        an.buf = Vec::new();
    }
    if an.pfx_buf.capacity() > KEEP_BYTES {
        an.pfx_buf = Vec::new();
    }
    if an.fold_buf.capacity() > KEEP_BYTES {
        an.fold_buf = Vec::new();
    }
    if an.toks.capacity() * core::mem::size_of::<SiftToken>() > KEEP_BYTES {
        an.toks = Vec::new();
    }
    if an.terms.capacity() * core::mem::size_of::<SiftTermFreq>() > KEEP_BYTES {
        an.terms = Vec::new();
    }
    if an.spare.capacity() * core::mem::size_of::<SiftTermFreq>() > KEEP_BYTES {
        an.spare = Vec::new();
    }
    if an.pbuf.capacity() > KEEP_BYTES {
        an.pbuf = Vec::new();
    }
}

/// Computes per-field document lengths from a `SiftTermFreq` bag (`sift_field_dl`).
///
/// # Safety
/// `terms` must point to `nterms` valid entries; `dl` must point to `nfields` writable `u16`s.
pub unsafe extern "C" fn sift_rs_field_dl(
    terms: *const SiftTermFreq,
    nterms: c_int,
    nfields: c_int,
    dl: *mut u16,
    max_dl: u32,
) {
    if nfields <= 0 || dl.is_null() {
        return;
    }
    let nf = nfields as usize;
    // SAFETY: caller guarantees `dl` holds `nf` writable `u16`s.
    let dl_slice = unsafe { slice::from_raw_parts_mut(dl, nf) };
    dl_slice.fill(0);
    if nterms <= 0 || terms.is_null() {
        return;
    }
    let cap_dl = max_dl.min(u32::from(SIFT_MAX_DL));
    // SAFETY: caller guarantees `terms` holds `nterms` valid `SiftTermFreq`s.
    let slice = unsafe { slice::from_raw_parts(terms, nterms as usize) };
    for t in slice {
        if t.len > 1 && !t.term.is_null() {
            // SAFETY: `t.term` has `t.len` readable bytes.
            let b = unsafe { slice::from_raw_parts(t.term.cast::<u8>(), usize::from(t.len)) };
            if let Some(fi) = field_term_index(b[0], nf)
                && b[1] != SIFT_PREFIX_SEP
            {
                let v = (u32::from(dl_slice[fi]) + u32::from(t.tf)).min(cap_dl);
                dl_slice[fi] = v as u16;
            }
        }
    }
}

/// Encodes `word[0..n]` in 1-based `field` into `dst` (up to `SIFT_MAX_TERM_BYTES`).
///
/// # Safety
/// `dst` must hold at least `SIFT_MAX_TERM_BYTES` writable bytes; `word` holds `n` readable bytes.
pub unsafe extern "C" fn sift_rs_term_encode_field(
    dst: *mut c_char,
    field: c_int,
    word: *const c_char,
    n: c_int,
    utf8: bool,
    max_term_bytes: c_int,
) -> c_int {
    if dst.is_null() || field <= 0 || field > SIFT_MAX_FIELDS as c_int || n < 0 {
        return 0;
    }
    // SAFETY: caller guarantees `word` holds `n` readable bytes.
    let w = unsafe { opt_slice(word.cast::<u8>(), n as usize) };
    let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
    let enc = term_encode_field_lim(field as u8, w, utf8, lim);
    // SAFETY: `dst` holds at least `SIFT_MAX_TERM_BYTES` writable bytes and `enc.len() <= lim`.
    unsafe { ptr::copy_nonoverlapping(enc.as_ptr(), dst.cast::<u8>(), enc.len()) };
    enc.len() as c_int
}

/// Initializes a streaming token cursor (`sift_analyze_begin`).
///
/// # Safety
/// `ts` must be a valid writable `SiftTokenStream`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_begin(
    ts: *mut SiftTokenStream,
    text: *const c_char,
    len: c_int,
) {
    if let Some(s) = {
        // SAFETY: caller guarantees `ts` is writable.
        unsafe { ts.as_mut() }
    } {
        *s = SiftTokenStream {
            text,
            len,
            off: 0,
            pos: 0,
        };
    }
}

/// Tokenizes `text[0..len]` into `a.toks` (`sift_analyze_tokens` backend).
///
/// # Safety
/// `a` and `out` must be valid; `text` must point to `len` readable bytes.
pub unsafe extern "C" fn sift_rs_analyze_tokens(
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    lim: *const SiftBm25Limits,
    out: *mut *mut SiftToken,
    out_ntok: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid pointers.
        let an = unsafe { a.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_analyze_tokens: null analyzer".to_owned(),
        })?;
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        // SAFETY: caller guarantees `text` has `len` readable bytes.
        let src = unsafe { opt_slice(text.cast::<u8>(), len.max(0) as usize) };
        an.check_fold_len(len, &limits, false)?;
        let toks = an.scan_tokens_checked(src)?;
        an.buf.clear();
        an.toks.clear();
        let mut offs: Vec<(usize, u16, u32, u32, u32)> = Vec::with_capacity(toks.len());
        for t in toks {
            let boff = an.buf.len();
            an.buf.extend_from_slice(&t.term);
            offs.push((
                boff,
                t.term.len() as u16,
                t.pos,
                t.start as u32,
                t.end as u32,
            ));
        }
        let base = an.buf.as_ptr().cast::<c_char>();
        an.toks.reserve(offs.len());
        for (boff, tlen, tpos, start, end) in offs {
            // SAFETY: `boff <= an.buf.len()` within `an.buf`.
            let ptr = unsafe { base.add(boff) };
            an.toks.push(SiftToken {
                str: ptr,
                len: tlen,
                pos: tpos,
                start,
                end,
            });
        }
        if !out.is_null() {
            // SAFETY: caller guarantees `out` is writable.
            unsafe { *out = an.toks.as_mut_ptr() };
        }
        if !out_ntok.is_null() {
            // SAFETY: caller guarantees `out_ntok` is writable.
            unsafe { *out_ntok = an.toks.len() as c_int };
        }
        Ok(())
    })
}

/// Streaming next token (`sift_analyze_next` backend).
///
/// # Safety
/// `a`, `ts`, `tok`, and `has_next` must be valid pointers.
pub unsafe extern "C" fn sift_rs_analyze_next(
    a: *mut RsAnalyzer,
    ts: *mut SiftTokenStream,
    tok: *mut SiftToken,
    lim: *const SiftBm25Limits,
    has_next: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid pointers.
        let an = unsafe { a.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_analyze_next: null analyzer".to_owned(),
        })?;
        // SAFETY: caller guarantees valid `ts`.
        let st = unsafe { ts.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_analyze_next: null stream".to_owned(),
        })?;
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        if !has_next.is_null() {
            // SAFETY: caller guarantees `has_next` is writable.
            unsafe { *has_next = false };
        }
        an.check_fold_len(st.len, &limits, false)?;
        // SAFETY: caller guarantees `st.text` holds `st.len` readable bytes.
        let src = unsafe { opt_slice(st.text.cast::<u8>(), st.len.max(0) as usize) };
        let prev = st.off.max(0) as usize;
        let mut off = prev;
        let mut gap = 0u32;
        let mut ts_err: Option<SiftError> = None;
        let mut scratch = core::mem::take(&mut an.scratch);
        let start = if !an.ts.is_null() {
            let mut cb = |w: &mut [u8], n: usize| an.call_ts_stem(w, n, &mut ts_err);
            an.inner
                .scan_token_with_ts(src, &mut off, &mut scratch, &mut gap, Some(&mut cb))
        } else {
            an.inner.scan_token_with_ts::<fn(&mut [u8], usize) -> i32>(
                src,
                &mut off,
                &mut scratch,
                &mut gap,
                None,
            )
        };
        an.scratch = scratch;
        if let Some(e) = ts_err {
            return Err(e);
        }
        let Some(start) = start else {
            st.off = off as c_int;
            return Ok(());
        };
        gap = gap.wrapping_add(an.inner.section_gap_bytes(&src[prev..start]));
        st.pos = st.pos.wrapping_add(gap);
        st.off = off as c_int;
        if !tok.is_null() {
            // SAFETY: caller guarantees `tok` is writable; `an.scratch` lives until next call.
            unsafe {
                *tok = SiftToken {
                    str: an.scratch.as_ptr().cast::<c_char>(),
                    len: an.scratch.len() as u16,
                    pos: st.pos,
                    start: start as u32,
                    end: off as u32,
                };
            }
        }
        st.pos = st.pos.wrapping_add(1);
        if !has_next.is_null() {
            // SAFETY: caller guarantees `has_next` is writable.
            unsafe { *has_next = true };
        }
        Ok(())
    })
}

/// Folds `s[0..len]` without tokenizing or stemming (`sift_analyze_fold` backend).
///
/// # Safety
/// `a`, `out`, and `out_len` must be valid pointers; `s` must hold `len` readable bytes.
pub unsafe extern "C" fn sift_rs_analyze_fold(
    a: *mut RsAnalyzer,
    s: *const c_char,
    len: c_int,
    lim: *const SiftBm25Limits,
    out: *mut *mut c_char,
    out_len: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `a`.
        let an = unsafe { a.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_analyze_fold: null analyzer".to_owned(),
        })?;
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        an.check_fold_len(len, &limits, true)?;
        // SAFETY: caller guarantees `s` has `len` readable bytes.
        let src = unsafe { opt_slice(s.cast::<u8>(), len.max(0) as usize) };
        let mut folded = an.inner.analyze_fold(src);
        let flen = folded.len();
        folded.push(0);
        an.fold_buf = folded;
        if !out.is_null() {
            // SAFETY: caller guarantees `out` is writable.
            unsafe { *out = an.fold_buf.as_mut_ptr().cast::<c_char>() };
        }
        if !out_len.is_null() {
            // SAFETY: caller guarantees `out_len` is writable.
            unsafe { *out_len = flen as c_int };
        }
        Ok(())
    })
}
