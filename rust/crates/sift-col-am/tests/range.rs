//! Property tests for `SiftBound`, `SiftRange`, `range_span`, and `range_apart`
//! (ported from the retired C unit test `test/unit/core/range.c`).

use sift_abi::hash::{SIFT_FIB64, splitmix64};
use sift_col_am::range::{
    SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_TID_MAX, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SiftBound, SiftRange,
    range_apart, range_span,
};

const NBV: usize = 6;
const NKV: usize = 10;
const NTB: usize = 3;
const NTK: usize = 5;
const TEST_PARTS: usize = 24;
const APART_N: usize = 9;
const ROUNDS: usize = 400;

const BOUND_VAL: [i64; NBV] = [i64::MIN, -5, 0, 7, i64::MAX, 0];
const KEY_VAL: [i64; NKV] = [i64::MIN, -100, -5, -1, 0, 3, 7, 100, i64::MAX, 0];
const BOUND_TID: [u64; NTB] = [0, 5, SIFT_BOUND_TID_MAX];
const KEY_TID: [u64; NTK] = [0, 1, 5, 100, SIFT_BOUND_TID_MAX];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Int,
    Null,
    Tid,
}

#[derive(Clone, Copy)]
struct Elem {
    kind: Kind,
    v: i64,
}

#[derive(Clone, Copy)]
struct Key {
    n: usize,
    e: [Elem; SIFT_BOUND_COMPS + 1],
}

impl Key {
    const fn empty() -> Self {
        Self { n: 0, e: [Elem { kind: Kind::Int, v: 0 }; SIFT_BOUND_COMPS + 1] }
    }
}

struct Rng {
    s: [u64; 4],
}

impl Rng {
    fn seed(mut seed: u64) -> Self {
        let mut s = [0u64; 4];
        for slot in &mut s {
            *slot = splitmix64(seed);
            seed = seed.wrapping_add(SIFT_FIB64);
        }
        Self { s }
    }

    fn next(&mut self) -> u64 {
        let x = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % (n as u64)) as usize
    }
}

fn comp_flags(key_flags: u32, pos: usize) -> u32 {
    if pos < SIFT_BOUND_COMPS { (key_flags >> (2 * pos)) & 3 } else { 0 }
}

fn elem_rank(e: &Elem, f: u32) -> i32 {
    if e.kind == Kind::Tid {
        2
    } else if (e.kind == Kind::Null) == ((f & SIFT_KEY_NULLS_FIRST) == 0) {
        1
    } else {
        0
    }
}

fn elem_cmp(a: &Elem, b: &Elem, key_flags: u32, pos: usize) -> i32 {
    let f = comp_flags(key_flags, pos);
    let ra = elem_rank(a, f);
    let rb = elem_rank(b, f);
    if ra != rb {
        return if ra < rb { -1 } else { 1 };
    }
    if a.kind == Kind::Null {
        return 0;
    }
    if a.kind == Kind::Tid {
        let ua = a.v as u64;
        let ub = b.v as u64;
        return if ua < ub { -1 } else { i32::from(ua > ub) };
    }
    let c = if a.v < b.v { -1 } else { i32::from(a.v > b.v) };
    if (f & SIFT_KEY_DESC) != 0 { -c } else { c }
}

fn key_cmp(a: &Key, b: &Key, key_flags: u32) -> i32 {
    let m = a.n.min(b.n);
    for i in 0..m {
        let c = elem_cmp(&a.e[i], &b.e[i], key_flags, i);
        if c != 0 {
            return c;
        }
    }
    if a.n < b.n { -1 } else { i32::from(a.n > b.n) }
}

fn key_has_prefix(k: &Key, p: &Key, key_flags: u32) -> bool {
    if p.n > k.n {
        return false;
    }
    (0..p.n).all(|i| elem_cmp(&k.e[i], &p.e[i], key_flags, i) == 0)
}

fn key_depth(a: &Key, b: &Key, key_flags: u32) -> u32 {
    let mut d = 0usize;
    while d < a.n
        && d < b.n
        && a.e[d].kind != Kind::Tid
        && b.e[d].kind != Kind::Tid
        && elem_cmp(&a.e[d], &b.e[d], key_flags, d) == 0
    {
        d += 1;
    }
    d as u32
}

fn encode(k: &Key, key_flags: u32) -> SiftBound {
    let mut b = SiftBound::empty();
    for i in 0..k.n {
        let e = &k.e[i];
        let ok = match e.kind {
            Kind::Int => b.push_key_i64(e.v, comp_flags(key_flags, i)),
            Kind::Null => b.push_key_null(comp_flags(key_flags, i)),
            Kind::Tid => b.push_tid(e.v as u64),
        };
        assert!(ok);
    }
    b
}

fn prefix_range(prefix: &SiftBound, ncomp: u32) -> SiftRange {
    let mut low = *prefix;
    if !low.has_tid() {
        while u32::from(low.ncomp) < ncomp {
            let _ = low.push_key_i64(i64::MIN, 0);
        }
        let _ = low.push_tid(0);
    }
    SiftRange { lo: low, hi: prefix.prefix_next().unwrap_or_else(SiftBound::empty) }
}

fn sign(c: i32) -> i32 {
    c.signum()
}

fn add_comp(r: &mut Rng, k: &mut Key, keys: bool) {
    let lim = if keys { NKV } else { NBV };
    let v = r.below(lim);
    k.e[k.n] = Elem {
        kind: if v == lim - 1 { Kind::Null } else { Kind::Int },
        v: if keys { KEY_VAL[v] } else { BOUND_VAL[v] },
    };
    k.n += 1;
}

fn add_tid(r: &mut Rng, k: &mut Key, keys: bool) {
    let tid = if keys { KEY_TID[r.below(NTK)] } else { BOUND_TID[r.below(NTB)] };
    k.e[k.n] = Elem { kind: Kind::Tid, v: tid as i64 };
    k.n += 1;
}

fn random_key(r: &mut Rng, ncomp: usize, keys: bool, with_tid: bool) -> Key {
    let mut k = Key::empty();
    for _ in 0..ncomp {
        add_comp(r, &mut k, keys);
    }
    if with_tid {
        add_tid(r, &mut k, keys);
    }
    k
}

fn random_any(r: &mut Rng, keys: bool) -> Key {
    let ncomp = r.below(SIFT_BOUND_COMPS + 1);
    let with_tid = ncomp > 0 && r.below(3) == 0;
    random_key(r, ncomp, keys, with_tid)
}

fn related_key(r: &mut Rng, p: &Key) -> Key {
    match r.below(4) {
        0 => random_any(r, true),
        1 => *p,
        2 => {
            let mut k = *p;
            if k.n == 0 || k.e[k.n - 1].kind != Kind::Tid {
                while k.n < SIFT_BOUND_COMPS && r.below(3) != 0 {
                    add_comp(r, &mut k, true);
                }
                if k.n > 0 && r.below(2) == 0 {
                    add_tid(r, &mut k, true);
                }
            }
            k
        }
        _ => {
            let mut k = *p;
            k.n = r.below(p.n + 1);
            k
        }
    }
}

fn check_order(r: &mut Rng) {
    let ak = r.below(2) == 0;
    let a = random_any(r, ak);
    let b = if r.below(2) == 0 {
        related_key(r, &a)
    } else {
        let bk = r.below(2) == 0;
        random_any(r, bk)
    };
    let ea = encode(&a, 0);
    let eb = encode(&b, 0);
    let want = sign(key_cmp(&a, &b, 0));
    assert_eq!(sign(ea.cmp_bytes(&eb)), want);
    assert_eq!(sign(eb.cmp_bytes(&ea)), -want);

    let pa = ea.pack_bytes();
    let mut pb = eb.pack_bytes();
    pb[SIFT_BOUND_BYTES - 1] = 1;
    let mut ub = SiftBound::empty();
    assert!(!ub.unpack(&pb));
    eb.pack(&mut pb);
    assert_eq!(pa.cmp(&pb), want.cmp(&0));
    let mut ua = SiftBound::empty();
    assert!(ua.unpack(&pa));
    assert_eq!(ua.cmp_bytes(&ea), 0);
    assert_eq!(ua.len, ea.len);
    assert_eq!(ua.ncomp, ea.ncomp);
    assert!(ub.unpack(&pb));
    assert_eq!(ub.cmp_bytes(&eb), 0);
    assert_eq!(ea.common_depth(&eb), key_depth(&a, &b, 0));
}

fn check_next(r: &mut Rng) {
    let p = random_any(r, true);
    let k = related_key(r, &p);
    let ep = encode(&p, 0);
    let ek = encode(&k, 0);
    let next = ep.prefix_next();
    let in_prefix = ep.cmp_bytes(&ek) <= 0 && next.is_none_or(|nx| ek.cmp_bytes(&nx) < 0);
    assert_eq!(key_has_prefix(&k, &p, 0), in_prefix);
}

struct Tiling {
    lo: Vec<Key>,
    enc: Vec<SiftBound>,
}

fn random_tiling(r: &mut Rng, ncomp: usize) -> Tiling {
    let want = 1 + r.below(TEST_PARTS - 4);
    let mut cand = Vec::with_capacity(2 * TEST_PARTS);
    for _ in 0..want {
        let len = r.below(ncomp) + 1;
        cand.push(random_key(r, len, false, false));
        if r.below(3) == 0 {
            cand.push(random_key(r, ncomp, false, true));
        }
    }
    cand.sort_by(|a, b| key_cmp(a, b, 0).cmp(&0));
    let mut lo = Vec::with_capacity(TEST_PARTS);
    lo.push(Key::empty());
    for c in cand {
        if lo.len() < TEST_PARTS && key_cmp(&c, lo.last().unwrap(), 0) > 0 {
            lo.push(c);
        }
    }
    let enc = lo.iter().map(|k| encode(k, 0)).collect();
    Tiling { lo, enc }
}

fn home(t: &Tiling, k: &Key) -> usize {
    let mut at = 0;
    for i in 1..t.lo.len() {
        if key_cmp(&t.lo[i], k, 0) <= 0 {
            at = i;
        }
    }
    at
}

fn all_keys(ncomp: usize) -> Vec<Key> {
    let total = NKV.pow(ncomp as u32);
    let mut out = Vec::with_capacity(total * NTK);
    for code in 0..total {
        for &tid in &KEY_TID {
            let mut k = Key::empty();
            let mut rest = code;
            k.n = ncomp + 1;
            for i in (0..ncomp).rev() {
                let v = rest % NKV;
                rest /= NKV;
                k.e[i] = Elem { kind: if v == NKV - 1 { Kind::Null } else { Kind::Int }, v: KEY_VAL[v] };
            }
            k.e[ncomp] = Elem { kind: Kind::Tid, v: tid as i64 };
            out.push(k);
        }
    }
    out
}

fn span_between(r: &mut Rng, t: &Tiling, keys: &[Key]) {
    let from = r.below(keys.len());
    let upto = from + 1 + r.below(keys.len() - from);
    let shared = r.below(2) == 0;
    let lo = encode(&keys[from], 0);
    let hi = if upto < keys.len() { encode(&keys[upto], 0) } else { SiftBound::empty() };
    let range = SiftRange { lo, hi };

    let mut want_first = 0u32;
    let mut want_last = 0u32;
    let mut below_lo = 0u32;
    for (i, enc) in t.enc.iter().enumerate() {
        if enc.cmp_bytes(&range.lo) <= 0 {
            want_first = i as u32;
        }
        if enc.cmp_bytes(&range.lo) < 0 {
            below_lo += 1;
        }
        if upto >= keys.len() || enc.cmp_bytes(&range.hi) < 0 {
            want_last += 1;
        }
    }
    if shared {
        want_first = below_lo.saturating_sub(1);
    }
    let (first, last) = range_span(t.enc.len() as u32, &range, shared, |i| t.enc[i as usize]);
    assert_eq!((first, last), (want_first, want_last));
}

fn check_span(r: &mut Rng, keys: &[Key], ncomp: usize) {
    let t = random_tiling(r, ncomp);
    let plen = 1 + r.below(ncomp);
    let mut p = random_key(r, plen, true, false);
    if p.n == ncomp && r.below(4) == 0 {
        add_tid(r, &mut p, true);
    }
    let ep = encode(&p, 0);
    let mut hit = [false; TEST_PARTS];
    for k in keys {
        if key_has_prefix(k, &p, 0) {
            hit[home(&t, k)] = true;
        }
    }
    let mut lowest = None;
    let mut highest = 0usize;
    for (i, &h) in hit.iter().enumerate().take(t.lo.len()) {
        if h {
            if lowest.is_none() {
                lowest = Some(i);
            }
            highest = i;
        }
    }
    let kr = prefix_range(&ep, ncomp as u32);
    let (first, last) = range_span(t.enc.len() as u32, &kr, false, |i| t.enc[i as usize]);
    let lo_idx = lowest.expect("prefix matches at least one key");
    assert_eq!((first as usize, last as usize), (lo_idx, highest + 1));
    span_between(r, &t, keys);
}

fn in_range(lo: &Key, hi: &Key, k: &Key) -> bool {
    key_cmp(lo, k, 0) <= 0 && (hi.n == 0 || key_cmp(k, hi, 0) < 0)
}

fn all_bounds() -> Vec<Key> {
    let mut out = Vec::new();
    for len in 0..=SIFT_BOUND_COMPS {
        let total = NKV.pow(len as u32);
        let tid_end: isize = if len > 0 { NTK as isize } else { 0 };
        for code in 0..total {
            for ti in -1..tid_end {
                let mut k = Key::empty();
                let mut rest = code;
                k.n = len;
                for i in (0..len).rev() {
                    let v = rest % NKV;
                    rest /= NKV;
                    k.e[i] = Elem { kind: if v == NKV - 1 { Kind::Null } else { Kind::Int }, v: KEY_VAL[v] };
                }
                if ti >= 0 {
                    k.e[len] = Elem { kind: Kind::Tid, v: KEY_TID[ti as usize] as i64 };
                    k.n += 1;
                }
                out.push(k);
            }
        }
    }
    out
}

fn check_range(r: &mut Rng, bounds: &[Key]) {
    let k = [random_any(r, false), random_any(r, false), random_any(r, false), random_any(r, false)];
    let a = SiftRange { lo: encode(&k[0], 0), hi: encode(&k[1], 0) };
    let b = SiftRange { lo: encode(&k[2], 0), hi: encode(&k[3], 0) };
    let want = bounds.iter().any(|x| in_range(&k[0], &k[1], x) && in_range(&k[2], &k[3], x));
    assert_eq!(a.overlaps(&b), want);
    assert_eq!(b.overlaps(&a), want);
    for i in 0..24 {
        let probe = if i < 4 { &k[i] } else { &bounds[r.below(bounds.len())] };
        let ep = encode(probe, 0);
        assert_eq!(a.contains(&ep), in_range(&k[0], &k[1], probe));
    }
}

fn ranges_apart(a: &[Key; 2], b: &[Key; 2]) -> bool {
    key_cmp(&a[1], &b[0], 0) < 0 || key_cmp(&b[1], &a[0], 0) < 0
}

fn check_apart(r: &mut Rng) {
    let n = 1 + r.below(APART_N);
    let mut ks = [[Key::empty(); 2]; APART_N];
    let mut rg = [SiftRange::default(); APART_N];
    let mut w = [0u64; APART_N];
    for i in 0..n {
        let mut lo = random_any(r, false);
        let mut hi = random_any(r, false);
        if key_cmp(&lo, &hi, 0) > 0 {
            core::mem::swap(&mut lo, &mut hi);
        }
        ks[i] = [lo, hi];
        rg[i] = SiftRange { lo: encode(&lo, 0), hi: encode(&hi, 0) };
        w[i] = 1 + r.below(9) as u64;
    }
    let mut best = 0u64;
    for mask in 1u32..(1u32 << n) {
        let mut apart = true;
        let mut sum = 0u64;
        for i in 0..n {
            if ((mask >> i) & 1) == 0 {
                continue;
            }
            sum += w[i];
            for j in (i + 1)..n {
                if ((mask >> j) & 1) != 0 && !ranges_apart(&ks[i], &ks[j]) {
                    apart = false;
                }
            }
        }
        if apart && sum > best {
            best = sum;
        }
    }
    let chosen = range_apart(&rg[..n], &w[..n]);
    let mut got = 0u64;
    for (idx, &c) in chosen.iter().enumerate() {
        let ci = c as usize;
        got += w[ci];
        if idx > 0 {
            let prev = chosen[idx - 1] as usize;
            assert!(key_cmp(&ks[prev][1], &ks[ci][0], 0) < 0);
        }
    }
    assert_eq!(got, best);
}

fn shaped_key(r: &mut Rng, nc: usize) -> Key {
    let len = r.below(nc + 1);
    let mut k = random_key(r, len, true, false);
    if k.n == nc && r.below(2) == 0 {
        add_tid(r, &mut k, true);
    }
    k
}

fn related_shaped(r: &mut Rng, p: &Key, nc: usize) -> Key {
    match r.below(4) {
        0 => shaped_key(r, nc),
        1 => *p,
        2 => {
            let mut k = *p;
            if k.n < nc || k.e[k.n - 1].kind != Kind::Tid {
                while k.n < nc && r.below(3) != 0 {
                    add_comp(r, &mut k, true);
                }
                if k.n == nc && r.below(2) == 0 {
                    add_tid(r, &mut k, true);
                }
            }
            k
        }
        _ => {
            let mut k = *p;
            k.n = r.below(p.n + 1);
            k
        }
    }
}

fn check_flagged(r: &mut Rng, nc: usize, key_flags: u32) {
    let a = shaped_key(r, nc);
    let b = related_shaped(r, &a, nc);
    let ea = encode(&a, key_flags);
    let eb = encode(&b, key_flags);
    let want = sign(key_cmp(&a, &b, key_flags));
    let pa = ea.pack_bytes();
    let pb = eb.pack_bytes();
    assert_eq!(sign(ea.cmp_bytes(&eb)), want);
    assert_eq!(pa.cmp(&pb), want.cmp(&0));
    let mut ua = SiftBound::empty();
    let mut ub = SiftBound::empty();
    assert!(ua.unpack(&pa));
    assert_eq!(ua.cmp_bytes(&ea), 0);
    assert_eq!(ua.len, ea.len);
    assert_eq!(ua.ncomp, ea.ncomp);
    assert!(ub.unpack(&pb));
    assert_eq!(ub.cmp_bytes(&eb), 0);
    assert_eq!(ea.common_depth(&eb), key_depth(&a, &b, key_flags));
    let next = ea.prefix_next();
    let in_prefix = ea.cmp_bytes(&eb) <= 0 && next.is_none_or(|nx| eb.cmp_bytes(&nx) < 0);
    assert_eq!(key_has_prefix(&b, &a, key_flags), in_prefix);
}

fn check_seed(seed: u64, key_flags: u32) {
    let mut rng = Rng::seed(seed);
    let keys: [Vec<Key>; SIFT_BOUND_COMPS] = core::array::from_fn(|i| all_keys(i + 1));
    let bounds = all_bounds();
    for _ in 0..ROUNDS {
        let ncomp = 1 + rng.below(SIFT_BOUND_COMPS);
        if key_flags != 0 {
            check_flagged(&mut rng, ncomp, key_flags);
            continue;
        }
        check_order(&mut rng);
        check_next(&mut rng);
        check_span(&mut rng, &keys[ncomp - 1], ncomp);
        check_range(&mut rng, &bounds);
        check_apart(&mut rng);
    }
}

#[test]
fn range_properties_plain_order() {
    for seed in 1..=4 {
        check_seed(seed, 0);
    }
}

#[test]
fn range_properties_flagged_order() {
    for flags in 1..=3 {
        check_seed(u64::from(flags), flags);
    }
}
