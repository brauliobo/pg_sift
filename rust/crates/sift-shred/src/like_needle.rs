//! Precompiled substring needle, Crochemore-Perrin Two-Way search, dictionary
//! scan, ASCII case folding, and pattern shape classification matching
//! `src/col/like/simd.{h,c}`.

/// Tri-state substring filter verdict (`SiftLikeVerdict` in `src/col/like/simd.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum LikeVerdict {
    No = 0,
    Yes = 1,
    /// Only for a case-folded needle containing `'i'` or `'k'` (or non-ASCII) on
    /// a string with bytes `>= 0x80` that did not match via ASCII folding.
    Maybe = 2,
}

/// Fast-path pattern shape (`SiftLikeShape` in `src/col/like/simd.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum LikeShape {
    Other = 0,
    Contains = 1,
    Prefix = 2,
    Suffix = 3,
    Equal = 4,
}

#[inline]
pub(crate) const fn ascii_lower(c: u8) -> u8 {
    if c.is_ascii_uppercase() { c | 0x20 } else { c }
}

#[inline]
const fn fold_or(c: u8) -> u8 {
    if c.is_ascii_lowercase() { 0x20 } else { 0x00 }
}

#[inline]
const fn verify_budget(scanned: usize) -> usize {
    4 * scanned + 1024
}

/// Returns `true` if `p` contains any byte `>= 0x80` (`sift_like_has_high`).
pub fn has_high_byte(p: &[u8]) -> bool {
    let mut chunks = p.chunks_exact(8);
    for chunk in &mut chunks {
        let w = u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        if (w & 0x8080_8080_8080_8080) != 0 {
            return true;
        }
    }
    chunks.remainder().iter().any(|&b| (b & 0x80) != 0)
}

/// Folds ASCII `'A'..='Z'` to `'a'..='z'` from `src` into `dst` (`sift_like_fold_ascii`).
/// Returns `true` if any byte `>= 0x80` was present.
pub fn fold_ascii(src: &[u8], dst: &mut [u8]) -> bool {
    let mut any_hi = 0u8;
    let mut src_chunks = src.chunks_exact(16);
    let mut dst_chunks = dst[..src.len()].chunks_exact_mut(16);
    for (sc, dc) in (&mut src_chunks).zip(&mut dst_chunks) {
        for i in 0..16 {
            let b = sc[i];
            any_hi |= b;
            dc[i] = ascii_lower(b);
        }
    }
    for (&b, d) in src_chunks
        .remainder()
        .iter()
        .zip(dst_chunks.into_remainder().iter_mut())
    {
        any_hi |= b;
        *d = ascii_lower(b);
    }
    (any_hi & 0x80) != 0
}

/// Precompiled substring needle with Two-Way critical factorization (`SiftLikeNeedle`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LikeNeedle {
    bytes: Vec<u8>,
    fold: bool,
    has_ik: bool,
    first: u8,
    last: u8,
    first_or: u8,
    last_or: u8,
    tw_periodic: bool,
    tw_ell: isize,
    tw_per: usize,
}

impl LikeNeedle {
    /// Builds a needle from raw bytes, ASCII-lowercasing them when `fold` is true.
    pub fn new(raw: &[u8], fold: bool) -> Self {
        let folded = if fold {
            let mut buf = vec![0u8; raw.len()];
            let _ = fold_ascii(raw, &mut buf);
            buf
        } else {
            raw.to_vec()
        };
        Self::from_folded(folded, fold)
    }

    /// Builds a needle from already-folded bytes (`sift_like_needle_borrow`).
    pub fn from_folded(folded: Vec<u8>, fold: bool) -> Self {
        let has_ik = fold && folded.iter().any(|&b| b == b'i' || b == b'k');
        if folded.is_empty() {
            return Self {
                bytes: folded,
                fold,
                has_ik,
                first: 0,
                last: 0,
                first_or: 0,
                last_or: 0,
                tw_periodic: false,
                tw_ell: 0,
                tw_per: 0,
            };
        }

        let (i1, p1) = max_suffix(&folded, false);
        let (i2, p2) = max_suffix(&folded, true);
        let (ell, per) = if i1 > i2 { (i1, p1) } else { (i2, p2) };
        let prefix_len = (ell + 1) as usize;
        let tw_periodic = per + prefix_len <= folded.len()
            && folded[..prefix_len] == folded[per..per + prefix_len];
        let tw_per = if tw_periodic {
            per
        } else {
            let right_len = folded.len() - prefix_len;
            prefix_len.max(right_len) + 1
        };

        let first = folded[0];
        let last = folded[folded.len() - 1];
        Self {
            bytes: folded,
            fold,
            has_ik,
            first,
            last,
            first_or: if fold { fold_or(first) } else { 0 },
            last_or: if fold { fold_or(last) } else { 0 },
            tw_periodic,
            tw_ell: ell,
            tw_per,
        }
    }

    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    #[inline]
    pub const fn is_folded(&self) -> bool {
        self.fold
    }

    #[inline]
    pub const fn has_ik(&self) -> bool {
        self.has_ik
    }

    #[inline]
    pub fn verify_interior(&self, at: &[u8]) -> bool {
        let m = self.bytes.len();
        if m <= 2 {
            return true;
        }
        if !self.fold {
            return at[1..m - 1] == self.bytes[1..m - 1];
        }
        at[1..m - 1]
            .iter()
            .zip(&self.bytes[1..m - 1])
            .all(|(&a, &b)| ascii_lower(a) == b)
    }

    #[inline]
    pub fn matches_at(&self, at: &[u8]) -> bool {
        let m = self.bytes.len();
        if at.len() < m {
            return false;
        }
        if !self.fold {
            return &at[..m] == self.bytes.as_slice();
        }
        at[..m]
            .iter()
            .zip(&self.bytes)
            .all(|(&a, &b)| ascii_lower(a) == b)
    }

    /// Finds the first occurrence of this needle in `hay` (`sift_like_find`),
    /// using safe `chunks_exact(16)` filtering with O(N+M) Two-Way fallback.
    pub fn find(&self, hay: &[u8]) -> Option<usize> {
        let m = self.bytes.len();
        if m == 0 {
            return Some(0);
        }
        if hay.len() < m {
            return None;
        }
        if m == 1 {
            if !self.fold {
                return hay.iter().position(|&b| b == self.first);
            }
            let target = self.first;
            let mask = self.first_or;
            return hay.iter().position(|&b| (b | mask) == target);
        }

        let last_off = m - 1;
        let max_start = hay.len() - last_off;
        let first = self.first;
        let last = self.last;
        let first_or = self.first_or;
        let last_or = self.last_or;

        let mut i = 0usize;
        let mut spent = 0usize;

        let a_chunks = hay[..max_start].chunks_exact(16);
        let b_chunks = hay[last_off..last_off + max_start].chunks_exact(16);
        for (ac, bc) in a_chunks.zip(b_chunks) {
            let mut hit_mask = 0u16;
            for lane in 0..16 {
                if ((ac[lane] | first_or) == first) & ((bc[lane] | last_or) == last) {
                    hit_mask |= 1u16 << lane;
                }
            }
            while hit_mask != 0 {
                let lane = hit_mask.trailing_zeros() as usize;
                let pos = i + lane;
                if self.verify_interior(&hay[pos..pos + m]) {
                    return Some(pos);
                }
                spent += m;
                if spent > verify_budget(i) {
                    return self.find_twoway(&hay[i..]).map(|r| i + r);
                }
                hit_mask &= hit_mask - 1;
            }
            i += 16;
        }

        for pos in i..max_start {
            if (hay[pos] | first_or) == first && (hay[pos + last_off] | last_or) == last {
                if self.verify_interior(&hay[pos..pos + m]) {
                    return Some(pos);
                }
                spent += m;
                if spent > verify_budget(pos) {
                    return self.find_twoway(&hay[pos + 1..]).map(|r| pos + 1 + r);
                }
            }
        }
        None
    }

    /// Linear-time O(hlen + m) Crochemore-Perrin Two-Way search (`sift_like_find_twoway`).
    pub fn find_twoway(&self, hay: &[u8]) -> Option<usize> {
        let x = self.bytes.as_slice();
        let m = x.len();
        if m == 0 {
            return Some(0);
        }
        if hay.len() < m {
            return None;
        }
        let ell = self.tw_ell;
        let per = self.tw_per;
        let mut j = 0usize;

        if self.tw_periodic {
            let mut memory = -1isize;
            while j + m <= hay.len() {
                let start = (ell.max(memory) + 1) as usize;
                let i = twoway_mismatch(self.fold, x, &hay[j..j + m], start);
                if i >= m {
                    if twoway_prefix_match(self.fold, x, &hay[j..j + m], ell, memory) {
                        return Some(j);
                    }
                    j += per;
                    memory = (m - per) as isize - 1;
                } else {
                    j += (i as isize - ell) as usize;
                    memory = -1;
                }
            }
            return None;
        }

        while j + m <= hay.len() {
            let i = twoway_mismatch(self.fold, x, &hay[j..j + m], (ell + 1) as usize);
            if i >= m {
                if twoway_prefix_match(self.fold, x, &hay[j..j + m], ell, -1) {
                    return Some(j);
                }
                j += per;
            } else {
                j += (i as isize - ell) as usize;
            }
        }
        None
    }

    pub fn test(&self, s: &[u8]) -> LikeVerdict {
        if self.find(s).is_some() {
            return LikeVerdict::Yes;
        }
        if self.has_ik && has_high_byte(s) {
            LikeVerdict::Maybe
        } else {
            LikeVerdict::No
        }
    }

    pub fn shape_holds(&self, shape: LikeShape, s: &[u8]) -> bool {
        match shape {
            LikeShape::Contains => self.find(s).is_some(),
            LikeShape::Prefix => s.len() >= self.len() && self.matches_at(&s[..self.len()]),
            LikeShape::Suffix => {
                s.len() >= self.len() && self.matches_at(&s[s.len() - self.len()..])
            }
            LikeShape::Equal | LikeShape::Other => s.len() == self.len() && self.matches_at(s),
        }
    }

    /// Single-pass dictionary scan (`sift_like_dict`).
    pub fn scan_dict(
        &self,
        offsets: &[u32],
        bytes: &[u8],
        match_bits: &mut [u64],
        mut maybe_bits: Option<&mut [u64]>,
    ) -> u32 {
        let n = offsets.len().saturating_sub(1);
        let nw = n.div_ceil(64);
        match_bits[..nw].fill(0);
        if let Some(mb) = maybe_bits.as_deref_mut() {
            mb[..nw].fill(0);
        }
        if n == 0 {
            return 0;
        }
        if self.is_empty() {
            for i in 0..n {
                match_bits[i >> 6] |= 1u64 << (i & 63);
            }
            return n as u32;
        }

        let total = offsets[n] as usize;
        let bytes = &bytes[..total];
        let mut found = 0u32;
        let mut e = 0usize;
        let mut start = 0usize;

        while start + self.len() <= total {
            let Some(at) = self.find(&bytes[start..]) else {
                break;
            };
            let pos = start + at;
            while e < n && (offsets[e + 1] as usize) <= pos {
                e += 1;
            }
            if e >= n {
                break;
            }
            if pos + self.len() <= offsets[e + 1] as usize {
                match_bits[e >> 6] |= 1u64 << (e & 63);
                found += 1;
            }
            e += 1;
            start = offsets[e] as usize;
        }

        if self.has_ik
            && let Some(mb) = maybe_bits
        {
            for i in 0..n {
                if ((match_bits[i >> 6] >> (i & 63)) & 1) == 0 {
                    let lo = offsets[i] as usize;
                    let hi = offsets[i + 1] as usize;
                    if has_high_byte(&bytes[lo..hi]) {
                        mb[i >> 6] |= 1u64 << (i & 63);
                        found += 1;
                    }
                }
            }
        }

        found
    }
}

fn max_suffix(x: &[u8], rev: bool) -> (isize, usize) {
    let m = x.len();
    let mut ms = -1isize;
    let mut j = 0usize;
    let mut k = 1usize;
    let mut p = 1usize;

    while j + k < m {
        let a = x[j + k];
        let b = x[(ms + k as isize) as usize];
        let cmp_lt = if rev { a > b } else { a < b };
        if cmp_lt {
            j += k;
            k = 1;
            p = (j as isize - ms) as usize;
        } else if a == b {
            if k != p {
                k += 1;
            } else {
                j += p;
                k = 1;
            }
        } else {
            ms = j as isize;
            j = (ms + 1) as usize;
            k = 1;
            p = 1;
        }
    }
    (ms, p)
}

#[inline]
fn twoway_mismatch(fold: bool, x: &[u8], h: &[u8], mut i: usize) -> usize {
    let m = x.len();
    if !fold {
        while i + 8 <= m {
            let a = sift_abi::bytes::u64_at(x, i);
            let b = sift_abi::bytes::u64_at(h, i);
            if a != b {
                return i + ((a ^ b).trailing_zeros() as usize >> 3);
            }
            i += 8;
        }
        while i < m && x[i] == h[i] {
            i += 1;
        }
        return i;
    }
    while i < m && x[i] == ascii_lower(h[i]) {
        i += 1;
    }
    i
}

#[inline]
fn twoway_prefix_match(fold: bool, x: &[u8], h: &[u8], ell: isize, stop: isize) -> bool {
    if ell <= stop {
        return true;
    }
    let lo = (stop + 1) as usize;
    let hi = (ell + 1) as usize;
    if !fold {
        return x[lo..hi] == h[lo..hi];
    }
    for i in (lo..hi).rev() {
        if x[i] != ascii_lower(h[i]) {
            return false;
        }
    }
    true
}

/// Classifies a LIKE pattern into `(LikeShape, best_literal)` (`sift_like_parse`).
pub fn parse_like_shape(pat: &[u8], escape: Option<u8>) -> (LikeShape, Vec<u8>) {
    let mut i = 0usize;
    let mut end = pat.len();
    let mut lead = false;
    let mut trail = false;

    while i < end && pat[i] == b'%' {
        lead = true;
        i += 1;
    }
    while end > i && pat[end - 1] == b'%' {
        if let Some(esc) = escape {
            let mut esc_run = 0usize;
            while end - 1 > i + esc_run && pat[end - 2 - esc_run] == esc {
                esc_run += 1;
            }
            if esc_run % 2 == 1 {
                break;
            }
        }
        trail = true;
        end -= 1;
    }

    let mut other = false;
    let mut best: Vec<u8> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();

    while i < end {
        if Some(pat[i]) == escape {
            if i + 1 == end {
                return (LikeShape::Other, Vec::new());
            }
            i += 1;
            cur.push(pat[i]);
        } else if pat[i] == b'%' || pat[i] == b'_' {
            other = true;
            if cur.len() > best.len() {
                best.clear();
                best.extend_from_slice(&cur);
            }
            cur.clear();
        } else {
            cur.push(pat[i]);
        }
        i += 1;
    }
    if cur.len() > best.len() {
        best.clear();
        best.extend_from_slice(&cur);
    }

    let shape = if other {
        LikeShape::Other
    } else if lead && trail {
        if !cur.is_empty() {
            LikeShape::Contains
        } else {
            LikeShape::Other
        }
    } else if lead {
        if !cur.is_empty() {
            LikeShape::Suffix
        } else {
            LikeShape::Other
        }
    } else if trail {
        if !cur.is_empty() {
            LikeShape::Prefix
        } else {
            LikeShape::Other
        }
    } else {
        LikeShape::Equal
    };

    (shape, best)
}
