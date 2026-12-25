//! Snowball English (Porter2) stemmer ported line-for-line from `src/bm25/analyze/stem.c`.
//!
//! Includes the idempotent exception outputs (`onli`, `earli`, ...) so re-stemming
//! preserves every stem, plus [`stem_en_fixpoint`] matching `scan.h`.

#[derive(Copy, Clone)]
struct Suffix {
    s: &'static [u8],
    to: &'static [u8],
}

struct Word<'a> {
    w: &'a mut [u8],
    len: usize,
    p1: usize,
    p2: usize,
}

#[inline]
const fn is_v(c: u8) -> bool {
    matches!(c, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

#[inline]
fn ends(w: &Word<'_>, s: &[u8]) -> bool {
    w.len >= s.len() && &w.w[w.len - s.len()..w.len] == s
}

#[inline]
fn is_word(w: &Word<'_>, s: &[u8]) -> bool {
    w.len == s.len() && &w.w[..w.len] == s
}

fn longest(w: &Word<'_>, tab: &[Suffix]) -> Option<Suffix> {
    if w.len == 0 {
        return None;
    }
    let last = w.w[w.len - 1];
    tab.iter()
        .find(|&&entry| entry.s[entry.s.len() - 1] == last && ends(w, entry.s))
        .copied()
}

#[inline]
fn replace(w: &mut Word<'_>, bra: usize, to: &[u8]) {
    w.w[bra..bra + to.len()].copy_from_slice(to);
    w.len = bra + to.len();
}

fn gopast_v_nonv(w: &Word<'_>, mut c: usize) -> Option<usize> {
    while c < w.len && !is_v(w.w[c]) {
        c += 1;
    }
    c += 1;
    while c < w.len {
        if !is_v(w.w[c]) {
            return Some(c + 1);
        }
        c += 1;
    }
    None
}

fn has_vowel(s: &[u8]) -> bool {
    s.iter().copied().any(is_v)
}

fn shortv(w: &Word<'_>, end: usize) -> bool {
    let s = &w.w[..w.len];
    if end >= 3 {
        let c = s[end - 1];
        if !is_v(c) && c != b'w' && c != b'x' && c != b'Y' && is_v(s[end - 2]) && !is_v(s[end - 3])
        {
            return true;
        }
    }
    if end == 2 && !is_v(s[1]) && is_v(s[0]) {
        return true;
    }
    end >= 4 && &s[end - 4..end] == b"past"
}

const EXCEPTION1_TAB: &[Suffix] = &[
    Suffix {
        s: b"skis",
        to: b"ski",
    },
    Suffix {
        s: b"skies",
        to: b"sky",
    },
    Suffix {
        s: b"idly",
        to: b"idl",
    },
    Suffix {
        s: b"gently",
        to: b"gentl",
    },
    Suffix {
        s: b"ugly",
        to: b"ugli",
    },
    Suffix {
        s: b"early",
        to: b"earli",
    },
    Suffix {
        s: b"only",
        to: b"onli",
    },
    Suffix {
        s: b"singly",
        to: b"singl",
    },
    Suffix {
        s: b"sky",
        to: b"sky",
    },
    Suffix {
        s: b"news",
        to: b"news",
    },
    Suffix {
        s: b"howe",
        to: b"howe",
    },
    Suffix {
        s: b"atlas",
        to: b"atlas",
    },
    Suffix {
        s: b"cosmos",
        to: b"cosmos",
    },
    Suffix {
        s: b"bias",
        to: b"bias",
    },
    Suffix {
        s: b"andes",
        to: b"andes",
    },
    // Idempotent exception outputs
    Suffix {
        s: b"ski",
        to: b"ski",
    },
    Suffix {
        s: b"idl",
        to: b"idl",
    },
    Suffix {
        s: b"gentl",
        to: b"gentl",
    },
    Suffix {
        s: b"ugli",
        to: b"ugli",
    },
    Suffix {
        s: b"earli",
        to: b"earli",
    },
    Suffix {
        s: b"onli",
        to: b"onli",
    },
    Suffix {
        s: b"singl",
        to: b"singl",
    },
];

const STEP2_TAB: &[Suffix] = &[
    Suffix {
        s: b"ization",
        to: b"ize",
    },
    Suffix {
        s: b"ational",
        to: b"ate",
    },
    Suffix {
        s: b"fulness",
        to: b"ful",
    },
    Suffix {
        s: b"ousness",
        to: b"ous",
    },
    Suffix {
        s: b"iveness",
        to: b"ive",
    },
    Suffix {
        s: b"tional",
        to: b"tion",
    },
    Suffix {
        s: b"biliti",
        to: b"ble",
    },
    Suffix {
        s: b"lessli",
        to: b"less",
    },
    Suffix {
        s: b"entli",
        to: b"ent",
    },
    Suffix {
        s: b"ation",
        to: b"ate",
    },
    Suffix {
        s: b"alism",
        to: b"al",
    },
    Suffix {
        s: b"aliti",
        to: b"al",
    },
    Suffix {
        s: b"ousli",
        to: b"ous",
    },
    Suffix {
        s: b"iviti",
        to: b"ive",
    },
    Suffix {
        s: b"fulli",
        to: b"ful",
    },
    Suffix {
        s: b"ogist",
        to: b"og",
    },
    Suffix {
        s: b"enci",
        to: b"ence",
    },
    Suffix {
        s: b"anci",
        to: b"ance",
    },
    Suffix {
        s: b"abli",
        to: b"able",
    },
    Suffix {
        s: b"izer",
        to: b"ize",
    },
    Suffix {
        s: b"ator",
        to: b"ate",
    },
    Suffix {
        s: b"alli",
        to: b"al",
    },
    Suffix {
        s: b"bli",
        to: b"ble",
    },
    Suffix { s: b"ogi", to: b"" },
    Suffix { s: b"li", to: b"" },
];

const STEP3_TAB: &[Suffix] = &[
    Suffix {
        s: b"ational",
        to: b"ate",
    },
    Suffix {
        s: b"tional",
        to: b"tion",
    },
    Suffix {
        s: b"alize",
        to: b"al",
    },
    Suffix {
        s: b"icate",
        to: b"ic",
    },
    Suffix {
        s: b"iciti",
        to: b"ic",
    },
    Suffix {
        s: b"ative",
        to: b"*",
    },
    Suffix {
        s: b"ical",
        to: b"ic",
    },
    Suffix {
        s: b"ness",
        to: b"",
    },
    Suffix { s: b"ful", to: b"" },
];

const STEP4_TAB: &[Suffix] = &[
    Suffix {
        s: b"ement",
        to: b"",
    },
    Suffix {
        s: b"ance",
        to: b"",
    },
    Suffix {
        s: b"ence",
        to: b"",
    },
    Suffix {
        s: b"able",
        to: b"",
    },
    Suffix {
        s: b"ible",
        to: b"",
    },
    Suffix {
        s: b"ment",
        to: b"",
    },
    Suffix { s: b"ant", to: b"" },
    Suffix { s: b"ent", to: b"" },
    Suffix { s: b"ism", to: b"" },
    Suffix { s: b"ate", to: b"" },
    Suffix { s: b"iti", to: b"" },
    Suffix { s: b"ous", to: b"" },
    Suffix { s: b"ive", to: b"" },
    Suffix { s: b"ize", to: b"" },
    Suffix {
        s: b"ion",
        to: b"*",
    },
    Suffix { s: b"al", to: b"" },
    Suffix { s: b"er", to: b"" },
    Suffix { s: b"ic", to: b"" },
];

fn exception1(w: &mut Word<'_>) -> bool {
    if w.len > 6 {
        return false;
    }
    for &entry in EXCEPTION1_TAB {
        if is_word(w, entry.s) {
            replace(w, 0, entry.to);
            return true;
        }
    }
    false
}

fn prelude(w: &mut Word<'_>) -> bool {
    let skip = usize::from(w.w[0] == b'\'');
    let mut y_found = false;
    w.len -= skip;
    for i in 0..w.len {
        let mut c = w.w[i + skip];
        if c == b'y' && (i == 0 || is_v(w.w[i - 1])) {
            c = b'Y';
            y_found = true;
        }
        w.w[i] = c;
    }
    y_found
}

fn mark_regions(w: &mut Word<'_>) {
    const PRE: &[&[u8]] = &[
        b"gener", b"commun", b"arsen", b"past", b"univers", b"later", b"emerg", b"organ", b"inter",
    ];
    w.p1 = w.len;
    w.p2 = w.len;
    let mut c = None;
    for &p in PRE {
        if w.len >= p.len() && &w.w[..p.len()] == p {
            c = Some(p.len());
            break;
        }
    }
    let Some(c) = c.or_else(|| gopast_v_nonv(w, 0)) else {
        return;
    };
    w.p1 = c;
    if let Some(p2) = gopast_v_nonv(w, c) {
        w.p2 = p2;
    }
}

fn step_1a(w: &mut Word<'_>) {
    if ends(w, b"'s'") {
        w.len -= 3;
    } else if ends(w, b"'s") {
        w.len -= 2;
    } else if ends(w, b"'") {
        w.len -= 1;
    }
    if w.len == 0 {
        return;
    }
    if ends(w, b"sses") {
        w.len -= 2;
    } else if ends(w, b"ied") || ends(w, b"ies") {
        let bra = w.len - 3;
        if bra >= 2 {
            replace(w, bra, b"i");
        } else {
            replace(w, bra, b"ie");
        }
    } else if ends(w, b"us") || ends(w, b"ss") {
        // unchanged
    } else if ends(w, b"s") && w.len >= 2 && has_vowel(&w.w[..w.len - 2]) {
        w.len -= 1;
    }
}

fn step_1b_general(w: &mut Word<'_>, bra: usize) {
    const DBL: &[&[u8]] = &[
        b"bb", b"dd", b"ff", b"gg", b"mm", b"nn", b"pp", b"rr", b"tt",
    ];
    if !has_vowel(&w.w[..bra]) {
        return;
    }
    w.len = bra;
    if ends(w, b"at") || ends(w, b"bl") || ends(w, b"iz") {
        w.w[w.len] = b'e';
        w.len += 1;
        return;
    }
    for &d in DBL {
        if ends(w, d) {
            if !(w.len == 3 && matches!(w.w[0], b'a' | b'e' | b'o')) {
                w.len -= 1;
            }
            return;
        }
    }
    if w.len == w.p1 && shortv(w, w.len) {
        w.w[w.len] = b'e';
        w.len += 1;
    }
}

fn step_1b(w: &mut Word<'_>) {
    const KEEP_ING: &[&[u8]] = &[b"inn", b"out", b"cann", b"herr", b"earr", b"even"];
    let eed_n = if ends(w, b"eedly") {
        5
    } else if ends(w, b"eed") {
        3
    } else {
        0
    };
    if eed_n > 0 {
        let bra = w.len - eed_n;
        if bra >= w.p1
            && !((bra == 4 && &w.w[..4] == b"proc")
                || (bra == 3 && &w.w[..3] == b"exc")
                || (bra == 4 && &w.w[..4] == b"succ"))
        {
            replace(w, bra, b"ee");
        }
        return;
    }
    if ends(w, b"ingly") {
        let bra = w.len - 5;
        step_1b_general(w, bra);
        return;
    }
    if ends(w, b"edly") {
        let bra = w.len - 4;
        step_1b_general(w, bra);
        return;
    }
    if ends(w, b"ing") {
        let bra = w.len - 3;
        if bra == 2 && w.w[1] == b'y' && !is_v(w.w[0]) {
            replace(w, 1, b"ie");
            return;
        }
        for &keep in KEEP_ING {
            if bra == keep.len() && &w.w[..bra] == keep {
                return;
            }
        }
        step_1b_general(w, bra);
        return;
    }
    if ends(w, b"ed") {
        let bra = w.len - 2;
        step_1b_general(w, bra);
    }
}

fn step_1c(w: &mut Word<'_>) {
    let n = w.len;
    if n >= 3 && (w.w[n - 1] == b'y' || w.w[n - 1] == b'Y') && !is_v(w.w[n - 2]) {
        w.w[n - 1] = b'i';
    }
}

fn step_2(w: &mut Word<'_>) {
    let Some(m) = longest(w, STEP2_TAB) else {
        return;
    };
    let bra = w.len - m.s.len();
    if bra < w.p1 {
        return;
    }
    if !m.to.is_empty() {
        replace(w, bra, m.to);
    } else if m.s.len() == 3 && bra >= 1 && w.w[bra - 1] == b'l' {
        replace(w, bra, b"og");
    } else if m.s.len() == 2 && bra >= 1 && b"cdeghkmnrt".contains(&w.w[bra - 1]) {
        w.len = bra;
    }
}

fn step_3(w: &mut Word<'_>) {
    let Some(m) = longest(w, STEP3_TAB) else {
        return;
    };
    let bra = w.len - m.s.len();
    if bra < w.p1 {
        return;
    }
    if m.to != b"*" {
        replace(w, bra, m.to);
    } else if bra >= w.p2 {
        w.len = bra;
    }
}

fn step_4(w: &mut Word<'_>) {
    let Some(m) = longest(w, STEP4_TAB) else {
        return;
    };
    let bra = w.len - m.s.len();
    if bra < w.p2 {
        return;
    }
    if m.to != b"*" || (bra >= 1 && (w.w[bra - 1] == b's' || w.w[bra - 1] == b't')) {
        w.len = bra;
    }
}

fn step_5(w: &mut Word<'_>) {
    if w.len == 0 {
        return;
    }
    let bra = w.len - 1;
    let c = w.w[bra];
    if (c == b'e' && (bra >= w.p2 || (bra >= w.p1 && !shortv(w, bra))))
        || (c == b'l' && bra >= w.p2 && bra >= 1 && w.w[bra - 1] == b'l')
    {
        w.len = bra;
    }
}

/// Stems `s[..len]` in place using Snowball English (Porter2) and returns the new length
/// (`<= len`). Non-ASCII or non-`[a-z0-9']` words are returned unchanged.
pub fn stem_en_in_place(s: &mut [u8], len: usize) -> usize {
    for &b in &s[..len] {
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'\'') {
            return len;
        }
    }
    let mut w = Word {
        w: s,
        len,
        p1: 0,
        p2: 0,
    };
    if exception1(&mut w) || len < 3 {
        return w.len;
    }
    let y_found = prelude(&mut w);
    mark_regions(&mut w);
    step_1a(&mut w);
    if w.len > 0 {
        step_1b(&mut w);
        step_1c(&mut w);
        step_2(&mut w);
        step_3(&mut w);
        step_4(&mut w);
        step_5(&mut w);
    }
    let final_len = w.len;
    if y_found {
        for b in &mut w.w[..final_len] {
            if *b == b'Y' {
                *b = b'y';
            }
        }
    }
    final_len
}

/// Applies [`stem_en_in_place`] repeatedly until reaching a fixpoint (`stem_fixpoint` in `scan.h`).
pub fn stem_en_fixpoint(buf: &mut [u8], mut n: usize) -> usize {
    let mut prev = [0u8; 288];
    loop {
        prev[..n].copy_from_slice(&buf[..n]);
        let m = stem_en_in_place(buf, n);
        if m == n && buf[..n] == prev[..n] {
            return n;
        }
        n = m;
    }
}

/// Convenience helper returning the fixpoint-stemmed English string.
pub fn stem_en(word: &str) -> String {
    let mut buf = word.as_bytes().to_vec();
    let n = buf.len();
    if n > 288 {
        return word.to_owned();
    }
    let mut arr = [0u8; 288];
    arr[..n].copy_from_slice(&buf);
    let m = stem_en_fixpoint(&mut arr, n);
    buf.clear();
    buf.extend_from_slice(&arr[..m]);
    String::from_utf8(buf).unwrap_or_else(|_| word.to_owned())
}
