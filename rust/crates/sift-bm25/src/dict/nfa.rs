//! 256-state bitset Thompson NFA for FST wildcard and regex intersection.
//!
//! Matches `src/bm25/dict/fst_nfa.c` byte-for-byte.

use crate::SIFT_MAX_TERM_BYTES;

// ---- 256-state bitset Thompson NFA (ported from src/bm25/dict/fst_nfa.c) ----

const NFA_MAX_STATES: usize = 256;
const NFA_WORDS: usize = NFA_MAX_STATES / 64;

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct NfaBits {
    words: [u64; NFA_WORDS],
}

impl NfaBits {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.words.iter().all(|&word| word == 0)
    }

    #[inline]
    pub(crate) fn has(&self, s: usize) -> bool {
        ((self.words[s >> 6] >> (s & 63)) & 1) != 0
    }

    #[inline]
    pub(crate) fn set(&mut self, s: usize) {
        self.words[s >> 6] |= 1u64 << (s & 63);
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum NfaKind {
    Eps,
    Byte,
    Accept,
}

#[derive(Copy, Clone, Debug)]
struct NfaState {
    kind: NfaKind,
    out1: i16,
    out2: i16,
    bm: [u8; 32],
}

impl Default for NfaState {
    fn default() -> Self {
        Self {
            kind: NfaKind::Eps,
            out1: -1,
            out2: -1,
            bm: [0u8; 32],
        }
    }
}

#[inline]
fn bm_set(bm: &mut [u8; 32], c: u8) {
    bm[(c >> 3) as usize] |= 1u8 << (c & 7);
}

#[inline]
fn bm_has(bm: &[u8; 32], c: u8) -> bool {
    ((bm[(c >> 3) as usize] >> (c & 7)) & 1) != 0
}

/// Pure-Rust 256-state Thompson NFA shared by `Fst::scan_wildcard`, `Fst::scan_regex`,
/// and `query::match_regex`.
#[derive(Clone, Debug)]
pub struct Nfa {
    st: Vec<NfaState>,
    pub(crate) start: usize,
    pub(crate) accept: usize,
}

impl Nfa {
    fn new() -> Self {
        Self {
            st: Vec::with_capacity(32),
            start: 0,
            accept: 0,
        }
    }

    fn add(&mut self, kind: NfaKind, out1: i16, out2: i16) -> Option<usize> {
        if self.st.len() >= NFA_MAX_STATES {
            return None;
        }
        let id = self.st.len();
        self.st.push(NfaState {
            kind,
            out1,
            out2,
            bm: [0u8; 32],
        });
        Some(id)
    }

    fn add_utf8_class(&mut self, next: i16, ascii_bm: Option<&[u8; 32]>) -> Option<usize> {
        if self.st.len() + 14 > NFA_MAX_STATES {
            return None;
        }
        let s1 = self.add(NfaKind::Byte, next, -1)?;
        if let Some(abm) = ascii_bm {
            self.st[s1].bm[..16].copy_from_slice(&abm[..16]);
        } else {
            self.st[s1].bm[..16].fill(0xFF);
        }
        let s2 = self.add_utf8_chain(0xC2..=0xDF, 1, next)?;
        let s3 = self.add_utf8_chain(0xE0..=0xEF, 2, next)?;
        let s4 = self.add_utf8_chain(0xF0..=0xF4, 3, next)?;
        let e1 = self.add(NfaKind::Eps, s1 as i16, s2 as i16)?;
        let e2 = self.add(NfaKind::Eps, s3 as i16, s4 as i16)?;
        self.add(NfaKind::Eps, e1 as i16, e2 as i16)
    }

    fn add_utf8_chain(
        &mut self,
        lead: std::ops::RangeInclusive<u8>,
        conts: usize,
        mut next: i16,
    ) -> Option<usize> {
        for _ in 0..conts {
            let st = self.add(NfaKind::Byte, next, -1)?;
            for c in 0x80u8..=0xBF {
                bm_set(&mut self.st[st].bm, c);
            }
            next = st as i16;
        }
        let head = self.add(NfaKind::Byte, next, -1)?;
        for c in lead {
            bm_set(&mut self.st[head].bm, c);
        }
        Some(head)
    }

    pub(crate) fn eps_closure(&self, set: &mut NfaBits) {
        let mut stk = [0usize; NFA_MAX_STATES];
        let mut top = 0usize;
        for wi in 0..NFA_WORDS {
            let mut m = set.words[wi];
            while m != 0 {
                if top < NFA_MAX_STATES {
                    stk[top] = wi * 64 + m.trailing_zeros() as usize;
                    top += 1;
                }
                m &= m - 1;
            }
        }
        while top > 0 {
            top -= 1;
            let s = stk[top];
            let st = self.st[s];
            if st.kind != NfaKind::Eps {
                continue;
            }
            if st.out1 >= 0 {
                let o1 = st.out1 as usize;
                if !set.has(o1) && top < NFA_MAX_STATES {
                    set.set(o1);
                    stk[top] = o1;
                    top += 1;
                }
            }
            if st.out2 >= 0 {
                let o2 = st.out2 as usize;
                if !set.has(o2) && top < NFA_MAX_STATES {
                    set.set(o2);
                    stk[top] = o2;
                    top += 1;
                }
            }
        }
    }

    pub(crate) fn step(&self, cur: &NfaBits, c: u8) -> NfaBits {
        let mut next = NfaBits::default();
        for wi in 0..NFA_WORDS {
            let mut m = cur.words[wi];
            while m != 0 {
                let s = wi * 64 + m.trailing_zeros() as usize;
                let st = self.st[s];
                if st.kind == NfaKind::Byte && bm_has(&st.bm, c) && st.out1 >= 0 {
                    next.set(st.out1 as usize);
                }
                m &= m - 1;
            }
        }
        if !next.is_empty() {
            self.eps_closure(&mut next);
        }
        next
    }

    /// Evaluates whether the entire byte slice `input` is accepted by this NFA.
    pub fn matches(&self, input: &[u8]) -> bool {
        let mut cur = NfaBits::default();
        cur.set(self.start);
        self.eps_closure(&mut cur);
        for &b in input {
            cur = self.step(&cur, b);
            if cur.is_empty() {
                return false;
            }
        }
        cur.has(self.accept)
    }

    /// Compiles a folded wildcard pattern (`*`, `?`, `\c`).
    pub(crate) fn compile_wildcard(pat: &[u8]) -> Option<Self> {
        let mut nfa = Self::new();
        nfa.accept = nfa.add(NfaKind::Accept, -1, -1)?;
        let mut tokens: Vec<(u8, u8)> = Vec::new();
        let mut rest = pat;
        while let Some((&b, tail)) = rest.split_first() {
            if tokens.len() >= SIFT_MAX_TERM_BYTES + 4 {
                return None;
            }
            if b == b'*' {
                if tokens.last().is_none_or(|&(k, _)| k != 1) {
                    tokens.push((1, 0));
                }
                rest = tail;
            } else if b == b'?' {
                tokens.push((2, 0));
                rest = tail;
            } else if b == b'\\'
                && let Some((&next_b, after)) = tail.split_first()
            {
                tokens.push((0, next_b));
                rest = after;
            } else {
                tokens.push((0, b));
                rest = tail;
            }
        }
        let mut cur = nfa.accept;
        for &(tk, tv) in tokens.iter().rev() {
            if tk == 0 {
                let s = nfa.add(NfaKind::Byte, cur as i16, -1)?;
                bm_set(&mut nfa.st[s].bm, tv);
                cur = s;
            } else if tk == 2 {
                cur = nfa.add_utf8_class(cur as i16, None)?;
            } else {
                let loop_s = nfa.add(NfaKind::Byte, -1, -1)?;
                let split = nfa.add(NfaKind::Eps, loop_s as i16, cur as i16)?;
                nfa.st[loop_s].bm.fill(0xFF);
                nfa.st[loop_s].out1 = split as i16;
                cur = split;
            }
        }
        nfa.start = cur;
        Some(nfa)
    }

    /// Compiles an anchored regular expression matching the `fst_nfa.c` subset.
    pub(crate) fn compile_regex(pat: &[u8]) -> Option<Self> {
        if pat.len() >= 2 && pat[0] == b'(' && pat[1] == b'?' {
            return None;
        }
        let mut i = 0usize;
        while let Some(&b) = pat.get(i) {
            if b == b'\\' && i + 1 < pat.len() {
                i += 2;
                continue;
            }
            if b == b'^' && i > 0 && !matches!(pat[i - 1], b'[' | b'(' | b'|') {
                return None;
            }
            if b == b'$' && i + 1 < pat.len() && !matches!(pat[i + 1], b')' | b'|') {
                return None;
            }
            i += 1;
        }
        let mut nfa = Self::new();
        nfa.accept = nfa.add(NfaKind::Accept, -1, -1)?;
        let mut rp = ReParser {
            pat,
            pos: 0,
            nfa: &mut nfa,
            ok: true,
        };
        let frag = rp.parse_alt();
        if !rp.ok || rp.pos != rp.pat.len() || frag.start < 0 {
            return None;
        }
        nfa.st[frag.end as usize].out1 = nfa.accept as i16;
        nfa.start = frag.start as usize;
        Some(nfa)
    }
}

#[derive(Copy, Clone)]
struct ReFrag {
    start: i16,
    end: i16,
}

struct ReParser<'a> {
    pat: &'a [u8],
    pos: usize,
    nfa: &'a mut Nfa,
    ok: bool,
}

fn utf8_seq_len(p: &[u8]) -> usize {
    if p.is_empty() {
        return 0;
    }
    let b0 = p[0];
    if (0xC2..=0xDF).contains(&b0) {
        if p.len() >= 2 && (p[1] & 0xC0) == 0x80 {
            return 2;
        }
        return 0;
    }
    if (0xE0..=0xEF).contains(&b0) {
        if p.len() >= 3
            && (p[1] & 0xC0) == 0x80
            && (p[2] & 0xC0) == 0x80
            && !(b0 == 0xE0 && p[1] < 0xA0)
            && !(b0 == 0xED && p[1] >= 0xA0)
        {
            return 3;
        }
        return 0;
    }
    if (0xF0..=0xF4).contains(&b0) {
        if p.len() >= 4
            && (p[1] & 0xC0) == 0x80
            && (p[2] & 0xC0) == 0x80
            && (p[3] & 0xC0) == 0x80
            && !(b0 == 0xF0 && p[1] < 0x90)
            && !(b0 == 0xF4 && p[1] >= 0x90)
        {
            return 4;
        }
        return 0;
    }
    0
}

fn bm_add_escape(bm: &mut [u8; 32], c: u8, non_ascii: &mut bool, ok: &mut bool) {
    match c {
        b'd' => {
            for x in b'0'..=b'9' {
                bm_set(bm, x);
            }
        }
        b'D' => {
            for x in 0u8..128 {
                if !x.is_ascii_digit() {
                    bm_set(bm, x);
                }
            }
            *non_ascii = true;
        }
        b'w' => {
            for x in 0u8..128 {
                if x.is_ascii_alphanumeric() || x == b'_' {
                    bm_set(bm, x);
                }
            }
        }
        b'W' => {
            for x in 0u8..128 {
                if !(x.is_ascii_alphanumeric() || x == b'_') {
                    bm_set(bm, x);
                }
            }
            *non_ascii = true;
        }
        b's' => {
            for &x in b" \t\n\r\x0C\x0B" {
                bm_set(bm, x);
            }
        }
        b'S' => {
            for x in 0u8..128 {
                if !b" \t\n\r\x0C\x0B".contains(&x) {
                    bm_set(bm, x);
                }
            }
            *non_ascii = true;
        }
        _ => {
            if c.is_ascii_alphanumeric() || c >= 0x80 {
                *ok = false;
            } else {
                bm_set(bm, c);
            }
        }
    }
}

impl ReParser<'_> {
    fn make_empty(&mut self) -> ReFrag {
        match self.nfa.add(NfaKind::Eps, -1, -1) {
            Some(s) => ReFrag {
                start: s as i16,
                end: s as i16,
            },
            None => {
                self.ok = false;
                ReFrag { start: -1, end: -1 }
            }
        }
    }

    fn make_byte_bm(&mut self, bm: &[u8; 32]) -> ReFrag {
        let Some(e) = self.nfa.add(NfaKind::Eps, -1, -1) else {
            self.ok = false;
            return ReFrag { start: -1, end: -1 };
        };
        let Some(s) = self.nfa.add(NfaKind::Byte, e as i16, -1) else {
            self.ok = false;
            return ReFrag { start: -1, end: -1 };
        };
        self.nfa.st[s].bm = *bm;
        ReFrag {
            start: s as i16,
            end: e as i16,
        }
    }

    fn make_utf8_class(&mut self, ascii_bm: Option<&[u8; 32]>) -> ReFrag {
        let Some(e) = self.nfa.add(NfaKind::Eps, -1, -1) else {
            self.ok = false;
            return ReFrag { start: -1, end: -1 };
        };
        let Some(s) = self.nfa.add_utf8_class(e as i16, ascii_bm) else {
            self.ok = false;
            return ReFrag { start: -1, end: -1 };
        };
        ReFrag {
            start: s as i16,
            end: e as i16,
        }
    }

    fn make_utf8_literal(&mut self, bytes: &[u8]) -> ReFrag {
        let Some(e) = self.nfa.add(NfaKind::Eps, -1, -1) else {
            self.ok = false;
            return ReFrag { start: -1, end: -1 };
        };
        let mut cur = e;
        for &b in bytes.iter().rev() {
            let Some(s) = self.nfa.add(NfaKind::Byte, cur as i16, -1) else {
                self.ok = false;
                return ReFrag { start: -1, end: -1 };
            };
            bm_set(&mut self.nfa.st[s].bm, b);
            cur = s;
        }
        ReFrag {
            start: cur as i16,
            end: e as i16,
        }
    }

    fn parse_class(&mut self) -> ReFrag {
        let mut bm = [0u8; 32];
        let mut neg = false;
        let mut has_non_ascii = false;
        if self.pos < self.pat.len() && self.pat[self.pos] == b'^' {
            neg = true;
            self.pos += 1;
        }
        if self.pos < self.pat.len() && self.pat[self.pos] == b']' {
            bm_set(&mut bm, b']');
            self.pos += 1;
        }
        while self.pos < self.pat.len() && self.pat[self.pos] != b']' {
            let cur = self.pat[self.pos];
            if (cur == b'['
                && self.pos + 1 < self.pat.len()
                && matches!(self.pat[self.pos + 1], b':' | b'.' | b'='))
                || cur >= 0x80
            {
                self.ok = false;
                return ReFrag { start: -1, end: -1 };
            }
            let c = if cur == b'\\' {
                if self.pos + 1 >= self.pat.len() {
                    self.ok = false;
                    return ReFrag { start: -1, end: -1 };
                }
                let esc = self.pat[self.pos + 1];
                self.pos += 2;
                if matches!(esc, b'd' | b'D' | b'w' | b'W' | b's' | b'S') {
                    bm_add_escape(&mut bm, esc, &mut has_non_ascii, &mut self.ok);
                    if !self.ok {
                        return ReFrag { start: -1, end: -1 };
                    }
                    continue;
                }
                if esc.is_ascii_alphanumeric() || esc >= 0x80 {
                    self.ok = false;
                    return ReFrag { start: -1, end: -1 };
                }
                esc
            } else {
                self.pos += 1;
                cur
            };
            if self.pos + 1 < self.pat.len()
                && self.pat[self.pos] == b'-'
                && self.pat[self.pos + 1] != b']'
            {
                self.pos += 1;
                let hi = if self.pat[self.pos] == b'\\' {
                    if self.pos + 1 >= self.pat.len() {
                        self.ok = false;
                        return ReFrag { start: -1, end: -1 };
                    }
                    let esc = self.pat[self.pos + 1];
                    self.pos += 2;
                    if esc.is_ascii_alphanumeric() || esc >= 0x80 {
                        self.ok = false;
                        return ReFrag { start: -1, end: -1 };
                    }
                    esc
                } else {
                    let ch = self.pat[self.pos];
                    if ch >= 0x80 {
                        self.ok = false;
                        return ReFrag { start: -1, end: -1 };
                    }
                    self.pos += 1;
                    ch
                };
                if hi < c {
                    self.ok = false;
                    return ReFrag { start: -1, end: -1 };
                }
                for x in c..=hi {
                    bm_set(&mut bm, x);
                }
            } else {
                bm_set(&mut bm, c);
            }
        }
        if self.pos >= self.pat.len() || self.pat[self.pos] != b']' {
            self.ok = false;
            return ReFrag { start: -1, end: -1 };
        }
        self.pos += 1;
        if neg {
            for b in &mut bm[..16] {
                *b = !*b;
            }
            has_non_ascii = !has_non_ascii;
        }
        if has_non_ascii {
            self.make_utf8_class(Some(&bm))
        } else {
            self.make_byte_bm(&bm)
        }
    }

    fn parse_atom(&mut self) -> ReFrag {
        if !self.ok || self.pos >= self.pat.len() {
            return self.make_empty();
        }
        let c = self.pat[self.pos];
        match c {
            b'(' => {
                self.pos += 1;
                if self.pos < self.pat.len() && self.pat[self.pos] == b'?' {
                    if self.pos + 1 < self.pat.len() && self.pat[self.pos + 1] == b':' {
                        self.pos += 2;
                    } else {
                        self.ok = false;
                        return ReFrag { start: -1, end: -1 };
                    }
                }
                let f = self.parse_alt();
                if !self.ok || self.pos >= self.pat.len() || self.pat[self.pos] != b')' {
                    self.ok = false;
                    return ReFrag { start: -1, end: -1 };
                }
                self.pos += 1;
                f
            }
            b'[' => {
                self.pos += 1;
                self.parse_class()
            }
            b'.' => {
                self.pos += 1;
                self.make_utf8_class(None)
            }
            b'^' | b'$' => {
                self.pos += 1;
                self.make_empty()
            }
            b'\\' => {
                self.pos += 1;
                if self.pos >= self.pat.len() {
                    self.ok = false;
                    return ReFrag { start: -1, end: -1 };
                }
                if self.pat[self.pos] >= 0x80 {
                    let mlen = utf8_seq_len(&self.pat[self.pos..]);
                    if mlen == 0 {
                        self.ok = false;
                        return ReFrag { start: -1, end: -1 };
                    }
                    let slice = &self.pat[self.pos..self.pos + mlen];
                    self.pos += mlen;
                    return self.make_utf8_literal(slice);
                }
                let mut bm = [0u8; 32];
                let mut non_ascii = false;
                let esc = self.pat[self.pos];
                self.pos += 1;
                bm_add_escape(&mut bm, esc, &mut non_ascii, &mut self.ok);
                if !self.ok {
                    return ReFrag { start: -1, end: -1 };
                }
                if non_ascii {
                    self.make_utf8_class(Some(&bm))
                } else {
                    self.make_byte_bm(&bm)
                }
            }
            c if c >= 0x80 => {
                let mlen = utf8_seq_len(&self.pat[self.pos..]);
                if mlen == 0 {
                    self.ok = false;
                    return ReFrag { start: -1, end: -1 };
                }
                let slice = &self.pat[self.pos..self.pos + mlen];
                self.pos += mlen;
                self.make_utf8_literal(slice)
            }
            _ => {
                let mut bm = [0u8; 32];
                self.pos += 1;
                bm_set(&mut bm, c);
                self.make_byte_bm(&bm)
            }
        }
    }

    fn parse_quant(&mut self) -> ReFrag {
        let f = self.parse_atom();
        if !self.ok || self.pos >= self.pat.len() {
            return f;
        }
        let q = self.pat[self.pos];
        if matches!(q, b'*' | b'+' | b'?') {
            self.pos += 1;
            if self.pos < self.pat.len() && self.pat[self.pos] == b'?' {
                self.pos += 1;
            }
            let Some(e) = self.nfa.add(NfaKind::Eps, -1, -1) else {
                self.ok = false;
                return f;
            };
            let Some(s) = self.nfa.add(NfaKind::Eps, f.start, e as i16) else {
                self.ok = false;
                return f;
            };
            if q == b'*' {
                self.nfa.st[f.end as usize].out1 = s as i16;
                return ReFrag {
                    start: s as i16,
                    end: e as i16,
                };
            }
            if q == b'+' {
                self.nfa.st[f.end as usize].out1 = s as i16;
                return ReFrag {
                    start: f.start,
                    end: e as i16,
                };
            }
            self.nfa.st[f.end as usize].out1 = e as i16;
            return ReFrag {
                start: s as i16,
                end: e as i16,
            };
        }
        if q == b'{' {
            self.ok = false;
        }
        f
    }

    fn parse_concat(&mut self) -> ReFrag {
        let mut acc: Option<ReFrag> = None;
        while self.ok && self.pos < self.pat.len() && !matches!(self.pat[self.pos], b'|' | b')') {
            let part = self.parse_quant();
            if !self.ok {
                return acc.unwrap_or(ReFrag { start: -1, end: -1 });
            }
            acc = Some(match acc {
                None => part,
                Some(prev) => {
                    self.nfa.st[prev.end as usize].out1 = part.start;
                    ReFrag {
                        start: prev.start,
                        end: part.end,
                    }
                }
            });
        }
        acc.unwrap_or_else(|| self.make_empty())
    }

    fn parse_alt(&mut self) -> ReFrag {
        let mut acc = self.parse_concat();
        while self.ok && self.pos < self.pat.len() && self.pat[self.pos] == b'|' {
            self.pos += 1;
            let rhs = self.parse_concat();
            if !self.ok {
                return acc;
            }
            let Some(s) = self.nfa.add(NfaKind::Eps, acc.start, rhs.start) else {
                self.ok = false;
                return acc;
            };
            let Some(e) = self.nfa.add(NfaKind::Eps, -1, -1) else {
                self.ok = false;
                return acc;
            };
            self.nfa.st[acc.end as usize].out1 = e as i16;
            self.nfa.st[rhs.end as usize].out1 = e as i16;
            acc = ReFrag {
                start: s as i16,
                end: e as i16,
            };
        }
        acc
    }
}
