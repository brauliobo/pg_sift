//! Portable document and query analyzer: Unicode 16.0 tokenization, ASCII fast path,
//! case/accent folding, Snowball English (Porter2) stemming, field/prefix synthetic terms,
//! long-term hashing, and position record encoding.
//!
//! Matches `src/bm25/analyze/{analyze.h,analyze.c,config.c,scan.h,stem.c,tables.h}` byte-for-byte.

pub mod config;
pub mod stem;
pub mod tables;

pub use config::{
    AnalyzerConfig, Stemmer, parse_and_validate_fields, parse_and_validate_fields_max,
};
use sift_abi::varint::put_varint;

use std::collections::HashMap;

use sift_host::SiftError;

use crate::varint::{FNV1A_64_INIT, fnv1a_64_update, term_hash64};
use crate::{
    SIFT_FIELD_BASE, SIFT_FIELD_SEP, SIFT_MAX_DL, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF, SIFT_PREFIX_SEP,
};

/// Bump on any change to tokenization, folding, stemming, or hashing output.
pub const SIFT_ANALYZER_VERSION: u8 = 2;
/// Position gap inserted across `SIFT_FIELD_SEP` boundaries.
pub const SIFT_FIELD_GAP: u32 = 65_536;
/// Length of the U+FFFF (3 bytes) + 16 hex digits tail on hashed overlong terms.
pub const SIFT_TERM_TAIL: usize = 3 + 16;
/// Maximum prefix bytes kept before the U+FFFF + 16 hex digits tail.
pub const SIFT_TERM_HEAD: usize = SIFT_MAX_TERM_BYTES - SIFT_TERM_TAIL;
/// Maximum field names byte length (`SIFT_FIELDS_BYTES`).
pub const SIFT_FIELDS_BYTES: usize = 128;

// Code point classes from tables (entry >> 13).
const C_WORD: u16 = 1;
const C_IDEO: u16 = 2;
const C_RI: u16 = 4;
const C_IGN: u16 = 5;
const C_MARK: u16 = 6;
const REC_MASK: u16 = 0x1FFF;

/// A token in a document token stream (`SiftToken`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Token {
    pub term: Vec<u8>,
    pub pos: u32,
    pub start: usize,
    pub end: usize,
}

/// Distinct term of an analyzed document (`SiftTermFreq`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TermFreq {
    pub term: Vec<u8>,
    pub tf: u8,
    pub hash: u32,
    pub pos: Vec<u8>,
}

/// Returns true if `term` starts with a synthetic control byte (`< b' '`).
#[inline]
pub fn is_synthetic_term(term: &[u8]) -> bool {
    term.first().is_some_and(|&b| b < b' ')
}

/// Returns the field control byte for 1-based `field` (`SIFT_FIELD_BYTE`).
#[inline]
pub const fn field_byte(field: u8) -> u8 {
    SIFT_FIELD_BASE + field - 1
}

/// Returns `Some(field_idx_0based)` if `b` is a field byte within `0..nfields`.
#[inline]
pub const fn field_term_index(b: u8, nfields: usize) -> Option<usize> {
    if b >= SIFT_FIELD_BASE
        && (b - SIFT_FIELD_BASE) as usize <= nfields.saturating_sub(1)
        && nfields > 0
    {
        Some((b - SIFT_FIELD_BASE) as usize)
    } else {
        None
    }
}

/// Encodes a word in 1-based `field` with a configurable `max_term_bytes` limit.
pub fn term_encode_field_lim(field: u8, word: &[u8], utf8: bool, max_term_bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity((1 + word.len()).min(max_term_bytes));
    out.push(field_byte(field));
    if word.len() < max_term_bytes {
        out.extend_from_slice(word);
        return out;
    }
    let h = fnv1a_64_update(FNV1A_64_INIT, word);
    let head = max_term_bytes.saturating_sub(SIFT_TERM_TAIL + 1).max(1);
    append_hashed_tail(&mut out, h, word, head, utf8);
    out
}

/// Encodes a word in 1-based `field` (`sift_term_encode_field`).
pub fn term_encode_field(field: u8, word: &[u8], utf8: bool) -> Vec<u8> {
    term_encode_field_lim(field, word, utf8, SIFT_MAX_TERM_BYTES)
}

fn append_hashed_tail(dst: &mut Vec<u8>, h: u64, head_bytes: &[u8], head_lim: usize, utf8: bool) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut cut = head_lim.min(head_bytes.len());
    while utf8 && cut > 0 && cut < head_bytes.len() && (head_bytes[cut] & 0xC0) == 0x80 {
        cut -= 1;
    }
    dst.extend_from_slice(&head_bytes[..cut]);
    dst.extend_from_slice(&[0xEF, 0xBF, 0xBF]);
    for i in 0..16 {
        let nib = ((h >> (60 - 4 * i)) & 0xF) as usize;
        dst.push(HEX[nib]);
    }
}

/// Computes per-field document lengths from an analyzed bag (`sift_field_dl`).
pub fn field_dl(terms: &[TermFreq], nfields: usize) -> Vec<u16> {
    let mut dl = vec![0u16; nfields];
    for t in terms {
        if let Some(fi) = t.term.first().and_then(|&b| field_term_index(b, nfields))
            && t.term.len() > 1
            && t.term[1] != SIFT_PREFIX_SEP
        {
            dl[fi] = dl[fi].saturating_add(u16::from(t.tf));
        }
    }
    dl
}

#[inline]
fn cp_info(cp: u32) -> u16 {
    let stage1_idx = (cp >> tables::SIFT_CP_SHIFT) as usize;
    let block = usize::from(tables::SIFT_CP_STAGE1[stage1_idx]);
    let idx =
        (block << tables::SIFT_CP_SHIFT) | ((cp as usize) & ((1 << tables::SIFT_CP_SHIFT) - 1));
    tables::cp_stage2(idx)
}

/// Decodes one UTF-8 scalar value under strict PostgreSQL rules (no overlongs,
/// surrogates, or values > U+10FFFF). Returns `(codepoint, byte_len)` or `None`.
#[inline]
pub fn utf8_decode(s: &[u8]) -> Option<(u32, usize)> {
    let c = *s.first()?;
    if !(0xC2..=0xF4).contains(&c) {
        return None;
    }
    let n = if c < 0xE0 {
        2
    } else if c < 0xF0 {
        3
    } else {
        4
    };
    if s.len() < n {
        return None;
    }
    let lo = match c {
        0xE0 => 0xA0,
        0xF0 => 0x90,
        _ => 0x80,
    };
    let hi = match c {
        0xED => 0x9F,
        0xF4 => 0x8F,
        _ => 0xBF,
    };
    if s[1] < lo || s[1] > hi {
        return None;
    }
    let mut cp = u32::from(c & (0x7F >> n));
    cp = (cp << 6) | u32::from(s[1] & 0x3F);
    for &b in &s[2..n] {
        if (b & 0xC0) != 0x80 {
            return None;
        }
        cp = (cp << 6) | u32::from(b & 0x3F);
    }
    Some((cp, n))
}

/// Portable BM25 text analyzer matching `SiftAnalyzer`.
#[derive(Clone, Debug)]
pub struct Analyzer {
    cfg: AnalyzerConfig,
    utf8: bool,
    mode: u8, // 0 none, 1 case, 2 accent, 3 both
    ascii: [u8; 128],
    positions: bool,
}

impl Analyzer {
    pub fn new(cfg: AnalyzerConfig) -> Self {
        Self::with_encoding(cfg, true)
    }

    pub fn with_encoding(cfg: AnalyzerConfig, utf8: bool) -> Self {
        let mode = u8::from(cfg.case_fold) | (u8::from(cfg.accent_fold) << 1);
        let mut ascii = [0u8; 128];
        for (c, slot) in ascii.iter_mut().enumerate() {
            let b = c as u8;
            if b.is_ascii_alphanumeric() {
                *slot = if cfg.case_fold {
                    b.to_ascii_lowercase()
                } else {
                    b
                };
            }
        }
        Self {
            cfg,
            utf8,
            mode,
            ascii,
            positions: false,
        }
    }

    #[inline]
    pub const fn config(&self) -> &AnalyzerConfig {
        &self.cfg
    }

    #[inline]
    pub const fn utf8(&self) -> bool {
        self.utf8
    }

    #[inline]
    pub const fn set_positions(&mut self, on: bool) {
        self.positions = on;
    }

    #[inline]
    pub const fn positions_enabled(&self) -> bool {
        self.positions
    }

    /// Scans the next token from `s[*off..]` into `dst` with optional external TS stemmer callback.
    /// Returns `Some(start)` or `None` at end of input; increments `*gap` for dropped stop words.
    pub fn scan_token_with_ts<F>(
        &self,
        s: &[u8],
        off: &mut usize,
        dst: &mut Vec<u8>,
        gap: &mut u32,
        mut ts_stem: Option<&mut F>,
    ) -> Option<usize>
    where
        F: FnMut(&mut [u8], usize) -> i32,
    {
        dst.clear();
        if self.cfg.keyword {
            if *off >= s.len() {
                return None;
            }
            let start = *off;
            *off = s.len();
            let (folded, _) = self.fold_term(s, self.cfg.case_fold || self.cfg.accent_fold);
            if folded.is_empty() {
                return None;
            }
            *dst = folded;
            return Some(start);
        }

        let mut i = *off;
        loop {
            dst.clear();
            let mut cap = SIFT_MAX_TERM_BYTES;

            while i < s.len() && s[i] < 0x80 && self.ascii[usize::from(s[i])] == 0 {
                i += 1;
            }
            if i >= s.len() {
                *off = i;
                return None;
            }
            let start = i;

            if s[i] < 0x80 {
                while i < s.len() && s[i] < 0x80 {
                    let f = self.ascii[usize::from(s[i])];
                    if f == 0 {
                        break;
                    }
                    if dst.len() < cap {
                        dst.push(f);
                    }
                    i += 1;
                }
                if i < s.len() && s[i] >= 0x80 {
                    self.scan_word_tail(s, &mut i, dst, &mut cap);
                }
            } else if !self.utf8 {
                self.scan_word_tail(s, &mut i, dst, &mut cap);
            } else {
                let Some((cp, clen)) = utf8_decode(&s[i..]) else {
                    i += 1;
                    continue;
                };
                let info = cp_info(cp);
                let cls = info >> 13;
                if cls == C_WORD || cls == C_MARK {
                    self.scan_word_tail(s, &mut i, dst, &mut cap);
                } else if (C_IDEO..=C_RI).contains(&cls) {
                    self.append_fold(info, &s[i..i + clen], dst, &mut cap);
                    i += clen;
                    if cls == C_RI
                        && let Some((cp2, clen2)) = utf8_decode(&s[i..])
                        && clen2 == 4
                    {
                        let info2 = cp_info(cp2);
                        if (info2 >> 13) == C_RI {
                            self.append_fold(info2, &s[i..i + 4], dst, &mut cap);
                            i += 4;
                        }
                    }
                    while i < s.len() && s[i] >= 0x80 {
                        let Some((cp2, clen2)) = utf8_decode(&s[i..]) else {
                            break;
                        };
                        let info2 = cp_info(cp2);
                        let cls2 = info2 >> 13;
                        if cls2 != C_MARK && cls2 != C_IGN {
                            break;
                        }
                        if cls == C_IDEO && cls2 == C_MARK {
                            self.append_fold(info2, &s[i..i + clen2], dst, &mut cap);
                        }
                        i += clen2;
                    }
                } else {
                    i += clen;
                    continue;
                }
            }

            if dst.len() == cap {
                let (folded, hashed) = self.fold_term(&s[start..i], true);
                if hashed {
                    *dst = folded;
                    *off = i;
                    return Some(start);
                }
            }
            if !dst.is_empty() {
                if let Some(ref mut cb) = ts_stem {
                    let mut arr = [0u8; 288];
                    let n = dst.len();
                    arr[..n].copy_from_slice(dst);
                    let m = cb(&mut arr, n);
                    if m < 0 {
                        *gap = gap.wrapping_add(1);
                        dst.clear();
                    } else {
                        let ml = m as usize;
                        dst.clear();
                        dst.extend_from_slice(&arr[..ml]);
                    }
                } else if self.stems() {
                    let mut arr = [0u8; 288];
                    let n = dst.len();
                    arr[..n].copy_from_slice(dst);
                    let m = stem::stem_en_fixpoint(&mut arr, n);
                    dst.truncate(m);
                    dst.copy_from_slice(&arr[..m]);
                }
            }
            if !dst.is_empty() {
                *off = i;
                return Some(start);
            }
        }
    }

    #[inline]
    pub fn section_gap_bytes(&self, between: &[u8]) -> u32 {
        self.section_gap(between)
    }

    #[inline]
    pub fn prefix_end_pos(&self, word: &[u8], prev: usize) -> usize {
        self.prefix_end(word, prev)
    }

    #[inline]
    fn stems(&self) -> bool {
        matches!(self.cfg.stemmer, Stemmer::En)
    }

    fn append_fold(&self, info: u16, src: &[u8], dst: &mut Vec<u8>, cap: &mut usize) {
        let rec = info & REC_MASK;
        let folded: &[u8] = if rec != 0 && self.mode != 0 {
            let off = usize::from(tables::fold_rec(
                usize::from(rec) * 3 + usize::from(self.mode) - 1,
            ));
            tables::fold_pool_slice(off)
        } else {
            src
        };
        if folded.len() > (*cap).saturating_sub(dst.len()) {
            *cap = dst.len();
        } else {
            dst.extend_from_slice(folded);
        }
    }

    fn fold_char(&self, s: &[u8], out: &mut Vec<u8>) -> usize {
        let b0 = s[0];
        if b0 < 0x80 {
            let f = self.ascii[usize::from(b0)];
            out.push(if f != 0 { f } else { b0 });
            return 1;
        }
        if !self.utf8 {
            out.push(b0);
            return 1;
        }
        let Some((cp, clen)) = utf8_decode(s) else {
            out.push(b0);
            return 1;
        };
        let info = cp_info(cp);
        let cls = info >> 13;
        if cls == C_WORD || cls == C_MARK || cls == C_IDEO {
            let mut cap = out.len() + tables::SIFT_FOLD_MAX_EXPAND * 4;
            self.append_fold(info, &s[..clen], out, &mut cap);
        } else if cls != C_IGN {
            out.extend_from_slice(&s[..clen]);
        }
        clen
    }

    fn fold_term(&self, raw: &[u8], fold: bool) -> (Vec<u8>, bool) {
        let mut head = Vec::with_capacity(SIFT_MAX_TERM_BYTES);
        let mut hash = FNV1A_64_INIT;
        let mut used = 0usize;
        if fold {
            let mut i = 0;
            let mut tmp = Vec::with_capacity(16);
            while i < raw.len() {
                tmp.clear();
                i += self.fold_char(&raw[i..], &mut tmp);
                if used < SIFT_MAX_TERM_BYTES {
                    let take = tmp.len().min(SIFT_MAX_TERM_BYTES - used);
                    head.extend_from_slice(&tmp[..take]);
                }
                used += tmp.len();
                hash = fnv1a_64_update(hash, &tmp);
            }
        } else {
            let take = raw.len().min(SIFT_MAX_TERM_BYTES);
            head.extend_from_slice(&raw[..take]);
            used = raw.len();
            hash = fnv1a_64_update(hash, raw);
        }
        if used > SIFT_MAX_TERM_BYTES {
            let mut out = Vec::with_capacity(SIFT_MAX_TERM_BYTES);
            append_hashed_tail(&mut out, hash, &head, SIFT_TERM_HEAD, self.utf8);
            (out, true)
        } else {
            (head, false)
        }
    }

    /// Scans the next token from `s[*off..]` into `dst`, updating `*off` and returning `Some(start)`.
    fn scan_token(&self, s: &[u8], off: &mut usize, dst: &mut Vec<u8>) -> Option<usize> {
        let mut gap = 0u32;
        self.scan_token_with_ts::<fn(&mut [u8], usize) -> i32>(s, off, dst, &mut gap, None)
    }

    fn scan_word_tail(&self, s: &[u8], i: &mut usize, dst: &mut Vec<u8>, cap: &mut usize) {
        while *i < s.len() {
            let b = s[*i];
            if b < 0x80 {
                let f = self.ascii[usize::from(b)];
                if f == 0 {
                    break;
                }
                if dst.len() < *cap {
                    dst.push(f);
                }
                *i += 1;
                continue;
            }
            if !self.utf8 {
                if dst.len() < *cap {
                    dst.push(b);
                }
                *i += 1;
                continue;
            }
            let Some((cp, clen)) = utf8_decode(&s[*i..]) else {
                break;
            };
            let info = cp_info(cp);
            let cls = info >> 13;
            if cls == C_WORD || cls == C_MARK {
                self.append_fold(info, &s[*i..*i + clen], dst, cap);
            } else if cls != C_IGN {
                break;
            }
            *i += clen;
        }
    }

    #[inline]
    fn section_gap(&self, between: &[u8]) -> u32 {
        if !self.cfg.fields.is_empty() && between.contains(&SIFT_FIELD_SEP) {
            SIFT_FIELD_GAP
        } else {
            0
        }
    }

    /// Full token stream with positions and byte offsets (`sift_analyze_tokens`).
    pub fn analyze_tokens(&self, text: &[u8]) -> Vec<Token> {
        let mut toks = Vec::new();
        let mut off = 0usize;
        let mut pos = 0u32;
        let mut scratch = Vec::with_capacity(64);
        loop {
            let prev = off;
            let Some(start) = self.scan_token(text, &mut off, &mut scratch) else {
                break;
            };
            pos = pos.wrapping_add(self.section_gap(&text[prev..start]));
            toks.push(Token {
                term: scratch.clone(),
                pos,
                start,
                end: off,
            });
            pos = pos.wrapping_add(1);
        }
        toks
    }

    /// Folds literal text without tokenizing or stemming (`sift_analyze_fold`).
    pub fn analyze_fold(&self, text: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        let mut i = 0;
        while i < text.len() {
            i += self.fold_char(&text[i..], &mut out);
        }
        out
    }

    fn prefix_end(&self, word: &[u8], prev: usize) -> usize {
        let mut end = prev + 1;
        while self.utf8 && end < word.len() && (word[end] & 0xC0) == 0x80 {
            end += 1;
        }
        end
    }

    /// Emits each synthetic prefix term of `term` (`SEP prefix` or `field SEP prefix`).
    pub fn for_each_prefix(&self, term: &[u8], mut emit: impl FnMut(&[u8])) {
        if term.is_empty() || self.cfg.prefix_len == 0 {
            return;
        }
        let nfields = self.cfg.fields.len();
        let (field, skip) = if field_term_index(term[0], nfields).is_some() {
            if term.len() > 1 && term[1] == SIFT_PREFIX_SEP {
                return;
            }
            (Some(term[0]), 1usize)
        } else if is_synthetic_term(term) {
            return;
        } else {
            (None, 0usize)
        };
        let word = &term[skip..];
        let mut pfx = Vec::with_capacity(2 + word.len());
        let mut prev = 0usize;
        for _ in 0..self.cfg.prefix_len {
            if prev >= word.len() {
                break;
            }
            let end = self.prefix_end(word, prev);
            pfx.clear();
            if let Some(fb) = field {
                pfx.push(fb);
            }
            pfx.push(SIFT_PREFIX_SEP);
            pfx.extend_from_slice(&word[..end]);
            emit(&pfx);
            prev = end;
        }
    }

    /// Produces a bag of distinct terms sorted by `(hash, bytes)` plus the document length `dl`
    /// saturated at `SIFT_MAX_DL` (`sift_analyze_doc`).
    pub fn analyze_doc(&self, text: &[u8]) -> (Vec<TermFreq>, u16) {
        self.analyze_doc_with_opts::<fn(&mut [u8], usize) -> i32>(
            text,
            None,
            usize::MAX,
            SIFT_MAX_TERM_BYTES,
            u32::from(SIFT_MAX_TF),
            u64::from(SIFT_MAX_DL),
        )
        .unwrap_or_else(|_| (Vec::new(), 0))
    }

    /// Configurable document bag analysis supporting external TS stemmer and runtime limits.
    pub fn analyze_doc_with_opts<F>(
        &self,
        text: &[u8],
        mut ts_stem: Option<&mut F>,
        max_terms: usize,
        max_term_bytes: usize,
        max_tf: u32,
        max_dl: u64,
    ) -> Result<(Vec<TermFreq>, u16), SiftError>
    where
        F: FnMut(&mut [u8], usize) -> i32,
    {
        struct BagEntry {
            hash64: u64,
            term: Vec<u8>,
            tf: u32,
            positions: Vec<u32>,
        }

        let nfields = self.cfg.fields.len();
        let explicit_pos = ts_stem.is_some() || nfields > 0;
        let mut map: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut bag: Vec<BagEntry> = Vec::new();
        let mut term_bytes_total = 0usize;
        let mut off = 0usize;
        let mut ntok = 0u64;
        let mut gaps = 0u64;
        let mut section = 0usize;
        let mut sep_pos = if nfields > 0 {
            text.iter().position(|&b| b == SIFT_FIELD_SEP)
        } else {
            None
        };
        let mut scratch = Vec::with_capacity(64);

        #[allow(clippy::too_many_arguments)]
        fn add_bag(
            map: &mut HashMap<Vec<u8>, usize>,
            bag: &mut Vec<BagEntry>,
            term_bytes_total: &mut usize,
            term: &[u8],
            tf: u32,
            pos: Option<u32>,
            max_terms: usize,
        ) -> Result<(), SiftError> {
            if let Some(&idx) = map.get(term) {
                bag[idx].tf = bag[idx].tf.saturating_add(tf);
                if let Some(p) = pos {
                    bag[idx].positions.push(p);
                }
                return Ok(());
            }
            if bag.len() >= max_terms {
                return Err(SiftError::Limit {
                    msg: format!("sift: document has more than {max_terms} distinct terms"),
                    detail: String::new(),
                    hint: "Index smaller documents.".to_owned(),
                });
            }
            if *term_bytes_total > (u32::MAX as usize).saturating_sub(term.len()) {
                return Err(SiftError::Limit {
                    msg: "sift: distinct term bytes of document exceed 4 GB".to_owned(),
                    detail: String::new(),
                    hint: "Index smaller documents.".to_owned(),
                });
            }
            let idx = bag.len();
            let owned = term.to_vec();
            let h64 = term_hash64(&owned);
            let mut positions = Vec::new();
            if let Some(p) = pos {
                positions.push(p);
            }
            *term_bytes_total += owned.len();
            map.insert(owned.clone(), idx);
            bag.push(BagEntry {
                hash64: h64,
                term: owned,
                tf,
                positions,
            });
            Ok(())
        }

        loop {
            let mut gap = 0u32;
            let Some(start) = self.scan_token_with_ts(
                text,
                &mut off,
                &mut scratch,
                &mut gap,
                ts_stem.as_deref_mut(),
            ) else {
                break;
            };
            if let Some(sp) = sep_pos
                && sp < start
            {
                gap = gap.wrapping_add(SIFT_FIELD_GAP);
                while let Some(sp2) = sep_pos {
                    if sp2 >= start || section >= nfields {
                        break;
                    }
                    section += 1;
                    sep_pos = text[sp2 + 1..]
                        .iter()
                        .position(|&b| b == SIFT_FIELD_SEP)
                        .map(|d| sp2 + 1 + d);
                }
                if section >= nfields {
                    sep_pos = None;
                }
            }
            let pos = if explicit_pos {
                gaps += u64::from(gap);
                (ntok + gaps) as u32
            } else {
                ntok as u32
            };
            let pos_opt = self.positions.then_some(pos);
            add_bag(
                &mut map,
                &mut bag,
                &mut term_bytes_total,
                &scratch,
                1,
                pos_opt,
                max_terms,
            )?;
            ntok += 1;
            if section < nfields {
                let fterm =
                    term_encode_field_lim((section + 1) as u8, &scratch, self.utf8, max_term_bytes);
                add_bag(
                    &mut map,
                    &mut bag,
                    &mut term_bytes_total,
                    &fterm,
                    1,
                    pos_opt,
                    max_terms,
                )?;
            }
        }

        if self.cfg.prefix_len > 0 {
            let nwords = bag.len();
            let mut prefixes: Vec<(Vec<u8>, u32)> = Vec::new();
            for entry in &bag[..nwords] {
                self.for_each_prefix(&entry.term, |pfx| {
                    prefixes.push((pfx.to_vec(), entry.tf));
                });
            }
            for (pfx, tf) in prefixes {
                add_bag(
                    &mut map,
                    &mut bag,
                    &mut term_bytes_total,
                    &pfx,
                    tf,
                    None,
                    max_terms,
                )?;
            }
        }

        let mut terms: Vec<TermFreq> = bag
            .into_iter()
            .map(|e| {
                let pos = if e.positions.is_empty() {
                    Vec::new()
                } else {
                    encode_pos_record(&e.positions)
                };
                TermFreq {
                    term: e.term,
                    tf: e.tf.min(max_tf) as u8,
                    hash: (e.hash64 >> 32) as u32,
                    pos,
                }
            })
            .collect();

        terms.sort_by(|a, b| a.hash.cmp(&b.hash).then_with(|| a.term.cmp(&b.term)));
        let dl = ntok.min(max_dl) as u16;
        Ok((terms, dl))
    }
}

/// Encodes ascending positions into the Sift LEB128 position record format:
/// `first << 1 | (n > 1)`, then `n - 2` if `n > 1`, then `gap - 1` for each subsequent position.
pub fn encode_pos_record(positions: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    if positions.is_empty() {
        return out;
    }
    let n = positions.len();
    put_varint(&mut out, (u64::from(positions[0]) << 1) | u64::from(n > 1));
    if n > 1 {
        put_varint(&mut out, (n - 2) as u64);
        let mut prev = positions[0];
        for &p in &positions[1..] {
            put_varint(
                &mut out,
                u64::from(p.saturating_sub(prev).saturating_sub(1)),
            );
            prev = p;
        }
    }
    out
}
