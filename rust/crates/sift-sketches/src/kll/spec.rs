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
        let s = self.raw_name.as_bytes();
        let target = name.as_bytes();
        let (mut i, mut j) = (0usize, 0usize);
        while i < s.len() && j < target.len() {
            if s[i] != target[j] {
                return false;
            }
            i += if self.quoted && s[i] == b'"' { 2 } else { 1 };
            j += 1;
        }
        i == s.len() && j == target.len()
    }

    /// Parses `sketches = 'hll(a, b); kll(c, d(k=100))'`, optionally enforcing the
    /// per-part column caps (`enforce_cap == true` matches `sift_kll_spec_parse`
    /// with `cols == NULL`; `false` matches `cols != NULL`).
    pub fn parse_spec(opt: &'a str, enforce_cap: bool) -> Result<Vec<Self>, SiftError> {
        let b = opt.as_bytes();
        let mut p = skip_blank(b, 0);
        let mut cols: Vec<Self> = Vec::new();
        let mut nkll = 0usize;

        while p < b.len() {
            let kind_start = p;
            while p < b.len() && is_name_char(b[p]) {
                p += 1;
            }
            if p == kind_start {
                return Err(SiftError::Syntax {
                    msg: "expected hll(...) or kll(...)".to_owned(),
                });
            }
            let kind = &b[kind_start..p];
            let is_kll = kind == b"kll";
            if !is_kll && kind != b"hll" {
                return Err(SiftError::Syntax {
                    msg: "a sketch is hll(...) or kll(...)".to_owned(),
                });
            }
            p = skip_blank(b, p);
            if b.get(p) != Some(&b'(') {
                return Err(SiftError::Syntax {
                    msg: "a sketch kind is followed by its columns in parentheses".to_owned(),
                });
            }
            p += 1;
            loop {
                p = skip_blank(b, p);
                let mut k = KLL_K_DEFAULT;
                let quoted = b.get(p) == Some(&b'"');
                let raw_name: &'a str;
                if quoted {
                    p += 1;
                    let name_start = p;
                    while p < b.len() && (b[p] != b'"' || b.get(p + 1) == Some(&b'"')) {
                        p += if b[p] == b'"' { 2 } else { 1 };
                    }
                    if b.get(p) != Some(&b'"') || p == name_start {
                        return Err(SiftError::Syntax {
                            msg: "a quoted column name is not closed or is empty".to_owned(),
                        });
                    }
                    raw_name = &opt[name_start..p];
                    p += 1;
                } else {
                    let name_start = p;
                    while p < b.len() && is_name_char(b[p]) {
                        p += 1;
                    }
                    if p == name_start {
                        return Err(SiftError::Syntax {
                            msg: "expected a column name".to_owned(),
                        });
                    }
                    raw_name = &opt[name_start..p];
                }
                p = skip_blank(b, p);
                if b.get(p) == Some(&b'(') {
                    if is_kll {
                        parse_param_k(b, &mut p, &mut k).map_err(|msg| SiftError::Syntax {
                            msg: msg.to_owned(),
                        })?;
                    } else {
                        let mut depth = 0usize;
                        while p < b.len() {
                            if b[p] == b'(' {
                                depth += 1;
                            } else if b[p] == b')' {
                                depth -= 1;
                                if depth == 0 {
                                    p += 1;
                                    break;
                                }
                            }
                            p += 1;
                        }
                    }
                }
                if cols
                    .iter()
                    .any(|c| c.is_kll == is_kll && c.raw_name == raw_name)
                {
                    let msg = if is_kll {
                        "a column is listed once in kll(...)"
                    } else {
                        "a column is listed once in hll(...)"
                    };
                    return Err(SiftError::Syntax {
                        msg: msg.to_owned(),
                    });
                }
                if enforce_cap {
                    if cols.len() >= 2 * KLL_COLUMNS_PER_PART {
                        return Err(SiftError::Syntax {
                            msg: "sketches names too many columns".to_owned(),
                        });
                    }
                    if is_kll && nkll >= KLL_COLUMNS_PER_PART {
                        return Err(SiftError::Syntax {
                            msg: "sketches names too many kll columns".to_owned(),
                        });
                    }
                }
                cols.push(Self {
                    raw_name,
                    k,
                    is_kll,
                    quoted,
                });
                if is_kll {
                    nkll += 1;
                }
                p = skip_blank(b, p);
                if b.get(p) == Some(&b',') {
                    p += 1;
                    continue;
                }
                if b.get(p) != Some(&b')') {
                    return Err(SiftError::Syntax {
                        msg: "a column list ends with a closing parenthesis".to_owned(),
                    });
                }
                p += 1;
                break;
            }
            p = skip_blank(b, p);
            if matches!(b.get(p), Some(b';' | b',')) {
                p = skip_blank(b, p + 1);
            } else if p < b.len() {
                return Err(SiftError::Syntax {
                    msg: "sketches are separated by a semicolon".to_owned(),
                });
            }
        }
        Ok(cols)
    }
}

fn skip_blank(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\r') {
        i += 1;
    }
    i
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn parse_param_k(s: &[u8], pos: &mut usize, k: &mut u16) -> Result<(), &'static str> {
    let mut p = skip_blank(s, *pos + 1);
    if s.get(p) != Some(&b'k') {
        return Err("a column takes only the parameter k, as name(k=200)");
    }
    p = skip_blank(s, p + 1);
    if s.get(p) != Some(&b'=') {
        return Err("a column takes only the parameter k, as name(k=200)");
    }
    p = skip_blank(s, p + 1);
    let mut v = 0u32;
    let mut digits = 0usize;
    while p < s.len() && s[p].is_ascii_digit() {
        v = v.saturating_mul(10).saturating_add(u32::from(s[p] - b'0'));
        p += 1;
        digits += 1;
    }
    p = skip_blank(s, p);
    if digits == 0 || digits > 5 || s.get(p) != Some(&b')') {
        return Err("k must be a number, as name(k=200)");
    }
    if v < u32::from(KLL_K_MIN) || v > u32::from(KLL_K_MAX) {
        return Err("k must be between 64 and 1024");
    }
    *k = v as u16;
    *pos = p + 1;
    Ok(())
}

/// Parses `sketches = 'hll(a, b); kll(c, d(k=100))'` (exact parity with `sift_kll_spec_parse`
/// with cap enforcement).
pub fn parse_sketch_spec(opt: &str) -> Result<Vec<KllSpecCol<'_>>, SiftError> {
    KllSpecCol::parse_spec(opt, true)
}
