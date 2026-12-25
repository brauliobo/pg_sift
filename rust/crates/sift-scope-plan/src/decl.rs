//! Scope option declaration parser (`WITH (scope = 'key: fk -> rel(m, k) ...')`),
//! mirroring `src/col/scope/parse.c`.

use std::fmt;

use sift_plan_ir::SCOPE_MAX_PER_INDEX;

/// Byte span inside the scope option string.
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// Structured parse error with byte span.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (at byte {}..{})",
            self.message, self.span.start, self.span.end
        )
    }
}

impl std::error::Error for ParseError {}

/// One relation reference inside a scope declaration (`SiftScopeRel`).
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub struct ScopeRelDecl {
    pub schema: Option<String>,
    pub name: String,
    pub col_a: String,
    pub col_b: String,
    pub index_name: Option<String>,
}

/// Single parsed scope declaration (`SiftScopeSpec`).
#[derive(Clone, PartialEq, Debug)]
pub struct ScopeDecl {
    pub key_name: String,
    pub fk: String,
    pub rel: ScopeRelDecl,
    pub joined: Option<ScopeRelDecl>,
    pub via: Option<ScopeRelDecl>,
    pub cols: Vec<String>,
    pub max_multiplicity: Option<f64>,
    pub raw_text: String,
}

impl ScopeDecl {
    /// Returns `true` for a 2-hop scope (`| rel2(v, k) via vrel(v, m)`).
    #[inline]
    pub fn is_two_hop(&self) -> bool {
        self.joined.is_some() && self.via.is_some()
    }

    /// Number of journals required (`1` for 1-hop, `3` for 2-hop).
    #[inline]
    pub fn journal_count(&self) -> usize {
        if self.is_two_hop() { 3 } else { 1 }
    }
}

struct Cursor<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    const fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        let trimmed = self
            .rest()
            .trim_start_matches(|c: char| c.is_ascii_whitespace());
        self.pos = self.src.len() - trimmed.len();
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn err(&self, start: usize, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            span: Span {
                start,
                end: self.pos.max(start),
            },
        }
    }

    fn starts_with_keyword(&self, kw: &str) -> bool {
        let r = self.rest();
        if !r.starts_with(kw) {
            return false;
        }
        r.as_bytes()
            .get(kw.len())
            .is_some_and(|b| b.is_ascii_whitespace())
    }

    fn starts_with_fn_kw(&self, kw: &str) -> bool {
        let r = self.rest();
        if !r.starts_with(kw) {
            return false;
        }
        r[kw.len()..]
            .trim_start_matches(|c: char| c.is_ascii_whitespace())
            .starts_with('(')
    }

    fn read_ident(&mut self) -> Result<String, ParseError> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some(b'"') {
            self.pos += 1;
            let mut out = String::new();
            let bytes = self.src.as_bytes();
            let mut closed = false;
            while self.pos < bytes.len() {
                if bytes[self.pos] == b'"' {
                    if self.pos + 1 < bytes.len() && bytes[self.pos + 1] == b'"' {
                        out.push('"');
                        self.pos += 2;
                        continue;
                    }
                    self.pos += 1;
                    closed = true;
                    break;
                }
                let Some(ch) = self.rest().chars().next() else {
                    break;
                };
                out.push(ch);
                self.pos += ch.len_utf8();
            }
            if !closed || out.is_empty() {
                return Err(self.err(start, "a quoted name is not closed or is empty"));
            }
            return Ok(out);
        }

        let bytes = self.src.as_bytes();
        let Some(&first) = bytes.get(self.pos) else {
            return Err(self.err(start, "a name is expected here"));
        };
        if !(first.is_ascii_alphabetic() || first == b'_' || (first & 0x80) != 0) {
            return Err(self.err(start, "a name is expected here"));
        }
        let mut out = String::new();
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if (b & 0x80) != 0 {
                let Some(ch) = self.rest().chars().next() else {
                    break;
                };
                out.push(ch);
                self.pos += ch.len_utf8();
            } else if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                out.push(b.to_ascii_lowercase() as char);
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn read_qualified(&mut self) -> Result<(Option<String>, String), ParseError> {
        let first = self.read_ident()?;
        self.skip_ws();
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let second = self.read_ident()?;
            Ok((Some(first), second))
        } else {
            Ok((None, first))
        }
    }

    fn expect_byte(
        &mut self,
        expected: u8,
        msg: impl FnOnce() -> String,
    ) -> Result<(), ParseError> {
        self.skip_ws();
        if self.peek() != Some(expected) {
            return Err(self.err(self.pos, msg()));
        }
        self.pos += 1;
        Ok(())
    }

    fn parse_rel(&mut self, role_a: &str, role_b: &str) -> Result<ScopeRelDecl, ParseError> {
        self.skip_ws();
        let (schema, name) = self.read_qualified()?;
        self.expect_byte(b'(', || {
            format!(
                "expected '(' and the {role_a} and {role_b} columns of the relation after its name"
            )
        })?;
        let col_a = self.read_ident()?;
        self.expect_byte(b',', || {
            format!("expected ',' and the {role_b} column after the {role_a} column")
        })?;
        let col_b = self.read_ident()?;
        self.expect_byte(b')', || {
            format!(
                "expected ')' after the {role_b} column: a scope is a member column and a scope key column"
            )
        })?;
        self.skip_ws();
        let index_name = if self.starts_with_keyword("using") {
            self.pos += 5;
            let idx = self.read_ident()?;
            self.skip_ws();
            Some(idx)
        } else {
            None
        };
        Ok(ScopeRelDecl {
            schema,
            name,
            col_a,
            col_b,
            index_name,
        })
    }

    fn parse_cols(&mut self) -> Result<Vec<String>, ParseError> {
        self.pos += 4; // "cols"
        self.skip_ws();
        self.pos += 1; // '('
        let mut cols = Vec::new();
        loop {
            let col = self.read_ident()?;
            cols.push(col);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b')') => {
                    self.pos += 1;
                    self.skip_ws();
                    return Ok(cols);
                }
                _ => {
                    return Err(self.err(
                        self.pos,
                        "expected ',' or ')' in cols(..), the list of the columns the scope segments keep",
                    ));
                }
            }
        }
    }

    fn parse_max_multiplicity(&mut self) -> Result<f64, ParseError> {
        self.pos += 16; // "max_multiplicity"
        self.skip_ws();
        self.pos += 1; // '('
        self.skip_ws();
        let start = self.pos;
        let bytes = self.src.as_bytes();
        while self.pos < bytes.len()
            && !bytes[self.pos].is_ascii_whitespace()
            && bytes[self.pos] != b')'
        {
            self.pos += 1;
        }
        let num_str = &self.src[start..self.pos];
        let val = num_str.parse::<f64>().map_err(|_| {
            self.err(
                start,
                "expected a number from 1 to 1000000 in max_multiplicity(..), the most entries a row the scope accepts",
            )
        })?;
        if !(1.0..=1_000_000.0).contains(&val) {
            return Err(self.err(
                start,
                "expected a number from 1 to 1000000 in max_multiplicity(..), the most entries a row the scope accepts",
            ));
        }
        self.skip_ws();
        if self.peek() != Some(b')') {
            return Err(self.err(
                self.pos,
                "expected ')' after the number in max_multiplicity(..)",
            ));
        }
        self.pos += 1;
        self.skip_ws();
        Ok(val)
    }

    fn parse_one(&mut self) -> Result<ScopeDecl, ParseError> {
        self.skip_ws();
        let start = self.pos;
        let key_name = self.read_ident()?;
        self.skip_ws();
        if self.peek() != Some(b':') {
            return Err(self.err(self.pos, "expected ':' after the name of the derived key"));
        }
        self.pos += 1;
        let fk = self.read_ident()?;
        self.skip_ws();
        if !self.rest().starts_with("->") {
            return Err(self.err(
                self.pos,
                "expected '->' after the column of this index that holds the member key",
            ));
        }
        self.pos += 2;
        let rel = self.parse_rel("member", "scope key")?;

        let (joined, via) = if self.peek() == Some(b'|') {
            self.pos += 1;
            let j = self.parse_rel("via", "scope key")?;
            if !self.starts_with_keyword("via") {
                return Err(self.err(
                    self.pos,
                    "expected 'via' and the relation that pairs the via column with the member after the second path",
                ));
            }
            self.pos += 3;
            let v = self.parse_rel("via", "member")?;
            (Some(j), Some(v))
        } else {
            (None, None)
        };

        let mut cols = Vec::new();
        let mut max_multiplicity = None;
        loop {
            if cols.is_empty() && self.starts_with_fn_kw("cols") {
                cols = self.parse_cols()?;
            } else if max_multiplicity.is_none() && self.starts_with_fn_kw("max_multiplicity") {
                max_multiplicity = Some(self.parse_max_multiplicity()?);
            } else {
                break;
            }
        }

        let raw_text = self.src[start..self.pos].trim().to_owned();
        Ok(ScopeDecl {
            key_name,
            fk,
            rel,
            joined,
            via,
            cols,
            max_multiplicity,
            raw_text,
        })
    }
}

/// Parses a `WITH (scope = '...')` option string into up to `SCOPE_MAX_PER_INDEX`
/// validated [`ScopeDecl`]s (`sift_scope_parse`).
///
/// Returns `Ok(Vec::new())` for `""` or `"off"`.
pub fn parse_scope_option(text: &str) -> Result<Vec<ScopeDecl>, ParseError> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "off" {
        return Ok(Vec::new());
    }
    parse_scope_option_strict(text)
}

/// Strictly parses one or more semicolon-separated scope declarations without
/// treating `""` or `"off"` as an empty list (matches C `sift_scope_parse`).
pub fn parse_scope_option_strict(text: &str) -> Result<Vec<ScopeDecl>, ParseError> {
    let mut cur = Cursor::new(text);
    let mut out = Vec::new();
    loop {
        if out.len() >= SCOPE_MAX_PER_INDEX {
            return Err(cur.err(
                cur.pos,
                format!("too many scopes ({SCOPE_MAX_PER_INDEX} at most in an index)"),
            ));
        }
        let decl = cur.parse_one()?;
        if out.iter().any(|s: &ScopeDecl| s.key_name == decl.key_name) {
            return Err(cur.err(
                cur.pos,
                format!(
                    "the derived key \"{}\" is declared twice: each scope has a name of its own",
                    decl.key_name
                ),
            ));
        }
        out.push(decl);
        cur.skip_ws();
        match cur.peek() {
            Some(b';') => {
                cur.pos += 1;
            }
            None => return Ok(out),
            Some(_) => return Err(cur.err(cur.pos, "unexpected text after the scope")),
        }
    }
}
