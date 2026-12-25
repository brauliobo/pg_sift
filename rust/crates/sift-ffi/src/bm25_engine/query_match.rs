//! C-ABI FFI exports for SiftQL term matchers and exact document evaluation (`src/bm25/query/match.c`),
//! backed by `sift_bm25::query::match_doc`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::slice;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::analyze::{SIFT_TERM_TAIL, term_encode_field_lim};
use sift_bm25::query::{
    QKind, fuzzy_dead_prefix, lev_within_u32, prefix_of_hashed_bytes, wild_match,
};
use sift_bm25::{
    SIFT_FIELD_BASE, SIFT_FIELD_SEP, SIFT_MAX_DL, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES,
    SIFT_MAX_TF, SIFT_PREFIX_SEP,
};
use sift_host::SiftError;

use crate::bm25_engine::analyze::RsAnalyzer;
use crate::bm25_engine::query::{bytes_to_pg_wchars, u32_to_qkind};
use crate::bm25_engine::{SiftBm25Limits, SiftQNode, SiftQuery};
use crate::ffi_guard;

use crate::r3_bm25_ffi::host_ops::sift_bm25_host_regex_exec;

fn leaf_match_inner(leaf: &SiftQNode, term: &[u8], utf8: bool) -> Result<bool, SiftError> {
    // SAFETY: `leaf.text` holds `leaf.textlen` readable bytes.
    let ltext = unsafe { opt_slice(leaf.text.cast::<u8>(), leaf.textlen.max(0) as usize) };
    match u32_to_qkind(leaf.kind) {
        QKind::Term => Ok(term == ltext),
        QKind::Prefix => Ok(term.starts_with(ltext) || prefix_of_hashed_bytes(ltext, term)),
        QKind::Wildcard => Ok(wild_match(ltext, term)),
        QKind::Regex => {
            let mut matched = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `leaf.re` is a valid compiled host `regex_t`; `term` has `term.len()` bytes.
            let st = unsafe {
                sift_bm25_host_regex_exec(
                    leaf.re,
                    term.as_ptr().cast::<c_char>(),
                    term.len() as c_int,
                    &mut matched,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
            Ok(matched)
        }
        QKind::Fuzzy => {
            let hl = leaf.headlen.max(0) as usize;
            let k = leaf.fuzzy.max(0) as usize;
            if ltext.len().abs_diff(term.len()) > 4 * k
                || term.len() < hl
                || hl > ltext.len()
                || term[..hl] != ltext[..hl]
            {
                return Ok(false);
            }
            // SAFETY: `leaf.tail` holds `leaf.ntail` `pg_wchar`s.
            let qw = unsafe { opt_slice(leaf.tail, leaf.ntail.max(0) as usize) };
            let tw = bytes_to_pg_wchars(&term[hl..], utf8);
            Ok(lev_within_u32(qw, &tw, k))
        }
        _ => Err(SiftError::Invariant {
            msg: format!("sift: query node kind {} has no term matcher", leaf.kind),
        }),
    }
}

/// Evaluates whether an analyzed leaf matches `term[0..len]` (`sift_query_leaf_match` backend).
///
/// # Safety
/// `leaf` and `out_match` must be valid; `term` must hold `len` readable bytes.
pub unsafe extern "C" fn sift_rs_query_leaf_match(
    leaf: *const SiftQNode,
    term: *const c_char,
    len: c_int,
    utf8: bool,
    out_match: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `leaf`.
        let node = unsafe { leaf.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_query_leaf_match: null leaf".to_owned(),
        })?;
        // SAFETY: caller guarantees `term` holds `len` readable bytes.
        let bytes = unsafe { opt_slice(term.cast::<u8>(), len.max(0) as usize) };
        let m = leaf_match_inner(node, bytes, utf8)?;
        if !out_match.is_null() {
            // SAFETY: caller guarantees `out_match` is writable.
            unsafe { *out_match = m };
        }
        Ok(())
    })
}

/// Returns bytes of the shortest prefix of `term` that no extension can match (`sift_query_leaf_dead_prefix`).
///
/// # Safety
/// `leaf` must be valid; `term` must hold `len` readable bytes.
pub unsafe extern "C" fn sift_rs_query_leaf_dead_prefix(
    leaf: *const SiftQNode,
    term: *const c_char,
    len: c_int,
    utf8: bool,
) -> c_int {
    // SAFETY: caller guarantees valid `leaf`.
    let Some(node) = (unsafe { leaf.as_ref() }) else {
        return 0;
    };
    if u32_to_qkind(node.kind) != QKind::Fuzzy || len <= 0 || term.is_null() {
        return 0;
    }
    let hl = node.headlen.max(0) as usize;
    let head = if hl == 0 || node.text.is_null() || hl > node.textlen.max(0) as usize {
        &[][..]
    } else {
        // SAFETY: `node.text` holds `hl <= node.textlen` readable bytes.
        unsafe { slice::from_raw_parts(node.text.cast::<u8>(), hl) }
    };
    // SAFETY: `node.tail` holds `node.ntail` `pg_wchar`s.
    let qw = unsafe { opt_slice(node.tail, node.ntail.max(0) as usize) };
    // SAFETY: caller guarantees `term` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(term.cast::<u8>(), len as usize) };
    fuzzy_dead_prefix(head, qw, node.fuzzy.max(0) as usize, bytes, utf8) as c_int
}

// ============================================================================
// Document evaluation (`SiftDoc`)
// ============================================================================

struct DocTok {
    term: Vec<u8>,
    pos: u32,
    sec: u8,
}

/// Heap-allocated document view behind opaque `SiftDoc*`, dropped via `MemoryContextCallback`.
#[derive(Debug)]
pub struct RsDoc {
    utf8: bool,
    toks: Vec<DocTok>,
    grouped: Option<HashMap<Vec<u8>, Vec<usize>>>,
    field_dl_cache: [i32; SIFT_MAX_FIELDS],
}

impl core::fmt::Debug for DocTok {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DocTok")
            .field("len", &self.term.len())
            .field("pos", &self.pos)
            .field("sec", &self.sec)
            .finish()
    }
}

impl RsDoc {
    fn open(an: &RsAnalyzer, text: &[u8], lim: SiftBm25Limits) -> Result<Self, SiftError> {
        an.check_fold_len(text.len() as c_int, &lim, false)?;
        let raw_toks = an.scan_tokens_checked(text)?;
        let nfields = usize::from(an.c_cfg.nfields);
        let mut sep = if nfields > 0 && text.contains(&SIFT_FIELD_SEP) {
            text.iter().position(|&b| b == SIFT_FIELD_SEP)
        } else {
            None
        };
        let mut cur_sec = 0usize;
        let mut toks = Vec::with_capacity(raw_toks.len());
        for t in raw_toks {
            while let Some(sp) = sep {
                if sp >= t.start {
                    break;
                }
                cur_sec += 1;
                sep = text[sp + 1..]
                    .iter()
                    .position(|&b| b == SIFT_FIELD_SEP)
                    .map(|d| sp + 1 + d);
            }
            toks.push(DocTok {
                term: t.term,
                pos: t.pos,
                sec: cur_sec.min(usize::from(u8::MAX)) as u8,
            });
        }
        Ok(Self {
            utf8: an.inner.utf8(),
            toks,
            grouped: None,
            field_dl_cache: [0; SIFT_MAX_FIELDS],
        })
    }

    fn ensure_grouped(&mut self) {
        if self.grouped.is_some() {
            return;
        }
        let mut map: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
        for (i, t) in self.toks.iter().enumerate() {
            map.entry(t.term.clone()).or_default().push(i);
        }
        self.grouped = Some(map);
    }

    fn leaf_match_word(
        &self,
        leaf: &SiftQNode,
        word: &[u8],
        max_term_bytes: usize,
    ) -> Result<bool, SiftError> {
        if leaf.field > 0
            && u32_to_qkind(leaf.kind) != QKind::Term
            && 1 + word.len() > max_term_bytes
        {
            let enc = term_encode_field_lim(leaf.field, word, self.utf8, max_term_bytes);
            return leaf_match_inner(leaf, &enc[1..], self.utf8);
        }
        leaf_match_inner(leaf, word, self.utf8)
    }

    fn eval_phrase(&mut self, n: &SiftQNode) -> bool {
        if n.nterms <= 0 || n.terms.is_null() || n.termlens.is_null() {
            return false;
        }
        let nt = n.nterms as usize;
        // SAFETY: `n.terms` and `n.termlens` hold `nt` items.
        let tptrs = unsafe { slice::from_raw_parts(n.terms, nt) };
        // SAFETY: `n.termlens` holds `nt` items.
        let tlens = unsafe { slice::from_raw_parts(n.termlens, nt) };
        let offs = if n.offs.is_null() {
            None
        } else {
            // SAFETY: `n.offs` holds `nt` items.
            Some(unsafe { slice::from_raw_parts(n.offs, nt) })
        };
        let term_at = |i: usize| -> &[u8] {
            {
                // SAFETY: `tptrs[i]` holds `tlens[i]` readable bytes.
                unsafe { opt_slice(tptrs[i].cast::<u8>(), tlens[i].max(0) as usize) }
            }
        };
        let off_at = |i: usize| -> u32 { offs.map_or(i as u32, |o| o[i].max(0) as u32) };

        self.ensure_grouped();
        let Some(ref map) = self.grouped else {
            return false;
        };
        let mut lists: Vec<&[usize]> = Vec::with_capacity(nt);
        let mut anchor = 0usize;
        for i in 0..nt {
            let Some(v) = map.get(term_at(i)) else {
                return false;
            };
            if i == 0 || v.len() < lists[anchor].len() {
                anchor = i;
            }
            lists.push(v);
        }
        let anchor_off = off_at(anchor);
        for &tok_idx in lists[anchor] {
            if n.field > 0 && self.toks[tok_idx].sec + 1 != n.field {
                continue;
            }
            let pos = self.toks[tok_idx].pos;
            if pos < anchor_off {
                continue;
            }
            let start_pos = pos - anchor_off;
            let mut ok = true;
            for (i, list_i) in lists.iter().enumerate() {
                if i == anchor {
                    continue;
                }
                let want = start_pos + off_at(i);
                let found = list_i
                    .binary_search_by_key(&want, |&ti| self.toks[ti].pos)
                    .ok()
                    .is_some_and(|k| {
                        let ti = list_i[k];
                        n.field == 0 || self.toks[ti].sec + 1 == n.field
                    });
                if !found {
                    ok = false;
                    break;
                }
            }
            if ok {
                return true;
            }
        }
        false
    }

    fn eval_node(&mut self, n: &SiftQNode, max_term_bytes: usize) -> Result<bool, SiftError> {
        let kind = u32_to_qkind(n.kind);
        if n.field > 0 && kind != QKind::Phrase {
            for t in &self.toks {
                if t.sec + 1 != n.field {
                    continue;
                }
                if self.leaf_match_word(n, &t.term, max_term_bytes)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        match kind {
            QKind::And => {
                for i in 0..n.nchild.max(0) as usize {
                    // SAFETY: `n.child` holds `n.nchild` valid pointers.
                    let ch = unsafe { &*(*n.child.add(i)) };
                    if !self.eval_node(ch, max_term_bytes)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            QKind::Or => {
                for i in 0..n.nchild.max(0) as usize {
                    // SAFETY: `n.child` holds `n.nchild` valid pointers.
                    let ch = unsafe { &*(*n.child.add(i)) };
                    if self.eval_node(ch, max_term_bytes)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            QKind::Not => {
                if n.nchild > 0 && !n.child.is_null() {
                    // SAFETY: `n.child[0]` is a valid `SiftQNode`.
                    let ch = unsafe { &*(*n.child) };
                    return Ok(!self.eval_node(ch, max_term_bytes)?);
                }
                Ok(true)
            }
            QKind::Nothing => Ok(false),
            QKind::All => Ok(true),
            QKind::Term => {
                self.ensure_grouped();
                // SAFETY: `n.text` holds `n.textlen` readable bytes.
                let ltext = unsafe { opt_slice(n.text.cast::<u8>(), n.textlen.max(0) as usize) };
                Ok(self.grouped.as_ref().is_some_and(|m| m.contains_key(ltext)))
            }
            QKind::Phrase => Ok(self.eval_phrase(n)),
            _ => {
                self.ensure_grouped();
                let utf8 = self.utf8;
                if let Some(ref map) = self.grouped {
                    for w in map.keys() {
                        if leaf_match_inner(n, w, utf8)? {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            }
        }
    }

    fn has_phrase(n: &SiftQNode) -> bool {
        if u32_to_qkind(n.kind) == QKind::Phrase {
            return true;
        }
        for i in 0..n.nchild.max(0) as usize {
            // SAFETY: `n.child` holds `n.nchild` valid pointers.
            let ch = unsafe { &*(*n.child.add(i)) };
            if Self::has_phrase(ch) {
                return true;
            }
        }
        false
    }

    fn recheck(&mut self, q: &SiftQuery, max_term_bytes: usize) -> Result<bool, SiftError> {
        if !q.needs_recheck || q.root.is_null() {
            return Ok(true);
        }
        // SAFETY: `q.root` is non-null and valid.
        let r = unsafe { &*q.root };
        if u32_to_qkind(r.kind) != QKind::And {
            return self.eval_node(r, max_term_bytes);
        }
        for i in 0..r.nchild.max(0) as usize {
            // SAFETY: `r.child` holds `r.nchild` valid pointers.
            let ch = unsafe { &*(*r.child.add(i)) };
            if Self::has_phrase(ch) && !self.eval_node(ch, max_term_bytes)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Opens a `RsDoc` for repeated recheck/TF queries (ownership registered on `CurrentMemoryContext`).
///
/// # Safety
/// `a` and `out_doc` must be valid; `text` must hold `len` readable bytes.
pub unsafe extern "C" fn sift_rs_doc_open(
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    lim: *const SiftBm25Limits,
    out_doc: *mut *mut RsDoc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `a`.
        let an = unsafe { a.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_doc_open: null analyzer".to_owned(),
        })?;
        if out_doc.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_doc_open: null output".to_owned(),
            });
        }
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        // SAFETY: caller guarantees `text` holds `len` readable bytes.
        let src = unsafe { opt_slice(text.cast::<u8>(), len.max(0) as usize) };
        let doc = RsDoc::open(an, src, limits)?;
        // SAFETY: `out_doc` validated non-null above.
        unsafe { *out_doc = Box::into_raw(Box::new(doc)) };
        Ok(())
    })
}

/// Drops a `RsDoc` when its owning `CurrentMemoryContext` resets or deletes.
///
/// # Safety
/// `d` must be null or a pointer returned by `sift_rs_doc_open` not yet dropped.
pub unsafe extern "C" fn sift_rs_doc_drop(d: *mut c_void) {
    if !d.is_null() {
        // SAFETY: `d` was allocated by `Box::into_raw` in `sift_rs_doc_open`.
        let _ = unsafe { Box::from_raw(d.cast::<RsDoc>()) };
    }
}

/// Returns the total token count of `d` (`sift_doc_ntokens`).
///
/// # Safety
/// `d` must be null or a valid `RsDoc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doc_ntokens(d: *const RsDoc) -> c_int {
    // SAFETY: caller guarantees valid `d`.
    unsafe { d.as_ref() }.map_or(0, |doc| doc.toks.len() as c_int)
}

/// Returns the index-equivalent document length of 1-based `field` (`sift_doc_field_dl`).
///
/// # Safety
/// `d` must be null or a valid `RsDoc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doc_field_dl(d: *mut RsDoc, field: c_int) -> c_int {
    // SAFETY: caller guarantees valid `d`.
    let Some(doc) = (unsafe { d.as_mut() }) else {
        return 0;
    };
    if field >= 1 && (field as usize) <= SIFT_MAX_FIELDS {
        let cached = doc.field_dl_cache[(field - 1) as usize];
        if cached > 0 {
            return cached - 1;
        }
    }
    let mut counts: HashMap<&[u8], usize> = HashMap::new();
    for t in &doc.toks {
        if i32::from(t.sec) + 1 == field {
            *counts.entry(t.term.as_slice()).or_insert(0) += 1;
        }
    }
    let dl = counts
        .values()
        .map(|&c| c.min(usize::from(SIFT_MAX_TF)))
        .sum::<usize>()
        .min(usize::from(SIFT_MAX_DL)) as c_int;
    if field >= 1 && (field as usize) <= SIFT_MAX_FIELDS {
        doc.field_dl_cache[(field - 1) as usize] = dl + 1;
    }
    dl
}

/// Returns exact occurrence count of an index term (including field/prefix terms) in `d`.
///
/// # Safety
/// `d` must be null or a valid `RsDoc`; `term` must hold `len` readable bytes.
pub unsafe extern "C" fn sift_rs_doc_term_tf(
    d: *mut RsDoc,
    term: *const c_char,
    len: c_int,
    max_term_bytes: c_int,
) -> c_int {
    // SAFETY: caller guarantees valid `d`.
    let Some(doc) = (unsafe { d.as_mut() }) else {
        return 0;
    };
    if len <= 0 || term.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `term` holds `len` readable bytes.
    let mut bytes = unsafe { slice::from_raw_parts(term.cast::<u8>(), len as usize) };
    let mut field = 0u8;
    if bytes[0] >= SIFT_FIELD_BASE && usize::from(bytes[0] - SIFT_FIELD_BASE) < SIFT_MAX_FIELDS {
        field = bytes[0] - SIFT_FIELD_BASE + 1;
        bytes = &bytes[1..];
    }
    if bytes.first() == Some(&SIFT_PREFIX_SEP) {
        let pfx = &bytes[1..];
        return doc
            .toks
            .iter()
            .filter(|t| (field == 0 || t.sec + 1 == field) && t.term.starts_with(pfx))
            .count() as c_int;
    }
    doc.ensure_grouped();
    let Some(ref map) = doc.grouped else {
        return 0;
    };
    if field == 0 {
        return map.get(bytes).map_or(0, |v| v.len() as c_int);
    }
    if let Some(indices) = map.get(bytes) {
        return indices
            .iter()
            .filter(|&&ti| doc.toks[ti].sec + 1 == field)
            .count() as c_int;
    }
    // Fallback for hashed overlong field term (`doc_find_field` in `match.c`).
    if bytes.len() >= SIFT_TERM_TAIL
        && &bytes[bytes.len() - SIFT_TERM_TAIL..bytes.len() - SIFT_TERM_TAIL + 3] == b"\xEF\xBF\xBF"
    {
        let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
        for (word, indices) in map {
            if 1 + word.len() > lim {
                let enc = term_encode_field_lim(field, word, doc.utf8, lim);
                if enc.len() == 1 + bytes.len() && &enc[1..] == bytes {
                    return indices
                        .iter()
                        .filter(|&&ti| doc.toks[ti].sec + 1 == field)
                        .count() as c_int;
                }
            }
        }
    }
    0
}

/// Returns maximum TF of any single term matched by expansion `leaf` in `d` (`sift_doc_leaf_tf`).
///
/// # Safety
/// `d`, `leaf`, and `out_tf` must be valid pointers.
pub unsafe extern "C" fn sift_rs_doc_leaf_tf(
    d: *mut RsDoc,
    leaf: *const SiftQNode,
    max_term_bytes: c_int,
    out_tf: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `d` and `leaf`.
        let (Some(doc), Some(node)) = (unsafe { d.as_mut() }, unsafe { leaf.as_ref() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_doc_leaf_tf: null argument".to_owned(),
            });
        };
        let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
        doc.ensure_grouped();
        let mut best = 0usize;
        let utf8 = doc.utf8;
        if let Some(ref map) = doc.grouped {
            for (word, indices) in map {
                let matched = if node.field > 0
                    && u32_to_qkind(node.kind) != QKind::Term
                    && 1 + word.len() > lim
                {
                    let enc = term_encode_field_lim(node.field, word, utf8, lim);
                    leaf_match_inner(node, &enc[1..], utf8)?
                } else {
                    leaf_match_inner(node, word, utf8)?
                };
                if !matched {
                    continue;
                }
                let n = if node.field == 0 {
                    indices.len()
                } else {
                    indices
                        .iter()
                        .filter(|&&ti| doc.toks[ti].sec + 1 == node.field)
                        .count()
                };
                if n > best {
                    best = n;
                }
            }
        }
        if !out_tf.is_null() {
            // SAFETY: caller guarantees `out_tf` is writable.
            unsafe { *out_tf = best as c_int };
        }
        Ok(())
    })
}

unsafe fn run_doc_bool<T>(
    d: *mut RsDoc,
    arg: *const T,
    max_term_bytes: c_int,
    out_match: *mut bool,
    err: *mut SiftErrBuf,
    fn_name: &'static str,
    f: impl FnOnce(&mut RsDoc, &T, usize) -> Result<bool, SiftError>,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `d` and `arg`.
        let (Some(doc), Some(val)) = (unsafe { d.as_mut() }, unsafe { arg.as_ref() }) else {
            return Err(SiftError::InvalidParam {
                msg: format!("{fn_name}: null argument"),
            });
        };
        let lim = (max_term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES);
        let m = f(doc, val, lim)?;
        if !out_match.is_null() {
            // SAFETY: caller guarantees `out_match` is writable.
            unsafe { *out_match = m };
        }
        Ok(())
    })
}

/// Evaluates a single `SiftQNode` against `d` (`sift_doc_match` backend).
///
/// # Safety
/// `d`, `n`, and `out_match` must be valid pointers.
pub unsafe extern "C" fn sift_rs_doc_match(
    d: *mut RsDoc,
    n: *const SiftQNode,
    max_term_bytes: c_int,
    out_match: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarding caller contract to `run_doc_bool`.
    unsafe {
        run_doc_bool(
            d,
            n,
            max_term_bytes,
            out_match,
            err,
            "sift_doc_match",
            |doc, node, lim| doc.eval_node(node, lim),
        )
    }
}

/// Rechecks relaxed phrase subtrees of `q` against `d` (`sift_doc_recheck` backend).
///
/// # Safety
/// `q`, `d`, and `out_match` must be valid pointers.
pub unsafe extern "C" fn sift_rs_doc_recheck(
    q: *const SiftQuery,
    d: *mut RsDoc,
    max_term_bytes: c_int,
    out_match: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarding caller contract to `run_doc_bool`.
    unsafe {
        run_doc_bool(
            d,
            q,
            max_term_bytes,
            out_match,
            err,
            "sift_doc_recheck",
            |doc, cq, lim| doc.recheck(cq, lim),
        )
    }
}

/// Evaluates analyzed query `q` directly against raw `text[0..len]` (`sift_query_match_doc`).
///
/// # Safety
/// `q`, `a`, and `out_match` must be valid; `text` must hold `len` readable bytes.
pub unsafe extern "C" fn sift_rs_query_match_doc(
    q: *const SiftQuery,
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    lim: *const SiftBm25Limits,
    out_match: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `q` and `a`.
        let (Some(cq), Some(an)) = (unsafe { q.as_ref() }, unsafe { a.as_ref() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_query_match_doc: null argument".to_owned(),
            });
        };
        if cq.root.is_null() {
            if !out_match.is_null() {
                // SAFETY: caller guarantees `out_match` is writable.
                unsafe { *out_match = false };
            }
            return Ok(());
        }
        // SAFETY: `cq.root` is valid.
        let root = unsafe { &*cq.root };
        if u32_to_qkind(root.kind) == QKind::Nothing {
            if !out_match.is_null() {
                // SAFETY: caller guarantees `out_match` is writable.
                unsafe { *out_match = false };
            }
            return Ok(());
        }
        // SAFETY: `lim` is null or valid.
        let limits = unsafe { lim.as_ref() }.copied().unwrap_or_default();
        // SAFETY: caller guarantees `text` holds `len` readable bytes.
        let src = unsafe { opt_slice(text.cast::<u8>(), len.max(0) as usize) };
        let mut doc = RsDoc::open(an, src, limits)?;
        let m = doc.eval_node(
            root,
            (limits.term_bytes.max(1) as usize).min(SIFT_MAX_TERM_BYTES),
        )?;
        if !out_match.is_null() {
            // SAFETY: caller guarantees `out_match` is writable.
            unsafe { *out_match = m };
        }
        Ok(())
    })
}
