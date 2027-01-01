use crate::analyze::RsAnalyzer;
use crate::dispatch::{compile_regex, float_shortest};
use crate::guard::opt_slice;
use crate::host::check_stack_err;
use crate::{SiftBm25Limits, SiftQNode, SiftQuery, c_str_bytes, host_alloc_checked, host_pnstrdup};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::analyze::{Analyzer, Token};
use sift_bm25::query::{
    AnalyzeHooks, QKind, QNode, Query, analyze_query_with_hooks, code_points, deparse_query_with_fmt, first_char_len,
    parse_query_bytes_with_limits, weigh_fields_checked,
};
use sift_host::SiftError;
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
#[cfg(feature = "host-pg")]
impl SiftQuery {
    pub(crate) unsafe fn root_mut(&mut self) -> &mut SiftQNode {
        unsafe { &mut *self.root }
    }
}
impl SiftQNode {
    pub(crate) unsafe fn children(&self) -> impl Iterator<Item = &Self> {
        unsafe { opt_slice(self.child, self.nchild.max(0) as usize).iter().map(|&p| &*p) }
    }
    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn children_mut(&mut self) -> impl Iterator<Item = &mut Self> {
        unsafe { opt_slice(self.child, self.nchild.max(0) as usize).iter().map(|&p| &mut *p) }
    }
    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn phrase_terms(&self) -> impl Iterator<Item = &[u8]> {
        let count = self.nterms.max(0) as usize;
        unsafe {
            opt_slice(self.terms, count)
                .iter()
                .zip(opt_slice(self.termlens, count))
                .map(|(&term, &len)| opt_slice(term.cast(), len.max(0) as usize))
        }
    }
}
pub(crate) unsafe fn c_node_to_rust(n: *const SiftQNode) -> Result<QNode, SiftError> {
    unsafe {
        let Some(c) = n.as_ref() else {
            return Ok(QNode::new(QKind::Nothing, 1));
        };
        let mut out = QNode::new(u32_to_qkind(c.kind), c.loc.max(0) as usize);
        out.boost = c.boost;
        out.fuzzy = c.fuzzy.clamp(0, 255) as u8;
        out.field = c.field;
        out.gram = c.gram;
        out.leafno = c.leafno;
        out.headlen = c.headlen.max(0) as usize;
        if c.textlen > 0 && !c.text.is_null() {
            let bytes = opt_slice(c.text.cast::<u8>(), c.textlen.max(0) as usize);
            out.text = bytes.to_vec();
        }
        if !c.fieldname.is_null() {
            let fb = c_str_bytes(c.fieldname);
            out.fieldname = Some(String::from_utf8_lossy(fb).into_owned());
        }
        if c.nterms > 0 && !c.terms.is_null() && !c.termlens.is_null() {
            let nt = c.nterms as usize;
            let (tptrs, tlens) = (opt_slice(c.terms, nt), opt_slice(c.termlens, nt));
            out.terms = Vec::with_capacity(nt);
            for i in 0..nt {
                if tlens[i] > 0 && !tptrs[i].is_null() {
                    let tb = opt_slice(tptrs[i].cast::<u8>(), tlens[i].max(0) as usize);
                    out.terms.push(tb.to_vec());
                } else {
                    out.terms.push(Vec::new());
                }
            }
            if !c.offs.is_null() {
                let offs = opt_slice(c.offs, nt);
                out.offs = Some(offs.iter().map(|&o| o.max(0) as u32).collect());
            }
        }
        if c.nchild > 0 && !c.child.is_null() {
            check_stack_err()?;
            let nc = c.nchild as usize;
            let kids = opt_slice(c.child, nc);
            out.children = Vec::with_capacity(nc);
            for &kid in kids {
                out.children.push(c_node_to_rust(kid)?);
            }
        }
        Ok(out)
    }
}
fn alloc_c_slice<T>(n: usize, zero: bool) -> Result<*mut T, SiftError> {
    Ok(unsafe { host_alloc_checked(None, n * core::mem::size_of::<T>(), zero)? }.cast::<T>())
}
fn query_lim_from_ptr(lim: Option<&SiftBm25Limits>) -> sift_bm25::query::QueryLimits {
    lim.copied().unwrap_or_default().to_query_limits()
}
unsafe fn rust_node_to_c(
    n: &QNode,
    analyzed: bool,
    utf8: bool,
    compiled_res: &mut Vec<(Vec<u8>, *mut c_void)>,
) -> Result<*mut SiftQNode, SiftError> {
    unsafe {
        let raw = host_alloc_checked(None, core::mem::size_of::<SiftQNode>(), true)?.cast::<SiftQNode>();
        let text_ptr = if !n.text.is_empty()
            || matches!(
                n.kind,
                QKind::Term | QKind::Prefix | QKind::Wildcard | QKind::Regex | QKind::Fuzzy | QKind::Phrase
            ) {
            if n.terms.is_empty() { host_pnstrdup(&n.text)? } else { ptr::null_mut() }
        } else {
            ptr::null_mut()
        };
        let fieldname_ptr =
            if let Some(ref fname) = n.fieldname { host_pnstrdup(fname.as_bytes())? } else { ptr::null_mut() };
        let mut terms_ptr = ptr::null_mut();
        let mut termlens_ptr = ptr::null_mut();
        let mut offs_ptr = ptr::null_mut();
        if !n.terms.is_empty() {
            let nt = n.terms.len();
            terms_ptr = alloc_c_slice::<*mut c_char>(nt, false)?;
            termlens_ptr = alloc_c_slice::<c_int>(nt, false)?;
            for (i, t) in n.terms.iter().enumerate() {
                let tp = host_pnstrdup(t)?;
                *terms_ptr.add(i) = tp;
                *termlens_ptr.add(i) = t.len() as i32;
            }
            if let Some(ref offs) = n.offs {
                offs_ptr = alloc_c_slice::<c_int>(nt, false)?;
                for (i, &o) in offs.iter().take(nt).enumerate() {
                    *offs_ptr.add(i) = o as i32;
                }
            }
        }
        let mut child_ptr = ptr::null_mut();
        if !n.children.is_empty() {
            check_stack_err()?;
            let nc = n.children.len();
            child_ptr = alloc_c_slice::<*mut SiftQNode>(nc, false)?;
            for (i, ch) in n.children.iter().enumerate() {
                let cp = rust_node_to_c(ch, analyzed, utf8, compiled_res)?;
                *child_ptr.add(i) = cp;
            }
        }
        let mut headlen: c_int = 0;
        let mut tail_ptr = ptr::null_mut();
        let mut ntail: c_int = 0;
        if analyzed && n.kind == QKind::Fuzzy && !n.text.is_empty() {
            let hl = first_char_len(&n.text, utf8);
            let tw = code_points(&n.text[hl..], utf8);
            headlen = hl as i32;
            ntail = tw.len() as i32;
            let alloc_n = tw.len() + 1;
            tail_ptr = host_alloc_checked(None, alloc_n * core::mem::size_of::<u32>(), true)?.cast::<u32>();
            sift_pg_base::guard::write_slice(tail_ptr, tw.as_ref());
        }
        let mut re_ptr = ptr::null_mut();
        if analyzed && n.kind == QKind::Regex {
            if let Some(pos) = compiled_res.iter().position(|(pat, _)| pat == &n.text) {
                re_ptr = compiled_res[pos].1;
            } else {
                re_ptr = compile_regex(&n.text, n.loc as i32)?.map_or(ptr::null_mut(), |re| re.cast());
            }
        }
        *raw = SiftQNode {
            kind: qkind_to_u32(n.kind),
            boost: n.boost,
            loc: n.loc as i32,
            fuzzy: c_int::from(n.fuzzy),
            text: text_ptr,
            textlen: if text_ptr.is_null() { 0 } else { n.text.len() as i32 },
            nterms: n.terms.len() as i32,
            terms: terms_ptr,
            termlens: termlens_ptr,
            offs: offs_ptr,
            nchild: n.children.len() as i32,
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
        Ok(raw)
    }
}
unsafe fn rust_query_to_c(
    q: &Query,
    utf8: bool,
    compiled_res: &mut Vec<(Vec<u8>, *mut c_void)>,
) -> Result<*mut SiftQuery, SiftError> {
    unsafe {
        let cq = host_alloc_checked(None, core::mem::size_of::<SiftQuery>(), true)?.cast::<SiftQuery>();
        let root = rust_node_to_c(&q.root, q.analyzed, utf8, compiled_res)?;
        *cq = SiftQuery { root, nleaves: q.nleaves as i32, analyzed: q.analyzed, needs_recheck: q.needs_recheck };
        Ok(cq)
    }
}
struct FfiAnalyzeHooks<'a> {
    an: &'a RsAnalyzer,
    compiled_res: Vec<(Vec<u8>, *mut c_void)>,
}
impl AnalyzeHooks for FfiAnalyzeHooks<'_> {
    fn tokenize(&mut self, _a: &Analyzer, text: &[u8]) -> Result<Vec<Token>, SiftError> {
        self.an.tokens(text)
    }
    fn fold(&mut self, _a: &Analyzer, text: &[u8]) -> Result<Vec<u8>, SiftError> {
        self.an.fold(text)
    }
    fn validate_regex(&mut self, pat: &[u8], loc: usize) -> Result<bool, SiftError> {
        let Some(re) = (unsafe { compile_regex(pat, loc as i32)? }) else { return Ok(false) };
        self.compiled_res.push((pat.to_vec(), re.cast()));
        Ok(true)
    }
}
pub unsafe fn sift_rs_query_parse(
    src: *const c_char,
    len: c_int,
    lim: *const SiftBm25Limits,
    utf8: bool,
    out_q: &mut *mut SiftQuery,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let qlim = lim.as_ref().copied().unwrap_or_default().to_query_limits();
        let bytes = opt_slice(src.cast::<u8>(), len.max(0) as usize);
        let q = parse_query_bytes_with_limits(bytes, 0, qlim, utf8)?;
        let mut res = Vec::new();
        let cq = rust_query_to_c(&q, utf8, &mut res)?;
        *out_q = cq;
        Ok(())
    }
}
pub unsafe fn sift_rs_query_parse_any(
    sources: &[&[u8]],
    lim: &SiftBm25Limits,
    utf8: bool,
    out_q: &mut *mut SiftQuery,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if sources.is_empty() {
            return Err(SiftError::invalid("sift_query_parse_any: invalid arguments"));
        }
        let qlim = query_lim_from_ptr(Some(lim));
        let mut total_bytes: u64 = 0;
        let mut total_leaves: usize = 0;
        let mut kids: Vec<QNode> = Vec::new();
        for &bytes in sources {
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > qlim.query_any_bytes as u64 {
                return Err(SiftError::limit("sift query array is too long", "Search fewer terms or split the query.")
                    .with_detail(format!(
                        "The queries have {total_bytes} bytes, the maximum is {}.",
                        qlim.query_any_bytes
                    )));
            }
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
        let combined = Query { root, nleaves: total_leaves, analyzed: false, needs_recheck: false };
        let mut res = Vec::new();
        let cq = rust_query_to_c(&combined, utf8, &mut res)?;
        *out_q = cq;
        Ok(())
    }
}
pub unsafe fn sift_rs_query_analyze(
    raw: *const SiftQuery,
    a: *mut RsAnalyzer,
    lim: *const SiftBm25Limits,
    out_q: &mut *mut SiftQuery,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (Some(raw_q), Some(an)) = (raw.as_ref(), a.as_ref()) else {
            return Err(SiftError::invalid("sift_query_analyze: null input"));
        };

        let limits = lim.as_ref().copied().unwrap_or_default();
        let qlim = limits.to_query_limits();
        let rust_raw = Query {
            root: c_node_to_rust(raw_q.root)?,
            nleaves: raw_q.nleaves.max(0) as usize,
            analyzed: raw_q.analyzed,
            needs_recheck: raw_q.needs_recheck,
        };
        let mut hooks = FfiAnalyzeHooks { an, compiled_res: Vec::new() };
        let analyzed = analyze_query_with_hooks(&rust_raw, &an.inner, &qlim, &mut hooks)?;
        let cq = rust_query_to_c(&analyzed, an.inner.utf8(), &mut hooks.compiled_res)?;
        *out_q = cq;
        Ok(())
    }
}
pub unsafe fn sift_rs_query_weigh(
    raw: *mut SiftQuery,
    nf: c_int,
    names: *const *const c_char,
    weights: *const f64,
    lim: &SiftBm25Limits,
    utf8: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let raw_q = raw.as_mut().ok_or_else(|| SiftError::invalid("sift_query_weigh: null query"))?;
            if nf <= 0 || names.is_null() || weights.is_null() {
                return Err(SiftError::invalid("sift_query_weigh: invalid field weights"));
            }
            let qlim = query_lim_from_ptr(Some(lim));
            let nfu = nf as usize;
            let name_ptrs = opt_slice(names, nfu);
            let w_slice = opt_slice(weights, nfu);
            let mut name_strs: Vec<String> = Vec::with_capacity(nfu);
            for &np in name_ptrs {
                let b = c_str_bytes(np);
                name_strs.push(String::from_utf8_lossy(b).into_owned());
            }
            let fw: Vec<(&str, f64)> =
                name_strs.iter().zip(w_slice.iter().copied()).map(|(s, w)| (s.as_str(), w)).collect();
            let mut rust_raw = Query {
                root: c_node_to_rust(raw_q.root)?,
                nleaves: raw_q.nleaves.max(0) as usize,
                analyzed: raw_q.analyzed,
                needs_recheck: raw_q.needs_recheck,
            };
            weigh_fields_checked(&mut rust_raw, &fw, &qlim)?;
            let mut res = Vec::new();
            raw_q.root = rust_node_to_c(&rust_raw.root, false, utf8, &mut res)?;
            raw_q.nleaves = rust_raw.nleaves as i32;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_query_deparse(
    q: *const SiftQuery,
    utf8: bool,
    out_str: &mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    let cq = unsafe { q.as_ref() }.ok_or_else(|| SiftError::invalid("sift_query_deparse: null query"))?;

    let rust_q = Query {
        root: unsafe { c_node_to_rust(cq.root)? },
        nleaves: cq.nleaves.max(0) as usize,
        analyzed: cq.analyzed,
        needs_recheck: cq.needs_recheck,
    };
    let bytes = deparse_query_with_fmt(&rust_q, utf8, float_shortest);
    let ptr = host_pnstrdup(&bytes)?;
    *out_str = ptr;
    Ok(())
}
