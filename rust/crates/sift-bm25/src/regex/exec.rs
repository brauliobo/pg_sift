//! Memoized backtracking VM and C-locale character class matcher.

use super::{AssertKind, CharClass, CharSet, NCC, Op, Regex, RegexError, flip, lowc};

const MAXSTACK: usize = 1 << 20;
const MAXMEMO: usize = 1 << 28;
const BUDGET: i64 = 5_000_000;
const MAXGEN: usize = 1 << 22;

const R_FAIL: isize = -1;
const R_BUDGET: isize = -2;

/// Subexpression match offsets (character indices, `-1` if unmatched).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegMatch {
    pub rm_so: isize,
    pub rm_eo: isize,
}

const ALL_CLASSES: [CharClass; NCC] = [
    CharClass::Alnum,
    CharClass::Alpha,
    CharClass::Ascii,
    CharClass::Blank,
    CharClass::Cntrl,
    CharClass::Digit,
    CharClass::Graph,
    CharClass::Lower,
    CharClass::Print,
    CharClass::Punct,
    CharClass::Space,
    CharClass::Upper,
    CharClass::Xdigit,
    CharClass::Word,
];

/// C-locale (ASCII-only) character class test matching PostgreSQL's C collation.
#[inline]
pub(crate) const fn ccis(k: CharClass, c: u32) -> bool {
    let dig = c.wrapping_sub(b'0' as u32) < 10;
    let low = c.wrapping_sub(b'a' as u32) < 26;
    let up = c.wrapping_sub(b'A' as u32) < 26;
    match k {
        CharClass::Alnum => dig || low || up,
        CharClass::Alpha => low || up,
        CharClass::Ascii => c < 128,
        CharClass::Blank => c == b' ' as u32 || c == b'\t' as u32,
        CharClass::Cntrl => c < 32 || c == 127,
        CharClass::Digit => dig,
        CharClass::Graph => c > 32 && c < 127,
        CharClass::Lower => low,
        CharClass::Print => c >= 32 && c < 127,
        CharClass::Punct => c > 32 && c < 127 && !dig && !low && !up,
        CharClass::Space => c == b' ' as u32 || c.wrapping_sub(9) < 5,
        CharClass::Upper => up,
        CharClass::Xdigit => dig || (c | 32).wrapping_sub(b'a' as u32) < 6,
        CharClass::Word => dig || low || up || c == b'_' as u32,
    }
}

struct ExecState<'a> {
    rx: &'a mut Regex,
    s: &'a [u32],
    steps: i64,
    nest: usize,
    look_gen: u32,
}

impl ExecState<'_> {
    fn inrng(&self, st: CharSet, ch: u32) -> bool {
        for i in 0..st.nr {
            let base = 2 * (st.r0 + i);
            if ch >= self.rx.rng[base] && ch <= self.rx.rng[base + 1] {
                return true;
            }
        }
        if (st.cls | st.ncls) != 0 {
            for (k, &cc) in ALL_CLASSES.iter().enumerate() {
                let bit = 1u32 << k;
                if ((st.cls & bit) != 0 && ccis(cc, ch)) || ((st.ncls & bit) != 0 && !ccis(cc, ch))
                {
                    return true;
                }
            }
        }
        false
    }

    fn inset(&self, st: CharSet, ch: u32) -> bool {
        let mut inside = self.inrng(st, ch);
        if !inside && self.rx.icase {
            let flipped = flip(ch);
            if flipped != ch {
                inside = self.inrng(st, flipped);
            }
        }
        if st.neg {
            !inside && !(self.rx.nlstop && ch == u32::from(b'\n'))
        } else {
            inside
        }
    }

    #[inline]
    fn push(&mut self, a: i32, b: i32) -> bool {
        if self.rx.stk.len() >= MAXSTACK {
            return false;
        }
        self.rx.stk.push((a, b));
        true
    }

    #[inline]
    fn visited(&mut self, pc: usize, pos: usize) -> bool {
        let bit = pc * (self.s.len() + 1) + pos;
        let mask = 1u8 << (bit & 7);
        let byte = &mut self.rx.seen[bit >> 3];
        let was = (*byte & mask) != 0;
        *byte |= mask;
        was
    }

    #[inline]
    fn visited_look(&mut self, pc: usize, pos: usize) -> bool {
        let at = pc * (self.s.len() + 1) + pos;
        let was = self.rx.lgen[at] == self.look_gen;
        self.rx.lgen[at] = self.look_gen;
        was
    }

    fn next_gen(&mut self) -> u32 {
        let Some(cells) = self.rx.prog.len().checked_mul(self.s.len() + 1) else {
            return 0;
        };
        if !self.rx.memo || cells > MAXGEN {
            return 0;
        }
        if cells > self.rx.lgen.len() {
            self.rx.lgen.clear();
            self.rx.lgen.resize(cells, 0);
            self.rx.cur_gen = 0;
        }
        self.rx.cur_gen = self.rx.cur_gen.wrapping_add(1);
        if self.rx.cur_gen == 0 {
            self.rx.lgen.fill(0);
            self.rx.cur_gen = 1;
        }
        self.rx.cur_gen
    }

    fn assertion(&self, kind: i32, pos: usize) -> bool {
        let len = self.s.len();
        let prev = pos > 0 && ccis(CharClass::Word, self.s[pos - 1]);
        let next = pos < len && ccis(CharClass::Word, self.s[pos]);
        match kind as u8 {
            x if x == AssertKind::Wbeg as u8 => !prev && next,
            x if x == AssertKind::Wend as u8 => prev && !next,
            x if x == AssertKind::Wb as u8 => prev != next,
            x if x == AssertKind::Nwb as u8 => prev == next,
            x if x == AssertKind::Bos as u8 => pos == 0,
            x if x == AssertKind::Eos as u8 => pos == len,
            x if x == AssertKind::Bol as u8 => {
                pos == 0 || (self.rx.nlanch && self.s[pos - 1] == u32::from(b'\n'))
            }
            _ => pos == len || (self.rx.nlanch && self.s[pos] == u32::from(b'\n')),
        }
    }

    fn look_holds(&mut self, pc: usize, pos: usize) -> isize {
        let outer = self.look_gen;
        self.nest += 1;
        self.look_gen = self.next_gen();
        let behind = (self.rx.prog[pc].x & 2) != 0;
        let mut r = R_FAIL;
        if !behind {
            r = self.run(pc + 1, pos, -1);
        } else {
            let mut j = pos as isize;
            while j >= 0 && r == R_FAIL {
                r = self.run(pc + 1, j as usize, pos as isize);
                j -= 1;
            }
        }
        self.look_gen = outer;
        self.nest -= 1;
        if r == R_BUDGET {
            R_BUDGET
        } else {
            isize::from(r >= 0)
        }
    }

    fn run(&mut self, mut pc: usize, mut pos: usize, target: isize) -> isize {
        let base = self.rx.stk.len();
        let len = self.s.len();
        loop {
            self.steps += 1;
            if self.steps > BUDGET {
                return R_BUDGET;
            }
            let already = if self.rx.memo {
                if self.nest > 0 {
                    self.look_gen != 0 && self.visited_look(pc, pos)
                } else {
                    self.visited(pc, pos)
                }
            } else {
                false
            };

            if !already {
                let inst = self.rx.prog[pc];
                match inst.op {
                    Op::Char => {
                        if pos < len && self.s[pos] == inst.x as u32 {
                            pos += 1;
                            pc += 1;
                            continue;
                        }
                    }
                    Op::CharI => {
                        if pos < len && lowc(self.s[pos]) == inst.x as u32 {
                            pos += 1;
                            pc += 1;
                            continue;
                        }
                    }
                    Op::Any => {
                        if pos < len && !(inst.x != 0 && self.s[pos] == u32::from(b'\n')) {
                            pos += 1;
                            pc += 1;
                            continue;
                        }
                    }
                    Op::Set => {
                        if pos < len && self.inset(self.rx.sets[inst.x as usize], self.s[pos]) {
                            pos += 1;
                            pc += 1;
                            continue;
                        }
                    }
                    Op::Assert => {
                        if self.assertion(inst.x, pos) {
                            pc += 1;
                            continue;
                        }
                    }
                    Op::Back => {
                        let g = inst.x as usize;
                        let b = self.rx.slots[2 * g];
                        let n = if inst.y != 0 {
                            0usize
                        } else {
                            (self.rx.slots[2 * g + 1] - b) as usize
                        };
                        if b >= 0 && pos + n <= len {
                            let bu = b as usize;
                            let matched = if self.rx.icase {
                                (0..n).all(|i| lowc(self.s[bu + i]) == lowc(self.s[pos + i]))
                            } else {
                                self.s[bu..bu + n] == self.s[pos..pos + n]
                            };
                            if matched {
                                pos += n;
                                pc += 1;
                                continue;
                            }
                        }
                    }
                    Op::Split => {
                        if !self.push(inst.y, pos as i32) {
                            return R_BUDGET;
                        }
                        pc = inst.x as usize;
                        continue;
                    }
                    Op::Jmp => {
                        pc = inst.x as usize;
                        continue;
                    }
                    Op::Save | Op::Mark => {
                        let slot = inst.x as usize;
                        if !self.push(-1 - inst.x, self.rx.slots[slot]) {
                            return R_BUDGET;
                        }
                        self.rx.slots[slot] = pos as i32;
                        pc += 1;
                        continue;
                    }
                    Op::Chk => {
                        let slot = inst.x as usize;
                        pc = if self.rx.slots[slot] != pos as i32 {
                            pc + 1
                        } else {
                            inst.y as usize
                        };
                        continue;
                    }
                    Op::Look => {
                        let r = self.look_holds(pc, pos);
                        if r == R_BUDGET {
                            return R_BUDGET;
                        }
                        let want = isize::from((inst.x & 1) == 0);
                        if r == want {
                            pc = inst.y as usize;
                            continue;
                        }
                    }
                    Op::Match => {
                        if target < 0 || pos as isize == target {
                            self.rx.stk.truncate(base);
                            return pos as isize;
                        }
                    }
                }
            }

            // Backtrack.
            loop {
                if self.rx.stk.len() == base {
                    return R_FAIL;
                }
                let (a, b) = self.rx.stk.pop().unwrap_or((0, 0));
                if a >= 0 {
                    pc = a as usize;
                    pos = b as usize;
                    break;
                }
                self.rx.slots[(-1 - a) as usize] = b;
            }
        }
    }
}

impl Regex {
    /// Executes the compiled regex against `data` starting at `search_start`.
    ///
    /// On match, fills `matches` (if non-empty) and returns `Ok(())`.
    /// Returns `Err(RegexError::NoMatch)` on no match, or `Err(RegexError::ESpace)`
    /// if the memoization or step budget is exceeded.
    pub fn exec(
        &mut self,
        data: &[u32],
        search_start: usize,
        matches: &mut [RegMatch],
    ) -> Result<(), RegexError> {
        let len = data.len();
        self.stk.clear();
        self.slots.fill(-1);

        if self.memo {
            let bits = self
                .prog
                .len()
                .checked_mul(len + 1)
                .ok_or(RegexError::ESpace)?;
            if bits > MAXMEMO {
                return Err(RegexError::ESpace);
            }
            let bytes = bits.div_ceil(8);
            if bytes > self.seen.len() {
                self.seen.resize(bytes, 0);
            }
            self.seen[..bytes].fill(0);
        }

        if self.start_anchored && search_start > 0 {
            return Err(RegexError::NoMatch);
        }
        let max_start = if self.start_anchored { 0 } else { len };
        let mut st = search_start;
        let mut end = R_FAIL;
        {
            let mut state = ExecState {
                rx: self,
                s: data,
                steps: 0,
                nest: 0,
                look_gen: 0,
            };
            while st <= max_start && end < 0 {
                end = state.run(0, st, -1);
                if end == R_BUDGET {
                    return Err(RegexError::ESpace);
                }
                st += 1;
            }
        }

        if end < 0 {
            return Err(RegexError::NoMatch);
        }

        for (i, m) in matches.iter_mut().enumerate() {
            if i == 0 {
                m.rm_so = (st - 1) as isize;
                m.rm_eo = end;
            } else {
                let set =
                    i * 2 + 1 < self.nslots && self.slots[2 * i] >= 0 && self.slots[2 * i + 1] >= 0;
                m.rm_so = if set { self.slots[2 * i] as isize } else { -1 };
                m.rm_eo = if set {
                    self.slots[2 * i + 1] as isize
                } else {
                    -1
                };
            }
        }
        Ok(())
    }
}
