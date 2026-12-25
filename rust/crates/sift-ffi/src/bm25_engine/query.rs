//! C-ABI FFI exports for SiftQL parsing, analysis/normalization, per-field weighing,
//! and canonical deparsing (`src/bm25/query/query.h`), replacing
//! `src/bm25/query/{query.c,analyze.c,int.h}` and backed by `sift_bm25::query`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::analyze::{Analyzer, Token, utf8_decode};
use sift_bm25::query::{
    AnalyzeHooks, QKind, QNode, Query, analyze_query_with_hooks, deparse_query_with_fmt,
    parse_query_bytes_with_limits, weigh_fields_checked,
};
use sift_host::SiftError;

use crate::bm25_engine::analyze::RsAnalyzer;
use crate::bm25_engine::{
    SiftBm25Limits, SiftQNode, SiftQuery, c_str_bytes, host_alloc_checked, host_pnstrdup,
};
use crate::ffi_guard;

use crate::r3_bm25_ffi::host_ops::{sift_bm25_host_float_shortest, sift_bm25_host_regex_compile};

#[inline]
pub(crate) fn u32_to_qkind(k: u32) -> QKind {
    match k {
        0 => QKind::Term,
        1 => QKind::Prefix,
        2 => QKind::Wildcard,
        3 => QKind::Regex,
        4 => QKind::Fuzzy,
        5 => QKind::Phrase,
        6 => QKind::All,
        7 => QKind::And,
        8 => QKind::Or,
        9 => QKind::Not,
        _ => QKind::Nothing,
    }
}

#[inline]
pub(crate) fn qkind_to_u32(k: QKind) -> u32 {
    k as u32
}

/// Widens a byte slice to `pg_wchar` (`u32`) matching PostgreSQL UTF-8 or SQL_ASCII rules.
pub(crate) fn bytes_to_pg_wchars(s: &[u8], utf8: bool) -> Vec<u32> {
    if !utf8 {
        return s.iter().map(|&b| u32::from(b)).collect();
    }
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        if s[i] < 0x80 {
            out.push(u32::from(s[i]));
            i += 1;
        } else if let Some((cp, clen)) = utf8_decode(&s[i..]) {
            out.push(cp);
            i += clen;
        } else {
            out.push(u32::from(s[i]));
            i += 1;
        }
    }
    out
}

/// First character byte length under UTF-8 or SQL_ASCII rules.
pub(crate) fn first_char_len(s: &[u8], utf8: bool) -> usize {
    if s.is_empty() {
        return 0;
    }
    if !utf8 || s[0] < 0x80 {
        return 1;
    }
    utf8_decode(s).map_or(1, |(_, clen)| clen)
}

/// Converts a C `SiftQNode` tree into an owned Rust `QNode`.
///
/// # Safety
/// `n` must point to a valid `SiftQNode` tree.
pub(crate) unsafe fn c_node_to_rust(n: *const SiftQNode) -> QNode {
    // SAFETY: caller guarantees valid `n`.
    let Some(c) = (unsafe { n.as_ref() }) else {
        return QNode::new(QKind::Nothing, 1);
    };
    let mut out = QNode::new(u32_to_qkind(c.kind), c.loc.max(0) as usize);
    out.boost = c.boost;
    out.fuzzy = c.fuzzy.clamp(0, 255) as u8;
    out.field = c.field;
    out.gram = c.gram;
    out.leafno = c.leafno;
    out.headlen = c.headlen.max(0) as usize;
    if c.textlen > 0 && !c.text.is_null() {
        // SAFETY: `c.text` holds `c.textlen` readable bytes.
        let bytes = unsafe { slice::from_raw_parts(c.text.cast::<u8>(), c.textlen as usize) };
        out.text = bytes.to_vec();
    }
    if !c.fieldname.is_null() {
        // SAFETY: `c.fieldname` is a valid NUL-terminated C string.
        let fb = unsafe { c_str_bytes(c.fieldname) };
        out.fieldname = Some(String::from_utf8_lossy(fb).into_owned());
    }
    if c.nterms > 0 && !c.terms.is_null() && !c.termlens.is_null() {
        let nt = c.nterms as usize;
        // SAFETY: `c.terms` and `c.termlens` hold `nt` valid elements.
        let tptrs = unsafe { slice::from_raw_parts(c.terms, nt) };
        // SAFETY: `c.termlens` holds `nt` valid lengths.
        let tlens = unsafe { slice::from_raw_parts(c.termlens, nt) };
        out.terms = Vec::with_capacity(nt);
        for i in 0..nt {
            if tlens[i] > 0 && !tptrs[i].is_null() {
                // SAFETY: `tptrs[i]` holds `tlens[i]` readable bytes.
                let tb = unsafe { slice::from_raw_parts(tptrs[i].cast::<u8>(), tlens[i] as usize) };
                out.terms.push(tb.to_vec());
            } else {
                out.terms.push(Vec::new());
            }
        }
        if !c.offs.is_null() {
            // SAFETY: `c.offs` holds `nt` valid offsets.
            let offs = unsafe { slice::from_raw_parts(c.offs, nt) };
            out.offs = Some(offs.iter().map(|&o| o.max(0) as u32).collect());
        }
    }
    if c.nchild > 0 && !c.child.is_null() {
        let nc = c.nchild as usize;
        // SAFETY: `c.child` holds `nc` valid child pointers.
        let kids = unsafe { slice::from_raw_parts(c.child, nc) };
        out.children = Vec::with_capacity(nc);
        for &kid in kids {
            // SAFETY: each child pointer is a valid `SiftQNode`.
            out.children.push(unsafe { c_node_to_rust(kid) });
        }
    }
    out
}

unsafe fn alloc_c_slice<T>(n: usize, zero: bool) -> Result<*mut T, SiftError> {
    // SAFETY: allocates `n` items of `T` in `CurrentMemoryContext`.
    Ok(
        unsafe { host_alloc_checked(ptr::null_mut(), n * core::mem::size_of::<T>(), zero)? }
            .cast::<T>(),
    )
}

unsafe fn query_lim_from_ptr(lim: *const SiftBm25Limits) -> sift_bm25::query::QueryLimits {
    // SAFETY: `lim` is null or a valid `SiftBm25Limits`.
    unsafe { lim.as_ref() }
        .copied()
        .unwrap_or_default()
        .to_query_limits()
}

/// Allocates a C `SiftQNode` tree in `CurrentMemoryContext` from a Rust `QNode`.
///
/// # Safety
/// Must be called with an active host `CurrentMemoryContext`.
unsafe fn rust_node_to_c(
    n: &QNode,
    analyzed: bool,
    utf8: bool,
    compiled_res: &mut Vec<(Vec<u8>, *mut c_void)>,
) -> Result<*mut SiftQNode, SiftError> {
    // SAFETY: allocates zeroed `SiftQNode` in `CurrentMemoryContext`.
    let raw =
        unsafe { host_alloc_checked(ptr::null_mut(), core::mem::size_of::<SiftQNode>(), true)? }
            .cast::<SiftQNode>();
    let text_ptr = if !n.text.is_empty()
        || matches!(
            n.kind,
            QKind::Term
                | QKind::Prefix
                | QKind::Wildcard
                | QKind::Regex
                | QKind::Fuzzy
                | QKind::Phrase
        ) {
        if n.terms.is_empty() {
            // SAFETY: allocates NUL-terminated copy in `CurrentMemoryContext`.
            unsafe { host_pnstrdup(&n.text)? }
        } else {
            ptr::null_mut()
        }
    } else {
        ptr::null_mut()
    };
    let fieldname_ptr = if let Some(ref fname) = n.fieldname {
        // SAFETY: allocates NUL-terminated copy in `CurrentMemoryContext`.
        unsafe { host_pnstrdup(fname.as_bytes())? }
    } else {
        ptr::null_mut()
    };

    let mut terms_ptr = ptr::null_mut();
    let mut termlens_ptr = ptr::null_mut();
    let mut offs_ptr = ptr::null_mut();
    if !n.terms.is_empty() {
        let nt = n.terms.len();
        // SAFETY: allocates `terms` and `termlens` arrays in `CurrentMemoryContext`.
        terms_ptr = unsafe { alloc_c_slice::<*mut c_char>(nt, false)? };
        // SAFETY: allocates `termlens` array in `CurrentMemoryContext`.
        termlens_ptr = unsafe { alloc_c_slice::<c_int>(nt, false)? };
        for (i, t) in n.terms.iter().enumerate() {
            // SAFETY: duplicates term bytes in `CurrentMemoryContext`.
            let tp = unsafe { host_pnstrdup(t)? };
            // SAFETY: `i < nt` within allocated arrays.
            unsafe {
                *terms_ptr.add(i) = tp;
                *termlens_ptr.add(i) = t.len() as c_int;
            }
        }
        if let Some(ref offs) = n.offs {
            // SAFETY: allocates `offs` array in `CurrentMemoryContext`.
            offs_ptr = unsafe { alloc_c_slice::<c_int>(nt, false)? };
            for (i, &o) in offs.iter().take(nt).enumerate() {
                // SAFETY: `i < nt` within allocated array.
                unsafe { *offs_ptr.add(i) = o as c_int };
            }
        }
    }

    let mut child_ptr = ptr::null_mut();
    if !n.children.is_empty() {
        let nc = n.children.len();
        // SAFETY: allocates child pointer array in `CurrentMemoryContext`.
        child_ptr = unsafe { alloc_c_slice::<*mut SiftQNode>(nc, false)? };
        for (i, ch) in n.children.iter().enumerate() {
            // SAFETY: recursively builds child in `CurrentMemoryContext`.
            let cp = unsafe { rust_node_to_c(ch, analyzed, utf8, compiled_res)? };
            // SAFETY: `i < nc` within allocated array.
            unsafe { *child_ptr.add(i) = cp };
        }
    }

    let mut headlen: c_int = 0;
    let mut tail_ptr = ptr::null_mut();
    let mut ntail: c_int = 0;
    if analyzed && n.kind == QKind::Fuzzy && !n.text.is_empty() {
        let hl = first_char_len(&n.text, utf8);
        let tw = bytes_to_pg_wchars(&n.text[hl..], utf8);
        headlen = hl as c_int;
        ntail = tw.len() as c_int;
        let alloc_n = tw.len() + 1;
        // SAFETY: allocates `tail` wchar array in `CurrentMemoryContext`.
        tail_ptr = unsafe {
            host_alloc_checked(ptr::null_mut(), alloc_n * core::mem::size_of::<u32>(), true)?
        }
        .cast::<u32>();
        if !tw.is_empty() {
            // SAFETY: `tail_ptr` has `tw.len() + 1` writable `u32`s.
            unsafe { ptr::copy_nonoverlapping(tw.as_ptr(), tail_ptr, tw.len()) };
        }
    }

    let mut re_ptr = ptr::null_mut();
    if analyzed && n.kind == QKind::Regex {
        if let Some(pos) = compiled_res.iter().position(|(pat, _)| pat == &n.text) {
            re_ptr = compiled_res[pos].1;
        } else {
            let mut nothing = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: compiles regex in `CurrentMemoryContext` without longjmp.
            let st = unsafe {
                sift_bm25_host_regex_compile(
                    text_ptr,
                    n.text.len() as c_int,
                    n.loc as c_int,
                    &mut re_ptr,
                    &mut nothing,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
    }

    // SAFETY: `raw` is a valid writable `SiftQNode` allocated above.
    unsafe {
        *raw = SiftQNode {
            kind: qkind_to_u32(n.kind),
            boost: n.boost,
            loc: n.loc as c_int,
            fuzzy: c_int::from(n.fuzzy),
            text: text_ptr,
            textlen: if text_ptr.is_null() {
                0
            } else {
                n.text.len() as c_int
            },
            nterms: n.terms.len() as c_int,
            terms: terms_ptr,
            termlens: termlens_ptr,
            offs: offs_ptr,
            nchild: n.children.len() as c_int,
            child: child_ptr,
            fieldname: fieldname_ptr,
            field: n.field,
            gram: n.gram,
            leafno: n.leafno,
            re: re_ptr,
            headlen,
            tail: tail_ptr,
            ntail,
        };
    }
    Ok(raw)
}

unsafe fn rust_query_to_c(
    q: &Query,
    utf8: bool,
    compiled_res: &mut Vec<(Vec<u8>, *mut c_void)>,
) -> Result<*mut SiftQuery, SiftError> {
    // SAFETY: allocates `SiftQuery` in `CurrentMemoryContext`.
    let cq =
        unsafe { host_alloc_checked(ptr::null_mut(), core::mem::size_of::<SiftQuery>(), true)? }
            .cast::<SiftQuery>();
    // SAFETY: builds root `SiftQNode` tree in `CurrentMemoryContext`.
    let root = unsafe { rust_node_to_c(&q.root, q.analyzed, utf8, compiled_res)? };
    // SAFETY: `cq` is writable.
    unsafe {
        *cq = SiftQuery {
            root,
            nleaves: q.nleaves as c_int,
            analyzed: q.analyzed,
            needs_recheck: q.needs_recheck,
        };
    }
    Ok(cq)
}

struct FfiAnalyzeHooks<'a> {
    an: &'a RsAnalyzer,
    lim: SiftBm25Limits,
    compiled_res: Vec<(Vec<u8>, *mut c_void)>,
}

impl AnalyzeHooks for FfiAnalyzeHooks<'_> {
    fn tokenize(&mut self, _a: &Analyzer, text: &[u8]) -> Result<Vec<Token>, SiftError> {
        self.an
            .check_fold_len(text.len() as c_int, &self.lim, false)?;
        self.an.scan_tokens_checked(text)
    }

    fn fold(&mut self, a: &Analyzer, text: &[u8]) -> Result<Vec<u8>, SiftError> {
        self.an
            .check_fold_len(text.len() as c_int, &self.lim, true)?;
        Ok(a.analyze_fold(text))
    }

    fn validate_regex(&mut self, pat: &[u8], loc: usize) -> Result<bool, SiftError> {
        let mut re_ptr: *mut c_void = ptr::null_mut();
        let mut nothing = false;
        // SAFETY: `pat` is NUL-terminated below in a temporary buffer; host callback never longjmps.
        let mut nul = Vec::with_capacity(pat.len() + 1);
        nul.extend_from_slice(pat);
        nul.push(0);
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `nul` is NUL-terminated with `pat.len()` bytes before NUL.
        let st = unsafe {
            sift_bm25_host_regex_compile(
                nul.as_ptr().cast::<c_char>(),
                pat.len() as c_int,
                loc as c_int,
                &mut re_ptr,
                &mut nothing,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        if nothing {
            return Ok(false);
        }
        self.compiled_res.push((pat.to_vec(), re_ptr));
        Ok(true)
    }
}

/// Parses a SiftQL query into a `CurrentMemoryContext`-allocated `SiftQuery` (`sift_query_parse`).
///
/// # Safety
/// `src` must hold `len` readable bytes; `out_q` must be writable.
pub unsafe extern "C" fn sift_rs_query_parse(
    src: *const c_char,
    len: c_int,
    lim: *const SiftBm25Limits,
    utf8: bool,
    out_q: *mut *mut SiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_q.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_query_parse: null output".to_owned(),
            });
        }
        // SAFETY: `lim` is null or valid.
        let qlim = unsafe { lim.as_ref() }
            .copied()
            .unwrap_or_default()
            .to_query_limits();
        // SAFETY: caller guarantees `src` holds `len` readable bytes.
        let bytes = unsafe { opt_slice(src.cast::<u8>(), len.max(0) as usize) };
        let q = parse_query_bytes_with_limits(bytes, 0, qlim, utf8)?;
        let mut res = Vec::new();
        // SAFETY: allocates C AST in `CurrentMemoryContext`.
        let cq = unsafe { rust_query_to_c(&q, utf8, &mut res)? };
        // SAFETY: `out_q` validated non-null above.
        unsafe { *out_q = cq };
        Ok(())
    })
}

/// Parses the OR of `n` queries (`sift_query_parse_any` backend).
///
/// # Safety
/// `srcs` and `lens` must hold `n` valid items; `out_q` must be writable.
pub unsafe extern "C" fn sift_rs_query_parse_any(
    srcs: *const *const c_char,
    lens: *const c_int,
    n: c_int,
    lim: *const SiftBm25Limits,
    utf8: bool,
    out_q: *mut *mut SiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_q.is_null() || srcs.is_null() || lens.is_null() || n <= 0 {
            return Err(SiftError::InvalidParam {
                msg: "sift_query_parse_any: invalid arguments".to_owned(),
            });
        }
        // SAFETY: `lim` is null or valid.
        let qlim = unsafe { query_lim_from_ptr(lim) };
        let nu = n as usize;
        // SAFETY: caller guarantees `srcs` and `lens` hold `nu` items.
        let src_slice = unsafe { slice::from_raw_parts(srcs, nu) };
        // SAFETY: caller guarantees `lens` holds `nu` items.
        let len_slice = unsafe { slice::from_raw_parts(lens, nu) };

        let mut total_bytes: u64 = 0;
        let mut total_leaves: usize = 0;
        let mut kids: Vec<QNode> = Vec::new();
        for i in 0..nu {
            let l = len_slice[i].max(0) as usize;
            total_bytes = total_bytes.saturating_add(l as u64);
            if total_bytes > qlim.query_any_bytes as u64 {
                return Err(SiftError::Limit {
                    msg: "sift query array is too long".to_owned(),
                    detail: format!(
                        "The queries have {total_bytes} bytes, the maximum is {}.",
                        qlim.query_any_bytes
                    ),
                    hint: "Search fewer terms or split the query.".to_owned(),
                });
            }
            // SAFETY: caller guarantees `src_slice[i]` holds `l` readable bytes.
            let bytes = unsafe { opt_slice(src_slice[i].cast::<u8>(), l) };
            let q = parse_query_bytes_with_limits(bytes, total_leaves, qlim, utf8)?;
            total_leaves = q.nleaves;
            if q.root.kind == QKind::Or && q.root.boost == 1.0 {
                let pf = q.root.fieldname;
                for mut ch in q.root.children {
                    if ch.fieldname.is_none() {
                        ch.fieldname = pf.clone();
                    }
                    kids.push(ch);
                }
            } else {
                kids.push(q.root);
            }
        }
        let root = if kids.len() == 1 {
            kids.remove(0)
        } else {
            let loc = kids.first().map_or(1, |k| k.loc);
            let mut or = QNode::new(QKind::Or, loc);
            or.children = kids;
            or
        };
        let combined = Query {
            root,
            nleaves: total_leaves,
            analyzed: false,
            needs_recheck: false,
        };
        let mut res = Vec::new();
        // SAFETY: allocates C AST in `CurrentMemoryContext`.
        let cq = unsafe { rust_query_to_c(&combined, utf8, &mut res)? };
        // SAFETY: `out_q` validated non-null above.
        unsafe { *out_q = cq };
        Ok(())
    })
}

/// Analyzes and normalizes a raw `SiftQuery` (`sift_query_analyze` backend).
///
/// # Safety
/// `raw`, `a`, and `out_q` must be valid pointers.
pub unsafe extern "C" fn sift_rs_query_analyze(
    raw: *const SiftQuery,
    a: *mut RsAnalyzer,
    lim: *const SiftBm25Limits,
    out_q: *mut *mut SiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid pointers.
        let (Some(raw_q), Some(an)) = (unsafe { raw.as_ref() }, unsafe { a.as_ref() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_query_analyze: null input".to_owned(),
            });
        };
        if out_q.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_query_analyze: null output".to_owned(),
            });
        }
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        let qlim = limits.to_query_limits();
        let rust_raw = Query {
            // SAFETY: `raw_q.root` is a valid C `SiftQNode` tree.
            root: unsafe { c_node_to_rust(raw_q.root) },
            nleaves: raw_q.nleaves.max(0) as usize,
            analyzed: raw_q.analyzed,
            needs_recheck: raw_q.needs_recheck,
        };
        let mut hooks = FfiAnalyzeHooks {
            an,
            lim: limits,
            compiled_res: Vec::new(),
        };
        let analyzed = analyze_query_with_hooks(&rust_raw, &an.inner, &qlim, &mut hooks)?;
        // SAFETY: allocates C AST in `CurrentMemoryContext`.
        let cq = unsafe { rust_query_to_c(&analyzed, an.inner.utf8(), &mut hooks.compiled_res)? };
        // SAFETY: `out_q` validated non-null above.
        unsafe { *out_q = cq };
        Ok(())
    })
}

/// Applies per-field weights in-place to a raw `SiftQuery` (`sift_query_weigh` backend).
///
/// # Safety
/// `raw` must be valid; `names` and `weights` must hold `nf` valid entries.
pub unsafe fn sift_rs_query_weigh(
    raw: *mut SiftQuery,
    nf: c_int,
    names: *const *const c_char,
    weights: *const f64,
    lim: *const SiftBm25Limits,
    utf8: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `raw`.
        let raw_q = unsafe { raw.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_query_weigh: null query".to_owned(),
        })?;
        if nf <= 0 || names.is_null() || weights.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_query_weigh: invalid field weights".to_owned(),
            });
        }
        // SAFETY: `lim` is null or valid.
        let qlim = unsafe { query_lim_from_ptr(lim) };
        let nfu = nf as usize;
        // SAFETY: caller guarantees `names` and `weights` hold `nfu` items.
        let name_ptrs = unsafe { slice::from_raw_parts(names, nfu) };
        // SAFETY: caller guarantees `weights` holds `nfu` items.
        let w_slice = unsafe { slice::from_raw_parts(weights, nfu) };
        let mut name_strs: Vec<String> = Vec::with_capacity(nfu);
        for &np in name_ptrs {
            // SAFETY: each name is a valid C string.
            let b = unsafe { c_str_bytes(np) };
            name_strs.push(String::from_utf8_lossy(b).into_owned());
        }
        let fw: Vec<(&str, f64)> = name_strs
            .iter()
            .zip(w_slice.iter().copied())
            .map(|(s, w)| (s.as_str(), w))
            .collect();
        let mut rust_raw = Query {
            // SAFETY: `raw_q.root` is a valid C `SiftQNode` tree.
            root: unsafe { c_node_to_rust(raw_q.root) },
            nleaves: raw_q.nleaves.max(0) as usize,
            analyzed: raw_q.analyzed,
            needs_recheck: raw_q.needs_recheck,
        };
        weigh_fields_checked(&mut rust_raw, &fw, &qlim)?;
        let mut res = Vec::new();
        // SAFETY: allocates updated C tree in `CurrentMemoryContext`.
        raw_q.root = unsafe { rust_node_to_c(&rust_raw.root, false, utf8, &mut res)? };
        raw_q.nleaves = rust_raw.nleaves as c_int;
        Ok(())
    })
}

/// Deparses a `SiftQuery` into a `CurrentMemoryContext`-allocated NUL-terminated string.
///
/// # Safety
/// `q` and `out_str` must be valid pointers.
pub unsafe extern "C" fn sift_rs_query_deparse(
    q: *const SiftQuery,
    utf8: bool,
    out_str: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `q`.
        let cq = unsafe { q.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_query_deparse: null query".to_owned(),
        })?;
        if out_str.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_query_deparse: null output".to_owned(),
            });
        }
        let rust_q = Query {
            // SAFETY: `cq.root` is a valid C `SiftQNode` tree.
            root: unsafe { c_node_to_rust(cq.root) },
            nleaves: cq.nleaves.max(0) as usize,
            analyzed: cq.analyzed,
            needs_recheck: cq.needs_recheck,
        };
        let bytes = deparse_query_with_fmt(&rust_q, utf8, |f| {
            let mut buf: [c_char; 32] = [0; 32];
            // SAFETY: `sift_bm25_host_float_shortest` writes a NUL-terminated string into `buf[32]`.
            unsafe { sift_bm25_host_float_shortest(f, buf.as_mut_ptr()) };
            // SAFETY: `buf` is NUL-terminated.
            let b = unsafe { c_str_bytes(buf.as_ptr()) };
            String::from_utf8_lossy(b).into_owned()
        });
        // SAFETY: duplicates into `CurrentMemoryContext`.
        let ptr = unsafe { host_pnstrdup(&bytes)? };
        // SAFETY: `out_str` validated non-null above.
        unsafe { *out_str = ptr };
        Ok(())
    })
}
