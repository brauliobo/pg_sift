//! POSIX Advanced Regular Expression (ARE) engine for embedded hosts (SQLite & MariaDB).
//!
//! Matches PostgreSQL's `pg_regcomp`/`pg_regexec`/`pg_regprefix` semantics in the C collation:
//! - ASCII-only character classes and case folding
//! - Literals, `.`, bracket expressions (`[:class:]`, `[.c.]`, `[=c=]`, ranges, escapes)
//! - Escapes (`\d\D\s\S\w\W`, `\a\b\B\cX\e\f\n\r\t\v\xH..\uHHHH\UHHHHHHHH\0\ooo`)
//! - Anchors (`^`, `$`, `\A`, `\Z`), word boundaries (`\m`, `\M`, `\y`, `\Y`, `[[:<:]]`, `[[:>:]]`)
//! - Capturing/non-capturing groups, lookahead/lookbehind, `(?#comments)`, alternation,
//!   quantifiers (`*`, `+`, `?`, `{n}`, `{n,}`, `{n,m}`) and lazy forms, back-references,
//!   leading embedded options `(?cimnpstw)`
//! - Linear-time `O(n*m)` execution for patterns without back-references via state memoization,
//!   and bounded step budget for patterns with back-references.

mod exec;
mod parse;

pub use exec::RegMatch;

/// Pattern contains a back-reference (`re_info` bit).
pub const REG_UBACKREF: i64 = 0x0001;
/// Compile flag: POSIX Advanced Regular Expression syntax (required).
pub const REG_ADVANCED: i32 = 0x0001;
/// Compile flag: do not report subexpression match positions.
pub const REG_NOSUB: i32 = 0x0002;

/// Return code: match succeeded / compilation succeeded.
pub const REG_OKAY: i32 = 0;
/// Return code: failed to match / no mandatory prefix.
pub const REG_NOMATCH: i32 = 1;
/// Return code: `prefix()` returned an exact literal match.
pub const REG_EXACT: i32 = 2;
/// Return code: `prefix()` returned a mandatory prefix.
pub const REG_PREFIX: i32 = 3;

const MAXPROG: usize = 1 << 16;

/// Error codes matching PostgreSQL's `regex.h` numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RegexError {
    NoMatch = 1,
    BadPat = 2,
    ECollate = 3,
    ECType = 4,
    EEscape = 5,
    ESubReg = 6,
    EBrack = 7,
    EParen = 8,
    EBrace = 9,
    BadBr = 10,
    ERange = 11,
    ESpace = 12,
    BadRpt = 13,
    Empty = 14,
    Assert = 15,
    InvArg = 16,
    Mixed = 17,
    BadOpt = 18,
    ETooBig = 19,
    EColors = 20,
}

impl RegexError {
    /// Numeric code matching PostgreSQL's `REG_*` error constants.
    #[inline]
    pub const fn code(self) -> i32 {
        self as i32
    }

    /// Human-readable error message matching PostgreSQL's `pg_regerror`.
    pub const fn message(self) -> &'static str {
        error_message(self as i32)
    }
}

/// Human-readable error message for a numeric regex error code.
pub const fn error_message(code: i32) -> &'static str {
    match code {
        0 => "no errors detected",
        1 => "failed to match",
        2 => "invalid regular expression",
        3 => "invalid collating element",
        4 => "invalid character class",
        5 => "invalid escape \\ sequence",
        6 => "invalid backreference number",
        7 => "brackets [] not balanced",
        8 => "parentheses () not balanced",
        9 => "braces {} not balanced",
        10 => "invalid repetition count(s)",
        11 => "invalid character range",
        12 => "out of memory",
        13 => "quantifier operand invalid",
        14 => "unknown error",
        15 => "\"cannot happen\" -- you found a bug",
        16 => "invalid argument to regex function",
        17 => "character widths of regex and string differ",
        18 => "invalid embedded option",
        19 => "regular expression is too complex",
        20 => "too many colors",
        _ => "unknown error",
    }
}

/// Mandatory literal prefix extracted from a compiled regex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefix<'a> {
    pub chars: &'a [u32],
    pub exact: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeKind {
    Empty,
    Chr,
    Any,
    Set,
    Assert,
    Back,
    Cat,
    Alt,
    Rep,
    Group,
    Look,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum AssertKind {
    Wbeg = 0,
    Wend = 1,
    Wb = 2,
    Nwb = 3,
    Bos = 4,
    Eos = 5,
    Bol = 6,
    Eol = 7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum CharClass {
    Alnum = 0,
    Alpha = 1,
    Ascii = 2,
    Blank = 3,
    Cntrl = 4,
    Digit = 5,
    Graph = 6,
    Lower = 7,
    Print = 8,
    Punct = 9,
    Space = 10,
    Upper = 11,
    Xdigit = 12,
    Word = 13,
}

pub(crate) const NCC: usize = 14;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Node {
    pub(crate) kind: NodeKind,
    pub(crate) a: u32,
    pub(crate) min: i32,
    pub(crate) max: i32,
    pub(crate) kid: i32,
    pub(crate) next: i32,
    pub(crate) lazy: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CharSet {
    pub(crate) neg: bool,
    pub(crate) cls: u32,
    pub(crate) ncls: u32,
    pub(crate) r0: usize,
    pub(crate) nr: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Char,
    CharI,
    Any,
    Set,
    Assert,
    Back,
    Split,
    Jmp,
    Save,
    Mark,
    Chk,
    Look,
    Match,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Inst {
    pub(crate) op: Op,
    pub(crate) x: i32,
    pub(crate) y: i32,
}

#[inline]
pub(crate) const fn lowc(c: u32) -> u32 {
    if c.wrapping_sub(b'A' as u32) < 26 {
        c + 32
    } else {
        c
    }
}

#[inline]
pub(crate) const fn flip(c: u32) -> u32 {
    if (c | 32).wrapping_sub(b'a' as u32) < 26 {
        c ^ 32
    } else {
        c
    }
}

pub(crate) struct Compiler<'a> {
    pub(crate) s: &'a [u32],
    pub(crate) pos: usize,
    pub(crate) icase: bool,
    pub(crate) nlstop: bool,
    pub(crate) nlanch: bool,
    pub(crate) nosub: bool,
    pub(crate) backref: bool,
    pub(crate) haslook: bool,
    pub(crate) memo: bool,
    pub(crate) saves: bool,
    pub(crate) depth: usize,
    pub(crate) nolook: usize,
    pub(crate) inlook: usize,
    pub(crate) ncap: usize,
    pub(crate) nregs: usize,
    pub(crate) nodes: Vec<Node>,
    pub(crate) sets: Vec<CharSet>,
    pub(crate) rng: Vec<u32>,
    pub(crate) closed: Vec<bool>,
    pub(crate) prog: Vec<Inst>,
}

impl<'a> Compiler<'a> {
    fn new(s: &'a [u32], nosub: bool) -> Self {
        Self {
            s,
            pos: 0,
            icase: false,
            nlstop: false,
            nlanch: false,
            nosub,
            backref: false,
            haslook: false,
            memo: false,
            saves: false,
            depth: 0,
            nolook: 0,
            inlook: 0,
            ncap: 0,
            nregs: 0,
            nodes: Vec::with_capacity(16),
            sets: Vec::new(),
            rng: Vec::new(),
            closed: vec![false],
            prog: Vec::with_capacity(16),
        }
    }

    fn emit(&mut self, op: Op, x: i32, y: i32) -> Result<usize, RegexError> {
        if self.prog.len() >= MAXPROG {
            return Err(RegexError::ETooBig);
        }
        let idx = self.prog.len();
        self.prog.push(Inst { op, x, y });
        Ok(idx)
    }

    fn patch(&mut self, mut head: i32, to: i32, use_y: bool) {
        while head >= 0 {
            let inst = &mut self.prog[head as usize];
            let field = if use_y { &mut inst.y } else { &mut inst.x };
            head = *field;
            *field = to;
        }
    }

    fn nullable(&self, n: usize) -> bool {
        let nd = self.nodes[n];
        match nd.kind {
            NodeKind::Chr | NodeKind::Any | NodeKind::Set => false,
            NodeKind::Cat => {
                let mut k = nd.kid;
                while k >= 0 {
                    if !self.nullable(k as usize) {
                        return false;
                    }
                    k = self.nodes[k as usize].next;
                }
                true
            }
            NodeKind::Alt => {
                let mut k = nd.kid;
                while k >= 0 {
                    if self.nullable(k as usize) {
                        return true;
                    }
                    k = self.nodes[k as usize].next;
                }
                false
            }
            NodeKind::Rep => nd.min == 0 || self.nullable(nd.kid as usize),
            NodeKind::Group => self.nullable(nd.kid as usize),
            NodeKind::Empty | NodeKind::Assert | NodeKind::Back | NodeKind::Look => true,
        }
    }

    fn gen_alt(&mut self, kid: i32) -> Result<(), RegexError> {
        let mut k = kid;
        let mut jmps: i32 = -1;
        while k >= 0 {
            let next = self.nodes[k as usize].next;
            let last = next < 0;
            let split = if last {
                None
            } else {
                Some(self.emit(Op::Split, (self.prog.len() + 1) as i32, -1)?)
            };
            self.emit_node(k as usize)?;
            if last {
                break;
            }
            jmps = self.emit(Op::Jmp, jmps, 0)? as i32;
            if let Some(sp) = split {
                self.prog[sp].y = self.prog.len() as i32;
            }
            k = next;
        }
        let end = self.prog.len() as i32;
        self.patch(jmps, end, false);
        Ok(())
    }

    fn gen_rep(&mut self, nd: Node) -> Result<(), RegexError> {
        let kid = nd.kid as usize;
        let mark = (!self.memo || self.inlook > 0) && self.nullable(kid);
        // A quantified back-reference needs its group set, even to repeat zero times.
        if self.nodes[kid].kind == NodeKind::Back && nd.min == 0 && nd.max != 0 {
            self.emit(Op::Back, self.nodes[kid].a as i32, 1)?;
        }
        for _ in 0..nd.min {
            let start = self.prog.len();
            self.emit_node(kid)?;
            if self.prog.len() == start {
                break;
            }
        }
        if nd.max >= 0 {
            let mut chain: i32 = -1;
            for _ in nd.min..nd.max {
                let next_pc = (self.prog.len() + 1) as i32;
                let (x, y) = if nd.lazy {
                    (chain, next_pc)
                } else {
                    (next_pc, chain)
                };
                chain = self.emit(Op::Split, x, y)? as i32;
                self.emit_node(kid)?;
            }
            let end = self.prog.len() as i32;
            self.patch(chain, end, !nd.lazy);
            return Ok(());
        }
        let reg = (2 * (self.ncap + 1) + self.nregs) as i32;
        if mark {
            self.nregs += 1;
        }
        let loop_pc = self.emit(Op::Split, 0, 0)?;
        if mark {
            self.emit(Op::Mark, reg, 0)?;
        }
        self.emit_node(kid)?;
        let chk = if mark {
            Some(self.emit(Op::Chk, reg, 0)?)
        } else {
            None
        };
        self.emit(Op::Jmp, loop_pc as i32, 0)?;
        let end = self.prog.len() as i32;
        if let Some(c_pc) = chk {
            self.prog[c_pc].y = end;
        }
        let body_pc = (loop_pc + 1) as i32;
        self.prog[loop_pc].x = if nd.lazy { end } else { body_pc };
        self.prog[loop_pc].y = if nd.lazy { body_pc } else { end };
        Ok(())
    }

    fn emit_node(&mut self, n: usize) -> Result<(), RegexError> {
        let nd = self.nodes[n];
        match nd.kind {
            NodeKind::Empty => {}
            NodeKind::Chr => {
                let (op, ch) = if self.icase {
                    (Op::CharI, lowc(nd.a))
                } else {
                    (Op::Char, nd.a)
                };
                self.emit(op, ch as i32, 0)?;
            }
            NodeKind::Any => {
                self.emit(Op::Any, i32::from(self.nlstop), 0)?;
            }
            NodeKind::Set => {
                self.emit(Op::Set, nd.a as i32, 0)?;
            }
            NodeKind::Assert => {
                self.emit(Op::Assert, nd.a as i32, 0)?;
            }
            NodeKind::Back => {
                self.emit(Op::Back, nd.a as i32, 0)?;
            }
            NodeKind::Cat => {
                let mut k = nd.kid;
                while k >= 0 {
                    let next = self.nodes[k as usize].next;
                    self.emit_node(k as usize)?;
                    k = next;
                }
            }
            NodeKind::Alt => self.gen_alt(nd.kid)?,
            NodeKind::Rep => self.gen_rep(nd)?,
            NodeKind::Group => {
                if self.saves {
                    self.emit(Op::Save, (2 * nd.a) as i32, 0)?;
                }
                self.emit_node(nd.kid as usize)?;
                if self.saves {
                    self.emit(Op::Save, (2 * nd.a + 1) as i32, 0)?;
                }
            }
            NodeKind::Look => {
                let s = self.emit(Op::Look, nd.a as i32, 0)?;
                self.inlook += 1;
                self.emit_node(nd.kid as usize)?;
                self.inlook -= 1;
                self.emit(Op::Match, 0, 0)?;
                self.prog[s].y = self.prog.len() as i32;
            }
        }
        Ok(())
    }

    fn pfx(&self, n: usize) -> (Vec<u32>, bool) {
        let nd = self.nodes[n];
        match nd.kind {
            NodeKind::Empty | NodeKind::Assert | NodeKind::Look => (Vec::new(), true),
            NodeKind::Chr => {
                if !self.icase || flip(nd.a) == nd.a {
                    (vec![nd.a], true)
                } else {
                    (Vec::new(), false)
                }
            }
            NodeKind::Group => self.pfx(nd.kid as usize),
            NodeKind::Rep => {
                let w = if nd.min > 0 {
                    self.pfx(nd.kid as usize).0
                } else {
                    Vec::new()
                };
                (w, false)
            }
            NodeKind::Cat => {
                let mut w = Vec::new();
                let mut whole = true;
                let mut k = nd.kid;
                while whole && k >= 0 {
                    let (bw, bwhole) = self.pfx(k as usize);
                    w.extend_from_slice(&bw);
                    whole = bwhole;
                    k = self.nodes[k as usize].next;
                }
                (w, whole)
            }
            NodeKind::Alt => {
                let (mut w, mut whole) = self.pfx(nd.kid as usize);
                let mut k = self.nodes[nd.kid as usize].next;
                while k >= 0 {
                    let (bw, bwhole) = self.pfx(k as usize);
                    let m = w.iter().zip(&bw).take_while(|(a, b)| a == b).count();
                    whole = whole && bwhole && m == w.len() && m == bw.len();
                    w.truncate(m);
                    k = self.nodes[k as usize].next;
                }
                (w, whole)
            }
            NodeKind::Any | NodeKind::Set | NodeKind::Back => (Vec::new(), false),
        }
    }

    fn anchored(&self, n: usize, end: bool) -> bool {
        let nd = self.nodes[n];
        match nd.kind {
            NodeKind::Assert => {
                let target = if end {
                    AssertKind::Eol as u32
                } else {
                    AssertKind::Bol as u32
                };
                nd.a == target
            }
            NodeKind::Group => self.anchored(nd.kid as usize, end),
            NodeKind::Rep => nd.min > 0 && self.anchored(nd.kid as usize, end),
            NodeKind::Cat => {
                let mut k = nd.kid;
                while end && self.nodes[k as usize].next >= 0 {
                    k = self.nodes[k as usize].next;
                }
                self.anchored(k as usize, end)
            }
            NodeKind::Alt => {
                let mut k = nd.kid;
                while k >= 0 {
                    if !self.anchored(k as usize, end) {
                        return false;
                    }
                    k = self.nodes[k as usize].next;
                }
                true
            }
            _ => false,
        }
    }
}

/// Compiled POSIX ARE regular expression with reusable execution scratch buffers.
#[derive(Debug)]
pub struct Regex {
    pub(crate) prog: Vec<Inst>,
    pub(crate) sets: Vec<CharSet>,
    pub(crate) rng: Vec<u32>,
    pub(crate) icase: bool,
    pub(crate) nlstop: bool,
    pub(crate) nlanch: bool,
    pub(crate) memo: bool,
    pub(crate) backref: bool,
    pub(crate) nslots: usize,
    pub(crate) slots: Vec<i32>,
    pub(crate) stk: Vec<(i32, i32)>,
    pub(crate) seen: Vec<u8>,
    pub(crate) lgen: Vec<u32>,
    pub(crate) cur_gen: u32,
    pub(crate) pfx: Vec<u32>,
    pub(crate) exact: bool,
    pub(crate) start_anchored: bool,
}

impl Regex {
    /// Compiles a UCS-4 (`pg_wchar`) pattern with `REG_ADVANCED` (and optional `REG_NOSUB`).
    pub fn compile(pattern: &[u32], flags: i32) -> Result<Self, RegexError> {
        if (flags & REG_ADVANCED) == 0 {
            return Err(RegexError::InvArg);
        }
        let mut c = Compiler::new(pattern, (flags & REG_NOSUB) != 0);
        c.options()?;
        let root = c.alt()?;
        if c.pos < c.s.len() {
            return Err(RegexError::EParen);
        }
        c.memo = !c.backref;
        c.saves = c.backref || !c.nosub;
        c.emit_node(root)?;
        c.emit(Op::Match, 0, 0)?;

        let start_anchored = !c.nlanch && c.anchored(root, false);
        let (pfx, whole) = if start_anchored {
            c.pfx(root)
        } else {
            (Vec::new(), false)
        };
        let exact = whole && c.anchored(root, true);
        let nslots = 2 * (c.ncap + 1) + c.nregs;

        Ok(Self {
            prog: c.prog,
            sets: c.sets,
            rng: c.rng,
            icase: c.icase,
            nlstop: c.nlstop,
            nlanch: c.nlanch,
            memo: c.memo,
            backref: c.backref,
            nslots,
            slots: vec![-1; nslots],
            stk: Vec::with_capacity(64),
            seen: Vec::new(),
            lgen: Vec::new(),
            cur_gen: 0,
            pfx,
            exact,
            start_anchored,
        })
    }

    /// Compiles a UTF-8 pattern string.
    pub fn compile_str(pattern: &str, flags: i32) -> Result<Self, RegexError> {
        let wide: Vec<u32> = pattern.chars().map(u32::from).collect();
        Self::compile(&wide, flags)
    }

    /// Returns `true` if the pattern contains a back-reference (`REG_UBACKREF`).
    #[inline]
    pub const fn has_backref(&self) -> bool {
        self.backref
    }

    /// Returns the mandatory literal prefix (or exact match) if one exists.
    pub fn prefix(&self) -> Option<Prefix<'_>> {
        if self.pfx.is_empty() {
            None
        } else {
            Some(Prefix {
                chars: &self.pfx,
                exact: self.exact,
            })
        }
    }

    /// Convenience helper: returns `Ok(true)` on match, `Ok(false)` on no match,
    /// or `Err(RegexError::ESpace)` if budget/memo limits are exceeded.
    pub fn is_match_str(&mut self, text: &str) -> Result<bool, RegexError> {
        let wide: Vec<u32> = text.chars().map(u32::from).collect();
        match self.exec(&wide, 0, &mut []) {
            Ok(()) => Ok(true),
            Err(RegexError::NoMatch) => Ok(false),
            Err(e) => Err(e),
        }
    }
}
