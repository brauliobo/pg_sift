//! LIKE / ILIKE pattern compiler and matcher with fast paths for exact, prefix,
//! suffix, contains, and prefix+suffix plus full UTF-8 `_` character-width and
//! Unicode case-folding support.

use sift_host::SiftError;

pub use crate::like_needle::{
    LikeNeedle, LikeShape, LikeVerdict, fold_ascii, has_high_byte, parse_like_shape,
};

use crate::like_needle::ascii_lower;

#[derive(Clone, Debug, Eq, PartialEq)]
enum LikeToken {
    Percent,
    Underscore,
    Literal(Vec<u8>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum LikePlan {
    MatchAll,
    Exact(LikeNeedle),
    Prefix(LikeNeedle),
    Suffix(LikeNeedle),
    Contains(LikeNeedle),
    PrefixSuffix {
        prefix: LikeNeedle,
        suffix: LikeNeedle,
    },
    General(Vec<LikeToken>),
}

/// Compiled SQL `LIKE` / `ILIKE` pattern with custom escape character,
/// fast paths, and full UTF-8 `_` character-width + Unicode case-folding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LikePattern {
    case_insensitive: bool,
    has_non_ascii_pat: bool,
    has_ik_pat: bool,
    shape: LikeShape,
    plan: LikePlan,
    tokens: Vec<LikeToken>,
}

impl LikePattern {
    /// Compiles a `LIKE` pattern with default SQL escape `'\\'`.
    pub fn compile_like(pattern: &str) -> Result<Self, SiftError> {
        Self::compile(pattern, false, Some('\\'))
    }

    /// Compiles an `ILIKE` pattern with default SQL escape `'\\'`.
    pub fn compile_ilike(pattern: &str) -> Result<Self, SiftError> {
        Self::compile(pattern, true, Some('\\'))
    }

    /// Compiles a `LIKE` or `ILIKE` pattern with an optional custom `escape` character.
    pub fn compile(
        pattern: &str,
        case_insensitive: bool,
        escape: Option<char>,
    ) -> Result<Self, SiftError> {
        let mut tokens: Vec<LikeToken> = Vec::new();
        let mut lit = Vec::new();
        let mut chars = pattern.chars();
        while let Some(ch) = chars.next() {
            if Some(ch) == escape {
                let Some(next) = chars.next() else {
                    return Err(SiftError::InvalidParam {
                        msg: "LIKE pattern must not end with escape character".to_owned(),
                    });
                };
                push_char_utf8(&mut lit, next);
            } else if ch == '%' {
                if !lit.is_empty() {
                    tokens.push(LikeToken::Literal(core::mem::take(&mut lit)));
                }
                if !matches!(tokens.last(), Some(LikeToken::Percent)) {
                    tokens.push(LikeToken::Percent);
                }
            } else if ch == '_' {
                if !lit.is_empty() {
                    tokens.push(LikeToken::Literal(core::mem::take(&mut lit)));
                }
                tokens.push(LikeToken::Underscore);
            } else {
                push_char_utf8(&mut lit, ch);
            }
        }
        if !lit.is_empty() {
            tokens.push(LikeToken::Literal(lit));
        }

        let has_non_ascii_pat = tokens.iter().any(|t| match t {
            LikeToken::Literal(b) => has_high_byte(b),
            _ => false,
        });

        let folded_tokens: Vec<LikeToken> = if case_insensitive {
            tokens
                .iter()
                .map(|t| match t {
                    LikeToken::Literal(b) => {
                        let mut out = vec![0u8; b.len()];
                        let _ = fold_ascii(b, &mut out);
                        LikeToken::Literal(out)
                    }
                    other => other.clone(),
                })
                .collect()
        } else {
            tokens
        };

        let has_ik_pat = case_insensitive
            && folded_tokens.iter().any(|t| match t {
                LikeToken::Literal(b) => b.iter().any(|&c| c == b'i' || c == b'k'),
                _ => false,
            });

        let (shape, plan) = match folded_tokens.as_slice() {
            [] => (
                LikeShape::Equal,
                LikePlan::Exact(LikeNeedle::from_folded(Vec::new(), case_insensitive)),
            ),
            [LikeToken::Percent] => (LikeShape::Other, LikePlan::MatchAll),
            [LikeToken::Literal(b)] => (
                LikeShape::Equal,
                LikePlan::Exact(LikeNeedle::from_folded(b.clone(), case_insensitive)),
            ),
            [LikeToken::Literal(b), LikeToken::Percent] => (
                LikeShape::Prefix,
                LikePlan::Prefix(LikeNeedle::from_folded(b.clone(), case_insensitive)),
            ),
            [LikeToken::Percent, LikeToken::Literal(b)] => (
                LikeShape::Suffix,
                LikePlan::Suffix(LikeNeedle::from_folded(b.clone(), case_insensitive)),
            ),
            [
                LikeToken::Percent,
                LikeToken::Literal(b),
                LikeToken::Percent,
            ] => (
                LikeShape::Contains,
                LikePlan::Contains(LikeNeedle::from_folded(b.clone(), case_insensitive)),
            ),
            [
                LikeToken::Literal(pre),
                LikeToken::Percent,
                LikeToken::Literal(suf),
            ] => (
                LikeShape::Other,
                LikePlan::PrefixSuffix {
                    prefix: LikeNeedle::from_folded(pre.clone(), case_insensitive),
                    suffix: LikeNeedle::from_folded(suf.clone(), case_insensitive),
                },
            ),
            _ => (LikeShape::Other, LikePlan::General(folded_tokens.clone())),
        };

        Ok(Self {
            case_insensitive,
            has_non_ascii_pat,
            has_ik_pat,
            shape,
            plan,
            tokens: folded_tokens,
        })
    }

    #[inline]
    pub const fn shape(&self) -> LikeShape {
        self.shape
    }

    #[inline]
    pub const fn is_case_insensitive(&self) -> bool {
        self.case_insensitive
    }

    /// Tests whether UTF-8 string `text` matches this compiled `LIKE`/`ILIKE` pattern.
    pub fn matches(&self, text: &str) -> bool {
        let bytes = text.as_bytes();
        if !self.case_insensitive || (!self.has_non_ascii_pat && !has_high_byte(bytes)) {
            return self.matches_fast_utf8_bytes(bytes);
        }
        self.matches_unicode_ci(text)
    }

    /// Fast byte-level tri-state filter matching C `sift_like_test` semantics.
    pub fn test_bytes(&self, bytes: &[u8]) -> LikeVerdict {
        if self.matches_fast_utf8_bytes(bytes) {
            return LikeVerdict::Yes;
        }
        if self.case_insensitive
            && has_high_byte(bytes)
            && (self.has_ik_pat || self.has_non_ascii_pat)
        {
            LikeVerdict::Maybe
        } else {
            LikeVerdict::No
        }
    }

    fn matches_fast_utf8_bytes(&self, hay: &[u8]) -> bool {
        match &self.plan {
            LikePlan::MatchAll => true,
            LikePlan::Exact(nd) => hay.len() == nd.len() && nd.matches_at(hay),
            LikePlan::Prefix(nd) => hay.len() >= nd.len() && nd.matches_at(&hay[..nd.len()]),
            LikePlan::Suffix(nd) => {
                hay.len() >= nd.len() && nd.matches_at(&hay[hay.len() - nd.len()..])
            }
            LikePlan::Contains(nd) => nd.find(hay).is_some(),
            LikePlan::PrefixSuffix { prefix, suffix } => {
                hay.len() >= prefix.len() + suffix.len()
                    && prefix.matches_at(&hay[..prefix.len()])
                    && suffix.matches_at(&hay[hay.len() - suffix.len()..])
            }
            LikePlan::General(tokens) => {
                match_tokens_utf8_bytes(tokens, hay, self.case_insensitive)
            }
        }
    }

    fn matches_unicode_ci(&self, text: &str) -> bool {
        let pat_units: Vec<UniToken> = self
            .tokens
            .iter()
            .flat_map(|t| match t {
                LikeToken::Percent => vec![UniToken::Percent],
                LikeToken::Underscore => vec![UniToken::Underscore],
                LikeToken::Literal(b) => {
                    let s = core::str::from_utf8(b).unwrap_or("");
                    s.chars()
                        .map(|c| UniToken::Char(unicode_fold_char(c)))
                        .collect()
                }
            })
            .collect();
        let hay_chars: Vec<char> = text.chars().map(unicode_fold_char).collect();
        match_uni_tokens(&pat_units, &hay_chars)
    }
}

#[inline]
fn push_char_utf8(buf: &mut Vec<u8>, ch: char) {
    let mut tmp = [0u8; 4];
    let s = ch.encode_utf8(&mut tmp);
    buf.extend_from_slice(s.as_bytes());
}

#[inline]
fn utf8_char_width(bytes: &[u8], pos: usize) -> usize {
    let b = bytes[pos];
    let w = if b < 0x80 {
        1
    } else if b < 0xE0 {
        2
    } else if b < 0xF0 {
        3
    } else {
        4
    };
    w.min(bytes.len() - pos)
}

fn match_tokens_utf8_bytes(tokens: &[LikeToken], hay: &[u8], fold: bool) -> bool {
    let mut ti = 0usize;
    let mut hi = 0usize;
    let mut star_ti: Option<usize> = None;
    let mut star_hi = 0usize;

    while hi < hay.len() {
        if ti < tokens.len() {
            match &tokens[ti] {
                LikeToken::Percent => {
                    star_ti = Some(ti);
                    star_hi = hi;
                    ti += 1;
                    continue;
                }
                LikeToken::Underscore => {
                    hi += utf8_char_width(hay, hi);
                    ti += 1;
                    continue;
                }
                LikeToken::Literal(lit) => {
                    if hi + lit.len() <= hay.len() && bytes_eq(&hay[hi..hi + lit.len()], lit, fold)
                    {
                        hi += lit.len();
                        ti += 1;
                        continue;
                    }
                }
            }
        }
        if let Some(st) = star_ti {
            star_hi += utf8_char_width(hay, star_hi);
            hi = star_hi;
            ti = st + 1;
        } else {
            return false;
        }
    }

    while ti < tokens.len() && matches!(tokens[ti], LikeToken::Percent) {
        ti += 1;
    }
    ti == tokens.len()
}

#[inline]
fn bytes_eq(hay: &[u8], pat_folded: &[u8], fold: bool) -> bool {
    if !fold {
        return hay == pat_folded;
    }
    for (&h, &p) in hay.iter().zip(pat_folded.iter()) {
        if ascii_lower(h) != p {
            return false;
        }
    }
    true
}

#[inline]
fn unicode_fold_char(c: char) -> char {
    if c == '\u{0130}' {
        return 'i';
    }
    if c == '\u{212A}' {
        return 'k';
    }
    c.to_lowercase().next().unwrap_or(c)
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum UniToken {
    Percent,
    Underscore,
    Char(char),
}

fn match_uni_tokens(pat: &[UniToken], hay: &[char]) -> bool {
    let mut pi = 0usize;
    let mut hi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_hi = 0usize;

    while hi < hay.len() {
        if pi < pat.len() {
            match pat[pi] {
                UniToken::Percent => {
                    star_pi = Some(pi);
                    star_hi = hi;
                    pi += 1;
                    continue;
                }
                UniToken::Underscore => {
                    hi += 1;
                    pi += 1;
                    continue;
                }
                UniToken::Char(pc) if hay[hi] == pc => {
                    hi += 1;
                    pi += 1;
                    continue;
                }
                UniToken::Char(_) => {}
            }
        }
        if let Some(sp) = star_pi {
            star_hi += 1;
            hi = star_hi;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < pat.len() && pat[pi] == UniToken::Percent {
        pi += 1;
    }
    pi == pat.len()
}
