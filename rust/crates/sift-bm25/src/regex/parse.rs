//! Recursive-descent parser for POSIX Advanced Regular Expressions (AREs).

use super::{
    AssertKind, CharClass, CharSet, Compiler, NCC, Node, NodeKind, RegexError, exec::ccis, lowc,
};

const CHR_MAX: u64 = 0x7fff_fffe;
const DUPMAX: i32 = 255;
const MAXDEPTH: usize = 100;

const CC_NAMES: [&str; NCC] = [
    "alnum", "alpha", "ascii", "blank", "cntrl", "digit", "graph", "lower", "print", "punct",
    "space", "upper", "xdigit", "word",
];

enum EscapeVal {
    Char(u32),
    Class(u8),
    Assert(AssertKind),
    Backref(usize),
}

#[inline]
fn is_digit(ch: Option<u32>) -> bool {
    matches!(ch, Some(c) if (b'0' as u32..=b'9' as u32).contains(&c))
}

#[inline]
fn is_alpha(ch: Option<u32>) -> bool {
    matches!(ch, Some(c) if ccis(CharClass::Alpha, c))
}

fn class_id(w: &[u32]) -> Option<usize> {
    CC_NAMES.iter().position(|name| {
        name.len() == w.len() && w.iter().zip(name.bytes()).all(|(&c, b)| c == u32::from(b))
    })
}

impl Compiler<'_> {
    fn mk(&mut self, kind: NodeKind, a: u32, kid: i32) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(Node {
            kind,
            a,
            min: 0,
            max: 0,
            kid,
            next: -1,
            lazy: false,
        });
        idx
    }

    #[inline]
    fn cur(&self) -> Option<u32> {
        self.s.get(self.pos).copied()
    }

    /// Returns the next character after skipping any `(?#...)` comments.
    fn look(&mut self) -> Option<u32> {
        while self.s.len() - self.pos >= 3
            && self.s[self.pos] == u32::from(b'(')
            && self.s[self.pos + 1] == u32::from(b'?')
            && self.s[self.pos + 2] == u32::from(b'#')
        {
            self.pos += 3;
            while self.pos < self.s.len() && self.s[self.pos] != u32::from(b')') {
                self.pos += 1;
            }
            if self.pos < self.s.len() {
                self.pos += 1;
            }
        }
        self.cur()
    }

    fn digits(&mut self, base: u64, min: usize, max: usize) -> Result<u32, RegexError> {
        let mut v: u64 = 0;
        let mut n = 0usize;
        for _ in 0..max {
            let Some(&ch) = self.s.get(self.pos) else {
                break;
            };
            let d = if (b'0' as u32..=b'9' as u32).contains(&ch) {
                u64::from(ch - u32::from(b'0'))
            } else if (ch | 32).wrapping_sub(u32::from(b'a')) < 6 {
                u64::from((ch | 32) - u32::from(b'a') + 10)
            } else {
                99
            };
            if d >= base {
                break;
            }
            v = v * base + d;
            if v > CHR_MAX {
                return Err(RegexError::EEscape);
            }
            n += 1;
            self.pos += 1;
        }
        if n < min {
            return Err(RegexError::EEscape);
        }
        Ok(v as u32)
    }

    /// Parses an escape sequence after `\`.
    fn escape(&mut self, inbr: bool) -> Result<EscapeVal, RegexError> {
        let Some(&ch) = self.s.get(self.pos) else {
            return Err(RegexError::EEscape);
        };
        self.pos += 1;
        match ch {
            0x61 /* 'a' */ => Ok(EscapeVal::Char(7)),
            0x62 /* 'b' */ => Ok(EscapeVal::Char(8)),
            0x42 /* 'B' */ => Ok(EscapeVal::Char(u32::from(b'\\'))),
            0x65 /* 'e' */ => Ok(EscapeVal::Char(27)),
            0x66 /* 'f' */ => Ok(EscapeVal::Char(12)),
            0x6e /* 'n' */ => Ok(EscapeVal::Char(10)),
            0x72 /* 'r' */ => Ok(EscapeVal::Char(13)),
            0x74 /* 't' */ => Ok(EscapeVal::Char(9)),
            0x76 /* 'v' */ => Ok(EscapeVal::Char(11)),
            0x63 /* 'c' */ => {
                let Some(&next) = self.s.get(self.pos) else {
                    return Err(RegexError::EEscape);
                };
                self.pos += 1;
                Ok(EscapeVal::Char(next & 0o37))
            }
            0x78 /* 'x' */ => Ok(EscapeVal::Char(self.digits(16, 1, 255)?)),
            0x75 /* 'u' */ => Ok(EscapeVal::Char(self.digits(16, 4, 4)?)),
            0x55 /* 'U' */ => Ok(EscapeVal::Char(self.digits(16, 8, 8)?)),
            0x64 | 0x44 | 0x73 | 0x53 | 0x77 | 0x57 /* d D s S w W */ => {
                Ok(EscapeVal::Class(ch as u8))
            }
            0x6d | 0x4d | 0x79 | 0x59 | 0x41 | 0x5a /* m M y Y A Z */ => {
                if inbr {
                    return Err(RegexError::EEscape);
                }
                let kind = match ch {
                    0x6d => AssertKind::Wbeg,
                    0x4d => AssertKind::Wend,
                    0x79 => AssertKind::Wb,
                    0x59 => AssertKind::Nwb,
                    0x41 => AssertKind::Bos,
                    _ => AssertKind::Eos,
                };
                Ok(EscapeVal::Assert(kind))
            }
            0x30 /* '0' */ => {
                self.pos -= 1;
                Ok(EscapeVal::Char(self.digits(8, 1, 3)?))
            }
            0x31..=0x39 /* '1'..='9' */ => {
                let save = self.pos;
                self.pos -= 1;
                let n = self.digits(10, 1, 255)? as usize;
                if self.pos == save || n <= self.ncap {
                    if inbr {
                        return Err(RegexError::EEscape);
                    }
                    return Ok(EscapeVal::Backref(n));
                }
                self.pos = save - 1;
                Ok(EscapeVal::Char(self.digits(8, 1, 3)?))
            }
            _ => {
                if is_alpha(Some(ch)) {
                    return Err(RegexError::EEscape);
                }
                Ok(EscapeVal::Char(ch))
            }
        }
    }

    fn new_set(&mut self) -> usize {
        let idx = self.sets.len();
        self.sets.push(CharSet {
            r0: self.rng.len() / 2,
            ..CharSet::default()
        });
        idx
    }

    fn add_range(&mut self, lo: u32, hi: u32) {
        self.rng.push(lo);
        self.rng.push(hi);
        if let Some(st) = self.sets.last_mut() {
            st.nr += 1;
        }
    }

    fn add_class(&mut self, letter: u8) {
        let cc = match lowc(u32::from(letter)) as u8 {
            b'd' => CharClass::Digit,
            b's' => CharClass::Space,
            _ => CharClass::Word,
        };
        let bit = 1u32 << (cc as u32);
        if let Some(st) = self.sets.last_mut() {
            if letter >= b'a' {
                st.cls |= bit;
            } else {
                st.ncls |= bit;
            }
        }
    }

    /// Parses one bracket element; returns `Some(ch)` for a character or `None` if a class was added.
    fn belem(&mut self, endpoint: bool) -> Result<Option<u32>, RegexError> {
        let ch = self.s[self.pos];
        if ch == u32::from(b'[') && self.pos + 1 < self.s.len() {
            let kind = self.s[self.pos + 1];
            if kind == u32::from(b':') || kind == u32::from(b'.') || kind == u32::from(b'=') {
                let name_start = self.pos + 2;
                let mut p = name_start;
                while p + 1 < self.s.len()
                    && !(self.s[p] == kind && self.s[p + 1] == u32::from(b']'))
                {
                    p += 1;
                }
                if p + 1 >= self.s.len() {
                    return Err(RegexError::EBrack);
                }
                let name = &self.s[name_start..p];
                self.pos = p + 2;
                if kind == u32::from(b':') {
                    let Some(k) = class_id(name) else {
                        return Err(RegexError::ECType);
                    };
                    if endpoint {
                        return Err(RegexError::ERange);
                    }
                    if let Some(st) = self.sets.last_mut() {
                        st.cls |= 1u32 << k;
                    }
                    return Ok(None);
                }
                if name.len() != 1 {
                    return Err(RegexError::ECollate);
                }
                let c0 = name[0];
                if kind == u32::from(b'=') {
                    if endpoint {
                        return Err(RegexError::ERange);
                    }
                    self.add_range(c0, c0);
                    return Ok(None);
                }
                return Ok(Some(c0));
            }
        }
        self.pos += 1;
        if ch != u32::from(b'\\') {
            return Ok(Some(ch));
        }
        match self.escape(true)? {
            EscapeVal::Char(v) => Ok(Some(v)),
            EscapeVal::Class(letter) => {
                if endpoint {
                    return Err(RegexError::ERange);
                }
                self.add_class(letter);
                Ok(None)
            }
            EscapeVal::Assert(_) | EscapeVal::Backref(_) => Err(RegexError::EEscape),
        }
    }

    fn bracket(&mut self) -> Result<usize, RegexError> {
        let si = self.new_set();
        let mut first = true;
        if self.cur() == Some(u32::from(b'^')) {
            self.sets[si].neg = true;
            self.pos += 1;
        }
        loop {
            let Some(ch) = self.cur() else {
                return Err(RegexError::EBrack);
            };
            if ch == u32::from(b']') && !first {
                self.pos += 1;
                return Ok(self.mk(NodeKind::Set, si as u32, -1));
            }
            if ch == u32::from(b'-')
                && !first
                && self.pos + 1 < self.s.len()
                && self.s[self.pos + 1] != u32::from(b']')
            {
                return Err(RegexError::ERange);
            }
            first = false;
            let Some(lo) = self.belem(false)? else {
                continue;
            };
            let mut hi = lo;
            if self.cur() == Some(u32::from(b'-'))
                && self.pos + 1 < self.s.len()
                && self.s[self.pos + 1] != u32::from(b']')
            {
                self.pos += 1;
                let Some(end_ch) = self.belem(true)? else {
                    return Err(RegexError::ERange);
                };
                if end_ch < lo {
                    return Err(RegexError::ERange);
                }
                hi = end_ch;
            }
            self.add_range(lo, hi);
        }
    }

    fn class_node(&mut self, letter: u8) -> usize {
        let si = self.new_set();
        self.add_class(letter);
        self.mk(NodeKind::Set, si as u32, -1)
    }

    fn escape_atom(&mut self, quant: &mut bool) -> Result<usize, RegexError> {
        match self.escape(false)? {
            EscapeVal::Char(v) => Ok(self.mk(NodeKind::Chr, v, -1)),
            EscapeVal::Backref(num) => {
                if self.nolook > 0 || num > self.ncap || !self.closed[num] {
                    return Err(RegexError::ESubReg);
                }
                self.backref = true;
                Ok(self.mk(NodeKind::Back, num as u32, -1))
            }
            EscapeVal::Class(letter) => Ok(self.class_node(letter)),
            EscapeVal::Assert(kind) => {
                *quant = false;
                Ok(self.mk(NodeKind::Assert, kind as u32, -1))
            }
        }
    }

    fn group(&mut self, quant: &mut bool) -> Result<usize, RegexError> {
        let mut lk: Option<u32> = None;
        let mut cap = 0usize;

        if self.cur() == Some(u32::from(b'?')) {
            self.pos += 1;
            let Some(&ch) = self.s.get(self.pos) else {
                return Err(RegexError::BadRpt);
            };
            self.pos += 1;
            match ch {
                0x3a /* ':' */ => {}
                0x3d /* '=' */ => lk = Some(0),
                0x21 /* '!' */ => lk = Some(1),
                0x3c /* '<' */ => {
                    let Some(&next) = self.s.get(self.pos) else {
                        return Err(RegexError::BadRpt);
                    };
                    if next != u32::from(b'=') && next != u32::from(b'!') {
                        return Err(RegexError::BadRpt);
                    }
                    self.pos += 1;
                    lk = Some(if next == u32::from(b'=') { 2 } else { 3 });
                }
                _ => return Err(RegexError::BadRpt),
            }
        } else if self.nolook == 0 {
            self.ncap += 1;
            cap = self.ncap;
            self.closed.push(false);
        }

        if lk.is_some() {
            self.nolook += 1;
            self.haslook = true;
        }
        let kid = self.alt()?;
        if self.look() != Some(u32::from(b')')) {
            return Err(RegexError::EParen);
        }
        self.pos += 1;
        if let Some(lk_kind) = lk {
            self.nolook -= 1;
            *quant = false;
            return Ok(self.mk(NodeKind::Look, lk_kind, kid as i32));
        }
        if cap == 0 {
            return Ok(kid);
        }
        self.closed[cap] = true;
        Ok(self.mk(NodeKind::Group, cap as u32, kid as i32))
    }

    fn atom(&mut self, quant: &mut bool) -> Result<usize, RegexError> {
        let ch = self.look().ok_or(RegexError::BadPat)?;
        *quant = true;
        self.pos += 1;
        match ch {
            0x28 /* '(' */ => self.group(quant),
            0x2e /* '.' */ => Ok(self.mk(NodeKind::Any, 0, -1)),
            0x5e | 0x24 /* '^' | '$' */ => {
                *quant = false;
                let kind = if ch == u32::from(b'^') {
                    AssertKind::Bol
                } else {
                    AssertKind::Eol
                };
                Ok(self.mk(NodeKind::Assert, kind as u32, -1))
            }
            0x5c /* '\\' */ => self.escape_atom(quant),
            0x5b /* '[' */ => {
                if self.s.len() - self.pos >= 6
                    && self.s[self.pos] == u32::from(b'[')
                    && self.s[self.pos + 1] == u32::from(b':')
                    && (self.s[self.pos + 2] == u32::from(b'<')
                        || self.s[self.pos + 2] == u32::from(b'>'))
                    && self.s[self.pos + 3] == u32::from(b':')
                    && self.s[self.pos + 4] == u32::from(b']')
                    && self.s[self.pos + 5] == u32::from(b']')
                {
                    *quant = false;
                    let kind = if self.s[self.pos + 2] == u32::from(b'<') {
                        AssertKind::Wbeg
                    } else {
                        AssertKind::Wend
                    };
                    self.pos += 6;
                    return Ok(self.mk(NodeKind::Assert, kind as u32, -1));
                }
                self.bracket()
            }
            _ => {
                if ch == u32::from(b'*')
                    || ch == u32::from(b'+')
                    || ch == u32::from(b'?')
                    || (ch == u32::from(b'{') && is_digit(self.cur()))
                {
                    return Err(RegexError::BadRpt);
                }
                Ok(self.mk(NodeKind::Chr, ch, -1))
            }
        }
    }

    fn number(&mut self) -> Result<i32, RegexError> {
        let mut n = 0i32;
        while let Some(c) = self.cur() {
            if !(b'0' as u32..=b'9' as u32).contains(&c) {
                break;
            }
            n = n * 10 + (c - u32::from(b'0')) as i32;
            if n > DUPMAX {
                return Err(RegexError::BadBr);
            }
            self.pos += 1;
        }
        Ok(n)
    }

    fn quant_start(&mut self) -> bool {
        let Some(ch) = self.look() else {
            return false;
        };
        ch == u32::from(b'*')
            || ch == u32::from(b'+')
            || ch == u32::from(b'?')
            || (ch == u32::from(b'{') && is_digit(self.s.get(self.pos + 1).copied()))
    }

    fn quantifier(&mut self) -> Result<Option<(i32, i32, bool)>, RegexError> {
        if !self.quant_start() {
            return Ok(None);
        }
        let ch = self.s[self.pos];
        self.pos += 1;
        let mut min = i32::from(ch == u32::from(b'+'));
        let mut max = if ch == u32::from(b'?') { 1 } else { -1 };
        if ch == u32::from(b'{') {
            min = self.number()?;
            max = min;
            if self.cur() == Some(u32::from(b',')) {
                self.pos += 1;
                max = if is_digit(self.cur()) {
                    self.number()?
                } else {
                    -1
                };
                if max >= 0 && max < min {
                    return Err(RegexError::BadBr);
                }
            }
            if self.cur() != Some(u32::from(b'}')) {
                return Err(RegexError::BadBr);
            }
            self.pos += 1;
        }
        let lazy = self.look() == Some(u32::from(b'?'));
        if lazy {
            self.pos += 1;
        }
        if self.quant_start() {
            return Err(RegexError::BadRpt);
        }
        Ok(Some((min, max, lazy)))
    }

    fn piece(&mut self) -> Result<usize, RegexError> {
        let mut quant = false;
        let n = self.atom(&mut quant)?;
        let Some((min, max, lazy)) = self.quantifier()? else {
            return Ok(n);
        };
        if !quant {
            return Err(RegexError::BadRpt);
        }
        let rep = self.mk(NodeKind::Rep, 0, n as i32);
        self.nodes[rep].min = min;
        self.nodes[rep].max = max;
        self.nodes[rep].lazy = lazy;
        Ok(rep)
    }

    fn wrap(&mut self, kind: NodeKind, first: i32) -> usize {
        if first < 0 {
            self.mk(NodeKind::Empty, 0, -1)
        } else if self.nodes[first as usize].next < 0 {
            first as usize
        } else {
            self.mk(kind, 0, first)
        }
    }

    fn cat(&mut self) -> Result<usize, RegexError> {
        let mut first: i32 = -1;
        let mut last: i32 = -1;
        while let Some(ch) = self.look() {
            if ch == u32::from(b'|') || ch == u32::from(b')') {
                break;
            }
            let n = self.piece()? as i32;
            if last < 0 {
                first = n;
            } else {
                self.nodes[last as usize].next = n;
            }
            last = n;
        }
        Ok(self.wrap(NodeKind::Cat, first))
    }

    pub(crate) fn alt(&mut self) -> Result<usize, RegexError> {
        self.depth += 1;
        if self.depth > MAXDEPTH {
            return Err(RegexError::ETooBig);
        }
        let first = self.cat()? as i32;
        let mut last = first;
        while self.look() == Some(u32::from(b'|')) {
            self.pos += 1;
            let n = self.cat()? as i32;
            self.nodes[last as usize].next = n;
            last = n;
        }
        self.depth -= 1;
        Ok(self.wrap(NodeKind::Alt, first))
    }

    /// Parses leading embedded options `(?cimnpstw)`.
    pub(crate) fn options(&mut self) -> Result<(), RegexError> {
        if !(self.s.len() - self.pos >= 3
            && self.s[self.pos] == u32::from(b'(')
            && self.s[self.pos + 1] == u32::from(b'?')
            && is_alpha(Some(self.s[self.pos + 2])))
        {
            return Ok(());
        }
        self.pos += 2;
        while let Some(ch) = self.cur() {
            if !is_alpha(Some(ch)) {
                break;
            }
            match ch {
                0x63 /* 'c' */ => self.icase = false,
                0x69 /* 'i' */ => self.icase = true,
                0x6d | 0x6e /* 'm' | 'n' */ => {
                    self.nlstop = true;
                    self.nlanch = true;
                }
                0x70 /* 'p' */ => {
                    self.nlstop = true;
                    self.nlanch = false;
                }
                0x73 /* 's' */ => {
                    self.nlstop = false;
                    self.nlanch = false;
                }
                0x74 /* 't' */ => {}
                0x77 /* 'w' */ => {
                    self.nlstop = false;
                    self.nlanch = true;
                }
                _ => return Err(RegexError::BadOpt),
            }
            self.pos += 1;
        }
        if self.cur() != Some(u32::from(b')')) {
            return Err(RegexError::BadOpt);
        }
        self.pos += 1;
        Ok(())
    }
}
