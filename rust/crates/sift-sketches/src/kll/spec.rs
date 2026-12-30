//! `sketches = 'hll(...); kll(...)'` option parser.

use sift_host::SiftError;

use super::{KLL_COLUMNS_PER_PART, KLL_K_DEFAULT, KLL_K_MAX, KLL_K_MIN};

/// Parsed column from the `sketches = 'hll(...); kll(...)'` option
/// (exact parity with `SiftKllSpecCol`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KllSpecCol<'a> {
    pub raw_name: &'a str,
    pub k: u16,
    pub is_kll: bool,
    pub quoted: bool,
}

impl<'a> KllSpecCol<'a> {
    /// Checks whether this spec column matches `name`, unescaping `""` in quoted names
    /// (exact parity with `sift_kll_spec_col_is`).
    pub fn matches_name(&self, name: &str) -> bool {
        let mut s = self.raw_name.as_bytes();
        let mut target = name.as_bytes();
        while let (Some(&sb), Some((&tb, ttail))) = (s.first(), target.split_first()) {
            if sb != tb {
                return false;
            }
            let step = if self.quoted && sb == b'"' { 2 } else { 1 };
            s = s.get(step..).unwrap_or(&[]);
            target = ttail;
        }
        s.is_empty() && target.is_empty()
    }

    /// Parses `sketches = 'hll(a, b); kll(c, d(k=100))'`, optionally enforcing the
    /// per-part column caps (`enforce_cap == true` matches `sift_kll_spec_parse`
    /// with `cols == NULL`; `false` matches `cols != NULL`).
    pub fn parse_spec(opt: &'a str, enforce_cap: bool) -> Result<Vec<Self>, SiftError> {
        let mut cur = Cursor(opt);
        cur.skip_ws();
        let mut cols: Vec<Self> = Vec::new();
        let mut nkll = 0usize;

        while !cur.0.is_empty() {
            let kind = cur.take_while(is_name_char);
            if kind.is_empty() {
                return Err(SiftError::syntax("expected hll(...) or kll(...)"));
            }
            let is_kll = match kind {
                "kll" => true,
                "hll" => false,
                _ => return Err(SiftError::syntax("a sketch is hll(...) or kll(...)")),
            };
            cur.skip_ws();
            if !cur.eat('(') {
                return Err(SiftError::syntax(
                    "a sketch kind is followed by its columns in parentheses",
                ));
            }
            loop {
                cur.skip_ws();
                let (raw_name, quoted) = if cur.eat('"') {
                    let name = cur.take_quoted()?;
                    (name, true)
                } else {
                    let name = cur.take_while(is_name_char);
                    if name.is_empty() {
                        return Err(SiftError::syntax("expected a column name"));
                    }
                    (name, false)
                };
                cur.skip_ws();
                let k = if cur.eat('(') {
                    if is_kll {
                        cur.parse_param_k()
                            .map_err(|msg| SiftError::syntax(msg.to_owned()))?
                    } else {
                        cur.skip_parens();
                        KLL_K_DEFAULT
                    }
                } else {
                    KLL_K_DEFAULT
                };
                if cols
                    .iter()
                    .any(|c| c.is_kll == is_kll && c.raw_name == raw_name)
                {
                    let msg = if is_kll {
                        "a column is listed once in kll(...)"
                    } else {
                        "a column is listed once in hll(...)"
                    };
                    return Err(SiftError::syntax(msg.to_owned()));
                }
                if enforce_cap {
                    if cols.len() >= 2 * KLL_COLUMNS_PER_PART {
                        return Err(SiftError::syntax("sketches names too many columns"));
                    }
                    if is_kll && nkll >= KLL_COLUMNS_PER_PART {
                        return Err(SiftError::syntax("sketches names too many kll columns"));
                    }
                }
                cols.push(Self {
                    raw_name,
                    k,
                    is_kll,
                    quoted,
                });
                nkll += usize::from(is_kll);
                cur.skip_ws();
                if cur.eat(',') {
                    continue;
                }
                if !cur.eat(')') {
                    return Err(SiftError::syntax(
                        "a column list ends with a closing parenthesis",
                    ));
                }
                break;
            }
            cur.skip_ws();
            if cur.eat(';') || cur.eat(',') {
                cur.skip_ws();
            } else if !cur.0.is_empty() {
                return Err(SiftError::syntax("sketches are separated by a semicolon"));
            }
        }
        Ok(cols)
    }
}

struct Cursor<'a>(&'a str);

impl<'a> Cursor<'a> {
    fn skip_ws(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\t', '\n', '\r']);
    }

    fn eat(&mut self, ch: char) -> bool {
        if let Some(rest) = self.0.strip_prefix(ch) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn take_while(&mut self, pred: impl Fn(u8) -> bool) -> &'a str {
        let len = self.0.as_bytes().iter().take_while(|&&b| pred(b)).count();
        let (head, tail) = self.0.split_at(len);
        self.0 = tail;
        head
    }

    fn take_quoted(&mut self) -> Result<&'a str, SiftError> {
        let b = self.0.as_bytes();
        let mut rest = b;
        while let Some(&ch) = rest.first() {
            if ch == b'"' && rest.get(1) != Some(&b'"') {
                break;
            }
            rest = rest.get(if ch == b'"' { 2 } else { 1 }..).unwrap_or(&[]);
        }
        let p = b.len() - rest.len();
        if b.get(p) != Some(&b'"') || p == 0 {
            return Err(SiftError::syntax(
                "a quoted column name is not closed or is empty",
            ));
        }
        let name = &self.0[..p];
        self.0 = &self.0[p + 1..];
        Ok(name)
    }

    fn skip_parens(&mut self) {
        let mut depth = 1usize;
        for (i, b) in self.0.as_bytes().iter().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.0 = &self.0[i + 1..];
                        return;
                    }
                }
                _ => {}
            }
        }
        self.0 = "";
    }

    fn parse_param_k(&mut self) -> Result<u16, &'static str> {
        self.skip_ws();
        if !self.eat('k') {
            return Err("a column takes only the parameter k, as name(k=200)");
        }
        self.skip_ws();
        if !self.eat('=') {
            return Err("a column takes only the parameter k, as name(k=200)");
        }
        self.skip_ws();
        let digits = self.take_while(|b| b.is_ascii_digit());
        self.skip_ws();
        if digits.is_empty() || digits.len() > 5 || !self.eat(')') {
            return Err("k must be a number, as name(k=200)");
        }
        let v: u32 = digits.parse().unwrap_or(u32::MAX);
        if v < u32::from(KLL_K_MIN) || v > u32::from(KLL_K_MAX) {
            return Err("k must be between 64 and 1024");
        }
        Ok(v as u16)
    }
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}
