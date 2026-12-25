//! SiftQL lexer, recursive-descent parser, and canonical deparser (`src/bm25/query/query.c`).

use sift_host::SiftError;

use crate::query::{
    QKind, QNode, Query, SIFT_MAX_BOOST, SIFT_MAX_DEPTH, SIFT_MAX_LEAVES, SIFT_MAX_PHRASE,
    SIFT_MAX_REGEX_BYTES, SIFT_QUERY_ANY_MAX_BYTES, SIFT_QUERY_MAX_BYTES, WORD_SPECIALS,
};

/// Configurable query parser/analyzer limits (mirrors `sift_limit` overrides in testing).
#[derive(Copy, Clone, Debug)]
pub struct QueryLimits {
    pub query_bytes: usize,
    pub query_any_bytes: usize,
    pub max_leaves: usize,
    pub max_depth: usize,
    pub max_phrase: usize,
    pub max_boost: f64,
    pub max_regex_bytes: usize,
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            query_bytes: SIFT_QUERY_MAX_BYTES,
            query_any_bytes: SIFT_QUERY_ANY_MAX_BYTES,
            max_leaves: SIFT_MAX_LEAVES,
            max_depth: SIFT_MAX_DEPTH,
            max_phrase: SIFT_MAX_PHRASE,
            max_boost: SIFT_MAX_BOOST,
            max_regex_bytes: SIFT_MAX_REGEX_BYTES,
        }
    }
}

/// Formats a floating-point limit matching C `printf("%g")` (e.g. `1e+18`).
pub fn fmt_limit_g(v: f64) -> String {
    if v == 1e18 {
        return "1e+18".to_owned();
    }
    if v.abs() >= 1e6 || (v != 0.0 && v.abs() < 1e-4) {
        let s = format!("{v:e}");
        if let Some((mant, exp)) = s.split_once('e') {
            let exp_val: i32 = exp.parse().unwrap_or(0);
            if exp_val >= 0 {
                return format!("{mant}e+{exp_val:02}");
            }
            return format!("{mant}e-{:02}", -exp_val);
        }
        return s;
    }
    format!("{v}")
}

// ---- Lexer & Parser ----

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum TokKind {
    Eof,
    Word,
    Phrase,
    Regex,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Caret,
    And,
    Or,
    Not,
    Field,
}

impl TokKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Eof => "end of query",
            Self::Word => "word",
            Self::Phrase => "phrase",
            Self::Regex => "regular expression",
            Self::LParen => "\"(\"",
            Self::RParen => "\")\"",
            Self::LBrace => "\"{\"",
            Self::RBrace => "\"}\"",
            Self::Caret => "\"^\"",
            Self::And => "AND",
            Self::Or => "OR",
            Self::Not => "NOT",
            Self::Field => "field",
        }
    }
}

#[derive(Clone, Debug)]
struct QTok {
    kind: TokKind,
    loc: usize,
    spaced: bool,
    leaf: QKind,
    fuzzy: u8,
    text: Vec<u8>,
    field: Option<String>,
}

impl Default for QTok {
    fn default() -> Self {
        Self {
            kind: TokKind::Eof,
            loc: 1,
            spaced: false,
            leaf: QKind::Term,
            fuzzy: 0,
            text: Vec::new(),
            field: None,
        }
    }
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    cpos: usize,
    nleaves: usize,
    utf8: bool,
    lim: QueryLimits,
    tok: QTok,
}

#[inline]
const fn is_space(c: u8) -> bool {
    c <= b' ' || c == 0x7F
}

#[inline]
fn is_special(c: u8) -> bool {
    c != 0 && b"(){}\"^~/".contains(&c)
}

#[inline]
fn ends_suffix(c: u8) -> bool {
    c == 0 || is_space(c) || b"(){}\"/".contains(&c)
}

#[inline]
pub(crate) fn char_len(s: &[u8]) -> usize {
    if s.is_empty() {
        return 0;
    }
    let b = s[0];
    if b < 0x80 {
        1
    } else if (b & 0xE0) == 0xC0 {
        2.min(s.len())
    } else if (b & 0xF0) == 0xE0 {
        3.min(s.len())
    } else if (b & 0xF8) == 0xF0 {
        4.min(s.len())
    } else {
        1
    }
}

/// Canonicalizes runs of unescaped `*` and `?` into `?..?*` (`sift_query_canon_pattern`).
/// Returns `(canonical_bytes, nmeta, trailing_star)`.
pub fn canon_pattern(pat: &[u8]) -> (Vec<u8>, usize, bool) {
    let mut out = Vec::with_capacity(pat.len());
    let mut nmeta = 0usize;
    let mut trailing = false;
    let mut i = 0usize;
    while i < pat.len() {
        trailing = false;
        if pat[i] == b'\\' && i + 1 < pat.len() {
            out.push(pat[i]);
            out.push(pat[i + 1]);
            i += 2;
            continue;
        }
        if pat[i] != b'*' && pat[i] != b'?' {
            out.push(pat[i]);
            i += 1;
            continue;
        }
        let mut nq = 0usize;
        let mut star = false;
        while i < pat.len() && (pat[i] == b'*' || pat[i] == b'?') {
            if pat[i] == b'?' {
                nq += 1;
            } else {
                star = true;
            }
            i += 1;
        }
        out.extend(std::iter::repeat_n(b'?', nq));
        if star {
            out.push(b'*');
        }
        nmeta += nq + usize::from(star);
        trailing = star;
    }
    (out, nmeta, trailing)
}

impl<'a> Parser<'a> {
    fn new(src: &'a [u8], nleaves: usize, lim: QueryLimits, utf8: bool) -> Self {
        Self {
            src,
            pos: 0,
            cpos: 1,
            nleaves,
            utf8,
            lim,
            tok: QTok::default(),
        }
    }

    #[inline]
    fn at_end(&self) -> bool {
        self.pos >= self.src.len()
    }

    #[inline]
    fn cur(&self) -> u8 {
        self.src.get(self.pos).copied().unwrap_or(0)
    }

    #[inline]
    fn mb_len(&self, slice: &[u8]) -> usize {
        if self.utf8 {
            char_len(slice)
        } else {
            usize::from(!slice.is_empty())
        }
    }

    fn syntax(&self, loc: usize, msg: impl Into<String>) -> SiftError {
        SiftError::Syntax {
            msg: format!("sift query: {} at position {loc}", msg.into()),
        }
    }

    fn limit_err(&self, loc: usize, msg: impl Into<String>) -> SiftError {
        SiftError::Limit {
            msg: format!("sift query: {} at position {loc}", msg.into()),
            detail: String::new(),
            hint: String::new(),
        }
    }

    fn advance(&mut self, buf: Option<&mut Vec<u8>>) {
        let l = self.mb_len(&self.src[self.pos..]);
        if let Some(b) = buf {
            b.extend_from_slice(&self.src[self.pos..self.pos + l]);
        }
        self.pos += l;
        self.cpos += 1;
    }

    fn lex_quoted(
        &mut self,
        loc: usize,
        close: u8,
        keep_escapes: bool,
    ) -> Result<Vec<u8>, SiftError> {
        let mut buf = Vec::new();
        self.advance(None);
        while self.at_end() || self.cur() != close {
            if self.at_end() {
                return Err(self.syntax(
                    loc,
                    if close == b'"' {
                        "unterminated phrase"
                    } else {
                        "unterminated regular expression"
                    },
                ));
            }
            if self.cur() == b'\\' {
                self.advance(None);
                if self.at_end() {
                    continue;
                }
                if keep_escapes && self.cur() != close {
                    buf.push(b'\\');
                }
            }
            self.advance(Some(&mut buf));
        }
        self.advance(None);
        Ok(buf)
    }

    fn field_follows(&self, name: &[u8]) -> bool {
        let next = self.src.get(self.pos + 1).copied().unwrap_or(0);
        if name.is_empty() || !(name[0].is_ascii_lowercase() || name[0] == b'_') {
            return false;
        }
        if !name[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return false;
        }
        next == b'('
            || next == b'{'
            || next == b'"'
            || (!is_space(next) && !is_special(next) && next != 0)
    }

    fn lex_word(&mut self, loc: usize, spaced: bool) -> Result<QTok, SiftError> {
        let mut lit = Vec::new();
        let mut pat = Vec::new();
        let mut escaped = false;
        let mut meta = false;
        let mut nlit = 0usize;
        let mut field: Option<String> = None;

        while !self.at_end() && !is_space(self.cur()) && !is_special(self.cur()) {
            if self.cur() == b':'
                && !meta
                && !escaped
                && field.is_none()
                && self.field_follows(&lit)
            {
                self.advance(None);
                field = Some(String::from_utf8_lossy(&lit).into_owned());
                if self.cur() == b'(' || self.cur() == b'{' {
                    return Ok(QTok {
                        kind: TokKind::Field,
                        loc,
                        spaced,
                        leaf: QKind::Term,
                        fuzzy: 0,
                        text: Vec::new(),
                        field,
                    });
                }
                if self.cur() == b'"' {
                    let text = self.lex_quoted(loc, b'"', false)?;
                    return Ok(QTok {
                        kind: TokKind::Phrase,
                        loc,
                        spaced,
                        leaf: QKind::Phrase,
                        fuzzy: 0,
                        text,
                        field,
                    });
                }
                lit.clear();
                pat.clear();
                nlit = 0;
                continue;
            }
            if self.cur() == b'*' || self.cur() == b'?' {
                meta = true;
                self.advance(Some(&mut pat));
                continue;
            }
            if self.cur() == b'\\' {
                let at = self.cpos;
                self.advance(None);
                if self.at_end() {
                    return Err(self.syntax(at, "escape character at end of query"));
                }
                escaped = true;
                if matches!(self.cur(), b'*' | b'?' | b'\\') {
                    pat.push(b'\\');
                }
            }
            let cl = self.mb_len(&self.src[self.pos..]);
            pat.extend_from_slice(&self.src[self.pos..self.pos + cl]);
            self.advance(Some(&mut lit));
            nlit += 1;
        }

        let mut kind = TokKind::Word;
        let mut leaf = QKind::Term;
        let mut text = lit.clone();
        if meta {
            if nlit == 0 {
                return Err(self.syntax(loc, "wildcard pattern needs a literal character"));
            }
            let (canon, nmeta, trailing) = canon_pattern(&pat);
            if nmeta == 1 && trailing {
                leaf = QKind::Prefix;
            } else {
                leaf = QKind::Wildcard;
                text = canon;
            }
        }

        let mut fuzzy = 0u8;
        if self.cur() == b'~' {
            let at = self.cpos;
            if meta {
                return Err(self.syntax(at, "fuzzy matching does not apply to wildcard patterns"));
            }
            self.advance(None);
            leaf = QKind::Fuzzy;
            fuzzy = 1;
            if self.cur().is_ascii_digit() {
                fuzzy = self.cur() - b'0';
                self.advance(None);
                if !(1..=2).contains(&fuzzy) || self.cur().is_ascii_digit() {
                    return Err(self.syntax(at, "fuzzy distance must be 1 or 2"));
                }
            }
            if !ends_suffix(self.cur()) && self.cur() != b'^' {
                return Err(self.syntax(self.cpos, "unexpected character after \"~\""));
            }
        } else if !escaped && !meta {
            if lit == b"AND" {
                kind = TokKind::And;
            } else if lit == b"OR" {
                kind = TokKind::Or;
            } else if lit == b"NOT" {
                kind = TokKind::Not;
            }
        }

        Ok(QTok {
            kind,
            loc,
            spaced,
            leaf,
            fuzzy,
            text,
            field,
        })
    }

    fn next_token(&mut self) -> Result<(), SiftError> {
        let start = self.pos;
        while !self.at_end() && is_space(self.cur()) {
            self.advance(None);
        }
        let spaced = self.pos > start;
        let loc = self.cpos;
        let c = self.cur();
        self.tok = if self.at_end() {
            QTok {
                kind: TokKind::Eof,
                loc,
                spaced,
                ..QTok::default()
            }
        } else if c == b'"' || c == b'/' {
            let text = self.lex_quoted(loc, c, c == b'/')?;
            if c == b'/' {
                if text.is_empty() {
                    return Err(self.syntax(loc, "empty regular expression"));
                }
                if text.len() > self.lim.max_regex_bytes {
                    return Err(self.limit_err(
                        loc,
                        format!(
                            "regular expression longer than {} bytes",
                            self.lim.max_regex_bytes
                        ),
                    ));
                }
            }
            QTok {
                kind: if c == b'"' {
                    TokKind::Phrase
                } else {
                    TokKind::Regex
                },
                loc,
                spaced,
                leaf: if c == b'"' {
                    QKind::Phrase
                } else {
                    QKind::Regex
                },
                fuzzy: 0,
                text,
                field: None,
            }
        } else if c == b'~' {
            return Err(self.syntax(loc, "\"~\" must directly follow a word"));
        } else if is_special(c) {
            let kind = match c {
                b'(' => TokKind::LParen,
                b')' => TokKind::RParen,
                b'{' => TokKind::LBrace,
                b'}' => TokKind::RBrace,
                _ => TokKind::Caret,
            };
            self.advance(None);
            QTok {
                kind,
                loc,
                spaced,
                ..QTok::default()
            }
        } else {
            self.lex_word(loc, spaced)?
        };
        Ok(())
    }

    fn lex_boost(&mut self) -> Result<f32, SiftError> {
        let at = self.cpos;
        let start = self.pos;
        let mut ndig = 0usize;
        while self.cur().is_ascii_digit() {
            ndig += 1;
            self.advance(None);
        }
        if self.cur() == b'.' {
            self.advance(None);
            while self.cur().is_ascii_digit() {
                ndig += 1;
                self.advance(None);
            }
        }
        if ndig > 0 && matches!(self.cur(), b'e' | b'E') {
            self.advance(None);
            if matches!(self.cur(), b'+' | b'-') {
                self.advance(None);
            }
            if !self.cur().is_ascii_digit() {
                ndig = 0;
            }
            while self.cur().is_ascii_digit() {
                self.advance(None);
            }
        }
        if ndig == 0 || self.pos - start > 64 || !ends_suffix(self.cur()) {
            return Err(self.syntax(at, "boost must be a non-negative number"));
        }
        let s = std::str::from_utf8(&self.src[start..self.pos])
            .map_err(|_| self.syntax(at, "invalid boost number"))?;
        let f: f32 = s
            .parse()
            .map_err(|_| self.syntax(at, "boost must be a non-negative number"))?;
        if f.is_nan() || f64::from(f) > self.lim.max_boost {
            return Err(self.limit_err(
                at,
                format!(
                    "boost must be between 0 and {}",
                    fmt_limit_g(self.lim.max_boost)
                ),
            ));
        }
        Ok(f)
    }

    fn leaf_from_token(&mut self) -> Result<QNode, SiftError> {
        self.nleaves += 1;
        if self.nleaves > self.lim.max_leaves {
            return Err(self.limit_err(
                self.tok.loc,
                format!("more than {} terms", self.lim.max_leaves),
            ));
        }
        let kind = match self.tok.kind {
            TokKind::Phrase => QKind::Phrase,
            TokKind::Regex => QKind::Regex,
            _ => self.tok.leaf,
        };
        let mut n = QNode::new(kind, self.tok.loc);
        n.text = self.tok.text.clone();
        n.fuzzy = self.tok.fuzzy;
        n.fieldname = self.tok.field.clone();
        Ok(n)
    }

    fn starts_operand(k: TokKind) -> bool {
        matches!(
            k,
            TokKind::Word
                | TokKind::Phrase
                | TokKind::Regex
                | TokKind::LParen
                | TokKind::LBrace
                | TokKind::Not
                | TokKind::Field
        )
    }

    fn expect_operand(&self, after: &str) -> Result<(), SiftError> {
        if !Self::starts_operand(self.tok.kind) {
            return Err(self.syntax(
                self.tok.loc,
                format!(
                    "expected a term after {after}, found {}",
                    self.tok.kind.name()
                ),
            ));
        }
        Ok(())
    }

    fn parse_braces(&mut self, open: usize) -> Result<QNode, SiftError> {
        let mut kids = Vec::new();
        self.next_token()?;
        while matches!(self.tok.kind, TokKind::Word | TokKind::Regex) {
            kids.push(self.leaf_from_token()?);
            self.next_token()?;
        }
        if self.tok.kind == TokKind::Eof {
            return Err(self.syntax(open, "unclosed \"{\""));
        }
        if self.tok.kind != TokKind::RBrace {
            return Err(self.syntax(
                self.tok.loc,
                format!(
                    "{{ }} may only hold words, patterns and regular expressions, found {}",
                    self.tok.kind.name()
                ),
            ));
        }
        if kids.is_empty() {
            return Err(self.syntax(open, "empty { }"));
        }
        Ok(list_node(QKind::Or, kids))
    }

    fn parse_primary(&mut self, depth: usize) -> Result<QNode, SiftError> {
        let mut open = self.tok.loc;
        let mut field = None;
        if self.tok.kind == TokKind::Field {
            field = self.tok.field.clone();
            self.next_token()?;
            open = self.tok.loc;
        }
        let mut n = match self.tok.kind {
            TokKind::LBrace => {
                if depth >= self.lim.max_depth {
                    return Err(
                        self.limit_err(open, format!("nesting deeper than {}", self.lim.max_depth))
                    );
                }
                self.parse_braces(open)?
            }
            TokKind::LParen => {
                if depth >= self.lim.max_depth {
                    return Err(
                        self.limit_err(open, format!("nesting deeper than {}", self.lim.max_depth))
                    );
                }
                self.next_token()?;
                if self.tok.kind == TokKind::RParen {
                    return Err(self.syntax(open, "empty group"));
                }
                let inner = self.parse_or(depth + 1)?;
                if self.tok.kind == TokKind::Eof {
                    return Err(self.syntax(open, "unclosed \"(\""));
                }
                if self.tok.kind != TokKind::RParen {
                    return Err(
                        self.syntax(self.tok.loc, format!("unexpected {}", self.tok.kind.name()))
                    );
                }
                inner
            }
            TokKind::Word | TokKind::Phrase | TokKind::Regex => self.leaf_from_token()?,
            _ => {
                return Err(
                    self.syntax(self.tok.loc, format!("unexpected {}", self.tok.kind.name()))
                );
            }
        };

        if field.is_some() && n.fieldname.is_none() {
            n.fieldname = field;
        }
        self.next_token()?;
        if self.tok.kind == TokKind::Caret {
            let at = self.tok.loc;
            if self.tok.spaced {
                return Err(self.syntax(at, "\"^\" must directly follow a term or group"));
            }
            let b = f64::from(n.boost) * f64::from(self.lex_boost()?);
            if b > self.lim.max_boost {
                return Err(self.limit_err(
                    at,
                    format!("combined boost exceeds {}", fmt_limit_g(self.lim.max_boost)),
                ));
            }
            n.boost = b as f32;
            self.next_token()?;
        }
        Ok(n)
    }

    fn parse_unary(&mut self, depth: usize) -> Result<QNode, SiftError> {
        let loc = self.tok.loc;
        let mut seen = false;
        let mut neg = false;
        while self.tok.kind == TokKind::Not {
            seen = true;
            neg = !neg;
            self.next_token()?;
        }
        if seen {
            self.expect_operand("NOT")?;
        }
        let n = self.parse_primary(depth)?;
        if !neg {
            return Ok(n);
        }
        if n.kind == QKind::Not {
            Ok(n.children
                .into_iter()
                .next()
                .unwrap_or_else(|| QNode::new(QKind::Nothing, loc)))
        } else {
            Ok(QNode::new_not(n, loc))
        }
    }

    fn parse_and(&mut self, depth: usize) -> Result<QNode, SiftError> {
        let mut kids = Vec::new();
        loop {
            if self.tok.kind == TokKind::And {
                if kids.is_empty() {
                    return Err(self.syntax(self.tok.loc, "unexpected AND"));
                }
                self.next_token()?;
                self.expect_operand("AND")?;
            } else if !Self::starts_operand(self.tok.kind) {
                break;
            }
            let child = self.parse_unary(depth)?;
            add_child(&mut kids, child, QKind::And);
        }
        if kids.is_empty() {
            return Err(self.syntax(self.tok.loc, format!("unexpected {}", self.tok.kind.name())));
        }
        Ok(list_node(QKind::And, kids))
    }

    fn parse_or(&mut self, depth: usize) -> Result<QNode, SiftError> {
        let mut kids = Vec::new();
        let first = self.parse_and(depth)?;
        add_child(&mut kids, first, QKind::Or);
        while self.tok.kind == TokKind::Or {
            self.next_token()?;
            self.expect_operand("OR")?;
            let next = self.parse_and(depth)?;
            add_child(&mut kids, next, QKind::Or);
        }
        Ok(list_node(QKind::Or, kids))
    }
}

fn add_child(kids: &mut Vec<QNode>, mut c: QNode, kind: QKind) {
    if c.kind != kind || c.boost != 1.0 {
        kids.push(c);
        return;
    }
    let parent_field = c.fieldname.take();
    for mut ch in c.children {
        if ch.fieldname.is_none() {
            ch.fieldname = parent_field.clone();
        }
        kids.push(ch);
    }
}

pub(crate) fn list_node(kind: QKind, mut kids: Vec<QNode>) -> QNode {
    if kids.len() == 1 {
        return kids.remove(0);
    }
    let loc = kids.first().map_or(1, |k| k.loc);
    let mut n = QNode::new(kind, loc);
    n.children = kids;
    n
}

/// Parses a SiftQL query byte slice with explicit starting leaf count and limits.
pub fn parse_query_bytes_with_limits(
    src: &[u8],
    nleaves: usize,
    lim: QueryLimits,
    utf8: bool,
) -> Result<Query, SiftError> {
    if src.len() > lim.query_bytes {
        return Err(SiftError::Limit {
            msg: "sift query is too long".to_owned(),
            detail: format!(
                "The query has {} bytes, the maximum is {}.",
                src.len(),
                lim.query_bytes
            ),
            hint: String::new(),
        });
    }
    let mut p = Parser::new(src, nleaves, lim, utf8);
    p.next_token()?;
    if p.tok.kind == TokKind::Eof {
        return Err(p.syntax(p.tok.loc, "empty query"));
    }
    let root = p.parse_or(0)?;
    if p.tok.kind != TokKind::Eof {
        return Err(p.syntax(p.tok.loc, format!("unexpected {}", p.tok.kind.name())));
    }
    Ok(Query {
        root,
        nleaves: p.nleaves,
        analyzed: false,
        needs_recheck: false,
    })
}

/// Parses a SiftQL query string (`sift_query_parse`).
pub fn parse_query(src: &str) -> Result<Query, SiftError> {
    parse_query_bytes_with_limits(src.as_bytes(), 0, QueryLimits::default(), true)
}

/// Parses the OR of multiple query strings (`sift_query_parse_any`).
pub fn parse_any(srcs: &[&str]) -> Result<Query, SiftError> {
    if srcs.is_empty() {
        return Err(SiftError::Syntax {
            msg: "empty query list".to_owned(),
        });
    }
    let lim = QueryLimits::default();
    let mut kids = Vec::new();
    let mut total_leaves = 0usize;
    let mut total_bytes = 0usize;
    for &s in srcs {
        total_bytes = total_bytes.saturating_add(s.len());
        if total_bytes > lim.query_any_bytes {
            return Err(SiftError::limit(
                "sift query array is too long",
                "Search fewer terms or split the query.",
            ));
        }
        let q = parse_query_bytes_with_limits(s.as_bytes(), total_leaves, lim, true)?;
        total_leaves = q.nleaves;
        add_child(&mut kids, q.root, QKind::Or);
    }
    Ok(Query {
        root: list_node(QKind::Or, kids),
        nleaves: total_leaves,
        analyzed: false,
        needs_recheck: false,
    })
}

// ---- Canonical Deparser ----

fn append_escaped_bytes(
    out: &mut Vec<u8>,
    s: &[u8],
    specials: &[u8],
    escape_space: bool,
    utf8: bool,
) {
    let mut i = 0usize;
    while i < s.len() {
        let l = if utf8 { char_len(&s[i..]) } else { 1 };
        if l == 1 && s[i] != 0 && ((escape_space && is_space(s[i])) || specials.contains(&s[i])) {
            out.push(b'\\');
        }
        out.extend_from_slice(&s[i..i + l]);
        i += l;
    }
}

fn append_word_bytes(out: &mut Vec<u8>, s: &[u8], utf8: bool) {
    if matches!(s, b"AND" | b"OR" | b"NOT") {
        out.push(b'\\');
    }
    append_escaped_bytes(out, s, WORD_SPECIALS, true, utf8);
}

fn deparse_node_bytes<F: Fn(f32) -> String>(
    out: &mut Vec<u8>,
    n: &QNode,
    parent: QKind,
    utf8: bool,
    fmt_f32: &F,
) {
    let boosted = n.boost != 1.0;
    let group = (n.kind == QKind::Not && boosted)
        || (matches!(n.kind, QKind::And | QKind::Or)
            && (boosted
                || parent == QKind::Not
                || parent == n.kind
                || (parent == QKind::And && n.kind == QKind::Or)));
    if group {
        out.push(b'(');
    }
    if n.field > 0
        && let Some(ref fname) = n.fieldname
    {
        out.extend_from_slice(fname.as_bytes());
        out.push(b':');
    }
    match n.kind {
        QKind::Term => append_word_bytes(out, &n.text, utf8),
        QKind::Prefix => {
            append_word_bytes(out, &n.text, utf8);
            out.push(b'*');
        }
        QKind::Wildcard => {
            let mut i = 0;
            while i < n.text.len() {
                if n.text[i] == b'\\' && i + 1 < n.text.len() {
                    out.push(b'\\');
                    out.push(n.text[i + 1]);
                    i += 2;
                } else if matches!(n.text[i], b'*' | b'?') {
                    out.push(n.text[i]);
                    i += 1;
                } else {
                    let l = if utf8 { char_len(&n.text[i..]) } else { 1 };
                    append_escaped_bytes(out, &n.text[i..i + l], WORD_SPECIALS, true, utf8);
                    i += l;
                }
            }
        }
        QKind::Fuzzy => {
            append_word_bytes(out, &n.text, utf8);
            out.push(b'~');
            out.extend_from_slice(n.fuzzy.to_string().as_bytes());
        }
        QKind::Regex => {
            out.push(b'/');
            let mut i = 0usize;
            while i < n.text.len() {
                let l = if n.text[i] == b'\\' && i + 1 < n.text.len() {
                    1 + if utf8 { char_len(&n.text[i + 1..]) } else { 1 }
                } else if utf8 {
                    char_len(&n.text[i..])
                } else {
                    1
                };
                if n.text[i] == b'/' {
                    out.push(b'\\');
                }
                out.extend_from_slice(&n.text[i..i + l]);
                i += l;
            }
            out.push(b'/');
        }
        QKind::Phrase => {
            out.push(b'"');
            if n.terms.is_empty() {
                append_escaped_bytes(out, &n.text, b"\"\\", false, utf8);
            } else {
                for (i, t) in n.terms.iter().enumerate() {
                    if i > 0 {
                        out.push(b' ');
                    }
                    append_escaped_bytes(out, t, b"\"\\", true, utf8);
                }
            }
            out.push(b'"');
        }
        QKind::And | QKind::Or => {
            let sep = if n.kind == QKind::And {
                b" AND ".as_slice()
            } else {
                b" OR ".as_slice()
            };
            for (i, ch) in n.children.iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(sep);
                }
                deparse_node_bytes(out, ch, n.kind, utf8, fmt_f32);
            }
        }
        QKind::Not => {
            out.extend_from_slice(b"NOT ");
            if let Some(ch) = n.children.first() {
                deparse_node_bytes(out, ch, QKind::Not, utf8, fmt_f32);
            }
        }
        QKind::Nothing => out.extend_from_slice(b"\"\""),
        QKind::All => out.extend_from_slice(b"NOT \"\""),
    }
    if group {
        out.push(b')');
    }
    if boosted {
        out.push(b'^');
        out.extend_from_slice(fmt_f32(n.boost).as_bytes());
    }
}

/// Deparses a query into raw bytes using a custom float formatter (for PG `float_to_shortest_decimal_buf`).
pub fn deparse_query_with_fmt<F: Fn(f32) -> String>(q: &Query, utf8: bool, fmt_f32: F) -> Vec<u8> {
    let mut out = Vec::new();
    deparse_node_bytes(&mut out, &q.root, QKind::Nothing, utf8, &fmt_f32);
    out
}

/// Deparses a query into canonical SiftQL text (`sift_query_deparse`).
pub fn deparse_query(q: &Query) -> String {
    let bytes = deparse_query_with_fmt(q, true, |f| format!("{f}"));
    String::from_utf8_lossy(&bytes).into_owned()
}
