//! SiftQL query analysis, canonical normalization, and per-field weighing (`src/bm25/query/analyze.c`).
const NOT_QUALIFIABLE: &str =
    "a field applies to words, prefixes, patterns, fuzzy terms and phrases, not to regular expressions";

use std::cmp::Ordering;

use sift_host::SiftError;

use crate::SIFT_MAX_TERM_BYTES;
use crate::analyze::{Analyzer, Token};
use crate::dict::nfa::Nfa;
use crate::query::parse::{QueryLimits, canon_pattern, fmt_limit_g, list_node};
use crate::query::{QKind, QNode, Query};

/// Optional host hooks for query analysis (PostgreSQL TS stemmer and POSIX ARE regex compiler).
pub trait AnalyzeHooks {
    /// Tokenizes `text` into [`Token`]s (supports PG TS stemmer).
    fn tokenize(&mut self, a: &Analyzer, text: &[u8]) -> Result<Vec<Token>, SiftError> {
        Ok(a.analyze_tokens(text))
    }

    /// Folds literal `text` (checks `fold_bytes` limit if applicable).
    fn fold(&mut self, a: &Analyzer, text: &[u8]) -> Result<Vec<u8>, SiftError> {
        Ok(a.analyze_fold(text))
    }

    /// Validates a regex leaf; returns `Ok(true)` if valid, `Ok(false)` if it matches nothing
    /// (e.g. mandatory prefix > `SIFT_MAX_TERM_BYTES`), or `Err` on invalid regex syntax.
    fn validate_regex(&mut self, pat: &[u8], loc: usize) -> Result<bool, SiftError> {
        Nfa::compile_regex(pat)
            .ok_or_else(|| SiftError::syntax(format!("sift query: invalid regular expression at position {loc}")))?;
        Ok(true)
    }
}

// ---- Query Analysis & Normalization ----

fn cmp_node_shape(a: &QNode, b: &QNode) -> Ordering {
    a.kind
        .cmp(&b.kind)
        .then_with(|| a.text.cmp(&b.text))
        .then_with(|| a.fuzzy.cmp(&b.fuzzy))
        .then_with(|| a.field.cmp(&b.field))
        .then_with(|| a.terms.len().cmp(&b.terms.len()))
        .then_with(|| {
            for i in 0..a.terms.len() {
                let c = a.terms[i].cmp(&b.terms[i]);
                if c != Ordering::Equal {
                    return c;
                }
                let oa = a.offs.as_ref().map_or(i as u32, |o| o[i]);
                let ob = b.offs.as_ref().map_or(i as u32, |o| o[i]);
                if oa != ob {
                    return oa.cmp(&ob);
                }
            }
            Ordering::Equal
        })
        .then_with(|| a.children.len().cmp(&b.children.len()))
        .then_with(|| {
            for (ca, cb) in a.children.iter().zip(b.children.iter()) {
                let c = cmp_node(ca, cb);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        })
}

fn cmp_node(a: &QNode, b: &QNode) -> Ordering {
    cmp_node_shape(a, b).then_with(|| a.boost.total_cmp(&b.boost))
}

fn analyze_words<H: AnalyzeHooks>(
    raw: &QNode,
    a: &Analyzer,
    boost: f32,
    lim: &QueryLimits,
    hooks: &mut H,
) -> Result<Option<QNode>, SiftError> {
    let toks = hooks.tokenize(a, &raw.text)?;
    if toks.is_empty() {
        return Ok(None);
    }
    if toks.len() == 1 {
        let mut n = QNode::new(QKind::Term, raw.loc);
        n.boost = boost;
        n.text = toks[0].term.clone();
        return Ok(Some(n));
    }
    if toks.len() > lim.max_phrase {
        return Err(SiftError::limit(
            format!("sift query: phrase longer than {} terms at position {}", lim.max_phrase, raw.loc),
            "Search a shorter phrase.",
        ));
    }
    let mut n = QNode::new(QKind::Phrase, raw.loc);
    n.boost = boost;
    n.terms = toks.iter().map(|t| t.term.clone()).collect();
    if toks[toks.len() - 1].pos - toks[0].pos != (toks.len() - 1) as u32 {
        let base = toks[0].pos;
        n.offs = Some(toks.iter().map(|t| t.pos - base).collect());
    }
    Ok(Some(n))
}

fn append_folded<H: AnalyzeHooks>(
    a: &Analyzer,
    dst: &mut Vec<u8>,
    s: &[u8],
    escape: bool,
    hooks: &mut H,
) -> Result<usize, SiftError> {
    if s.is_empty() {
        return Ok(0);
    }
    let folded = hooks.fold(a, s)?;
    for &b in &folded {
        if escape && matches!(b, b'*' | b'?' | b'\\') {
            dst.push(b'\\');
        }
        dst.push(b);
    }
    Ok(folded.len())
}

fn count_chars(bytes: &[u8], utf8: bool) -> usize {
    if !utf8 {
        return bytes.len();
    }
    std::str::from_utf8(bytes).map(|s| s.chars().count()).unwrap_or(bytes.len())
}

fn make_prefix_leaf(raw: &QNode, a: &Analyzer, text: Vec<u8>, boost: f32) -> QNode {
    let mut n = QNode::new(QKind::Prefix, raw.loc);
    n.boost = boost;
    let nchars = count_chars(&text, a.utf8());
    n.gram = nchars <= usize::from(a.config().prefix_len);
    n.text = text;
    n
}

fn analyze_literal<H: AnalyzeHooks>(
    raw: &QNode,
    a: &Analyzer,
    boost: f32,
    hooks: &mut H,
) -> Result<Option<QNode>, SiftError> {
    if raw.kind == QKind::Prefix {
        let mut buf = Vec::new();
        append_folded(a, &mut buf, &raw.text, false, hooks)?;
        return Ok((!buf.is_empty()).then(|| make_prefix_leaf(raw, a, buf, boost)));
    }
    let mut buf = Vec::new();
    let mut run = Vec::new();
    let mut lit = 0usize;
    let mut minlen = 0usize;
    let mut i = 0usize;
    while i <= raw.text.len() {
        let c = raw.text.get(i).copied().unwrap_or(0);
        if c != b'*' && c != b'?' && c != 0 {
            if c == b'\\' && i + 1 < raw.text.len() {
                i += 1;
            }
            run.push(raw.text[i]);
            i += 1;
            continue;
        }
        lit += append_folded(a, &mut buf, &run, true, hooks)?;
        if c == b'?' {
            minlen += 1;
        }
        run.clear();
        if c != 0 {
            buf.push(c);
        }
        i += 1;
    }
    if lit == 0 {
        return Ok(None);
    }
    let (canon, nmeta, trailing) = canon_pattern(&buf);
    if nmeta > 1 || !trailing {
        if lit + minlen > SIFT_MAX_TERM_BYTES {
            return Ok(Some(QNode::new(QKind::Nothing, raw.loc)));
        }
        let mut n = QNode::new(QKind::Wildcard, raw.loc);
        n.boost = boost;
        n.text = canon;
        return Ok(Some(n));
    }
    let mut pfx = Vec::new();
    let mut j = 0usize;
    while j + 1 < canon.len() {
        if canon[j] == b'\\' && j + 1 < canon.len() - 1 {
            j += 1;
        }
        pfx.push(canon[j]);
        j += 1;
    }
    Ok(Some(make_prefix_leaf(raw, a, pfx, boost)))
}

fn analyze_fuzzy<H: AnalyzeHooks>(
    raw: &QNode,
    a: &Analyzer,
    boost: f32,
    lim: &QueryLimits,
    hooks: &mut H,
) -> Result<Option<QNode>, SiftError> {
    let toks = hooks.tokenize(a, &raw.text)?;
    if toks.len() != 1 {
        return analyze_words(raw, a, boost, lim, hooks);
    }
    let span = &raw.text[toks[0].start..toks[0].end];
    let mut folded = hooks.fold(a, span)?;
    if folded.len() > SIFT_MAX_TERM_BYTES {
        let mut cut = SIFT_MAX_TERM_BYTES;
        if a.utf8() {
            while cut > 0 && (folded[cut] & 0xC0) == 0x80 {
                cut -= 1;
            }
        }
        folded.truncate(cut);
    }
    let nchars = count_chars(&folded, a.utf8());
    if nchars < 3 {
        return analyze_words(raw, a, boost, lim, hooks);
    }
    let mut n = QNode::new(QKind::Fuzzy, raw.loc);
    n.boost = boost;
    n.fuzzy = if nchars < 6 { 1 } else { raw.fuzzy };
    n.text = folded;
    n.prepare_fuzzy();
    Ok(Some(n))
}

fn qualify(
    leaf: Option<QNode>,
    raw: &QNode,
    a: &Analyzer,
    inherited: Option<&str>,
) -> Result<Option<QNode>, SiftError> {
    let name = raw.fieldname.as_deref().or(inherited);
    let Some(mut n) = leaf else {
        return Ok(None);
    };
    let Some(name) = name else {
        return Ok(Some(n));
    };
    if n.kind == QKind::Nothing {
        return Ok(Some(n));
    }
    let Some(k) = a.config().field_index(name) else {
        return Err(SiftError::syntax(format!(
            "sift query: unknown field \"{name}\" (available fields: {}) at position {}",
            a.config().fields.join(", "),
            raw.loc
        )));
    };
    if n.kind == QKind::Regex {
        return Err(SiftError::syntax(format!("sift query: {NOT_QUALIFIABLE} at position {}", raw.loc)));
    }
    n.field = k;
    n.fieldname = Some(name.to_owned());
    Ok(Some(n))
}

struct AnalyzeCtx<'a, H> {
    a: &'a Analyzer,
    lim: &'a QueryLimits,
    hooks: &'a mut H,
}

#[cold]
#[inline(never)]
fn boost_limit_err(max_boost: f64, loc: usize) -> Box<SiftError> {
    Box::new(SiftError::limit(
        format!("sift query: combined boost exceeds {} at position {loc}", fmt_limit_g(max_boost)),
        "Use a smaller boost value.",
    ))
}

#[inline(never)]
fn analyze_leaf<H: AnalyzeHooks>(
    ctx: &mut AnalyzeCtx<'_, H>,
    raw: &QNode,
    boost: f64,
    neg: bool,
    inherited_field: Option<&str>,
    eff_field: Option<&str>,
) -> Result<Option<Box<QNode>>, Box<SiftError>> {
    let b = if neg { 1.0f32 } else { boost as f32 };
    // Without fields a colon is plain text: name:word -> "name:word", name:"a b" -> AND("name:", "a b").
    if let Some(fname) = eff_field
        && ctx.a.config().nfields() == 0
    {
        if raw.kind == QKind::Regex {
            return Err(Box::new(SiftError::syntax(format!("sift query: {NOT_QUALIFIABLE} at position {}", raw.loc))));
        }
        if raw.kind == QKind::Phrase {
            let mut word = QNode::new(QKind::Term, raw.loc);
            let mut wt = fname.as_bytes().to_vec();
            wt.push(b':');
            word.text = wt;
            let mut phr = raw.clone();
            phr.fieldname = None;
            phr.boost = 1.0;
            let mut and = QNode::new(QKind::And, raw.loc);
            and.children = vec![word, phr];
            return analyze_node(ctx, &and, boost, neg, None);
        }
        let mut unq = raw.clone();
        unq.fieldname = None;
        let mut combined = fname.as_bytes().to_vec();
        combined.push(b':');
        combined.extend_from_slice(&raw.text);
        unq.text = combined;
        return analyze_leaf(ctx, &unq, boost, neg, None, None);
    }

    let res = match raw.kind {
        QKind::Term | QKind::Phrase => {
            let leaf = analyze_words(raw, ctx.a, b, ctx.lim, ctx.hooks).map_err(Box::new)?;
            qualify(leaf, raw, ctx.a, inherited_field).map_err(Box::new)?
        }
        QKind::Prefix | QKind::Wildcard => {
            let leaf = analyze_literal(raw, ctx.a, b, ctx.hooks).map_err(Box::new)?;
            qualify(leaf, raw, ctx.a, inherited_field).map_err(Box::new)?
        }
        QKind::Fuzzy => {
            let leaf = analyze_fuzzy(raw, ctx.a, b, ctx.lim, ctx.hooks).map_err(Box::new)?;
            qualify(leaf, raw, ctx.a, inherited_field).map_err(Box::new)?
        }
        QKind::Regex => {
            let valid = ctx.hooks.validate_regex(&raw.text, raw.loc).map_err(Box::new)?;
            let leaf = if !valid {
                Some(QNode::new(QKind::Nothing, raw.loc))
            } else {
                let mut n = QNode::new(QKind::Regex, raw.loc);
                n.boost = b;
                n.text = raw.text.clone();
                n.nfa = Nfa::compile_regex(&raw.text);
                Some(n)
            };
            qualify(leaf, raw, ctx.a, inherited_field).map_err(Box::new)?
        }
        QKind::All | QKind::Nothing | QKind::Not | QKind::And | QKind::Or => Some(QNode::new(QKind::Nothing, raw.loc)),
    };
    Ok(res.map(Box::new))
}

#[inline(never)]
fn finish_not(analyzed: Option<Box<QNode>>, loc: usize) -> Option<Box<QNode>> {
    match analyzed.map(|b| *b) {
        None | Some(QNode { kind: QKind::Nothing, .. }) => Some(Box::new(QNode::new(QKind::All, loc))),
        Some(QNode { kind: QKind::All, .. }) => Some(Box::new(QNode::new(QKind::Nothing, loc))),
        Some(QNode { kind: QKind::Not, mut children, .. }) => children.pop().map(Box::new),
        Some(inner) => Some(Box::new(QNode::new_not(inner, loc))),
    }
}

#[inline(never)]
fn push_analyzed_child(kids: &mut Vec<QNode>, ac: Box<QNode>, op: QKind, nothing: &mut bool, all: &mut bool) {
    let mut ac = *ac;
    if ac.kind == QKind::Nothing {
        *nothing = true;
    } else if ac.kind == QKind::All {
        *all = true;
    } else if ac.kind == op && ac.boost == 1.0 {
        kids.append(&mut ac.children);
    } else {
        kids.push(ac);
    }
}

#[inline(never)]
fn finish_bool_node(
    op: QKind,
    loc: usize,
    mut kids: Vec<QNode>,
    nothing: bool,
    all: bool,
    neg: bool,
    max_boost: f64,
) -> Option<Box<QNode>> {
    if nothing && op == QKind::And {
        return Some(Box::new(QNode::new(QKind::Nothing, loc)));
    }
    if all && op == QKind::And && kids.is_empty() {
        return Some(Box::new(QNode::new(QKind::All, loc)));
    }
    if kids.is_empty() {
        return if all {
            Some(Box::new(QNode::new(QKind::All, loc)))
        } else if nothing {
            Some(Box::new(QNode::new(QKind::Nothing, loc)))
        } else {
            None
        };
    }
    if all && op == QKind::Or {
        let scoring = kids.iter().any(|c| c.kind != QKind::Not);
        if !scoring {
            return Some(Box::new(QNode::new(QKind::All, loc)));
        }
        kids.push(QNode::new(QKind::All, loc));
    }
    sift_host::sort::sort_by(&mut kids[..], &mut |a, b| cmp_node(a, b));
    let mut dedup: Vec<QNode> = Vec::with_capacity(kids.len());
    for k in kids {
        let merged = if let Some(last) = dedup.last_mut()
            && cmp_node_shape(last, &k) == Ordering::Equal
        {
            if neg || last.kind == QKind::Not {
                true
            } else if last.children.is_empty() {
                let sum = f64::from(last.boost) + f64::from(k.boost);
                if sum <= max_boost {
                    last.boost = sum as f32;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        if !merged {
            dedup.push(k);
        }
    }
    sift_host::sort::sort_by(&mut dedup[..], &mut |a, b| cmp_node(a, b));
    if op == QKind::And {
        for n in &dedup {
            if n.kind == QKind::Not
                && let Some(inner) = n.children.first()
                && dedup.iter().any(|pos| pos.kind != QKind::Not && cmp_node_shape(pos, inner) == Ordering::Equal)
            {
                return Some(Box::new(QNode::new(QKind::Nothing, loc)));
            }
        }
    }
    Some(Box::new(list_node(op, dedup)))
}

fn analyze_node<H: AnalyzeHooks>(
    ctx: &mut AnalyzeCtx<'_, H>,
    raw: &QNode,
    mut boost: f64,
    neg: bool,
    inherited_field: Option<&str>,
) -> Result<Option<Box<QNode>>, Box<SiftError>> {
    if !raw.children.is_empty() {
        (ctx.lim.check_stack)().map_err(Box::new)?;
    }
    if !neg {
        boost *= f64::from(raw.boost);
        if boost > ctx.lim.max_boost {
            return Err(boost_limit_err(ctx.lim.max_boost, raw.loc));
        }
    }
    let eff_field = raw.fieldname.as_deref().or(inherited_field);

    match raw.kind {
        QKind::Not => {
            let analyzed = match raw.children.first() {
                Some(child) => analyze_node(ctx, child, 1.0, true, eff_field)?,
                None => None,
            };
            Ok(finish_not(analyzed, raw.loc))
        }
        QKind::And | QKind::Or => {
            let op = raw.kind;
            let mut kids: Vec<QNode> = Vec::new();
            let mut nothing = false;
            let mut all = false;
            for ch in &raw.children {
                if let Some(ac) = analyze_node(ctx, ch, boost, neg, eff_field)? {
                    push_analyzed_child(&mut kids, ac, op, &mut nothing, &mut all);
                }
            }
            Ok(finish_bool_node(op, raw.loc, kids, nothing, all, neg, ctx.lim.max_boost))
        }
        _ => analyze_leaf(ctx, raw, boost, neg, inherited_field, eff_field),
    }
}

fn assign_leaves(
    n: &mut QNode,
    next_leaf: &mut i32,
    has_phrase: &mut bool,
    max_leaves: usize,
) -> Result<(), SiftError> {
    if n.kind == QKind::Phrase {
        *has_phrase = true;
    }
    if n.children.is_empty() && !matches!(n.kind, QKind::Nothing | QKind::All) {
        if (*next_leaf as usize) >= max_leaves {
            return Err(too_many_terms(max_leaves, n.loc));
        }
        n.leafno = *next_leaf;
        *next_leaf += 1;
    }
    for ch in &mut n.children {
        assign_leaves(ch, next_leaf, has_phrase, max_leaves)?;
    }
    Ok(())
}

/// Analyzes and normalizes a parsed SiftQL query with configurable limits and host hooks.
pub fn analyze_query_with_hooks<H: AnalyzeHooks>(
    raw: &Query,
    a: &Analyzer,
    lim: &QueryLimits,
    hooks: &mut H,
) -> Result<Query, SiftError> {
    let mut ctx = AnalyzeCtx { a, lim, hooks };
    let mut root = match analyze_node(&mut ctx, &raw.root, 1.0, false, None).map_err(|e| *e)? {
        Some(n) => *n,
        None => QNode::new(QKind::Nothing, 1),
    };
    let mut nleaves = 0i32;
    let mut needs_recheck = false;
    assign_leaves(&mut root, &mut nleaves, &mut needs_recheck, lim.max_leaves)?;
    Ok(Query { root, nleaves: nleaves as usize, analyzed: true, needs_recheck })
}

fn push_field(n: &mut QNode, mut field: Option<String>) {
    if let Some(ref f) = n.fieldname {
        field = Some(f.clone());
    }
    if !n.children.is_empty() {
        n.fieldname = None;
    } else if n.fieldname.is_none() {
        n.fieldname = field.clone();
    }
    n.field = u8::from(n.fieldname.is_some());
    for ch in &mut n.children {
        push_field(ch, field.clone());
    }
}

fn too_many_terms(max_leaves: usize, loc: usize) -> SiftError {
    SiftError::limit(
        format!("sift query: more than {max_leaves} terms at position {loc}"),
        "Search fewer terms or split the query.",
    )
}

fn weigh_node(
    n: &mut QNode,
    fw: &[(&str, f64)],
    under_not: bool,
    nleaves: &mut usize,
    lim: &QueryLimits,
) -> Result<(), SiftError> {
    match n.kind {
        QKind::And | QKind::Or => {
            for ch in &mut n.children {
                weigh_node(ch, fw, under_not, nleaves, lim)?;
            }
            return Ok(());
        }
        QKind::Not => {
            for ch in &mut n.children {
                weigh_node(ch, fw, true, nleaves, lim)?;
            }
            return Ok(());
        }
        QKind::Term | QKind::Prefix | QKind::Wildcard | QKind::Fuzzy => {}
        QKind::Phrase | QKind::Regex => {
            *nleaves += 1;
            if *nleaves > lim.max_leaves {
                return Err(too_many_terms(lim.max_leaves, n.loc));
            }
            return Ok(());
        }
        QKind::All | QKind::Nothing => return Ok(()),
    }
    if under_not || n.fieldname.is_some() {
        *nleaves += 1;
        if *nleaves > lim.max_leaves {
            return Err(too_many_terms(lim.max_leaves, n.loc));
        }
        return Ok(());
    }
    if *nleaves + fw.len() > lim.max_leaves {
        return Err(too_many_terms(lim.max_leaves, n.loc));
    }
    *nleaves += fw.len();
    let mut alts = Vec::with_capacity(fw.len());
    for &(name, w) in fw {
        let boost = f64::from(n.boost) * w;
        if boost > lim.max_boost {
            return Err(SiftError::limit(
                format!("sift query: boost over {} at position {}", fmt_limit_g(lim.max_boost), n.loc),
                "Use a smaller boost value.",
            ));
        }
        let mut c = n.clone();
        c.fieldname = Some(name.to_owned());
        c.field = 1;
        c.boost = boost as f32;
        alts.push(c);
    }
    *n = list_node(QKind::Or, alts);
    Ok(())
}

/// Applies per-field weights to unqualified leaves with limit checks (`sift_query_weigh`).
pub fn weigh_fields_checked(
    raw: &mut Query,
    field_weights: &[(&str, f64)],
    lim: &QueryLimits,
) -> Result<(), SiftError> {
    let mut nleaves = 0usize;
    push_field(&mut raw.root, None);
    weigh_node(&mut raw.root, field_weights, false, &mut nleaves, lim)?;
    raw.nleaves = nleaves;
    Ok(())
}
